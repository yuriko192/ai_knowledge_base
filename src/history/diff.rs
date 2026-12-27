//! Lines for the side-by-side view.

use diffy::{DiffOptions, Line};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Cell {
    pub number: usize,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub old: Option<Cell>,
    pub new: Option<Cell>,
    pub changed: bool,
}

/// The changed places of two texts with a few lines around them.
pub fn side_by_side(old: &str, new: &str) -> Vec<Vec<Row>> {
    let patch = DiffOptions::new().set_context_len(3).create_patch(old, new);
    patch
        .hunks()
        .iter()
        .map(|hunk| {
            let mut old_number = hunk.old_range().start();
            let mut new_number = hunk.new_range().start();
            let mut rows = Vec::new();
            let mut deleted: Vec<Cell> = Vec::new();
            let mut inserted: Vec<Cell> = Vec::new();
            let flush = |rows: &mut Vec<Row>, deleted: &mut Vec<Cell>, inserted: &mut Vec<Cell>| {
                let mut old = deleted.drain(..);
                let mut new = inserted.drain(..);
                loop {
                    let (old, new) = (old.next(), new.next());
                    if old.is_none() && new.is_none() {
                        break;
                    }
                    rows.push(Row {
                        old,
                        new,
                        changed: true,
                    });
                }
            };
            let cell = |number: &mut usize, text: &str| {
                let cell = Cell {
                    number: *number,
                    text: text.trim_end_matches(['\r', '\n']).to_string(),
                };
                *number += 1;
                cell
            };
            for line in hunk.lines() {
                match line {
                    Line::Context(text) => {
                        flush(&mut rows, &mut deleted, &mut inserted);
                        rows.push(Row {
                            old: Some(cell(&mut old_number, text)),
                            new: Some(cell(&mut new_number, text)),
                            changed: false,
                        });
                    }
                    Line::Delete(text) => deleted.push(cell(&mut old_number, text)),
                    Line::Insert(text) => inserted.push(cell(&mut new_number, text)),
                }
            }
            flush(&mut rows, &mut deleted, &mut inserted);
            rows
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each row as `number:text` of both sides, with `*` for a changed one.
    fn rows(old: &str, new: &str) -> Vec<Vec<String>> {
        let cell = |cell: &Option<Cell>| {
            cell.as_ref()
                .map_or("-".to_string(), |c| format!("{}:{}", c.number, c.text))
        };
        side_by_side(old, new)
            .iter()
            .map(|hunk| {
                hunk.iter()
                    .map(|row| {
                        let mark = if row.changed { "*" } else { "" };
                        format!("{mark}{} {}", cell(&row.old), cell(&row.new))
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn replaced_lines_are_next_to_each_other() {
        assert_eq!(
            rows("a\nb\nc\nd\n", "a\nB\nd\ne\n"),
            [["1:a 1:a", "*2:b 2:B", "*3:c -", "4:d 3:d", "*- 4:e"]]
        );
    }

    #[test]
    fn a_new_or_deleted_file_has_one_side() {
        assert_eq!(rows("", "a\nb"), [["*- 1:a", "*- 2:b"]]);
        assert_eq!(rows("a\nb", ""), [["*1:a -", "*2:b -"]]);
        assert!(rows("same", "same").is_empty());
    }

    #[test]
    fn distant_changes_are_separate_and_keep_their_line_numbers() {
        let old: String = (1..=30).map(|n| format!("{n}\n")).collect();
        let new = old
            .replace("\n5\n", "\n5\nnew\n")
            .replace("\n25\n", "\nX\n");
        let hunks = rows(&old, &new);
        assert_eq!(hunks.len(), 2);
        assert!(hunks[0].contains(&"*- 6:new".to_string()), "{hunks:?}");
        assert!(hunks[1].contains(&"*25:25 26:X".to_string()), "{hunks:?}");
    }
}
