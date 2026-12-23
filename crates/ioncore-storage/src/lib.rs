//! Single-owner SQLite worker. All SQLite I/O runs on a dedicated OS thread;
//! cloneable handles submit to a bounded queue without blocking the UI. WAL
//! NORMAL preserves consistency but can lose recent commits on power failure.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("SQLite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("storage worker: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid input: {0}")]
    Invalid(&'static str),
    #[error("storage queue is full")]
    Busy,
    #[error("storage worker has stopped")]
    Closed,
    #[error("unsupported schema version or embedding dimension")]
    Schema,
    #[error("WAL could not be enabled")]
    Wal,
}
pub type Result<T> = std::result::Result<T, StorageError>;
const MAX_EMBEDDING_DIMENSIONS: usize = 4096;

fn validate_page(page: &Page) -> Result<()> {
    if page.url.is_empty()
        || page.url.len() > 8192
        || page.title.len() > 65536
        || page.body.len() > 4 * 1024 * 1024
    {
        return Err(StorageError::Invalid("page exceeds content limits"));
    }
    Ok(())
}

fn validate_vector(vector: Option<&[f32]>, dimensions: usize) -> Result<()> {
    if let Some(vector) = vector
        && (vector.len() != dimensions || vector.iter().any(|value| !value.is_finite()))
    {
        return Err(StorageError::Invalid(
            "embedding has wrong dimension or non-finite values",
        ));
    }
    Ok(())
}

/// Content supplied by a trusted history/permission policy; private browsing
/// and origin filtering must happen before submission to this worker.
#[derive(Clone, Debug)]
pub struct Page {
    pub url: String,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub score: f64,
}

#[derive(Debug, Clone)]
pub struct Visit {
    pub page_id: i64,
    pub visited_at: i64,
}
#[derive(Debug, Clone)]
pub struct Bookmark {
    pub page_id: i64,
    pub label: String,
    pub created_at: i64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteRule {
    pub domain: String,
    pub css: String,
    pub js: String,
    pub enabled: bool,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTab {
    pub url: String,
    pub title: String,
    pub active: bool,
}

const SCHEMA_VERSION: i64 = 7;
const MAX_SESSION_TABS: usize = 64;
const MAX_RULE_BYTES: usize = 256 * 1024;

fn validate_domain(domain: &str) -> Result<()> {
    if domain.is_empty()
        || domain.len() > 253
        || !domain.is_ascii()
        || domain.bytes().any(|byte| {
            !(byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b':' | b'[' | b']'))
        })
    {
        return Err(StorageError::Invalid("invalid rule domain"));
    }
    Ok(())
}

fn validate_rule(rule: &SiteRule) -> Result<()> {
    validate_domain(&rule.domain)?;
    if rule.css.len() > MAX_RULE_BYTES || rule.js.len() > MAX_RULE_BYTES {
        return Err(StorageError::Invalid("site rule exceeds content limits"));
    }
    Ok(())
}

fn validate_permission_kind(kind: i64) -> Result<()> {
    if !(0..=31).contains(&kind) {
        return Err(StorageError::Invalid("invalid permission kind"));
    }
    Ok(())
}

fn validate_session(tabs: &[SessionTab]) -> Result<()> {
    if tabs.len() > MAX_SESSION_TABS {
        return Err(StorageError::Invalid("session has too many tabs"));
    }
    if tabs.iter().filter(|tab| tab.active).count() > 1 {
        return Err(StorageError::Invalid("session has multiple active tabs"));
    }
    if tabs
        .iter()
        .any(|tab| tab.url.is_empty() || tab.url.len() > 8192 || tab.title.len() > 65536)
    {
        return Err(StorageError::Invalid("session tab exceeds content limits"));
    }
    Ok(())
}

/// Escapes LIKE wildcards so user input matches literally inside `%...%`.
fn like_pattern(query: &str) -> String {
    let mut pattern = String::with_capacity(query.len() + 2);
    pattern.push('%');
    for ch in query.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern.push('%');
    pattern
}

// The extension's C entry point is process-static. Register once before any
// worker opens a connection; never unregister while connections may exist.
fn register_vec() -> Result<()> {
    static REGISTERED: OnceLock<i32> = OnceLock::new();
    let code = *REGISTERED.get_or_init(|| {
        // SAFETY: sqlite-vec exposes its SQLite extension entry point with an
        // erased Rust signature. The actual C ABI is SQLite's auto-extension
        // ABI (db, error**, api*), as required by sqlite3_auto_extension.
        unsafe {
            let init = std::mem::transmute::<
                unsafe extern "C" fn(),
                unsafe extern "C" fn(
                    *mut rusqlite::ffi::sqlite3,
                    *mut *mut std::ffi::c_char,
                    *const rusqlite::ffi::sqlite3_api_routines,
                ) -> std::ffi::c_int,
            >(sqlite_vec::sqlite3_vec_init);
            rusqlite::ffi::sqlite3_auto_extension(Some(init))
        }
    });
    if code != rusqlite::ffi::SQLITE_OK {
        return Err(StorageError::Sqlite(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(code),
            None,
        )));
    }
    Ok(())
}

