//! Netscape bookmark HTML import/export, compatible with Firefox and
//! Chromium files. Parsing is deliberately tolerant: only `<a href=...>`
//! anchors inside the document are collected, nesting and unknown tags are
//! ignored.

/// Generates a Netscape bookmarks HTML document from `(url, label)` rows.
pub fn export_netscape(rows: &[(String, String)]) -> String {
    let mut out = String::with_capacity(256 + rows.len() * 96);
    out.push_str("<!DOCTYPE NETSCAPE-Bookmark-file-1>\n");
    out.push_str("<!-- Saved by ioncore -->\n");
    out.push_str("<META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n");
    out.push_str("<TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n");
    for (url, label) in rows {
        let text = escape_html(if label.trim().is_empty() { url } else { label });
        out.push_str("    <DT><A HREF=\"");
        out.push_str(&escape_html(url));
        out.push_str("\">");
        out.push_str(&text);
        out.push_str("</A>\n");
    }
    out.push_str("</DL><p>\n");
    out
}

/// Parses `<a href>` entries from a Netscape bookmarks file.
pub fn parse_netscape(html: &str) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    let lower = html.to_ascii_lowercase();
    let mut search = 0usize;
    while let Some(anchor) = lower[search..].find("<a") {
        let tag_start = search + anchor;
        let Some(tag_end) = lower[tag_start..].find('>') else {
            break;
        };
        let tag_end = tag_start + tag_end + 1;
        let tag = &lower[tag_start..tag_end];
        let href = attribute(tag, "href");
        search = tag_end;
        let Some(url) = href else {
            continue;
        };
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            continue;
        }
        // Label text runs until the closing anchor tag.
        let label_end = lower[tag_end..]
            .find("</a>")
            .map_or(tag_end, |offset| tag_end + offset);
        let label = unescape_html(html[tag_end..label_end].trim());
        rows.push((url, label));
    }
    rows
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let pattern = format!("{name}=");
    let position = tag.find(&pattern)?;
    let rest = &tag[position + pattern.len()..];
    let quote = rest.chars().next()?;
    let value = if quote == '"' || quote == '\'' {
        let end = rest[1..].find(quote)? + 1;
        &rest[1..end]
    } else {
        let end = rest.find([' ', '>']).unwrap_or(rest.len());
        &rest[..end]
    };
    Some(unescape_html(value))
}

fn escape_html(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            ch => out.push(ch),
        }
    }
    out
}

fn unescape_html(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(position) = rest.find('&') {
        out.push_str(&rest[..position]);
        let tail = &rest[position..];
        if let Some(end) = tail.find(';') {
            match &tail[1..end] {
                "amp" => out.push('&'),
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "quot" => out.push('"'),
                "apos" => out.push('\''),
                "nbsp" => out.push(' '),
                _ => out.push_str(&tail[..=end]),
            }
            rest = &tail[end + 1..];
        } else {
            out.push('&');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_firefox_style_document() {
        let rows = vec![
            ("https://example.com/".to_string(), "Example".to_string()),
            (
                "https://rust-lang.org/".to_string(),
                "Rust & Systems".to_string(),
            ),
        ];
        let html = export_netscape(&rows);
        assert!(html.starts_with("<!DOCTYPE NETSCAPE-Bookmark-file-1>"));
        let parsed = parse_netscape(&html);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].0, "https://example.com/");
        assert_eq!(parsed[0].1, "Example");
        assert_eq!(parsed[1].1, "Rust & Systems");
    }

    #[test]
    fn parses_real_browser_export() {
        let html = r#"<!DOCTYPE NETSCAPE-Bookmark-file-1>
<META HTTP-EQUIV="Content-Type" CONTENT="text/html; charset=UTF-8">
<DL><p>
    <DT><H3>Folder</H3>
    <DL><p>
        <DT><A HREF="https://a.test/x?a=1&amp;b=2" ADD_DATE="123">A &lt;deep&gt;</A>
        <DT><A HREF="ftp://ignored.test/">skip non-http</A>
        <DT><A>no href</A>
    </DL><p>
</DL><p>"#;
        let parsed = parse_netscape(html);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, "https://a.test/x?a=1&b=2");
        assert_eq!(parsed[0].1, "A <deep>");
    }

    #[test]
    fn empty_label_falls_back_to_url_and_export_escapes() {
        let rows = vec![("https://e.test/".to_string(), String::new())];
        let html = export_netscape(&rows);
        assert!(html.contains("\">https://e.test/</A>"));
        assert_eq!(parse_netscape(&html)[0].1, "https://e.test/");
        let evil = vec![(
            "https://e.test/\"onclick=\"x".to_string(),
            "<script>".to_string(),
        )];
        let html = export_netscape(&evil);
        assert!(html.contains("&quot;onclick=&quot;x"));
        assert!(!html.contains("<script>"));
        assert_eq!(parse_netscape(&html)[0].0, "https://e.test/\"onclick=\"x");
    }
}
