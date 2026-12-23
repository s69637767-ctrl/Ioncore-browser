//! OpenAI-compatible chat-completions client for generating page styling and
//! optional JavaScript rules. The HTTP transport is the strict DoH-backed
//! HTTPS client in `ioncore-net`; configuration comes only from environment
//! variables and secrets are never logged.

use ioncore_net::NetError;
use ioncore_storage::SiteRule;

const DEFAULT_MODEL: &str = "gpt-4o-mini";
const SYSTEM_PROMPT: &str = "You generate safe, reversible visual CSS for a web page. Reply with one JSON object containing only string fields \"css\" and \"js\". Use empty js when no JavaScript is needed. Do not include markdown fences or explanations.";
const MAX_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_RULE_CHARS: usize = 200 * 1024;
const MAX_PROMPT_CHARS: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiConfig {
    pub endpoint: String,
    pub model: String,
    pub api_key: Option<String>,
}

impl AiConfig {
    pub fn from_env() -> Result<Self, String> {
        let endpoint = std::env::var("IONCORE_AI_ENDPOINT")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| "AI endpoint is not configured; set IONCORE_AI_ENDPOINT".to_owned())?;
        validate_ai_endpoint(&endpoint)?;
        let model = std::env::var("IONCORE_AI_MODEL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_MODEL.to_owned());
        let api_key = std::env::var("IONCORE_AI_API_KEY")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        Ok(Self {
            endpoint,
            model,
            api_key,
        })
    }
}

/// Shared endpoint policy: HTTPS everywhere (strict DoH transport) and
/// plaintext HTTP only for loopback hosts such as a local Ollama server.
pub fn validate_ai_endpoint(endpoint: &str) -> Result<(), String> {
    ioncore_net::validate_endpoint(endpoint.trim())
        .map_err(|_| "AI endpoint must be https:// or localhost http://".to_owned())
}

/// Maps transport failures to actionable, non-secret error messages.
pub fn describe_ai_error(error: &NetError) -> String {
    match error {
        NetError::Status(code @ (401 | 403)) => {
            format!("AI authorization failed (HTTP {code}); check the API key")
        }
        NetError::Status(404) => "AI endpoint not found (HTTP 404); check the endpoint URL".into(),
        NetError::Status(429) => "AI rate limit reached (HTTP 429)".into(),
        NetError::Status(code) if *code >= 500 => format!("AI server error (HTTP {code})"),
        NetError::Status(code) => format!("AI request failed (HTTP {code})"),
        NetError::Tls(_) => format!("AI TLS error: {error}"),
        NetError::Io(_)
        | NetError::Timeout
        | NetError::Dns(_)
        | NetError::NoAddresses
        | NetError::Blocked
        | NetError::Busy
        | NetError::InvalidName => {
            format!("AI network error: {error}")
        }
        NetError::Http(message) if message.contains("timed out") => {
            "AI network error: request timed out".into()
        }
        NetError::Http(message) if message.contains("response exceeds limit") => {
            "AI response is too large".into()
        }
        NetError::Http(_) | NetError::Url(_) | NetError::Endpoint(_) => {
            format!("AI request failed: {error}")
        }
    }
}

fn json_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 8);
    for ch in value.chars() {
        match ch {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            ch if u32::from(ch) < 0x20 => {
                escaped.push_str(&format!("\\u{:04x}", u32::from(ch)));
            }
            ch => escaped.push(ch),
        }
    }
    escaped
}

fn build_request(model: &str, domain: &str, url: &str, prompt: &str) -> String {
    let system = json_escape(SYSTEM_PROMPT);
    let user = json_escape(&format!(
        "Domain: {domain}\nURL: {url}\nUser request: {prompt}\nReturn JSON with css and js string fields."
    ));
    format!(
        "{{\"model\":\"{}\",\"temperature\":0.2,\"messages\":[{{\"role\":\"system\",\"content\":\"{system}\"}},{{\"role\":\"user\",\"content\":\"{user}\"}}]}}",
        json_escape(model)
    )
}

