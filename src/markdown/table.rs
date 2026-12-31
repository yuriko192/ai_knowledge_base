//! Reads the tags of raw tables and of the inline formatting tags. A tag of a document never
//! reaches the page: each one is written again from the lists here.

use std::collections::HashMap;

use super::markdown::escape_html;

const MAX_SPAN: u32 = 1000;
const MAX_WIDTH: u32 = 100_000;

#[derive(Debug, Clone)]
pub enum TableToken {
    Open {
        name: &'static str,
        attributes: String,
    },
    /// Not written here, because only the server knows where a link leads.
    Link {
        href: String,
        title: String,
    },
    Close(&'static str),
    /// Already escaped.
    Text(String),
}

/// A part of an HTML block that belongs to a table.
#[derive(Debug, Clone)]
pub(super) enum Piece {
    Tag(TableToken),
    /// Text in which directives still work.
    Text(String),
    /// Shown as it was written.
    Literal(String),
}

struct Tag<'a> {
    name: String,
    closing: bool,
    self_closing: bool,
    attributes: Vec<(String, &'a str)>,
}

enum Part<'a> {
    Tag(Tag<'a>),
    Text,
    Other,
}

fn read_tag(input: &str) -> Option<(Tag<'_>, usize)> {
    let bytes = input.as_bytes();
    let space = |at: &mut usize| {
        while bytes.get(*at).is_some_and(u8::is_ascii_whitespace) {
            *at += 1;
        }
    };
    let mut at = 1;
    let closing = bytes.get(at) == Some(&b'/');
    if closing {
        at += 1;
    }
    let name_start = at;
    if !bytes.get(at).is_some_and(u8::is_ascii_alphabetic) {
        return None;
    }
    while bytes
        .get(at)
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'-')
    {
        at += 1;
    }
    let name = input[name_start..at].to_ascii_lowercase();
    if !matches!(bytes.get(at), Some(b'>' | b'/') | None)
        && !bytes.get(at).is_some_and(u8::is_ascii_whitespace)
    {
        return None;
    }

    let mut attributes = Vec::new();
    let mut self_closing = false;
    loop {
        space(&mut at);
        match bytes.get(at)? {
            b'>' => break,
            b'/' => {
                self_closing = bytes.get(at + 1) == Some(&b'>');
                at += 1;
                continue;
            }
            _ => {}
        }
        let start = at;
        at += 1;
        while bytes
            .get(at)
            .is_some_and(|b| !b.is_ascii_whitespace() && !matches!(b, b'/' | b'>' | b'='))
        {
            at += 1;
        }
        let attribute = input[start..at].to_ascii_lowercase();
        space(&mut at);
        let mut value = "";
        if bytes.get(at) == Some(&b'=') {
            at += 1;
            space(&mut at);
            match bytes.get(at)? {
                quote @ (b'"' | b'\'') => {
                    let start = at + 1;
                    let end = start + input[start..].find(char::from(*quote))?;
                    value = &input[start..end];
                    at = end + 1;
                }
                _ => {
                    let start = at;
                    while bytes
                        .get(at)
                        .is_some_and(|b| !b.is_ascii_whitespace() && *b != b'>')
                    {
                        at += 1;
                    }
                    value = &input[start..at];
                }
            }
        }
        attributes.push((attribute, value));
    }

    let tag = Tag {
        name,
        closing,
        self_closing,
        attributes,
    };
    Some((tag, at + 1))
}

/// Every byte of the input belongs to exactly one part.
fn tokenize(html: &str) -> Vec<(Part<'_>, &str)> {
    let mut parts = Vec::new();
    let mut text_start = 0;
    let mut at = 0;
    while let Some(found) = html[at..].find('<') {
        let start = at + found;
        let rest = &html[start..];
        let read = if rest.starts_with("<!--") {
            // As in browsers, `<!-->` is already a whole comment.
            let length = rest[2..].find("-->").map_or(rest.len(), |end| end + 5);
            Some((Part::Other, length))
        } else {
            read_tag(rest).map(|(tag, length)| (Part::Tag(tag), length))
        };
        let Some((part, length)) = read else {
            at = start + 1;
            continue;
        };
        if text_start < start {
            parts.push((Part::Text, &html[text_start..start]));
        }
        parts.push((part, &html[start..start + length]));
        at = start + length;
        text_start = at;
    }
    if text_start < html.len() {
        parts.push((Part::Text, &html[text_start..]));
    }
    parts
}

