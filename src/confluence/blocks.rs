//! Splits a document into the same blocks as the page it came from, so that a block that did not
//! change can be published with its original XHTML.

use std::ops::Range;

use pulldown_cmark::{Event, Tag, TagEnd};
use serde::{Deserialize, Serialize};

use super::{inline::visible_text_of, storage::unescape};
use crate::markdown::{
    caption_parts,
    cfm::{CfmEvent, ContainerKind},
    table::TableToken,
};

/// Where new content next to a block may go, because a layout only accepts some elements.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Spot {
    #[default]
    Plain,
    /// In the only column of a layout section, which the document does not show.
    Cell,
    /// A whole section with several columns.
    Section,
}

/// A block of a page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Block {
    pub cfm: String,
    /// In the XHTML of the page.
    pub range: Range<usize>,
    #[serde(default)]
    pub spot: Spot,
    #[serde(default)]
    pub inside: Option<Inside>,
}

/// The content of a panel, an expand block, a synced block or columns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inside {
    /// The first line of the container.
    pub open: String,
    pub range: Range<usize>,
    pub blocks: Vec<Block>,
}

/// A block of a document, with its events.
#[derive(Debug, Clone)]
pub struct Part {
    pub range: Range<usize>,
    pub events: Range<usize>,
    /// The container line and what is in it.
    pub inside: Option<(ContainerKind, Vec<Part>)>,
}

impl Part {
    pub fn text<'a>(&self, body: &'a str) -> &'a str {
        body[self.range.clone()].trim()
    }

    pub fn open_line<'a>(&self, body: &'a str) -> &'a str {
        self.text(body)
            .lines()
            .next()
            .unwrap_or_default()
            .trim_end()
    }
}

type Events = [(CfmEvent, Range<usize>)];

fn table_depth(event: &CfmEvent) -> i32 {
    match event {
        CfmEvent::Table(TableToken::Open { name, .. }) if !matches!(*name, "br" | "col") => 1,
        CfmEvent::Table(TableToken::Link { .. }) => 1,
        CfmEvent::Table(TableToken::Close(_)) => -1,
        _ => 0,
    }
}

/// The index after the element that starts at `at`.
fn after(events: &Events, at: usize) -> usize {
    let depth: fn(&CfmEvent) -> i32 = match &events[at].0 {
        CfmEvent::ContainerStart { .. } => |event| match event {
            CfmEvent::ContainerStart { .. } => 1,
            CfmEvent::ContainerEnd(_) => -1,
            _ => 0,
        },
        CfmEvent::Markdown(Event::Start(_)) => |event| match event {
            CfmEvent::Markdown(Event::Start(_)) => 1,
            CfmEvent::Markdown(Event::End(_)) => -1,
            _ => 0,
        },
        CfmEvent::Table(TableToken::Open { .. }) => table_depth,
        CfmEvent::TableSize { .. } | CfmEvent::CodeAttributes { .. } if at + 1 < events.len() => {
            return after(events, at + 1);
        }
        _ => return at + 1,
    };
    let mut open = 0;
    for (index, (event, _)) in events.iter().enumerate().skip(at) {
        open += depth(event);
        if open <= 0 {
            return index + 1;
        }
    }
    events.len()
}

pub fn split(events: &Events) -> Vec<Part> {
    split_range(events, 0..events.len())
}

fn split_range(events: &Events, within: Range<usize>) -> Vec<Part> {
    let mut parts: Vec<Part> = Vec::new();
    let mut at = within.start;
    while at < within.end {
        let end = after(&events[..within.end], at);
        let (event, first) = &events[at];
        let blank =
            matches!(event, CfmEvent::Table(TableToken::Text(text)) if text.trim().is_empty());
        let range = first.start
            ..events[at..end]
                .iter()
                .map(|(_, r)| r.end)
                .max()
                .unwrap_or(first.end);
        match parts.last_mut() {
            // Two tables without a blank line between them are one piece of HTML.
            Some(last) if range.start < last.range.end => {
                last.range.end = last.range.end.max(range.end);
                last.events.end = end;
            }
            _ if blank => {}
            _ => {
                let inside = match event {
                    CfmEvent::ContainerStart { kind, .. } => {
                        Some((*kind, split_range(events, at + 1..end - 1)))
                    }
                    _ => None,
                };
                parts.push(Part {
                    range,
                    events: at..end,
                    inside,
                });
            }
        }
        at = end;
    }
    parts
}

/// The text a reader sees, without what a directive shows. The counterpart of `visible_text`.
pub fn text_of(events: &Events) -> String {
    let mut out = String::new();
    let mut images = 0;
    for (event, _) in events {
        match event {
            CfmEvent::Markdown(Event::Start(Tag::Image { title, .. })) => {
                images += 1;
                for (text, _) in caption_parts(title) {
                    out.push_str(&text);
                }
            }
            CfmEvent::Markdown(Event::End(TagEnd::Image)) => images -= 1,
            CfmEvent::Markdown(
                Event::Text(text)
                | Event::Code(text)
                | Event::Html(text)
                | Event::InlineHtml(text)
                | Event::FootnoteReference(text),
            ) if images == 0 => out.push_str(text),
            CfmEvent::Table(TableToken::Text(text)) => {
                out.push_str(&unescape(text).unwrap_or_else(|_| text.clone()));
            }
            CfmEvent::RawHtml(text) => out.push_str(text),
            CfmEvent::ConfluenceXml(xml) | CfmEvent::InlineXml(xml) => {
                out.push_str(&visible_text_of(xml));
            }
            _ => {}
        }
    }
    out
}

pub fn without_spaces(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace() && *c != '\u{200b}')
        .collect()
}
