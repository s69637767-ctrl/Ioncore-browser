use std::{
    env, io,
    path::{Path, PathBuf},
};

use ioncore_net::{DohEndpoint, DohResolver, HttpsClient};
use ioncore_storage::{
    Bookmark, Page, Result as StorageResult, SearchHit, SessionTab, SiteRule, Storage,
    StorageError, Visit,
};
use url::Url;

pub const EMBEDDING_DIMENSIONS: usize = 384;

pub mod shell;

pub struct Profile {
    resolver: DohResolver,
    storage: Option<Storage>,
    data_directory: Option<PathBuf>,
}

fn default_directory() -> io::Result<PathBuf> {
    let absolute = |name| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    #[cfg(windows)]
    let base = absolute("LOCALAPPDATA");
    #[cfg(not(windows))]
    let base =
        absolute("XDG_DATA_HOME").or_else(|| absolute("HOME").map(|p| p.join(".local/share")));
    base.map(|path| path.join("ioncore"))
        .ok_or_else(|| io::Error::other("no data directory available, specify --profile DIR"))
}

impl Profile {
    pub async fn open(
        directory: Option<PathBuf>,
        private: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let resolver = DohResolver::new(DohEndpoint::provisioned()?)?;
        let data_directory = if private {
            None
        } else {
            let directory = match directory {
                Some(path) => std::path::absolute(path)?,
                None => default_directory()?,
            };
            let mut builder = tokio::fs::DirBuilder::new();
            #[cfg(unix)]
            builder.mode(0o700);
            builder.recursive(true).create(&directory).await?;
            Some(directory)
        };
        let storage = match data_directory.as_ref() {
            Some(directory) => {
                if let Err(error) = shell::config::ensure_directory() {
                    tracing::warn!(%error, "config directory not created");
                }
                Some(Storage::open(directory.join("history.db"), EMBEDDING_DIMENSIONS).await?)
            }
            None => None,
        };
        Ok(Self {
            resolver,
            storage,
            data_directory,
        })
    }

    pub fn resolver(&self) -> &DohResolver {
        &self.resolver
    }

    pub fn https_client(&self) -> Result<HttpsClient, ioncore_net::NetError> {
        HttpsClient::new(self.resolver.clone())
    }

    fn normalize_host(host: &str) -> StorageResult<String> {
        let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if host.is_empty() {
            return Err(StorageError::Invalid("site rule host is empty"));
        }
        Ok(host)
    }

    pub fn is_private(&self) -> bool {
        self.storage.is_none()
    }

    pub fn data_directory(&self) -> Option<&Path> {
        self.data_directory.as_deref()
    }

    pub fn model_directory(&self) -> Option<PathBuf> {
        self.data_directory
            .as_ref()
            .map(|directory| directory.join("models").join("all-MiniLM-L6-v2"))
    }

    pub async fn ensure_embedding_model(&self) -> Result<PathBuf, String> {
        crate::shell::embed::ensure_model(self).await
    }

    fn history(&self) -> StorageResult<&Storage> {
        self.storage
            .as_ref()
            .ok_or(StorageError::Invalid("history disabled in private mode"))
    }

