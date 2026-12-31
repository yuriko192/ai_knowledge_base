//! Parses Confluence-flavored Markdown into events without any HTML of the app, so that other
//! outputs than the Web UI agree on what is a directive.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

use pulldown_cmark::{CodeBlockKind, CowStr, Event, Options, Parser, Tag, TagEnd};

use super::table::{self, Piece, TableToken, Tables};

const MAX_WIDTH: u32 = 100_000;

/// The scheme of a file that is on the page in Confluence, but not saved here yet.
pub(crate) const REMOTE_FILE: &str = "confluence:";

// A comment would end a comment of the document that is around the directive.
const BLOCK_WRAP: (&str, &str) = ("<?", "?>");
// Punctuation like the ends of a directive, so that `**` next to it still closes. A colon would
// turn `[a]:status[x]` into a reference definition.
const INLINE_WRAP: (&str, &str) = (",", ",");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerKind {
    Info,
    Note,
    Success,
    Warning,
    Error,
    Tip,
    Panel,
    Expand,
    Columns,
    Column,
    Synced,
}

impl ContainerKind {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "info" => Self::Info,
            "note" => Self::Note,
            "success" => Self::Success,
            "warning" => Self::Warning,
            "error" => Self::Error,
            "tip" => Self::Tip,
            "panel" => Self::Panel,
            "expand" => Self::Expand,
            "columns" => Self::Columns,
            "column" => Self::Column,
            "synced" => Self::Synced,
            _ => return None,
        })
    }

    fn attribute_names(self) -> &'static [&'static str] {
        match self {
            Self::Panel => &["color", "icon", "width"],
            Self::Synced => &["id", "width"],
            Self::Column => &["width"],
            Self::Columns => &[],
            _ => &["width"],
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ContainerAttributes {
    /// Pixels, but percent for a column.
    pub width: Option<String>,
    pub color: Option<String>,
    pub icon: Option<String>,
    /// Only needed to publish a synced block again.
    pub id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusColor {
    Grey,
    Red,
    Yellow,
    Green,
    Blue,
    Purple,
}

impl StatusColor {
    pub fn name(self) -> &'static str {
        match self {
            Self::Grey => "grey",
            Self::Red => "red",
            Self::Yellow => "yellow",
            Self::Green => "green",
            Self::Blue => "blue",
            Self::Purple => "purple",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
    Wide,
    Full,
}

impl Align {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "left" => Self::Left,
            "center" => Self::Center,
            "right" => Self::Right,
            "wide" => Self::Wide,
            "full" => Self::Full,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
            Self::Wide => "wide",
            Self::Full => "full",
        }
    }
}

#[derive(Debug, Clone)]
pub enum CfmEvent {
    Markdown(Event<'static>),
    ContainerStart {
        kind: ContainerKind,
        title: Option<String>,
        attributes: ContainerAttributes,
    },
    ContainerEnd(ContainerKind),
    Status {
        text: String,
        color: StatusColor,
    },
    Jira {
        key: String,
    },
    Mention {
        name: String,
        /// Not shown, but Confluence stores a mention only as this ID.
        account_id: String,
    },
    Toc {
        min_level: u8,
        max_level: u8,
    },
    Card {
        url: String,
        large: bool,
    },
    Date(String),
    Rule {
        width: Option<u32>,
    },
    /// Before the table.
    TableSize {
        width: Option<u32>,
        cols: Vec<u32>,
        align: Option<Align>,
    },
    /// Before the image.
    ImageSize {
        width: Option<u32>,
        align: Option<Align>,
    },
    /// Before the code block.
    CodeAttributes {
        width: Option<u32>,
        wrap: bool,
    },
    ConfluenceXml(String),
    /// Inside a sentence.
    InlineXml(String),
    Mermaid(String),
    /// A checked tag or the text of a raw table or a formatting tag.
    Table(TableToken),
    /// Shown as text.
    RawHtml(String),
}

impl CfmEvent {
    /// The text of an inline directive, as it counts in a heading or an image description.
    pub fn label(&self) -> Option<&str> {
        match self {
            Self::Status { text, .. } => Some(text),
            Self::Jira { key } => Some(key),
            Self::Mention { name, .. } => Some(name),
            Self::Card { url, .. } => Some(url),
            Self::Date(date) => Some(date),
            _ => None,
        }
    }
}

pub struct Document {
    /// Each event with its byte range in the body.
    pub events: Vec<(CfmEvent, Range<usize>)>,
    /// Titles, labels and tags, for the script check.
    pub checked: Vec<String>,
}

pub(super) fn parser_options() -> Options {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    options.insert(Options::ENABLE_FOOTNOTES);
    options
}

#[derive(Debug, Clone)]
enum Directive {
    Open {
        colons: usize,
        kind: ContainerKind,
        title: Option<String>,
        attributes: ContainerAttributes,
    },
    Close {
        colons: usize,
    },
    /// Every other directive is one event.
    Leaf(CfmEvent),
    Inline(CfmEvent),
}

impl Directive {
    fn is_block(&self) -> bool {
        !matches!(self, Self::Inline(_))
    }

    /// What surrounds the placeholder.
    fn wrap(&self) -> (&'static str, &'static str) {
        if self.is_block() {
            BLOCK_WRAP
        } else {
            INLINE_WRAP
        }
    }
}

/// `[label]` at the start of `input`, without its escapes, and its length.
fn read_label(input: &str) -> Option<(String, usize)> {
    let mut label = String::new();
    let mut depth = 0usize;
    let mut chars = input.char_indices().peekable();
    if chars.next()?.1 != '[' {
        return None;
    }
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' => match chars.peek() {
                Some(&(_, next)) if next.is_ascii_punctuation() => {
                    label.push(next);
                    chars.next();
                }
                _ => label.push(c),
            },
            '[' => {
                depth += 1;
                label.push(c);
            }
            ']' if depth == 0 => return Some((label, at + 1)),
            ']' => {
                depth -= 1;
                label.push(c);
            }
            _ => label.push(c),
        }
    }
    None
}

/// The position of every `[` that `read_label` can read to its end. Found in one pass, so that many
/// unclosed labels on a line do not each scan the rest of it.
fn closed_brackets(line: &str) -> HashSet<usize> {
    let mut open = Vec::new();
    let mut closed = HashSet::new();
    let mut chars = line.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next_if(|(_, next)| next.is_ascii_punctuation());
            }
            '[' => open.push(at),
            ']' => closed.extend(open.pop()),
            _ => {}
        }
    }
    closed
}

/// `{name=value ...}` at the start of `input` with only the `allowed` names, and its length.
fn read_attributes<'a>(input: &'a str, allowed: &[&str]) -> Option<(Attributes<'a>, usize)> {
    let mut rest = input.strip_prefix('{')?;
    let mut attributes: Vec<(&str, &str)> = Vec::new();
    loop {
        let spaced = rest.trim_start_matches(' ');
        if let Some(after) = spaced.strip_prefix('}') {
            return Some((Attributes(attributes), input.len() - after.len()));
        }
        if !attributes.is_empty() && spaced.len() == rest.len() {
            return None;
        }
        let (name, value) = allowed.iter().find_map(|name| {
            let value = spaced.strip_prefix(name)?.strip_prefix('=')?;
            Some((&spaced[..name.len()], value))
        })?;
        if attributes.iter().any(|(seen, _)| *seen == name) {
            return None;
        }
        let (value, after) = match value.strip_prefix('"') {
            Some(quoted) => quoted.split_once('"')?,
            None => {
                let end = value.find([' ', '{', '}', '"'])?;
                if end == 0 {
                    return None;
                }
                value.split_at(end)
            }
        };
        attributes.push((name, value));
        rest = after;
    }
}

