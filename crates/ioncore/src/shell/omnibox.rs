//! Address bar input normalization: explicit or host-like input navigates,
//! everything else becomes a DuckDuckGo search. Only HTTP(S) destinations are
//! produced.

use url::{Url, form_urlencoded};

pub const SEARCH_ENDPOINT: &str = "https://duckduckgo.com/";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Url(String),
    Search { query: String, url: String },
}

impl Target {
    pub fn url(&self) -> &str {
        match self {
            Self::Url(url) | Self::Search { url, .. } => url,
        }
    }
}

fn search(query: &str) -> Target {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    serializer.append_pair("q", query);
    let query_string = serializer.finish();
    Target::Search {
        query: query.into(),
        url: format!("{SEARCH_ENDPOINT}?{query_string}"),
    }
}

fn http_url(candidate: &str) -> Option<String> {
    let url = Url::parse(candidate).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none_or(str::is_empty)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    Some(url.into())
}

fn looks_like_host(input: &str) -> bool {
    if input.is_empty()
        || input
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
        || input.contains('@')
    {
        return false;
    }
    if input.starts_with('[') || input.starts_with("localhost") || input.starts_with("127.0.0.1") {
        return true;
    }
    match input.find(['/', '?', '#', ':']) {
        Some(end) => {
            let host = &input[..end];
            host.contains('.') && !host.starts_with('.') && !host.ends_with('.')
        }
        None => input.contains('.') && !input.starts_with('.') && !input.ends_with('.'),
    }
}

pub fn normalize(input: &str) -> Option<Target> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(http_url(trimmed).map_or_else(|| search(trimmed), Target::Url));
    }
    if looks_like_host(trimmed) {
        let candidate = format!("https://{trimmed}");
        if let Some(url) = http_url(&candidate) {
            return Some(Target::Url(url));
        }
    }
    Some(search(trimmed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_and_host_like_inputs_navigate() {
        assert_eq!(
            normalize("https://Example.COM/path?q=1#frag"),
            Some(Target::Url("https://example.com/path?q=1#frag".into()))
        );
        assert_eq!(
            normalize("  http://example.com  "),
            Some(Target::Url("http://example.com/".into()))
        );
        assert_eq!(
            normalize("example.com/docs"),
            Some(Target::Url("https://example.com/docs".into()))
        );
        assert_eq!(
            normalize("localhost:8080"),
            Some(Target::Url("https://localhost:8080/".into()))
        );
        assert_eq!(
            normalize("127.0.0.1/test"),
            Some(Target::Url("https://127.0.0.1/test".into()))
        );
    }

    #[test]
    fn queries_and_non_http_schemes_become_search() {
        assert_eq!(normalize("   "), None);
        assert_eq!(
            normalize("rust browser"),
            Some(Target::Search {
                query: "rust browser".into(),
                url: "https://duckduckgo.com/?q=rust+browser".into(),
            })
        );
        assert_eq!(
            normalize("file:///etc/passwd"),
            Some(Target::Search {
                query: "file:///etc/passwd".into(),
                url: "https://duckduckgo.com/?q=file%3A%2F%2F%2Fetc%2Fpasswd".into(),
            })
        );
        assert_eq!(
            normalize("одиночное"),
            Some(Target::Search {
                query: "одиночное".into(),
                url: "https://duckduckgo.com/?q=%D0%BE%D0%B4%D0%B8%D0%BD%D0%BE%D1%87%D0%BD%D0%BE%D0%B5"
                    .into(),
            })
        );
    }
}
