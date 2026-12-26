use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd, html};
use serde::Serialize;

use crate::document::split_frontmatter;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderWarningCode {
    ScriptContentDetected,
}

#[derive(Debug, Clone, Serialize)]
pub struct RenderWarning {
    pub code: RenderWarningCode,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RenderedMarkdown {
    pub html: String,
    pub warnings: Vec<RenderWarning>,
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

fn normalize_url_scheme(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_ascii_whitespace() && !c.is_ascii_control())
        .flat_map(char::to_lowercase)
        .collect()
}

fn sanitize_url(raw: &str, script_warning: &mut bool) -> String {
    let norm = normalize_url_scheme(raw);
    if norm.starts_with("javascript:") || norm.starts_with("vbscript:") {
        *script_warning = true;
        return "#blocked-unsafe-url".to_string();
    }
    if norm.starts_with("data:") {
        return "#blocked-unsafe-url".to_string();
    }

    // Permit http, https, mailto, anchors, and relative URLs
    if norm.starts_with("http://")
        || norm.starts_with("https://")
        || norm.starts_with("mailto:")
        || norm.starts_with('#')
        || norm.starts_with('/')
        || norm.starts_with("./")
        || norm.starts_with("../")
    {
        return raw.to_string();
    }

    // Relative path without scheme (no ':' before first '/', '?', or '#')
    let first_delim = norm.find(['/', '?', '#']).unwrap_or(norm.len());
    if !norm[..first_delim].contains(':') {
        return raw.to_string();
    }

    "#blocked-unsafe-url".to_string()
}

fn is_external_url(url: &str) -> bool {
    let norm = normalize_url_scheme(url);
    ["http:", "https:", "mailto:", "//"]
        .iter()
        .any(|prefix| norm.starts_with(prefix))
}

/// Detects active script markup such as `<script` tags or inline event handler
/// attributes (`onerror=`, `onclick=`, `onload=`, etc.) inside raw HTML snippets.
fn contains_script_markup(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("<script") || lower.contains("</script") {
        return true;
    }

    // Do not flag ordinary prose inside HTML comments (`<!-- ... -->`) for `on*=` attributes.
    let trimmed = lower.trim_start();
    if trimmed.starts_with("<!--") && trimmed.trim_end().ends_with("-->") {
        return false;
    }

    // Scan for HTML tag attributes starting with `on` followed by ASCII letters and `=`
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'o' && i + 3 < bytes.len() && bytes[i + 1] == b'n' {
            let preceded_by_boundary = i == 0
                || matches!(
                    bytes[i - 1],
                    b' ' | b'\t' | b'\n' | b'\r' | b'/' | b'"' | b'\''
                );
            if preceded_by_boundary {
                let mut j = i + 2;
                let mut alpha_len = 0;
                while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
                    j += 1;
                    alpha_len += 1;
                }
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if alpha_len >= 4 && j < bytes.len() && bytes[j] == b'=' {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

/// Shared standard GFM renderer used by both Local Live View and `POST /api/preview`.
///
/// Guarantees:
/// - Leading YAML frontmatter is stripped.
/// - All HTML comments (`<!-- ... -->`) and raw HTML are escaped and rendered visibly.
/// - Active script markup (`<script>`, inline `on*=`, `javascript:`/`vbscript:` URLs) outside
///   code blocks/inline code is neutralized and reported in `warnings`.
pub fn render_html(raw_markdown: &str) -> RenderedMarkdown {
    render_html_with_links(raw_markdown, |_| None)
}

/// Same as [`render_html`], but lets the caller replace link destinations, because
/// only the server knows which URL a local file is served from.
pub fn render_html_with_links(
    raw_markdown: &str,
    rewrite_link: impl Fn(&str) -> Option<String>,
) -> RenderedMarkdown {
    let (_frontmatter, body) = split_frontmatter(raw_markdown);

    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    options.insert(Options::ENABLE_FOOTNOTES);

    let parser = Parser::new_ext(body, options);

    let mut script_warning = false;
    let mut warnings = Vec::new();
    let mut events = Vec::new();

    for event in parser {
        match event {
            Event::Html(raw) => {
                if contains_script_markup(&raw) {
                    script_warning = true;
                }
                let trimmed = raw.trim_end_matches(['\r', '\n']);
                if !trimmed.is_empty() {
                    let escaped = escape_html(trimmed);
                    events.push(Event::Html(CowStr::Boxed(
                        format!(r#"<p class="visible-raw-html">{escaped}</p>"#).into_boxed_str(),
                    )));
                }
            }
            Event::InlineHtml(raw) => {
                if contains_script_markup(&raw) {
                    script_warning = true;
                }
                // Convert inline HTML to plain text so pulldown_cmark escapes it visibly inline.
                events.push(Event::Text(raw));
            }
            Event::Start(Tag::Link {
                dest_url, title, ..
            }) => {
                let safe_dest = sanitize_url(&dest_url, &mut script_warning);
                let safe_dest = rewrite_link(&safe_dest).unwrap_or(safe_dest);
                let escaped_href = escape_html(&safe_dest);
                let title_attr = if title.is_empty() {
                    String::new()
                } else {
                    let escaped_title = escape_html(&title);
                    format!(r#" title="{escaped_title}""#)
                };
                let open_tag = if is_external_url(&safe_dest) {
                    format!(
                        r#"<a href="{escaped_href}"{title_attr} target="_blank" rel="noopener noreferrer">"#
                    )
                } else {
                    format!(r#"<a href="{escaped_href}"{title_attr}>"#)
                };
                events.push(Event::Html(CowStr::Boxed(open_tag.into_boxed_str())));
            }
            Event::End(TagEnd::Link) => {
                events.push(Event::Html(CowStr::Borrowed("</a>")));
            }
            Event::Start(Tag::Image {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                let safe_dest = sanitize_url(&dest_url, &mut script_warning);
                events.push(Event::Start(Tag::Image {
                    link_type,
                    dest_url: CowStr::Boxed(safe_dest.into_boxed_str()),
                    title,
                    id,
                }));
            }
            other => events.push(other),
        }
    }

    if script_warning {
        warnings.push(RenderWarning {
            code: RenderWarningCode::ScriptContentDetected,
            message: "This document contains script tags, inline event handlers, or unsafe link schemes outside code blocks. The content has been escaped/neutralized and was not executed.".to_string(),
        });
    }

    let mut out = String::new();
    html::push_html(&mut out, events.into_iter());

    RenderedMarkdown {
        html: out,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::render_html;

    #[test]
    fn only_external_links_open_in_a_new_tab() {
        let new_tab = |href: &str| {
            render_html(&format!("[x]({href})"))
                .html
                .contains(r#"target="_blank""#)
        };
        for href in [
            "https://a.dev",
            "HTTP://a.dev",
            "//a.dev/x",
            "mailto:a@b.dev",
        ] {
            assert!(new_tab(href), "{href}");
        }
        for href in ["../notes.md", "missing.md", "/projects/p/doc/d", "#top"] {
            assert!(!new_tab(href), "{href}");
        }
    }
}