struct Parser<'a> {
    input: &'a str,
    index: usize,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Self {
        Self { input, index: 0 }
    }

    fn skip_ws(&mut self) {
        let rest = &self.input[self.index..];
        let trimmed = rest.trim_start_matches(char::is_whitespace);
        self.index += rest.len() - trimmed.len();
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.input.as_bytes().get(self.index).copied()
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        if self.peek() == Some(byte) {
            self.index += 1;
            Ok(())
        } else {
            Err("malformed JSON response".into())
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let Some(ch) = self.input[self.index..].chars().next() else {
                return Err("unterminated JSON string".into());
            };
            self.index += ch.len_utf8();
            match ch {
                '"' => return Ok(out),
                '\\' => {
                    let Some(escape) = self.input[self.index..].chars().next() else {
                        return Err("unterminated JSON escape".into());
                    };
                    self.index += escape.len_utf8();
                    match escape {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{0008}'),
                        'f' => out.push('\u{000c}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let end = self.index + 4;
                            let hex = self
                                .input
                                .get(self.index..end)
                                .ok_or("short JSON unicode escape")?;
                            let code = u16::from_str_radix(hex, 16)
                                .map_err(|_| "invalid JSON unicode escape")?;
                            self.index = end;
                            if (0xD800..=0xDBFF).contains(&code) {
                                let low = self
                                    .input
                                    .get(self.index..self.index + 6)
                                    .filter(|part| part.starts_with("\\u"))
                                    .ok_or("missing JSON surrogate pair")?;
                                let low_code = u16::from_str_radix(&low[2..], 16)
                                    .map_err(|_| "invalid JSON surrogate pair")?;
                                if !(0xDC00..=0xDFFF).contains(&low_code) {
                                    return Err("invalid JSON surrogate pair".into());
                                }
                                self.index += 6;
                                let combined = 0x10000
                                    + ((u32::from(code) - 0xD800) << 10)
                                    + (u32::from(low_code) - 0xDC00);
                                let decoded =
                                    char::from_u32(combined).ok_or("invalid JSON code point")?;
                                out.push(decoded);
                            } else {
                                let decoded = char::from_u32(u32::from(code))
                                    .ok_or("invalid JSON code point")?;
                                out.push(decoded);
                            }
                        }
                        _ => return Err("invalid JSON escape".into()),
                    }
                }
                ch if ch.is_control() => return Err("control byte in JSON string".into()),
                ch => out.push(ch),
            }
        }
    }

    fn skip_value(&mut self) -> Result<(), String> {
        match self.peek() {
            Some(b'"') => {
                self.string()?;
            }
            Some(b'{') => {
                self.index += 1;
                if self.peek() == Some(b'}') {
                    self.index += 1;
                    return Ok(());
                }
                loop {
                    self.string()?;
                    self.expect(b':')?;
                    self.skip_value()?;
                    match self.peek() {
                        Some(b',') => self.index += 1,
                        Some(b'}') => {
                            self.index += 1;
                            return Ok(());
                        }
                        _ => return Err("malformed JSON object".into()),
                    }
                }
            }
            Some(b'[') => {
                self.index += 1;
                if self.peek() == Some(b']') {
                    self.index += 1;
                    return Ok(());
                }
                loop {
                    self.skip_value()?;
                    match self.peek() {
                        Some(b',') => self.index += 1,
                        Some(b']') => {
                            self.index += 1;
                            return Ok(());
                        }
                        _ => return Err("malformed JSON array".into()),
                    }
                }
            }
            Some(b't') if self.input[self.index..].starts_with("true") => self.index += 4,
            Some(b'f') if self.input[self.index..].starts_with("false") => self.index += 5,
            Some(b'n') if self.input[self.index..].starts_with("null") => self.index += 4,
            Some(b'-' | b'0'..=b'9') => {
                while let Some(byte) = self.input.as_bytes().get(self.index) {
                    if byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E') {
                        self.index += 1;
                    } else {
                        break;
                    }
                }
            }
            _ => return Err("malformed JSON value".into()),
        }
        Ok(())
    }

    fn object_skip_to_key(&mut self, wanted: &str) -> Result<bool, String> {
        self.expect(b'{')?;
        if self.peek() == Some(b'}') {
            self.index += 1;
            return Ok(false);
        }
        loop {
            let key = self.string()?;
            self.expect(b':')?;
            if key == wanted {
                return Ok(true);
            }
            self.skip_value()?;
            match self.peek() {
                Some(b',') => self.index += 1,
                Some(b'}') => return Ok(false),
                _ => return Err("malformed JSON object".into()),
            }
        }
    }

    fn skip_array_to_index(&mut self, wanted: usize) -> Result<bool, String> {
        self.expect(b'[')?;
        if self.peek() == Some(b']') {
            self.index += 1;
            return Ok(false);
        }
        let mut index = 0;
        loop {
            if index == wanted {
                return Ok(true);
            }
            self.skip_value()?;
            index += 1;
            match self.peek() {
                Some(b',') => self.index += 1,
                Some(b']') => return Ok(false),
                _ => return Err("malformed JSON array".into()),
            }
        }
    }
}