struct Database {
    connection: Connection,
    dimensions: usize,
}
impl Database {
    fn open(path: &Path, dimensions: usize) -> Result<Self> {
        if !(1..=MAX_EMBEDDING_DIMENSIONS).contains(&dimensions) {
            return Err(StorageError::Invalid(
                "embedding dimension must be 1..=4096",
            ));
        }
        register_vec()?;
        let mut connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(3))?;
        let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(StorageError::Schema);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mode: String = loop {
            match connection.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0)) {
                Ok(mode) => break mode,
                Err(rusqlite::Error::SqliteFailure(error, _))
                    if matches!(
                        error.code,
                        rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                    ) && Instant::now() < deadline =>
                {
                    // journal_mode changes do not reliably honor busy_timeout.
                    // This runs only on the dedicated storage worker.
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error.into()),
            }
        };
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(StorageError::Wal);
        }
        connection.execute_batch(
            "PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON; PRAGMA wal_autocheckpoint=1000;",
        )?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Re-read after acquiring the migration lock: another opener may have
        // created the schema between our initial version check and BEGIN.
        let mut version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(StorageError::Schema);
        }
        if version == 0 {
            tx.execute_batch("CREATE TABLE storage_meta(id INTEGER PRIMARY KEY CHECK(id=1), dimensions INTEGER NOT NULL);
                CREATE TABLE pages(id INTEGER PRIMARY KEY, url TEXT NOT NULL UNIQUE, title TEXT NOT NULL, body TEXT NOT NULL);
                CREATE TABLE history(id INTEGER PRIMARY KEY, page_id INTEGER NOT NULL REFERENCES pages(id) ON DELETE CASCADE, visited_at INTEGER NOT NULL);
                CREATE INDEX history_recent ON history(visited_at DESC);
                CREATE TABLE bookmarks(page_id INTEGER PRIMARY KEY REFERENCES pages(id) ON DELETE CASCADE, label TEXT NOT NULL, created_at INTEGER NOT NULL);
                CREATE TABLE site_rules(domain TEXT PRIMARY KEY, css TEXT NOT NULL, js TEXT NOT NULL, enabled INTEGER NOT NULL, updated_at INTEGER NOT NULL);
                CREATE VIRTUAL TABLE pages_fts USING fts5(title, body, content='pages', content_rowid='id', tokenize='unicode61');
                CREATE TRIGGER pages_ai AFTER INSERT ON pages BEGIN INSERT INTO pages_fts(rowid,title,body) VALUES(new.id,new.title,new.body); END;
                CREATE TRIGGER pages_ad AFTER DELETE ON pages BEGIN INSERT INTO pages_fts(pages_fts,rowid,title,body) VALUES('delete',old.id,old.title,old.body); DELETE FROM page_vectors WHERE rowid=old.id; END;
                CREATE TRIGGER pages_au AFTER UPDATE ON pages BEGIN INSERT INTO pages_fts(pages_fts,rowid,title,body) VALUES('delete',old.id,old.title,old.body); INSERT INTO pages_fts(rowid,title,body) VALUES(new.id,new.title,new.body); DELETE FROM page_vectors WHERE rowid=old.id; END;")?;
            // Dimensions are range-checked integers; no caller SQL enters DDL.
            tx.execute_batch(&format!(
                "CREATE VIRTUAL TABLE page_vectors USING vec0(embedding float[{dimensions}]);"
            ))?;
            tx.execute("INSERT INTO storage_meta VALUES(1,?1)", [dimensions as i64])?;
            version = 2;
        } else if version == 1 {
            tx.execute_batch(
                "CREATE TABLE site_rules(domain TEXT PRIMARY KEY, css TEXT NOT NULL, js TEXT NOT NULL, enabled INTEGER NOT NULL, updated_at INTEGER NOT NULL);",
            )?;
            version = 2;
        }
        if version < 3 {
            tx.execute_batch(
                "CREATE TABLE permissions(host TEXT NOT NULL, kind INTEGER NOT NULL, allowed INTEGER NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY(host, kind));
                CREATE TABLE session_tabs(position INTEGER PRIMARY KEY, url TEXT NOT NULL, title TEXT NOT NULL, active INTEGER NOT NULL);",
            )?;
            version = 3;
        }
        if version < 4 {
            tx.execute_batch("CREATE TABLE zoom(host TEXT PRIMARY KEY, level REAL NOT NULL);")?;
            version = 4;
        }
        if version < 5 {
            tx.execute_batch(
                "CREATE TABLE filter_allow(host TEXT PRIMARY KEY, created_at INTEGER NOT NULL);",
            )?;
            version = 5;
        }
        if version < 6 {
            tx.execute_batch(
                "CREATE TABLE ai_settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);",
            )?;
            version = 6;
        }
        if version < 7 {
            tx.execute_batch(
                "CREATE TABLE session_flag(id INTEGER PRIMARY KEY CHECK(id=1), active INTEGER NOT NULL);
                 INSERT OR IGNORE INTO session_flag(id,active) VALUES(1,0);",
            )?;
            version = 7;
        }
        if version != SCHEMA_VERSION {
            return Err(StorageError::Schema);
        }
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        let stored: i64 = tx.query_row(
            "SELECT dimensions FROM storage_meta WHERE id=1",
            [],
            |row| row.get(0),
        )?;
        if stored != dimensions as i64 {
            return Err(StorageError::Schema);
        }
        tx.commit()?;
        Ok(Self {
            connection,
            dimensions,
        })
    }

    fn set_permission(&self, host: &str, kind: i64, allowed: bool, at: i64) -> Result<()> {
        validate_domain(host)?;
        validate_permission_kind(kind)?;
        self.connection.execute(
            "INSERT INTO permissions(host,kind,allowed,updated_at) VALUES(?1,?2,?3,?4) ON CONFLICT(host,kind) DO UPDATE SET allowed=excluded.allowed,updated_at=excluded.updated_at",
            params![host, kind, i64::from(allowed), at],
        )?;
        Ok(())
    }

    fn permission(&self, host: &str, kind: i64) -> Result<Option<bool>> {
        validate_domain(host)?;
        validate_permission_kind(kind)?;
        let value: Option<i64> = self
            .connection
            .query_row(
                "SELECT allowed FROM permissions WHERE host=?1 AND kind=?2",
                params![host, kind],
                |row| row.get(0),
            )
            .optional()?;
        Ok(value.map(|allowed| allowed != 0))
    }

    fn set_zoom(&self, host: &str, level: f64) -> Result<()> {
        validate_domain(host)?;
        if !level.is_finite() || !(-9.0..=9.0).contains(&level) {
            return Err(StorageError::Invalid("zoom level out of bounds"));
        }
        self.connection.execute(
            "INSERT INTO zoom(host,level) VALUES(?1,?2) ON CONFLICT(host) DO UPDATE SET level=excluded.level",
            params![host, level],
        )?;
        Ok(())
    }

    fn zoom(&self, host: &str) -> Result<Option<f64>> {
        validate_domain(host)?;
        let level: Option<f64> = self
            .connection
            .query_row(
                "SELECT level FROM zoom WHERE host=?1",
                params![host],
                |row| row.get(0),
            )
            .optional()?;
        Ok(level)
    }

    fn search_history(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        if !(1..=1000).contains(&limit) {
            return Err(StorageError::Invalid("history limit must be 1..=1000"));
        }
        if query.len() > 4096 {
            return Err(StorageError::Invalid("history query too long"));
        }
        let trimmed = query.trim();
        let pattern = like_pattern(trimmed);
        Ok(self
            .connection
            .prepare(
                "SELECT p.id,p.url,p.title FROM pages p
                 JOIN history h ON h.page_id=p.id
                 WHERE ?1 = '' OR p.url LIKE ?2 ESCAPE '\\'
                    OR p.title LIKE ?2 ESCAPE '\\'
                 GROUP BY p.id ORDER BY MAX(h.visited_at) DESC LIMIT ?3",
            )?
            .query_map(params![trimmed, pattern, limit as i64], |row| {
                Ok(SearchHit {
                    id: row.get(0)?,
                    url: row.get(1)?,
                    title: row.get(2)?,
                    score: 0.0,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?)
    }

    fn list_history(&self, limit: usize) -> Result<Vec<SearchHit>> {
        self.search_history("", limit)
    }

    fn list_bookmarks(&self, limit: usize) -> Result<Vec<SearchHit>> {
        if !(1..=1000).contains(&limit) {
            return Err(StorageError::Invalid("bookmark limit must be 1..=1000"));
        }
        Ok(self
            .connection
            .prepare(
                "SELECT b.page_id,p.url,b.label FROM bookmarks b
                 JOIN pages p ON p.id=b.page_id
                 ORDER BY b.created_at DESC,b.page_id LIMIT ?1",
            )?
            .query_map([limit as i64], |row| {
                Ok(SearchHit {
                    id: row.get(0)?,
                    url: row.get(1)?,
                    title: row.get(2)?,
                    score: 0.0,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?)
    }

    fn set_filter_allow(&self, host: &str, allowed: bool, at: i64) -> Result<()> {
        validate_domain(host)?;
        if allowed {
            self.connection.execute(
                "INSERT INTO filter_allow(host,created_at) VALUES(?1,?2)
                 ON CONFLICT(host) DO UPDATE SET created_at=excluded.created_at",
                params![host, at],
            )?;
        } else {
            self.connection
                .execute("DELETE FROM filter_allow WHERE host=?1", params![host])?;
        }
        Ok(())
    }

    fn set_ai_setting(&self, key: &str, value: Option<&str>) -> Result<()> {
        if !matches!(key, "endpoint" | "model" | "key") {
            return Err(StorageError::Invalid("unknown AI setting key"));
        }
        match value {
            Some(value) => {
                if value.len() > 2048 {
                    return Err(StorageError::Invalid("AI setting value too long"));
                }
                self.connection.execute(
                    "INSERT INTO ai_settings(key,value) VALUES(?1,?2)
                     ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                    params![key, value],
                )?;
            }
            None => {
                self.connection
                    .execute("DELETE FROM ai_settings WHERE key=?1", params![key])?;
            }
        }
        Ok(())
    }

    fn set_session_flag(&self, active: bool) -> Result<()> {
        self.connection.execute(
            "INSERT INTO session_flag(id,active) VALUES(1,?1)
             ON CONFLICT(id) DO UPDATE SET active=excluded.active",
            params![i64::from(active)],
        )?;
        Ok(())
    }

    fn session_flag(&self) -> Result<bool> {
        Ok(self
            .connection
            .query_row("SELECT active FROM session_flag WHERE id=1", [], |row| {
                row.get::<_, i64>(0)
            })
            .map(|value| value != 0)?)
    }

    fn import_bookmark(&self, url: &str, label: &str, at: i64) -> Result<()> {
        if url.len() > 2048 || !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(StorageError::Invalid("bookmark URL must be http(s)"));
        }
        let label = label.trim();
        let label = if label.is_empty() { url } else { label };
        if label.len() > 512 {
            return Err(StorageError::Invalid("bookmark label too long"));
        }
        let title = url.split("//").nth(1).unwrap_or(url);
        let title = title.split('/').next().unwrap_or(url);
        self.connection.execute(
            "INSERT INTO pages(url,title,body) VALUES(?1,?2,'')
             ON CONFLICT(url) DO NOTHING",
            params![url, title],
        )?;
        let id: i64 = self.connection.query_row(
            "SELECT id FROM pages WHERE url=?1",
            params![url],
            |row| row.get(0),
        )?;
        self.connection.execute(
            "INSERT INTO bookmarks(page_id,label,created_at) VALUES(?1,?2,?3)
             ON CONFLICT(page_id) DO UPDATE SET label=excluded.label",
            params![id, label, at],
        )?;
        Ok(())
    }

    fn remove_bookmark(&self, url: &str) -> Result<bool> {
        Ok(self.connection.execute(
            "DELETE FROM bookmarks WHERE page_id=(SELECT id FROM pages WHERE url=?1)",
            params![url],
        )? > 0)
    }

    fn ai_settings(&self) -> Result<Vec<(String, String)>> {
        Ok(self
            .connection
            .prepare("SELECT key,value FROM ai_settings ORDER BY key")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?)
    }

    fn filter_allow_list(&self) -> Result<Vec<String>> {
        Ok(self
            .connection
            .prepare("SELECT host FROM filter_allow ORDER BY host")?
            .query_map([], |row| row.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?)
    }

    fn save_session(&mut self, tabs: &[SessionTab]) -> Result<()> {
        validate_session(tabs)?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM session_tabs", [])?;
        {
            let mut statement = tx.prepare(
                "INSERT INTO session_tabs(position,url,title,active) VALUES(?1,?2,?3,?4)",
            )?;
            for (position, tab) in tabs.iter().enumerate() {
                statement.execute(params![
                    position as i64,
                    tab.url,
                    tab.title,
                    i64::from(tab.active)
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn load_session(&self) -> Result<Vec<SessionTab>> {
        Ok(self
            .connection
            .prepare("SELECT url,title,active FROM session_tabs ORDER BY position LIMIT ?1")?
            .query_map([MAX_SESSION_TABS as i64], |row| {
                Ok(SessionTab {
                    url: row.get(0)?,
                    title: row.get(1)?,
                    active: row.get::<_, i64>(2)? != 0,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?)
    }

    fn embedding(&self, vector: &[f32]) -> Result<Vec<u8>> {
        validate_vector(Some(vector), self.dimensions)?;
        Ok(vector.iter().flat_map(|v| v.to_le_bytes()).collect())
    }

    fn visit(&mut self, page: Page, at: i64, vector: Option<Vec<f32>>) -> Result<i64> {
        validate_page(&page)?;
        let vector = vector.as_deref().map(|v| self.embedding(v)).transpose()?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id: i64 = tx.query_row("INSERT INTO pages(url,title,body) VALUES(?1,?2,?3) ON CONFLICT(url) DO UPDATE SET title=excluded.title,body=excluded.body RETURNING id", params![page.url,page.title,page.body], |row| row.get(0))?;
        tx.execute(
            "INSERT INTO history(page_id,visited_at) VALUES(?1,?2)",
            params![id, at],
        )?;
        if let Some(vector) = vector {
            tx.execute(
                "INSERT INTO page_vectors(rowid,embedding) VALUES(?1,?2)",
                params![id, vector],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    fn bookmark(&self, id: i64, label: &str, at: i64) -> Result<()> {
        if label.len() > 65536 {
            return Err(StorageError::Invalid("bookmark label too long"));
        }
        self.connection.execute("INSERT INTO bookmarks(page_id,label,created_at) VALUES(?1,?2,?3) ON CONFLICT(page_id) DO UPDATE SET label=excluded.label", params![id,label,at])?;
        Ok(())
    }

    fn upsert_rule(&self, rule: &SiteRule) -> Result<()> {
        validate_rule(rule)?;
        self.connection.execute(
            "INSERT INTO site_rules(domain,css,js,enabled,updated_at) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(domain) DO UPDATE SET css=excluded.css,js=excluded.js,enabled=excluded.enabled,updated_at=excluded.updated_at",
            params![rule.domain, rule.css, rule.js, i64::from(rule.enabled), rule.updated_at],
        )?;
        Ok(())
    }

    fn set_rule_enabled(&self, domain: &str, enabled: bool, at: i64) -> Result<bool> {
        validate_domain(domain)?;
        let changed = self.connection.execute(
            "UPDATE site_rules SET enabled=?1,updated_at=?2 WHERE domain=?3",
            params![i64::from(enabled), at, domain],
        )?;
        Ok(changed > 0)
    }

    fn delete_rule(&self, domain: &str) -> Result<bool> {
        validate_domain(domain)?;
        Ok(self
            .connection
            .execute("DELETE FROM site_rules WHERE domain=?1", [domain])?
            > 0)
    }

    fn rule_for_host(&self, host: &str) -> Result<Option<SiteRule>> {
        validate_domain(host)?;
        let mut statement = self.connection.prepare(
            "SELECT domain,css,js,enabled,updated_at FROM site_rules WHERE ?1=domain OR substr(?1,-length(domain)-1)='.'||domain ORDER BY length(domain) DESC LIMIT 1",
        )?;
        let mut rows = statement.query([host])?;
        match rows.next()? {
            Some(row) => Ok(Some(SiteRule {
                domain: row.get(0)?,
                css: row.get(1)?,
                js: row.get(2)?,
                enabled: row.get::<_, i64>(3)? != 0,
                updated_at: row.get(4)?,
            })),
            None => Ok(None),
        }
    }

    fn rules(&self) -> Result<Vec<SiteRule>> {
        Ok(self
            .connection
            .prepare("SELECT domain,css,js,enabled,updated_at FROM site_rules ORDER BY domain")?
            .query_map([], |row| {
                Ok(SiteRule {
                    domain: row.get(0)?,
                    css: row.get(1)?,
                    js: row.get(2)?,
                    enabled: row.get::<_, i64>(3)? != 0,
                    updated_at: row.get(4)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?)
    }

    fn clear_history(&mut self) -> Result<u64> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = tx.execute("DELETE FROM history", [])? as u64;
        tx.execute(
            "DELETE FROM pages WHERE id NOT IN (SELECT page_id FROM bookmarks)",
            [],
        )?;
        tx.commit()?;
        Ok(removed)
    }

    fn search(&self, text: &str, vector: Option<Vec<f32>>, limit: usize) -> Result<Vec<SearchHit>> {
        if !(1..=100).contains(&limit) || text.len() > 4096 {
            return Err(StorageError::Invalid("search limit/text exceeds bounds"));
        }
        let vector = vector.as_deref().map(|v| self.embedding(v)).transpose()?;
        // Keep both ranking lists and hydrated rows in one WAL read snapshot,
        // including when another process/connection is writing concurrently.
        let snapshot = self.connection.unchecked_transaction()?;
        let candidates = (limit * 4).min(400);
        let mut rankings = Vec::new();
        // Quote tokens so user punctuation/operators never become FTS syntax.
        let query = text
            .split_whitespace()
            .map(|token| format!("\"{}\"", token.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" OR ");
        if !query.is_empty() {
            let mut statement = snapshot.prepare("SELECT rowid FROM pages_fts WHERE pages_fts MATCH ?1 ORDER BY bm25(pages_fts),rowid LIMIT ?2")?;
            rankings.push(
                statement
                    .query_map(params![query, candidates as i64], |row| row.get(0))?
                    .collect::<std::result::Result<Vec<i64>, _>>()?,
            );
        }
        if let Some(vector) = vector {
            let mut statement = snapshot.prepare("SELECT rowid,distance FROM page_vectors WHERE embedding MATCH ?1 AND k=?2 ORDER BY distance")?;
            let mut nearest = statement
                .query_map(params![vector, candidates as i64], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, f64>(1)?))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            nearest.sort_by(|(a_id, a), (b_id, b)| a.total_cmp(b).then(a_id.cmp(b_id)));
            rankings.push(nearest.into_iter().map(|(id, _)| id).collect());
        }
        let mut scores = HashMap::<i64, f64>::new();
        for ranking in rankings {
            for (rank, id) in ranking.into_iter().enumerate() {
                *scores.entry(id).or_default() += 1.0 / (60.0 + (rank + 1) as f64);
            }
        }
        let mut scores = scores.into_iter().collect::<Vec<_>>();
        scores.sort_by(|(a_id, a), (b_id, b)| b.total_cmp(a).then(a_id.cmp(b_id)));
        let mut statement = snapshot.prepare("SELECT url,title FROM pages WHERE id=?1")?;
        scores
            .into_iter()
            .take(limit)
            .map(|(id, score)| {
                Ok(statement.query_row([id], |row| {
                    Ok(SearchHit {
                        id,
                        url: row.get(0)?,
                        title: row.get(1)?,
                        score,
                    })
                })?)
            })
            .collect()
    }
}

type Job = Box<dyn FnOnce(&mut Database) + Send>;
struct Worker {
    sender: mpsc::SyncSender<Job>,
    stopped: oneshot::Receiver<Result<()>>,
}

#[derive(Clone)]
pub struct Storage {
    worker: Arc<Worker>,
    dimensions: usize,
}

impl Storage {
    /// Opens/validates the database on its owner thread. Dropping the last handle
    /// drains accepted jobs then closes SQLite; no blocking joins in UI Drop.
    pub async fn open(path: PathBuf, dimensions: usize) -> Result<Self> {
        if !(1..=MAX_EMBEDDING_DIMENSIONS).contains(&dimensions) {
            return Err(StorageError::Invalid(
                "embedding dimension must be 1..=4096",
            ));
        }
        let (sender, receiver) = mpsc::sync_channel::<Job>(32);
        let (ready, opened) = oneshot::channel();
        let (finished, stopped) = oneshot::channel();
        thread::Builder::new()
            .name("ioncore-storage".into())
            .spawn(move || match Database::open(&path, dimensions) {
                Ok(mut db) => {
                    if ready.send(Ok(())).is_err() {
                        return;
                    }
                    for job in receiver {
                        job(&mut db);
                    }
                    let result = db.connection.close().map_err(|(_, error)| error.into());
                    let _ = finished.send(result);
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            })?;
        opened.await.map_err(|_| StorageError::Closed)??;
        Ok(Self {
            worker: Arc::new(Worker { sender, stopped }),
            dimensions,
        })
    }

    pub async fn close(self) -> Result<()> {
        let worker = Arc::try_unwrap(self.worker).map_err(|_| StorageError::Busy)?;
        drop(worker.sender);
        worker.stopped.await.map_err(|_| StorageError::Closed)?
    }

    async fn call<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Database) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (sender, receiver) = oneshot::channel();
        self.worker
            .sender
            .try_send(Box::new(move |db| {
                let _ = sender.send(operation(db));
            }))
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => StorageError::Busy,
                mpsc::TrySendError::Disconnected(_) => StorageError::Closed,
            })?;
        receiver.await.map_err(|_| StorageError::Closed)?
    }

    pub async fn record_visit(&self, page: Page, at: i64, vector: Option<Vec<f32>>) -> Result<i64> {
        validate_page(&page)?;
        validate_vector(vector.as_deref(), self.dimensions)?;
        self.call(move |db| db.visit(page, at, vector)).await
    }
    pub async fn bookmark(&self, id: i64, label: String, at: i64) -> Result<()> {
        if label.len() > 65536 {
            return Err(StorageError::Invalid("bookmark label too long"));
        }
        self.call(move |db| db.bookmark(id, &label, at)).await
    }
    pub async fn search(
        &self,
        text: String,
        vector: Option<Vec<f32>>,
        limit: usize,
    ) -> Result<Vec<SearchHit>> {
        if !(1..=100).contains(&limit) || text.len() > 4096 {
            return Err(StorageError::Invalid("search limit/text exceeds bounds"));
        }
        validate_vector(vector.as_deref(), self.dimensions)?;
        self.call(move |db| db.search(&text, vector, limit)).await
    }
    pub async fn recent_visits(&self, limit: usize) -> Result<Vec<Visit>> {
        self.call(move |db| {
            if !(1..=1000).contains(&limit) { return Err(StorageError::Invalid("history limit must be 1..=1000")); }
            Ok(db.connection.prepare("SELECT page_id,visited_at FROM history ORDER BY visited_at DESC,id DESC LIMIT ?1")?.query_map([limit as i64], |row| Ok(Visit { page_id: row.get(0)?, visited_at: row.get(1)? }))?.collect::<std::result::Result<_,_>>()?)
        }).await
    }
    pub async fn bookmarks(&self, limit: usize) -> Result<Vec<Bookmark>> {
        self.call(move |db| {
            if !(1..=1000).contains(&limit) { return Err(StorageError::Invalid("bookmark limit must be 1..=1000")); }
            Ok(db.connection.prepare("SELECT page_id,label,created_at FROM bookmarks ORDER BY created_at DESC,page_id LIMIT ?1")?.query_map([limit as i64], |row| Ok(Bookmark { page_id: row.get(0)?, label: row.get(1)?, created_at: row.get(2)? }))?.collect::<std::result::Result<_,_>>()?)
        }).await
    }
    pub async fn delete_page(&self, id: i64) -> Result<()> {
        self.call(move |db| {
            db.connection
                .execute("DELETE FROM pages WHERE id=?1", [id])?;
            Ok(())
        })
        .await
    }
    pub async fn upsert_rule(&self, rule: SiteRule) -> Result<()> {
        validate_rule(&rule)?;
        self.call(move |db| db.upsert_rule(&rule)).await
    }
    pub async fn set_rule_enabled(&self, domain: String, enabled: bool, at: i64) -> Result<bool> {
        validate_domain(&domain)?;
        self.call(move |db| db.set_rule_enabled(&domain, enabled, at))
            .await
    }
    pub async fn delete_rule(&self, domain: String) -> Result<bool> {
        validate_domain(&domain)?;
        self.call(move |db| db.delete_rule(&domain)).await
    }
    pub async fn rule_for_host(&self, host: String) -> Result<Option<SiteRule>> {
        validate_domain(&host)?;
        self.call(move |db| db.rule_for_host(&host)).await
    }
    pub async fn rules(&self) -> Result<Vec<SiteRule>> {
        self.call(|db| db.rules()).await
    }
    pub async fn clear_history(&self) -> Result<u64> {
        self.call(|db| db.clear_history()).await
    }
    pub async fn set_permission(
        &self,
        host: String,
        kind: i64,
        allowed: bool,
        at: i64,
    ) -> Result<()> {
        validate_domain(&host)?;
        validate_permission_kind(kind)?;
        self.call(move |db| db.set_permission(&host, kind, allowed, at))
            .await
    }
    pub async fn permission(&self, host: String, kind: i64) -> Result<Option<bool>> {
        validate_domain(&host)?;
        validate_permission_kind(kind)?;
        self.call(move |db| db.permission(&host, kind)).await
    }
    pub async fn save_session(&self, tabs: Vec<SessionTab>) -> Result<()> {
        validate_session(&tabs)?;
        self.call(move |db| db.save_session(&tabs)).await
    }
    pub async fn load_session(&self) -> Result<Vec<SessionTab>> {
        self.call(|db| db.load_session()).await
    }
    pub async fn set_zoom(&self, host: String, level: f64) -> Result<()> {
        self.call(move |db| db.set_zoom(&host, level)).await
    }
    pub async fn zoom(&self, host: String) -> Result<Option<f64>> {
        self.call(move |db| db.zoom(&host)).await
    }
    pub async fn list_history(&self, limit: usize) -> Result<Vec<SearchHit>> {
        self.call(move |db| db.list_history(limit)).await
    }
    pub async fn search_history(&self, query: String, limit: usize) -> Result<Vec<SearchHit>> {
        if query.len() > 4096 {
            return Err(StorageError::Invalid("history query too long"));
        }
        self.call(move |db| db.search_history(&query, limit)).await
    }
    pub async fn list_bookmarks(&self, limit: usize) -> Result<Vec<SearchHit>> {
        self.call(move |db| db.list_bookmarks(limit)).await
    }
    pub async fn set_filter_allow(&self, host: String, allowed: bool, at: i64) -> Result<()> {
        self.call(move |db| db.set_filter_allow(&host, allowed, at))
            .await
    }
    pub async fn filter_allow_list(&self) -> Result<Vec<String>> {
        self.call(|db| db.filter_allow_list()).await
    }
    pub async fn set_ai_setting(&self, key: String, value: Option<String>) -> Result<()> {
        self.call(move |db| db.set_ai_setting(&key, value.as_deref()))
            .await
    }
    pub async fn ai_settings(&self) -> Result<Vec<(String, String)>> {
        self.call(|db| db.ai_settings()).await
    }
    pub async fn set_session_flag(&self, active: bool) -> Result<()> {
        self.call(move |db| db.set_session_flag(active)).await
    }
    pub async fn session_flag(&self) -> Result<bool> {
        self.call(|db| db.session_flag()).await
    }
    pub async fn import_bookmark(&self, url: String, label: String, at: i64) -> Result<()> {
        self.call(move |db| db.import_bookmark(&url, &label, at))
            .await
    }
    pub async fn remove_bookmark(&self, url: String) -> Result<bool> {
        self.call(move |db| db.remove_bookmark(&url)).await
    }
    /// Barrier for accepted jobs and explicit WAL checkpoint. A busy reader is
    /// reported; checkpointing never silently claims a fully flushed database.
    pub async fn checkpoint(&self) -> Result<()> {
        self.call(|db| {
            let busy: i64 = db
                .connection
                .query_row("PRAGMA wal_checkpoint(FULL)", [], |row| row.get(0))?;
            if busy != 0 {
                return Err(StorageError::Busy);
            }
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests;
