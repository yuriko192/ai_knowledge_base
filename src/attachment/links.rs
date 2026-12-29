//! Finds and rewrites the links of a document that point into `_assets/`.

use std::{collections::BTreeMap, ops::Range};

use pulldown_cmark::{Event, Options, Parser, Tag};

use crate::{
    document::split_frontmatter, markdown::resolve_relative_link, path::RESERVED_ASSETS_DIR,
};

/// One destination in the text that points to an attachment.
struct AssetLink<'a> {
    /// The bytes of the destination, without `<` and `>`.
    span: Range<usize>,
    /// Relative to the project.
    target: String,
    suffix: &'a str,
    angled: bool,
}

/// The destination that starts at or after `from`.
fn destination(text: &str, from: usize, end: usize) -> Option<(Range<usize>, bool)> {
    let rest = text.get(from..end)?;
    let start = from + (rest.len() - rest.trim_start().len());
    let rest = text.get(start..end)?;
    if let Some(inner) = rest.strip_prefix('<') {
        let len = inner.find('>')?;
        return Some((start + 1..start + 1 + len, true));
    }
    let mut depth = 0usize;
    let mut len = rest.len();
    let mut escaped = false;
    for (index, c) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            c if c == ')' || c.is_whitespace() => {
                len = index;
                break;
            }
            _ => {}
        }
    }
    (len > 0).then_some((start..start + len, false))
}

/// The end of the text of a link or image that starts at `from`, which is where its `(` is. A
/// caption can contain a link too, so the last `](` is not always the right one.
fn end_of_text(text: &str, from: usize, end: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut chars = text[from..end].char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '[' => depth += 1,
            ']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    let after = from + at + 1;
                    return text[after..end].starts_with('(').then_some(after);
                }
            }
            _ => {}
        }
    }
    None
}

/// Where the links and images of a document lead, in their order, and whether each destination is
/// in `<` and `>`.
pub(crate) fn destinations(content: &str) -> Vec<(Range<usize>, bool)> {
    let (_, body) = split_frontmatter(content);
    let offset = content.len() - body.len();
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    options.insert(Options::ENABLE_FOOTNOTES);
    let parser = Parser::new_ext(body, options);

    let mut spans = Vec::new();
    for (_, definition) in parser.reference_definitions().iter() {
        let range = definition.span.clone();
        if let Some(at) = body[range.clone()].find("]:") {
            spans.extend(destination(body, range.start + at + 2, range.end));
        }
    }
    for (event, range) in parser.into_offset_iter() {
        if let Event::Start(Tag::Link { .. } | Tag::Image { .. }) = event
            && body[range.clone()].ends_with(')')
            // Brackets in code are not paired, and a linked image holds the `](` of the image
            // before its own.
            && let Some(at) = end_of_text(body, range.start, range.end)
                .or_else(|| Some(range.start + body[range.clone()].rfind("](")? + 1))
        {
            spans.extend(destination(body, at + 1, range.end));
        }
    }
    spans.sort_by_key(|(span, _)| span.start);
    spans.dedup_by_key(|(span, _)| span.start);
    spans
        .into_iter()
        .map(|(span, angled)| (span.start + offset..span.end + offset, angled))
        .collect()
}

fn asset_links<'a>(content: &'a str, doc_rel_path: &str) -> Vec<AssetLink<'a>> {
    destinations(content)
        .into_iter()
        .filter_map(|(span, angled)| {
            let (target, suffix) = resolve_relative_link(doc_rel_path, &content[span.clone()])?;
            target
                .strip_prefix(RESERVED_ASSETS_DIR)
                .is_some_and(|rest| rest.starts_with('/'))
                .then_some(AssetLink {
                    span,
                    target,
                    suffix,
                    angled,
                })
        })
        .collect()
}

/// The attachments that a document links to, as paths relative to the project.
pub fn linked_assets(content: &str, doc_rel_path: &str) -> Vec<String> {
    let mut out: Vec<String> = asset_links(content, doc_rel_path)
        .into_iter()
        .map(|link| link.target)
        .collect();
    out.sort();
    out.dedup();
    out
}

pub(crate) fn encode(path: &str) -> String {
    path.chars()
        .map(|c| match c {
            ' ' => "%20".to_string(),
            '(' => "%28".to_string(),
            ')' => "%29".to_string(),
            '<' => "%3C".to_string(),
            '>' => "%3E".to_string(),
            '%' => "%25".to_string(),
            '#' => "%23".to_string(),
            '?' => "%3F".to_string(),
            c => c.to_string(),
        })
        .collect()
}

/// The link from a document to a file in `_assets/`.
pub fn link_to(doc_rel_path: &str, asset_rel_path: &str) -> String {
    let depth = doc_rel_path.matches('/').count();
    let prefix = if depth == 0 {
        "./".to_string()
    } else {
        "../".repeat(depth)
    };
    format!("{prefix}{}", encode(asset_rel_path))
}

