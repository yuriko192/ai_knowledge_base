use std::{collections::BTreeMap, path::Path};

use crate::{
    config::write_bytes_atomic,
    discovery::SubprojectInfo,
    document::DocumentRecord,
    error::{EngineError, Result},
    path::PROJECT_INDEX_FILE,
};

const NEW_FILE_HEADER: &str = "# Index

The list below sets the order in the sidebar and on project pages. Unlisted items come last, sorted by file name.
";

#[derive(Debug, Clone, Copy)]
pub enum ProjectEntry<'a> {
    Document(&'a DocumentRecord),
    Subproject(&'a SubprojectInfo),
}

impl<'a> ProjectEntry<'a> {
    pub fn path(&self) -> &'a str {
        match self {
            Self::Document(doc) => &doc.rel_path,
            Self::Subproject(sub) => &sub.relative_path,
        }
    }

    pub fn file_name(&self) -> &'a str {
        let path = self.path();
        path.rsplit('/').next().unwrap_or(path)
    }

    fn to_list_item(self) -> String {
        match self {
            Self::Document(doc) => {
                let rel_path = &doc.rel_path;
                format!("- {rel_path}")
            }
            Self::Subproject(sub) => {
                let sub_path = &sub.relative_path;
                format!("- {sub_path}/")
            }
        }
    }
}

/// Returns the documents and subprojects directly inside `parent` (`None` for the project root).
/// Entries missing from `order` come last, sorted by file name.
pub fn ordered_children<'a>(
    parent: Option<&str>,
    subprojects: &'a [SubprojectInfo],
    docs: &'a [DocumentRecord],
    order: &[String],
) -> Vec<ProjectEntry<'a>> {
    let mut entries: Vec<ProjectEntry<'a>> = docs
        .iter()
        .filter(|d| d.subproject_id.as_deref() == parent)
        .map(ProjectEntry::Document)
        .chain(
            subprojects
                .iter()
                .filter(|s| s.parent_id.as_deref() == parent)
                .map(ProjectEntry::Subproject),
        )
        .collect();
    entries.sort_by_cached_key(|entry| {
        let rank = order
            .iter()
            .position(|path| path == entry.path())
            .unwrap_or(usize::MAX);
        (rank, entry.file_name().to_lowercase(), entry.path())
    });
    entries
}

/// Only bullets that look like `name.md` or `folder/` count, so ordinary bullets are left alone.
fn item_path(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    let item = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))?;
    let item = item.trim();
    let path = item.trim_end_matches('/');
    let is_entry = item.ends_with('/') || item.to_ascii_lowercase().ends_with(".md");
    (is_entry && !path.is_empty()).then_some(path)
}

fn parent_of(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(parent, _)| parent)
}

