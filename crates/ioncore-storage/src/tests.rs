use super::*;

fn page(url: &str, text: &str) -> Page {
    Page {
        url: url.into(),
        title: text.into(),
        body: text.into(),
    }
}

#[tokio::test]
async fn hybrid_ranking_updates_and_deletions_are_consistent()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let db = Storage::open(dir.path().join("browser.db"), 2).await?;
    let lexical = db
        .record_visit(page("https://a.test", "rust rust"), 10, Some(vec![10., 0.]))
        .await?;
    let both = db
        .record_visit(
            page("https://b.test", "rust browser"),
            20,
            Some(vec![0.1, 0.]),
        )
        .await?;
    let semantic = db
        .record_visit(page("https://c.test", "other"), 30, Some(vec![0., 0.]))
        .await?;
    let hits = db.search("rust".into(), Some(vec![0., 0.]), 3).await?;
    // FTS: lexical,both; vector: semantic,both,lexical. RRF combines ranks,
    // rather than comparing unrelated bm25 and Euclidean distance scales.
    let hit = hits
        .iter()
        .find(|hit| hit.id == both)
        .ok_or("missing hybrid hit")?;
    assert!((hit.score - (1. / 62. + 1. / 62.)).abs() < 1e-9);
    assert_eq!(hits.len(), 3);
    assert!(hits.iter().any(|hit| hit.id == semantic));
    db.bookmark(both, "reading".into(), 40).await?;
    assert_eq!(db.bookmarks(10).await?[0].page_id, both);
    assert_eq!(db.recent_visits(10).await?[0].page_id, semantic);

    // Replacing text invalidates an old embedding if no replacement is supplied.
    db.record_visit(page("https://a.test", "changed"), 50, None)
        .await?;
    assert!(
        db.search("rust".into(), None, 10)
            .await?
            .iter()
            .all(|hit| hit.id != lexical)
    );
    assert!(
        db.search(String::new(), Some(vec![0., 0.]), 10)
            .await?
            .iter()
            .all(|hit| hit.id != lexical)
    );
    db.delete_page(both).await?;
    assert!(db.bookmarks(10).await?.is_empty());
    assert!(
        db.recent_visits(10)
            .await?
            .iter()
            .all(|v| v.page_id != both)
    );
    assert!(
        db.search("rust".into(), Some(vec![0., 0.]), 10)
            .await?
            .iter()
            .all(|hit| hit.id != both)
    );
    assert!(db.search("\" OR -*()".into(), None, 10).await?.is_empty());
    db.checkpoint().await?;
    Ok(())
}

#[tokio::test]
async fn wal_reopen_and_invalid_vectors_preserve_transaction()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("browser.db");
    let db = Storage::open(path.clone(), 2).await?;
    let id = db
        .record_visit(page("https://a.test", "original"), 10, Some(vec![1., 2.]))
        .await?;
    let rejected = db
        .record_visit(
            page("https://a.test", "changed"),
            20,
            Some(vec![f32::NAN, 0.]),
        )
        .await;
    assert!(matches!(rejected, Err(StorageError::Invalid(_))));
    assert_eq!(db.recent_visits(100).await?.len(), 1);
    assert_eq!(db.search("original".into(), None, 10).await?[0].id, id);
    assert!(db.search("test".into(), Some(vec![1.]), 10).await.is_err());
    assert!(db.search("test".into(), None, 0).await.is_err());
    // Reopen while the first worker is alive: committed WAL content is visible
    // without a close/checkpoint and settings apply to each connection.
    let reopened = Storage::open(path.clone(), 2).await?;
    assert_eq!(reopened.recent_visits(100).await?.len(), 1);
    reopened
        .call(|db| {
            let mode: String = db
                .connection
                .query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
            let sync: i64 = db
                .connection
                .query_row("PRAGMA synchronous", [], |r| r.get(0))?;
            let integrity: String = db
                .connection
                .query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
            let version: String = db
                .connection
                .query_row("SELECT vec_version()", [], |r| r.get(0))?;
            assert_eq!(mode, "wal");
            assert_eq!(sync, 1);
            assert_eq!(integrity, "ok");
            assert!(version.starts_with("v0.1.7"));
            db.connection.execute(
                "INSERT INTO pages_fts(pages_fts,rank) VALUES('integrity-check',1)",
                [],
            )?;
            Ok(())
        })
        .await?;
    assert!(matches!(
        Storage::open(path, 4).await,
        Err(StorageError::Schema)
    ));
    db.checkpoint().await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_constraint_failure_rolls_back_page_and_indexes()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let db = Storage::open(dir.path().join("browser.db"), 2).await?;
    let id = db
        .record_visit(page("https://a.test", "original"), 10, Some(vec![1., 2.]))
        .await?;
    db.call(|db| {
        db.connection.execute_batch("CREATE TRIGGER fail_visit BEFORE INSERT ON history BEGIN SELECT RAISE(ABORT,'test failure'); END;")?;
        Ok(())
    }).await?;
    assert!(
        db.record_visit(page("https://a.test", "changed"), 20, Some(vec![3., 4.]))
            .await
            .is_err()
    );
    assert_eq!(db.search("original".into(), None, 10).await?[0].id, id);
    assert_eq!(
        db.search(String::new(), Some(vec![1., 2.]), 10).await?[0].id,
        id
    );
    assert_eq!(db.recent_visits(100).await?.len(), 1);
    db.checkpoint().await?;
    Ok(())
}

