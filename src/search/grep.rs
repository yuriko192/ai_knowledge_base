//! Exact text search in the files of live documents.

use std::path::Path;

use regex::{Regex, RegexBuilder};

use crate::{
    error::{EngineError, Result},
    path::{RelPath, ensure_within_root},
    search::chunks,
};

const MAX_LINE_CHARS: usize = 500;

#[derive(Debug, Clone)]
pub struct File {
    pub document_id: String,
    pub title: String,
    pub rel_path: String,
}

#[derive(Debug, Clone)]
pub struct Line {
    pub file: usize,
    pub line: i64,
    pub text: String,
    /// Of the last heading at or above the line.
    pub heading_path: String,
    pub heading_id: Option<String>,
}

#[derive(Debug, Default)]
pub struct Found {
    pub lines: Vec<Line>,
    pub skipped: usize,
}

pub fn pattern(pattern: &str, ignore_case: bool) -> Result<Regex> {
    RegexBuilder::new(pattern)
        .case_insensitive(ignore_case)
        .build()
        .map_err(|err| EngineError::InvalidSearch(err.to_string()))
}

/// Cuts a long line around its match.
fn excerpt(line: &str, match_start: usize, match_end: usize) -> String {
    let total = line.chars().count();
    if total <= MAX_LINE_CHARS {
        return line.to_string();
    }
    let before = line[..match_start].chars().count();
    let matched = line[match_start..match_end].chars().count();
    let start = before
        .saturating_sub(MAX_LINE_CHARS.saturating_sub(matched) / 2)
        .min(total - MAX_LINE_CHARS);
    line.chars().skip(start).take(MAX_LINE_CHARS).collect()
}

fn read(root: &Path, rel_path: &str) -> Result<String> {
    let path = RelPath::parse(rel_path)?.join_fs(root);
    ensure_within_root(root, &path)?;
    Ok(std::fs::read_to_string(&path)?)
}

/// Returns at most `limit` matching lines.
pub fn search(root: &Path, files: &[File], regex: &Regex, limit: usize) -> Found {
    let mut found = Found::default();
    for (index, file) in files.iter().enumerate() {
        if found.lines.len() >= limit {
            break;
        }
        let Ok(content) = read(root, &file.rel_path) else {
            found.skipped += 1;
            continue;
        };
        let mut anchors = None;
        for (number, line) in content.lines().enumerate() {
            let Some(matched) = regex.find(line) else {
                continue;
            };
            let line_number = number as i64 + 1;
            let anchor = anchors
                .get_or_insert_with(|| chunks::anchors(&content))
                .iter()
                .rev()
                .find(|anchor| anchor.line <= line_number);
            found.lines.push(Line {
                file: index,
                line: line_number,
                text: excerpt(line, matched.start(), matched.end()),
                heading_path: anchor.map(|a| a.heading_path.clone()).unwrap_or_default(),
                heading_id: anchor.map(|a| a.heading_id.clone()),
            });
            if found.lines.len() >= limit {
                break;
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn file(rel_path: &str) -> File {
        File {
            document_id: rel_path.to_string(),
            title: rel_path.to_string(),
            rel_path: rel_path.to_string(),
        }
    }

    #[test]
    fn matches_name_their_line_and_section() {
        let dir = tempfile::tempdir().unwrap();
        let text = "---\nkey: needle\n---\n# One\n\nneedle\n\n## Two\n\na needle and a needle\n";
        fs::write(dir.path().join("a.md"), text).unwrap();
        let regex = pattern("needle", false).unwrap();
        let found = search(dir.path(), &[file("a.md")], &regex, 10);
        let lines: Vec<_> = found
            .lines
            .iter()
            .map(|l| (l.line, l.text.as_str(), l.heading_id.as_deref()))
            .collect();
        let expected = [
            (2, "key: needle", None),
            (6, "needle", Some("h-one")),
            (10, "a needle and a needle", Some("h-two")),
        ];
        assert_eq!(lines, expected);
        assert_eq!(found.lines[2].heading_path, "One > Two");
        assert_eq!(found.skipped, 0);
    }

    #[test]
    fn unreadable_files_are_counted_and_the_limit_ends_the_search() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("outside.md"), "x").unwrap();
        let root = dir.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("binary.md"), [0xff, 0xfe, b'x']).unwrap();
        fs::write(root.join("a.md"), "x\nx\nx\n").unwrap();
        let regex = pattern("x", false).unwrap();
        let files = ["missing.md", "../outside.md", "binary.md", "a.md"].map(file);

        let found = search(&root, &files, &regex, 10);
        assert_eq!((found.lines.len(), found.skipped), (3, 3));
        assert!(found.lines.iter().all(|l| l.file == 3));

        let found = search(&root, &files, &regex, 2);
        assert_eq!(found.lines.len(), 2);
    }

    #[test]
    fn long_lines_are_cut_around_the_match() {
        let line = format!("{}needle{}", "é".repeat(1000), "ü".repeat(1000));
        let start = line.find("needle").unwrap();
        let text = excerpt(&line, start, start + 6);
        assert_eq!(text.chars().count(), MAX_LINE_CHARS);
        assert!(text.contains("éneedleü"));

        let ends = format!("needle{}needle", "x".repeat(1000));
        assert!(excerpt(&ends, 0, 6).starts_with("needle"));
        assert!(excerpt(&ends, 1006, 1012).ends_with("needle"));
        assert_eq!(excerpt("short", 0, 5), "short");
        assert_eq!(excerpt(&ends, 0, ends.len()).chars().count(), 500);
    }

    #[test]
    fn patterns_respect_case_and_invalid_ones_are_explained() {
        assert!(!pattern("Key", false).unwrap().is_match("key"));
        assert!(pattern("Key", true).unwrap().is_match("key"));
        let Err(EngineError::InvalidSearch(message)) = pattern("(", false) else {
            panic!("it was not rejected");
        };
        assert!(message.contains("unclosed group"), "{message}");
    }
}
