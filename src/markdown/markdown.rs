use std::collections::HashSet;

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
pub struct TocEntry {
    pub level: u8,
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RenderedMarkdown {
    pub html: String,
    pub warnings: Vec<RenderWarning>,
    pub toc: Vec<TocEntry>,
}

fn assign_heading_ids(events: &mut [Event]) -> Vec<TocEntry> {
    let mut toc: Vec<TocEntry> = Vec::new();
    let mut used = HashSet::new();

    for start in 0..events.len() {
        let Event::Start(Tag::Heading { level, .. }) = &events[start] else {
            continue;
        };
        let level = *level as u8;
        let title: String = events[start + 1..]
            .iter()
            .take_while(|event| !matches!(event, Event::End(TagEnd::Heading(_))))
            .filter_map(|event| match event {
                Event::Text(text) | Event::Code(text) => Some(text.as_ref()),
                Event::SoftBreak | Event::HardBreak => Some(" "),
                _ => None,
            })
            .collect();

        let slug: String = title
            .trim()
            .to_lowercase()
            .chars()
            .filter_map(|c| match c {
                ' ' => Some('-'),
                '-' | '_' => Some(c),
                c => c.is_alphanumeric().then_some(c),
            })
            .collect();
        // The prefix stops a heading from taking the id of an element of the app, such as a modal.
        let base = format!("h-{slug}");
        let mut unique = base.clone();
        let mut suffix = 1;
        while !used.insert(unique.clone()) {
            unique = format!("{base}-{suffix}");
            suffix += 1;
        }

        if let Event::Start(Tag::Heading { id, .. }) = &mut events[start] {
            *id = Some(CowStr::from(unique.clone()));
        }
        toc.push(TocEntry {
            level,
            id: unique,
            title,
        });
    }

    toc
}

fn parser_options() -> Options {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    options.insert(Options::ENABLE_FOOTNOTES);
    options
}

/// A heading with the same anchor as in the rendered page, at its byte range in the body.
pub(crate) struct Heading {
    pub level: u8,
    pub id: String,
    pub title: String,
    pub start: usize,
    pub end: usize,
}

pub(crate) fn headings(body: &str) -> Vec<Heading> {
    let mut events = Vec::new();
    let mut ranges = Vec::new();
    for (event, range) in Parser::new_ext(body, parser_options()).into_offset_iter() {
        if matches!(event, Event::Start(Tag::Heading { .. })) {
            ranges.push(range);
        }
        // The renderer shows inline HTML as text, so it is part of the anchor.
        events.push(match event {
            Event::InlineHtml(raw) => Event::Text(raw),
            other => other,
        });
    }
    assign_heading_ids(&mut events)
        .into_iter()
        .zip(ranges)
        .map(|(entry, range)| Heading {
            level: entry.level,
            id: entry.id,
            title: entry.title,
            start: range.start,
            end: range.end,
        })
        .collect()
}

/// Where the blocks of the top level start.
pub(crate) fn block_starts(body: &str) -> Vec<usize> {
    let mut depth = 0usize;
    let mut starts = Vec::new();
    for (event, range) in Parser::new_ext(body, parser_options()).into_offset_iter() {
        if depth == 0 && !matches!(event, Event::End(_)) {
            starts.push(range.start);
        }
        match event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    starts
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

/// Replaces complete HTML comments with a space. As in browsers, `<!-->` is already a whole comment.
fn without_comments(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find("<!--") {
        let after_open = start + "<!".len();
        let Some(end) = rest[after_open..].find("-->") else {
            break;
        };
        out.push_str(&rest[..start]);
        out.push(' ');
        rest = &rest[after_open + end + "-->".len()..];
    }
    out.push_str(rest);
    out
}

/// Detects active script markup such as `<script` tags or inline event handler
/// attributes (`onerror=`, `onclick=`, `onload=`, etc.) inside raw HTML snippets.
fn contains_script_markup(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("<script") || lower.contains("</script") {
        return true;
    }

    // Do not flag ordinary prose inside HTML comments (`<!-- ... -->`) for `on*=` attributes.
    let lower = without_comments(&lower);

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
                // `oncut` and `onend` are the shortest handlers. Less would match `once=`.
                if alpha_len >= 3 && j < bytes.len() && bytes[j] == b'=' {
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
    render_html_with(raw_markdown, rewrite_link, |_| None)
}

/// Same as [`render_html_with_links`], but also for the sources of images.
pub fn render_html_with(
    raw_markdown: &str,
    rewrite_link: impl Fn(&str) -> Option<String>,
    rewrite_image: impl Fn(&str) -> Option<String>,
) -> RenderedMarkdown {
    let (_frontmatter, body) = split_frontmatter(raw_markdown);

    let parser = Parser::new_ext(body, parser_options());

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
                let safe_dest = rewrite_image(&safe_dest).unwrap_or(safe_dest);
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

    let toc = assign_heading_ids(&mut events);

    let mut out = String::new();
    html::push_html(&mut out, events.into_iter());

    RenderedMarkdown {
        html: out,
        warnings,
        toc,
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

    fn has_script_warning(markdown: &str) -> bool {
        !render_html(markdown).warnings.is_empty()
    }

    #[test]
    fn gfm_extensions_are_enabled_and_frontmatter_is_stripped() {
        let html = render_html(
            "---\ntitle: Hidden\n---\n| a |\n| - |\n| b |\n\n~~gone~~\n\n- [x] done\n\nnote[^1]\n\n[^1]: foot\n",
        )
        .html;
        for expected in [
            "<table>",
            "<del>gone</del>",
            "type=\"checkbox\"",
            "footnote",
        ] {
            assert!(html.contains(expected), "{expected}: {html}");
        }
        assert!(!html.contains("Hidden"), "{html}");
    }

    #[test]
    fn comments_and_raw_html_are_shown_as_text() {
        for markdown in ["<!-- note -->", "text <!-- note --> text"] {
            let rendered = render_html(markdown);
            assert!(
                rendered.html.contains("&lt;!-- note --&gt;"),
                "{}",
                rendered.html
            );
            assert!(!rendered.html.contains("<!--"), "{}", rendered.html);
            assert!(rendered.warnings.is_empty());
        }
        let html = render_html("<div class=\"a\">'x' & y</div>").html;
        assert!(html.contains("visible-raw-html"), "{html}");
        assert!(!html.contains("<div"), "{html}");
    }

    #[test]
    fn active_script_content_is_neutralized_and_reported() {
        for markdown in [
            "<script>alert(1)</script>",
            "text <script>alert(1)</script>",
            "<img src=x onerror=alert(1)>",
            "text <b onclick = 'x()'>b</b>",
            "[x](javascript:alert(1))",
            "[x](JaVaScRiPt:alert(1))",
            "![x](vbscript:x)",
        ] {
            let rendered = render_html(markdown);
            assert_eq!(rendered.warnings.len(), 1, "{markdown}");
            for unsafe_part in [
                "<script",
                "<img src=x",
                "<b ",
                "=\"javascript:",
                "=\"JaVa",
                "=\"vbscript:",
            ] {
                assert!(!rendered.html.contains(unsafe_part), "{}", rendered.html);
            }
        }
    }

    #[test]
    fn code_examples_do_not_cause_a_warning() {
        for markdown in [
            "```html\n<script>alert(1)</script>\n<img onerror=x>\n```",
            "    <script>alert(1)</script>",
            "Use `<script>` or `onclick=x`.",
            "Set online = yes",
        ] {
            assert!(!has_script_warning(markdown), "{markdown}");
        }
    }

    #[test]
    fn handlers_between_two_comments_are_still_reported() {
        assert!(has_script_warning(
            "<!-- a --><img src=x onerror=alert(1)><!-- b -->"
        ));
    }

    #[test]
    fn handlers_with_short_names_are_reported() {
        assert!(has_script_warning("<input oncut=alert(1)>"));
    }

    #[test]
    fn only_safe_url_schemes_are_kept() {
        for url in [
            "https://a.dev",
            "mailto:a@b.dev",
            "../a.md",
            "a.md#x",
            "#top",
        ] {
            assert!(
                render_html(&format!("[x]({url})"))
                    .html
                    .contains(&format!("href=\"{url}\""))
            );
            assert!(
                render_html(&format!("![x]({url})"))
                    .html
                    .contains(&format!("src=\"{url}\""))
            );
        }
        for url in ["data:text/html,x", "file:///etc/passwd", "ftp://a.dev"] {
            assert!(
                !render_html(&format!("[x]({url})")).html.contains(url),
                "{url}"
            );
            assert!(
                !render_html(&format!("![x]({url})")).html.contains(url),
                "{url}"
            );
        }
    }

    #[test]
    fn link_rewriting_does_not_touch_images() {
        let html = super::render_html_with_links("[x](a.md) ![y](a.md)", |href| {
            (href == "a.md").then(|| "/doc/1".to_string())
        })
        .html;
        assert!(html.contains("href=\"/doc/1\""), "{html}");
        assert!(html.contains("src=\"a.md\""), "{html}");
    }
}
