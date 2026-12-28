//! Exact find and replace, shared by live documents, drafts and batches.

use serde_json::{Value, json};

use crate::{
    document::normalize_newlines,
    error::{EngineError, Result},
};

#[derive(Debug, Clone, Default)]
pub struct Edit {
    pub old_string: String,
    pub new_string: String,
    pub replace_all: bool,
}

/// One edit with LF line endings, and where `old_string` starts in the text.
struct Found {
    old_len: usize,
    new: String,
    starts: Vec<usize>,
}

/// `text` has LF line endings. `path` is for the error message.
fn find(text: &str, edit: &Edit, path: &str) -> Result<Found> {
    let old = normalize_newlines(&edit.old_string);
    let new = normalize_newlines(&edit.new_string);
    if old == new {
        return Err(EngineError::InvalidConfig(
            "old_string and new_string are the same".to_string(),
        ));
    }
    let starts: Vec<usize> = if old.is_empty() {
        if text.is_empty() { vec![0] } else { Vec::new() }
    } else {
        text.match_indices(&old).map(|(at, _)| at).collect()
    };
    match starts.len() {
        0 => Err(EngineError::TextNotFound(path.to_string())),
        count if count > 1 && !edit.replace_all => Err(EngineError::TextNotUnique {
            path: path.to_string(),
            count,
        }),
        _ => Ok(Found {
            old_len: old.len(),
            new,
            starts,
        }),
    }
}

pub fn replace(text: &str, edit: &Edit, path: &str) -> Result<String> {
    let found = find(text, edit, path)?;
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for start in found.starts {
        out.push_str(&text[at..start]);
        out.push_str(&found.new);
        at = start + found.old_len;
    }
    out.push_str(&text[at..]);
    Ok(out)
}

/// Each edit sees the result of the one before.
pub fn apply_all(text: &str, edits: &[Edit], path: &str) -> Result<String> {
    let mut text = text.to_string();
    for edit in edits {
        text = replace(&text, edit, path)?;
    }
    Ok(text)
}

/// The same replacement as `replace`, as the JSON form of a CodeMirror `ChangeSet`, whose positions
/// are UTF-16 code units.
pub fn change_set(text: &str, edit: &Edit, path: &str) -> Result<Value> {
    let found = find(text, edit, path)?;
    let units = |part: &str| part.encode_utf16().count();
    let mut sections = Vec::new();
    let mut at = 0;
    for start in found.starts {
        if start > at {
            sections.push(json!(units(&text[at..start])));
        }
        let mut section = vec![json!(units(&text[start..start + found.old_len]))];
        if !found.new.is_empty() {
            section.extend(found.new.split('\n').map(|line| json!(line)));
        }
        sections.push(Value::Array(section));
        at = start + found.old_len;
    }
    if at < text.len() {
        sections.push(json!(units(&text[at..])));
    }
    Ok(Value::Array(sections))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draft::changeset;

    fn edit(old: &str, new: &str, replace_all: bool) -> Edit {
        Edit {
            old_string: old.to_string(),
            new_string: new.to_string(),
            replace_all,
        }
    }

    #[test]
    fn a_draft_gets_the_same_text_as_a_live_document() {
        for (text, edit, expected) in [
            ("one two", edit("two", "2", false), "one 2"),
            ("one two", edit("one ", "", false), "two"),
            ("a-a-a", edit("a", "bb", true), "bb-bb-bb"),
            // Matches do not overlap and are searched from the start.
            ("aaa", edit("aa", "b", true), "ba"),
            ("", edit("", "first\ntext", false), "first\ntext"),
            // Positions in a draft are UTF-16 code units.
            ("😀ü x 😀 x", edit("x", "é\n😀", true), "😀ü é\n😀 😀 é\n😀"),
            ("a\nb\nc", edit("a\r\nb", "1\r\n2", false), "1\n2\nc"),
        ] {
            assert_eq!(replace(text, &edit, "a.md").unwrap(), expected, "{text:?}");
            let change = change_set(text, &edit, "a.md").unwrap();
            assert_eq!(
                changeset::apply(text, &change).unwrap(),
                expected,
                "{change}"
            );
        }
    }

    #[test]
    fn an_edit_that_is_not_exact_is_rejected() {
        let code = |text, edit| {
            let err = replace(text, &edit, "a.md").unwrap_err();
            assert_eq!(
                change_set(text, &edit, "a.md").unwrap_err().to_string(),
                err.to_string()
            );
            err.code()
        };
        assert_eq!(code("abc", edit("x", "y", false)), "TEXT_NOT_FOUND");
        assert_eq!(code("abc", edit("", "y", false)), "TEXT_NOT_FOUND");
        assert_eq!(code("abc", edit("b", "b", false)), "INVALID_INPUT");
        assert_eq!(code("a\nb", edit("a\r\n", "a\n", false)), "INVALID_INPUT");
        assert_eq!(code("x x x", edit("x", "y", false)), "TEXT_NOT_UNIQUE");
        assert!(matches!(
            replace("x x x", &edit("x", "y", false), "a.md"),
            Err(EngineError::TextNotUnique { count: 3, .. })
        ));
    }

    #[test]
    fn each_edit_sees_the_result_of_the_one_before() {
        let edits = [edit("a", "b", false), edit("bb", "c", false)];
        assert_eq!(apply_all("ab", &edits, "a.md").unwrap(), "c");
        let edits = [edit("a", "c", false), edit("a", "d", false)];
        assert!(apply_all("ab", &edits, "a.md").is_err());
    }
}
