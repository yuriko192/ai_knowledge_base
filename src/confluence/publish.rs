//! From a document back to storage XHTML. The result is the old page with edits, so everything
//! that did not change keeps its bytes, its IDs and its comments.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

use pulldown_cmark::{CodeBlockKind, Event, Tag, TagEnd};
use serde::Serialize;

use super::{
    blocks::{Block, Part, Spot, split},
    import::{Context, column_widths, mermaid_source, page_key, to_cfm},
    inline::visible_text,
    links::remote_name,
    storage::{Element, Node, descendants, parse, unescape},
};
use crate::{
    error::Result,
    markdown::{
        caption_parts,
        cfm::{self, Align, CfmEvent, ContainerAttributes, ContainerKind, StatusColor},
        render_html,
        table::TableToken,
    },
};

/// What a reader of the page will notice, beside the changes of the text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Notes {
    /// The commented text of each comment that loses its place.
    pub detached_comments: Vec<String>,
    /// Links and images to something that is not in Confluence. They become text.
    pub lost_links: Vec<String>,
    /// Diagrams that become code, because the page has no diagram to take the app from.
    pub diagrams_as_code: usize,
    /// The start of each changed block that does not come back the same.
    pub different: Vec<String>,
}

pub struct Published {
    pub xhtml: String,
    pub notes: Notes,
}

/// The page that is changed, or an empty one.
#[derive(Default, Clone, Copy)]
pub struct Old<'a> {
    pub xhtml: &'a str,
    pub blocks: &'a [Block],
}

/// `body` names files as `confluence:` links. `diagram` is the XHTML of a diagram on another page.
pub fn to_storage(
    body: &str,
    old: Old,
    context: &Context,
    diagram: Option<&str>,
) -> Result<Published> {
    let events = cfm::parse(body).events;
    let parts = split(&events);
    let old_nodes = parse(old.xhtml)?;
    let elements = descendants(&old_nodes);
    let source = |element: &Element| old.xhtml[element.range.clone()].to_string();
    let mut writer = Writer {
        body,
        events: &events,
        old: old.xhtml,
        context,
        diagram: elements
            .iter()
            .find(|e| is_diagram(e))
            .map(|e| source(e))
            .or_else(|| diagram.map(str::to_string)),
        jira: elements
            .iter()
            .find(|e| e.macro_name() == "jira" && e.parameter("serverId").is_some())
            .map(|e| {
                let value = |name: &str| e.parameter(name).unwrap_or_default();
                (value("server"), value("serverId"))
            }),
        images: elements
            .iter()
            .filter(|e| e.name == "ac:image")
            .filter_map(|e| {
                Some((
                    super::inline::attachment_name(e)?.to_string(),
                    original_size(e),
                ))
            })
            .collect(),
        unfound: elements
            .iter()
            .filter(|e| e.name == "ac:link")
            .filter_map(|e| {
                let page = e.child("ri:page")?;
                let title = page.attribute("ri:content-title")?;
                let space = page.attribute("ri:space-key");
                (!context.pages.contains_key(&page_key(space, title))).then(|| {
                    let found = (space.unwrap_or_default().to_string(), title.to_string());
                    (context.page_url(space, title), found)
                })
            })
            .collect(),
        notes: Notes::default(),
        converted: Vec::new(),
        at: 0,
    };
    let xhtml = writer.merge(&parts, old.blocks, 0..old.xhtml.len(), Spot::Plain);
    let nodes = parse(&xhtml)?;

    let mut notes = std::mem::take(&mut writer.notes);
    let kept: BTreeSet<String> = markers(&nodes).into_iter().map(|(id, _)| id).collect();
    let mut seen = BTreeSet::new();
    for (id, text) in markers(&old_nodes) {
        if !kept.contains(&id) && seen.insert(id) {
            notes.detached_comments.push(text);
        }
    }
    for (text, xhtml) in std::mem::take(&mut writer.converted) {
        let same = to_cfm(&xhtml, context)
            .is_ok_and(|again| again.report.failed.is_empty() && look(&again.body) == look(&text));
        if !same {
            notes.different.push(first_line(&text));
        }
    }
    Ok(Published { xhtml, notes })
}

fn first_line(text: &str) -> String {
    const MAX_CHARS: usize = 80;
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(MAX_CHARS)
        .collect()
}

/// What a reader sees of a text, without how it was written.
fn look(body: &str) -> String {
    let html = render_html(body).html;
    let mut out = html
        .replace("<p>", "")
        .replace("</p>", "")
        .replace("&nbsp;", " ")
        .replace('\u{a0}', " ")
        .replace("cfm-panel-tip", "cfm-panel-success");
    out.retain(|c| !c.is_whitespace());
    out
}

fn is_diagram(element: &Element) -> bool {
    element.name == "ac:adf-extension"
        && element
            .child("ac:adf-node")
            .is_some_and(|node| mermaid_source(node).is_some())
}

/// Without the copy for old readers, which would show the old source.
fn without_fallback(mut xhtml: String) -> Option<String> {
    loop {
        let nodes = parse(&xhtml).ok()?;
        let found = descendants(&nodes)
            .into_iter()
            .find(|element| element.name == "ac:adf-fallback")
            .map(|element| element.range.clone());
        match found {
            Some(range) => xhtml.replace_range(range, ""),
            None => return Some(xhtml),
        }
    }
}

/// The first diagram of a page, to take the app from.
pub fn diagram_of(xhtml: &str) -> Option<String> {
    let nodes = parse(xhtml).ok()?;
    let found = descendants(&nodes).into_iter().find(|e| is_diagram(e))?;
    Some(xhtml[found.range.clone()].to_string())
}

fn original_size(image: &Element) -> String {
    ["ac:original-height", "ac:original-width"]
        .iter()
        .filter_map(|name| Some(format!(" {name}=\"{}\"", escape(image.attribute(name)?))))
        .collect()
}

/// The ID and the text of every inline comment.
fn markers(nodes: &[Node]) -> Vec<(String, String)> {
    descendants(nodes)
        .into_iter()
        .filter(|element| element.name == "ac:inline-comment-marker")
        .map(|element| {
            let mut text = String::new();
            visible_text(&element.children, &mut text);
            (
                element.attribute("ac:ref").unwrap_or_default().to_string(),
                text,
            )
        })
        .collect()
}

pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            // Not allowed in XML.
            c if c.is_control() && !matches!(c, '\n' | '\t') => {}
            '\u{fffe}' | '\u{ffff}' => {}
            c => out.push(c),
        }
    }
    out
}

fn cdata(text: &str) -> String {
    let text: String = text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    format!("<![CDATA[{}]]>", text.replace("]]>", "]]]]><![CDATA[>"))
}

fn parameter(name: &str, value: &str) -> String {
    format!(
        "<ac:parameter ac:name=\"{name}\">{}</ac:parameter>",
        escape(value)
    )
}

fn macro_tag(name: &str, parameters: &str, body: &str) -> String {
    format!(
        "<ac:structured-macro ac:name=\"{name}\" ac:schema-version=\"1\">{parameters}{body}</ac:structured-macro>"
    )
}

/// The longest common subsequence, as pairs of indexes.
fn common(old: &[&str], new: &[&str]) -> Vec<(usize, usize)> {
    let start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let end = old[start..]
        .iter()
        .rev()
        .zip(new[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (a, b) = (&old[start..old.len() - end], &new[start..new.len() - end]);
    let width = b.len() + 1;
    let mut lengths = vec![0u32; (a.len() + 1) * width];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            lengths[i * width + j] = if a[i] == b[j] {
                lengths[(i + 1) * width + j + 1] + 1
            } else {
                lengths[(i + 1) * width + j].max(lengths[i * width + j + 1])
            };
        }
    }
    let mut pairs: Vec<(usize, usize)> = (0..start).map(|i| (i, i)).collect();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            pairs.push((start + i, start + j));
            i += 1;
            j += 1;
        } else if lengths[(i + 1) * width + j] >= lengths[i * width + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs.extend((0..end).map(|i| (old.len() - end + i, new.len() - end + i)));
    pairs
}

/// What two blocks must share so that one can be the changed form of the other.
fn family(cfm: &str) -> String {
    let line = cfm.trim_start();
    let named = |prefix: &str| {
        let rest = line.strip_prefix(prefix)?;
        let end = rest
            .find(|c: char| !c.is_ascii_alphabetic() && c != '-')
            .unwrap_or(rest.len());
        Some(format!("{prefix}{}", &rest[..end]))
    };
    if let Some(name) = named(":::") {
        return name;
    }
    if line.starts_with("```") {
        let info = line.trim_start_matches('`');
        let kind = ["mermaid", "confluence-xml"]
            .into_iter()
            .find(|kind| info.starts_with(kind));
        return kind.unwrap_or("code").to_string();
    }
    let first = line.chars().next().unwrap_or(' ');
    if line.starts_with("::table") || line.starts_with("<table") || first == '|' {
        return "table".to_string();
    }
    if line.starts_with("::") {
        return named("::").unwrap_or_default();
    }
    if line.starts_with("- ") || line.starts_with("* ") || first.is_ascii_digit() {
        return "list".to_string();
    }
    match first {
        '#' => "heading",
        '>' => "quote",
        '!' => "image",
        _ => "text",
    }
    .to_string()
}

