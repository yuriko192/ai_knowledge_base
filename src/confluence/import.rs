//! From storage XHTML to Confluence-flavored Markdown. What cannot be expressed is kept as XML, and
//! every block is read back and compared, so that no text of a page is lost silently.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{
    blocks::{Block, Inside, Spot, split, text_of, without_spaces},
    inline::{
        Converted, Mark, Piece, Place, Unsupported, attachment_name, destination, directive_label,
        escape, is_inline, remote_file, to_html, to_markdown, visible_text,
    },
    storage::{Element, Node, descendants, parse},
};
use crate::{
    error::Result,
    markdown::{cfm, table::color},
};

/// What the XHTML of a page refers to but does not contain. The same context always gives the same
/// document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Context {
    /// For example `https://acme.atlassian.net`.
    pub site: String,
    /// By account ID.
    pub names: BTreeMap<String, String>,
    /// The addresses of linked pages, by `page_key`.
    pub pages: BTreeMap<String, String>,
}

pub fn page_key(space_key: Option<&str>, title: &str) -> String {
    format!("{}/{title}", space_key.unwrap_or_default())
}

/// What an import could not express as Markdown.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// How often each macro or element stayed XML.
    pub kept: BTreeMap<String, usize>,
    /// The start of each block that did not have the same text after the conversion.
    pub failed: Vec<String>,
}

impl Report {
    pub fn kept_total(&self) -> usize {
        self.kept.values().sum()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Imported {
    pub body: String,
    pub blocks: Vec<Block>,
    pub report: Report,
}

/// What has to be looked up before the conversion.
#[derive(Debug, Default)]
pub struct References {
    pub people: BTreeSet<String>,
    /// Space key and title.
    pub pages: BTreeSet<(Option<String>, String)>,
}

pub fn references(xhtml: &str) -> Result<References> {
    let nodes = parse(xhtml)?;
    let mut found = References::default();
    for element in descendants(&nodes) {
        if element.name != "ac:link" {
            continue;
        }
        if let Some(id) = element
            .child("ri:user")
            .and_then(|user| user.attribute("ri:account-id"))
        {
            found.people.insert(id.to_string());
        }
        if let Some(page) = element.child("ri:page") {
            let title = page.attribute("ri:content-title").unwrap_or_default();
            let space = page.attribute("ri:space-key").map(str::to_string);
            if !title.is_empty() {
                found.pages.insert((space, title.to_string()));
            }
        }
    }
    Ok(found)
}

pub fn to_cfm(xhtml: &str, context: &Context) -> Result<Imported> {
    let nodes = parse(xhtml)?;
    let mut converter = Converter {
        context,
        xhtml,
        report: Report::default(),
    };
    let mut blocks = converter.flow(&nodes, false);
    // Blocks that are right alone can still change each other, for example two lists.
    let body = loop {
        let body = join(&blocks);
        let events = cfm::parse(&body).events;
        let parts = split(&events);
        let wrong = (0..blocks.len().max(parts.len())).find(|&index| {
            match (blocks.get(index), parts.get(index)) {
                (Some(block), Some(part)) => part.text(&body) != block.cfm,
                _ => true,
            }
        });
        let Some(index) = wrong.map(|index| index.min(blocks.len().saturating_sub(1))) else {
            break body;
        };
        if blocks.is_empty() || is_xml(&blocks[index]) {
            break body;
        }
        let range = blocks[index].range.clone();
        let spot = blocks[index].spot;
        converter.failed(&blocks[index].cfm.clone());
        blocks[index] = Block {
            spot,
            ..xml_block(&xhtml[range.clone()], range)
        };
    };
    Ok(Imported {
        body,
        blocks,
        report: converter.report,
    })
}

fn is_xml(block: &Block) -> bool {
    block
        .cfm
        .trim_start_matches('`')
        .starts_with("confluence-xml")
}

fn join(blocks: &[Block]) -> String {
    let texts: Vec<&str> = blocks.iter().map(|block| block.cfm.as_str()).collect();
    texts.join("\n\n")
}

pub fn fenced(info: &str, content: &str) -> String {
    let longest = content
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}{info}\n{content}\n{fence}")
}

fn xml_block(xml: &str, range: std::ops::Range<usize>) -> Block {
    Block {
        cfm: fenced("confluence-xml", xml),
        range,
        spot: Spot::Plain,
        inside: None,
    }
}

fn indent(text: &str, by: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
            if !line.is_empty() {
                out.push_str(by);
            }
        }
        out.push_str(line);
    }
    out
}