struct Attributes<'a>(Vec<(&'a str, &'a str)>);

impl<'a> Attributes<'a> {
    fn get(&self, wanted: &str) -> Option<&'a str> {
        self.0
            .iter()
            .find(|(name, _)| *name == wanted)
            .map(|(_, value)| *value)
    }

    /// `None` if the attribute is there but not a width, so the directive is invalid.
    fn width(&self) -> Option<Option<u32>> {
        match self.get("width") {
            Some(value) => pixels(value).map(Some),
            None => Some(None),
        }
    }

    fn align(&self) -> Option<Option<Align>> {
        match self.get("align") {
            Some(value) => Align::named(value).map(Some),
            None => Some(None),
        }
    }
}

fn pixels(value: &str) -> Option<u32> {
    value.parse().ok().filter(|n| (1..=MAX_WIDTH).contains(n))
}

fn optional_attributes<'a>(input: &'a str, allowed: &[&str]) -> Option<(Attributes<'a>, usize)> {
    if input.starts_with('{') {
        read_attributes(input, allowed)
    } else {
        Some((Attributes(Vec::new()), 0))
    }
}

fn container(colons: usize, after: &str) -> Option<Directive> {
    let name_end = after
        .find(|c: char| !c.is_ascii_lowercase())
        .unwrap_or(after.len());
    let kind = ContainerKind::named(&after[..name_end])?;
    let mut rest = &after[name_end..];
    let mut title = None;
    if rest.starts_with('[') {
        let (label, length) = read_label(rest)?;
        title = (!label.is_empty()).then_some(label);
        rest = &rest[length..];
    }
    let (given, length) = optional_attributes(rest, kind.attribute_names())?;
    if length != rest.len() {
        return None;
    }

    let width = match given.get("width") {
        Some(value) if kind == ContainerKind::Column => Some(
            value
                .parse::<f32>()
                .ok()
                .filter(|n| *n > 0.0 && *n <= 100.0)?
                .to_string(),
        ),
        Some(value) => Some(pixels(value)?.to_string()),
        None => None,
    };
    let color = match given.get("color") {
        Some(value) => Some(table::color(value)?),
        None => None,
    };
    let id = given.get("id").map(str::to_string);
    if kind == ContainerKind::Synced && id.as_deref().is_none_or(str::is_empty) {
        return None;
    }
    let attributes = ContainerAttributes {
        width,
        color,
        icon: given.get("icon").map(str::to_string),
        id,
    };
    Some(Directive::Open {
        colons,
        kind,
        title,
        attributes,
    })
}

fn card_url(label: &str) -> Option<String> {
    let lower = label.to_ascii_lowercase();
    (["http://", "https://"]
        .iter()
        .any(|scheme| lower.starts_with(scheme) && lower.len() > scheme.len())
        && !label.contains(char::is_whitespace))
    .then(|| label.to_string())
}

fn toc(attributes: &Attributes) -> Option<CfmEvent> {
    let level = |name: &str, default: u8| match attributes.get(name) {
        Some(value) => value.parse().ok().filter(|n| (1..=6).contains(n)),
        None => Some(default),
    };
    let (min_level, max_level) = (level("minLevel", 1)?, level("maxLevel", 6)?);
    (min_level <= max_level).then_some(CfmEvent::Toc {
        min_level,
        max_level,
    })
}

/// A directive that is alone on its line. `line` starts with `::` and has no trailing spaces.
fn block_directive(line: &str) -> Option<Directive> {
    let colons = line.len() - line.trim_start_matches(':').len();
    let after = &line[colons..];
    if colons >= 3 {
        return if after.is_empty() {
            Some(Directive::Close { colons })
        } else {
            container(colons, after)
        };
    }

    let name_end = after
        .find(|c: char| !c.is_ascii_lowercase())
        .unwrap_or(after.len());
    let (name, rest) = after.split_at(name_end);
    if name == "card" {
        let (label, length) = read_label(rest)?;
        return (length == rest.len())
            .then(|| card_url(&label))
            .flatten()
            .map(|url| Directive::Leaf(CfmEvent::Card { url, large: true }));
    }
    let allowed: &[&str] = match name {
        "toc" => &["minLevel", "maxLevel"],
        "table" => &["width", "cols", "align"],
        "rule" => &["width"],
        _ => return None,
    };
    let (given, length) = optional_attributes(rest, allowed)?;
    if length != rest.len() {
        return None;
    }
    let event = match name {
        "toc" => toc(&given)?,
        "rule" => CfmEvent::Rule {
            width: given.width()?,
        },
        _ => CfmEvent::TableSize {
            width: given.width()?,
            cols: match given.get("cols") {
                Some(cols) => cols.split(',').map(pixels).collect::<Option<_>>()?,
                None => Vec::new(),
            },
            align: given.align()?,
        },
    };
    Some(Directive::Leaf(event))
}

fn jira_key(key: &str) -> bool {
    let Some((project, number)) = key.split_once('-') else {
        return false;
    };
    let mut project = project.bytes();
    project.next().is_some_and(|b| b.is_ascii_uppercase())
        && project.len() > 0
        && project.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && !number.starts_with('0')
        && !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
}

fn inline_event(name: &str, label: String, given: &Attributes) -> Option<CfmEvent> {
    if label.is_empty() {
        return None;
    }
    match name {
        "status" => {
            let color = match given.get("color") {
                None => StatusColor::Grey,
                Some(color) => match color.to_ascii_lowercase().as_str() {
                    "grey" | "gray" => StatusColor::Grey,
                    "red" => StatusColor::Red,
                    "yellow" => StatusColor::Yellow,
                    "green" => StatusColor::Green,
                    "blue" => StatusColor::Blue,
                    "purple" => StatusColor::Purple,
                    _ => return None,
                },
            };
            Some(CfmEvent::Status { text: label, color })
        }
        "jira" => jira_key(&label).then_some(CfmEvent::Jira { key: label }),
        "mention" => {
            let id = given.get("id").filter(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b":-_".contains(&b))
            })?;
            Some(CfmEvent::Mention {
                name: label,
                account_id: id.to_string(),
            })
        }
        "card" => card_url(&label).map(|url| CfmEvent::Card { url, large: false }),
        "confluence-xml" => label.starts_with('<').then_some(CfmEvent::InlineXml(label)),
        "date" => (label.len() == 10 && label.parse::<jiff::civil::Date>().is_ok())
            .then_some(CfmEvent::Date(label)),
        _ => None,
    }
}