struct Writer<'a> {
    body: &'a str,
    events: &'a [(CfmEvent, Range<usize>)],
    old: &'a str,
    context: &'a Context,
    diagram: Option<String>,
    /// The name and ID of the Jira server.
    jira: Option<(String, String)>,
    /// The attributes that a changed image keeps, by filename.
    images: Vec<(String, String)>,
    /// The space key and title of the linked pages that the app could not find, by the search
    /// that the document links instead.
    unfound: BTreeMap<String, (String, String)>,
    notes: Notes,
    /// The changed blocks as text and XHTML.
    converted: Vec<(String, String)>,
    at: usize,
}

const FULL_SECTION: (&str, &str) = (
    "<ac:layout-section ac:type=\"fixed-width\" ac:breakout-mode=\"default\"><ac:layout-cell>",
    "</ac:layout-cell></ac:layout-section>",
);

impl Writer<'_> {
    /// The old XHTML in `within`, with the blocks that differ replaced.
    fn merge(
        &mut self,
        parts: &[Part],
        blocks: &[Block],
        within: Range<usize>,
        spot: Spot,
    ) -> String {
        let old_texts: Vec<&str> = blocks.iter().map(|block| block.cfm.as_str()).collect();
        let new_texts: Vec<&str> = parts.iter().map(|part| part.text(self.body)).collect();
        let pairs = common(&old_texts, &new_texts);
        // A block that moved keeps its XHTML too.
        let mut unused: Vec<usize> = (0..blocks.len())
            .filter(|index| !pairs.iter().any(|(old, _)| old == index))
            .collect();

        let mut out = String::new();
        let mut copied = within.start;
        let mut old_at = 0;
        let mut new_at = 0;
        let ends = [(blocks.len(), parts.len())];
        for &(old_end, new_end) in pairs.iter().chain(&ends) {
            let gone = old_at..old_end;
            let added = new_at..new_end;
            if !gone.is_empty() || !added.is_empty() {
                // Each slot is replaced alone, so that no tag of a layout between them is lost.
                let slots: Vec<(Range<usize>, Range<usize>, Spot)> = if gone.is_empty() {
                    let (range, place) = insertion(blocks, old_at, &within, spot);
                    vec![(gone.clone(), range, place)]
                } else {
                    siblings(self.old, blocks, gone.clone())
                        .into_iter()
                        .map(|run| {
                            let range =
                                blocks[run.start].range.start..blocks[run.end - 1].range.end;
                            let place = match blocks[run.start].spot {
                                Spot::Plain => spot,
                                place => place,
                            };
                            (run, range, place)
                        })
                        .collect()
                };
                let mut free: Vec<usize> = gone.clone().collect();
                let same_count = gone.len() == added.len();
                let mut pieces = vec![Vec::new(); slots.len()];
                let mut slot = 0;
                for index in added.clone() {
                    let text = new_texts[index];
                    let moved = unused.iter().position(|&old| {
                        old_texts[old] == text && blocks[old].spot != Spot::Section
                    });
                    if let Some(at) = moved {
                        let old = unused.remove(at);
                        free.retain(|free| *free != old);
                        pieces[slot].push((false, self.old[blocks[old].range.clone()].to_string()));
                        continue;
                    }
                    let partner = free.iter().position(|&old| {
                        family(old_texts[old]) == family(text)
                            && (!same_count || old - gone.start == index - added.start)
                    });
                    let partner = partner.map(|at| {
                        let old = free[at];
                        // Later blocks do not go back before this one.
                        free.drain(..=at);
                        unused.retain(|unused| *unused != old);
                        old
                    });
                    // A block without a partner goes where the one at its place was.
                    let near =
                        partner.or_else(|| same_count.then(|| gone.start + index - added.start));
                    if let Some(its) =
                        near.and_then(|old| slots.iter().position(|(run, ..)| run.contains(&old)))
                    {
                        slot = slot.max(its);
                    }
                    let partner = partner.map(|old| &blocks[old]);
                    pieces[slot].push(self.changed(&parts[index], partner));
                }
                for ((_, range, place), pieces) in slots.into_iter().zip(pieces) {
                    out.push_str(&self.old[copied..range.start]);
                    copied = range.end;
                    out.push_str(&place_in_layout(pieces, place));
                }
            }
            old_at = old_end + 1;
            new_at = new_end + 1;
        }
        out.push_str(&self.old[copied..within.end]);
        out
    }

    /// A block that is not on the page in this form, and whether it is a section of a layout.
    fn changed(&mut self, part: &Part, old: Option<&Block>) -> (bool, String) {
        let is_section = matches!(part.inside, Some((ContainerKind::Columns, _)));
        if let (Some((_, parts)), Some(old)) = (&part.inside, old)
            && let Some(inside) = &old.inside
            && !inside.blocks.is_empty()
            && inside.open == part.open_line(self.body)
            && (!is_section || same_columns(parts, &inside.blocks, self.body))
        {
            let start = self.old[old.range.start..inside.range.start].to_string();
            let end = &self.old[inside.range.end..old.range.end];
            // The copy for old readers would show the old text.
            let end = match (end.find("<ac:adf-fallback"), end.find("</ac:adf-fallback>")) {
                (Some(from), Some(to)) => {
                    format!(
                        "{}{}",
                        &end[..from],
                        &end[to + "</ac:adf-fallback>".len()..]
                    )
                }
                _ => end.to_string(),
            };
            let content = self.merge(parts, &inside.blocks, inside.range.clone(), Spot::Plain);
            return (is_section, format!("{start}{content}{end}"));
        }

        let known = (self.diagram.clone(), self.notes.clone());
        if let Some(old) = old
            && old.cfm.starts_with("```mermaid\n")
        {
            self.diagram = Some(self.old[old.range.clone()].to_string());
        }
        self.at = part.events.start;
        let mut xhtml = self.flow(part.events.end);
        self.diagram = known.0;
        if let Some(old) = old
            && !is_section
        {
            // Only written in another way, such as `_a_` for `*a*`.
            let is_same =
                to_cfm(&xhtml, self.context).is_ok_and(|again| again.body.trim() == old.cfm.trim());
            if is_same {
                return (false, self.old[old.range.clone()].to_string());
            }
            xhtml = self.keep_parameters(xhtml, old);
            xhtml = attach_comments(xhtml, &self.old[old.range.clone()]);
        }
        let lost = self.notes.lost_links != known.1.lost_links
            || self.notes.diagrams_as_code != known.1.diagrams_as_code;
        // What is lost is already named.
        if !lost {
            let whole = if is_section {
                format!("<ac:layout>{xhtml}</ac:layout>")
            } else {
                xhtml.clone()
            };
            self.converted
                .push((part.text(self.body).to_string(), whole));
        }
        (is_section, xhtml)
    }

    /// Takes over what a document does not show of a macro, such as the numbers of code lines.
    fn keep_parameters(&self, xhtml: String, old: &Block) -> String {
        const SHOWN: [&str; 12] = [
            "language",
            "wrap",
            "breakoutMode",
            "breakoutWidth",
            "title",
            "minLevel",
            "maxLevel",
            "bgColor",
            "panelIcon",
            "panelIconId",
            "panelIconText",
            "colour",
        ];
        let old_xhtml = &self.old[old.range.clone()];
        let (Ok(before), Ok(now)) = (parse(old_xhtml), parse(&xhtml)) else {
            return xhtml;
        };
        let (Some(Node::Element(before)), [Node::Element(now)]) = (before.first(), now.as_slice())
        else {
            return xhtml;
        };
        if now.macro_name().is_empty() || before.macro_name() != now.macro_name() {
            return xhtml;
        }
        let kept: String = before
            .parameters()
            .filter(|(name, _)| !SHOWN.contains(name) && now.parameter(name).is_none())
            .map(|(_, element)| &old_xhtml[element.range.clone()])
            .collect();
        format!(
            "{}{kept}{}",
            &xhtml[..now.inner.start],
            &xhtml[now.inner.start..]
        )
    }

    fn peek(&self, end: usize) -> Option<&CfmEvent> {
        self.events[..end].get(self.at).map(|(event, _)| event)
    }

    /// The index of the event that closes the one at `start`.
    fn close_of(&self, start: usize, end: usize) -> usize {
        let is_table = matches!(self.events[start].0, CfmEvent::Table(_));
        let mut depth = 0;
        for (index, (event, _)) in self.events[..end].iter().enumerate().skip(start) {
            depth += match event {
                CfmEvent::Table(TableToken::Open { name, .. })
                    if is_table && !matches!(*name, "br" | "col") =>
                {
                    1
                }
                CfmEvent::Table(TableToken::Link { .. }) if is_table => 1,
                CfmEvent::Table(TableToken::Close(_)) if is_table => -1,
                CfmEvent::Markdown(Event::Start(_)) | CfmEvent::ContainerStart { .. }
                    if !is_table =>
                {
                    1
                }
                CfmEvent::Markdown(Event::End(_)) | CfmEvent::ContainerEnd(_) if !is_table => -1,
                _ => 0,
            };
            if depth == 0 {
                return index;
            }
        }
        end
    }

    /// Blocks up to `end`. Text that is directly in a list item or a cell gets a paragraph.
    fn flow(&mut self, end: usize) -> String {
        let mut out = String::new();
        while let Some(event) = self.peek(end) {
            if is_inline(event) {
                let text = self.inline(end);
                let text = text.trim();
                if !text.is_empty() {
                    out.push_str(&paragraph(text, ""));
                }
            } else {
                let block = self.block(end);
                out.push_str(&block);
            }
        }
        out
    }

    /// The content of an element whose start is at the cursor. Leaves the cursor behind its end.
    fn inside(&mut self, end: usize, read: impl FnOnce(&mut Self, usize) -> String) -> String {
        let close = self.close_of(self.at, end);
        self.at += 1;
        let out = read(self, close);
        self.at = (close + 1).min(end);
        out
    }

    fn block(&mut self, end: usize) -> String {
        let start = self.at;
        let event = self.events[start].0.clone();
        match event {
            CfmEvent::Markdown(event) => self.markdown_block(event, end),
            CfmEvent::ContainerStart {
                kind,
                title,
                attributes,
            } => self.container(kind, title.as_deref(), &attributes, end),
            CfmEvent::Table(TableToken::Open { name, attributes }) => {
                self.html_block(name, &attributes, end)
            }
            CfmEvent::TableSize { width, cols, align } => {
                self.at += 1;
                self.markdown_table(width, &cols, align, end)
            }
            CfmEvent::CodeAttributes { width, wrap } => {
                self.at += 1;
                self.code(width, wrap, end)
            }
            CfmEvent::Rule { width } => {
                self.at += 1;
                match width {
                    Some(width) => format!("<hr data-layout=\"wide\" data-width=\"{width}\" />"),
                    None => "<hr />".to_string(),
                }
            }
            CfmEvent::Toc {
                min_level,
                max_level,
            } => {
                self.at += 1;
                let mut parameters = parameter("style", "none");
                if min_level != 1 {
                    parameters.push_str(&parameter("minLevel", &min_level.to_string()));
                }
                if max_level != 6 {
                    parameters.push_str(&parameter("maxLevel", &max_level.to_string()));
                }
                macro_tag("toc", &parameters, "")
            }
            CfmEvent::Card { url, .. } => {
                self.at += 1;
                let url = escape(&url);
                format!("<a href=\"{url}\" data-card-appearance=\"block\">{url}</a>")
            }
            CfmEvent::ConfluenceXml(xml) => {
                self.at += 1;
                if parse(&xml).is_ok() {
                    xml.trim_end_matches('\n').to_string()
                } else {
                    code_macro("xml", None, false, &xml)
                }
            }
            CfmEvent::Mermaid(source) => {
                self.at += 1;
                self.mermaid(source.trim_end_matches('\n'))
            }
            CfmEvent::RawHtml(text) => {
                self.at += 1;
                let text = escape(text.trim()).replace('\n', "<br />");
                paragraph(&text, "")
            }
            _ => {
                self.at += 1;
                String::new()
            }
        }
    }

    fn markdown_block(&mut self, event: Event<'static>, end: usize) -> String {
        match event {
            Event::Start(Tag::Paragraph) => {
                if let Some(image) = self.lone_image(end) {
                    return image;
                }
                let text = self.inside(end, Self::inline);
                paragraph(text.trim(), "")
            }
            Event::Start(Tag::Heading { level, .. }) => {
                let text = self.inside(end, Self::inline);
                let level = level as u8;
                format!("<h{level}>{}</h{level}>", text.trim())
            }
            Event::Start(Tag::BlockQuote(_)) => {
                let content = self.inside(end, Self::flow);
                format!("<blockquote>{content}</blockquote>")
            }
            Event::Start(Tag::List(first)) => self.list(first, end),
            Event::Start(Tag::CodeBlock(_)) => self.code(None, false, end),
            Event::Start(Tag::Table(_)) => self.markdown_table(None, &[], None, end),
            Event::Start(Tag::FootnoteDefinition(name)) => {
                let content = self.inside(end, Self::flow);
                let name = escape(&format!("[^{name}]: "));
                match content.strip_prefix("<p>") {
                    Some(rest) => format!("<p>{name}{rest}"),
                    None => format!("<p>{name}</p>{content}"),
                }
            }
            Event::Rule => {
                self.at += 1;
                "<hr />".to_string()
            }
            Event::Html(text) => {
                self.at += 1;
                paragraph(&escape(text.trim()), "")
            }
            Event::Start(_) => self.inside(end, Self::flow),
            _ => {
                self.at += 1;
                String::new()
            }
        }
    }

    /// An image that is a paragraph of its own is a block in Confluence.
    fn lone_image(&mut self, end: usize) -> Option<String> {
        let close = self.close_of(self.at, end);
        let mut first = self.at + 1;
        if matches!(self.events[first].0, CfmEvent::ImageSize { .. }) {
            first += 1;
        }
        let is_image = matches!(
            self.events[first].0,
            CfmEvent::Markdown(Event::Start(Tag::Image { .. }))
        );
        if !is_image || self.close_of(first, close) + 1 != close {
            return None;
        }
        let image = self.inside(end, Self::inline);
        // An image without a file became text.
        Some(if image.starts_with("<ac:image") {
            image
        } else {
            paragraph(&image, "")
        })
    }

    fn list(&mut self, first: Option<u64>, end: usize) -> String {
        let close = self.close_of(self.at, end);
        let mut items = Vec::new();
        let mut at = self.at + 1;
        while at < close {
            let item_end = self.close_of(at, close);
            let task =
                self.events[at..item_end]
                    .iter()
                    .take(3)
                    .find_map(|(event, _)| match event {
                        CfmEvent::Markdown(Event::TaskListMarker(done)) => Some(*done),
                        _ => None,
                    });
            items.push((at + 1..item_end, task));
            at = item_end + 1;
        }
        let is_tasks = !items.is_empty() && items.iter().all(|(_, task)| task.is_some());
        let mut out = String::new();
        for (index, (range, task)) in items.into_iter().enumerate() {
            self.at = range.start;
            let content = self.flow(range.end);
            match task {
                Some(done) if is_tasks => {
                    let status = if done { "complete" } else { "incomplete" };
                    // A task has no paragraph.
                    let content = match content.strip_prefix("<p>") {
                        Some(rest) => rest.replacen("</p>", "", 1),
                        None => content,
                    };
                    out.push_str(&format!(
                        "<ac:task><ac:task-id>{}</ac:task-id><ac:task-status>{status}</ac:task-status><ac:task-body>{content}</ac:task-body></ac:task>",
                        index + 1
                    ));
                }
                _ => {
                    let content = if content.is_empty() {
                        "<p />".to_string()
                    } else {
                        content
                    };
                    out.push_str(&format!("<li>{content}</li>"));
                }
            }
        }
        self.at = (close + 1).min(end);
        match first {
            _ if is_tasks => format!("<ac:task-list>{out}</ac:task-list>"),
            Some(first) => format!("<ol start=\"{first}\">{out}</ol>"),
            None => format!("<ul>{out}</ul>"),
        }
    }

    fn code(&mut self, width: Option<u32>, wrap: bool, end: usize) -> String {
        let info = match self.peek(end) {
            Some(CfmEvent::Markdown(Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))))) => {
                info.split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_string()
            }
            _ => String::new(),
        };
        let text = self.inside(end, |writer, close| {
            let mut text = String::new();
            while let Some(event) = writer.peek(close) {
                if let CfmEvent::Markdown(Event::Text(more)) = event {
                    text.push_str(more);
                }
                writer.at += 1;
            }
            text
        });
        code_macro(&info, width, wrap, &text)
    }

    fn mermaid(&mut self, source: &str) -> String {
        let with_source = self.diagram.clone().and_then(|xhtml| {
            let xhtml = without_fallback(xhtml)?;
            let nodes = parse(&xhtml).ok()?;
            let mut edits: Vec<(Range<usize>, String)> = Vec::new();
            let id = blake3::hash(format!("{}:{source}", self.at).as_bytes()).to_hex();
            let id = format!(
                "{}-{}-4{}-8{}-{}",
                &id[..8],
                &id[8..12],
                &id[12..15],
                &id[15..18],
                &id[18..30]
            );
            for element in descendants(&nodes) {
                match (element.name.as_str(), element.attribute("key")) {
                    ("ac:adf-parameter", Some("code")) => {
                        edits.push((element.inner.clone(), escape(source)));
                    }
                    (_, Some("local-id")) => edits.push((element.inner.clone(), id.clone())),
                    _ => {}
                }
            }
            let mut out = xhtml.clone();
            edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
            for (range, text) in edits {
                out.replace_range(range, &text);
            }
            let nodes = parse(&out).ok()?;
            let node = nodes.first()?.element()?.child("ac:adf-node")?;
            (mermaid_source(node).as_deref() == Some(source)).then_some(out)
        });
        with_source.unwrap_or_else(|| {
            self.notes.diagrams_as_code += 1;
            code_macro("mermaid", None, false, source)
        })
    }

    fn container(
        &mut self,
        kind: ContainerKind,
        title: Option<&str>,
        attributes: &ContainerAttributes,
        end: usize,
    ) -> String {
        if kind == ContainerKind::Columns {
            return self.columns(end);
        }
        let content = self.inside(end, Self::flow);
        let content = if content.is_empty() {
            "<p />".to_string()
        } else {
            content
        };
        let width = attributes.width.as_deref();
        let titled = |content: String| match title {
            Some(title) => format!("<p><strong>{}</strong></p>{content}", escape(title)),
            None => content,
        };
        let node = |kind: &str, given: &[(&str, &str)], content: &str| {
            let given: String = given
                .iter()
                .map(|(key, value)| adf_attribute(key, value))
                .collect();
            let mark = width.map_or_else(String::new, |width| {
                format!(
                    "<ac:adf-mark key=\"breakout\">{}{}</ac:adf-mark>",
                    adf_attribute("mode", "wide"),
                    adf_attribute("width", width)
                )
            });
            format!(
                "<ac:adf-extension><ac:adf-node type=\"{kind}\">{given}<ac:adf-content>{content}</ac:adf-content>{mark}</ac:adf-node></ac:adf-extension>"
            )
        };
        let name = match kind {
            ContainerKind::Note => {
                return node("panel", &[("panel-type", "note")], &titled(content));
            }
            ContainerKind::Synced => {
                let id = attributes.id.as_deref().unwrap_or_default();
                return node("bodied-sync-block", &[("resource-id", id)], &content);
            }
            ContainerKind::Info => "info",
            ContainerKind::Success | ContainerKind::Tip => "tip",
            ContainerKind::Warning => "note",
            ContainerKind::Error => "warning",
            ContainerKind::Expand => "expand",
            ContainerKind::Panel => "panel",
            ContainerKind::Column | ContainerKind::Columns => return content,
        };
        let mut parameters = String::new();
        let mut content = content;
        if kind == ContainerKind::Panel {
            content = titled(content);
            if let Some(color) = &attributes.color {
                parameters.push_str(&parameter("bgColor", color));
            }
            if let Some(icon) = &attributes.icon {
                parameters.push_str(&parameter("panelIcon", icon));
                parameters.push_str(&parameter("panelIconText", icon));
            }
        } else if let Some(title) = title {
            parameters.push_str(&parameter("title", title));
        }
        if let Some(width) = width {
            parameters.push_str(&parameter("breakoutMode", "wide"));
            parameters.push_str(&parameter("breakoutWidth", width));
        }
        let body = format!("<ac:rich-text-body>{content}</ac:rich-text-body>");
        macro_tag(name, &parameters, &body)
    }

    /// Only the section. Where it goes decides whether it needs a layout around it.
    fn columns(&mut self, end: usize) -> String {
        const TYPES: [&str; 9] = [
            "two_equal",
            "two_left_sidebar",
            "two_right_sidebar",
            "three_equal",
            "three_with_sidebars",
            "three_left_sidebars",
            "three_right_sidebars",
            "four_equal",
            "five_equal",
        ];
        let close = self.close_of(self.at, end);
        self.at += 1;
        let mut cells = String::new();
        let mut widths: Vec<String> = Vec::new();
        while self.at < close {
            let CfmEvent::ContainerStart { attributes, .. } = &self.events[self.at].0 else {
                self.at += 1;
                continue;
            };
            widths.push(attributes.width.clone().unwrap_or_default());
            let content = self.inside(close, Self::flow);
            cells.push_str(&format!("<ac:layout-cell>{content}</ac:layout-cell>"));
        }
        self.at = (close + 1).min(end);
        let fitting = |exact: bool| {
            TYPES.into_iter().find(|kind| {
                let known = column_widths(kind);
                known.len() == widths.len()
                    && (!exact || known.iter().zip(&widths).all(|(a, b)| a == b))
            })
        };
        let kind = fitting(true)
            .or_else(|| fitting(false))
            .unwrap_or("fixed-width");
        format!(
            "<ac:layout-section ac:type=\"{kind}\" ac:breakout-mode=\"default\">{cells}</ac:layout-section>"
        )
    }

    fn markdown_table(
        &mut self,
        width: Option<u32>,
        cols: &[u32],
        align: Option<Align>,
        end: usize,
    ) -> String {
        let layout = match align {
            Some(Align::Left) => "align-start",
            Some(Align::Wide) => "wide",
            Some(Align::Full) => "full-width",
            _ => "default",
        };
        let mut out = "<table".to_string();
        if let Some(width) = width {
            out.push_str(&format!(" data-table-width=\"{width}\""));
        }
        out.push_str(&format!(" data-layout=\"{layout}\">"));
        if !cols.is_empty() {
            let cols: String = cols
                .iter()
                .map(|width| format!("<col style=\"width: {width}.0px;\" />"))
                .collect();
            out.push_str(&format!("<colgroup>{cols}</colgroup>"));
        }
        out.push_str("<tbody>");
        let rows = self.inside(end, |writer, close| {
            let mut out = String::new();
            let mut tag = "td";
            while let Some(event) = writer.peek(close) {
                match event {
                    CfmEvent::Markdown(Event::Start(Tag::TableHead)) => {
                        tag = "th";
                        out.push_str("<tr>");
                    }
                    CfmEvent::Markdown(Event::Start(Tag::TableRow)) => out.push_str("<tr>"),
                    CfmEvent::Markdown(Event::End(TagEnd::TableHead | TagEnd::TableRow)) => {
                        tag = "td";
                        out.push_str("</tr>");
                    }
                    CfmEvent::Markdown(Event::Start(Tag::TableCell)) => {
                        let text = writer.inside(close, Self::inline);
                        out.push_str(&format!("<{tag}>{}</{tag}>", paragraph(text.trim(), "")));
                        continue;
                    }
                    _ => {}
                }
                writer.at += 1;
            }
            out
        });
        format!("{out}{rows}</tbody></table>")
    }

    /// A block tag of a raw table.
    fn html_block(&mut self, name: &'static str, attributes: &str, end: usize) -> String {
        let given = tag_attributes(attributes);
        let get = |wanted: &str| {
            given
                .iter()
                .find(|(name, _)| name == wanted)
                .map(|(_, value)| value.as_str())
        };
        let style = |wanted: &str| {
            get("style")?.split(';').find_map(|declaration| {
                let (name, value) = declaration.split_once(':')?;
                (name.trim() == wanted).then(|| value.trim().to_string())
            })
        };
        match name {
            "table" => {
                let mut out = "<table".to_string();
                if let Some(width) = style("--cfm-width") {
                    let width = width.trim_end_matches("px");
                    out.push_str(&format!(" data-table-width=\"{width}\""));
                }
                let layout = get("data-layout").unwrap_or("default");
                out.push_str(&format!(" data-layout=\"{layout}\">"));
                let mut before = String::new();
                let content = self.inside(end, |writer, close| {
                    let mut columns = String::new();
                    let mut rows = String::new();
                    while let Some(event) = writer.peek(close) {
                        match event {
                            CfmEvent::Table(TableToken::Open {
                                name: "colgroup", ..
                            }) => {
                                let cols = writer.inside(close, Self::columns_of_table);
                                columns.push_str(&cols);
                            }
                            CfmEvent::Table(TableToken::Open { name: "tr", .. }) => {
                                let cells = writer.inside(close, Self::flow);
                                rows.push_str(&format!("<tr>{cells}</tr>"));
                            }
                            // Confluence has one body, and the header is its first row.
                            CfmEvent::Table(
                                TableToken::Open {
                                    name: "thead" | "tbody" | "tfoot",
                                    ..
                                }
                                | TableToken::Close(_),
                            ) => writer.at += 1,
                            CfmEvent::Table(TableToken::Open {
                                name: "caption", ..
                            }) => before = writer.inside(close, Self::flow),
                            CfmEvent::Table(TableToken::Text(text)) if text.trim().is_empty() => {
                                writer.at += 1;
                            }
                            // The browser also shows it above the table.
                            _ if is_inline(event) => {
                                let text = writer.inline(close);
                                before.push_str(&paragraph(text.trim(), ""));
                            }
                            _ => {
                                let block = writer.block(close);
                                before.push_str(&block);
                            }
                        }
                    }
                    if !columns.is_empty() {
                        columns = format!("<colgroup>{columns}</colgroup>");
                    }
                    format!("{columns}<tbody>{rows}</tbody>")
                });
                format!("{before}{out}{content}</table>")
            }
            "th" | "td" => {
                let mut out = format!("<{name}");
                for key in ["colspan", "rowspan"] {
                    if let Some(value) = get(key) {
                        out.push_str(&format!(" {key}=\"{value}\""));
                    }
                }
                if let Some(shade) = style("background-color") {
                    out.push_str(&format!(" data-highlight-colour=\"{}\"", escape(&shade)));
                }
                let vertical = get("valign").map(str::to_string);
                if let Some(value) = vertical.or_else(|| style("vertical-align")) {
                    out.push_str(&format!(" valign=\"{value}\""));
                }
                let align = get("align")
                    .map(str::to_string)
                    .or_else(|| style("text-align"));
                let content = self.inside(end, Self::flow);
                let content = match align {
                    Some(align) => {
                        content.replace("<p>", &format!("<p style=\"text-align: {align};\">"))
                    }
                    None => content,
                };
                let content = if content.is_empty() {
                    "<p />".to_string()
                } else {
                    content
                };
                format!("{out}>{content}</{name}>")
            }
            "p" => {
                let text = self.inside(end, Self::inline);
                let style = style("text-align")
                    .map_or_else(String::new, |a| format!(" style=\"text-align: {a};\""));
                paragraph(text.trim(), &style)
            }
            "pre" => {
                let text = self.inside(end, Self::plain_text);
                code_macro("", None, false, text.trim_matches('\n'))
            }
            "ol" => {
                let start = get("start").unwrap_or("1").to_string();
                let content = self.inside(end, Self::flow);
                format!("<ol start=\"{start}\">{content}</ol>")
            }
            "ul" | "li" | "blockquote" => {
                let content = self.inside(end, Self::flow);
                format!("<{name}>{content}</{name}>")
            }
            _ => self.inside(end, Self::flow),
        }
    }

    fn columns_of_table(&mut self, end: usize) -> String {
        let mut out = String::new();
        while let Some(event) = self.peek(end) {
            if let CfmEvent::Table(TableToken::Open {
                name: "col",
                attributes,
            }) = event
            {
                let width = tag_attributes(attributes)
                    .into_iter()
                    .find(|(name, _)| name == "style")
                    .and_then(|(_, style)| {
                        let (_, rest) = style.split_once("width:")?;
                        let width = rest.split(';').next()?.trim().strip_suffix("px")?;
                        width.parse::<f64>().ok()
                    });
                out.push_str(&match width {
                    Some(width) => format!("<col style=\"width: {width:.1}px;\" />"),
                    None => "<col />".to_string(),
                });
            }
            self.at += 1;
        }
        out
    }

    fn plain_text(&mut self, end: usize) -> String {
        let mut out = String::new();
        while let Some(event) = self.peek(end) {
            match event {
                CfmEvent::Markdown(Event::Text(text) | Event::Code(text)) => out.push_str(text),
                CfmEvent::Table(TableToken::Text(text)) => {
                    out.push_str(&unescape(text).unwrap_or_else(|_| text.clone()));
                }
                CfmEvent::Table(TableToken::Open { name: "br", .. })
                | CfmEvent::Markdown(Event::SoftBreak | Event::HardBreak) => out.push('\n'),
                other => out.push_str(other.label().unwrap_or_default()),
            }
            self.at += 1;
        }
        out
    }

    /// Text up to the next block.
    fn inline(&mut self, end: usize) -> String {
        let mut out = String::new();
        let mut size = (None, None);
        while let Some(event) = self.peek(end) {
            if !is_inline(event) {
                break;
            }
            let event = event.clone();
            match event {
                CfmEvent::Markdown(event) => {
                    let (width, align) = std::mem::take(&mut size);
                    let text = self.markdown_inline(event, width, align, end);
                    out.push_str(&text);
                    continue;
                }
                CfmEvent::ImageSize { width, align } => size = (width, align),
                CfmEvent::Status { text, color } => {
                    let mut parameters = parameter("title", &text);
                    let color = match color {
                        StatusColor::Grey => None,
                        StatusColor::Red => Some("Red"),
                        StatusColor::Yellow => Some("Yellow"),
                        StatusColor::Green => Some("Green"),
                        StatusColor::Blue => Some("Blue"),
                        StatusColor::Purple => Some("Purple"),
                    };
                    if let Some(color) = color {
                        parameters.push_str(&parameter("colour", color));
                    }
                    out.push_str(&macro_tag("status", &parameters, ""));
                }
                CfmEvent::Jira { key } => out.push_str(&match &self.jira {
                    Some((server, id)) => macro_tag(
                        "jira",
                        &format!(
                            "{}{}{}",
                            parameter("key", &key),
                            parameter("serverId", id),
                            parameter("server", server)
                        ),
                        "",
                    ),
                    None => {
                        let url = escape(&format!("{}/browse/{key}", self.context.site));
                        format!("<a href=\"{url}\" data-card-appearance=\"inline\">{url}</a>")
                    }
                }),
                CfmEvent::Mention { account_id, .. } => out.push_str(&format!(
                    "<ac:link><ri:user ri:account-id=\"{}\" /></ac:link>",
                    escape(&account_id)
                )),
                CfmEvent::Card { url, .. } => {
                    let (address, anchor) = split_anchor(&url);
                    if let Some((space, title)) = self.unfound.get(address) {
                        out.push_str(&format!(
                            "<ac:link{} ac:card-appearance=\"inline\">{}</ac:link>",
                            anchor_attribute(anchor),
                            page_resource(space, title)
                        ));
                    } else {
                        let url = escape(&url);
                        out.push_str(&format!(
                            "<a href=\"{url}\" data-card-appearance=\"inline\">{url}</a>"
                        ));
                    }
                }
                CfmEvent::Date(date) => out.push_str(&format!("<time datetime=\"{date}\" />")),
                CfmEvent::InlineXml(xml) => {
                    if parse(&xml).is_ok() {
                        out.push_str(&xml);
                    } else {
                        out.push_str(&escape(&xml));
                    }
                }
                CfmEvent::Table(token) => match token {
                    TableToken::Text(text) => {
                        let text = unescape(&text).unwrap_or(text);
                        out.push_str(&escape(&text.replace('\n', " ")));
                    }
                    TableToken::Open { name: "br", .. } => out.push_str("<br />"),
                    TableToken::Open { name, attributes } => {
                        let content = self.inside(end, Self::inline);
                        let name = match name {
                            "b" => "strong",
                            "i" => "em",
                            "s" => "del",
                            name => name,
                        };
                        let style = tag_attributes(&attributes)
                            .into_iter()
                            .find(|(key, _)| key == "style")
                            .map_or_else(String::new, |(_, style)| {
                                format!(" style=\"{};\"", escape(style.trim_end_matches(';')))
                            });
                        out.push_str(&format!("<{name}{style}>{content}</{name}>"));
                        continue;
                    }
                    TableToken::Link { href, .. } => {
                        let content = self.inside(end, Self::inline);
                        let link = self.link(&href, content);
                        out.push_str(&link);
                        continue;
                    }
                    TableToken::Close(_) => {}
                },
                _ => {}
            }
            self.at += 1;
        }
        out
    }

    fn markdown_inline(
        &mut self,
        event: Event<'static>,
        width: Option<u32>,
        align: Option<Align>,
        end: usize,
    ) -> String {
        let tag = match event {
            Event::Start(tag) => tag,
            other => {
                self.at += 1;
                return match other {
                    Event::Text(text) | Event::InlineHtml(text) => escape(&text),
                    Event::Code(text) => format!("<code>{}</code>", escape(&text)),
                    Event::SoftBreak => " ".to_string(),
                    Event::HardBreak => "<br />".to_string(),
                    Event::FootnoteReference(name) => escape(&format!("[^{name}]")),
                    // Only read in a list in which every item is a task.
                    Event::TaskListMarker(_) => String::new(),
                    _ => String::new(),
                };
            }
        };
        match tag {
            Tag::Strong | Tag::Emphasis | Tag::Strikethrough => {
                let name = match tag {
                    Tag::Strong => "strong",
                    Tag::Emphasis => "em",
                    _ => "del",
                };
                let content = self.inside(end, Self::inline);
                format!("<{name}>{content}</{name}>")
            }
            Tag::Link { dest_url, .. } => {
                let content = self.inside(end, Self::inline);
                self.link(&dest_url, content)
            }
            Tag::Image {
                dest_url, title, ..
            } => {
                let alt = self.inside(end, Self::plain_text);
                self.image(&dest_url, &alt, &title, width, align)
            }
            _ => self.inside(end, Self::inline),
        }
    }

    fn link(&mut self, target: &str, content: String) -> String {
        let link = |attributes: &str, resource: &str| {
            format!(
                "<ac:link{attributes}>{resource}<ac:link-body>{content}</ac:link-body></ac:link>"
            )
        };
        if let Some(name) = remote_name(target) {
            return link("", &attachment(&name));
        }
        let (address, anchor) = split_anchor(target);
        let anchored = anchor_attribute(anchor);
        if address.is_empty() && anchor.is_some() {
            return link(&anchored, "");
        }
        let page = self.context.pages.iter().find(|(_, url)| *url == address);
        let page = page.and_then(|(key, _)| key.split_once('/')).or_else(|| {
            let (space, title) = self.unfound.get(address)?;
            Some((space.as_str(), title.as_str()))
        });
        if let Some((space, title)) = page {
            return link(&anchored, &page_resource(space, title));
        }
        let lower = target.to_ascii_lowercase();
        if ["https://", "http://", "mailto:", "tel:"]
            .iter()
            .any(|scheme| lower.starts_with(scheme))
        {
            return format!("<a href=\"{}\">{content}</a>", escape(target));
        }
        self.notes.lost_links.push(target.to_string());
        content
    }

    fn image(
        &mut self,
        target: &str,
        alt: &str,
        caption: &str,
        width: Option<u32>,
        align: Option<Align>,
    ) -> String {
        let lower = target.to_ascii_lowercase();
        let (resource, name) = if let Some(name) = remote_name(target) {
            (attachment(&name), name)
        } else if lower.starts_with("https://") || lower.starts_with("http://") {
            let resource = format!("<ri:url ri:value=\"{}\" />", escape(target));
            (resource, String::new())
        } else {
            self.notes.lost_links.push(target.to_string());
            return escape(if alt.is_empty() { target } else { alt });
        };
        let (align, layout) = match align {
            Some(Align::Left) => ("left", "align-start"),
            Some(Align::Right) => ("right", "align-end"),
            Some(Align::Wide) => ("center", "wide"),
            Some(Align::Full) => ("center", "full-width"),
            Some(Align::Center) | None => ("center", "center"),
        };
        let mut out = format!("<ac:image ac:align=\"{align}\" ac:layout=\"{layout}\"");
        if let Some((_, size)) = self.images.iter().find(|(known, _)| *known == name) {
            out.push_str(size);
        }
        if let Some(width) = width {
            out.push_str(&format!(" ac:custom-width=\"true\" ac:width=\"{width}\""));
        }
        if !alt.is_empty() {
            out.push_str(&format!(" ac:alt=\"{}\"", escape(alt)));
        }
        out.push('>');
        out.push_str(&resource);
        if !caption.is_empty() {
            let mut text = String::new();
            for (part, address) in caption_parts(caption) {
                let part = escape(&part);
                text.push_str(&match address {
                    Some(address) => self.link(&address, part),
                    None => part,
                });
            }
            out.push_str(&format!("<ac:caption><p>{text}</p></ac:caption>"));
        }
        out.push_str("</ac:image>");
        out
    }
}