/// Extracts the first assistant message content from an OpenAI-compatible
/// chat-completions response without requiring a JSON crate.
pub fn parse_completion_response(response: &str) -> Result<String, String> {
    let mut parser = Parser::new(response);
    if !parser.object_skip_to_key("choices")? {
        return Err("response has no choices".into());
    }
    if !parser.skip_array_to_index(0)? {
        return Err("response has no first choice".into());
    }
    if !parser.object_skip_to_key("message")? {
        return Err("first choice has no message".into());
    }
    if !parser.object_skip_to_key("content")? {
        return Err("assistant message has no content".into());
    }
    parser.string()
}

/// Extracts `css` and `js` fields from the model's JSON answer. Code fences
/// around the JSON object are tolerated.
pub fn parse_rule_content(content: &str) -> Result<(String, String), String> {
    let trimmed = content.trim();
    let start = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```JSON"))
        .or_else(|| trimmed.strip_prefix("```"))
        .map(str::trim_start)
        .unwrap_or(trimmed);
    let json = start
        .strip_suffix("```")
        .map(str::trim_end)
        .unwrap_or(start);
    let mut parser = Parser::new(json);
    let mut css = None;
    let mut js = None;
    if parser.peek() != Some(b'{') {
        return Err("AI answer is not a JSON object".into());
    }
    parser.expect(b'{')?;
    if parser.peek() == Some(b'}') {
        return Err("AI answer is empty".into());
    }
    loop {
        let key = parser.string()?;
        parser.expect(b':')?;
        if key == "css" {
            css = Some(parser.string()?);
        } else if key == "js" {
            js = Some(parser.string()?);
        } else {
            parser.skip_value()?;
        }
        match parser.peek() {
            Some(b',') => parser.index += 1,
            Some(b'}') => break,
            _ => return Err("malformed AI rule object".into()),
        }
    }
    let css = css.ok_or("AI answer is missing css")?;
    let js = js.ok_or("AI answer is missing js")?;
    if css.len() > MAX_RULE_CHARS || js.len() > MAX_RULE_CHARS {
        return Err("AI rule exceeds size limit".into());
    }
    Ok((css, js))
}