fn quote(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            if line.is_empty() {
                ">".to_string()
            } else {
                format!("> {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn whole_number(value: &str) -> Option<u32> {
    let number: f64 = value.trim().trim_end_matches("px").parse().ok()?;
    let number = number.round();
    (1.0..=100_000.0).contains(&number).then_some(number as u32)
}

/// ` {a=1 b=2}` without the space, or nothing.
fn attributes(values: &[(&str, Option<String>)]) -> String {
    let written: Vec<String> = values
        .iter()
        .filter_map(|(name, value)| Some(format!("{name}={}", value.as_ref()?)))
        .collect();
    if written.is_empty() {
        String::new()
    } else {
        format!("{{{}}}", written.join(" "))
    }
}

/// The value of an attribute, in quotes if it needs them.
fn attribute_value(value: &str) -> Converted<String> {
    if value.is_empty() || value.contains(['"', '\n']) {
        return Err(Unsupported);
    }
    Ok(if value.contains([' ', '{', '}']) {
        format!("\"{value}\"")
    } else {
        value.to_string()
    })
}

fn title_label(title: Option<String>) -> String {
    match title.as_deref().map(str::trim) {
        Some(title) if !title.is_empty() => format!("[{}]", directive_label(title)),
        _ => String::new(),
    }
}

/// The formatting of a paragraph that Markdown cannot express.
enum ParagraphStyle {
    None,
    Align(&'static str),
    Other,
}

fn paragraph_style(element: &Element) -> ParagraphStyle {
    let mut found = ParagraphStyle::None;
    for declaration in element.attribute("style").unwrap_or_default().split(';') {
        let Some((name, value)) = declaration.split_once(':') else {
            continue;
        };
        match (name.trim(), value.trim()) {
            ("text-align", "center") => found = ParagraphStyle::Align("center"),
            ("text-align", "right" | "end") => found = ParagraphStyle::Align("right"),
            ("text-align", "justify") => found = ParagraphStyle::Align("justify"),
            ("margin-left", value) if whole_number(value).is_some() => {
                return ParagraphStyle::Other;
            }
            _ => {}
        }
    }
    found
}

impl Context {
    pub fn page_url(&self, space_key: Option<&str>, title: &str) -> String {
        if let Some(url) = self.pages.get(&page_key(space_key, title)) {
            return url.clone();
        }
        let mut url = format!("{}/wiki/search?text=", self.site);
        let encoded = remote_file(title);
        url.push_str(encoded.strip_prefix(cfm::REMOTE_FILE).unwrap_or(&encoded));
        // Pages of two spaces can have the same title.
        if let Some(space) = space_key {
            url.push_str("&spaces=");
            url.push_str(space);
        }
        url
    }

    pub fn image(&self, xhtml: &str, element: &Element) -> Converted<String> {
        if element.attribute("ac:href").is_some() {
            return Err(Unsupported);
        }
        let (source, name) = if let Some(filename) = attachment_name(element) {
            (remote_file(filename), filename)
        } else {
            let url = element
                .child("ri:url")
                .and_then(|url| url.attribute("ri:value"))
                .ok_or(Unsupported)?;
            (destination(url), url)
        };
        let alt = element
            .attribute("ac:alt")
            .filter(|alt| !alt.trim().is_empty())
            .unwrap_or(name)
            .replace(['\n', '\r'], " ");

        let title = match element.child("ac:caption") {
            Some(caption) => self.caption(xhtml, caption)?,
            None => String::new(),
        };
        let title = if title.is_empty() {
            String::new()
        } else {
            let escaped = title
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('&', "&amp;");
            format!(" \"{escaped}\"")
        };

        let layout = element.attribute("ac:layout").unwrap_or_default();
        let align = match (layout, element.attribute("ac:align").unwrap_or_default()) {
            ("align-start" | "wrap-left", _) | ("", "left") => Some("left"),
            ("align-end" | "wrap-right", _) | ("", "right") => Some("right"),
            ("wide", _) => Some("wide"),
            ("full-width", _) => Some("full"),
            _ => None,
        };
        let width = element.attribute("ac:width").and_then(whole_number);
        let size = attributes(&[
            ("width", width.map(|width| width.to_string())),
            ("align", align.map(str::to_string)),
        ]);
        Ok(format!(
            "![{}]({source}{title}){size}",
            escape(alt.trim(), Place::Paragraph, false)
        ))
    }

    /// Only links are formatted in a caption, so other formatting is lost, but no text.
    fn caption(&self, xhtml: &str, element: &Element) -> Converted<String> {
        let paragraphs: Vec<&Element> = element.elements().filter(|e| e.name == "p").collect();
        let nodes: Vec<&[Node]> = if paragraphs.is_empty() {
            vec![&element.children]
        } else {
            paragraphs.iter().map(|p| p.children.as_slice()).collect()
        };
        let mut lines = Vec::new();
        for nodes in nodes {
            let mut line = String::new();
            for run in self.runs(xhtml, nodes)? {
                let text = match run.piece {
                    Piece::Text(text) => text,
                    Piece::Break => " ".to_string(),
                    Piece::Directive(_) | Piece::Markdown(_) => return Err(Unsupported),
                };
                let text = directive_label(&text);
                let link = run.marks.iter().find_map(|mark| match mark {
                    Mark::Link(url) => Some(url),
                    _ => None,
                });
                match link {
                    Some(url) => line.push_str(&format!("[{text}]({})", destination(url))),
                    None => line.push_str(&text),
                }
            }
            if !line.is_empty() {
                lines.push(line);
            }
        }
        Ok(lines.join(" "))
    }
}

struct Converter<'a> {
    context: &'a Context,
    xhtml: &'a str,
    report: Report,
}

/// A cell of a table with its attributes.
struct Cell<'a> {
    element: &'a Element,
    header: bool,
}

struct ContainerStyle {
    open: String,
    close: &'static str,
}

impl ContainerStyle {
    fn new(open: String) -> Self {
        Self { open, close: ":::" }
    }
}

impl Converter<'_> {
    fn failed(&mut self, text: &str) {
        const MAX_CHARS: usize = 80;
        let line = text.lines().next().unwrap_or_default();
        self.report
            .failed
            .push(line.chars().take(MAX_CHARS).collect());
    }

    fn keep_xml(&mut self, nodes: &[Node]) -> Block {
        let name = nodes
            .iter()
            .find_map(Node::element)
            .map_or_else(|| "text".to_string(), element_label);
        *self.report.kept.entry(name).or_default() += 1;
        let start = nodes.first().map_or(0, |node| node.range().start);
        let end = nodes.last().map_or(start, |node| node.range().end);
        xml_block(&self.xhtml[start..end], start..end)
    }

    /// The blocks of a page, a cell, a list item or a container.
    fn flow(&mut self, nodes: &[Node], cell: bool) -> Vec<Block> {
        let mut out: Vec<Block> = Vec::new();
        // The empty paragraphs that wait for a block after them.
        let mut blanks: Vec<Block> = Vec::new();
        let mut last_list: Option<(bool, bool)> = None;
        let mut at = 0;
        while at < nodes.len() {
            let start = at;
            at += 1;
            if nodes[start].is_blank() {
                continue;
            }
            if is_inline(&nodes[start]) {
                while at < nodes.len() && is_inline(&nodes[at]) {
                    at += 1;
                }
            }
            let unit = &nodes[start..at];

            let ordered = match unit {
                [Node::Element(e)] => match e.name.as_str() {
                    "ol" => Some(true),
                    "ul" | "ac:task-list" => Some(false),
                    _ => None,
                },
                _ => None,
            };
            let other_marker = blanks.is_empty()
                && matches!((ordered, last_list), (Some(new), Some((old, false))) if new == old);

            let before = self.report.clone();
            let converted = match self.unit(unit, cell, other_marker) {
                Ok(None) => {
                    let range = unit[0].range().start..unit[unit.len() - 1].range().end;
                    blanks.push(Block {
                        cfm: "&nbsp;".to_string(),
                        range,
                        spot: Spot::Plain,
                        inside: None,
                    });
                    continue;
                }
                Ok(Some(blocks)) if self.is_complete(unit, &blocks, cell) => Some(blocks),
                Ok(Some(blocks)) => {
                    let text = blocks.first().map(|b| b.cfm.clone()).unwrap_or_default();
                    self.report = before;
                    self.failed(&text);
                    None
                }
                Err(Unsupported) => {
                    self.report = before;
                    None
                }
            };
            let blocks = converted.unwrap_or_else(|| vec![self.keep_xml(unit)]);
            last_list = ordered.map(|ordered| (ordered, other_marker));
            out.append(&mut blanks);
            out.extend(blocks);
        }
        out
    }

    /// Whether the blocks have the text of the page, and are read as the same blocks again.
    fn is_complete(&self, unit: &[Node], blocks: &[Block], cell: bool) -> bool {
        // The columns of a layout were already checked one by one.
        if blocks.iter().any(|block| block.spot != Spot::Plain) {
            return true;
        }
        let mut expected = String::new();
        visible_text(unit, &mut expected);
        let mut found = String::new();
        for block in blocks {
            // A paragraph with an alignment is only read inside its table, which is checked too.
            if cell && block.cfm.starts_with("<p ") {
                return true;
            }
            let events = cfm::parse(&block.cfm).events;
            let parts = split(&events);
            if parts.len() != 1 || parts[0].text(&block.cfm) != block.cfm {
                return false;
            }
            found.push_str(&text_of(&events));
        }
        without_spaces(&expected) == without_spaces(&found)
    }

    /// `None` for an empty paragraph.
    fn unit(
        &mut self,
        unit: &[Node],
        cell: bool,
        other_marker: bool,
    ) -> Converted<Option<Vec<Block>>> {
        let range = unit[0].range().start..unit[unit.len() - 1].range().end;
        let one = |cfm: String| {
            Ok(Some(vec![Block {
                cfm,
                range: range.clone(),
                spot: Spot::Plain,
                inside: None,
            }]))
        };
        let element = match unit {
            [Node::Element(element)] if !is_inline(&unit[0]) => element,
            _ => {
                if let Some(card) = large_card(unit) {
                    return one(card);
                }
                let runs = self.context.runs(self.xhtml, unit)?;
                if runs.is_empty() {
                    return Ok(None);
                }
                self.count_inline_xml(&runs);
                return one(to_markdown(&runs, Place::Paragraph));
            }
        };
        match element.name.as_str() {
            "p" => {
                let content: Vec<&Node> =
                    element.children.iter().filter(|n| !n.is_blank()).collect();
                if let [only @ Node::Element(child)] = content.as_slice()
                    && !is_inline(only)
                    && child.name != "ac:image"
                {
                    let mut blocks = self.unit(&[(*only).clone()], cell, false)?;
                    if let Some([block]) = blocks.as_deref_mut() {
                        block.range = range;
                    }
                    return Ok(blocks);
                }
                if let Some(card) = large_card(&element.children) {
                    return one(card);
                }
                let runs = self.context.runs(self.xhtml, &element.children)?;
                if runs.is_empty() {
                    return Ok(None);
                }
                match paragraph_style(element) {
                    ParagraphStyle::None => {
                        self.count_inline_xml(&runs);
                        one(to_markdown(&runs, Place::Paragraph))
                    }
                    ParagraphStyle::Align(align) if cell => one(format!(
                        "<p style=\"text-align: {align}\">{}</p>",
                        to_html(&runs)?
                    )),
                    _ => Err(Unsupported),
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                if !matches!(paragraph_style(element), ParagraphStyle::None) {
                    return Err(Unsupported);
                }
                let level = usize::from(element.name.as_bytes()[1] - b'0');
                let runs = self.context.runs(self.xhtml, &element.children)?;
                if runs.is_empty() {
                    return Ok(None);
                }
                self.count_inline_xml(&runs);
                let text = to_markdown(&runs, Place::Heading);
                one(format!("{} {text}", "#".repeat(level)))
            }
            "ul" | "ol" => one(self.list(element, other_marker)?),
            "ac:task-list" => one(self.tasks(element, other_marker)?),
            "blockquote" => {
                let blocks = self.flow(&element.children, false);
                if blocks.is_empty() {
                    return Ok(None);
                }
                one(quote(&join(&blocks)))
            }
            "hr" => one(
                match element.attribute("data-width").and_then(whole_number) {
                    Some(width) => format!("::rule{{width={width}}}"),
                    None => "---".to_string(),
                },
            ),
            "ac:image" => one(self.context.image(self.xhtml, element)?),
            "table" => one(self.table(element)?),
            "ac:layout" => self.layout(element).map(Some),
            "ac:structured-macro" => self.block_macro(element),
            "ac:adf-extension" => self.extension(element),
            _ => Err(Unsupported),
        }
    }

    fn count_inline_xml(&mut self, runs: &[super::inline::Run]) {
        for run in runs {
            if let Piece::Directive(text) = &run.piece
                && let Some(xml) = text.strip_prefix(":confluence-xml[")
            {
                let name = crate::markdown::xml_name(xml).unwrap_or_else(|| {
                    let end = xml.find([' ', '>', '/']).unwrap_or(xml.len());
                    xml[..end].trim_start_matches('<').to_string()
                });
                *self.report.kept.entry(name).or_default() += 1;
            }
        }
    }

    fn list(&mut self, element: &Element, other_marker: bool) -> Converted<String> {
        let ordered = element.name == "ol";
        let first: u64 = match element.attribute("start") {
            Some(start) if ordered => start.parse().map_err(|_| Unsupported)?,
            _ => 1,
        };
        let mut items = Vec::new();
        for (number, item) in (first..).zip(element.elements()) {
            if item.name != "li" {
                return Err(Unsupported);
            }
            let marker = match (ordered, other_marker) {
                (false, false) => "- ".to_string(),
                (false, true) => "* ".to_string(),
                (true, false) => format!("{number}. "),
                (true, true) => format!("{number}) "),
            };
            items.push(self.item(&item.children, &marker, ""));
        }
        if items.is_empty() {
            return Err(Unsupported);
        }
        Ok(items.join("\n"))
    }

    fn tasks(&mut self, element: &Element, other_marker: bool) -> Converted<String> {
        let marker = if other_marker { "* " } else { "- " };
        let mut items = Vec::new();
        for task in element.elements() {
            if task.name != "ac:task" {
                return Err(Unsupported);
            }
            let done = task
                .child("ac:task-status")
                .is_some_and(|status| status.text().trim() == "complete");
            let body = task.child("ac:task-body").map(|b| b.children.as_slice());
            let mark = if done { "[x] " } else { "[ ] " };
            items.push(self.item(body.unwrap_or_default(), marker, mark));
        }
        if items.is_empty() {
            return Err(Unsupported);
        }
        Ok(items.join("\n"))
    }

    fn item(&mut self, nodes: &[Node], marker: &str, task: &str) -> String {
        let blocks = self.flow(nodes, false);
        let mut text = String::new();
        for (index, block) in blocks.iter().enumerate() {
            if index > 0 {
                let list = ["- ", "* ", "1. ", "1) "]
                    .iter()
                    .any(|marker| block.cfm.starts_with(marker));
                let after_text = blocks[index - 1]
                    .cfm
                    .starts_with(|c: char| c.is_alphanumeric() || "*[<:`\\&_~".contains(c))
                    && !blocks[index - 1].cfm.contains('\n');
                text.push_str(if list && after_text { "\n" } else { "\n\n" });
            }
            text.push_str(&block.cfm);
        }
        let starts_with_text = blocks.first().is_some_and(|block| {
            let first = block.cfm.as_str();
            !(first.starts_with("```") || first.starts_with(":::") || first.starts_with("- "))
        });
        if text.is_empty() {
            text.push_str("&nbsp;");
        } else if !task.is_empty() && !starts_with_text {
            text.insert_str(0, "&nbsp;\n\n");
        }
        let by = " ".repeat(marker.len());
        indent(&format!("{marker}{task}{text}"), &by)
    }

    fn container(
        &mut self,
        element: &Element,
        body: Option<&Element>,
        style: ContainerStyle,
    ) -> Block {
        let (nodes, range) = match body {
            Some(body) => (body.children.as_slice(), body.inner.clone()),
            None => (&[] as &[Node], element.range.end..element.range.end),
        };
        let blocks = self.flow(nodes, false);
        container_block(element.range.clone(), range, style, blocks)
    }

    fn one_container(
        &mut self,
        element: &Element,
        body: &str,
        open: String,
    ) -> Converted<Option<Vec<Block>>> {
        let body = element.child(body);
        Ok(Some(vec![self.container(
            element,
            body,
            ContainerStyle::new(open),
        )]))
    }

    fn block_macro(&mut self, element: &Element) -> Converted<Option<Vec<Block>>> {
        const IGNORED: [&str; 4] = ["containerLevel", "breakoutMode", "breakoutWidth", ""];
        let name = element.macro_name();
        // A parameter with a visible effect that has no counterpart keeps the macro as it is.
        let only = |known: &[&str]| {
            element
                .parameters()
                .all(|(name, _)| known.contains(&name) || IGNORED.contains(&name))
                .then_some(())
                .ok_or(Unsupported)
        };
        let parameter = |name: &str| element.parameter(name).filter(|v| !v.trim().is_empty());
        let width = parameter("breakoutWidth")
            .and_then(|width| whole_number(&width))
            .map(|width| width.to_string());
        let sized = attributes(&[("width", width.clone())]);
        match name {
            "info" | "tip" | "note" | "warning" => {
                only(&["title", "icon"])?;
                if parameter("icon").is_some_and(|icon| icon == "false") {
                    return Err(Unsupported);
                }
                let kind = match name {
                    "info" => "info",
                    "tip" => "success",
                    "note" => "warning",
                    _ => "error",
                };
                let open = format!(":::{kind}{}{sized}", title_label(parameter("title")));
                self.one_container(element, "ac:rich-text-body", open)
            }
            "panel" => {
                only(&[
                    "title",
                    "bgColor",
                    "panelIcon",
                    "panelIconId",
                    "panelIconText",
                ])?;
                let open = panel_open(
                    parameter("title"),
                    parameter("bgColor"),
                    parameter("panelIconText").or_else(|| parameter("panelIcon")),
                    width,
                )?;
                self.one_container(element, "ac:rich-text-body", open)
            }
            "expand" => {
                only(&["title"])?;
                let open = format!(":::expand{}{sized}", title_label(parameter("title")));
                self.one_container(element, "ac:rich-text-body", open)
            }
            "code" => {
                only(&[
                    "language",
                    "wrap",
                    "linenumbers",
                    "firstline",
                    "theme",
                    "title",
                    "collapse",
                ])?;
                if parameter("title").is_some()
                    || parameter("collapse").is_some_and(|value| value == "true")
                {
                    return Err(Unsupported);
                }
                let language = parameter("language").unwrap_or_default();
                let language = match language.trim() {
                    "none" => "",
                    "mermaid" => "mermaid source",
                    language if language.contains([' ', '`', '{', '\n']) => {
                        return Err(Unsupported);
                    }
                    language => language,
                };
                let wrap = parameter("wrap")
                    .filter(|value| value == "true")
                    .map(|_| "true".to_string());
                let given = attributes(&[("width", width), ("wrap", wrap)]);
                let space = if given.is_empty() || language.is_empty() {
                    ""
                } else {
                    " "
                };
                let code = element
                    .child("ac:plain-text-body")
                    .map(Element::text)
                    .unwrap_or_default();
                self.leaf(element, fenced(&format!("{language}{space}{given}"), &code))
            }
            "toc" => {
                only(&[
                    "minLevel",
                    "maxLevel",
                    "style",
                    "outline",
                    "type",
                    "printable",
                    "absoluteUrl",
                    "class",
                    "indent",
                ])?;
                let plain = parameter("style").is_none_or(|style| {
                    ["none", "default", "disc", "circle", "square"].contains(&style.as_str())
                }) && parameter("outline").is_none_or(|v| v == "false")
                    && parameter("type").is_none_or(|v| v == "list")
                    && parameter("class").is_none()
                    && parameter("indent").is_none();
                if !plain {
                    return Err(Unsupported);
                }
                let level = |name: &str| match parameter(name) {
                    Some(level) => match level.trim().parse::<u8>() {
                        Ok(level) if (1..=6).contains(&level) => Ok(Some(level)),
                        _ => Err(Unsupported),
                    },
                    None => Ok(None),
                };
                let (min, max) = (level("minLevel")?, level("maxLevel")?);
                if min.unwrap_or(1) > max.unwrap_or(6) {
                    return Err(Unsupported);
                }
                let given = attributes(&[
                    ("minLevel", min.map(|n| n.to_string())),
                    ("maxLevel", max.map(|n| n.to_string())),
                ]);
                self.leaf(element, format!("::toc{given}"))
            }
            _ => Err(Unsupported),
        }
    }

    fn leaf(&self, element: &Element, cfm: String) -> Converted<Option<Vec<Block>>> {
        Ok(Some(vec![Block {
            cfm,
            range: element.range.clone(),
            spot: Spot::Plain,
            inside: None,
        }]))
    }

    fn extension(&mut self, element: &Element) -> Converted<Option<Vec<Block>>> {
        let node = element.child("ac:adf-node").ok_or(Unsupported)?;
        let width = node
            .elements()
            .find(|mark| mark.name == "ac:adf-mark" && mark.attribute("key") == Some("breakout"))
            .and_then(|mark| mark.adf_attribute("width"))
            .and_then(|width| whole_number(&width))
            .map(|width| width.to_string());
        let open = match node.attribute("type").unwrap_or_default() {
            "panel" => {
                let kind = node.adf_attribute("panel-type").unwrap_or_default();
                match kind.as_str() {
                    "info" | "note" | "success" | "warning" | "error" => {
                        format!(":::{kind}{}", attributes(&[("width", width)]))
                    }
                    "custom" => panel_open(
                        None,
                        node.adf_attribute("panel-color"),
                        node.adf_attribute("panel-icon-text")
                            .or_else(|| node.adf_attribute("panel-icon")),
                        width,
                    )?,
                    _ => return Err(Unsupported),
                }
            }
            "bodied-sync-block" => {
                let id = node.adf_attribute("resource-id").ok_or(Unsupported)?;
                let given = attributes(&[("id", Some(attribute_value(&id)?)), ("width", width)]);
                format!(":::synced{given}")
            }
            "extension" => {
                let source = mermaid_source(node).ok_or(Unsupported)?;
                return self.leaf(element, fenced("mermaid", &source));
            }
            _ => return Err(Unsupported),
        };
        let content = node.child("ac:adf-content");
        Ok(Some(vec![self.container(
            element,
            content,
            ContainerStyle::new(open),
        )]))
    }

    fn layout(&mut self, element: &Element) -> Converted<Vec<Block>> {
        let mut out = Vec::new();
        for section in element.elements() {
            if section.name != "ac:layout-section" {
                return Err(Unsupported);
            }
            let cells: Vec<&Element> = section.elements().collect();
            if cells.iter().any(|cell| cell.name != "ac:layout-cell") {
                return Err(Unsupported);
            }
            if let [cell] = cells.as_slice() {
                out.extend(
                    self.flow(&cell.children, false)
                        .into_iter()
                        .map(|block| Block {
                            spot: Spot::Cell,
                            ..block
                        }),
                );
                continue;
            }
            let widths = column_widths(section.attribute("ac:type").unwrap_or_default());
            let columns: Vec<Block> = cells
                .iter()
                .enumerate()
                .map(|(index, cell)| {
                    let width = widths.get(index).filter(|_| widths.len() == cells.len());
                    let given = attributes(&[("width", width.map(|w| (*w).to_string()))]);
                    let style = ContainerStyle::new(format!(":::column{given}"));
                    self.container(cell, Some(cell), style)
                })
                .collect();
            let style = ContainerStyle::new(":::columns".to_string());
            out.push(Block {
                spot: Spot::Section,
                ..container_block(section.range.clone(), section.inner.clone(), style, columns)
            });
        }
        Ok(out)
    }

    fn table(&mut self, element: &Element) -> Converted<String> {
        let mut rows: Vec<Vec<Cell>> = Vec::new();
        let mut widths: Vec<Option<u32>> = Vec::new();
        for child in element.elements() {
            match child.name.as_str() {
                "colgroup" => {
                    widths = child
                        .elements()
                        .map(|col| {
                            let style = col.attribute("style").unwrap_or_default();
                            style.split(';').find_map(|declaration| {
                                let (name, value) = declaration.split_once(':')?;
                                (name.trim() == "width" && !value.contains('%'))
                                    .then(|| whole_number(value))?
                            })
                        })
                        .collect();
                }
                "tr" => rows.push(table_row(child)?),
                "tbody" | "thead" | "tfoot" => {
                    for row in child.elements() {
                        if row.name != "tr" {
                            return Err(Unsupported);
                        }
                        rows.push(table_row(row)?);
                    }
                }
                _ => return Err(Unsupported),
            }
        }
        if rows.iter().all(Vec::is_empty) {
            return Err(Unsupported);
        }
        let width = element.attribute("data-table-width").and_then(whole_number);
        let layout = element.attribute("data-layout").unwrap_or_default();
        match self.simple_table(&rows)? {
            Some(table) => {
                let align = match layout {
                    "align-start" => Some("left"),
                    // The width decides, so these only count without one.
                    "wide" if width.is_none() => Some("wide"),
                    "full-width" if width.is_none() => Some("full"),
                    _ => None,
                };
                let columns: Option<Vec<u32>> = widths.into_iter().collect();
                let columns = columns.filter(|columns| columns.len() == rows[0].len());
                let given = attributes(&[
                    ("width", width.map(|width| width.to_string())),
                    (
                        "cols",
                        columns.map(|columns| {
                            columns
                                .iter()
                                .map(u32::to_string)
                                .collect::<Vec<_>>()
                                .join(",")
                        }),
                    ),
                    ("align", align.map(str::to_string)),
                ]);
                Ok(if given.is_empty() {
                    table
                } else {
                    format!("::table{given}\n\n{table}")
                })
            }
            None => self.raw_table(&rows, &widths, width, layout),
        }
    }

    /// `None` if the table needs HTML.
    fn simple_table(&mut self, rows: &[Vec<Cell>]) -> Converted<Option<String>> {
        let columns = rows[0].len();
        for (index, row) in rows.iter().enumerate() {
            let fits = row.len() == columns
                && row.iter().all(|cell| {
                    cell.header == (index == 0)
                        && cell_attributes(cell.element).is_empty()
                        && single_line(cell.element).is_some()
                });
            if !fits {
                return Ok(None);
            }
        }
        let mut lines = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            let mut line = "|".to_string();
            for cell in row {
                let nodes = single_line(cell.element).unwrap_or_default();
                let runs = self.context.runs(self.xhtml, nodes)?;
                self.count_inline_xml(&runs);
                let text = to_markdown(&runs, Place::Cell);
                line.push_str(&if text.is_empty() {
                    " |".to_string()
                } else {
                    format!(" {text} |")
                });
            }
            lines.push(line);
            if index == 0 {
                lines.push(format!("|{}", " --- |".repeat(columns)));
            }
        }
        Ok(Some(lines.join("\n")))
    }

    fn raw_table(
        &mut self,
        rows: &[Vec<Cell>],
        widths: &[Option<u32>],
        width: Option<u32>,
        layout: &str,
    ) -> Converted<String> {
        let mut out = "<table".to_string();
        if let Some(width) = width {
            out.push_str(&format!(" data-table-width=\"{width}\""));
        }
        if matches!(layout, "wide" | "full-width" | "align-start") {
            out.push_str(&format!(" data-layout=\"{layout}\""));
        }
        out.push_str(">\n");
        if widths.iter().any(Option::is_some) {
            out.push_str("<colgroup>");
            for width in widths {
                match width {
                    Some(width) => out.push_str(&format!("<col style=\"width: {width}px\">")),
                    None => out.push_str("<col>"),
                }
            }
            out.push_str("</colgroup>\n");
        }
        for row in rows {
            out.push_str("<tr>\n");
            for cell in row {
                let name = if cell.header { "th" } else { "td" };
                out.push_str(&format!("<{name}{}>", cell_attributes(cell.element)));
                let short = single_line(cell.element)
                    .map(|nodes| self.context.runs(self.xhtml, nodes))
                    .transpose()?
                    .and_then(|runs| {
                        let html = to_html(&runs).ok()?;
                        self.count_inline_xml(&runs);
                        Some(html)
                    });
                match short {
                    Some(html) => out.push_str(&html),
                    None => {
                        let blocks = self.flow(&cell.element.children, true);
                        if !blocks.is_empty() {
                            out.push_str(&format!("\n\n{}\n\n", join(&blocks)));
                        }
                    }
                }
                out.push_str(&format!("</{name}>\n"));
            }
            out.push_str("</tr>\n");
        }
        out.push_str("</table>");
        Ok(out)
    }
}