fn is_inline(event: &CfmEvent) -> bool {
    match event {
        CfmEvent::Markdown(event) => matches!(
            event,
            Event::Text(_)
                | Event::Code(_)
                | Event::InlineHtml(_)
                | Event::SoftBreak
                | Event::HardBreak
                | Event::FootnoteReference(_)
                | Event::TaskListMarker(_)
                | Event::Start(
                    Tag::Strong
                        | Tag::Emphasis
                        | Tag::Strikethrough
                        | Tag::Link { .. }
                        | Tag::Image { .. }
                )
        ),
        CfmEvent::Status { .. }
        | CfmEvent::Jira { .. }
        | CfmEvent::Mention { .. }
        | CfmEvent::Card { large: false, .. }
        | CfmEvent::Date(_)
        | CfmEvent::InlineXml(_)
        | CfmEvent::ImageSize { .. } => true,
        CfmEvent::Table(token) => match token {
            TableToken::Text(_) | TableToken::Link { .. } => true,
            TableToken::Open { name, .. } | TableToken::Close(name) => matches!(
                *name,
                "br" | "strong"
                    | "b"
                    | "em"
                    | "i"
                    | "u"
                    | "s"
                    | "del"
                    | "sub"
                    | "sup"
                    | "code"
                    | "span"
                    | "a"
            ),
        },
        _ => false,
    }
}