const INLINE_NAMES: [&str; 6] = [
    "status",
    "jira",
    "mention",
    "card",
    "date",
    "confluence-xml",
];

/// The inline directive at the start of `input`, which starts with `:`, and its length. A length
/// without a directive is text that only looks like one.
fn inline_directive(input: &str) -> Option<(Option<CfmEvent>, usize)> {
    let name = INLINE_NAMES.into_iter().find(|name| {
        input[1..]
            .strip_prefix(name)
            .is_some_and(|rest| rest.starts_with('['))
    })?;
    let start = 1 + name.len();
    let (label, length) = read_label(&input[start..])?;
    let end = start + length;
    let allowed: &[&str] = match name {
        "status" => &["color"],
        "mention" => &["id"],
        _ => &[],
    };
    // A `{` directly after the label always belongs to the directive.
    let Some((given, length)) = optional_attributes(&input[end..], allowed) else {
        return Some((None, end));
    };
    Some((inline_event(name, label, &given), end + length))
}

/// The length of the indentation, `>` and list markers before the content of a line.
fn prefix_length(line: &str) -> usize {
    let mut rest = line;
    loop {
        let trimmed = rest.trim_start_matches([' ', '\t']);
        let digits = trimmed.len()
            - trimmed
                .trim_start_matches(|c: char| c.is_ascii_digit())
                .len();
        let after_marker = if let Some(after) = trimmed.strip_prefix('>') {
            Some(after)
        } else if digits > 0 {
            trimmed[digits..]
                .strip_prefix(['.', ')'])
                .filter(|after| after.starts_with([' ', '\t']))
        } else {
            trimmed
                .strip_prefix(['-', '+', '*'])
                .filter(|after| after.starts_with([' ', '\t']))
        };
        match after_marker {
            Some(after) => rest = after,
            None => return line.len() - trimmed.len(),
        }
    }
}

/// The characters that the parser makes from numeric references such as `&#xE000;`.
fn referenced_chars(body: &str) -> HashSet<char> {
    body.split("&#")
        .skip(1)
        .filter_map(|rest| {
            let (number, radix) = match rest.strip_prefix(['x', 'X']) {
                Some(hex) => (hex, 16),
                None => (rest, 10),
            };
            let end = number.find(|c: char| !c.is_digit(radix))?;
            if !number[end..].starts_with(';') {
                return None;
            }
            char::from_u32(u32::from_str_radix(&number[..end], radix).ok()?)
        })
        .collect()
}

/// The body with a placeholder for every directive, so that one parse of the whole document finds
/// them in their blocks.
struct Source {
    text: String,
    marker: char,
    directives: Vec<(String, Directive)>,
    /// The range of each placeholder, in `text` and in the body.
    replaced: Vec<(Range<usize>, Range<usize>)>,
}

impl Source {
    fn new(body: &str) -> Self {
        let referenced = referenced_chars(body);
        let marker = (0xE000..)
            .filter_map(char::from_u32)
            .find(|c| !body.contains(*c) && !referenced.contains(c))
            .unwrap_or('\u{E000}');
        let mut source = Source {
            text: String::with_capacity(body.len()),
            marker,
            directives: Vec::new(),
            replaced: Vec::new(),
        };
        // The same text gets the same placeholder, so that reference labels still match.
        let mut known = HashMap::new();
        let mut copied = 0;
        let mut offset = 0;
        for line in body.split_inclusive('\n') {
            for (range, directive) in Self::find(line.trim_end_matches(['\r', '\n'])) {
                let range = offset + range.start..offset + range.end;
                let written = &body[range.clone()];
                let (open, close) = directive.wrap();
                let index = *known.entry(written).or_insert_with(|| {
                    source.directives.push((written.to_string(), directive));
                    source.directives.len() - 1
                });
                source.text.push_str(&body[copied..range.start]);
                let start = source.text.len();
                source
                    .text
                    .push_str(&format!("{open}{marker}{index}{marker}{close}"));
                source
                    .replaced
                    .push((start..source.text.len(), range.clone()));
                copied = range.end;
            }
            offset += line.len();
        }
        source.text.push_str(&body[copied..]);
        source
    }

    fn find(line: &str) -> Vec<(Range<usize>, Directive)> {
        let start = prefix_length(line);
        let content = line[start..].trim_end_matches(' ');
        if content.starts_with("::")
            && let Some(directive) = block_directive(content)
        {
            return vec![(start..start + content.len(), directive)];
        }
        let closed = closed_brackets(line);
        let mut found = Vec::new();
        let mut at = 0;
        while let Some(colon) = line[at..].find(':') {
            let start = at + colon;
            at = start + 1;
            let glued = line[..start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == ':' || c == '\\');
            if glued {
                continue;
            }
            let label = line[at..].find(|c: char| !c.is_ascii_lowercase() && c != '-');
            if !label.is_some_and(|length| closed.contains(&(at + length))) {
                continue;
            }
            if let Some((event, length)) = inline_directive(&line[start..]) {
                at = start + length;
                if let Some(event) = event {
                    found.push((start..at, Directive::Inline(event)));
                }
            }
        }
        found
    }

    /// The position in the body of a position in `text`.
    fn original(&self, at: usize) -> usize {
        let before = self.replaced.partition_point(|(new, _)| new.start <= at);
        match before.checked_sub(1).map(|i| &self.replaced[i]) {
            Some((new, old)) if at < new.end => old.start,
            Some((new, old)) => old.end + (at - new.end),
            None => at,
        }
    }

    /// Splits text at its placeholders.
    fn segments<'a>(&self, text: &'a str) -> Vec<Result<&'a str, usize>> {
        let mut segments = Vec::new();
        let mut rest = text;
        while let Some(start) = rest.find(self.marker) {
            let after = &rest[start + self.marker.len_utf8()..];
            let Some(end) = after.find(self.marker) else {
                break;
            };
            let Ok(index) = after[..end].parse::<usize>() else {
                break;
            };
            let Some((_, directive)) = self.directives.get(index) else {
                break;
            };
            let (open, close) = directive.wrap();
            let before = &rest[..start];
            let before = before.strip_suffix(open).unwrap_or(before);
            let next = &after[end + self.marker.len_utf8()..];
            let next = next.strip_prefix(close).unwrap_or(next);
            if !before.is_empty() {
                segments.push(Ok(before));
            }
            segments.push(Err(index));
            rest = next;
        }
        if !rest.is_empty() {
            segments.push(Ok(rest));
        }
        segments
    }

    /// The text as it was written.
    fn restore(&self, text: &str) -> String {
        self.segments(text)
            .into_iter()
            .map(|segment| match segment {
                Ok(text) => text,
                Err(index) => &self.directives[index].0,
            })
            .collect()
    }

    fn restore_cow(&self, text: CowStr<'static>) -> CowStr<'static> {
        if text.contains(self.marker) {
            CowStr::from(self.restore(&text))
        } else {
            text
        }
    }

    /// The directive of an HTML block that is nothing else.
    fn alone(&self, html: &str) -> Option<usize> {
        let index = html
            .trim()
            .strip_prefix(BLOCK_WRAP.0)?
            .strip_suffix(BLOCK_WRAP.1)?
            .strip_prefix(self.marker)?
            .strip_suffix(self.marker)?
            .parse::<usize>()
            .ok()?;
        self.directives
            .get(index)
            .filter(|(_, directive)| directive.is_block())
            .map(|_| index)
    }
}