fn container_block(
    range: std::ops::Range<usize>,
    inner: std::ops::Range<usize>,
    style: ContainerStyle,
    blocks: Vec<Block>,
) -> Block {
    let body = join(&blocks);
    // The end of a piece of HTML is a blank line.
    let gap = if body.ends_with('>') { "\n" } else { "" };
    let body = if body.is_empty() {
        body
    } else {
        format!("{body}\n{gap}")
    };
    Block {
        cfm: format!("{}\n{body}{}", style.open, style.close),
        range,
        spot: Spot::Plain,
        inside: Some(Inside {
            open: style.open,
            range: inner,
            blocks,
        }),
    }
}

/// A link that Confluence shows as a large card, alone in its paragraph.
fn large_card(nodes: &[Node]) -> Option<String> {
    let mut content = nodes.iter().filter(|node| !node.is_blank());
    let (Some(Node::Element(link)), None) = (content.next(), content.next()) else {
        return None;
    };
    if link.name != "a"
        || !matches!(
            link.attribute("data-card-appearance"),
            Some("block" | "embed")
        )
    {
        return None;
    }
    let card = format!("::card[{}]", directive_label(link.attribute("href")?));
    let events = cfm::parse(&card).events;
    matches!(
        events.as_slice(),
        [(cfm::CfmEvent::Card { large: true, .. }, _)]
    )
    .then_some(card)
}

