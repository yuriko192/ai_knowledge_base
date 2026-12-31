//! Text with formatting, from storage XHTML to Markdown or to the HTML in a raw table cell.

use std::cmp::Reverse;

use super::{
    import::Context,
    storage::{Element, Node, parse},
};
use crate::markdown::cfm::REMOTE_FILE;

/// Why something cannot be written, so that the block around it stays XML.
#[derive(Debug)]
pub struct Unsupported;

pub type Converted<T> = std::result::Result<T, Unsupported>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mark {
    Link(String),
    Underline,
    Sub,
    Sup,
    Style(String),
    Strong,
    Em,
    Del,
    Code,
}

impl Mark {
    /// Formatting that is not visible on a space, and that Markdown does not accept next to one.
    fn is_delimited(&self) -> bool {
        matches!(self, Self::Strong | Self::Em | Self::Del)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Piece {
    Text(String),
    /// A directive, which works in Markdown and in HTML.
    Directive(String),
    /// Only works in Markdown.
    Markdown(String),
    Break,
}

#[derive(Debug, Clone)]
pub struct Run {
    pub piece: Piece,
    pub marks: Vec<Mark>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Paragraph,
    Heading,
    /// A cell of a GFM table, where `|` ends the cell.
    Cell,
}

/// Whether a node is part of a line of text.
pub fn is_inline(node: &Node) -> bool {
    match node {
        Node::Text { .. } => true,
        Node::Element(element) => match element.name.as_str() {
            "a"
            | "strong"
            | "b"
            | "em"
            | "i"
            | "u"
            | "s"
            | "del"
            | "strike"
            | "code"
            | "sub"
            | "sup"
            | "span"
            | "br"
            | "time"
            | "small"
            | "big"
            | "cite"
            | "q"
            | "ins"
            | "ac:link"
            | "ac:emoticon"
            | "ac:inline-comment-marker"
            | "ac:placeholder" => true,
            _ => matches!(element.macro_name(), "status" | "jira" | "view-file"),
        },
    }
}

pub fn directive_label(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '[' | ']') {
            out.push('\\');
        }
        out.push(if c == '\n' { ' ' } else { c });
    }
    out
}