fn paragraph(text: &str, attributes: &str) -> String {
    if text.is_empty() || text == "&nbsp;" {
        "<p />".to_string()
    } else {
        format!("<p{attributes}>{text}</p>")
    }
}

fn split_anchor(target: &str) -> (&str, Option<&str>) {
    match target.split_once('#') {
        Some((address, anchor)) => (address, Some(anchor)),
        None => (target, None),
    }
}

fn anchor_attribute(anchor: Option<&str>) -> String {
    anchor.map_or_else(String::new, |anchor| {
        format!(" ac:anchor=\"{}\"", escape(anchor))
    })
}

fn page_resource(space: &str, title: &str) -> String {
    let space = if space.is_empty() {
        String::new()
    } else {
        format!(" ri:space-key=\"{}\"", escape(space))
    };
    format!("<ri:page{space} ri:content-title=\"{}\" />", escape(title))
}

fn attachment(name: &str) -> String {
    format!("<ri:attachment ri:filename=\"{}\" />", escape(name))
}

fn adf_attribute(key: &str, value: &str) -> String {
    format!(
        "<ac:adf-attribute key=\"{key}\">{}</ac:adf-attribute>",
        escape(value)
    )
}

fn code_macro(language: &str, width: Option<u32>, wrap: bool, text: &str) -> String {
    let mut parameters = String::new();
    if !language.is_empty() {
        parameters.push_str(&parameter("language", language));
    }
    if let Some(width) = width {
        parameters.push_str(&parameter("breakoutMode", "wide"));
        parameters.push_str(&parameter("breakoutWidth", &width.to_string()));
    }
    if wrap {
        parameters.push_str(&parameter("wrap", "true"));
    }
    let text = cdata(text.strip_suffix('\n').unwrap_or(text));
    let body = format!("<ac:plain-text-body>{text}</ac:plain-text-body>");
    macro_tag("code", &parameters, &body)
}