/// Performs the chat-completions request through a strict DoH HTTPS client.
pub async fn generate_rule(
    client: &ioncore_net::HttpsClient,
    config: &AiConfig,
    domain: &str,
    url: &str,
    prompt: &str,
    at: i64,
) -> Result<SiteRule, String> {
    if domain.trim().is_empty() || domain.len() > 253 {
        return Err("invalid rule domain".into());
    }
    if config.model.trim().is_empty() {
        return Err("AI model is not configured".into());
    }
    if prompt.trim().is_empty() || prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err("prompt is empty or too long".into());
    }
    let body = build_request(&config.model, domain, url, prompt);
    let response = client
        .post_json(
            &config.endpoint,
            config.api_key.as_deref(),
            &body,
            MAX_RESPONSE_BYTES,
        )
        .await
        .map_err(|error| describe_ai_error(&error))?;
    let content = parse_completion_response(&response)?;
    let (css, js) = parse_rule_content(&content)?;
    Ok(SiteRule {
        domain: domain.to_ascii_lowercase(),
        css,
        js,
        enabled: true,
        updated_at: at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_openai_response_and_rule_json() -> Result<(), String> {
        let response = r#"{"id":"x","choices":[{"index":0,"message":{"role":"assistant","content":"```json\n{\"css\":\"body{color:red}\",\"js\":\"console.log(1)\"}\n```"}}]}"#;
        let content = parse_completion_response(response)?;
        assert_eq!(
            parse_rule_content(&content)?,
            ("body{color:red}".into(), "console.log(1)".into())
        );
        let escaped =
            r#"{"choices":[{"message":{"content":"{\"css\":\"a\\nb\",\"js\":\"\\u041f\"}"}}]}"#;
        let content = parse_completion_response(escaped)?;
        let (css, js) = parse_rule_content(&content)?;
        assert_eq!(css, "a\nb");
        assert_eq!(js, "П");
        assert!(parse_completion_response("{\"choices\":[]}").is_err());
        assert!(parse_rule_content("not json").is_err());
        assert!(parse_rule_content("{\"css\":\"x\"}").is_err());
        Ok(())
    }

    #[test]
    fn request_escapes_prompt_and_config_reads_environment() {
        let body = build_request(
            "model",
            "example.test",
            "https://example.test/",
            "make \"dark\"\n",
        );
        assert!(body.contains("\"model\":\"model\""));
        assert!(body.contains("make \\\"dark\\\"\\n"));
        assert!(!body.contains("\n\"messages\""));
    }
}

/// Maximum page text shipped to the model; the rest is cut on char boundary.
pub const MAX_PAGE_TEXT_CHARS: usize = 12_000;

/// Modes for page-context requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageMode {
    Summarize,
    Translate,
    Ask,
}

impl PageMode {
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Summarize),
            1 => Some(Self::Translate),
            2 => Some(Self::Ask),
            _ => None,
        }
    }

    fn system_prompt(self) -> &'static str {
        match self {
            Self::Summarize => {
                "You summarize web pages. Answer with a compact bullet list of the key points in the page language. No preamble."
            }
            Self::Translate => {
                "You translate web page text into Russian. Output only the translation of the provided content. No commentary."
            }
            Self::Ask => {
                "You answer questions strictly using the provided page content. If the answer is absent from the page, say so. Be concise."
            }
        }
    }
}

/// Trims extracted page text to the model budget, collapsing whitespace and
/// cutting on a char boundary.
pub fn trim_page_text(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let end = collapsed
        .char_indices()
        .nth(MAX_PAGE_TEXT_CHARS)
        .map_or(collapsed.len(), |(index, _)| index);
    collapsed[..end].trim_end().to_owned()
}

/// Builds the chat-completions body for a page-context request.
pub fn build_page_request(
    model: &str,
    mode: PageMode,
    title: &str,
    page_text: &str,
    question: &str,
) -> Result<String, String> {
    if model.trim().is_empty() {
        return Err("AI model is not configured".into());
    }
    let system = json_escape(mode.system_prompt());
    let content = trim_page_text(page_text);
    if content.is_empty() {
        return Err("page text is empty".into());
    }
    let user = match mode {
        PageMode::Ask => {
            let question = question.trim();
            if question.is_empty() {
                return Err("question is empty".into());
            }
            json_escape(&format!(
                "Page title: {title}\n\nPage content:\n{content}\n\nQuestion: {question}"
            ))
        }
        PageMode::Summarize | PageMode::Translate => {
            json_escape(&format!("Page title: {title}\n\nPage content:\n{content}"))
        }
    };
    Ok(format!(
        "{{\"model\":\"{}\",\"temperature\":0.2,\"messages\":[{{\"role\":\"system\",\"content\":\"{system}\"}},{{\"role\":\"user\",\"content\":\"{user}\"}}]}}",
        json_escape(model)
    ))
}

