//! Splits a document into the sections that are searched.

use crate::{
    document::split_frontmatter,
    markdown::{Heading, block_starts, headings},
};

/// About 600 tokens.
const MAX_CHARS: usize = 2000;

#[derive(Debug, Clone)]
pub struct Chunk {
    pub heading_path: String,
    pub heading_id: Option<String>,
    pub content: String,
    /// Counted from the first line of the file.
    pub start_line: i64,
    pub end_line: i64,
}

/// A heading, also one without a section of its own.
#[derive(Debug, Clone)]
pub struct Anchor {
    pub line: i64,
    pub heading_path: String,
    pub heading_id: String,
}

struct Lines {
    first: i64,
    breaks: Vec<usize>,
}

impl Lines {
    fn of(&self, offset: usize) -> i64 {
        self.first + self.breaks.partition_point(|&at| at < offset) as i64
    }
}

fn line_start(text: &str, offset: usize) -> usize {
    text[..offset].rfind('\n').map_or(0, |at| at + 1)
}

fn fits(text: &str) -> bool {
    text.len() <= MAX_CHARS || text.chars().count() <= MAX_CHARS
}

/// Splits `start..end` between blocks, then between lines, and inside a line only if it has to.
fn parts(body: &str, start: usize, end: usize, blocks: &[usize]) -> Vec<(usize, usize)> {
    let mut bounds = vec![start];
    bounds.extend(
        blocks
            .iter()
            .map(|&at| line_start(body, at))
            .filter(|&at| at > start && at < end),
    );
    bounds.push(end);
    bounds.dedup();

    let mut units = Vec::new();
    for pair in bounds.windows(2) {
        let (from, to) = (pair[0], pair[1]);
        if fits(&body[from..to]) {
            units.push((from, to));
            continue;
        }
        let mut at = from;
        for line in body[from..to].split_inclusive('\n') {
            if fits(line) {
                units.push((at, at + line.len()));
            } else {
                let mut piece = at;
                for (count, (offset, _)) in line.char_indices().enumerate() {
                    if count > 0 && count % MAX_CHARS == 0 {
                        units.push((piece, at + offset));
                        piece = at + offset;
                    }
                }
                units.push((piece, at + line.len()));
            }
            at += line.len();
        }
    }

    let mut joined: Vec<(usize, usize, usize)> = Vec::new();
    for (from, to) in units {
        let chars = body[from..to].chars().count();
        match joined.last_mut() {
            Some(last) if last.2 + chars <= MAX_CHARS => {
                last.1 = to;
                last.2 += chars;
            }
            _ => joined.push((from, to, chars)),
        }
    }

    joined
        .into_iter()
        .filter_map(|(from, to, _)| {
            let text = &body[from..to];
            let trimmed = text.trim_end();
            let blank = text.len() - text.trim_start().len();
            // Keeps the indentation of the first line.
            let skip = text[..blank].rfind('\n').map_or(0, |at| at + 1);
            (skip < trimmed.len()).then(|| (from + skip, from + trimmed.len()))
        })
        .collect()
}

/// The text after the frontmatter, and the lines of its offsets.
fn body_lines(raw: &str) -> (&str, Lines) {
    let (_, body) = split_frontmatter(raw);
    let skipped = raw.len() - body.len();
    let lines = Lines {
        first: raw[..skipped].matches('\n').count() as i64 + 1,
        breaks: body.match_indices('\n').map(|(at, _)| at).collect(),
    };
    (body, lines)
}

fn heading_paths(headings: &[Heading]) -> Vec<String> {
    let mut above: Vec<(u8, &str)> = Vec::new();
    headings
        .iter()
        .map(|heading| {
            above.retain(|(level, _)| *level < heading.level);
            above.push((heading.level, heading.title.trim()));
            above
                .iter()
                .map(|(_, title)| *title)
                .filter(|title| !title.is_empty())
                .collect::<Vec<_>>()
                .join(" > ")
        })
        .collect()
}

pub fn anchors(raw: &str) -> Vec<Anchor> {
    let (body, lines) = body_lines(raw);
    let headings = headings(body);
    let paths = heading_paths(&headings);
    headings
        .into_iter()
        .zip(paths)
        .map(|(heading, heading_path)| Anchor {
            line: lines.of(heading.start),
            heading_path,
            heading_id: heading.id,
        })
        .collect()
}

