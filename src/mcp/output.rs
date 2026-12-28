//! Keeps a result small enough for the model to see it.

use serde_json::Value;

/// All text of one result together. Clients write longer results to a file instead.
pub(super) const MAX_BYTES: usize = 50_000;
/// For the fields of a result around its list.
const ROOM: usize = 2_000;

/// The entries that fit, and whether any were left out.
pub(super) fn fit(entries: impl IntoIterator<Item = Value>, limit: usize) -> (Vec<Value>, bool) {
    fit_within(entries, limit, MAX_BYTES)
}

pub(super) fn fit_within(
    entries: impl IntoIterator<Item = Value>,
    limit: usize,
    budget: usize,
) -> (Vec<Value>, bool) {
    let mut out = Vec::new();
    let mut used = ROOM;
    let mut entries = entries.into_iter();
    for entry in entries.by_ref() {
        used += entry.to_string().len() + 1;
        if out.len() == limit || used > budget {
            return (out, true);
        }
        out.push(entry);
    }
    (out, false)
}

pub(super) struct Page {
    pub text: String,
    pub total_lines: usize,
    pub next_offset: Option<usize>,
}

/// Lines `offset` to `offset + limit`, cut at a line break. `None` if `offset` is past the end.
/// `used` is the size of the other text of the result.
pub(super) fn page(
    text: &str,
    offset: usize,
    limit: usize,
    numbered: bool,
    used: usize,
) -> Option<Page> {
    let total_lines = text.split_inclusive('\n').count();
    let offset = offset.max(1);
    if offset > total_lines.max(1) {
        return None;
    }
    let budget = MAX_BYTES.saturating_sub(used);
    let mut out = String::new();
    let mut next = offset;
    for line in text.split_inclusive('\n').skip(offset - 1).take(limit) {
        let number = if numbered {
            format!("{next}\t")
        } else {
            String::new()
        };
        if out.len() + number.len() + line.len() > budget {
            if out.is_empty() {
                let note = format!("… [line cut, {} bytes]\n", line.len());
                let keep = budget.saturating_sub(number.len() + note.len());
                out = format!("{number}{}{note}", &line[..line.floor_char_boundary(keep)]);
                next += 1;
            }
            break;
        }
        out.push_str(&number);
        out.push_str(line);
        next += 1;
    }
    Some(Page {
        text: out,
        total_lines,
        next_offset: (next <= total_lines).then_some(next),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_list_stops_before_the_entry_that_does_not_fit() {
        let entries = |count: usize| (0..count).map(|n| json!(n));
        assert_eq!(
            fit(entries(3), 3),
            (vec![json!(0), json!(1), json!(2)], false)
        );
        assert_eq!(fit(entries(3), 2), (vec![json!(0), json!(1)], true));
        assert_eq!(fit(entries(0), 2), (vec![], false));

        let large = json!("x".repeat(20_000));
        let (kept, more) = fit(vec![large; 5], 100);
        assert_eq!((kept.len(), more), (2, true));
        assert!(json!(kept).to_string().len() <= MAX_BYTES);
    }

    #[test]
    fn all_pages_together_are_the_text() {
        let text: String = (0..20_000).map(|n| format!("line {n} ü😀\r\n")).collect();
        let mut out = String::new();
        let mut offset = 1;
        loop {
            let page = page(&text, offset, usize::MAX, false, 500).unwrap();
            assert!(page.text.len() + 500 <= MAX_BYTES);
            assert_eq!(page.total_lines, 20_000);
            out.push_str(&page.text);
            match page.next_offset {
                Some(next) => offset = next,
                None => break,
            }
        }
        assert!(out == text);
    }

    #[test]
    fn lines_are_numbered_from_the_start_of_the_text() {
        let middle = page("a\nb\nc\nd", 2, 2, true, 0).unwrap();
        assert_eq!(middle.text, "2\tb\n3\tc\n");
        assert_eq!((middle.total_lines, middle.next_offset), (4, Some(4)));
        let last = page("a\nb\nc\nd", 4, 2, true, 0).unwrap();
        assert_eq!((last.text.as_str(), last.next_offset), ("4\td", None));
    }

    #[test]
    fn an_offset_past_the_end_is_no_page() {
        assert!(page("a\nb\n", 3, 10, true, 0).is_none());
        let empty = page("", 1, 10, true, 0).unwrap();
        assert_eq!((empty.text.as_str(), empty.total_lines), ("", 0));
        assert!(page("", 2, 10, true, 0).is_none());
        // The first line is 1, and 0 means the same.
        assert_eq!(page("a\nb", 0, 1, true, 0).unwrap().text, "1\ta\n");
    }

    #[test]
    fn a_line_that_is_too_long_is_cut_and_the_next_one_can_be_read() {
        let long = "ü".repeat(MAX_BYTES);
        let text = format!("short\n{long}\nend");
        let first = page(&text, 1, 10, true, 0).unwrap();
        assert_eq!(
            (first.text.as_str(), first.next_offset),
            ("1\tshort\n", Some(2))
        );
        let cut = page(&text, 2, 10, true, 0).unwrap();
        assert!(cut.text.len() <= MAX_BYTES);
        assert!(cut.text.starts_with("2\tü"));
        let note = format!("… [line cut, {} bytes]\n", long.len() + 1);
        assert!(cut.text.ends_with(&note));
        assert_eq!(cut.next_offset, Some(3));
        assert_eq!(page(&text, 3, 10, true, 0).unwrap().text, "3\tend");
    }
}