enum Item {
    Event(Event<'static>),
    /// Text events that follow each other, as one.
    Text(String),
    /// A whole HTML block.
    Html(String),
}

struct Block {
    item: Item,
    range: Range<usize>,
    /// The list item, quote or other block that directly contains it.
    scope: usize,
}

/// The events of the parser, with each HTML block as one item.
fn read(source: &Source, tables: &mut Tables) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut scopes = vec![0];
    let mut next_scope = 0;
    let mut html: Option<(String, Range<usize>)> = None;

    for (event, range) in Parser::new_ext(&source.text, parser_options()).into_offset_iter() {
        let range = source.original(range.start)..source.original(range.end);
        let scope = scopes.last().copied().unwrap_or(0);
        match event {
            Event::Start(Tag::HtmlBlock) => html = Some((String::new(), range)),
            Event::End(TagEnd::HtmlBlock) => {
                if let Some((text, range)) = html.take() {
                    if source.alone(&text).is_none() {
                        tables.feed(scope, blocks.len(), &text);
                    }
                    blocks.push(Block {
                        item: Item::Html(text),
                        range,
                        scope,
                    });
                }
            }
            Event::Html(line) if html.is_some() => {
                if let Some((text, _)) = &mut html {
                    text.push_str(&line);
                }
            }
            Event::Text(text) => match blocks.last_mut() {
                Some(Block {
                    item: Item::Text(before),
                    range: before_range,
                    ..
                }) => {
                    before.push_str(&text);
                    before_range.end = range.end;
                }
                _ => blocks.push(Block {
                    item: Item::Text(text.into_string()),
                    range,
                    scope,
                }),
            },
            event => {
                match &event {
                    Event::Start(_) => {
                        next_scope += 1;
                        scopes.push(next_scope);
                    }
                    Event::End(_) => {
                        tables.close_scope(scope);
                        scopes.pop();
                    }
                    _ => {}
                }
                blocks.push(Block {
                    item: Item::Event(event.into_static()),
                    range,
                    scope,
                });
            }
        }
    }
    blocks
}

/// The kind of each container line that has a partner, by the index of its block.
fn match_containers(source: &Source, blocks: &[Block], tables: &Tables) -> HashMap<usize, bool> {
    // The open tags of raw tables, which are scopes of their own.
    let mut tags: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut next_tag = 0;
    let mut open: HashMap<(usize, usize), Vec<(usize, usize)>> = HashMap::new();
    let mut pairs = Vec::new();

    for (index, block) in blocks.iter().enumerate() {
        let Item::Html(html) = &block.item else {
            continue;
        };
        let stack = tags.entry(block.scope).or_default();
        if let Some(pieces) = tables.found.get(&index) {
            for piece in pieces {
                match piece {
                    Piece::Tag(TableToken::Open { name, .. }) if !matches!(*name, "br" | "col") => {
                        next_tag += 1;
                        stack.push(next_tag);
                    }
                    Piece::Tag(TableToken::Link { .. }) => {
                        next_tag += 1;
                        stack.push(next_tag);
                    }
                    Piece::Tag(TableToken::Close(_)) => {
                        stack.pop();
                    }
                    _ => {}
                }
            }
            continue;
        }
        let Some(directive) = source.alone(html) else {
            continue;
        };
        let key = (block.scope, stack.last().copied().unwrap_or(0));
        match source.directives[directive].1 {
            Directive::Open { colons, .. } => open.entry(key).or_default().push((index, colons)),
            Directive::Close { colons } => {
                let stack = open.entry(key).or_default();
                if let Some(at) = stack.iter().rposition(|(_, opened)| *opened == colons) {
                    pairs.push((stack[at].0, index));
                    stack.truncate(at);
                }
            }
            _ => {}
        }
    }

    check_columns(source, blocks, pairs)
}

fn kind_at(source: &Source, blocks: &[Block], index: usize) -> Option<ContainerKind> {
    let Item::Html(html) = &blocks[index].item else {
        return None;
    };
    match source.directives[source.alone(html)?].1 {
        Directive::Open { kind, .. } => Some(kind),
        _ => None,
    }
}

/// `columns` may only contain `column`, and `column` may only be in `columns`. The value is `true`
/// for an opening line.
fn check_columns(
    source: &Source,
    blocks: &[Block],
    pairs: Vec<(usize, usize)>,
) -> HashMap<usize, bool> {
    let ends: HashMap<usize, usize> = pairs.iter().copied().collect();
    let mut columns = HashMap::new();
    for &(start, end) in &pairs {
        if kind_at(source, blocks, start) != Some(ContainerKind::Columns) {
            continue;
        }
        let mut inside = Vec::new();
        let mut at = start + 1;
        while at < end {
            match ends.get(&at) {
                Some(&close) if kind_at(source, blocks, at) == Some(ContainerKind::Column) => {
                    inside.push((at, close));
                    at = close + 1;
                }
                _ => break,
            }
        }
        if at == end {
            columns.insert(start, end);
            columns.extend(inside);
        }
    }

    pairs
        .into_iter()
        .filter(|(start, _)| {
            !matches!(
                kind_at(source, blocks, *start),
                Some(ContainerKind::Columns | ContainerKind::Column)
            ) || columns.contains_key(start)
        })
        .flat_map(|(start, end)| [(start, true), (end, false)])
        .collect()
}

struct Emitter<'s> {
    source: &'s Source,
    events: Vec<(CfmEvent, Range<usize>)>,
    checked: Vec<String>,
    /// The inline formatting tags that wait for their end, with their nesting depth.
    formats: Vec<(usize, &'static str, usize)>,
    depth: usize,
}

