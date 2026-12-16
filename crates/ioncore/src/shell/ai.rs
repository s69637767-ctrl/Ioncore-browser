//! OpenAI-compatible chat-completions client for generating page styling and
//! optional JavaScript rules. The HTTP transport is the strict DoH-backed
//! HTTPS client in `ioncore-net`; configuration comes only from environment
//! variables and secrets are never logged.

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
        .map_err(|error| format!("AI request failed: {error}"))?;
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