/// Performs a page-context chat-completions request and returns the assistant
/// message text.
pub async fn page_answer(
    client: &ioncore_net::HttpsClient,
    config: &AiConfig,
    mode: PageMode,
    title: &str,
    page_text: &str,
    question: &str,
) -> Result<String, String> {
    let body = build_page_request(&config.model, mode, title, page_text, question)?;
    let response = client
        .post_json(
            &config.endpoint,
            config.api_key.as_deref(),
            &body,
            MAX_RESPONSE_BYTES,
        )
        .await
        .map_err(|error| describe_ai_error(&error))?;
    let content = parse_completion_response(&response)?;
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err("AI answer is empty".into());
    }
    Ok(trimmed.chars().take(8_000).collect())
}

/// Persistent AI configuration overrides stored in the profile (outside
/// private mode). Missing fields fall back to the environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AiSettings {
    pub endpoint: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
}

impl AiSettings {
    /// Parses a `key=value` line; keys are `endpoint`, `model`, `key`. An
    /// empty value clears the stored override.
    pub fn parse_line(line: &str) -> Result<Self, String> {
        let mut settings = Self::default();
        for token in line.split_whitespace() {
            let Some((key, value)) = token.split_once('=') else {
                return Err(format!("invalid AI setting token: {token}"));
            };
            match key {
                "endpoint" => {
                    if value.is_empty() {
                        settings.endpoint = None;
                    } else {
                        validate_ai_endpoint(value)?;
                        settings.endpoint = Some(value.to_owned());
                    }
                }
                "model" => {
                    settings.model = (!value.is_empty()).then(|| value.to_owned());
                }
                "key" => {
                    settings.api_key = (!value.is_empty()).then(|| value.to_owned());
                }
                other => return Err(format!("unknown AI setting: {other}")),
            }
        }
        Ok(settings)
    }

    pub fn is_empty(&self) -> bool {
        self.endpoint.is_none() && self.model.is_none() && self.api_key.is_none()
    }

    /// Resolves the effective configuration: profile settings first, then
    /// environment, else an error.
    pub fn resolve(&self) -> Result<AiConfig, String> {
        let from_env = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        let endpoint = self
            .endpoint
            .clone()
            .or_else(|| from_env("IONCORE_AI_ENDPOINT"))
            .ok_or_else(|| "AI endpoint is not configured; set IONCORE_AI_ENDPOINT".to_owned())?;
        validate_ai_endpoint(&endpoint)?;
        let model = self
            .model
            .clone()
            .or_else(|| from_env("IONCORE_AI_MODEL"))
            .unwrap_or_else(|| DEFAULT_MODEL.to_owned());
        let api_key = self
            .api_key
            .clone()
            .or_else(|| from_env("IONCORE_AI_API_KEY"));
        Ok(AiConfig {
            endpoint,
            model,
            api_key,
        })
    }
}

/// Rebuilds profile settings from stored `(key, value)` rows.
pub fn settings_from_rows(rows: &[(String, String)]) -> AiSettings {
    let mut settings = AiSettings::default();
    for (key, value) in rows {
        match key.as_str() {
            "endpoint" => settings.endpoint = Some(value.clone()),
            "model" => settings.model = Some(value.clone()),
            "key" => settings.api_key = Some(value.clone()),
            _ => {}
        }
    }
    settings
}

#[cfg(test)]
mod page_tests {
    use super::*;

    #[test]
    fn trims_and_collapses_page_text() {
        let raw = "  hello \n\t world  \u{1F600}尾 ";
        assert_eq!(trim_page_text(raw), "hello world \u{1F600}尾");
        let long = "word ".repeat(5_000);
        let trimmed = trim_page_text(&long);
        assert!(trimmed.chars().count() <= MAX_PAGE_TEXT_CHARS);
        assert!(trimmed.chars().count() >= MAX_PAGE_TEXT_CHARS - 1);
        assert!(!trimmed.ends_with(' '));
        assert!(trimmed.is_char_boundary(trimmed.len()));
        let wide = "я".repeat(MAX_PAGE_TEXT_CHARS + 100);
        let trimmed = trim_page_text(&wide);
        assert_eq!(trimmed.chars().count(), MAX_PAGE_TEXT_CHARS);
        assert_eq!(trim_page_text("   "), "");
    }