    pub async fn record_visit(
        &self,
        mut page: Page,
        at: i64,
        vector: Option<Vec<f32>>,
    ) -> StorageResult<i64> {
        let history = self.history()?;
        let url =
            Url::parse(&page.url).map_err(|_| StorageError::Invalid("invalid history URL"))?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(StorageError::Invalid("URL not eligible for history"));
        }
        page.url = url.into();
        history.record_visit(page, at, vector).await
    }

    pub async fn bookmark(&self, id: i64, label: String, at: i64) -> StorageResult<()> {
        self.history()?.bookmark(id, label, at).await
    }

    pub async fn recent_visits(&self, limit: usize) -> StorageResult<Vec<Visit>> {
        self.history()?.recent_visits(limit).await
    }

    pub async fn bookmarks(&self, limit: usize) -> StorageResult<Vec<Bookmark>> {
        self.history()?.bookmarks(limit).await
    }

    pub async fn search(
        &self,
        text: String,
        vector: Option<Vec<f32>>,
        limit: usize,
    ) -> StorageResult<Vec<SearchHit>> {
        self.history()?.search(text, vector, limit).await
    }

    pub async fn upsert_site_rule(&self, mut rule: SiteRule) -> StorageResult<()> {
        rule.domain = Self::normalize_host(&rule.domain)?;
        self.history()?.upsert_rule(rule).await
    }

    pub async fn rule_for_host(&self, host: String) -> StorageResult<Option<SiteRule>> {
        self.history()?
            .rule_for_host(Self::normalize_host(&host)?)
            .await
    }

    pub async fn set_rule_enabled(
        &self,
        domain: String,
        enabled: bool,
        at: i64,
    ) -> StorageResult<bool> {
        self.history()?
            .set_rule_enabled(Self::normalize_host(&domain)?, enabled, at)
            .await
    }

    pub async fn delete_site_rule(&self, domain: String) -> StorageResult<bool> {
        self.history()?
            .delete_rule(Self::normalize_host(&domain)?)
            .await
    }

    pub async fn site_rules(&self) -> StorageResult<Vec<SiteRule>> {
        self.history()?.rules().await
    }

    pub async fn clear_history(&self) -> StorageResult<u64> {
        self.history()?.clear_history().await
    }

    pub async fn set_permission(
        &self,
        host: String,
        kind: i64,
        allowed: bool,
        at: i64,
    ) -> StorageResult<()> {
        self.history()?
            .set_permission(Self::normalize_host(&host)?, kind, allowed, at)
            .await
    }

    pub async fn permission(&self, host: String, kind: i64) -> StorageResult<Option<bool>> {
        self.history()?
            .permission(Self::normalize_host(&host)?, kind)
            .await
    }

    pub async fn save_session(&self, tabs: Vec<SessionTab>) -> StorageResult<()> {
        self.history()?.save_session(tabs).await
    }

    pub async fn load_session(&self) -> StorageResult<Vec<SessionTab>> {
        self.history()?.load_session().await
    }

    pub async fn set_zoom(&self, host: String, level: f64) -> StorageResult<()> {
        self.history()?
            .set_zoom(Self::normalize_host(&host)?, level)
            .await
    }

    pub async fn zoom(&self, host: String) -> StorageResult<Option<f64>> {
        self.history()?.zoom(Self::normalize_host(&host)?).await
    }

    pub async fn list_history(&self, limit: usize) -> StorageResult<Vec<SearchHit>> {
        self.history()?.list_history(limit).await
    }

    pub async fn search_history(
        &self,
        query: String,
        limit: usize,
    ) -> StorageResult<Vec<SearchHit>> {
        self.history()?.search_history(query, limit).await
    }

    pub async fn list_bookmarks(&self, limit: usize) -> StorageResult<Vec<SearchHit>> {
        self.history()?.list_bookmarks(limit).await
    }

    pub async fn set_filter_allow(
        &self,
        host: String,
        allowed: bool,
        at: i64,
    ) -> StorageResult<()> {
        self.history()?
            .set_filter_allow(Self::normalize_host(&host)?, allowed, at)
            .await
    }

    pub async fn filter_allow_list(&self) -> StorageResult<Vec<String>> {
        self.history()?.filter_allow_list().await
    }

    pub async fn set_ai_setting(&self, key: String, value: Option<String>) -> StorageResult<()> {
        self.history()?.set_ai_setting(key, value).await
    }

    pub async fn ai_settings(&self) -> StorageResult<Vec<(String, String)>> {
        self.history()?.ai_settings().await
    }

    pub async fn set_session_flag(&self, active: bool) -> StorageResult<()> {
        self.history()?.set_session_flag(active).await
    }

    pub async fn session_flag(&self) -> StorageResult<bool> {
        self.history()?.session_flag().await
    }

    pub async fn import_bookmark(&self, url: String, label: String, at: i64) -> StorageResult<()> {
        self.history()?.import_bookmark(url, label, at).await
    }

    pub async fn remove_bookmark(&self, url: String) -> StorageResult<bool> {
        self.history()?.remove_bookmark(url).await
    }

    pub async fn close(self) -> StorageResult<()> {
        if let Some(storage) = self.storage {
            let checkpoint = storage.checkpoint().await;
            storage.close().await?;
            checkpoint?;
        }
        Ok(())
    }
}