/// The attributes of a tag that the parser of raw tables wrote.
fn tag_attributes(attributes: &str) -> Vec<(String, String)> {
    let Ok(nodes) = parse(&format!("<x{attributes} />")) else {
        return Vec::new();
    };
    nodes
        .into_iter()
        .find_map(|node| match node {
            Node::Element(element) => Some(element.attributes),
            Node::Text { .. } => None,
        })
        .unwrap_or_default()
}

fn same_columns(parts: &[Part], blocks: &[Block], body: &str) -> bool {
    parts.len() == blocks.len()
        && parts.iter().zip(blocks).all(|(part, block)| {
            block.inside.as_ref().is_some_and(|inside| {
                !inside.blocks.is_empty() && inside.open == part.open_line(body)
            })
        })
}

/// Splits `range` where blocks are not next to each other in the same cell or layout.
fn siblings(old: &str, blocks: &[Block], range: Range<usize>) -> Vec<Range<usize>> {
    let mut runs = Vec::new();
    let mut start = range.start;
    for next in range.start + 1..range.end {
        if old[blocks[next - 1].range.end..blocks[next].range.start].contains("ac:layout") {
            runs.push(start..next);
            start = next;
        }
    }
    runs.push(start..range.end);
    runs
}

/// Where a new block goes that replaces none.
fn insertion(
    blocks: &[Block],
    at: usize,
    within: &Range<usize>,
    outside: Spot,
) -> (Range<usize>, Spot) {
    let before = at.checked_sub(1).map(|index| &blocks[index]);
    let after = blocks.get(at);
    match (before, after) {
        // Inside a cell is simpler than a section of its own.
        (Some(before), Some(after)) if before.spot == Spot::Section && after.spot == Spot::Cell => {
            (after.range.start..after.range.start, Spot::Cell)
        }
        (Some(before), _) => (before.range.end..before.range.end, before.spot),
        (None, Some(after)) => (after.range.start..after.range.start, after.spot),
        (None, None) => (within.end..within.end, outside),
    }
}