/// What an element is called in the report.
fn element_label(element: &Element) -> String {
    let name = element.macro_name();
    if !name.is_empty() {
        return name.to_string();
    }
    if let Some(kind) = element
        .child("ac:adf-node")
        .and_then(|node| node.attribute("type"))
    {
        return kind.to_string();
    }
    match (element.name.as_str(), paragraph_style(element)) {
        ("p", ParagraphStyle::Align(_)) => "aligned paragraph".to_string(),
        ("p", ParagraphStyle::Other) => "indented paragraph".to_string(),
        (name, _) => name.trim_start_matches("ac:").to_string(),
    }
}

fn panel_open(
    title: Option<String>,
    background: Option<String>,
    icon: Option<String>,
    width: Option<String>,
) -> Converted<String> {
    let background = match background {
        Some(value) => Some(attribute_value(&color(&value).ok_or(Unsupported)?)?),
        None => None,
    };
    let icon = icon.map(|icon| attribute_value(icon.trim())).transpose()?;
    let given = attributes(&[("color", background), ("icon", icon), ("width", width)]);
    Ok(format!(":::panel{}{given}", title_label(title)))
}

pub fn mermaid_source(node: &Element) -> Option<String> {
    let keyed = |element: &Element, key: &str| {
        matches!(
            element.name.as_str(),
            "ac:adf-parameter" | "ac:adf-attribute"
        ) && element.attribute("key") == Some(key)
    };
    let named = node.descendants().into_iter().any(|element| {
        ["text", "extension-title", "extension-key"]
            .iter()
            .any(|key| keyed(element, key))
            && element.text().to_ascii_lowercase().contains("mermaid")
    });
    if !named {
        return None;
    }
    node.descendants()
        .into_iter()
        .find(|element| keyed(element, "guest-params"))?
        .descendants()
        .into_iter()
        .find(|element| keyed(element, "code"))
        .map(Element::text)
}