/// A heading with everything below it, including lower headings.
#[derive(Debug, Clone)]
pub struct Section {
    pub level: u8,
    pub title: String,
    /// Counted from the first line of the file.
    pub start_line: i64,
    pub end_line: i64,
    pub bytes: usize,
}

pub fn outline(raw: &str) -> Vec<Section> {
    let (body, lines) = body_lines(raw);
    let headings = headings(body);
    headings
        .iter()
        .enumerate()
        .map(|(index, heading)| {
            let start = line_start(body, heading.start);
            let end = headings[index + 1..]
                .iter()
                .find(|next| next.level <= heading.level)
                .map_or(body.len(), |next| line_start(body, next.start));
            let bytes = body[start..end.max(start)].trim_end().len();
            Section {
                level: heading.level,
                title: heading.title.clone(),
                start_line: lines.of(start),
                end_line: lines.of(start + bytes),
                bytes,
            }
        })
        .collect()
}

pub fn split(raw: &str) -> Vec<Chunk> {
    let (body, lines) = body_lines(raw);
    let headings = headings(body);
    let blocks = block_starts(body);
    let chunk = |path: &str, id: Option<&str>, from: usize, to: usize, start_line: i64| Chunk {
        heading_path: path.to_string(),
        heading_id: id.map(str::to_string),
        content: body[from..to].to_string(),
        start_line,
        end_line: lines.of(to).max(start_line),
    };

    let mut chunks = Vec::new();
    let preamble_end = headings
        .first()
        .map_or(body.len(), |h| line_start(body, h.start));
    for (from, to) in parts(body, 0, preamble_end, &blocks) {
        chunks.push(chunk("", None, from, to, lines.of(from)));
    }

    let paths = heading_paths(&headings);
    for (index, (heading, path)) in headings.iter().zip(paths).enumerate() {
        let next = headings.get(index + 1);
        let end = next.map_or(body.len(), |h| line_start(body, h.start));
        let from = heading.end.min(end);
        let heading_line = lines.of(heading.start);
        let parts = parts(body, from, end, &blocks);
        if parts.is_empty() {
            // Its text is already in the path of the lower heading.
            if next.is_none_or(|h| h.level <= heading.level) {
                let last = body[..from].trim_end().len().max(heading.start);
                let mut empty = chunk(&path, Some(&heading.id), from, from, heading_line);
                empty.end_line = lines.of(last).max(heading_line);
                chunks.push(empty);
            }
            continue;
        }
        for (part, (from, to)) in parts.into_iter().enumerate() {
            let start_line = if part == 0 {
                heading_line
            } else {
                lines.of(from)
            };
            chunks.push(chunk(&path, Some(&heading.id), from, to, start_line));
        }
    }

    if chunks.is_empty() {
        chunks.push(chunk("", None, 0, 0, lines.of(0)));
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::render_html;

    /// The path, content, first line and last line of each section.
    fn sections(raw: &str) -> Vec<(String, String, i64, i64)> {
        split(raw)
            .into_iter()
            .map(|c| (c.heading_path, c.content, c.start_line, c.end_line))
            .collect()
    }

    fn section(path: &str, content: &str, start: i64, end: i64) -> (String, String, i64, i64) {
        (path.to_string(), content.to_string(), start, end)
    }

    #[test]
    fn sections_follow_the_headings_and_count_lines_from_the_start_of_the_file() {
        let raw = "---\ntitle: T\n---\nintro\n\n# One\n\ntext one\n\n## Sub\n\n  indented\nmore\n\n# Two\n\ntext two\n";
        let expected = [
            section("", "intro", 4, 4),
            section("One", "text one", 6, 8),
            section("One > Sub", "  indented\nmore", 10, 13),
            section("Two", "text two", 15, 17),
        ];
        assert_eq!(sections(raw), expected);

        let windows = split(&raw.replace('\n', "\r\n"));
        let lines: Vec<_> = windows.iter().map(|c| (c.start_line, c.end_line)).collect();
        assert_eq!(lines, [(4, 4), (6, 8), (10, 13), (15, 17)]);
    }

    #[test]
    fn only_headings_without_a_lower_one_get_an_empty_section() {
        let raw = "# A\n## B\n```\n# no heading\n```\n# C\n";
        let expected = [
            section("A > B", "```\n# no heading\n```", 2, 5),
            section("C", "", 6, 6),
        ];
        assert_eq!(sections(raw), expected);
        assert_eq!(
            sections("Title\n=====\n\nbody\n"),
            [section("Title", "body", 1, 4)]
        );
    }

    #[test]
    fn a_document_without_text_has_one_empty_section() {
        assert_eq!(sections(""), [section("", "", 1, 1)]);
        assert_eq!(sections("---\ntitle: T\n---\n"), [section("", "", 4, 4)]);
    }

    #[test]
    fn anchors_are_the_ones_of_the_rendered_page() {
        let raw = "---\ntitle: T\n---\n# Same\n\na\n\n# Same\n\nb\n\n## With `code` & <b>html</b>\n\nc\n\n### [Link](a.md) *it*\n\nd\n\n##\n\ne\n";
        let ids: Vec<String> = split(raw)
            .into_iter()
            .filter_map(|c| c.heading_id)
            .collect();
        let toc: Vec<String> = render_html(raw).toc.into_iter().map(|e| e.id).collect();
        assert_eq!(ids, toc);
        assert_eq!(ids[..2], ["h-same", "h-same-1"]);
    }

    #[test]
    fn directives_keep_the_anchors_the_text_and_the_line_numbers() {
        let raw = "---\ntitle: T\n---\n::toc\n\n:::info[A long title]\n## Plan :status[DRAFT]{color=red}\n\n:mention[@Ann]{id=1}\n:::\n\n# Last\n\nend\n";
        let chunks = split(raw);
        let found: Vec<_> = chunks
            .iter()
            .map(|c| (c.heading_id.as_deref(), c.start_line, c.end_line))
            .collect();
        assert_eq!(
            found,
            [
                (None, 4, 6),
                (Some("h-plan-draft"), 7, 10),
                (Some("h-last"), 12, 14),
            ]
        );
        assert_eq!(chunks[1].content, ":mention[@Ann]{id=1}\n:::");
        let toc: Vec<String> = render_html(raw).toc.into_iter().map(|e| e.id).collect();
        assert_eq!(toc, ["h-plan-draft", "h-last"]);
    }

    #[test]
    fn a_long_panel_is_split_between_its_blocks() {
        let blocks = ["a", "b", "c"].map(|c| c.repeat(900));
        let parts = sections(&format!(":::info\n{}\n:::\n", blocks.join("\n\n")));
        let expected = [
            section(
                "",
                &format!(":::info\n{}\n\n{}", blocks[0], blocks[1]),
                1,
                4,
            ),
            section("", &format!("{}\n:::", blocks[2]), 6, 7),
        ];
        assert_eq!(parts, expected);
    }

    #[test]
    fn long_sections_are_split_between_blocks_first() {
        let blocks = ["a", "b", "c"].map(|c| c.repeat(900));
        let raw = format!("# H\n\n{}\n", blocks.join("\n\n"));
        let expected = [
            section("H", &format!("{}\n\n{}", blocks[0], blocks[1]), 1, 5),
            section("H", &blocks[2], 7, 7),
        ];
        assert_eq!(sections(&raw), expected);
        assert!(
            split(&raw)
                .iter()
                .all(|c| c.heading_id.as_deref() == Some("h-h"))
        );
    }

    #[test]
    fn long_blocks_are_split_between_lines_and_long_lines_by_characters() {
        let line = "x".repeat(1500);
        let parts = sections(&format!("{line}\n{line}\n"));
        assert_eq!(parts, [section("", &line, 1, 1), section("", &line, 2, 2)]);

        let long = "é".repeat(2 * MAX_CHARS + 500);
        let parts = split(&long);
        let sizes: Vec<_> = parts.iter().map(|c| c.content.chars().count()).collect();
        assert_eq!(sizes, [MAX_CHARS, MAX_CHARS, 500]);
        let joined: String = parts.into_iter().map(|c| c.content).collect();
        assert_eq!(joined, long);
    }
}
