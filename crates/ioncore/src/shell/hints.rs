//! History hints combine FTS5 text matching with the vector index through
//! `Profile::search`, using the local deterministic embedder for the query.

use crate::Profile;
use ioncore_storage::{SearchHit, StorageError};

use super::embed::embed;

pub const HINT_LIMIT: usize = 6;

pub async fn search(
    profile: &Profile,
    text: &str,
    limit: usize,
) -> Result<Vec<SearchHit>, StorageError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let limit = limit.clamp(1, 100);
    let vector = embed(trimmed);
    profile
        .search(trimmed.to_owned(), Some(vector), limit)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ioncore_storage::Page;

    async fn profile(
        directory: &std::path::Path,
        private: bool,
    ) -> Result<Profile, Box<dyn std::error::Error>> {
        Profile::open(Some(directory.to_path_buf()), private).await
    }

    #[tokio::test]
    async fn hints_search_history_with_fts_and_vectors() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let profile = profile(root.path(), false).await?;
        for (url, title, body, at) in [
            (
                "https://rust-lang.org/",
                "Rust Language",
                "systems programming",
                10,
            ),
            (
                "https://example.com/",
                "Example Domain",
                "illustrative examples",
                20,
            ),
        ] {
            profile
                .record_visit(
                    Page {
                        url: url.into(),
                        title: title.into(),
                        body: body.into(),
                    },
                    at,
                    Some(embed(title)),
                )
                .await?;
        }
        let hits = search(&profile, "Rust", HINT_LIMIT).await?;
        assert!(!hits.is_empty());
        assert_eq!(hits[0].url, "https://rust-lang.org/");
        assert!(search(&profile, "   ", HINT_LIMIT).await?.is_empty());
        let vector_hits = search(&profile, "Example", HINT_LIMIT).await?;
        assert!(
            vector_hits
                .iter()
                .any(|hit| hit.url == "https://example.com/")
        );
        profile.close().await?;
        Ok(())
    }

    #[tokio::test]
    async fn hints_fail_closed_for_private_profile() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let private = profile(root.path().join("private").as_path(), true).await?;
        assert!(search(&private, "rust", HINT_LIMIT).await.is_err());
        private.close().await?;
        Ok(())
    }
}
