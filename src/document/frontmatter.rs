use std::collections::HashSet;

use serde_json::{Map, Value};
use uuid::Uuid;

use crate::{db::normalize_timestamp, path::RelPath};

#[derive(Debug, Clone, Default)]
pub struct ParsedFrontmatter {
    /// Set only when the file holds a UUID, because `id` may also be the user's own key.
    pub id: Option<String>,
    pub title: Option<String>,
    pub tags: Vec<String>,
    pub created_at: Option<String>,
    pub confluence_page_id: Option<String>,
    pub confluence_profile: Option<String>,
    /// The page uses the whole width of the window.
    pub is_full_width: bool,
}

/// Returns `None` when the block is malformed or not a mapping.
fn parse_mapping(yaml: &str) -> Option<Map<String, Value>> {
    if yaml.trim().is_empty() {
        return Some(Map::new());
    }
    match serde_saphyr::from_str::<Value>(yaml).ok()? {
        Value::Object(map) => Some(map),
        Value::Null => Some(Map::new()),
        _ => None,
    }
}

pub fn has_frontmatter_field(raw: &str, key: &str) -> bool {
    split_frontmatter(raw)
        .0
        .and_then(parse_mapping)
        .is_some_and(|map| map.contains_key(key))
}

/// A field that holds text.
pub fn frontmatter_text(raw: &str, key: &str) -> Option<String> {
    let map = split_frontmatter(raw).0.and_then(parse_mapping)?;
    map.get(key)?.as_str().map(|text| text.trim().to_string())
}

fn yaml_scalar(key: &str, value: &str) -> String {
    let is_plain_safe = !value.contains(['\r', '\n'])
        && parse_mapping(&format!("{key}: {value}"))
            .is_some_and(|map| map.get(key).and_then(Value::as_str) == Some(value));
    if is_plain_safe {
        value.to_string()
    } else {
        Value::String(value.to_string()).to_string()
    }
}

fn trailing_comment(value: &str) -> &str {
    let value = value.trim_end();
    let search_from = match value.trim_start().chars().next() {
        Some(quote @ ('"' | '\'')) => value.rfind(quote).unwrap_or(0),
        _ => 0,
    };
    value[search_from..]
        .find(" #")
        .map_or("", |at| &value[search_from + at..])
}

/// Every document the app saves uses LF, whatever the browser, API client or old file used.
pub fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn replace_or_append_line(yaml: &str, key: &str, scalar: &str) -> String {
    let mut out = String::with_capacity(yaml.len() + key.len() + scalar.len() + 4);
    let mut lines = yaml.split_inclusive('\n').peekable();
    let mut replaced = false;
    while let Some(line) = lines.next() {
        let value = line
            .strip_prefix(key)
            .and_then(|rest| rest.strip_prefix(':'))
            .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace));
        let Some(value) = value.filter(|_| !replaced) else {
            out.push_str(line);
            continue;
        };
        let comment = trailing_comment(value);
        out.push_str(&format!("{key}: {scalar}{comment}\n"));
        while lines.next_if(|l| l.starts_with([' ', '\t'])).is_some() {}
        replaced = true;
    }
    if !replaced {
        out.push_str(&format!("{key}: {scalar}\n"));
    }
    out
}

/// Sets one top-level frontmatter field and leaves every other byte of the document alone.
/// The YAML is edited as text because re-serializing it loses comments, key order and number
/// formatting. Returns the input unchanged if the edit would affect anything but `key`.
/// `raw` must have LF line endings, see [`normalize_newlines`].
pub fn set_frontmatter_field(raw: &str, key: &str, value: &str) -> String {
    let scalar = yaml_scalar(key, value);

    let (Some(yaml), _) = split_frontmatter(raw) else {
        let gap = if raw.is_empty() { "" } else { "\n" };
        return format!("---\n{key}: {scalar}\n---\n{gap}{raw}");
    };
    let Some(mut expected) = parse_mapping(yaml) else {
        return raw.to_string();
    };
    expected.insert(key.to_string(), Value::String(value.to_string()));

    let updated = replace_or_append_line(yaml, key, &scalar);
    if parse_mapping(&updated).as_ref() != Some(&expected) {
        return raw.to_string();
    }
    let opening_fence = "---\n";
    let closing_fence_and_body = &raw[opening_fence.len() + yaml.len()..];
    format!("{opening_fence}{updated}{closing_fence_and_body}")
}