/// `pieces` say whether they are a section of a layout.
fn place_in_layout(pieces: Vec<(bool, String)>, spot: Spot) -> String {
    let mut out = String::new();
    // In a layout, text needs a cell around it, and a section cannot be in a cell.
    let mut in_cell = spot != Spot::Section;
    for (is_section, xhtml) in pieces {
        match (spot, is_section) {
            (Spot::Plain, false) => out.push_str(&xhtml),
            (Spot::Plain, true) => out.push_str(&format!("<ac:layout>{xhtml}</ac:layout>")),
            (_, false) => {
                if !in_cell {
                    out.push_str(FULL_SECTION.0);
                    in_cell = true;
                }
                out.push_str(&xhtml);
            }
            (_, true) => {
                if in_cell {
                    out.push_str(FULL_SECTION.1);
                    in_cell = false;
                }
                out.push_str(&xhtml);
            }
        }
    }
    match spot {
        Spot::Cell if !in_cell => out.push_str(FULL_SECTION.0),
        Spot::Section if in_cell => out.push_str(FULL_SECTION.1),
        _ => {}
    }
    out
}

/// Sets the comments of the old block again, if their text is in the new one exactly once.
fn attach_comments(xhtml: String, old: &str) -> String {
    let Ok(nodes) = parse(old) else { return xhtml };
    let mut out = xhtml;
    for (id, text) in markers(&nodes) {
        if let Some(attached) = attach(&out, &id, &text) {
            out = attached;
        }
    }
    out
}