#[tokio::test]
async fn concurrent_first_open_serializes_schema_migration()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("race.db");
    let (left, right) = tokio::join!(Storage::open(path.clone(), 2), Storage::open(path, 2));
    let left = left?;
    let right = right?;
    assert_eq!(
        left.record_visit(page("https://left.test", "left"), 1, None)
            .await?,
        1
    );
    assert_eq!(
        right
            .record_visit(page("https://right.test", "right"), 2, None)
            .await?,
        2
    );
    assert_eq!(left.recent_visits(10).await?.len(), 2);
    Ok(())
}

#[test]
fn queue_is_bounded_and_closed_worker_is_reported() {
    let (sender, receiver) = mpsc::sync_channel(1);
    let (_, stopped) = oneshot::channel();
    let storage = Storage {
        worker: Arc::new(Worker { sender, stopped }),
        dimensions: 2,
    };
    let sender = &storage.worker.sender;
    assert!(sender.try_send(Box::new(|_| {})).is_ok());
    assert!(matches!(
        sender.try_send(Box::new(|_| {})),
        Err(mpsc::TrySendError::Full(_))
    ));
    drop(receiver);
    assert!(matches!(
        sender.try_send(Box::new(|_| {})),
        Err(mpsc::TrySendError::Disconnected(_))
    ));
}

#[tokio::test]
async fn close_requires_the_last_handle_and_releases_sqlite()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let db = Storage::open(dir.path().join("browser.db"), 2).await?;
    assert!(matches!(db.clone().close().await, Err(StorageError::Busy)));
    db.record_visit(page("https://a.test", "saved"), 1, None)
        .await?;
    assert!(dir.path().join("browser.db-wal").is_file());
    db.close().await?;
    assert!(!dir.path().join("browser.db-wal").try_exists()?);
    assert!(!dir.path().join("browser.db-shm").try_exists()?);
    Ok(())
}

#[tokio::test]
async fn site_rules_upsert_inheritance_toggle_and_delete()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let db = Storage::open(dir.path().join("rules.db"), 2).await?;
    let broad = SiteRule {
        domain: "example.test".into(),
        css: "body{color:red}".into(),
        js: "console.log(1)".into(),
        enabled: true,
        updated_at: 10,
    };
    let narrow = SiteRule {
        domain: "docs.example.test".into(),
        css: "body{color:blue}".into(),
        js: String::new(),
        enabled: true,
        updated_at: 20,
    };
    db.upsert_rule(broad.clone()).await?;
    db.upsert_rule(narrow.clone()).await?;
    assert_eq!(
        db.rule_for_host("docs.example.test".into()).await?,
        Some(narrow.clone())
    );
    assert_eq!(
        db.rule_for_host("www.example.test".into()).await?,
        Some(broad.clone())
    );
    assert_eq!(db.rule_for_host("other.test".into()).await?, None);
    assert_eq!(db.rules().await?.len(), 2);
    assert!(
        db.set_rule_enabled("docs.example.test".into(), false, 30)
            .await?
    );
    let mut disabled = narrow.clone();
    disabled.enabled = false;
    disabled.updated_at = 30;
    assert_eq!(
        db.rule_for_host("docs.example.test".into()).await?,
        Some(disabled)
    );
    assert_eq!(
        db.rule_for_host("www.example.test".into()).await?,
        Some(broad.clone())
    );
    let mut updated = broad;
    updated.css = "body{color:green}".into();
    updated.updated_at = 40;
    db.upsert_rule(updated.clone()).await?;
    assert_eq!(
        db.rule_for_host("example.test".into()).await?,
        Some(updated)
    );
    assert!(db.delete_rule("example.test".into()).await?);
    assert!(!db.delete_rule("example.test".into()).await?);
    assert!(
        db.upsert_rule(SiteRule {
            domain: "bad domain".into(),
            css: String::new(),
            js: String::new(),
            enabled: true,
            updated_at: 0,
        })
        .await
        .is_err()
    );
    db.checkpoint().await?;
    Ok(())
}