/// Removes top-level fields and leaves every other byte alone. An empty block is removed too.
/// Returns the input unchanged if the edit would affect anything else.
pub fn remove_frontmatter_fields(raw: &str, keys: &[&str]) -> String {
    let (Some(yaml), body) = split_frontmatter(raw) else {
        return raw.to_string();
    };
    let Some(mut expected) = parse_mapping(yaml) else {
        return raw.to_string();
    };
    expected.retain(|key, _| !keys.contains(&key.as_str()));

    let mut updated = String::with_capacity(yaml.len());
    let mut lines = yaml.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        let is_removed = line
            .split_once(':')
            .is_some_and(|(key, _)| keys.contains(&key));
        if !is_removed {
            updated.push_str(line);
            continue;
        }
        while lines.next_if(|l| l.starts_with([' ', '\t'])).is_some() {}
    }
    if parse_mapping(&updated).as_ref() != Some(&expected) {
        return raw.to_string();
    }
    if updated.trim().is_empty() {
        return body.trim_start_matches(['\r', '\n']).to_string();
    }
    let start = raw.len() - body.len();
    let yaml_start = raw[..start].find('\n').map_or(0, |at| at + 1);
    let fence = &raw[yaml_start + yaml.len()..];
    format!("{}{updated}{fence}", &raw[..yaml_start])
}

/// Computes lowercase hex BLAKE3 digest of raw UTF-8 content.
pub fn compute_blob_hash(content: &str) -> String {
    blake3::hash(content.as_bytes()).to_hex().to_string()
}

/// Splits a Markdown document into `(optional_frontmatter_yaml, body_str)`.
/// Only recognizes a frontmatter fence at the very start of the document:
/// `---\n...\n---` (or `\r\n`), where the closing fence is followed by a newline or EOF.
pub fn split_frontmatter(raw: &str) -> (Option<&str>, &str) {
    let rest = if let Some(r) = raw.strip_prefix("---\r\n") {
        r
    } else if let Some(r) = raw.strip_prefix("---\n") {
        r
    } else {
        return (None, raw);
    };

    // Handle empty frontmatter immediately closed by `---`
    if rest == "---" {
        return (Some(""), "");
    }
    if let Some(after) = rest.strip_prefix("---\r\n") {
        return (Some(""), after);
    }
    if let Some(after) = rest.strip_prefix("---\n") {
        return (Some(""), after);
    }

    let mut offset = 0usize;
    for line in rest.split_inclusive('\n') {
        let trimmed = line.strip_suffix('\n').unwrap_or(line);
        let trimmed = trimmed.strip_suffix('\r').unwrap_or(trimmed);
        if trimmed == "---" {
            let yaml = &rest[..offset];
            let body = &rest[offset + line.len()..];
            return (Some(yaml), body);
        }
        offset += line.len();
    }

    // No closing fence found -> treat entire file as body
    (None, raw)
}

