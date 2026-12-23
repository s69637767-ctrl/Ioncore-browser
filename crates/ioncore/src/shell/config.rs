//! Persistent shell settings stored in `~/.config/ioncore/config`.
//!
//! The format is a small line-oriented key/value file. Values are percent
//! encoded so URLs, titles and API keys may contain any Unicode or delimiter
//! characters. Writes are atomic (temporary file + rename) and the config
//! directory/file are kept private to the user (0700/0600).

use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

const FILE_NAME: &str = "config";
const MAX_AI_VALUE_BYTES: usize = 2048;
const MAX_BOOKMARK_URL_BYTES: usize = 2048;
const MAX_BOOKMARK_LABEL_BYTES: usize = 512;
pub const MAX_BOOKMARKS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Config {
    pub search_engine: usize,
    pub ai_endpoint: Option<String>,
    pub ai_model: Option<String>,
    pub ai_key: Option<String>,
    /// `(url, label)` pairs in user-defined order.
    pub bookmarks: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LoadedConfig {
    pub config: Config,
    pub existed: bool,
}

/// Resolves the config directory from `XDG_CONFIG_HOME` or `~/.config`.
pub fn directory() -> Option<PathBuf> {
    let absolute = |name| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let base = absolute("XDG_CONFIG_HOME").or_else(|| absolute("HOME").map(|p| p.join(".config")));
    base.map(|path| path.join("ioncore"))
}

/// Loads the config without creating any files; missing or malformed files
/// yield defaults with `existed = false` / ignored entries.
pub fn load() -> LoadedConfig {
    match directory() {
        Some(directory) => load_from(&directory.join(FILE_NAME)),
        None => LoadedConfig::default(),
    }
}

pub fn load_from(path: &Path) -> LoadedConfig {
    let Ok(text) = fs::read_to_string(path) else {
        return LoadedConfig::default();
    };
    LoadedConfig {
        config: parse(&text),
        existed: true,
    }
}

pub fn ensure_directory() -> Result<(), String> {
    let directory = directory().ok_or_else(|| "no config directory available".to_owned())?;
    create_private_directory(&directory).map_err(|error| error.to_string())
}

pub fn save(config: &Config) -> Result<(), String> {
    let directory = directory().ok_or_else(|| "no config directory available".to_owned())?;
    save_to(&directory, config)
}

pub fn save_to(directory: &Path, config: &Config) -> Result<(), String> {
    create_private_directory(directory).map_err(|error| error.to_string())?;
    let target = directory.join(FILE_NAME);
    let temporary = directory.join(format!(".config.tmp-{}", std::process::id()));
    let body = serialize(config);
    let result = (|| -> io::Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(body.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, &target)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = fs::metadata(&target)?.permissions();
            permissions.set_mode(0o600);
            fs::set_permissions(&target, permissions)?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(|error| error.to_string())
}

fn create_private_directory(directory: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(directory)?.permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(directory, permissions)?;
    }
    Ok(())
}

pub fn serialize(config: &Config) -> String {
    let mut out = String::new();
    out.push_str(&format!("search_engine={}\n", config.search_engine));
    for (key, value) in [
        ("ai.endpoint", config.ai_endpoint.as_deref()),
        ("ai.model", config.ai_model.as_deref()),
        ("ai.key", config.ai_key.as_deref()),
    ] {
        if let Some(value) = value {
            out.push_str(key);
            out.push('=');
            out.push_str(&escape(value));
            out.push('\n');
        }
    }
    for (url, label) in config.bookmarks.iter().take(MAX_BOOKMARKS) {
        out.push_str("bookmark=");
        out.push_str(&escape(url));
        out.push('\t');
        out.push_str(&escape(label));
        out.push('\n');
    }
    out
}

pub fn parse(text: &str) -> Config {
    let mut config = Config::default();
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "search_engine" => {
                if let Ok(index) = value.trim().parse::<usize>() {
                    config.search_engine = index;
                }
            }
            "ai.endpoint" => {
                set_ai_value(&mut config.ai_endpoint, value, MAX_AI_VALUE_BYTES);
            }
            "ai.model" => {
                set_ai_value(&mut config.ai_model, value, MAX_AI_VALUE_BYTES);
            }
            "ai.key" => {
                set_ai_value(&mut config.ai_key, value, MAX_AI_VALUE_BYTES);
            }
            "bookmark" if config.bookmarks.len() < MAX_BOOKMARKS => {
                let Some((url, label)) = value.split_once('\t') else {
                    continue;
                };
                let url = unescape(url);
                if url.is_empty() || url.len() > MAX_BOOKMARK_URL_BYTES {
                    continue;
                }
                let mut label = unescape(label);
                if label.len() > MAX_BOOKMARK_LABEL_BYTES {
                    let mut end = 0;
                    for (offset, ch) in label.char_indices() {
                        if offset + ch.len_utf8() > MAX_BOOKMARK_LABEL_BYTES {
                            break;
                        }
                        end = offset + ch.len_utf8();
                    }
                    label.truncate(end);
                }
                config.bookmarks.push((url, label));
            }
            _ => {}
        }
    }
    config
}

fn set_ai_value(field: &mut Option<String>, value: &str, limit: usize) {
    let decoded = unescape(value);
    if decoded.is_empty() || decoded.len() > limit {
        *field = None;
    } else {
        *field = Some(decoded);
    }
}

fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn unescape(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3])
                .ok()
                .and_then(|text| u8::from_str_radix(text, 16).ok());
            if let Some(byte) = hex {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_preserves_values_and_escapes() -> Result<(), String> {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let config = Config {
            search_engine: 2,
            ai_endpoint: Some("https://ai.example/v1?x=1&y=2".into()),
            ai_model: Some("model name/with space".into()),
            ai_key: Some("sk-тест%=\n".into()),
            bookmarks: vec![
                ("https://example.test/a?b=1&c=2".into(), "Example".into()),
                ("https://история.test/".into(), "Заголовок\tс табом".into()),
            ],
        };
        save_to(root.path(), &config).map_err(|error| error.to_string())?;
        let loaded = load_from(&root.path().join(FILE_NAME));
        assert!(loaded.existed);
        assert_eq!(loaded.config, config);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(root.path())
                .map_err(|error| error.to_string())?
                .permissions()
                .mode()
                & 0o777;
            let file_mode = fs::metadata(root.path().join(FILE_NAME))
                .map_err(|error| error.to_string())?
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }
        let missing = load_from(&root.path().join("does-not-exist"));
        assert!(!missing.existed);
        assert_eq!(missing.config, Config::default());
        Ok(())
    }

    #[test]
    fn config_parser_ignores_unknown_and_oversized_lines() {
        let text = "unknown=1\r\nsearch_engine=7\nai.model=\nbookmark=%68ttps%3A%2F%2Fa.test%2F\tA%20title\nbookmark=bad\n";
        let config = parse(text);
        assert_eq!(config.search_engine, 7);
        assert_eq!(config.ai_model, None);
        assert_eq!(
            config.bookmarks,
            vec![("https://a.test/".into(), "A title".into())]
        );
    }
}