#[tokio::test]
async fn clear_history_removes_visits_and_unbookmarked_pages()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let db = Storage::open(dir.path().join("clear.db"), 2).await?;
    let kept = db
        .record_visit(page("https://kept.test", "kept"), 10, Some(vec![1., 0.]))
        .await?;
    db.record_visit(page("https://gone.test", "gone"), 20, Some(vec![0., 1.]))
        .await?;
    db.bookmark(kept, "kept".into(), 30).await?;
    assert_eq!(db.clear_history().await?, 2);
    assert!(db.recent_visits(10).await?.is_empty());
    assert_eq!(db.bookmarks(10).await?.len(), 1);
    let hits = db.search("gone".into(), None, 10).await?;
    assert!(hits.is_empty());
    assert_eq!(db.search("kept".into(), None, 10).await?.len(), 1);
    db.checkpoint().await?;
    Ok(())
}

#[tokio::test]
async fn permissions_and_session_round_trip_and_validate()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let db = Storage::open(path.clone(), 2).await?;
    assert_eq!(db.permission("example.test".into(), 0).await?, None);
    db.set_permission("example.test".into(), 0, true, 10)
        .await?;
    db.set_permission("example.test".into(), 1, false, 11)
        .await?;
    assert_eq!(db.permission("example.test".into(), 0).await?, Some(true));
    assert_eq!(db.permission("example.test".into(), 1).await?, Some(false));
    assert!(db.permission("bad host".into(), 0).await.is_err());
    assert!(
        db.set_permission("example.test".into(), 99, true, 12)
            .await
            .is_err()
    );

    let tabs = vec![
        SessionTab {
            url: "https://one.test/".into(),
            title: "One".into(),
            active: false,
        },
        SessionTab {
            url: "https://two.test/".into(),
            title: "Two".into(),
            active: true,
        },
    ];
    db.save_session(tabs.clone()).await?;
    assert_eq!(db.load_session().await?, tabs);
    db.save_session(vec![SessionTab {
        url: "about:blank".into(),
        title: String::new(),
        active: true,
    }])
    .await?;
    assert_eq!(db.load_session().await?.len(), 1);
    assert!(
        db.save_session(vec![
            SessionTab {
                url: "https://a.test/".into(),
                title: String::new(),
                active: true,
            },
            SessionTab {
                url: "https://b.test/".into(),
                title: String::new(),
                active: true,
            },
        ])
        .await
        .is_err()
    );
    assert!(
        db.save_session(
            (0..100)
                .map(|index| SessionTab {
                    url: format!("https://{index}.test/"),
                    title: String::new(),
                    active: index == 0,
                })
                .collect()
        )
        .await
        .is_err()
    );
    db.close().await?;
    let reopened = Storage::open(path, 2).await?;
    assert_eq!(
        reopened.permission("example.test".into(), 0).await?,
        Some(true)
    );
    assert_eq!(reopened.load_session().await?.len(), 1);
    reopened.close().await?;
    Ok(())
}

#[tokio::test]
async fn zoom_round_trip_and_panel_lists_are_ordered()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let db = Storage::open(dir.path().join("browser.db"), 2).await?;
    assert_eq!(db.zoom("example.com".into()).await?, None);
    db.set_zoom("example.com".into(), 0.5).await?;
    db.set_zoom("example.com".into(), 1.0).await?;
    assert_eq!(db.zoom("example.com".into()).await?, Some(1.0));
    assert!(matches!(
        db.set_zoom("example.com".into(), 99.0).await,
        Err(StorageError::Invalid(_))
    ));

    let first = db
        .record_visit(page("https://a.test", "alpha"), 10, None)
        .await?;
    let second = db
        .record_visit(page("https://b.test", "beta"), 20, None)
        .await?;
    db.bookmark(second, "second".into(), 30).await?;
    db.bookmark(first, "first".into(), 40).await?;
    let history = db.list_history(10).await?;
    assert_eq!(
        history
            .iter()
            .map(|hit| hit.url.as_str())
            .collect::<Vec<_>>(),
        vec!["https://b.test", "https://a.test"]
    );
    let bookmarks = db.list_bookmarks(10).await?;
    assert_eq!(
        bookmarks
            .iter()
            .map(|hit| hit.title.as_str())
            .collect::<Vec<_>>(),
        vec!["first", "second"]
    );
    Ok(())
}