/// Extracts the metadata the app stores, ignoring unknown keys and falling back to the filename
/// stem if the frontmatter has no usable title.
pub fn parse_frontmatter(raw: &str, rel_path: &RelPath) -> ParsedFrontmatter {
    let map = split_frontmatter(raw)
        .0
        .and_then(parse_mapping)
        .unwrap_or_default();
    let text = |key: &str| {
        map.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };

    let mut seen = HashSet::new();
    let mut tags = Vec::new();
    if let Some(Value::Array(items)) = map.get("tags") {
        for item in items {
            if let Some(s) = item.as_str() {
                let t = s.trim();
                if !t.is_empty() && seen.insert(t.to_string()) {
                    tags.push(t.to_string());
                }
            }
        }
    }

    ParsedFrontmatter {
        id: text("id")
            .and_then(|s| Uuid::parse_str(s).ok())
            .map(|id| id.to_string()),
        title: Some(text("title").unwrap_or(rel_path.file_stem()).to_string()),
        tags,
        created_at: text("created_at").and_then(normalize_timestamp),
        // YAML reads an ID without quotes as a number.
        confluence_page_id: text("confluence_page_id").map(str::to_string).or_else(|| {
            map.get("confluence_page_id")
                .filter(|value| value.is_number())
                .map(ToString::to_string)
        }),
        confluence_profile: text("confluence_profile").map(str::to_string),
        is_full_width: text("confluence_width") == Some("full"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(raw: &str) -> ParsedFrontmatter {
        parse_frontmatter(
            raw,
            &RelPath::parse("billing-service/invoicing.md").unwrap(),
        )
    }

    #[test]
    fn frontmatter_needs_both_fences_at_the_start() {
        assert_eq!(
            split_frontmatter("---\ntitle: A\n---\nbody"),
            (Some("title: A\n"), "body")
        );
        assert_eq!(
            split_frontmatter("---\r\ntitle: A\r\n---\r\nbody"),
            (Some("title: A\r\n"), "body")
        );
        assert_eq!(split_frontmatter("---\na: 1\n---"), (Some("a: 1\n"), ""));
        for raw in [
            "body",
            "\n---\na: 1\n---\n",
            "---\na: 1\n",
            "----\na: 1\n---\n",
        ] {
            assert_eq!(split_frontmatter(raw), (None, raw));
        }
    }

    #[test]
    fn title_falls_back_to_the_filename() {
        let title = |raw: &str| parse(raw).title.unwrap();
        assert_eq!(title("---\ntitle: Real\n---\n"), "Real");
        for raw in [
            "body",
            "---\ntitle: ''\n---\n",
            "---\ntitle: '  '\n---\n",
            "---\ntitle: 2026\n---\n",
            "---\ntitle: [broken\n---\n",
        ] {
            assert_eq!(title(raw), "invoicing", "{raw}");
        }
    }

    #[test]
    fn tags_are_trimmed_and_deduplicated_and_skip_other_types() {
        assert_eq!(
            parse("---\ntags: [b, ' a ', 7, b, null, '', a]\n---\n").tags,
            ["b", "a"]
        );
        for raw in ["body", "---\ntags: b\n---\n", "---\ntags: [b\n---\n"] {
            assert!(parse(raw).tags.is_empty(), "{raw}");
        }
    }

    #[test]
    fn only_a_uuid_counts_as_a_document_id() {
        let id = "7f0c1d5e-3a0b-4a53-9c53-0f3b7c1f0a11";
        assert_eq!(
            parse(&format!("---\nid: {id}\n---\n")).id.as_deref(),
            Some(id)
        );
        assert_eq!(parse("---\nid: my-key\n---\n").id, None);
    }

    #[test]
    fn setting_a_field_changes_only_its_line() {
        let raw = "---\n# note\nspace_key: ENG\nupdated_at: old # keep\nratio: 1.50\nconfluence_page_id: 0012\n---\n\nbody\n";
        assert_eq!(
            set_frontmatter_field(raw, "updated_at", "new"),
            raw.replace("old", "new")
        );
        assert_eq!(
            set_frontmatter_field("---\na: 1\n---\nbody\n", "b", "x"),
            "---\na: 1\nb: x\n---\nbody\n"
        );
    }

    #[test]
    fn a_missing_block_is_added_and_a_broken_one_is_left_alone() {
        assert_eq!(
            set_frontmatter_field("body", "title", "A"),
            "---\ntitle: A\n---\n\nbody"
        );
        for raw in ["---\ntitle: [broken\n---\nbody", "---\n- a\n- b\n---\nbody"] {
            assert_eq!(set_frontmatter_field(raw, "title", "A"), raw);
        }
    }

    #[test]
    fn values_that_yaml_would_misread_still_come_back_exactly() {
        for title in [
            "a: b",
            "yes",
            "2026",
            "# x",
            "- x",
            "say \"hi\"",
            "null",
            "a #b",
        ] {
            for raw in [
                "body",
                "---\ntitle: old\n---\n",
                "---\ntitle: >\n  old\n  text\n---\n",
            ] {
                let updated = set_frontmatter_field(raw, "title", title);
                assert_eq!(parse(&updated).title.as_deref(), Some(title), "{updated}");
            }
        }
    }

    #[test]
    fn a_field_edit_does_not_add_a_final_newline() {
        assert_eq!(
            set_frontmatter_field("---\nupdated_at: old\n---", "updated_at", "new"),
            "---\nupdated_at: new\n---"
        );
    }

    #[test]
    fn a_page_id_is_read_with_and_without_quotes() {
        let page = |value: &str| {
            parse(&format!("---\nconfluence_page_id: {value}\n---\n")).confluence_page_id
        };
        for value in ["98765432101", "'98765432101'", "' 98765432101 '"] {
            assert_eq!(page(value).as_deref(), Some("98765432101"), "{value}");
        }
        // An empty value must not make two files look like the same page.
        for value in ["", "''", "'  '", "null", "true", "[1]"] {
            assert_eq!(page(value), None, "{value}");
        }
    }

    #[test]
    fn removing_fields_leaves_every_other_byte_alone() {
        for (raw, expected) in [
            (
                "---\ntitle: A # why\nurl: x\ntags:\n  - a\nid: 7\n---\nurl: body\n",
                "---\ntitle: A # why\ntags:\n  - a\n---\nurl: body\n",
            ),
            (
                "---\nurl:\n  nested: 1\n  more: 2\ntitle: A\n---\nbody",
                "---\ntitle: A\n---\nbody",
            ),
            ("---\nurls: x\n---\nbody", "---\nurls: x\n---\nbody"),
            ("no block\nurl: x", "no block\nurl: x"),
            ("---\n: [\nurl: x\n---\nbody", "---\n: [\nurl: x\n---\nbody"),
        ] {
            assert_eq!(remove_frontmatter_fields(raw, &["url", "id"]), expected);
        }
        let empty = remove_frontmatter_fields("---\nurl: x\n---\nbody", &["url"]);
        assert!(!empty.contains("---") && empty.ends_with("body"), "{empty}");
    }

    #[test]
    fn only_a_text_field_has_a_text() {
        let raw = "---\na: ' x '\nb: 7\nc: \"7\"\n---\nd: x";
        assert_eq!(frontmatter_text(raw, "a").as_deref(), Some("x"));
        assert_eq!(frontmatter_text(raw, "b"), None);
        assert_eq!(frontmatter_text(raw, "c").as_deref(), Some("7"));
        assert_eq!(frontmatter_text(raw, "d"), None);
    }
}