fn attach(xhtml: &str, id: &str, commented: &str) -> Option<String> {
    fn texts<'n>(nodes: &'n [Node], out: &mut Vec<(&'n str, Range<usize>)>) {
        for node in nodes {
            match node {
                Node::Text { text, range } => out.push((text, range.clone())),
                Node::Element(element) => {
                    let is_text = !matches!(
                        element.name.as_str(),
                        "ac:parameter"
                            | "ac:plain-text-body"
                            | "ac:adf-attribute"
                            | "ac:task-id"
                            | "ac:task-status"
                    );
                    if is_text {
                        texts(&element.children, out);
                    }
                }
            }
        }
    }
    if commented.trim().is_empty() {
        return None;
    }
    let nodes = parse(xhtml).ok()?;
    let mut found = Vec::new();
    texts(&nodes, &mut found);
    let all: String = found.iter().map(|(text, _)| *text).collect();
    let start = all.find(commented)?;
    if all.rfind(commented) != Some(start) {
        return None;
    }
    let end = start + commented.len();
    let mut out = xhtml.to_string();
    let mut at = all.len();
    for (text, range) in found.into_iter().rev() {
        at -= text.len();
        let (from, to) = (start.max(at), end.min(at + text.len()));
        if from >= to {
            continue;
        }
        let (from, to) = (from - at, to - at);
        out.replace_range(
            range,
            &format!(
                "{}<ac:inline-comment-marker ac:ref=\"{}\">{}</ac:inline-comment-marker>{}",
                escape(&text[..from]),
                escape(id),
                escape(&text[from..to]),
                escape(&text[to..])
            ),
        );
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::confluence::import::Imported;

    const SITE: &str = "https://acme.atlassian.net";

    fn context() -> Context {
        Context {
            site: SITE.to_string(),
            ..Context::default()
        }
    }

    fn import(xhtml: &str) -> Imported {
        to_cfm(xhtml, &context()).unwrap()
    }

    /// Imports a page, edits its text and writes it again.
    fn edit(xhtml: &str, edit: impl FnOnce(&str) -> String) -> Published {
        let page = import(xhtml);
        let old = Old {
            xhtml,
            blocks: &page.blocks,
        };
        to_storage(&edit(&page.body), old, &context(), None).unwrap()
    }

    fn new_page(body: &str) -> Published {
        to_storage(body, Old::default(), &context(), None).unwrap()
    }

    fn marker(id: &str, text: &str) -> String {
        format!("<ac:inline-comment-marker ac:ref=\"{id}\">{text}</ac:inline-comment-marker>")
    }

    const INFO: &str = "<ac:structured-macro ac:name=\"info\" ac:schema-version=\"1\" ac:macro-id=\"m-1\"><ac:rich-text-body><p>In a panel</p><p local-id=\"p-2\">Second</p></ac:rich-text-body></ac:structured-macro>";
    const TABLE: &str = "<table data-layout=\"default\" ac:local-id=\"t-1\"><tbody><tr><th><p>Name</p></th><th><p>Value</p></th></tr><tr><td><p>a</p></td><td><p>1</p></td></tr></tbody></table>";
    const UNKNOWN: &str = "<ac:structured-macro ac:name=\"roadmap\" ac:macro-id=\"m-9\"><ac:parameter ac:name=\"x\">1</ac:parameter></ac:structured-macro>";

    #[test]
    fn a_page_without_a_change_is_published_byte_for_byte() {
        let pages = [
            String::new(),
            "<p local-id=\"p-1\">One &amp; two&nbsp;three</p><p /><p>Four</p>".to_string(),
            format!("<h1 local-id=\"h\">Title</h1>{INFO}{TABLE}{UNKNOWN}<p />"),
            "<ul local-id=\"u\"><li><p>a</p><ul><li><p>b</p></li></ul></li></ul><ol start=\"1\"><li><p>c</p></li></ol>".to_string(),
            "<ac:layout><ac:layout-section ac:type=\"fixed-width\"><ac:layout-cell><p>Top</p></ac:layout-cell></ac:layout-section><ac:layout-section ac:type=\"two_equal\"><ac:layout-cell><p>L</p></ac:layout-cell><ac:layout-cell><p>R</p></ac:layout-cell></ac:layout-section></ac:layout>".to_string(),
            format!("<p>With a {} in it</p>", marker("c-1", "comment")),
        ];
        for xhtml in pages {
            let published = edit(&xhtml, str::to_string);
            assert_eq!(published.xhtml, xhtml);
            assert_eq!(published.notes, Notes::default(), "{xhtml}");
        }
    }

    #[test]
    fn only_the_changed_block_is_converted() {
        let before = format!("<h1 local-id=\"h\">Title</h1><p local-id=\"p\">Old text</p>{INFO}");
        let published = edit(&before, |body| body.replace("Old text", "New **text**"));
        assert_eq!(
            published.xhtml,
            format!("<h1 local-id=\"h\">Title</h1><p>New <strong>text</strong></p>{INFO}")
        );
        assert!(published.notes.different.is_empty());
    }

    #[test]
    fn a_container_keeps_its_tag_and_its_other_blocks() {
        let published = edit(INFO, |body| body.replace("In a panel", "Changed"));
        assert_eq!(
            published.xhtml,
            INFO.replace("<p>In a panel</p>", "<p>Changed</p>")
        );
    }

    #[test]
    fn blocks_are_added_removed_and_moved_in_place() {
        let page = "<p local-id=\"a\">A</p><p local-id=\"b\">B</p><p local-id=\"c\">C</p>";
        let write = |body: &str| edit(page, |_| body.to_string()).xhtml;
        assert_eq!(
            write("A\n\nnew\n\nB\n\nC"),
            "<p local-id=\"a\">A</p><p>new</p><p local-id=\"b\">B</p><p local-id=\"c\">C</p>"
        );
        assert_eq!(
            write("A\n\nC"),
            "<p local-id=\"a\">A</p><p local-id=\"c\">C</p>"
        );
        assert_eq!(
            write("C\n\nA\n\nB"),
            "<p local-id=\"c\">C</p><p local-id=\"a\">A</p><p local-id=\"b\">B</p>"
        );
        assert_eq!(write(""), "");
    }

    #[test]
    fn a_changed_macro_keeps_the_parameters_that_are_not_shown() {
        let code = "<ac:structured-macro ac:name=\"code\"><ac:parameter ac:name=\"language\">rust</ac:parameter><ac:parameter ac:name=\"linenumbers\">true</ac:parameter><ac:plain-text-body><![CDATA[let a = 1;]]></ac:plain-text-body></ac:structured-macro>";
        let xhtml = edit(code, |body| body.replace("a = 1", "a = 2")).xhtml;
        assert!(xhtml.contains("<![CDATA[let a = 2;]]>"), "{xhtml}");
        assert!(
            xhtml.contains("<ac:parameter ac:name=\"linenumbers\">true</ac:parameter>"),
            "{xhtml}"
        );
        assert_eq!(xhtml.matches("ac:name=\"language\"").count(), 1, "{xhtml}");
    }

    #[test]
    fn a_comment_stays_on_its_text_if_that_is_there_once() {
        let page = format!("<p>The {} text here</p>", marker("c-1", "commented"));
        let kept = edit(&page, |body| body.replace("here", "there"));
        assert_eq!(
            kept.xhtml,
            format!("<p>The {} text there</p>", marker("c-1", "commented"))
        );
        assert!(kept.notes.detached_comments.is_empty());

        for new in ["The other text", "commented and commented"] {
            let lost = edit(&page, |_| new.to_string());
            assert_eq!(lost.notes.detached_comments, ["commented"], "{new}");
        }
    }

    #[test]
    fn a_comment_can_start_with_any_letter() {
        for text in ["état", "“quoted”", "🙂 smile"] {
            let page = format!("<p>The {} text here</p>", marker("c-1", text));
            let published = edit(&page, |body| body.replace("here", "there"));
            assert!(
                published.xhtml.contains(&marker("c-1", text)),
                "{}",
                published.xhtml
            );
        }
    }

    const LAYOUT: &str = "<ac:layout><ac:layout-section ac:type=\"fixed-width\"><ac:layout-cell><p>Top</p></ac:layout-cell></ac:layout-section><ac:layout-section ac:type=\"two_equal\"><ac:layout-cell><p>Left</p></ac:layout-cell><ac:layout-cell><p>Right</p></ac:layout-cell></ac:layout-section><ac:layout-section ac:type=\"fixed-width\"><ac:layout-cell><p>End</p></ac:layout-cell></ac:layout-section></ac:layout>";

    #[test]
    fn a_change_inside_a_layout_keeps_the_sections() {
        for (old, new) in [("Top", "Tip"), ("Left", "Links"), ("End", "Fin")] {
            let published = edit(LAYOUT, |body| body.replace(old, new));
            assert_eq!(published.xhtml, LAYOUT.replace(old, new));
        }
        let more = edit(LAYOUT, |body| body.replace("Top", "Top\n\nMore")).xhtml;
        assert_eq!(more, LAYOUT.replace("<p>Top</p>", "<p>Top</p><p>More</p>"));
    }

    #[test]
    fn text_and_the_columns_next_to_it_can_change_together() {
        for (old, new) in [
            (["Top", "Left"], ["Tip", "Links"]),
            (["Right", "End"], ["Rechts", "Fin"]),
            (["Top", "End"], ["Tip", "Fin"]),
        ] {
            let page = import(LAYOUT);
            let body = page.body.replace(old[0], new[0]).replace(old[1], new[1]);
            let old_page = Old {
                xhtml: LAYOUT,
                blocks: &page.blocks,
            };
            let published = to_storage(&body, old_page, &context(), None)
                .unwrap_or_else(|err| panic!("{new:?}: {err}"));
            assert_eq!(import(&published.xhtml).body, body);
        }
    }

    #[test]
    fn text_in_a_layout_and_next_to_it_can_change_together() {
        let page = format!("<p>Before</p>{LAYOUT}<p>After</p>");
        for (old, new) in [
            (["Before", "Top"], ["Vor", "Tip"]),
            (["End", "After"], ["Fin", "Nach"]),
        ] {
            let body = |body: &str| body.replace(old[0], new[0]).replace(old[1], new[1]);
            let expected = body(&import(&page).body);
            let published = edit(&page, body);
            assert_eq!(import(&published.xhtml).body, expected);
        }
    }

    fn diagram(source: &str, fallback: &str) -> String {
        format!(
            "<ac:adf-extension><ac:adf-node type=\"extension\"><ac:adf-attribute key=\"extension-key\">mermaid-app/static/mermaid</ac:adf-attribute><ac:adf-attribute key=\"parameters\"><ac:adf-parameter key=\"local-id\">0f0f0f0f-0000-4000-8000-0f0f0f0f0f0f</ac:adf-parameter><ac:adf-parameter key=\"guest-params\"><ac:adf-parameter key=\"code\">{source}</ac:adf-parameter></ac:adf-parameter></ac:adf-attribute></ac:adf-node>{fallback}</ac:adf-extension>"
        )
    }

    #[test]
    fn a_changed_diagram_keeps_the_app() {
        let page = diagram("graph TD", "");
        assert_eq!(import(&page).body, "```mermaid\ngraph TD\n```");
        let published = edit(&page, |body| body.replace("TD", "LR --&gt; x"));
        assert_eq!(published.notes.diagrams_as_code, 0, "{}", published.xhtml);
        assert!(published.xhtml.contains("mermaid-app/static/mermaid"));
        assert!(
            !published.xhtml.contains("0f0f0f0f-0000"),
            "two diagrams must not have one ID: {}",
            published.xhtml
        );
    }

    #[test]
    fn a_changed_diagram_drops_the_copy_for_old_readers() {
        let inner = diagram("graph TD", "");
        let node = inner
            .strip_prefix("<ac:adf-extension>")
            .and_then(|rest| rest.strip_suffix("</ac:adf-extension>"))
            .unwrap();
        let page = diagram(
            "graph TD",
            &format!("<ac:adf-fallback>{node}</ac:adf-fallback>"),
        );
        let published = edit(&page, |body| body.replace("TD", "LR and much longer"));
        assert_eq!(published.notes.diagrams_as_code, 0, "{}", published.xhtml);
        assert!(
            !published.xhtml.contains("adf-fallback"),
            "{}",
            published.xhtml
        );
        assert!(
            published
                .xhtml
                .ends_with("</ac:adf-node></ac:adf-extension>")
        );
    }

    #[test]
    fn a_diagram_without_the_app_becomes_code() {
        let lone = new_page("```mermaid\ngraph TD\n```");
        assert_eq!(lone.notes.diagrams_as_code, 1);
        assert!(lone.xhtml.contains("ac:name=\"code\""), "{}", lone.xhtml);

        let other = diagram("graph TD", "");
        let taken = to_storage(
            "```mermaid\npie\n```",
            Old::default(),
            &context(),
            Some(&other),
        )
        .unwrap();
        assert_eq!(taken.notes.diagrams_as_code, 0);
        assert!(taken.xhtml.contains(">pie</ac:adf-parameter>"));
    }

    #[test]
    fn a_new_page_is_read_back_the_same() {
        for body in [
            "# Title\n\nText with **bold**, *em*, ~~old~~ and `code`.",
            "- a\n- b\n  - c\n\n1. one\n2. two",
            "- [x] done\n- [ ] open",
            "> quoted",
            "---",
            "```rust\nlet a = \"]]>\";\n```",
            "| A | B |\n| --- | --- |\n| 1 | 2 |",
            ":::info[Title]\nText\n:::",
            ":::warning\nText\n:::",
            ":::success\nText\n:::",
            ":::error\nText\n:::",
            ":::note\nText\n:::",
            ":::expand[More]\nText\n:::",
            ":::columns\n:::column{width=50}\nL\n:::\n\n:::column{width=50}\nR\n:::\n:::",
            ":status[DONE]{color=green} and :date[2026-12-28]",
            ":mention[@Ada]{id=abc-1}",
            "::toc{maxLevel=3}",
            "[text](https://example.com/a?b=1&c=2) and [here](#part)",
            "![a](confluence:a.png \"A caption\"){width=300}",
        ] {
            let mut context = context();
            context.names.insert("abc-1".into(), "Ada".into());
            let published = to_storage(body, Old::default(), &context, None).unwrap();
            assert_eq!(published.notes, Notes::default(), "{body}");
            let again = to_cfm(&published.xhtml, &context).unwrap();
            assert!(again.report.kept.is_empty(), "{body}: {:?}", again.report);
            assert!(again.report.failed.is_empty(), "{body}: {:?}", again.report);
            assert_eq!(look(&again.body), look(body), "{}", again.body);
        }
    }

    #[test]
    fn a_link_to_a_document_without_a_page_becomes_text() {
        let published = new_page("See [the plan](./plan.md) and ![pic](./_assets/a/b.png)");
        assert_eq!(published.xhtml, "<p>See the plan and pic</p>");
        assert_eq!(
            published.notes.lost_links,
            ["./plan.md", "./_assets/a/b.png"]
        );
        let script = new_page("[x](javascript:alert%281%29)");
        assert!(!script.xhtml.contains("javascript"), "{}", script.xhtml);
    }

    #[test]
    fn a_link_to_a_known_page_names_the_page() {
        let mut context = context();
        let url = format!("{SITE}/wiki/spaces/ENG/pages/7");
        context.pages.insert("ENG/The Page".into(), url.clone());
        let body = format!("[go]({url}#Part)");
        let published = to_storage(&body, Old::default(), &context, None).unwrap();
        assert_eq!(
            published.xhtml,
            "<p><ac:link ac:anchor=\"Part\"><ri:page ri:space-key=\"ENG\" ri:content-title=\"The Page\" /><ac:link-body>go</ac:link-body></ac:link></p>"
        );
    }

    #[test]
    fn a_changed_sentence_keeps_a_link_to_a_page_that_was_not_found() {
        let link = "<ac:link><ri:page ri:content-title=\"Secret\" /><ac:link-body>there</ac:link-body></ac:link>";
        let page = format!("<p>Old {link}</p>");
        let published = edit(&page, |body| body.replace("Old", "New"));
        assert_eq!(published.xhtml, format!("<p>New {link}</p>"));
    }

    #[test]
    fn text_of_a_document_cannot_add_markup_to_the_page() {
        let published = new_page("a &lt;script&gt; \\<b\\> & \"c\"\n\n```\n]]><p>x</p>\n```");
        assert!(!published.xhtml.contains("<script"), "{}", published.xhtml);
        assert!(!published.xhtml.contains("<b>"), "{}", published.xhtml);
        let nodes = parse(&published.xhtml).unwrap();
        assert_eq!(nodes.len(), 2, "{}", published.xhtml);
    }

    #[test]
    fn the_longest_common_part_is_found() {
        assert_eq!(common(&["a", "b", "c"], &["a", "x", "c"]), [(0, 0), (2, 2)]);
        assert_eq!(common(&["a", "b", "c", "d"], &["b", "d"]), [(1, 0), (3, 1)]);
        assert!(common(&[], &["a"]).is_empty());
        assert_eq!(common(&["a", "a"], &["a"]).len(), 1);
    }
}