impl Emitter<'_> {
    fn push(&mut self, event: CfmEvent, range: &Range<usize>) {
        self.events.push((event, range.clone()));
    }

    fn markdown(&mut self, event: Event<'static>, range: &Range<usize>) {
        self.push(CfmEvent::Markdown(event), range);
    }

    fn directive(&mut self, index: usize, range: &Range<usize>) {
        match &self.source.directives[index].1 {
            Directive::Leaf(event) | Directive::Inline(event) => self.event(event, range),
            _ => self.paragraph(index, range),
        }
    }

    fn event(&mut self, event: &CfmEvent, range: &Range<usize>) {
        // A query such as `/online=1` in an address is not an event handler.
        if !matches!(event, CfmEvent::Card { .. })
            && let Some(label) = event.label()
        {
            self.checked.push(label.to_string());
        }
        self.push(event.clone(), range);
    }

    /// A directive line that has no effect.
    fn paragraph(&mut self, index: usize, range: &Range<usize>) {
        let written = self.source.directives[index].0.clone();
        self.markdown(Event::Start(Tag::Paragraph), range);
        self.markdown(Event::Text(written.into()), range);
        self.markdown(Event::End(TagEnd::Paragraph), range);
    }

    fn table(&mut self, pieces: &[Piece], html: &str, range: &Range<usize>) {
        self.checked.push(self.source.restore(html));
        for piece in pieces {
            match piece {
                Piece::Tag(token) => self.push(CfmEvent::Table(token.clone()), range),
                Piece::Text(text) => {
                    for segment in self.source.segments(text) {
                        match segment {
                            Ok(text) => self.table_text(text, range),
                            Err(index) => match &self.source.directives[index].1 {
                                Directive::Inline(event) => self.event(event, range),
                                _ => {
                                    let written = self.source.directives[index].0.clone();
                                    self.table_text(&written, range);
                                }
                            },
                        }
                    }
                }
                Piece::Literal(text) => {
                    let written = self.source.restore(text);
                    self.table_text(&written, range);
                }
            }
        }
    }

    /// Entities such as `&nbsp;` stay, because they cannot become markup.
    fn table_text(&mut self, text: &str, range: &Range<usize>) {
        let text = text.replace('<', "&lt;").replace('>', "&gt;");
        self.push(CfmEvent::Table(TableToken::Text(text)), range);
    }

    /// Text outside code, where an inline directive is drawn.
    fn text(&mut self, text: &str, range: &Range<usize>) {
        for segment in self.source.segments(text) {
            let written = match segment {
                Ok(text) => text.to_string(),
                Err(index) => match &self.source.directives[index].1 {
                    Directive::Inline(_) => {
                        self.directive(index, range);
                        continue;
                    }
                    _ => self.source.directives[index].0.clone(),
                },
            };
            self.markdown(Event::Text(written.into()), range);
        }
    }

    fn inline_html(&mut self, raw: CowStr<'static>, range: &Range<usize>) {
        let raw = self.source.restore_cow(raw);
        if let Some(tag) = table::inline_tag(&raw) {
            if tag.name == "br" {
                self.checked.push(raw.to_string());
                self.push(CfmEvent::Table(tag.token), range);
                return;
            }
            if !tag.closing {
                self.formats.push((self.events.len(), tag.name, self.depth));
            } else if let Some(at) = self
                .formats
                .iter()
                .rposition(|(_, name, depth)| *name == tag.name && *depth == self.depth)
            {
                let start = self.formats[at].0;
                self.formats.truncate(at);
                if let CfmEvent::Markdown(Event::InlineHtml(open)) = &self.events[start].0
                    && let Some(open_tag) = table::inline_tag(open)
                {
                    self.checked.push(open.to_string());
                    self.events[start].0 = CfmEvent::Table(open_tag.token);
                    self.checked.push(raw.to_string());
                    self.push(CfmEvent::Table(tag.token), range);
                    return;
                }
            }
        }
        // Without its partner a tag is shown as text.
        self.markdown(Event::InlineHtml(raw), range);
    }
}

fn restore_tag(source: &Source, tag: Tag<'static>) -> Tag<'static> {
    let restore = |text| source.restore_cow(text);
    match tag {
        Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        } => Tag::Link {
            link_type,
            dest_url: restore(dest_url),
            title: restore(title),
            id: restore(id),
        },
        Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        } => Tag::Image {
            link_type,
            dest_url: restore(dest_url),
            title: restore(title),
            id: restore(id),
        },
        Tag::CodeBlock(CodeBlockKind::Fenced(info)) => {
            Tag::CodeBlock(CodeBlockKind::Fenced(restore(info)))
        }
        Tag::FootnoteDefinition(name) => Tag::FootnoteDefinition(restore(name)),
        other => other,
    }
}

type FromText = fn(String) -> CfmEvent;

/// The event of a code block that is not shown as code.
fn whole_block(info: &str) -> Option<FromText> {
    let mut words = info.split_whitespace();
    match words.next()? {
        "confluence-xml" => Some(CfmEvent::ConfluenceXml),
        "mermaid" if words.next() != Some("source") => Some(CfmEvent::Mermaid),
        _ => None,
    }
}

/// `{width=760 wrap=true}` after the language of a code block, or alone without one.
fn code_attributes(info: &str) -> Option<(Option<u32>, bool)> {
    let (language, rest) = if info.starts_with('{') {
        ("", info)
    } else {
        info.split_once(' ')?
    };
    let mut attributes = rest.trim();
    if language == "mermaid" {
        attributes = attributes
            .strip_prefix("source")
            .unwrap_or(attributes)
            .trim();
    }
    let (given, length) = read_attributes(attributes, &["width", "wrap"])?;
    if length != attributes.len() {
        return None;
    }
    let width = given.width()?;
    let wrap = match given.get("wrap") {
        Some("true") => true,
        Some("false") | None => false,
        Some(_) => return None,
    };
    Some((width, wrap))
}

