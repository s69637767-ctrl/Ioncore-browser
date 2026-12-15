use std::{env, io, path::PathBuf};

use ioncore_net::{DohEndpoint, DohResolver};
use ioncore_storage::{
    Bookmark, Page, Result as StorageResult, SearchHit, Storage, StorageError, Visit,
};
use url::Url;

pub const EMBEDDING_DIMENSIONS: usize = 384;

pub mod shell;

pub struct Profile {
    resolver: DohResolver,
    storage: Option<Storage>,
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
        let storage = if private {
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
            Some(Storage::open(directory.join("history.db"), EMBEDDING_DIMENSIONS).await?)
        };
        Ok(Self { resolver, storage })
    }

    pub fn resolver(&self) -> &DohResolver {
        &self.resolver
    }

    pub fn is_private(&self) -> bool {
        self.storage.is_none()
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

    pub async fn close(self) -> StorageResult<()> {
        if let Some(storage) = self.storage {
            let checkpoint = storage.checkpoint().await;
            storage.close().await?;
            checkpoint?;
        }
        Ok(())
    }
}
