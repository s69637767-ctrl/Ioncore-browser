use ioncore_storage::{Page, Storage};

#[test]
#[ignore = "subprocess fixture, invoked by committed_wal_survives_process_exit"]
fn writer_process() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::var_os("IONCORE_CRASH_TEST_DB").ok_or("missing child db")?;
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    runtime.block_on(async {
        let db = Storage::open(path.into(), 2).await?;
        db.record_visit(
            Page {
                url: "https://crash.test".into(),
                title: "committed".into(),
                body: "recovery".into(),
            },
            42,
            Some(vec![1., 2.]),
        )
        .await?;
        // Exit with the connection still open: no Drop, SQLite close, or checkpoint.
        std::process::exit(73);
        #[allow(unreachable_code)]
        Ok::<(), ioncore_storage::StorageError>(())
    })?;
    Ok(())
}

#[tokio::test]
async fn committed_wal_survives_process_exit() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("recovery.db");
    let status = std::process::Command::new(std::env::current_exe()?)
        .args(["--ignored", "--exact", "writer_process"])
        .env("IONCORE_CRASH_TEST_DB", &path)
        .status()?;
    assert_eq!(status.code(), Some(73));
    assert!(dir.path().join("recovery.db-wal").metadata()?.len() > 0);
    let db = Storage::open(path, 2).await?;
    assert_eq!(db.recent_visits(10).await?[0].visited_at, 42);
    let hits = db.search("recovery".into(), Some(vec![1., 2.]), 10).await?;
    assert_eq!(hits.len(), 1);
    assert!((hits[0].score - 2. / 61.).abs() < 1e-9);
    db.checkpoint().await?;
    Ok(())
}
