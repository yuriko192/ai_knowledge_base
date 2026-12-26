use std::collections::HashSet;

use serde_json::Value;

use crate::path::RelPath;

#[derive(Debug, Clone, Default)]
pub struct ParsedFrontmatter {
    pub title: Option<String>,
    pub tags: Vec<String>,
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

/// Extracts `title` and `tags` from YAML frontmatter leniently, ignoring unknown keys
/// and falling back to the filename stem if frontmatter is absent or malformed.
pub fn parse_frontmatter(raw: &str, rel_path: &RelPath) -> ParsedFrontmatter {
    let fallback_title = rel_path.file_stem().to_string();
    let (yaml_opt, _body) = split_frontmatter(raw);

    let Some(yaml) = yaml_opt else {
        return ParsedFrontmatter {
            title: Some(fallback_title),
            tags: Vec::new(),
        };
    };

    let Ok(val) = serde_saphyr::from_str::<Value>(yaml) else {
        return ParsedFrontmatter {
            title: Some(fallback_title),
            tags: Vec::new(),
        };
    };

    let Some(map) = val.as_object() else {
        return ParsedFrontmatter {
            title: Some(fallback_title),
            tags: Vec::new(),
        };
    };

    let title = map
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or(fallback_title);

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
        title: Some(title),
        tags,
    }
}
