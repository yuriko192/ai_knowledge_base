//! Reads Confluence storage XHTML into a tree. Every node knows its bytes in the source, because
//! unchanged parts of a page are published from there.

use std::ops::Range;

use quick_xml::{Reader, escape::resolve_html5_entity, events::Event};

use crate::error::{EngineError, Result};

const MAX_DEPTH: usize = 200;

#[derive(Debug, Clone)]
pub struct Element {
    pub name: String,
    pub attributes: Vec<(String, String)>,
    pub children: Vec<Node>,
    pub range: Range<usize>,
    /// Between the tags. Empty for `<p />`.
    pub inner: Range<usize>,
}

#[derive(Debug, Clone)]
pub enum Node {
    Element(Element),
    Text { text: String, range: Range<usize> },
}

impl Node {
    pub fn range(&self) -> Range<usize> {
        match self {
            Self::Element(element) => element.range.clone(),
            Self::Text { range, .. } => range.clone(),
        }
    }

    pub fn element(&self) -> Option<&Element> {
        match self {
            Self::Element(element) => Some(element),
            Self::Text { .. } => None,
        }
    }

    pub fn is_blank(&self) -> bool {
        matches!(self, Self::Text { text, .. } if text.chars().all(|c| c.is_ascii_whitespace()))
    }
}

impl Element {
    pub fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(Node::element)
    }

    pub fn child(&self, name: &str) -> Option<&Element> {
        self.elements().find(|child| child.name == name)
    }

    /// The name of a macro, or an empty text.
    pub fn macro_name(&self) -> &str {
        if self.name == "ac:structured-macro" {
            self.attribute("ac:name").unwrap_or_default()
        } else {
            ""
        }
    }

    pub fn parameters(&self) -> impl Iterator<Item = (&str, &Element)> {
        self.elements()
            .filter(|child| child.name == "ac:parameter")
            .map(|child| (child.attribute("ac:name").unwrap_or_default(), child))
    }

    pub fn parameter(&self, name: &str) -> Option<String> {
        self.parameters()
            .find(|(key, _)| *key == name)
            .map(|(_, child)| child.text())
    }

    /// The value of an `ac:adf-attribute`.
    pub fn adf_attribute(&self, key: &str) -> Option<String> {
        self.elements()
            .find(|child| child.name == "ac:adf-attribute" && child.attribute("key") == Some(key))
            .map(Element::text)
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        collect_text(&self.children, &mut out);
        out
    }

    /// Every element inside this one, outermost first.
    pub fn descendants(&self) -> Vec<&Element> {
        descendants(&self.children)
    }
}

fn collect_text(nodes: &[Node], out: &mut String) {
    for node in nodes {
        match node {
            Node::Text { text, .. } => out.push_str(text),
            Node::Element(element) => collect_text(&element.children, out),
        }
    }
}

pub fn descendants(nodes: &[Node]) -> Vec<&Element> {
    let mut out = Vec::new();
    let mut stack: Vec<&Element> = nodes.iter().rev().filter_map(Node::element).collect();
    while let Some(element) = stack.pop() {
        out.push(element);
        stack.extend(element.children.iter().rev().filter_map(Node::element));
    }
    out
}

fn invalid(reason: impl std::fmt::Display) -> EngineError {
    EngineError::ConfluenceRejected(format!("the content of the page cannot be read: {reason}"))
}

fn entity(name: &str) -> Result<String> {
    let number = name.strip_prefix('#').map(|number| {
        match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => number.parse(),
        }
        .ok()
        .and_then(char::from_u32)
    });
    match number {
        Some(c) => c.map(String::from),
        None => resolve_html5_entity(name).map(str::to_string),
    }
    .ok_or_else(|| invalid(format!("unknown entity '&{name};'")))
}

/// Resolves the entities of an attribute value.
pub fn unescape(raw: &str) -> Result<String> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let end = after.find(';').ok_or_else(|| invalid("an open entity"))?;
        out.push_str(&entity(&after[..end])?);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn push_text(nodes: &mut Vec<Node>, more: &str, range: Range<usize>) {
    if let Some(Node::Text {
        text,
        range: before,
    }) = nodes.last_mut()
    {
        text.push_str(more);
        before.end = range.end;
    } else if !more.is_empty() || !range.is_empty() {
        nodes.push(Node::Text {
            text: more.to_string(),
            range,
        });
    }
}