pub fn column_widths(kind: &str) -> &'static [&'static str] {
    match kind {
        "two_equal" => &["50", "50"],
        "two_left_sidebar" => &["33.33", "66.66"],
        "two_right_sidebar" => &["66.66", "33.33"],
        "three_equal" => &["33.33", "33.33", "33.33"],
        "three_left_sidebars" => &["25", "25", "50"],
        "three_right_sidebars" => &["50", "25", "25"],
        "three_with_sidebars" => &["25", "50", "25"],
        "four_equal" => &["25", "25", "25", "25"],
        "five_equal" => &["20", "20", "20", "20", "20"],
        _ => &[],
    }
}

fn table_row(row: &Element) -> Converted<Vec<Cell<'_>>> {
    row.elements()
        .map(|element| match element.name.as_str() {
            "th" | "td" => Ok(Cell {
                element,
                header: element.name == "th",
            }),
            _ => Err(Unsupported),
        })
        .collect()
}

/// The visible attributes of a cell, as they are written in a raw table.
fn cell_attributes(cell: &Element) -> String {
    let mut out = String::new();
    for name in ["colspan", "rowspan"] {
        if let Some(span) = cell
            .attribute(name)
            .and_then(|value| value.trim().parse::<u32>().ok())
            .filter(|span| *span > 1)
        {
            out.push_str(&format!(" {name}=\"{span}\""));
        }
    }
    if let Some(shade) = cell
        .attribute("data-highlight-colour")
        .and_then(color)
        .filter(|shade| shade != "transparent")
    {
        out.push_str(&format!(" data-highlight-colour=\"{shade}\""));
    }
    if let Some(align) = cell
        .attribute("valign")
        .filter(|align| matches!(*align, "middle" | "bottom"))
    {
        out.push_str(&format!(" valign=\"{align}\""));
    }
    if let ParagraphStyle::Align(align) = paragraph_style(cell) {
        out.push_str(&format!(" style=\"text-align: {align}\""));
    }
    out
}