#[tokio::test]
async fn history_search_filters_literally_by_title_and_url()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let db = Storage::open(dir.path().join("browser.db"), 2).await?;
    db.record_visit(page("https://a.test/100%_page", "Rust guide"), 10, None)
        .await?;
    db.record_visit(page("https://b.test/other", "Cooking"), 20, None)
        .await?;
    let rust = db.search_history("rust".into(), 10).await?;
    assert_eq!(rust.len(), 1);
    assert_eq!(rust[0].url, "https://a.test/100%_page");
    let literal = db.search_history("100%_".into(), 10).await?;
    assert_eq!(literal.len(), 1);
    assert!(db.search_history("100X".into(), 10).await?.is_empty());
    assert!(db.search_history("%".into(), 10).await?.len() == 1);
    assert_eq!(db.search_history(String::new(), 10).await?.len(), 2);
    assert!(matches!(
        db.search_history("x".repeat(4097), 10).await,
        Err(StorageError::Invalid(_))
    ));
    Ok(())
}

#[tokio::test]
async fn filter_allow_round_trip_and_v5_migration()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("browser.db");
    let db = Storage::open(path.clone(), 2).await?;
    db.set_filter_allow("doubleclick.net".into(), true, 10)
        .await?;
    db.set_filter_allow("adnxs.com".into(), true, 11).await?;
    db.set_filter_allow("adnxs.com".into(), false, 12).await?;
    assert!(matches!(
        db.set_filter_allow("bad host".into(), true, 13).await,
        Err(StorageError::Invalid(_))
    ));
    drop(db);
    // Reopen: the v5 filter_allow table must survive and reject older schemas.
    let reopened = Storage::open(path.clone(), 2).await?;
    let hosts = reopened.filter_allow_list().await?;
    assert_eq!(hosts, vec!["doubleclick.net".to_string()]);
    assert!(matches!(
        Storage::open(path, 4).await,
        Err(StorageError::Schema)
    ));
    Ok(())
}

#[tokio::test]
async fn ai_settings_round_trip_v6() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("browser.db");
    let db = Storage::open(path.clone(), 2).await?;
    db.set_ai_setting("endpoint".into(), Some("https://ai.example/v1".into()))
        .await?;
    db.set_ai_setting("model".into(), Some("test-model".into()))
        .await?;
    db.set_ai_setting("key".into(), Some("sk-test".into()))
        .await?;
    db.set_ai_setting("model".into(), None).await?;
    assert!(matches!(
        db.set_ai_setting("evil".into(), Some("x".into())).await,
        Err(StorageError::Invalid(_))
    ));
    let rows = db.ai_settings().await?;
    assert_eq!(
        rows,
        vec![
            ("endpoint".to_string(), "https://ai.example/v1".to_string()),
            ("key".to_string(), "sk-test".to_string()),
        ]
    );
    drop(db);
    let reopened = Storage::open(path, 2).await?;
    assert_eq!(reopened.ai_settings().await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn session_flag_round_trip_v7() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("browser.db");
    let db = Storage::open(path.clone(), 2).await?;
    assert!(!db.session_flag().await?);
    db.set_session_flag(true).await?;
    assert!(db.session_flag().await?);
    drop(db);
    let reopened = Storage::open(path, 2).await?;
    assert!(reopened.session_flag().await?);
    reopened.set_session_flag(false).await?;
    assert!(!reopened.session_flag().await?);
    Ok(())
}

#[tokio::test]
async fn import_bookmark_upserts_page_and_bookmark()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("browser.db");
    let db = Storage::open(path.clone(), 2).await?;
    db.import_bookmark("https://a.test/".into(), "A".into(), 5)
        .await?;
    db.import_bookmark("https://a.test/".into(), "A renamed".into(), 6)
        .await?;
    db.import_bookmark("https://b.test/".into(), String::new(), 7)
        .await?;
    assert!(matches!(
        db.import_bookmark("ftp://bad.test/".into(), "x".into(), 8)
            .await,
        Err(StorageError::Invalid(_))
    ));
    assert!(matches!(
        db.import_bookmark("notaurl".into(), "x".into(), 9).await,
        Err(StorageError::Invalid(_))
    ));
    let rows = db.list_bookmarks(10).await?;
    assert_eq!(rows.len(), 2);
    let Some(renamed) = rows.iter().find(|row| row.url == "https://a.test/") else {
        return Err("renamed row missing".into());
    };
    assert_eq!(renamed.title, "A renamed");
    let Some(bookmark) = rows.iter().find(|row| row.url == "https://b.test/") else {
        return Err("b row missing".into());
    };
    assert_eq!(bookmark.title, "https://b.test/");
    Ok(())
}