fn allowed(name: &str) -> Option<&'static str> {
    const ALLOWED: [&str; 28] = [
        "table",
        "caption",
        "thead",
        "tbody",
        "tfoot",
        "tr",
        "colgroup",
        "col",
        "th",
        "td",
        "p",
        "br",
        "strong",
        "b",
        "em",
        "i",
        "u",
        "s",
        "del",
        "sub",
        "sup",
        "code",
        "pre",
        "ul",
        "li",
        "blockquote",
        "span",
        "ol",
    ];
    if name == "a" {
        return Some("a");
    }
    ALLOWED.into_iter().find(|allowed| *allowed == name)
}

fn is_void(name: &str) -> bool {
    matches!(name, "br" | "col")
}

fn decode_entities(value: &str) -> String {
    const ENTITIES: [(&str, char); 5] = [
        ("&amp;", '&'),
        ("&lt;", '<'),
        ("&gt;", '>'),
        ("&quot;", '"'),
        ("&#39;", '\''),
    ];
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        match ENTITIES.iter().find(|(name, _)| rest.starts_with(name)) {
            Some((name, decoded)) => {
                out.push(*decoded);
                rest = &rest[name.len()..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

pub(crate) fn color(value: &str) -> Option<String> {
    let value = value.trim();
    let hex = value.strip_prefix('#').is_some_and(|h| {
        matches!(h.len(), 3 | 4 | 6 | 8) && h.bytes().all(|b| b.is_ascii_hexdigit())
    });
    let name = !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphabetic());
    let lower = value.to_ascii_lowercase();
    let function = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))
        .and_then(|inner| inner.strip_suffix(')'))
        .is_some_and(|inner| {
            inner
                .bytes()
                .all(|b| b.is_ascii_digit() || b" ,.%/".contains(&b))
        });
    (hex || name || function).then(|| value.to_string())
}

fn length(value: &str) -> Option<String> {
    let value = value.trim().to_ascii_lowercase();
    let number = value
        .strip_suffix("px")
        .or_else(|| value.strip_suffix('%'))?;
    (number.bytes().all(|b| b.is_ascii_digit() || b == b'.') && number.parse::<f32>().is_ok())
        .then(|| value.clone())
}

fn keyword(value: &str, keywords: &[&str]) -> Option<String> {
    let value = value.trim().to_ascii_lowercase();
    keywords.contains(&value.as_str()).then_some(value)
}

/// The declarations of `style` that are kept, in their order.
fn filter_style(style: &str, properties: &[&str]) -> Vec<(&'static str, String)> {
    let mut kept: Vec<(&'static str, String)> = Vec::new();
    for declaration in style.split(';') {
        let Some((property, value)) = declaration.split_once(':') else {
            continue;
        };
        let property = match property.trim().to_ascii_lowercase().as_str() {
            "background-color" | "background" => "background-color",
            "color" => "color",
            "text-align" => "text-align",
            "vertical-align" => "vertical-align",
            "width" => "width",
            _ => continue,
        };
        if !properties.contains(&property) {
            continue;
        }
        let value = match property {
            "text-align" => keyword(
                value,
                &["left", "right", "center", "justify", "start", "end"],
            ),
            "vertical-align" => keyword(value, &["top", "middle", "bottom", "baseline"]),
            "width" => length(value),
            _ => color(value),
        };
        if let Some(value) = value {
            kept.retain(|(name, _)| *name != property);
            kept.push((property, value));
        }
    }
    kept
}

fn style_properties(tag: &str) -> &'static [&'static str] {
    match tag {
        "col" | "th" | "td" => &[
            "background-color",
            "color",
            "text-align",
            "vertical-align",
            "width",
        ],
        "p" => &["text-align"],
        "span" => &["background-color", "color"],
        _ => &[],
    }
}

fn number(value: &str, max: u32) -> Option<u32> {
    value.trim().parse().ok().filter(|n| (1..=max).contains(n))
}

/// The tag written again, with only the attributes that are allowed on it.
fn open_token(name: &'static str, tag: &Tag) -> TableToken {
    // As in browsers, only the first of two equal attributes counts.
    let attribute = |wanted: &str| {
        tag.attributes
            .iter()
            .find(|(name, _)| name == wanted)
            .map(|(_, value)| decode_entities(value))
    };
    if name == "a" {
        return TableToken::Link {
            href: attribute("href").unwrap_or_default(),
            title: attribute("title").unwrap_or_default(),
        };
    }

    let mut out = String::new();
    let mut add = |key: &str, value: &str| {
        out.push_str(&format!(r#" {key}="{}""#, escape_html(value)));
    };
    let mut style = attribute("style").map_or_else(Vec::new, |value| {
        filter_style(&value, style_properties(name))
    });
    let numbers: &[&str] = match name {
        "col" => &["span"],
        "th" | "td" => &["colspan", "rowspan"],
        "ol" => &["start"],
        _ => &[],
    };
    for key in numbers {
        if let Some(value) = attribute(key).and_then(|v| number(&v, MAX_SPAN)) {
            add(key, &value.to_string());
        }
    }
    if matches!(name, "th" | "td") {
        for (key, keywords) in [
            ("scope", &["row", "col", "rowgroup", "colgroup"][..]),
            ("align", &["left", "center", "right", "justify", "char"][..]),
            ("valign", &["top", "middle", "bottom", "baseline"][..]),
        ] {
            if let Some(value) = attribute(key).and_then(|v| keyword(&v, keywords)) {
                add(key, &value);
            }
        }
        let shade = attribute("data-highlight-colour").and_then(|v| color(&v));
        if let Some(shade) = shade
            && !style.iter().any(|(key, _)| *key == "background-color")
        {
            style.push(("background-color", shade));
        }
    }
    if name == "table" {
        if let Some(layout) = attribute("data-layout")
            && !layout.is_empty()
            && layout.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-')
        {
            add("data-layout", &layout);
        }
        if let Some(width) = attribute("data-table-width").and_then(|v| number(&v, MAX_WIDTH)) {
            add("style", &format!("--cfm-width:{width}px"));
        }
    }
    if !style.is_empty() {
        let style: Vec<String> = style
            .iter()
            .map(|(key, value)| format!("{key}:{value}"))
            .collect();
        add("style", &style.join(";"));
    }
    TableToken::Open {
        name,
        attributes: out,
    }
}

/// One of the inline formatting tags that work outside tables, as a whole inline HTML event.
pub(super) struct InlineTag {
    pub name: &'static str,
    pub closing: bool,
    pub token: TableToken,
}

pub(super) fn inline_tag(raw: &str) -> Option<InlineTag> {
    let (tag, read) = read_tag(raw)?;
    if read != raw.len() {
        return None;
    }
    let name = ["u", "sub", "sup", "br", "span"]
        .into_iter()
        .find(|name| *name == tag.name)?;
    if tag.closing {
        return (name != "br").then_some(InlineTag {
            name,
            closing: true,
            token: TableToken::Close(name),
        });
    }
    let token = open_token(name, &tag);
    // A `span` without a color formats nothing, so it is more likely meant as text.
    if name == "span"
        && matches!(&token, TableToken::Open { attributes, .. } if attributes.is_empty())
    {
        return None;
    }
    Some(InlineTag {
        name,
        closing: false,
        token,
    })
}

struct Pending {
    /// The open tags.
    stack: Vec<&'static str>,
    /// The blocks read so far, which only count once the table is closed.
    blocks: Vec<(usize, Vec<Piece>)>,
}

/// Finds complete tables. A blank line ends an HTML block, so a table can span several blocks of
/// the same list item or quote.
#[derive(Default)]
pub(super) struct Tables {
    pending: HashMap<usize, Pending>,
    pub found: HashMap<usize, Vec<Piece>>,
}

fn starts_table(html: &str) -> bool {
    let html = html.trim_start();
    html.get(..6)
        .is_some_and(|start| start.eq_ignore_ascii_case("<table"))
        && html[6..]
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || c == '>' || c == '/')
}

impl Tables {
    pub fn close_scope(&mut self, scope: usize) {
        self.pending.remove(&scope);
    }

    pub fn feed(&mut self, scope: usize, block: usize, html: &str) {
        let mut pending = match self.pending.remove(&scope) {
            Some(pending) => pending,
            None if starts_table(html) => Pending {
                stack: Vec::new(),
                blocks: Vec::new(),
            },
            None => return,
        };
        let mut pieces = Vec::new();
        let mut complete = false;
        let mut offset = 0;

        for (part, raw) in tokenize(html) {
            let start = offset;
            offset += raw.len();
            if pending.stack.is_empty() && complete {
                let opens = matches!(&part, Part::Tag(tag) if tag.name == "table" && !tag.closing);
                if !opens {
                    if raw.trim().is_empty() {
                        pieces.push(Piece::Text(raw.to_string()));
                        continue;
                    }
                    pieces.push(Piece::Literal(html[start..].to_string()));
                    break;
                }
            }
            let tag = match part {
                Part::Tag(tag) => tag,
                Part::Text => {
                    pieces.push(Piece::Text(raw.to_string()));
                    continue;
                }
                Part::Other => {
                    pieces.push(Piece::Literal(raw.to_string()));
                    continue;
                }
            };
            let Some(name) = allowed(&tag.name) else {
                pieces.push(Piece::Literal(raw.to_string()));
                continue;
            };
            if !tag.closing {
                pieces.push(Piece::Tag(open_token(name, &tag)));
                if !is_void(name) {
                    if tag.self_closing {
                        pieces.push(Piece::Tag(TableToken::Close(name)));
                    } else {
                        pending.stack.push(name);
                    }
                }
            } else if pending.stack.last() == Some(&name) {
                pending.stack.pop();
                pieces.push(Piece::Tag(TableToken::Close(name)));
                if pending.stack.is_empty() {
                    self.found.extend(pending.blocks.drain(..));
                    complete = true;
                    // Kept if another table starts in this block and is never closed.
                    let mut closed = pieces.clone();
                    closed.push(Piece::Literal(html[offset..].to_string()));
                    self.found.insert(block, closed);
                }
            } else if pending.stack.contains(&name) {
                return;
            } else {
                pieces.push(Piece::Literal(raw.to_string()));
            }
        }

        if pending.stack.is_empty() {
            self.found.insert(block, pieces);
        } else {
            pending.blocks.push((block, pieces));
            self.pending.insert(scope, pending);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{color, length};
    use crate::markdown::render_html;

    fn html(markdown: &str) -> String {
        render_html(markdown).html
    }

    fn cell(content: &str) -> String {
        let html = html(&format!("<table><tr><td>{content}</td></tr></table>"));
        html.strip_prefix("<div class=\"cfm-table\"><table><tr><td>")
            .and_then(|rest| rest.strip_suffix("</td></tr></table></div>"))
            .unwrap_or_else(|| panic!("{html}"))
            .to_string()
    }

    #[test]
    fn a_table_with_merged_and_shaded_cells_and_markdown_renders() {
        let html = html(
            "<table>\n<tr><th colspan=\"2\">Release</th></tr>\n<tr>\n<td data-highlight-colour=\"#e3fcef\">Backend :status[DONE]{color=green}</td>\n<td>\n\n- a `b`\n\n:::info\nin\n:::\n\n</td>\n</tr>\n</table>\n\nafter",
        );
        for part in [
            "<th colspan=\"2\">Release</th>",
            "<td style=\"background-color:#e3fcef\">Backend <span class=\"cfm-status cfm-status-green\">DONE</span></td>",
            "<li>a <code>b</code></li>",
            "cfm-panel-info",
            "</table></div>",
            "<p>after</p>",
        ] {
            assert!(html.contains(part), "{part}: {html}");
        }
        assert!(!html.contains("visible-raw-html"), "{html}");
    }

    #[test]
    fn an_incomplete_table_is_shown_as_text() {
        for table in [
            "<table><tr><td>x</tr></table>",
            "<table><tr><td>x</td></tr>",
            "<div><table><tr><td>x</td></tr></table></div>",
            "<tablex>\n<tr><td>x</td></tr>\n</tablex>",
        ] {
            let html = html(&format!("{table}\n\nafter **b**"));
            assert!(html.starts_with("<p class=\"visible-raw-html\">"), "{html}");
            assert!(!html.contains("<td>"), "{html}");
            assert!(
                html.ends_with("<p>after <strong>b</strong></p>\n"),
                "{html}"
            );
        }
    }

    #[test]
    fn a_table_can_be_inside_a_cell() {
        assert_eq!(
            cell("<table><tr><td>x</td></tr></table>"),
            "<div class=\"cfm-table\"><table><tr><td>x</td></tr></table></div>"
        );
    }

    #[test]
    fn a_container_cannot_cross_the_edge_of_a_cell() {
        let html = html("<table><tr><td>\n\n:::info\n\n</td></tr></table>\n\n:::");
        assert!(!html.contains("cfm-panel"), "{html}");
        assert!(html.contains("<p>:::info</p>") && html.contains("<p>:::</p>"));
    }

    #[test]
    fn other_tags_and_comments_in_a_table_are_shown_as_text() {
        for (tag, shown) in [
            ("</div></article>", "&lt;/div&gt;&lt;/article&gt;"),
            ("<style>x</style>", "&lt;style&gt;x&lt;/style&gt;"),
            (
                "<iframe src=x></iframe>",
                "&lt;iframe src=x&gt;&lt;/iframe&gt;",
            ),
            ("<!-- c -->", "&lt;!-- c --&gt;"),
            ("a < b &nbsp; c", "a &lt; b &nbsp; c"),
        ] {
            assert_eq!(cell(tag), shown);
        }
    }

    #[test]
    fn unsafe_attributes_have_no_effect() {
        for (written, shown, warns) in [
            (
                "<p onclick=\"x()\" class=\"a\" id=\"b\">t</p>",
                "<p>t</p>",
                true,
            ),
            (
                "<a href=\"javascript:x\">t</a>",
                "<a href=\"#blocked-unsafe-url\">t</a>",
                true,
            ),
            (
                "<a href=\"java&#115;cript:x\">t</a>",
                "<a href=\"java&amp;#115;cript:x\">t</a>",
                false,
            ),
            (
                "<span style=\"background:url(x);color:red;position:fixed\">t</span>",
                "<span style=\"color:red\">t</span>",
                false,
            ),
            (
                "<a href=\"&quot;&gt;<x>\">t</a>",
                "<a href=\"&quot;&gt;&lt;x&gt;\">t</a>",
                false,
            ),
        ] {
            assert_eq!(cell(written), shown);
            let table = format!("<table><tr><td>{written}</td></tr></table>");
            assert_eq!(!render_html(&table).warnings.is_empty(), warns, "{written}");
        }
    }

    #[test]
    fn only_listed_attributes_with_valid_values_are_kept() {
        let html = html(
            "<table data-table-width=\"900\" data-layout=\"align-start\" border=\"1\"><colgroup><col span=\"2\" style=\"width: 50%\"></colgroup><tr><td rowspan=\"2\" colspan=\"1001\" align=\"CENTER\" valign=\"x\" scope=\"row\" data-highlight-colour=\"red\" style=\"background: #fff; width: 10em\">x</td></tr></table>",
        );
        assert_eq!(
            html,
            "<div class=\"cfm-table cfm-sized\" data-layout=\"align-start\" style=\"--cfm-width:900px\"><table>\
             <colgroup><col span=\"2\" style=\"width:50%\"></colgroup><tr>\
             <td rowspan=\"2\" scope=\"row\" align=\"center\" style=\"background-color:#fff\">x</td></tr></table></div>"
        );
    }

    #[test]
    fn colors_and_lengths_are_checked() {
        for valid in [
            "#fff",
            "#DEEBFF80",
            "red",
            "rgb(1, 2, 3)",
            "RGBA(1 2 3 / 50%)",
        ] {
            assert_eq!(color(valid).as_deref(), Some(valid));
        }
        for invalid in [
            "",
            "#ff",
            "#ggg",
            "url(x)",
            "red;top:0",
            "rgb(var(--x))",
            "rgb(1",
        ] {
            assert_eq!(color(invalid), None, "{invalid}");
        }
        assert_eq!(length(" 12.5PX ").as_deref(), Some("12.5px"));
        for invalid in ["12", "1em", "-1px", "px", "calc(1px)"] {
            assert_eq!(length(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn formatting_tags_work_in_pairs_outside_tables() {
        assert_eq!(
            html("<u>a</u> <sub>b</sub> <sup>c</sup> d<br/>e <span style=\"color: red\">f</span>"),
            "<p><u>a</u> <sub>b</sub> <sup>c</sup> d<br>e <span style=\"color:red\">f</span></p>\n"
        );
        for (written, shown) in [
            ("<u>a", "&lt;u&gt;a"),
            ("a</u>", "a&lt;/u&gt;"),
            ("<span>a</span>", "&lt;span&gt;a&lt;/span&gt;"),
            ("<b>a</b>", "&lt;b&gt;a&lt;/b&gt;"),
            ("<u>**a</u>**", "&lt;u&gt;<strong>a&lt;/u&gt;</strong>"),
            ("<u>a\n\nb</u>", "&lt;u&gt;a</p>\n<p>b&lt;/u&gt;"),
        ] {
            assert_eq!(html(written), format!("<p>{shown}</p>\n"));
        }
    }
}
