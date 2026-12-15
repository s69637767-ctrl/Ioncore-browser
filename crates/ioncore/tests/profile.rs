use std::{fs, path::Path, process::Command};

use ioncore::{EMBEDDING_DIMENSIONS, Profile};
use ioncore_storage::Page;
use rusqlite::{Connection, OpenFlags};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn page(name: &str) -> Page {
    Page {
        url: format!("https://{name}.test/"),
        title: name.into(),
        body: format!("Article about {name}"),
    }
}

fn embedding(first: f32) -> Vec<f32> {
    let mut vector = vec![0.0; EMBEDDING_DIMENSIONS];
    vector[0] = first;
    vector
}

fn check(directory: &Path, private: bool) -> Result<String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ioncore"));
    command
        .arg("--profile-check")
        .arg("--profile")
        .arg(directory);
    if private {
        command.arg("--private");
    }
    let output = command.env_remove("RUST_LOG").output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

async fn populate(directory: &Path) -> Result {
    let profile = Profile::open(Some(directory.into()), false).await?;
    assert!(!profile.is_private());
    assert!(profile.recent_visits(2).await?.is_empty());
    profile
        .record_visit(page("first"), 10, Some(embedding(6.0)))
        .await?;
    let second = profile
        .record_visit(page("second"), 20, Some(embedding(0.5)))
        .await?;
    profile.bookmark(second, "reading".into(), 30).await?;
    assert!(directory.join("history.db-wal").metadata()?.len() > 0);
    let connection = Connection::open_with_flags(
        directory.join("history.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let mode: String = connection.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    assert_eq!(mode, "wal");
    drop(connection);
    verify_data(&profile).await?;
    profile.close().await?;
    Ok(())
}

async fn verify_data(profile: &Profile) -> Result {
    let visits = profile.recent_visits(10).await?;
    assert_eq!(visits.len(), 2);
    assert_eq!((visits[0].visited_at, visits[1].visited_at), (20, 10));
    let bookmarks = profile.bookmarks(10).await?;
    assert_eq!(bookmarks.len(), 1);
    assert_eq!(bookmarks[0].page_id, visits[0].page_id);
    assert_eq!(bookmarks[0].label, "reading");
    assert_eq!(bookmarks[0].created_at, 30);
    let hits = profile
        .search(String::new(), Some(embedding(0.0)), 2)
        .await?;
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].id, visits[0].page_id);
    assert_eq!(hits[0].url, "https://second.test/");
    assert_eq!(hits[1].title, "first");
    let nearest = profile
        .search(String::new(), Some(embedding(5.9)), 1)
        .await?;
    assert_eq!(nearest[0].id, visits[1].page_id);
    let text = profile.search("second".into(), None, 2).await?;
    assert_eq!(text.len(), 1);
    assert_eq!(text[0].id, bookmarks[0].page_id);
    Ok(())
}

#[tokio::test]
async fn wal_history_bookmarks_and_vectors_survive_process_restart() -> Result {
    const CHILD: &str = "IONCORE_PROFILE_WRITER_TEST_DIR";
    if let Some(directory) = std::env::var_os(CHILD) {
        return populate(Path::new(&directory)).await;
    }
    let root = tempfile::tempdir()?;
    let directory = root.path().join("test profile");
    assert_eq!(
        check(&directory, false)?,
        "history=false bookmarks=false vectors=false"
    );
    assert!(directory.join("history.db").is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(directory.metadata()?.permissions().mode() & 0o077, 0);
    }
    let writer = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "wal_history_bookmarks_and_vectors_survive_process_restart",
        ])
        .env(CHILD, &directory)
        .status()?;
    assert!(writer.success());
    assert_eq!(
        check(&directory, false)?,
        "history=true bookmarks=true vectors=true"
    );
    let reopened = Profile::open(Some(directory), false).await?;
    verify_data(&reopened).await?;
    reopened.close().await?;
    Ok(())
}

async fn verify_private(directory: &Path, watched: &Path) -> Result {
    #[cfg(target_os = "linux")]
    let watch = {
        use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
        let fd = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC)?;
        inotify::add_watch(&fd, watched, WatchFlags::ALL_EVENTS)?;
        fd
    };
    #[cfg(not(target_os = "linux"))]
    let _ = watched;
    assert_eq!(check(directory, true)?, "private profile, storage disabled");
    let private = Profile::open(Some(directory.into()), true).await?;
    assert!(private.is_private());
    assert!(private.recent_visits(10).await.is_err());
    assert!(private.bookmarks(10).await.is_err());
    assert!(
        private
            .search("first".into(), Some(embedding(6.0)), 1)
            .await
            .is_err()
    );
    assert!(
        private
            .record_visit(page("private"), 40, Some(embedding(1.0)))
            .await
            .is_err()
    );
    assert!(private.bookmark(1, "private".into(), 50).await.is_err());
    private.close().await?;
    #[cfg(target_os = "linux")]
    {
        let mut buffer = [std::mem::MaybeUninit::uninit(); 512];
        let mut events = rustix::fs::inotify::Reader::new(watch, &mut buffer);
        assert!(matches!(events.next(), Err(rustix::io::Errno::AGAIN)));
    }
    Ok(())
}

#[tokio::test]
async fn private_skips_directory_creation() -> Result {
    let root = tempfile::tempdir()?;
    verify_private(&root.path().join("absent/profile"), root.path()).await?;
    assert!(fs::read_dir(root.path())?.next().is_none());
    Ok(())
}

#[tokio::test]
async fn private_cannot_open_or_change_existing_history() -> Result {
    let root = tempfile::tempdir()?;
    let directory = root.path().join("existing");
    populate(&directory).await?;
    let db = directory.join("history.db");
    let before = fs::read(&db)?;
    verify_private(&directory, &directory).await?;
    assert_eq!(fs::read_dir(&directory)?.count(), 1);
    assert_eq!(fs::read(db)?, before);
    let profile = Profile::open(Some(directory), false).await?;
    verify_data(&profile).await?;
    profile.close().await?;
    Ok(())
}

#[tokio::test]
async fn invalid_profile_and_ineligible_urls_fail_closed() -> Result {
    let root = tempfile::tempdir()?;
    let directory = root.path().join("file");
    fs::write(&directory, b"not a directory")?;
    assert!(Profile::open(Some(directory.clone()), false).await.is_err());
    assert_eq!(
        check(&directory, true)?,
        "private profile, storage disabled"
    );
    let profile = Profile::open(Some(root.path().join("normal")), false).await?;
    for url in [
        "data:,x",
        "file:///tmp/test",
        "https://user@site.test/",
        "invalid",
    ] {
        let denied = Page {
            url: url.into(),
            ..page("denied")
        };
        assert!(profile.record_visit(denied, 1, None).await.is_err());
    }
    assert!(profile.recent_visits(1).await?.is_empty());
    profile.close().await?;
    Ok(())
}