/// Adjusts the attachment links for a document that moves. `renamed` maps attachments that get
/// a new path. Every other byte stays as it is.
pub fn rewrite(
    content: &str,
    old_doc: &str,
    new_doc: &str,
    renamed: &BTreeMap<String, String>,
) -> String {
    let same_level = old_doc.matches('/').count() == new_doc.matches('/').count();
    if same_level && renamed.is_empty() {
        return content.to_string();
    }
    let mut out = content.to_string();
    for link in asset_links(content, old_doc).into_iter().rev() {
        if same_level && !renamed.contains_key(&link.target) {
            continue;
        }
        let target = renamed.get(&link.target).unwrap_or(&link.target);
        let mut replacement = link_to(new_doc, target);
        if link.angled {
            replacement = replacement.replace("%20", " ");
        }
        replacement.push_str(link.suffix);
        out.replace_range(link.span, &replacement);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY_KIND: &str = "---\nimage: ./_assets/front.png\n---\n\
        ![a](./_assets/a.png \"Title\") and [![b](_assets/b.png)](./_assets/b-large.png#top)\n\n\
        [c](<./_assets/with space.pdf>) [d][ref] [doc](./other.md) [web](https://x.y/_assets/w.png)\n\n\
        `![code](./_assets/code.png)`\n\n\
        ```\n![block](./_assets/block.png)\n```\n\n\
        [ref]: ./_assets/ref.zip?x=1\n";

    #[test]
    fn links_are_found_in_every_form_but_not_in_code() {
        assert_eq!(
            linked_assets(EVERY_KIND, "a.md"),
            [
                "_assets/a.png",
                "_assets/b-large.png",
                "_assets/b.png",
                "_assets/ref.zip",
                "_assets/with space.pdf",
            ]
        );
    }

    #[test]
    fn links_are_resolved_from_the_folder_of_the_document() {
        for (doc, link, found) in [
            ("a/b/x.md", "../../_assets/i.png", true),
            ("a/b/x.md", "./_assets/i.png", false),
            ("a/b/x.md", "../../../_assets/i.png", false),
            ("x.md", "/_assets/i.png", false),
            ("x.md", "_assets", false),
            ("x.md", "_assetsx/i.png", false),
            ("x.md", "_assets/%69.png", true),
        ] {
            let links = linked_assets(&format!("![i]({link})"), doc);
            let expected: &[&str] = if found { &["_assets/i.png"] } else { &[] };
            assert_eq!(links, expected, "{doc} {link}");
        }
    }

    #[test]
    fn a_move_to_another_level_changes_only_the_destinations() {
        let moved = rewrite(EVERY_KIND, "a.md", "x/y/a.md", &BTreeMap::new());
        let expected = EVERY_KIND
            .replace("(./_assets/a.png", "(../../_assets/a.png")
            .replace("(_assets/b.png", "(../../_assets/b.png")
            .replace("(./_assets/b-large", "(../../_assets/b-large")
            .replace("<./_assets/with", "<../../_assets/with")
            .replace("]: ./_assets", "]: ../../_assets");
        assert_eq!(moved, expected);
        assert_eq!(
            linked_assets(&moved, "x/y/a.md"),
            linked_assets(EVERY_KIND, "a.md")
        );
        // The same level needs no change at all.
        assert_eq!(
            rewrite(EVERY_KIND, "a.md", "b.md", &BTreeMap::new()),
            EVERY_KIND
        );
    }

    #[test]
    fn a_renamed_file_changes_only_its_own_links() {
        let renamed =
            BTreeMap::from([("_assets/a.png".to_string(), "_assets/n (1).png".to_string())]);
        let text = "![a](./_assets/a.png) ![b](_assets/b.png)";
        let out = rewrite(text, "a.md", "b.md", &renamed);
        assert_eq!(out, "![a](./_assets/n%20%281%29.png) ![b](_assets/b.png)");
        assert_eq!(
            linked_assets(&out, "b.md"),
            ["_assets/b.png", "_assets/n (1).png"]
        );
    }

    #[test]
    fn a_new_link_depends_on_the_level_of_the_document() {
        assert_eq!(link_to("a.md", "_assets/a/x.png"), "./_assets/a/x.png");
        assert_eq!(
            link_to("a/b/c.md", "_assets/a/x.png"),
            "../../_assets/a/x.png"
        );
    }

    #[test]
    fn the_link_in_a_caption_is_not_the_address_of_the_image() {
        let text = "---\na: [x](front)\n---\n![a](one.png \"see [b](two)\") [c](<three four>)";
        let found: Vec<(&str, bool)> = destinations(text)
            .into_iter()
            .map(|(range, angled)| (&text[range], angled))
            .collect();
        assert_eq!(found, [("one.png", false), ("three four", true)]);
    }
}