/// The destination of a link in Markdown.
pub fn destination(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for (at, c) in url.char_indices() {
        match c {
            ' ' => out.push_str("%20"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            '|' => out.push_str("%7C"),
            '\\' => out.push_str("%5C"),
            '&' if starts_entity(&url[at..]) => out.push_str("&amp;"),
            c if c.is_ascii_control() => {}
            c => out.push(c),
        }
    }
    out
}

pub fn remote_file(filename: &str) -> String {
    let mut out = String::from(REMOTE_FILE);
    let mut buffer = [0; 4];
    for c in filename.chars() {
        if c.is_alphanumeric() || "-._~".contains(c) {
            out.push(c);
        } else {
            for byte in c.encode_utf8(&mut buffer).bytes() {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    out
}

fn starts_entity(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('&') else {
        return false;
    };
    let end = rest
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '#')
        .unwrap_or(rest.len());
    end > 0 && rest[end..].starts_with(';')
}

pub fn emoji(element: &Element) -> String {
    let named = |name: &str| {
        Some(match name {
            "smile" => "🙂",
            "sad" => "🙁",
            "cheeky" => "😛",
            "laugh" => "😀",
            "wink" => "😉",
            "thumbs-up" => "👍",
            "thumbs-down" => "👎",
            "information" => "ℹ️",
            "tick" => "✅",
            "cross" => "❌",
            "warning" => "⚠️",
            "plus" => "➕",
            "minus" => "➖",
            "question" => "❓",
            "light-on" | "light-off" => "💡",
            "yellow-star" | "red-star" | "green-star" | "blue-star" => "⭐",
            "heart" => "❤️",
            "broken-heart" => "💔",
            _ => return None,
        })
    };
    let name = element.attribute("ac:name").unwrap_or_default();
    element
        .attribute("ac:emoji-fallback")
        .filter(|text| !text.is_empty())
        .or_else(|| named(name))
        .or_else(|| element.attribute("ac:emoji-shortname"))
        .map_or_else(|| format!(":{name}:"), str::to_string)
}

fn push_mark(marks: &[Mark], mark: Mark) -> Vec<Mark> {
    let mut marks = marks.to_vec();
    // Links cannot be nested, and two of the same mark look like one.
    let known = match &mark {
        Mark::Link(_) => marks.iter().any(|m| matches!(m, Mark::Link(_))),
        mark => marks.contains(mark),
    };
    if !known {
        marks.push(mark);
    }
    marks
}

impl Context {
    pub fn runs(&self, xhtml: &str, nodes: &[Node]) -> Converted<Vec<Run>> {
        let mut out = Vec::new();
        self.collect(xhtml, nodes, &[], &mut out)?;
        Ok(tidy(out))
    }

    fn collect(
        &self,
        xhtml: &str,
        nodes: &[Node],
        marks: &[Mark],
        out: &mut Vec<Run>,
    ) -> Converted<()> {
        for node in nodes {
            match node {
                Node::Text { text, .. } => out.push(Run {
                    piece: Piece::Text(text.clone()),
                    marks: marks.to_vec(),
                }),
                Node::Element(element) => self.element(xhtml, element, marks, out)?,
            }
        }
        Ok(())
    }

    fn element(
        &self,
        xhtml: &str,
        element: &Element,
        marks: &[Mark],
        out: &mut Vec<Run>,
    ) -> Converted<()> {
        let mut push = |piece: Piece| {
            out.push(Run {
                piece,
                marks: marks.to_vec(),
            });
        };
        let mark = match element.name.as_str() {
            "strong" | "b" => Mark::Strong,
            "em" | "i" | "cite" => Mark::Em,
            "del" | "s" | "strike" => Mark::Del,
            "code" => Mark::Code,
            "u" | "ins" => Mark::Underline,
            "sub" => Mark::Sub,
            "sup" => Mark::Sup,
            "br" => {
                push(Piece::Break);
                return Ok(());
            }
            "small" | "big" | "q" | "ac:inline-comment-marker" => {
                return self.collect(xhtml, &element.children, marks, out);
            }
            "span" => match color_style(element.attribute("style").unwrap_or_default()) {
                Some(style) => Mark::Style(style),
                None => return self.collect(xhtml, &element.children, marks, out),
            },
            "time" => {
                let date = element.attribute("datetime").unwrap_or_default();
                if date.len() != 10 || date.parse::<jiff::civil::Date>().is_err() {
                    return self.inline_xml(xhtml, element, marks, out);
                }
                push(Piece::Directive(format!(":date[{date}]")));
                return Ok(());
            }
            "ac:emoticon" => {
                push(Piece::Text(emoji(element)));
                return Ok(());
            }
            "ac:image" => {
                push(Piece::Markdown(self.image(xhtml, element)?));
                return Ok(());
            }
            "a" => {
                let href = element.attribute("href").unwrap_or_default();
                if href.is_empty() {
                    return self.collect(xhtml, &element.children, marks, out);
                }
                let card = element.attribute("data-card-appearance").is_some();
                match card.then(|| self.card(href)).flatten() {
                    Some(directive) => {
                        push(Piece::Directive(directive));
                        return Ok(());
                    }
                    None => Mark::Link(href.to_string()),
                }
            }
            "ac:link" => return self.link(xhtml, element, marks, out),
            _ => match element.macro_name() {
                "status" => {
                    let color = element.parameter("colour").unwrap_or_default();
                    push(Piece::Directive(status(&status_text(element), &color)));
                    return Ok(());
                }
                "jira" => {
                    let known = [
                        "key",
                        "server",
                        "serverId",
                        "showSummary",
                        "columns",
                        "cache",
                    ];
                    let key = element.parameter("key").unwrap_or_default();
                    let directive = format!(":jira[{key}]");
                    let valid = element.parameters().all(|(name, _)| known.contains(&name))
                        && is_directive(&directive);
                    if !valid {
                        return self.inline_xml(xhtml, element, marks, out);
                    }
                    push(Piece::Directive(directive));
                    return Ok(());
                }
                "view-file" => {
                    let filename = attachment_name(element).ok_or(Unsupported)?;
                    out.push(Run {
                        piece: Piece::Text(filename.to_string()),
                        marks: push_mark(marks, Mark::Link(remote_file(filename))),
                    });
                    return Ok(());
                }
                _ => return self.inline_xml(xhtml, element, marks, out),
            },
        };
        self.collect(xhtml, &element.children, &push_mark(marks, mark), out)
    }

    fn inline_xml(
        &self,
        xhtml: &str,
        element: &Element,
        marks: &[Mark],
        out: &mut Vec<Run>,
    ) -> Converted<()> {
        let xml = &xhtml[element.range.clone()];
        if xml.contains('\n') {
            return Err(Unsupported);
        }
        out.push(Run {
            piece: Piece::Directive(format!(":confluence-xml[{}]", directive_label(xml))),
            marks: marks.to_vec(),
        });
        Ok(())
    }

    fn link(
        &self,
        xhtml: &str,
        element: &Element,
        marks: &[Mark],
        out: &mut Vec<Run>,
    ) -> Converted<()> {
        let anchor = element
            .attribute("ac:anchor")
            .map(|anchor| format!("#{anchor}"))
            .unwrap_or_default();
        if let Some(user) = element.child("ri:user") {
            let Some(id) = user.attribute("ri:account-id") else {
                return self.inline_xml(xhtml, element, marks, out);
            };
            let name = self.names.get(id).map_or("Unknown user", String::as_str);
            let directive = format!(":mention[@{}]{{id={id}}}", directive_label(name));
            if !is_directive(&directive) {
                return self.inline_xml(xhtml, element, marks, out);
            }
            out.push(Run {
                piece: Piece::Directive(directive),
                marks: marks.to_vec(),
            });
            return Ok(());
        }
        let (href, name) = if let Some(page) = element.child("ri:page") {
            let title = page.attribute("ri:content-title").unwrap_or_default();
            let url = self.page_url(page.attribute("ri:space-key"), title);
            let href = format!("{url}{anchor}");
            if element.attribute("ac:card-appearance").is_some()
                && let Some(directive) = self.card(&href)
            {
                out.push(Run {
                    piece: Piece::Directive(directive),
                    marks: marks.to_vec(),
                });
                return Ok(());
            }
            (href, title.to_string())
        } else if let Some(filename) = attachment_name(element) {
            (remote_file(filename), filename.to_string())
        } else if let Some(url) = element
            .child("ri:url")
            .and_then(|u| u.attribute("ri:value"))
        {
            (format!("{url}{anchor}"), url.to_string())
        } else if !anchor.is_empty() && !element.elements().any(|e| e.name.starts_with("ri:")) {
            (anchor.clone(), anchor[1..].to_string())
        } else {
            return self.inline_xml(xhtml, element, marks, out);
        };
        let marks = push_mark(marks, Mark::Link(href));
        match element
            .child("ac:link-body")
            .or_else(|| element.child("ac:plain-text-link-body"))
        {
            Some(body) => self.collect(xhtml, &body.children, &marks, out),
            None => {
                out.push(Run {
                    piece: Piece::Text(name),
                    marks,
                });
                Ok(())
            }
        }
    }

    /// The directive for a link that Confluence shows as a card.
    pub fn card(&self, href: &str) -> Option<String> {
        let issue = href
            .strip_prefix(self.site.as_str())
            .and_then(|path| path.strip_prefix("/browse/"))
            .map(|key| format!(":jira[{key}]"))
            .filter(|directive| is_directive(directive));
        issue.or_else(|| {
            Some(format!(":card[{}]", directive_label(href)))
                .filter(|directive| is_directive(directive))
        })
    }
}

/// Whether a text is exactly one directive for the parser of the renderer.
pub fn is_directive(text: &str) -> bool {
    use crate::markdown::cfm::{CfmEvent, parse};
    let events = parse(text).events;
    let count = events
        .iter()
        .filter(|(event, _)| !matches!(event, CfmEvent::Markdown(_)))
        .count();
    count == 1 && events.len() <= 3
}

pub fn status_text(element: &Element) -> String {
    let title = element.parameter("title").unwrap_or_default();
    if !title.trim().is_empty() {
        return title.trim().to_string();
    }
    // Confluence shows the name of the color then.
    let color = element.parameter("colour").unwrap_or_default();
    if color.is_empty() {
        "Grey".to_string()
    } else {
        color
    }
}

pub fn status(text: &str, color: &str) -> String {
    let color = color.to_ascii_lowercase();
    let color = match color.as_str() {
        "red" | "yellow" | "green" | "blue" | "purple" => format!("{{color={color}}}"),
        _ => String::new(),
    };
    format!(":status[{}]{color}", directive_label(text))
}

/// `None` also for a file of another page, because only the files of the page itself are loaded.
pub fn attachment_name(element: &Element) -> Option<&str> {
    element
        .descendants()
        .into_iter()
        .find(|child| child.name == "ri:attachment")
        .filter(|file| file.elements().next().is_none())?
        .attribute("ri:filename")
}

/// The colors of a `style`, as the renderer accepts them.
fn color_style(style: &str) -> Option<String> {
    let kept: Vec<String> = style
        .split(';')
        .filter_map(|declaration| {
            let (name, value) = declaration.split_once(':')?;
            let name = name.trim().to_ascii_lowercase();
            let value = crate::markdown::table::color(value)?;
            matches!(name.as_str(), "color" | "background-color")
                .then(|| format!("{name}: {value}"))
        })
        .collect();
    (!kept.is_empty()).then(|| kept.join("; "))
}

/// Like the browser, reads every run of line breaks and spaces as one space.
fn collapse(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if !c.is_ascii_whitespace() {
            out.push(c);
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    out
}

/// Joins text with the same formatting, and moves spaces out of formatting that Markdown does not
/// accept around them.
fn tidy(runs: Vec<Run>) -> Vec<Run> {
    let mut split: Vec<Run> = Vec::new();
    for run in runs {
        let Piece::Text(text) = &run.piece else {
            split.push(run);
            continue;
        };
        let text = collapse(text);
        let start = text.len() - text.trim_start().len();
        let end = start.max(text.trim_end().len());
        for part in [&text[..start], &text[start..end], &text[end..]] {
            if !part.is_empty() {
                split.push(Run {
                    piece: Piece::Text(part.to_string()),
                    marks: run.marks.clone(),
                });
            }
        }
    }

    let is_space = |run: &Run| matches!(&run.piece, Piece::Text(text) if text.trim().is_empty());
    let solid = |run: &Run| !is_space(run) && run.piece != Piece::Break;
    for index in 0..split.len() {
        if solid(&split[index]) {
            continue;
        }
        let before = split[..index].iter().rev().find(|run| solid(run));
        let after = split[index + 1..].iter().find(|run| solid(run));
        let both: Vec<Mark> = split[index]
            .marks
            .iter()
            .filter(|mark| {
                let around = |run: Option<&Run>| run.is_some_and(|run| run.marks.contains(mark));
                !mark.is_delimited() || (around(before) && around(after))
            })
            .cloned()
            .collect();
        split[index].marks = both;
    }

    let mut out: Vec<Run> = Vec::new();
    for run in split {
        if let Some(last) = out.last_mut()
            && let (Piece::Text(before), Piece::Text(text)) = (&mut last.piece, &run.piece)
            && last.marks == run.marks
        {
            let text = if before.ends_with(' ') {
                text.strip_prefix(' ').unwrap_or(text)
            } else {
                text
            };
            before.push_str(text);
        } else {
            out.push(run);
        }
    }
    // Neither the start nor the end of a block shows a space or a line break.
    let empty = |run: &Run| run.piece == Piece::Text(" ".to_string());
    while out.first().is_some_and(empty) {
        out.remove(0);
    }
    while out
        .last()
        .is_some_and(|run| empty(run) || run.piece == Piece::Break)
    {
        out.pop();
    }
    if let Some(Run {
        piece: Piece::Text(text),
        ..
    }) = out.first_mut()
    {
        *text = text.trim_start_matches(' ').to_string();
    }
    if let Some(Run {
        piece: Piece::Text(text),
        ..
    }) = out.last_mut()
    {
        *text = text.trim_end_matches(' ').to_string();
    }
    out
}

/// Opens and closes the marks of runs, so that the ones that last longest are outside.
fn nest(runs: &[Run], mut each: impl FnMut(Step)) {
    let extent = |mark: &Mark, from: usize| {
        runs[from..]
            .iter()
            .take_while(|run| run.marks.contains(mark))
            .count()
    };
    let mut open: Vec<Mark> = Vec::new();
    for (index, run) in runs.iter().enumerate() {
        let keep = open
            .iter()
            .take_while(|mark| run.marks.contains(mark))
            .count();
        for mark in open.drain(keep..).rev() {
            each(Step::Close(&mark));
        }
        let mut new: Vec<&Mark> = run.marks.iter().filter(|m| !open.contains(m)).collect();
        new.sort_by_key(|mark| {
            // Code shows Markdown as text, and a link is one unit for the reader.
            let class = match mark {
                Mark::Link(_) => 0,
                Mark::Code => 2,
                _ => 1,
            };
            (class, Reverse(extent(mark, index)))
        });
        for mark in new {
            each(Step::Open(mark));
            open.push(mark.clone());
        }
        each(Step::Piece(&run.piece, open.contains(&Mark::Code)));
    }
    for mark in open.iter().rev() {
        each(Step::Close(mark));
    }
}

enum Step<'a> {
    Open(&'a Mark),
    Close(&'a Mark),
    /// With whether it is code.
    Piece(&'a Piece, bool),
}

enum Token {
    /// Escaped text.
    Text(String),
    /// `**`, `*` or `~~`, and whether it opens.
    Delimiter(&'static str, bool),
    Other(String),
}

impl Token {
    fn text(&self) -> &str {
        match self {
            Self::Text(text) | Self::Other(text) => text,
            Self::Delimiter(text, _) => text,
        }
    }
}

fn code_span(text: &str, place: Place) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    let edge = |c: Option<char>| matches!(c, Some('`' | ' '));
    let pad = if edge(text.chars().next()) || edge(text.chars().next_back()) {
        " "
    } else {
        ""
    };
    let text = if place == Place::Cell {
        text.replace('|', "\\|")
    } else {
        text.to_string()
    };
    format!("{fence}{pad}{text}{pad}{fence}")
}

pub fn escape(text: &str, place: Place, starts_block: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut before: Option<char> = None;
    for (at, c) in text.char_indices() {
        let rest = &text[at + c.len_utf8()..];
        let next = rest.chars().next();
        let special = match c {
            '\\' | '`' | '*' | '[' | ']' | '<' | '~' => true,
            '_' => {
                !(before.is_some_and(char::is_alphanumeric)
                    && next.is_some_and(char::is_alphanumeric))
            }
            '&' => starts_entity(&text[at..]),
            '!' => next.is_none(),
            '|' => place == Place::Cell,
            '#' => place == Place::Heading || (starts_block && at == 0),
            '>' | '-' | '+' | '=' => starts_block && at == 0,
            ':' => starts_block && at == 0 && next.is_some_and(|c| c == ':'),
            '.' | ')' => {
                starts_block
                    && at > 0
                    && text[..at].bytes().all(|b| b.is_ascii_digit())
                    && next.is_none_or(char::is_whitespace)
            }
            _ => false,
        };
        if special {
            out.push('\\');
        }
        out.push(c);
        before = Some(c);
    }
    out
}

/// Writes the last or first character as a reference, which counts as punctuation. Markdown only
/// then accepts `**` or a directive next to it.
fn reference(token: &mut Token, last: bool) {
    let Token::Text(text) = token else { return };
    let found = if last {
        text.char_indices().next_back()
    } else {
        text.char_indices().next()
    };
    if let Some((at, c)) = found.filter(|(_, c)| c.is_alphanumeric() || *c == ':') {
        // An escaped character is already punctuation, except for a colon.
        let start = if c == ':' && text[..at].ends_with('\\') {
            at - 1
        } else {
            at
        };
        text.replace_range(start..at + c.len_utf8(), &format!("&#{};", u32::from(c)));
    }
}

pub fn to_markdown(runs: &[Run], place: Place) -> String {
    let mut tokens: Vec<Token> = Vec::new();
    let mut code = String::new();
    let mut links: Vec<usize> = Vec::new();
    nest(runs, |step| match step {
        Step::Open(mark) => match mark {
            Mark::Link(_) => {
                links.push(tokens.len());
                tokens.push(Token::Other("[".to_string()));
            }
            Mark::Strong => tokens.push(Token::Delimiter("**", true)),
            Mark::Em => tokens.push(Token::Delimiter("*", true)),
            Mark::Del => tokens.push(Token::Delimiter("~~", true)),
            Mark::Code => code.clear(),
            mark => tokens.push(Token::Other(open_tag(mark))),
        },
        Step::Close(mark) => match mark {
            Mark::Link(url) => {
                let start = links.pop().unwrap_or(0);
                let inside: String = tokens[start + 1..].iter().map(Token::text).collect();
                let plain = matches!(&tokens[start + 1..], [Token::Text(_)]);
                // A short form, if the address is also the text.
                let auto = plain
                    && (url.starts_with("https://") || url.starts_with("http://"))
                    && inside == escape(url, place, false)
                    && !url.contains(['<', '>', '|', ' ', '\\', '`'])
                    && !starts_entity_anywhere(url);
                if auto {
                    tokens.truncate(start);
                    tokens.push(Token::Other(format!("<{url}>")));
                } else {
                    tokens.push(Token::Other(format!("]({})", destination(url))));
                }
            }
            Mark::Strong => tokens.push(Token::Delimiter("**", false)),
            Mark::Em => tokens.push(Token::Delimiter("*", false)),
            Mark::Del => tokens.push(Token::Delimiter("~~", false)),
            Mark::Code => {
                if !code.is_empty() {
                    tokens.push(Token::Other(code_span(&code, place)));
                }
            }
            mark => tokens.push(Token::Other(close_tag(mark).to_string())),
        },
        Step::Piece(piece, true) => match piece {
            Piece::Text(text) => code.push_str(text),
            Piece::Break => code.push(' '),
            Piece::Directive(text) | Piece::Markdown(text) => code.push_str(text),
        },
        Step::Piece(piece, false) => match piece {
            Piece::Text(text) => {
                let starts_block = place == Place::Paragraph && tokens.is_empty();
                tokens.push(Token::Text(escape(text, place, starts_block)));
            }
            Piece::Break => tokens.push(Token::Other("<br>".to_string())),
            Piece::Directive(text) | Piece::Markdown(text) => {
                tokens.push(Token::Other(text.clone()));
            }
        },
    });

    for index in 0..tokens.len() {
        match &tokens[index] {
            Token::Delimiter(_, opens) => {
                let opens = *opens;
                let (inside, outside) = if opens {
                    (index + 1, index.checked_sub(1))
                } else {
                    (index.wrapping_sub(1), Some(index + 1))
                };
                let inside = tokens.get(inside).map(Token::text).unwrap_or_default();
                let edge = if opens {
                    inside.chars().next()
                } else {
                    inside.chars().next_back()
                };
                if edge.is_some_and(|c| !c.is_alphanumeric())
                    && let Some(token) = outside.and_then(|at| tokens.get_mut(at))
                {
                    reference(token, opens);
                }
            }
            Token::Other(text) => {
                let directive = text.starts_with(':');
                let braces = directive || text.starts_with("![");
                if directive && index > 0 {
                    reference(&mut tokens[index - 1], true);
                }
                if braces
                    && let Some(Token::Text(next)) = tokens.get_mut(index + 1)
                    && next.starts_with('{')
                {
                    next.insert(0, '\\');
                }
            }
            Token::Text(_) => {}
        }
    }
    tokens.iter().map(Token::text).collect()
}

fn starts_entity_anywhere(text: &str) -> bool {
    text.match_indices('&')
        .any(|(at, _)| starts_entity(&text[at..]))
}

fn open_tag(mark: &Mark) -> String {
    match mark {
        Mark::Link(url) => format!("<a href=\"{}\">", escape_attribute(url)),
        Mark::Style(style) => format!("<span style=\"{}\">", escape_attribute(style)),
        Mark::Underline => "<u>".to_string(),
        Mark::Sub => "<sub>".to_string(),
        Mark::Sup => "<sup>".to_string(),
        Mark::Strong => "<strong>".to_string(),
        Mark::Em => "<em>".to_string(),
        Mark::Del => "<del>".to_string(),
        Mark::Code => "<code>".to_string(),
    }
}

fn close_tag(mark: &Mark) -> &'static str {
    match mark {
        Mark::Link(_) => "</a>",
        Mark::Style(_) => "</span>",
        Mark::Underline => "</u>",
        Mark::Sub => "</sub>",
        Mark::Sup => "</sup>",
        Mark::Strong => "</strong>",
        Mark::Em => "</em>",
        Mark::Del => "</del>",
        Mark::Code => "</code>",
    }
}

pub fn escape_attribute(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// For a cell of a raw table, in which Markdown has no effect.
pub fn to_html(runs: &[Run]) -> Converted<String> {
    let mut out = String::new();
    let mut failed = false;
    nest(runs, |step| match step {
        // Links to files and pages must be Markdown, because only those are found and rewritten.
        Step::Open(Mark::Link(_)) => failed = true,
        Step::Open(mark) => out.push_str(&open_tag(mark)),
        Step::Close(mark) => out.push_str(close_tag(mark)),
        Step::Piece(piece, _) => match piece {
            Piece::Text(text) => {
                let text = escape_attribute(text).replace(":", "&#58;");
                out.push_str(&text);
            }
            Piece::Break => out.push_str("<br>"),
            Piece::Directive(text) => {
                if out.ends_with(|c: char| c.is_alphanumeric()) {
                    let c = out.pop().unwrap_or_default();
                    out.push_str(&format!("&#{};", u32::from(c)));
                }
                out.push_str(text);
            }
            Piece::Markdown(_) => failed = true,
        },
    });
    // Only a colon before a name with `[` starts a directive.
    let mut readable = String::with_capacity(out.len());
    let mut rest = out.as_str();
    while let Some(at) = rest.find("&#58;") {
        readable.push_str(&rest[..at]);
        rest = &rest[at + 5..];
        let name = rest
            .find(|c: char| !c.is_ascii_lowercase() && c != '-')
            .unwrap_or(rest.len());
        let risky = rest[name..].starts_with('[') || rest.starts_with(':');
        readable.push_str(if risky { "&#58;" } else { ":" });
    }
    readable.push_str(rest);
    if failed {
        Err(Unsupported)
    } else {
        Ok(readable)
    }
}

/// The text of a page that the conversion has to keep, without what becomes a directive.
pub fn visible_text(nodes: &[Node], out: &mut String) {
    for node in nodes {
        let element = match node {
            Node::Text { text, .. } => {
                out.push_str(text);
                continue;
            }
            Node::Element(element) => element,
        };
        match element.name.as_str() {
            "ac:parameter" | "ac:adf-attribute" | "ac:adf-fallback" | "ac:adf-mark"
            | "ac:task-id" | "ac:task-uuid" | "ac:task-status" | "colgroup" | "time" => {}
            "ac:emoticon" => out.push_str(&emoji(element)),
            "a" if element.attribute("data-card-appearance").is_some() => {}
            "ac:link" if element.child("ri:user").is_some() => {}
            "ac:link" if element.attribute("ac:card-appearance").is_some() => {}
            "ac:link" => {
                let bodies = ["ac:link-body", "ac:plain-text-link-body"];
                if bodies.iter().any(|name| element.child(name).is_some()) {
                    visible_text(&element.children, out);
                } else {
                    let target = element.elements().find_map(|child| {
                        ["ri:content-title", "ri:filename", "ri:value"]
                            .iter()
                            .find_map(|name| child.attribute(name))
                    });
                    out.push_str(
                        target
                            .or(element.attribute("ac:anchor"))
                            .unwrap_or_default(),
                    );
                }
            }
            _ if element.macro_name() == "view-file" => {
                out.push_str(attachment_name(element).unwrap_or_default());
            }
            _ => visible_text(&element.children, out),
        }
    }
}

pub fn visible_text_of(xml: &str) -> String {
    let mut out = String::new();
    if let Ok(nodes) = parse(xml) {
        visible_text(&nodes, &mut out);
    }
    out
}