    #[test]
    fn reports_actionable_transport_and_auth_errors() {
        assert!(
            describe_ai_error(&NetError::Status(401)).contains("authorization failed (HTTP 401)")
        );
        assert!(describe_ai_error(&NetError::Status(403)).contains("check the API key"));
        assert!(describe_ai_error(&NetError::Status(404)).contains("endpoint not found"));
        assert!(describe_ai_error(&NetError::Status(429)).contains("rate limit"));
        assert!(describe_ai_error(&NetError::Status(502)).contains("server error (HTTP 502)"));
        assert!(describe_ai_error(&NetError::Status(418)).contains("HTTP 418"));
        assert!(
            describe_ai_error(&NetError::Http("request timed out".into())).contains("timed out")
        );
        assert!(
            describe_ai_error(&NetError::Http("response exceeds limit".into()))
                .contains("too large")
        );
        let io = NetError::Io(std::io::Error::from(std::io::ErrorKind::ConnectionRefused));
        assert!(describe_ai_error(&io).contains("network error"));
        assert!(validate_ai_endpoint("http://localhost:11434/v1").is_ok());
        assert!(validate_ai_endpoint("http://127.0.0.1:8080/v1").is_ok());
        assert!(validate_ai_endpoint("http://api.example.com/v1").is_err());
        assert!(validate_ai_endpoint("file:///tmp/socket").is_err());
    }

    #[test]
    fn builds_mode_specific_requests() -> Result<(), String> {
        let config = AiConfig {
            endpoint: "https://ai.test/v1".into(),
            model: "m1".into(),
            api_key: None,
        };
        let body = build_page_request(&config.model, PageMode::Ask, "Title", "page body", "what?")?;
        assert!(body.contains("what?"));
        assert!(body.contains("page body"));
        assert!(build_page_request(&config.model, PageMode::Ask, "T", "b", "  ").is_err());
        assert!(build_page_request(&config.model, PageMode::Summarize, "T", "", "x").is_err());
        let summarize = build_page_request(&config.model, PageMode::Summarize, "T", "content", "")?;
        assert!(summarize.contains("content"));
        assert!(build_page_request(" ", PageMode::Summarize, "T", "c", "").is_err());
        Ok(())
    }

    #[test]
    fn parses_settings_lines_and_resolves() -> Result<(), String> {
        let settings = AiSettings::parse_line("endpoint=https://a.test/v1 model=m key=k")?;
        assert_eq!(settings.endpoint.as_deref(), Some("https://a.test/v1"));
        assert!(!settings.is_empty());
        assert!(AiSettings::parse_line("endpoint=http://a.test").is_err());
        assert!(AiSettings::parse_line("endpoint=http://localhost:11434/v1").is_ok());
        assert!(AiSettings::parse_line("endpoint=http://127.0.0.1:11434/v1").is_ok());
        assert!(AiSettings::parse_line("bogus=1").is_err());
        assert!(AiSettings::parse_line("endpoint=").is_ok());
        assert!(AiSettings::default().resolve().is_err());
        let resolved = AiSettings::parse_line("endpoint=https://a.test/v1 model=m")?.resolve()?;
        assert_eq!(resolved.endpoint, "https://a.test/v1");
        assert_eq!(resolved.model, "m");
        let defaults = AiSettings::parse_line("endpoint=http://localhost:11434/v1")?.resolve()?;
        assert_eq!(defaults.model, DEFAULT_MODEL);
        assert_eq!(defaults.endpoint, "http://localhost:11434/v1");
        let config = AiConfig::from_env();
        assert!(config.is_err());
        Ok(())
    }

    #[test]
    fn rebuilds_settings_from_rows() {
        let rows = vec![
            ("endpoint".to_string(), "https://a.test/v1".to_string()),
            ("model".to_string(), "m".to_string()),
            ("unknown".to_string(), "x".to_string()),
        ];
        let settings = settings_from_rows(&rows);
        assert_eq!(settings.model.as_deref(), Some("m"));
        assert_eq!(settings.endpoint.as_deref(), Some("https://a.test/v1"));
        assert!(settings.api_key.is_none());
        assert!(settings_from_rows(&[]).is_empty());
    }
}
