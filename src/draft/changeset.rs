//! Checks and applies the JSON form of a CodeMirror `ChangeSet`.
//!
//! It is a list of sections. A number keeps that many characters. A list replaces as many
//! characters as its first item says with the lines that follow. Positions are UTF-16 code units,
//! and a line break counts as one.

use serde_json::Value;

use crate::error::{EngineError, Result};

fn invalid(reason: &str) -> EngineError {
    EngineError::InvalidConfig(format!("invalid change: {reason}"))
}

fn length(value: &Value) -> Result<usize> {
    value
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| invalid("a length must be a number"))
}

fn splits_a_pair(text: &[u16], at: usize) -> bool {
    at > 0
        && at < text.len()
        && (0xD800..0xDC00).contains(&text[at - 1])
        && (0xDC00..0xE000).contains(&text[at])
}

pub fn apply(text: &str, change: &Value) -> Result<String> {
    let old: Vec<u16> = text.encode_utf16().collect();
    let sections = change.as_array().ok_or_else(|| invalid("not a list"))?;
    let mut out = Vec::with_capacity(old.len());
    let mut at = 0usize;
    for section in sections {
        let (len, insert) = match section {
            Value::Array(parts) => {
                let (first, lines) = parts
                    .split_first()
                    .ok_or_else(|| invalid("empty section"))?;
                (length(first)?, Some(lines))
            }
            other => (length(other)?, None),
        };
        let end = at
            .checked_add(len)
            .filter(|end| *end <= old.len())
            .ok_or_else(|| invalid("it is longer than the text"))?;
        if splits_a_pair(&old, at) || splits_a_pair(&old, end) {
            return Err(invalid("it splits a character"));
        }
        match insert {
            None => out.extend_from_slice(&old[at..end]),
            Some(lines) => {
                for (index, line) in lines.iter().enumerate() {
                    let line = line
                        .as_str()
                        .ok_or_else(|| invalid("a line must be text"))?;
                    if line.contains(['\n', '\r']) {
                        return Err(invalid("a line cannot contain a line break"));
                    }
                    if index > 0 {
                        out.push(u16::from(b'\n'));
                    }
                    out.extend(line.encode_utf16());
                }
            }
        }
        at = end;
    }
    if at != old.len() {
        return Err(invalid("it does not match the length of the text"));
    }
    String::from_utf16(&out).map_err(|_| invalid("it splits a character"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn sections_keep_replace_insert_and_delete() {
        for (text, change, expected) in [
            // The example of the spec.
            ("abcdefg", json!([[1, "X", "Y"], 4, [2]]), "X\nYbcde"),
            ("", json!([[0, "Hello"]]), "Hello"),
            ("ab", json!([1, [0, "", ""], 1]), "a\nb"),
            ("a\nb", json!([1, [1], 1]), "ab"),
            ("abc", json!([3]), "abc"),
            ("", json!([]), ""),
        ] {
            assert_eq!(apply(text, &change).unwrap(), expected, "{change}");
        }
    }

    #[test]
    fn positions_are_utf16_code_units() {
        assert_eq!(apply("😀é", &json!([2, [0, "x"], 1])).unwrap(), "😀xé");
        assert_eq!(apply("a😀b", &json!([1, [2, "🎉"], 1])).unwrap(), "a🎉b");
    }

    #[test]
    fn a_change_that_does_not_fit_is_refused() {
        for (text, change) in [
            ("abc", json!([2])),
            ("abc", json!([4])),
            ("abc", json!([[4, "x"]])),
            ("abc", json!([u64::MAX, u64::MAX])),
            ("abc", json!([-3])),
            ("abc", json!([1.5, 1.5])),
            ("abc", json!([[]])),
            ("abc", json!([[3, 1]])),
            ("abc", json!([["x", 3]])),
            ("abc", json!([[3, "a\nb"]])),
            ("abc", json!([[3, "a\rb"]])),
            ("abc", json!({ "length": 3 })),
            // In the middle of an emoji.
            ("😀", json!([1, [0, "x"], 1])),
            ("😀", json!([[1], 1])),
        ] {
            let err = apply(text, &change).unwrap_err();
            assert_eq!(err.status_code(), 400, "{change}");
        }
    }
}