/// The content of a cell that is one line of text.
fn single_line(cell: &Element) -> Option<&[Node]> {
    let content: Vec<&Node> = cell.children.iter().filter(|n| !n.is_blank()).collect();
    match content.as_slice() {
        [] => Some(&[]),
        [Node::Element(p)]
            if p.name == "p"
                && matches!(paragraph_style(p), ParagraphStyle::None)
                && p.children.iter().all(is_inline) =>
        {
            Some(&p.children)
        }
        nodes if nodes.iter().all(|node| is_inline(node)) => Some(&cell.children),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SITE: &str = "https://acme.atlassian.net";

    fn context() -> Context {
        Context {
            site: SITE.to_string(),
            names: BTreeMap::from([("abc-1".to_string(), "Ada [x]".to_string())]),
            pages: BTreeMap::from([(
                page_key(Some("ENG"), "The Page"),
                format!("{SITE}/wiki/spaces/ENG/pages/7"),
            )]),
        }
    }

    fn import(xhtml: &str) -> Imported {
        to_cfm(xhtml, &context()).unwrap()
    }

    /// Imports something that Markdown can express.
    fn body(xhtml: &str) -> String {
        let imported = import(xhtml);
        assert_eq!(imported.report, Report::default(), "{xhtml}");
        imported.body
    }

    fn macro_of(name: &str, parameters: &[(&str, &str)], body: &str) -> String {
        let parameters: String = parameters
            .iter()
            .map(|(name, value)| format!("<ac:parameter ac:name=\"{name}\">{value}</ac:parameter>"))
            .collect();
        format!("<ac:structured-macro ac:name=\"{name}\">{parameters}{body}</ac:structured-macro>")
    }

    fn rich(content: &str) -> String {
        format!("<ac:rich-text-body>{content}</ac:rich-text-body>")
    }

    #[test]
    fn text_and_lists_become_markdown() {
        for (xhtml, expected) in [
            (
                "<h2>Title</h2><p>a <strong>b</strong> <em>c</em> <del>d</del> <code>e</code></p>",
                "## Title\n\na **b** *c* ~~d~~ `e`",
            ),
            ("<p>one<br />two</p>", "one<br>two"),
            (
                "<ul><li><p>a</p><ul><li><p>b</p></li></ul></li><li><p>c</p></li></ul>",
                "- a\n  - b\n- c",
            ),
            (
                "<ol start=\"3\"><li><p>a</p></li><li><p>b</p></li></ol>",
                "3. a\n4. b",
            ),
            ("<blockquote><p>a</p><p>b</p></blockquote>", "> a\n>\n> b"),
            ("<hr />", "---"),
            ("<hr data-width=\"900\" />", "::rule{width=900}"),
            ("<p>a<sub>1</sub> <u>b</u></p>", "a<sub>1</sub> <u>b</u>"),
            (
                "<p><time datetime=\"2026-12-28\" /></p>",
                ":date[2026-12-28]",
            ),
            ("<p><strong>bold </strong>text</p>", "**bold** text"),
            ("<p>a</p><p /><p>b</p><p />", "a\n\n&nbsp;\n\nb"),
            (
                "<ac:task-list><ac:task><ac:task-id>1</ac:task-id><ac:task-status>complete</ac:task-status><ac:task-body>x</ac:task-body></ac:task><ac:task><ac:task-id>2</ac:task-id><ac:task-status>incomplete</ac:task-status><ac:task-body>y</ac:task-body></ac:task></ac:task-list>",
                "- [x] x\n- [ ] y",
            ),
        ] {
            assert_eq!(body(xhtml), expected);
        }
    }

    #[test]
    fn text_that_looks_like_markdown_stays_text() {
        for text in [
            "*a* _b_ `c`",
            "a | b",
            "&lt;b&gt;x&lt;/b&gt;",
            ":status[x]",
            "1. not a list",
            "- not a list",
            "# not a title",
            "&gt; not a quote",
            "[a](b)",
            "::toc",
            ":::info",
            "&amp;amp;",
            "~~x~~",
            "---",
            "https://example.com/a_b_c",
            "\\*",
        ] {
            let xhtml = format!("<p>{text}</p>");
            let imported = import(&xhtml);
            assert_eq!(imported.report, Report::default(), "{text}");
            let events = cfm::parse(&imported.body).events;
            let expected = super::super::storage::unescape(text).unwrap();
            assert_eq!(text_of(&events), expected, "{}", imported.body);
            assert_eq!(split(&events).len(), 1);
            assert!(
                events
                    .iter()
                    .all(|(event, _)| matches!(event, cfm::CfmEvent::Markdown(_))),
                "{events:?}"
            );
        }
    }

    #[test]
    fn links_lead_to_pages_files_and_people() {
        let link = |target: &str, text: &str| {
            format!("<p><ac:link>{target}<ac:link-body>{text}</ac:link-body></ac:link></p>")
        };
        let page = "<ri:page ri:space-key=\"ENG\" ri:content-title=\"The Page\" />";
        assert_eq!(
            body(&link(page, "go")),
            format!("[go]({SITE}/wiki/spaces/ENG/pages/7)")
        );
        assert_eq!(
            body(&link("<ri:page ri:content-title=\"No Such\" />", "go")),
            format!("[go]({SITE}/wiki/search?text=No%20Such)")
        );
        assert_eq!(
            body(&link("<ri:attachment ri:filename=\"a b.pdf\" />", "file")),
            "[file](confluence:a%20b.pdf)"
        );
        assert_eq!(
            body("<p><ac:link><ri:user ri:account-id=\"abc-1\" /></ac:link></p>"),
            ":mention[@Ada \\[x\\]]{id=abc-1}"
        );
        assert_eq!(
            body("<p><ac:link><ri:user ri:account-id=\"zzz\" /></ac:link></p>"),
            ":mention[@Unknown user]{id=zzz}"
        );
        assert_eq!(
            body(&macro_of(
                "view-file",
                &[("name", "<ri:attachment ri:filename=\"x.pdf\" />")],
                ""
            )),
            "[x.pdf](confluence:x.pdf)"
        );
    }

    #[test]
    fn only_an_issue_of_the_own_site_becomes_a_jira_card() {
        let card = |url: &str, look: &str| {
            format!("<p><a href=\"{url}\" data-card-appearance=\"{look}\">{url}</a></p>")
        };
        assert_eq!(
            body(&card(&format!("{SITE}/browse/KEY-1"), "inline")),
            ":jira[KEY-1]"
        );
        assert_eq!(
            body(&card("https://other.atlassian.net/browse/KEY-1", "inline")),
            ":card[https://other.atlassian.net/browse/KEY-1]"
        );
        assert_eq!(
            body(&card("https://example.com/x", "block")),
            "::card[https://example.com/x]"
        );
        assert_eq!(
            body(&macro_of("jira", &[("key", "KEY-2")], "")),
            ":jira[KEY-2]"
        );
        let query = import(&macro_of("jira", &[("jqlQuery", "project = X")], ""));
        assert_eq!(query.report.kept, BTreeMap::from([("jira".to_string(), 1)]));
        assert!(query.body.contains("project = X"));
    }

    #[test]
    fn images_keep_their_size_place_and_caption() {
        let image = "<ac:image ac:layout=\"align-start\" ac:width=\"278\" ac:alt=\"flow\"><ri:attachment ri:filename=\"flow.png\" /><ac:caption><p>See <a href=\"https://example.com\">this</a></p></ac:caption></ac:image>";
        assert_eq!(
            body(image),
            "![flow](confluence:flow.png \"See [this](https://example.com)\"){width=278 align=left}"
        );
    }

    #[test]
    fn macros_become_containers() {
        for (name, expected) in [
            ("info", "info"),
            ("tip", "success"),
            ("note", "warning"),
            ("warning", "error"),
        ] {
            let xhtml = macro_of(name, &[("title", "T")], &rich("<p>x</p>"));
            assert_eq!(body(&xhtml), format!(":::{expected}[T]\nx\n:::"));
        }
        assert_eq!(
            body(&macro_of(
                "expand",
                &[("title", "More"), ("breakoutWidth", "900")],
                &rich("<p>x</p>")
            )),
            ":::expand[More]{width=900}\nx\n:::"
        );
        assert_eq!(
            body(&macro_of(
                "status",
                &[("title", "DONE"), ("colour", "Green")],
                ""
            )),
            ":status[DONE]{color=green}"
        );
        assert_eq!(
            body(&macro_of("toc", &[("maxLevel", "3")], "")),
            "::toc{maxLevel=3}"
        );
        assert_eq!(
            body(&macro_of(
                "code",
                &[("language", "mermaid")],
                "<ac:plain-text-body><![CDATA[a ``` b]]></ac:plain-text-body>"
            )),
            "````mermaid source\na ``` b\n````"
        );
        let synced = "<ac:adf-extension><ac:adf-node type=\"bodied-sync-block\"><ac:adf-attribute key=\"resource-id\">r/1</ac:adf-attribute><ac:adf-content><p>x</p></ac:adf-content></ac:adf-node></ac:adf-extension>";
        assert_eq!(body(synced), ":::synced{id=r/1}\nx\n:::");
    }

    #[test]
    fn a_visible_parameter_that_has_no_counterpart_keeps_the_macro() {
        for (name, parameters) in [
            ("info", ("icon", "false")),
            ("toc", ("outline", "true")),
            ("code", ("collapse", "true")),
            ("code", ("title", "x.rs")),
            ("expand", ("unknown", "1")),
        ] {
            let xhtml = macro_of(name, &[parameters], "");
            let imported = import(&xhtml);
            assert_eq!(
                imported.report.kept,
                BTreeMap::from([(name.to_string(), 1)]),
                "{name} {parameters:?}"
            );
            assert_eq!(imported.body, format!("```confluence-xml\n{xhtml}\n```"));
        }
    }

    #[test]
    fn a_table_is_only_html_if_it_must_be() {
        let table = |rows: &str| format!("<table><tbody>{rows}</tbody></table>");
        let head = "<tr><th><p>A</p></th><th><p>B|</p></th></tr>";
        assert_eq!(
            body(&table(&format!("{head}<tr><td><p>1</p></td><td /></tr>"))),
            "| A | B\\| |\n| --- | --- |\n| 1 | |"
        );
        for row in [
            "<tr><td colspan=\"2\"><p>1</p></td></tr>",
            "<tr><td data-highlight-colour=\"#ff0000\"><p>1</p></td><td /></tr>",
            "<tr><th><p>1</p></th><td><p>2</p></td></tr>",
            "<tr><td><p>1</p><p>2</p></td><td /></tr>",
        ] {
            let body = body(&table(&format!("{head}{row}")));
            assert!(body.starts_with("<table>"), "{body}");
        }
        let sized = format!(
            "<table data-table-width=\"760\"><colgroup><col style=\"width: 100.0px;\" /><col style=\"width: 200.0px;\" /></colgroup><tbody>{head}</tbody></table>"
        );
        assert!(body(&sized).starts_with("::table{width=760 cols=100,200}\n\n| A |"));
    }

    #[test]
    fn unknown_elements_stay_xml_and_are_counted() {
        let block = "<ac:structured-macro ac:name=\"roadmap\" ac:macro-id=\"1\" />";
        let inline = "<ac:placeholder>type here</ac:placeholder>";
        let imported = import(&format!("{block}<p>a {inline} b</p>{block}"));
        assert_eq!(
            imported.report.kept,
            BTreeMap::from([
                ("roadmap".to_string(), 2),
                ("ac:placeholder".to_string(), 1)
            ])
        );
        assert!(
            imported
                .body
                .contains(&format!("a :confluence-xml[{inline}] b"))
        );
        assert!(
            imported
                .body
                .contains(&format!("```confluence-xml\n{block}\n```"))
        );

        let broken_line = import("<p>a <ac:placeholder>x\ny</ac:placeholder></p>");
        assert!(broken_line.body.starts_with("```confluence-xml\n<p>"));
        let indented = import("<p style=\"margin-left: 30.0px;\">x</p>");
        assert_eq!(
            indented.report.kept,
            BTreeMap::from([("indented paragraph".to_string(), 1)])
        );
    }

    #[test]
    fn a_layout_with_one_column_has_no_container() {
        let cell = |text: &str| format!("<ac:layout-cell><p>{text}</p></ac:layout-cell>");
        let xhtml = format!(
            "<ac:layout><ac:layout-section ac:type=\"fixed-width\">{}</ac:layout-section><ac:layout-section ac:type=\"two_left_sidebar\">{}{}</ac:layout-section></ac:layout>",
            cell("top"),
            cell("l"),
            cell("r")
        );
        let imported = import(&xhtml);
        assert_eq!(
            imported.body,
            "top\n\n:::columns\n:::column{width=33.33}\nl\n:::\n\n:::column{width=66.66}\nr\n:::\n:::"
        );
        let spots: Vec<Spot> = imported.blocks.iter().map(|block| block.spot).collect();
        assert_eq!(spots, [Spot::Cell, Spot::Section]);
    }

    #[test]
    fn every_block_knows_its_source() {
        let blocks = ["<h1>A</h1>", "<p>B</p>", "<ul><li><p>c</p></li></ul>"];
        let imported = import(&blocks.join("\n"));
        assert_eq!(imported.blocks.len(), 3);
        let page = blocks.join("\n");
        for (block, source) in imported.blocks.iter().zip(blocks) {
            assert_eq!(&page[block.range.clone()], source);
            assert!(imported.body.contains(&block.cfm));
        }
    }

    #[test]
    fn two_lists_in_a_row_stay_two_lists() {
        let list = "<ul><li><p>a</p></li></ul>";
        assert_eq!(body(&format!("{list}{list}")), "- a\n\n* a");
        assert_eq!(import(&format!("{list}{list}{list}")).blocks.len(), 3);
    }

    #[test]
    fn a_comment_marker_leaves_only_its_text() {
        let xhtml = "<p>a <ac:inline-comment-marker ac:ref=\"1\"><strong>b</strong></ac:inline-comment-marker> c</p>";
        assert_eq!(body(xhtml), "a **b** c");
    }

    #[test]
    fn people_and_pages_are_looked_up() {
        let found = references("<p><ac:link><ri:user ri:account-id=\"u\" /></ac:link><ac:link><ri:page ri:content-title=\"T\" ri:space-key=\"S\" /></ac:link><ac:link><ri:page ri:content-title=\"T\" /></ac:link></p>").unwrap();
        assert_eq!(found.people, BTreeSet::from(["u".to_string()]));
        assert_eq!(
            found.pages,
            BTreeSet::from([
                (None, "T".to_string()),
                (Some("S".to_string()), "T".to_string())
            ])
        );
    }

    #[test]
    fn a_fence_is_longer_than_the_ones_in_it() {
        assert_eq!(fenced("x", "a"), "```x\na\n```");
        assert_eq!(fenced("", "````"), "`````\n````\n`````");
    }
}
