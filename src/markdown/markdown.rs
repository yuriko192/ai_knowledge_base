use std::{collections::HashSet, ops::Range};

use pulldown_cmark::{CowStr, Event, Tag, TagEnd, html};
use serde::Serialize;

use super::{
    cfm::{self, Align, CfmEvent, ContainerAttributes, ContainerKind},
    table::TableToken,
};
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

fn assign_heading_ids(events: &mut [(CfmEvent, Range<usize>)]) -> Vec<TocEntry> {
    let mut toc: Vec<TocEntry> = Vec::new();
    let mut used = HashSet::new();

    for start in 0..events.len() {
        let CfmEvent::Markdown(Event::Start(Tag::Heading { level, .. })) = &events[start].0 else {
            continue;
        };
        let level = *level as u8;
        let title: String = events[start + 1..]
            .iter()
            .map(|(event, _)| event)
            .take_while(|event| {
                !matches!(event, CfmEvent::Markdown(Event::End(TagEnd::Heading(_))))
            })
            .filter_map(|event| match event {
                // The renderer shows other inline HTML as text, so it is part of the anchor.
                CfmEvent::Markdown(
                    Event::Text(text) | Event::Code(text) | Event::InlineHtml(text),
                ) => Some(text.as_ref()),
                CfmEvent::Markdown(Event::SoftBreak | Event::HardBreak) => Some(" "),
                other => other.label(),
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

        if let CfmEvent::Markdown(Event::Start(Tag::Heading { id, .. })) = &mut events[start].0 {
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

/// A heading with the same anchor as in the rendered page, at its byte range in the body.
pub(crate) struct Heading {
    pub level: u8,
    pub id: String,
    pub title: String,
    pub start: usize,
    pub end: usize,
}

pub(crate) fn headings(body: &str) -> Vec<Heading> {
    let mut events = cfm::parse(body).events;
    let toc = assign_heading_ids(&mut events);
    let ranges = events.iter().filter_map(|(event, range)| {
        matches!(event, CfmEvent::Markdown(Event::Start(Tag::Heading { .. }))).then_some(range)
    });
    toc.into_iter()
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

/// Where the blocks of the top level start. A container line is a block of its own.
pub(crate) fn block_starts(body: &str) -> Vec<usize> {
    let mut depth = 0usize;
    let mut starts = Vec::new();
    for (event, range) in cfm::parse(body).events {
        if depth == 0 && !matches!(event, CfmEvent::Markdown(Event::End(_))) {
            starts.push(range.start);
        }
        match event {
            CfmEvent::Markdown(Event::Start(_)) => depth += 1,
            CfmEvent::Markdown(Event::End(_)) => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    starts
}

pub(super) fn escape_html(input: &str) -> String {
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

type Rewrite<'a> = &'a dyn Fn(&str) -> Option<String>;

/// What Jira or Confluence calls the target of a card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardLabel {
    pub title: String,
    pub status: Option<String>,
    pub color: &'static str,
}

/// The text of a caption, with each link as `(text, address)`. Nothing else is formatted in it.
pub(crate) fn caption_parts(caption: &str) -> Vec<(String, Option<String>)> {
    let mut parts: Vec<(String, Option<String>)> = Vec::new();
    let mut plain = String::new();
    let mut rest = caption;
    while let Some(c) = rest.chars().next() {
        if let Some(after) = rest.strip_prefix('\\')
            && let Some(next) = after.chars().next().filter(|c| "\\[]".contains(*c))
        {
            plain.push(next);
            rest = &after[next.len_utf8()..];
            continue;
        }
        if let Some((text, address, length)) = caption_link(rest) {
            if !plain.is_empty() {
                parts.push((std::mem::take(&mut plain), None));
            }
            parts.push((text, Some(address)));
            rest = &rest[length..];
            continue;
        }
        plain.push(c);
        rest = &rest[c.len_utf8()..];
    }
    if !plain.is_empty() {
        parts.push((plain, None));
    }
    parts
}

fn caption_link(input: &str) -> Option<(String, String, usize)> {
    let inner = input.strip_prefix('[')?;
    let mut text = String::new();
    let mut chars = inner.char_indices();
    let close = loop {
        match chars.next()? {
            (_, '\\') => text.push(chars.next()?.1),
            (at, ']') => break at,
            (_, '[') => return None,
            (_, c) => text.push(c),
        }
    };
    let target = inner[close + 1..].strip_prefix('(')?;
    let end = target.find(')')?;
    let address = &target[..end];
    if text.is_empty() || address.is_empty() || address.contains(char::is_whitespace) {
        return None;
    }
    Some((text, address.to_string(), 1 + close + 2 + end + 1))
}

/// What only the server knows about the place of a document.
#[derive(Default)]
pub struct RenderContext<'a> {
    pub rewrite_link: Option<Rewrite<'a>>,
    pub rewrite_image: Option<Rewrite<'a>>,
    /// For example `https://acme.atlassian.net`.
    pub jira_site: Option<String>,
    /// The title and status for the address of an issue or page.
    pub card: Option<Card<'a>>,
}

type Card<'a> = &'a dyn Fn(&str) -> Option<CardLabel>;

/// Shared renderer used by both Local Live View and `POST /api/preview`.
///
/// Guarantees:
/// - Leading YAML frontmatter is stripped.
/// - HTML comments (`<!-- ... -->`) and raw HTML are escaped and rendered visibly. The only HTML
///   that is drawn are complete tables and a few formatting tags, both written again from a list.
/// - Active script markup (`<script>`, inline `on*=`, `javascript:`/`vbscript:` URLs) outside
///   code blocks/inline code is neutralized and reported in `warnings`.
pub fn render_html(raw_markdown: &str) -> RenderedMarkdown {
    render_html_with(raw_markdown, &RenderContext::default())
}

pub fn render_html_with(raw_markdown: &str, context: &RenderContext) -> RenderedMarkdown {
    let (_frontmatter, body) = split_frontmatter(raw_markdown);
    let cfm::Document {
        mut events,
        checked,
    } = cfm::parse(body);
    let toc = assign_heading_ids(&mut events);

    let mut writer = Writer {
        context,
        toc: &toc,
        script_warning: checked.iter().any(|source| contains_script_markup(source)),
        out: Vec::with_capacity(events.len()),
        links: 0,
    };
    writer.write(events.into_iter().map(|(event, _)| event).collect());

    let mut warnings = Vec::new();
    if writer.script_warning {
        warnings.push(RenderWarning {
            code: RenderWarningCode::ScriptContentDetected,
            message: "This document contains script tags, inline event handlers, or unsafe link schemes outside code blocks. The content has been escaped/neutralized and was not executed.".to_string(),
        });
    }

    let mut out = String::new();
    html::push_html(&mut out, writer.out.into_iter());

    RenderedMarkdown {
        html: out,
        warnings,
        toc,
    }
}

/// The `class` and `style` of an element that can have its own width.
fn sized(classes: &str, width: Option<u32>) -> String {
    match width {
        Some(width) => format!(r#" class="{classes} cfm-sized" style="--cfm-width:{width}px""#),
        None => format!(r#" class="{classes}""#),
    }
}

fn container_start(
    kind: ContainerKind,
    title: Option<&str>,
    attributes: &ContainerAttributes,
) -> String {
    let width = attributes.width.as_deref().and_then(|w| w.parse().ok());
    let title = title.map(escape_html);
    let (name, label) = match kind {
        ContainerKind::Info => ("info", "Info"),
        ContainerKind::Note => ("note", "Note"),
        ContainerKind::Success => ("success", "Success"),
        ContainerKind::Warning => ("warning", "Warning"),
        ContainerKind::Error => ("error", "Error"),
        ContainerKind::Tip => ("tip", "Tip"),
        ContainerKind::Panel => ("custom", "Panel"),
        ContainerKind::Expand => {
            let title = title.as_deref().unwrap_or("Click here to expand...");
            return format!(
                "<details{}><summary>{title}</summary><div class=\"cfm-expand-body\">\n",
                sized("cfm-expand", width)
            );
        }
        ContainerKind::Columns => return "<div class=\"cfm-columns\">\n".to_string(),
        ContainerKind::Column => {
            let style = attributes
                .width
                .as_ref()
                .map(|w| format!(r#" style="--cfm-column:{w}""#))
                .unwrap_or_default();
            return format!("<div class=\"cfm-column\"{style}>\n");
        }
        ContainerKind::Synced => return format!("<div{}>\n", sized("cfm-synced", width)),
    };

    let mut classes = format!("cfm-panel cfm-panel-{name}");
    let mut icon = String::new();
    if let Some(emoji) = &attributes.icon {
        classes.push_str(" cfm-panel-emoji");
        icon = format!(
            r#"<span class="cfm-panel-icon" aria-hidden="true">{}</span>"#,
            escape_html(emoji)
        );
    }
    let mut style: Vec<String> = Vec::new();
    if let Some(width) = width {
        classes.push_str(" cfm-sized");
        style.push(format!("--cfm-width:{width}px"));
    }
    if let Some(color) = &attributes.color {
        style.push(format!("background-color:{}", escape_html(color)));
    }
    let style = if style.is_empty() {
        String::new()
    } else {
        format!(r#" style="{}""#, style.join(";"))
    };
    let title = title
        .map(|title| format!(r#"<p class="cfm-panel-title">{title}</p>"#))
        .unwrap_or_default();
    format!(
        "<div class=\"{classes}\" role=\"note\" aria-label=\"{label}\"{style}>{icon}{title}<div class=\"cfm-panel-body\">\n"
    )
}

fn container_end(kind: ContainerKind) -> &'static str {
    match kind {
        ContainerKind::Columns | ContainerKind::Column | ContainerKind::Synced => "</div>\n",
        ContainerKind::Expand => "</div></details>\n",
        _ => "</div></div>\n",
    }
}

pub(crate) fn xml_name(xml: &str) -> Option<String> {
    xml.split_once("ac:name=\"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(name, _)| name.to_string())
}

fn xml_card(xml: &str) -> String {
    let name = xml_name(xml).map_or_else(
        || "Confluence content".to_string(),
        |name| format!("Confluence macro: {name}"),
    );
    format!(
        "<div class=\"cfm-xml\"><p class=\"cfm-xml-header\">{}</p><p class=\"cfm-xml-note\">Not rendered here. The XML is kept unchanged.</p><pre><code>{}</code></pre></div>\n",
        escape_html(&name),
        escape_html(xml)
    )
}

/// The image that is alone in the paragraph at `start`, as the indices of its start and end.
fn lone_image(events: &[CfmEvent], start: usize) -> Option<(usize, usize)> {
    let mut at = start + 1;
    if matches!(events.get(at), Some(CfmEvent::ImageSize { .. })) {
        at += 1;
    }
    if !matches!(
        events.get(at),
        Some(CfmEvent::Markdown(Event::Start(Tag::Image { .. })))
    ) {
        return None;
    }
    let mut depth = 0;
    for (index, event) in events.iter().enumerate().skip(at) {
        match event {
            CfmEvent::Markdown(Event::Start(Tag::Image { .. })) => depth += 1,
            CfmEvent::Markdown(Event::End(TagEnd::Image)) => {
                depth -= 1;
                if depth == 0 {
                    return matches!(
                        events.get(index + 1),
                        Some(CfmEvent::Markdown(Event::End(TagEnd::Paragraph)))
                    )
                    .then_some((at, index));
                }
            }
            _ => {}
        }
    }
    None
}

struct Writer<'a> {
    context: &'a RenderContext<'a>,
    toc: &'a [TocEntry],
    script_warning: bool,
    out: Vec<Event<'static>>,
    /// How many links are around the current event, because links cannot be nested.
    links: usize,
}

impl Writer<'_> {
    fn html(&mut self, html: impl Into<String>) {
        self.out.push(Event::Html(CowStr::from(html.into())));
    }

    fn link_start(&mut self, href: &str, title: &str) {
        let safe = self.address(href, self.context.rewrite_link);
        let href = escape_html(&safe);
        let title = if title.is_empty() {
            String::new()
        } else {
            format!(r#" title="{}""#, escape_html(title))
        };
        let new_tab = if is_external_url(&safe) {
            r#" target="_blank" rel="noopener noreferrer""#
        } else {
            ""
        };
        self.links += 1;
        self.html(format!(r#"<a href="{href}"{title}{new_tab}>"#));
    }

    fn link_end(&mut self) {
        self.links = self.links.saturating_sub(1);
        self.html("</a>");
    }

    /// A badge that leads to `href`, unless it is inside another link.
    fn badge(&mut self, class: &str, href: Option<&str>, text: &str) {
        let text = escape_html(text);
        match href {
            Some(href) if self.links == 0 => {
                let href = escape_html(&sanitize_url(href, &mut self.script_warning));
                self.html(format!(
                    r#"<a class="{class}" href="{href}" target="_blank" rel="noopener noreferrer">{text}</a>"#
                ));
            }
            _ => self.html(format!(r#"<span class="{class}">{text}</span>"#)),
        }
    }

    /// A badge with the title of its target, if that is known.
    fn card(&mut self, class: &str, href: Option<&str>, text: &str) {
        let label = href.and_then(|href| self.context.card?(href));
        let Some(label) = label else {
            return self.badge(class, href, text);
        };
        let title = if class == "cfm-jira" {
            format!("{text}: {}", label.title)
        } else {
            label.title
        };
        self.badge(class, href, &title);
        if let Some(status) = label.status {
            self.html(" ");
            self.badge(
                &format!("cfm-status cfm-status-{}", label.color),
                None,
                &status,
            );
        }
    }

    fn caption(&mut self, caption: &str) -> String {
        let mut out = String::new();
        for (text, address) in caption_parts(caption) {
            let text = escape_html(&text);
            match address {
                Some(address) => {
                    let href = self.address(&address, self.context.rewrite_link);
                    let new_tab = if is_external_url(&href) {
                        r#" target="_blank" rel="noopener noreferrer""#
                    } else {
                        ""
                    };
                    out.push_str(&format!(
                        r#"<a href="{}"{new_tab}>{text}</a>"#,
                        escape_html(&href)
                    ));
                }
                None => out.push_str(&text),
            }
        }
        out
    }

    /// Where an address of the document leads. A file that is only in Confluence has an address
    /// that works nowhere else, so it needs a rewrite.
    fn address(&mut self, raw: &str, rewrite: Option<Rewrite>) -> String {
        if raw.starts_with(cfm::REMOTE_FILE) {
            return rewrite
                .and_then(|rewrite| rewrite(raw))
                .unwrap_or_else(|| "#file-not-saved".to_string());
        }
        let safe = sanitize_url(raw, &mut self.script_warning);
        rewrite.and_then(|rewrite| rewrite(&safe)).unwrap_or(safe)
    }

    fn image_start(&mut self, event: Event<'static>, caption: bool) {
        let Event::Start(Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        }) = event
        else {
            return;
        };
        let safe = self.address(&dest_url, self.context.rewrite_image);
        self.out.push(Event::Start(Tag::Image {
            link_type,
            dest_url: safe.into(),
            // A caption would only be repeated as a tooltip.
            title: if caption { CowStr::from("") } else { title },
            id,
        }));
    }

    fn toc(&mut self, min_level: u8, max_level: u8) {
        let entries: Vec<&TocEntry> = self
            .toc
            .iter()
            .filter(|entry| (min_level..=max_level).contains(&entry.level))
            .collect();
        let top = entries.iter().map(|entry| entry.level).min().unwrap_or(1);
        let list = if entries.is_empty() {
            "<p>No headings in this document.</p>".to_string()
        } else {
            let items: String = entries
                .iter()
                .map(|entry| {
                    format!(
                        "<li style=\"--toc-depth: {}\"><a href=\"#{}\">{}</a></li>\n",
                        entry.level - top,
                        escape_html(&entry.id),
                        escape_html(&entry.title)
                    )
                })
                .collect();
            format!("<ul>\n{items}</ul>")
        };
        self.html(format!(
            "<nav class=\"cfm-toc\" aria-label=\"Table of contents\">{list}</nav>\n"
        ));
    }

    fn write(&mut self, events: Vec<CfmEvent>) {
        // What has to follow the end of the image, table or code block that is being written.
        let mut image_close: Vec<String> = Vec::new();
        let mut code_close: Option<&str> = None;
        let mut columns: Vec<u32> = Vec::new();
        let mut size: Option<(Option<u32>, Option<Align>)> = None;
        // The end of a paragraph that became a figure or a block, and the start of its image.
        let mut figure: Option<(usize, usize, usize)> = None;

        for index in 0..events.len() {
            match &events[index] {
                CfmEvent::Markdown(Event::Start(Tag::Paragraph)) => {
                    let lone = lone_image(&events, index).filter(|(start, _)| {
                        let sized = *start > index + 1;
                        sized
                            || matches!(
                                &events[*start],
                                CfmEvent::Markdown(Event::Start(Tag::Image { title, .. }))
                                    if !title.is_empty()
                            )
                    });
                    match lone {
                        Some((start, end)) => figure = Some((end + 1, start, end)),
                        None => self.out.push(Event::Start(Tag::Paragraph)),
                    }
                }
                CfmEvent::Markdown(Event::End(TagEnd::Paragraph))
                    if figure.is_some_and(|(end, ..)| end == index) =>
                {
                    figure = None;
                }
                CfmEvent::ImageSize { width, align } => size = Some((*width, *align)),
                CfmEvent::Markdown(event @ Event::Start(Tag::Image { title, .. })) => {
                    let lone = figure.filter(|(_, start, _)| *start == index);
                    let caption = lone.is_some() && !title.is_empty();
                    let size = size.take();
                    let mut close = String::new();
                    if lone.is_some() || size.is_some() {
                        let (width, align) = size.unwrap_or_default();
                        let align = align.unwrap_or(Align::Center).name();
                        if caption {
                            self.html(format!(
                                "<figure{}>",
                                sized(&format!("cfm-figure cfm-align-{align}"), width)
                            ));
                            let caption = self.caption(title);
                            close = format!("<figcaption>{caption}</figcaption></figure>\n");
                        } else {
                            let alone = if lone.is_some() { " cfm-alone" } else { "" };
                            self.html(format!(
                                "<span{}>",
                                sized(&format!("cfm-image cfm-align-{align}{alone}"), width)
                            ));
                            close = "</span>".to_string();
                        }
                    }
                    image_close.push(close);
                    self.image_start(event.clone(), caption);
                }
                CfmEvent::Markdown(Event::End(TagEnd::Image)) => {
                    self.out.push(Event::End(TagEnd::Image));
                    if let Some(close) = image_close.pop()
                        && !close.is_empty()
                    {
                        self.html(close);
                    }
                }
                CfmEvent::Markdown(Event::Start(Tag::Link {
                    dest_url, title, ..
                })) => self.link_start(dest_url, title),
                CfmEvent::Markdown(Event::End(TagEnd::Link)) => self.link_end(),
                CfmEvent::Markdown(Event::InlineHtml(raw)) => {
                    self.script_warning |= contains_script_markup(raw);
                    // Text is escaped, so the tag stays visible.
                    self.out.push(Event::Text(raw.clone()));
                }
                CfmEvent::Markdown(Event::Html(raw)) => self.raw_html(raw),
                CfmEvent::RawHtml(raw) => self.raw_html(raw),
                CfmEvent::Markdown(event @ Event::Start(Tag::Table(_))) => {
                    // A table with its own size already has its box.
                    if !matches!(
                        index.checked_sub(1).map(|i| &events[i]),
                        Some(CfmEvent::TableSize { .. })
                    ) {
                        self.html("<div class=\"cfm-table\">");
                    }
                    self.out.push(event.clone());
                    if !columns.is_empty() {
                        let cols: String = columns
                            .drain(..)
                            .map(|width| format!(r#"<col style="width:{width}px">"#))
                            .collect();
                        self.html(format!("<colgroup>{cols}</colgroup>"));
                    }
                }
                CfmEvent::Markdown(event @ Event::End(TagEnd::Table)) => {
                    self.out.push(event.clone());
                    self.html("</div>\n");
                }
                CfmEvent::Markdown(event @ Event::End(TagEnd::CodeBlock)) => {
                    self.out.push(event.clone());
                    if let Some(close) = code_close.take() {
                        self.html(close);
                    }
                }
                CfmEvent::Markdown(event) => self.out.push(event.clone()),
                CfmEvent::ContainerStart {
                    kind,
                    title,
                    attributes,
                } => self.html(container_start(*kind, title.as_deref(), attributes)),
                CfmEvent::ContainerEnd(kind) => self.html(container_end(*kind)),
                CfmEvent::Status { text, color } => {
                    let class = format!("cfm-status cfm-status-{}", color.name());
                    self.badge(&class, None, text);
                }
                CfmEvent::Jira { key } => {
                    let href = self
                        .context
                        .jira_site
                        .as_ref()
                        .map(|site| format!("{site}/browse/{key}"));
                    self.card("cfm-jira", href.as_deref(), key);
                }
                CfmEvent::Mention { name, .. } => self.badge("cfm-mention", None, name),
                CfmEvent::Card { url, large: false } => self.card("cfm-card", Some(url), url),
                CfmEvent::Card { url, large: true } => {
                    self.html("<div class=\"cfm-card-block\">");
                    self.card("cfm-card cfm-card-large", Some(url), url);
                    self.html("</div>\n");
                }
                CfmEvent::Date(date) => {
                    let shown = date
                        .parse::<jiff::civil::Date>()
                        .map_or_else(|_| date.clone(), |d| d.strftime("%-d %b %Y").to_string());
                    self.html(format!(
                        r#"<time class="cfm-date" datetime="{}">{}</time>"#,
                        escape_html(date),
                        escape_html(&shown)
                    ));
                }
                CfmEvent::Toc {
                    min_level,
                    max_level,
                } => self.toc(*min_level, *max_level),
                CfmEvent::Rule { width } => {
                    self.html(format!("<hr{}>\n", sized("cfm-rule", *width)));
                }
                CfmEvent::TableSize { width, cols, align } => {
                    columns.clone_from(cols);
                    let align = align
                        .map(|a| format!(" cfm-align-{}", a.name()))
                        .unwrap_or_default();
                    self.html(format!(
                        "<div{}>",
                        sized(&format!("cfm-table{align}"), *width)
                    ));
                }
                CfmEvent::CodeAttributes { width, wrap } => {
                    let wrap = if *wrap { " cfm-wrap" } else { "" };
                    self.html(format!(
                        "<div{}>",
                        sized(&format!("cfm-code{wrap}"), *width)
                    ));
                    code_close = Some("</div>\n");
                }
                CfmEvent::ConfluenceXml(xml) => self.html(xml_card(xml)),
                CfmEvent::InlineXml(xml) => {
                    let name = xml_name(xml).unwrap_or_else(|| "content".to_string());
                    self.html(format!(
                        r#"<span class="cfm-xml-inline" title="{}">Confluence: {}</span>"#,
                        escape_html(xml),
                        escape_html(&name)
                    ));
                }
                CfmEvent::Mermaid(source) => self.html(format!(
                    "<div class=\"cfm-mermaid\"><pre><code class=\"language-mermaid\">{}</code></pre></div>\n",
                    escape_html(source)
                )),
                CfmEvent::Table(token) => match token {
                    // The attributes of a table go on its box, which has its width.
                    TableToken::Open {
                        name: "table",
                        attributes,
                    } => {
                        let sized = if attributes.contains("--cfm-width") {
                            " cfm-sized"
                        } else {
                            ""
                        };
                        self.html(format!(
                            "<div class=\"cfm-table{sized}\"{attributes}><table>"
                        ));
                    }
                    TableToken::Close("table") => self.html("</table></div>"),
                    TableToken::Open { name, attributes } => {
                        self.html(format!("<{name}{attributes}>"));
                    }
                    TableToken::Link { href, title } => self.link_start(href, title),
                    TableToken::Close("a") => self.link_end(),
                    TableToken::Close(name) => self.html(format!("</{name}>")),
                    TableToken::Text(text) => self.html(text.clone()),
                },
            }
        }
    }

    fn raw_html(&mut self, raw: &str) {
        self.script_warning |= contains_script_markup(raw);
        let trimmed = raw.trim_end_matches(['\r', '\n']);
        if !trimmed.is_empty() {
            let escaped = escape_html(trimmed);
            self.html(format!("<p class=\"visible-raw-html\">{escaped}</p>\n"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CardLabel, RenderContext, caption_parts, render_html, render_html_with};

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
        let rewrite = |href: &str| (href == "a.md").then(|| "/doc/1".to_string());
        let context = super::RenderContext {
            rewrite_link: Some(&rewrite),
            ..Default::default()
        };
        let html = super::render_html_with("[x](a.md) ![y](a.md)", &context).html;
        assert!(html.contains("href=\"/doc/1\""), "{html}");
        assert!(html.contains("src=\"a.md\""), "{html}");
    }

    #[test]
    fn only_links_are_formatted_in_a_caption() {
        let parts = |caption: &str| -> Vec<(String, String)> {
            caption_parts(caption)
                .into_iter()
                .map(|(text, address)| (text, address.unwrap_or_default()))
                .collect()
        };
        let part = |text: &str, address: &str| (text.to_string(), address.to_string());
        assert_eq!(
            parts("é [a\\]b](https://a.dev) **c**"),
            [
                part("é ", ""),
                part("a]b", "https://a.dev"),
                part(" **c**", "")
            ]
        );
        for plain in ["[a]", "[a](b c)", "[](x)", "[a](x", "[a [b"] {
            assert_eq!(parts(plain), [part(plain, "")]);
        }
        assert_eq!(parts("\\[a](x)"), [part("[a](x)", "")]);
        assert!(parts("").is_empty());

        let html = render_html(r#"![](a.png "<b> [x](javascript:alert) [y](https://a.dev)")"#).html;
        assert!(
            html.contains("&lt;b&gt;") && html.contains("https://a.dev"),
            "{html}"
        );
        assert!(!html.contains("href=\"javascript:"), "{html}");
    }

    #[test]
    fn a_known_card_shows_its_title_and_status() {
        let label = |address: &str| {
            address.ends_with("/browse/AB-1").then(|| CardLabel {
                title: "Fix <it>".to_string(),
                status: Some("Done".to_string()),
                color: "green",
            })
        };
        let context = RenderContext {
            jira_site: Some("https://acme.atlassian.net".to_string()),
            card: Some(&label),
            ..RenderContext::default()
        };
        let html = render_html_with(":jira[AB-1] :jira[AB-2]", &context).html;
        assert!(html.contains("AB-1: Fix &lt;it&gt;"), "{html}");
        assert_eq!(html.matches("cfm-status-green").count(), 1, "{html}");
        assert!(html.contains(">AB-2<"), "{html}");
    }
}