fn join_lines(lines: &[String]) -> String {
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

pub fn parse_order(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(item_path)
        .map(ToString::to_string)
        .collect()
}

/// Replaces only the items directly inside `parent`, so other folders and any notes the user
/// wrote in the file survive.
pub fn with_folder_order(text: &str, parent: Option<&str>, entries: &[ProjectEntry<'_>]) -> String {
    let items = entries.iter().map(|entry| entry.to_list_item());
    with_items(text, parent, items)
}

/// The list of projects lives in the `_index.md` of the data directory, one `slug/` bullet each.
pub fn with_project_order<'a>(text: &str, slugs: impl Iterator<Item = &'a str>) -> String {
    with_items(text, None, slugs.map(|slug| format!("- {slug}/")))
}

fn with_items(text: &str, parent: Option<&str>, items: impl Iterator<Item = String>) -> String {
    let source = if text.trim().is_empty() {
        format!("{NEW_FILE_HEADER}\n")
    } else {
        text.to_string()
    };
    let mut lines = Vec::new();
    let mut insert_at = None;
    for line in source.lines() {
        if item_path(line).is_some_and(|path| parent_of(path) == parent) {
            insert_at.get_or_insert(lines.len());
        } else {
            lines.push(line.to_string());
        }
    }
    let at = insert_at.unwrap_or(lines.len());
    lines.splice(at..at, items);
    join_lines(&lines)
}

/// Follows a document that moved from `old` to `new` (`None` when it left the project).
/// It keeps its position only within the same folder. Returns `None` if nothing changes.
pub fn with_document_moved(text: &str, old: &str, new: Option<&str>) -> Option<String> {
    with_documents_moved(text, &[(old, new)])
}

/// Like `with_document_moved`, for moves that happen at once. Documents that trade names in a
/// circle leave the places as they are, because every name stays in use.
pub fn with_documents_moved(text: &str, moves: &[(&str, Option<&str>)]) -> Option<String> {
    let targets: BTreeMap<&str, Option<&str>> = moves.iter().copied().collect();
    let in_circle = |old: &str| {
        let mut at = old;
        (0..targets.len()).any(|_| {
            let Some(next) = targets.get(at).copied().flatten() else {
                return false;
            };
            at = next;
            at == old
        })
    };
    let mut changed = false;
    let lines: Vec<String> = text
        .lines()
        .filter_map(|line| {
            let moved = item_path(line)
                .and_then(|path| targets.get_key_value(path))
                .filter(|(old, _)| !in_circle(old));
            let Some((old, new)) = moved else {
                return Some(line.to_string());
            };
            changed = true;
            new.filter(|path| parent_of(path) == parent_of(old))
                .map(|path| format!("- {path}"))
        })
        .collect();
    changed.then(|| join_lines(&lines))
}

/// Drops the entry of a deleted subproject and everything inside it. Returns `None` if nothing
/// changes.
pub fn without_folder(text: &str, folder: &str) -> Option<String> {
    let is_inside = |line: &str| {
        item_path(line).is_some_and(|path| {
            path.strip_prefix(folder)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    };
    if !text.lines().any(is_inside) {
        return None;
    }
    let lines: Vec<String> = text
        .lines()
        .filter(|line| !is_inside(line))
        .map(ToString::to_string)
        .collect();
    Some(join_lines(&lines))
}

/// The entries inside a moved folder, under its new path.
pub fn carried_lines(text: &str, old: &str, new: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let rest = item_path(line)?.strip_prefix(old)?;
            let slash = if line.trim_end().ends_with('/') {
                "/"
            } else {
                ""
            };
            rest.starts_with('/')
                .then(|| format!("- {new}{rest}{slash}"))
        })
        .collect()
}

pub fn read_index_file(project_root: &Path) -> Result<String> {
    let path = project_root.join(PROJECT_INDEX_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(EngineError::io_path(path.display().to_string(), e)),
    }
}

pub fn write_index_file(project_root: &Path, text: &str) -> Result<()> {
    write_bytes_atomic(&project_root.join(PROJECT_INDEX_FILE), text.as_bytes())
}

/// An unreadable index file must not take the project down, so it falls back to the default order.
pub fn load_order(project_root: &Path) -> Vec<String> {
    match read_index_file(project_root) {
        Ok(text) => parse_order(&text),
        Err(err) => {
            tracing::warn!(error = %err, "ignoring unreadable index file");
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(rel_path: &str) -> DocumentRecord {
        DocumentRecord {
            id: rel_path.to_string(),
            subproject_id: parent_of(rel_path).map(ToString::to_string),
            rel_path: rel_path.to_string(),
            title: rel_path.to_string(),
            tags: Vec::new(),
            hash: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    fn sub(path: &str) -> SubprojectInfo {
        SubprojectInfo {
            id: path.to_string(),
            parent_id: parent_of(path).map(ToString::to_string),
            name: path.to_string(),
            relative_path: path.to_string(),
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    fn paths(entries: &[ProjectEntry<'_>]) -> Vec<String> {
        entries.iter().map(|e| e.path().to_string()).collect()
    }

    #[test]
    fn default_order_mixes_documents_and_subprojects_by_file_name() {
        let docs = [doc("alpha.md"), doc("Zeta.md"), doc("billing/inner.md")];
        let subs = [sub("billing"), sub("billing/nested")];
        assert_eq!(
            paths(&ordered_children(None, &subs, &docs, &[])),
            ["alpha.md", "billing", "Zeta.md"]
        );
        assert_eq!(
            paths(&ordered_children(Some("billing"), &subs, &docs, &[])),
            ["billing/inner.md", "billing/nested"]
        );
    }

    #[test]
    fn listed_entries_come_first_and_unknown_paths_are_ignored() {
        let docs = [doc("a.md"), doc("b.md"), doc("c.md")];
        let subs = [sub("billing")];
        let order = parse_order("# Order\n\ntext\n- c.md\n- gone.md\n* billing/\n");
        assert_eq!(
            paths(&ordered_children(None, &subs, &docs, &order)),
            ["c.md", "billing", "a.md", "b.md"]
        );
    }

    #[test]
    fn reordering_a_folder_keeps_other_folders_and_notes() {
        let text = "# Mine\n\n- a.md\n- billing/x.md\n- billing/\n\nA note.\n- A bullet\n";
        let (a, billing) = (doc("a.md"), sub("billing"));
        let updated = with_folder_order(
            text,
            None,
            &[
                ProjectEntry::Subproject(&billing),
                ProjectEntry::Document(&a),
            ],
        );
        assert_eq!(
            updated,
            "# Mine\n\n- billing/\n- a.md\n- billing/x.md\n\nA note.\n- A bullet\n"
        );
    }

    #[test]
    fn a_new_file_gets_a_header() {
        let a = doc("a.md");
        let updated = with_folder_order("", None, &[ProjectEntry::Document(&a)]);
        assert_eq!(updated, format!("{NEW_FILE_HEADER}\n- a.md\n"));
        assert_eq!(parse_order(&updated), ["a.md"]);
    }

    #[test]
    fn moved_documents_keep_their_place_only_in_the_same_folder() {
        let text = "- a.md\n- b.md\n";
        assert_eq!(
            with_document_moved(text, "a.md", Some("z.md")).as_deref(),
            Some("- z.md\n- b.md\n")
        );
        assert_eq!(
            with_document_moved(text, "a.md", Some("sub/a.md")).as_deref(),
            Some("- b.md\n")
        );
        assert_eq!(
            with_document_moved(text, "a.md", None).as_deref(),
            Some("- b.md\n")
        );
        assert_eq!(with_document_moved(text, "other.md", None), None);
    }

    #[test]
    fn only_markdown_and_folder_bullets_are_entries() {
        let text = "# Index\n- a.md\n- see the docs\n- folder/\n- image.png\na.md\n- sub/b.md\n";
        assert_eq!(parse_order(text), ["a.md", "folder", "sub/b.md"]);
    }

    #[test]
    fn reordering_writes_unix_line_endings() {
        let a = doc("a.md");
        assert_eq!(
            with_folder_order("Intro\r\n- a.md\r\n", None, &[ProjectEntry::Document(&a)]),
            "Intro\n- a.md\n"
        );
    }

    #[test]
    fn a_deleted_folder_leaves_the_list_and_nothing_else_does() {
        let text = "# Mine\n- billing/\n* billing/deep/\n- billing/a.md\n- billing.md\n- billing-old/\n- billing is a word\n";
        assert_eq!(
            without_folder(text, "billing").as_deref(),
            Some("# Mine\n- billing.md\n- billing-old/\n- billing is a word\n")
        );
        assert_eq!(without_folder(text, "other"), None);
        assert_eq!(without_folder("", "billing"), None);
    }
}