pub fn parse(xhtml: &str) -> Result<Vec<Node>> {
    let mut reader = Reader::from_str(xhtml);
    reader.config_mut().check_end_names = true;
    let mut open: Vec<Element> = Vec::new();
    let mut top: Vec<Node> = Vec::new();
    loop {
        let start = reader.buffer_position() as usize;
        let event = reader.read_event().map_err(invalid)?;
        let range = start..reader.buffer_position() as usize;
        let siblings = match open.last_mut() {
            Some(parent) => &mut parent.children,
            None => &mut top,
        };
        match event {
            Event::Start(tag) | Event::Empty(tag) => {
                let empty = xhtml[range.clone()].ends_with("/>");
                let name = tag.name().as_ref().to_string();
                let mut attributes = Vec::new();
                for attribute in tag.attributes() {
                    let attribute = attribute.map_err(invalid)?;
                    attributes.push((
                        attribute.key.as_ref().to_string(),
                        unescape(&attribute.value)?,
                    ));
                }
                let element = Element {
                    name,
                    attributes,
                    children: Vec::new(),
                    inner: range.end..range.end,
                    range,
                };
                if empty {
                    siblings.push(Node::Element(element));
                } else if open.len() == MAX_DEPTH {
                    return Err(invalid("it is nested too deeply"));
                } else {
                    open.push(element);
                }
            }
            Event::End(_) => {
                let mut element = open.pop().ok_or_else(|| invalid("a tag is not open"))?;
                element.inner.end = range.start;
                element.range.end = range.end;
                match open.last_mut() {
                    Some(parent) => parent.children.push(Node::Element(element)),
                    None => top.push(Node::Element(element)),
                }
            }
            Event::Text(_) | Event::CData(_) => {
                let raw = &xhtml[range.clone()];
                let text = raw
                    .strip_prefix("<![CDATA[")
                    .and_then(|raw| raw.strip_suffix("]]>"))
                    .unwrap_or(raw);
                push_text(siblings, text, range);
            }
            Event::GeneralRef(_) => {
                let raw = &xhtml[range.clone()];
                let name = raw.trim_start_matches('&').trim_end_matches(';');
                push_text(siblings, &entity(name)?, range);
            }
            Event::Comment(_) => push_text(siblings, "", range),
            Event::DocType(_) | Event::Decl(_) | Event::PI(_) => {
                return Err(invalid("it contains a declaration"));
            }
            Event::Eof => break,
        }
    }
    if !open.is_empty() {
        return Err(invalid("a tag is not closed"));
    }
    Ok(top)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_node_knows_its_bytes() {
        let xhtml = "<p a=\"1 &amp; 2\">é &nbsp;<b>x</b></p>tail<br/>";
        let nodes = parse(xhtml).unwrap();
        assert_eq!(nodes.len(), 3);
        let p = nodes[0].element().unwrap();
        assert_eq!(p.attribute("a"), Some("1 & 2"));
        assert_eq!(&xhtml[p.inner.clone()], "é &nbsp;<b>x</b>");
        assert_eq!(
            &xhtml[p.range.clone()],
            &xhtml[..xhtml.find("tail").unwrap()]
        );
        assert_eq!(p.text(), "é \u{a0}x");
        assert_eq!(&xhtml[nodes[1].range()], "tail");
        assert_eq!(&xhtml[nodes[2].range()], "<br/>");
    }

    #[test]
    fn prefixes_entities_and_cdata_are_read() {
        let nodes =
            parse("<ac:x>&eacute;&#65;&#x42;<![CDATA[<a> &amp;]]><!-- no --></ac:x>").unwrap();
        assert_eq!(nodes[0].element().unwrap().text(), "éAB<a> &amp;");
        assert_eq!(unescape("a &lt;b&gt; &quot;").unwrap(), "a <b> \"");
    }

    #[test]
    fn unreadable_xhtml_is_an_error() {
        for xhtml in [
            "<p>",
            "</p>",
            "<p></b>",
            "<!DOCTYPE x [<!ENTITY a \"b\">]><p />",
            "<?xml version=\"1.0\"?><p />",
            "<p>&nosuch;</p>",
            "<p a=\"&nosuch;\" />",
        ] {
            assert!(parse(xhtml).is_err(), "{xhtml}");
        }
        let nested = |depth: usize| format!("{}{}", "<b>".repeat(depth), "</b>".repeat(depth));
        assert!(parse(&nested(MAX_DEPTH)).is_ok());
        assert!(parse(&nested(MAX_DEPTH + 1)).is_err());
    }
}