pub fn parse(body: &str) -> Document {
    let source = Source::new(body);
    let mut tables = Tables::default();
    let blocks = read(&source, &mut tables);
    let containers = match_containers(&source, &blocks, &tables);

    let mut emitter = Emitter {
        source: &source,
        events: Vec::with_capacity(blocks.len()),
        checked: Vec::new(),
        formats: Vec::new(),
        depth: 0,
    };
    let mut kinds = Vec::new();
    // The number of images and code blocks around the current item.
    let mut images = Vec::new();
    let mut code = false;
    // A code block that becomes one event, with its text.
    let mut whole: Option<(FromText, String, Range<usize>)> = None;
    // The index of the image that just ended, and its end in the body.
    let mut after_image: Option<(usize, usize)> = None;

    for (index, block) in blocks.iter().enumerate() {
        let range = &block.range;
        let sized = after_image.take();
        match &block.item {
            Item::Html(html) => {
                if let Some(pieces) = tables.found.get(&index) {
                    emitter.table(pieces, html, range);
                    continue;
                }
                let Some(directive) = source.alone(html) else {
                    emitter.push(CfmEvent::RawHtml(source.restore(html)), range);
                    continue;
                };
                match (&source.directives[directive].1, containers.get(&index)) {
                    (
                        Directive::Open {
                            kind,
                            title,
                            attributes,
                            ..
                        },
                        Some(true),
                    ) => {
                        kinds.push(*kind);
                        emitter.checked.extend(title.clone());
                        emitter.push(
                            CfmEvent::ContainerStart {
                                kind: *kind,
                                title: title.clone(),
                                attributes: attributes.clone(),
                            },
                            range,
                        );
                    }
                    (Directive::Close { .. }, Some(false)) => {
                        if let Some(kind) = kinds.pop() {
                            emitter.push(CfmEvent::ContainerEnd(kind), range);
                        }
                    }
                    (Directive::Leaf(CfmEvent::TableSize { cols, .. }), _) => {
                        let fits = matches!(
                            blocks.get(index + 1),
                            Some(Block { item: Item::Event(Event::Start(Tag::Table(columns))), .. })
                                if cols.is_empty() || cols.len() == columns.len()
                        );
                        if fits {
                            emitter.directive(directive, range);
                        } else {
                            emitter.paragraph(directive, range);
                        }
                    }
                    _ => emitter.directive(directive, range),
                }
            }
            Item::Text(text) => {
                if let Some((_, content, _)) = &mut whole {
                    content.push_str(&source.restore(text));
                    continue;
                }
                let mut text: &str = text;
                // The parser drops the backslash of an escaped `{`.
                if let Some((image, end)) = sized
                    && body[end..].starts_with('{')
                    && let Some((given, length)) = read_attributes(text, &["width", "align"])
                    && let (Some(width), Some(align)) = (given.width(), given.align())
                {
                    emitter
                        .events
                        .insert(image, (CfmEvent::ImageSize { width, align }, range.clone()));
                    text = &text[length..];
                }
                if code || !images.is_empty() {
                    let restored = if code {
                        source.restore(text)
                    } else {
                        source
                            .segments(text)
                            .into_iter()
                            .map(|segment| match segment {
                                Ok(text) => text,
                                Err(index) => match &source.directives[index] {
                                    (_, Directive::Inline(event)) => {
                                        event.label().unwrap_or_default()
                                    }
                                    (written, _) => written,
                                },
                            })
                            .collect()
                    };
                    emitter.markdown(Event::Text(restored.into()), range);
                } else if !text.is_empty() {
                    emitter.text(text, range);
                }
            }
            Item::Event(event) => match event.clone() {
                Event::Code(text) => {
                    emitter.markdown(Event::Code(source.restore_cow(text)), range);
                }
                Event::InlineHtml(raw) if images.is_empty() => emitter.inline_html(raw, range),
                Event::InlineHtml(raw) => {
                    emitter.markdown(Event::InlineHtml(source.restore_cow(raw)), range);
                }
                Event::Html(raw) => {
                    emitter.markdown(Event::Html(source.restore_cow(raw)), range);
                }
                Event::FootnoteReference(name) => {
                    emitter.markdown(Event::FootnoteReference(source.restore_cow(name)), range);
                }
                Event::Start(tag) => {
                    emitter.depth += 1;
                    let mut tag = restore_tag(&source, tag);
                    match &mut tag {
                        Tag::Image { .. } => images.push(emitter.events.len()),
                        Tag::CodeBlock(kind) => {
                            code = true;
                            if let CodeBlockKind::Fenced(info) = kind {
                                if let Some(event) = whole_block(info) {
                                    whole = Some((event, String::new(), range.clone()));
                                    continue;
                                }
                                if let Some((width, wrap)) = code_attributes(info) {
                                    if width.is_some() || wrap {
                                        emitter
                                            .push(CfmEvent::CodeAttributes { width, wrap }, range);
                                    }
                                    // Else the attributes would become the language of the block.
                                    if info.starts_with('{') {
                                        *info = CowStr::from("");
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                    emitter.markdown(Event::Start(tag), range);
                }
                Event::End(tag) => {
                    emitter.depth = emitter.depth.saturating_sub(1);
                    let depth = emitter.depth;
                    emitter.formats.retain(|(_, _, opened)| *opened <= depth);
                    let tag = match tag {
                        TagEnd::CodeBlock => {
                            code = false;
                            if let Some((event, content, range)) = whole.take() {
                                emitter.push(event(content), &range);
                                continue;
                            }
                            tag
                        }
                        TagEnd::Image => {
                            after_image = images.pop().map(|image| (image, range.end));
                            tag
                        }
                        other => other,
                    };
                    emitter.markdown(Event::End(tag), range);
                }
                other => emitter.markdown(other, range),
            },
        }
    }

    Document {
        events: emitter.events,
        checked: emitter.checked,
    }
}

#[cfg(test)]
mod tests {
    use crate::markdown::{RenderContext, block_starts, headings, render_html, render_html_with};

    fn html(markdown: &str) -> String {
        render_html(markdown).html
    }

    fn assert_parts(markdown: &str, parts: &[&str]) {
        let html = html(markdown);
        let mut rest = html.as_str();
        for part in parts {
            let at = rest
                .find(part)
                .unwrap_or_else(|| panic!("{part:?} is missing or out of order: {html}"));
            rest = &rest[at + part.len()..];
        }
    }

    #[test]
    fn every_panel_renders_with_and_without_a_title() {
        for (name, label) in [
            ("info", "Info"),
            ("note", "Note"),
            ("success", "Success"),
            ("warning", "Warning"),
            ("error", "Error"),
            ("tip", "Tip"),
        ] {
            let start = format!(
                r#"<div class="cfm-panel cfm-panel-{name}" role="note" aria-label="{label}">"#
            );
            assert_parts(
                &format!(":::{name}[A **b** \\[c\\] <i>]\ntext\n:::"),
                &[
                    &start,
                    r#"<p class="cfm-panel-title">A **b** [c] &lt;i&gt;</p>"#,
                    "<p>text</p>",
                    "</div></div>",
                ],
            );
            for untitled in [
                format!(":::{name}\ntext\n:::"),
                format!(":::{name}[]\ntext\n:::"),
            ] {
                assert!(!html(&untitled).contains("cfm-panel-title"), "{untitled}");
            }
        }
        assert_parts(
            ":::panel{color=#DEEBFF icon=🚀 width=1800}\nx\n:::",
            &[
                "cfm-panel-custom cfm-panel-emoji cfm-sized",
                r#"style="--cfm-width:1800px;background-color:#DEEBFF""#,
                "🚀",
            ],
        );
    }

    #[test]
    fn containers_end_the_block_before_them() {
        for before in ["text", "- item", "> quote", "| a |\n| - |\n| b |"] {
            let html = html(&format!("{before}\n:::info\nin\n:::\nafter **b**"));
            assert!(!html.contains(":::"), "{html}");
            assert!(
                html.ends_with("<p>in</p>\n</div></div>\n<p>after <strong>b</strong></p>\n"),
                "{html}"
            );
        }
    }

    #[test]
    fn containers_nest_with_the_same_and_with_other_numbers_of_colons() {
        for (outer, inner) in [(":::", ":::"), ("::::", ":::"), (":::", "::::")] {
            assert_parts(
                &format!("{outer}expand[E]\n{inner}info\nx\n{inner}\n{outer}\nafter"),
                &[
                    "<details class=\"cfm-expand\"><summary>E</summary>",
                    "cfm-panel-info",
                    "<p>x</p>",
                    "</div></div>",
                    "</div></details>",
                    "<p>after</p>",
                ],
            );
        }
        assert_parts(
            "::::expand\n:::info\nx\n::::",
            &["Click here to expand...", "<p>:::info</p>", "</details>"],
        );
    }

    #[test]
    fn containers_stay_in_their_list_item_or_quote() {
        assert_parts(
            "- a\n\n  :::info\n  in\n  :::\n- b",
            &["<li>", "cfm-panel-info", "</div></div>", "</li>", "<li>"],
        );
        assert_parts(
            "> :::note\n> q\n> :::",
            &["<blockquote>", "cfm-panel-note", "</blockquote>"],
        );
        assert_parts(
            "- :::info\n  a\n\n:::",
            &["<p>:::info</p>", "</ul>", "<p>:::</p>"],
        );
    }

    #[test]
    fn a_container_holds_any_markdown() {
        let markdown = ":::info\n# Head\n\n- a\n\n| t |\n| - |\n| u |\n\n```\n:::\n```\n\n[r] n[^1]\n:::\n\n[r]: https://a.dev\n[^1]: foot";
        let rendered = render_html(markdown);
        assert_eq!(rendered.toc[0].id, "h-head");
        assert_parts(
            markdown,
            &[
                "cfm-panel-info",
                "<h1 id=\"h-head\">",
                "<li>a</li>",
                "<table>",
                "<code>:::\n</code>",
                "href=\"https://a.dev\"",
                "footnote-reference",
                "</div></div>",
            ],
        );
    }

    #[test]
    fn columns_need_columns_directly_inside() {
        assert_parts(
            ":::columns\n:::column{width=50}\nL\n:::\n:::column\nR\n:::\n:::",
            &[
                "<div class=\"cfm-columns\">",
                "<div class=\"cfm-column\" style=\"--cfm-column:50\">",
                "<p>L</p>",
                "<div class=\"cfm-column\">",
                "<p>R</p>",
            ],
        );
        for wrong in [
            ":::columns\ntext\n:::column\nL\n:::\n:::",
            ":::column\nL\n:::",
        ] {
            assert!(!html(wrong).contains("cfm-column"), "{wrong}");
            assert!(html(wrong).contains("<p>:::column</p>"), "{wrong}");
        }
    }

    #[test]
    fn a_synced_block_shows_only_its_content() {
        let html = html(":::synced{id=secret-id}\nx\n:::");
        assert_eq!(html, "<div class=\"cfm-synced\">\n<p>x</p>\n</div>\n");
    }

    #[test]
    fn invalid_directives_stay_as_written() {
        for text in [
            ":::danger",
            ":::info Title",
            "::: info",
            ":::Info",
            ":::info",
            ":::",
            ":::info{color=red}",
            ":::info{width=0}",
            ":::panel{color=url(x)}",
            ":::synced",
            ":status[X]{color=orange}",
            ":status[X]{color=red color=red}",
            ":status[]",
            ":status[open",
            ":jira[abc]",
            ":jira[ABC-0]",
            ":jira[A-1]",
            ":mention[@Name]",
            ":mention[@Name]{id=a/b}",
            ":card[javascript:alert]",
            ":card[https://]",
            ":date[2026-02-30]",
            ":date[28 Dec]",
            "::toc{maxLevel=9}",
            "::toc{minLevel=3 maxLevel=2}",
            "::rule{width=x}",
            "::table{width=100}",
            "a:status[x]",
        ] {
            assert_eq!(html(text), format!("<p>{text}</p>\n"));
        }
        assert_eq!(html("\\:status[x]"), "<p>:status[x]</p>\n");
        assert_eq!(
            html(":::info\n\nThe **rest**"),
            "<p>:::info</p>\n<p>The <strong>rest</strong></p>\n"
        );
    }

    #[test]
    fn directives_in_code_stay_as_written() {
        let code = ":::info\n:status[x]\n::toc\n:::\n";
        assert_eq!(
            html(&format!("```\n{code}```")),
            format!("<pre><code>{code}</code></pre>\n")
        );
        assert_eq!(
            html(&format!("    {}", code.trim_end().replace('\n', "\n    "))),
            format!("<pre><code>{}</code></pre>\n", code.trim_end())
        );
        assert_eq!(
            html("`:status[x]{color=red}`"),
            "<p><code>:status[x]{color=red}</code></p>\n"
        );
    }

    #[test]
    fn directives_in_addresses_and_titles_stay_as_written() {
        assert_parts(
            "[a](x.md?q=;:date[2026-12-28] \"t :status[y]\")",
            &[
                "href=\"x.md?q=;:date[2026-12-28]\"",
                "title=\"t :status[y]\"",
            ],
        );
        assert_parts("![a :status[DONE]](x.png)", &["alt=\"a DONE\""]);
    }

    #[test]
    fn a_private_use_character_of_the_document_is_no_placeholder() {
        assert_eq!(
            html("\u{E000}0\u{E000} :status[x]"),
            "<p>\u{E000}0\u{E000} <span class=\"cfm-status cfm-status-grey\">x</span></p>\n"
        );
    }

    #[test]
    fn status_badges_work_wherever_text_does() {
        for color in ["grey", "red", "yellow", "green", "blue", "purple"] {
            let written = format!(":status[Done]{{color={}}}", color.to_uppercase());
            let badge = format!("<span class=\"cfm-status cfm-status-{color}\">Done</span>");
            for (before, after) in [
                ("", ""),
                ("# ", ""),
                ("**", "**"),
                ("- ", ""),
                ("[", "](https://a.dev)"),
                ("| a |\n| - |\n| ", " |"),
                ("<table><tr><td>", "</td></tr></table>"),
            ] {
                let html = html(&format!("{before}{written}{after}"));
                assert!(html.contains(&badge), "{html}");
            }
        }
        assert!(html(":status[x]{color=gray}").contains("cfm-status-grey"));
        assert_parts(
            "| a | b |\n| - | - |\n| :status[x|y] | z |",
            &[">x|y</span></td><td>z</td>"],
        );
    }

    #[test]
    fn a_jira_badge_is_a_link_only_with_a_site_and_outside_links() {
        let context = RenderContext {
            jira_site: Some("https://acme.atlassian.net".to_string()),
            ..Default::default()
        };
        let linked = render_html_with(":jira[AB_2-10]", &context).html;
        assert!(
            linked.contains(
                r#"<a class="cfm-jira" href="https://acme.atlassian.net/browse/AB_2-10" target="_blank" rel="noopener noreferrer">AB_2-10</a>"#
            ),
            "{linked}"
        );
        let badge = "<span class=\"cfm-jira\">AB-1</span>";
        assert!(html(":jira[AB-1]").contains(badge));
        for nested in [
            "[x :jira[AB-1]](https://a.dev)",
            "<table><tr><td><a href=\"https://a.dev\">:jira[AB-1]</a></td></tr></table>",
        ] {
            let html = render_html_with(nested, &context).html;
            assert!(html.contains(badge), "{html}");
        }
    }

    #[test]
    fn a_mention_hides_the_account_id() {
        for markdown in [
            ":mention[@Ann <b>]{id=712020:0a1b-2c}",
            "<table><tr><td>:mention[@Ann <b>]{id=712020:0a1b-2c}</td></tr></table>",
        ] {
            let html = html(markdown);
            assert!(
                html.contains("<span class=\"cfm-mention\">@Ann &lt;b&gt;</span>"),
                "{html}"
            );
            assert!(!html.contains("712020"), "{html}");
        }
    }

    #[test]
    fn cards_dates_and_rules_render() {
        assert_parts(
            "see :card[https://a.dev/x?a=1&online=1]",
            &["<a class=\"cfm-card\" href=\"https://a.dev/x?a=1&amp;online=1\" target=\"_blank\""],
        );
        assert!(
            render_html(":card[https://a.dev/online=1]")
                .warnings
                .is_empty()
        );
        assert_parts(
            "::card[https://a.dev]",
            &["cfm-card-block", "cfm-card cfm-card-large"],
        );
        assert_parts(
            ":date[2026-02-03]",
            &["<time class=\"cfm-date\" datetime=\"2026-02-03\">3 Feb 2026</time>"],
        );
        assert_eq!(
            html("::rule{width=1800}"),
            "<hr class=\"cfm-rule cfm-sized\" style=\"--cfm-width:1800px\">\n"
        );
    }

    #[test]
    fn the_table_of_contents_lists_every_heading_of_its_levels() {
        let markdown = "# A\n\n::toc{minLevel=2 maxLevel=3}\n\n## Plan :status[DRAFT]{color=red}\n\n:::expand\n### In\n:::\n\n#### Deep";
        let rendered = render_html(markdown);
        let ids: Vec<&str> = rendered.toc.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(ids, ["h-a", "h-plan-draft", "h-in", "h-deep"]);
        let start = rendered.html.find("<nav").unwrap();
        let end = rendered.html.find("</nav>").unwrap();
        assert_eq!(
            &rendered.html[start..end],
            "<nav class=\"cfm-toc\" aria-label=\"Table of contents\"><ul>\n\
             <li style=\"--toc-depth: 0\"><a href=\"#h-plan-draft\">Plan DRAFT</a></li>\n\
             <li style=\"--toc-depth: 1\"><a href=\"#h-in\">In</a></li>\n</ul>"
        );
        assert_parts("::toc", &["No headings in this document."]);
    }

    #[test]
    fn a_lone_image_with_a_title_or_size_becomes_a_figure() {
        assert_eq!(
            html("![f](a.png \"Cap <b>\"){width=278 align=left}"),
            "<figure class=\"cfm-figure cfm-align-left cfm-sized\" style=\"--cfm-width:278px\">\
             <img src=\"a.png\" alt=\"f\" /><figcaption>Cap &lt;b&gt;</figcaption></figure>\n"
        );
        assert_parts("![f](a.png){width=20}", &["cfm-alone cfm-sized", "<img"]);
        assert_eq!(
            html("![f](a.png)"),
            "<p><img src=\"a.png\" alt=\"f\" /></p>\n"
        );
        assert_parts(
            "text ![f](a.png \"tip\"){width=20} more",
            &["<p>text <span", "title=\"tip\"", "</span> more</p>"],
        );
        for invalid in ["{width=x}", "{align=top}", " {width=20}"] {
            let html = html(&format!("![f](a.png){invalid}"));
            assert!(html.contains(&format!("/>{invalid}</p>")), "{html}");
        }
    }

    #[test]
    fn a_table_size_needs_a_table_with_as_many_columns() {
        let table = "| a | b |\n| - | - |\n| 1 | 2 |";
        for gap in ["\n", "\n\n"] {
            assert_parts(
                &format!("::table{{width=900 cols=100,200 align=left}}{gap}{table}"),
                &[
                    "<div class=\"cfm-table cfm-align-left cfm-sized\" style=\"--cfm-width:900px\"><table>",
                    "<colgroup><col style=\"width:100px\"><col style=\"width:200px\"></colgroup>",
                    "<thead>",
                    "</table>\n</div>",
                ],
            );
        }
        let wrong = html(&format!("::table{{cols=100}}\n{table}"));
        assert!(wrong.contains("<p>::table{cols=100}</p>"), "{wrong}");
        assert!(!wrong.contains("<colgroup>"), "{wrong}");
    }

    #[test]
    fn code_blocks_keep_their_language_and_get_a_size() {
        assert_eq!(
            html("```json {width=760 wrap=true}\n{}\n```"),
            "<div class=\"cfm-code cfm-wrap cfm-sized\" style=\"--cfm-width:760px\">\n\
             <pre><code class=\"language-json\">{}\n</code></pre>\n</div>\n"
        );
        assert!(!html("```json {width=x}\n{}\n```").contains("cfm-code"));
    }

    #[test]
    fn confluence_xml_is_a_card_with_the_exact_xml() {
        let rendered = render_html(
            "```confluence-xml\n<ac:structured-macro ac:name=\"draw\" onclick=\"x\">\n:::info\n:status[a] &amp;\n</ac:structured-macro>\n```",
        );
        assert!(rendered.warnings.is_empty());
        for part in [
            "Confluence macro: draw",
            "&lt;ac:structured-macro ac:name=&quot;draw&quot; onclick=&quot;x&quot;&gt;\n:::info\n:status[a] &amp;amp;\n&lt;/ac:structured-macro&gt;\n</code>",
        ] {
            assert!(rendered.html.contains(part), "{}", rendered.html);
        }
        assert_parts("```confluence-xml\n<p/>\n```", &["Confluence content"]);
    }

    #[test]
    fn mermaid_is_a_diagram_unless_it_is_marked_as_source() {
        let rendered = render_html("```mermaid\nA-->B :status[x] <script>\n```");
        assert_eq!(
            rendered.html,
            "<div class=\"cfm-mermaid\"><pre><code class=\"language-mermaid\">A--&gt;B :status[x] &lt;script&gt;\n</code></pre></div>\n"
        );
        assert!(rendered.warnings.is_empty());
        assert_eq!(
            html("```mermaid source\nA\n```"),
            "<pre><code class=\"language-mermaid\">A\n</code></pre>\n"
        );
        let sized = html("```mermaid source {width=700}\nA\n```");
        assert!(sized.contains("cfm-code cfm-sized") && !sized.contains("cfm-mermaid"));
    }

    #[test]
    fn script_content_in_titles_and_labels_is_reported() {
        for markdown in [
            ":::info[<script>x</script>]\na\n:::",
            ":status[<img onerror=x>]",
        ] {
            let rendered = render_html(markdown);
            assert_eq!(rendered.warnings.len(), 1, "{markdown}");
            assert!(!rendered.html.contains("<script") && !rendered.html.contains("<img"));
        }
    }

    #[test]
    fn positions_are_those_of_the_original_text() {
        let body = ":status[long label]{color=green} é\n\n:::info[T]\n## In :jira[AB-1]\n\ntext\n:::\n\n# Last\n";
        let found: Vec<_> = headings(body)
            .into_iter()
            .map(|h| (h.id, body[h.start..h.end].trim_end().to_string()))
            .collect();
        assert_eq!(
            found,
            [
                ("h-in-ab-1".to_string(), "## In :jira[AB-1]".to_string()),
                ("h-last".to_string(), "# Last".to_string()),
            ]
        );
        let blocks: Vec<&str> = block_starts(body)
            .into_iter()
            .map(|at| body[at..].lines().next().unwrap())
            .collect();
        assert_eq!(
            blocks,
            [
                ":status[long label]{color=green} é",
                ":::info[T]",
                "## In :jira[AB-1]",
                "text",
                ":::",
                "# Last",
            ]
        );
    }

    #[test]
    fn confluence_xml_in_a_sentence_is_shown_as_text() {
        let html =
            render_html("a :confluence-xml[<ac:placeholder onclick=\"x\">y</ac:placeholder>] b")
                .html;
        assert!(html.contains("ac:placeholder"), "{html}");
        assert!(!html.contains("<ac:placeholder"), "{html}");
    }
}
