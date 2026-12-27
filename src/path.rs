use std::{
    ffi::OsString,
    fmt,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::error::{EngineError, Result};

pub const RESERVED_ASSETS_DIR: &str = "_assets";
pub const PROJECT_CONFIG_FILE: &str = "config.yaml";
pub const PROJECT_INDEX_FILE: &str = "_index.md";
pub const PROJECT_DB_FILE: &str = "knowledge.db";
pub const GLOBAL_DB_FILE: &str = "global.db";

/// Normalized relative path inside a project directory.
/// Always uses forward slashes, has no leading/trailing slash, no empty/`.`/`..` segments,
/// no hidden segments (starting with `.`), and does not begin with `_assets`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RelPath(String);

impl RelPath {
    pub fn parse(raw: &str) -> Result<Self> {
        validate_raw_path(raw)?;

        for (idx, seg) in raw.split('/').enumerate() {
            validate_segment(raw, idx, seg)?;
        }

        Ok(Self(raw.to_string()))
    }

    pub fn parse_doc(raw: &str) -> Result<Self> {
        let rel = Self::parse(raw)?;
        validate_doc_path(raw, &rel)?;
        Ok(rel)
    }

    /// Normalize a user-supplied path coming from a form (trims whitespace, converts `\`? No, rejects `\`, strips optional leading/trailing slashes for subproject convenience).
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }

    pub fn file_name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or(&self.0)
    }

    pub fn file_stem(&self) -> &str {
        let name = self.file_name();
        name.strip_suffix(".md")
            .or_else(|| name.strip_suffix(".MD"))
            .unwrap_or(name)
    }

    pub fn parent(&self) -> Option<Self> {
        self.0.rsplit_once('/').map(|(p, _)| Self(p.to_string()))
    }

    pub fn join_fs(&self, project_root: &Path) -> PathBuf {
        let mut out = project_root.to_path_buf();
        for seg in self.0.split('/') {
            out.push(seg);
        }
        out
    }

    pub fn ancestors(&self) -> Vec<Self> {
        let mut out = Vec::new();
        let parts: Vec<&str> = self.0.split('/').collect();
        for i in 1..parts.len() {
            out.push(Self(parts[..i].join("/")));
        }
        out
    }

    pub fn self_and_ancestors(&self) -> Vec<Self> {
        let mut out = self.ancestors();
        out.push(self.clone());
        out
    }
}

impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for RelPath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

fn validate_raw_path(raw: &str) -> Result<()> {
    if raw.is_empty() {
        return Err(EngineError::InvalidPath("path cannot be empty".into()));
    }
    if raw.contains('\0') {
        return Err(EngineError::InvalidPath(
            "path cannot contain null bytes".into(),
        ));
    }
    if raw.contains('\\') {
        return Err(EngineError::InvalidPath(
            "path must use forward slashes ('/') only".into(),
        ));
    }
    if raw.starts_with('/') || raw.ends_with('/') {
        return Err(EngineError::InvalidPath(format!(
            "path '{raw}' must not have a leading or trailing '/'"
        )));
    }
    Ok(())
}

fn validate_segment(raw: &str, idx: usize, seg: &str) -> Result<()> {
    if seg.is_empty() {
        return Err(EngineError::InvalidPath(format!(
            "path '{raw}' contains an empty segment"
        )));
    }
    if seg == "." || seg == ".." {
        return Err(EngineError::InvalidPath(format!(
            "path '{raw}' must not contain '.' or '..' segments"
        )));
    }
    if seg.starts_with('.') {
        return Err(EngineError::InvalidPath(format!(
            "path '{raw}' must not contain hidden segment '{seg}'"
        )));
    }
    if idx == 0 && seg == RESERVED_ASSETS_DIR {
        return Err(EngineError::InvalidPath(format!(
            "'{RESERVED_ASSETS_DIR}' is reserved for attachments"
        )));
    }
    Ok(())
}

fn validate_doc_path(raw: &str, rel: &RelPath) -> Result<()> {
    let file_name = rel.file_name();
    if !rel.0.ends_with(".md") {
        return Err(EngineError::InvalidPath(format!(
            "document path '{raw}' must end with '.md'"
        )));
    }
    if file_name == ".md" {
        return Err(EngineError::InvalidPath(format!(
            "document path '{raw}' must have a filename before '.md'"
        )));
    }
    if rel.0 == PROJECT_CONFIG_FILE
        || rel.0.starts_with(PROJECT_DB_FILE)
        || rel.0.eq_ignore_ascii_case(PROJECT_INDEX_FILE)
    {
        return Err(EngineError::InvalidPath(format!(
            "document path '{raw}' uses a reserved filename"
        )));
    }
    Ok(())
}

/// Validates a top-level project slug (immediate directory name under `<data_dir>`).
pub fn validate_project_slug(slug: &str) -> Result<()> {
    if slug.is_empty() {
        return Err(EngineError::InvalidPath(
            "project slug cannot be empty".into(),
        ));
    }
    if slug == "." || slug == ".." {
        return Err(EngineError::InvalidPath(format!(
            "project slug '{slug}' is invalid"
        )));
    }
    if slug.starts_with('.') {
        return Err(EngineError::InvalidPath(format!(
            "project slug '{slug}' must not start with '.'"
        )));
    }
    if slug.contains('/') || slug.contains('\\') || slug.contains('\0') {
        return Err(EngineError::InvalidPath(format!(
            "project slug '{slug}' must be a single directory name"
        )));
    }
    Ok(())
}

/// Whether a folder on the way to `rel` cannot be read, so that what is inside is unknown. Only a
/// path that does not exist counts as deleted.
pub fn is_unreadable(root: &Path, rel: &str) -> bool {
    let not_found = |err: &std::io::Error| {
        matches!(
            err.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        )
    };
    let mut path = root.to_path_buf();
    for segment in rel.split('/') {
        if std::fs::read_dir(&path).is_err_and(|e| !not_found(&e)) {
            return true;
        }
        path.push(segment);
    }
    false
}

// split given path to 2 value common prefix, and trailing path in reverse vector format
fn split_at_existing_ancestor(candidate: &Path) -> (PathBuf, Vec<OsString>) {
    let mut existing = candidate.to_path_buf();
    let mut trailing = Vec::new();
    while !existing.exists() {
        match existing.file_name() {
            Some(name) => {
                trailing.push(name.to_os_string());
                if !existing.pop() {
                    break;
                }
            }
            None => break,
        }
    }
    (existing, trailing)
}

/// Ensures that `candidate` (and its existing ancestors) resolve strictly inside `root`
/// and do not escape via symlinks or `..`.
pub fn ensure_within_root(root: &Path, candidate: &Path) -> Result<()> {
    let candidate_path = candidate.display();
    let root_path = root.display();
    let canonical_root = root
        .canonicalize()
        .map_err(|e| EngineError::io_path(root.display().to_string(), e))?;

    // Check relative components if candidate starts with root
    let (existing, trailing) = split_at_existing_ancestor(candidate);

    let canonical_existing = existing
        .canonicalize()
        .map_err(|e| EngineError::io_path(existing.display().to_string(), e))?;

    if !canonical_existing.starts_with(&canonical_root) {
        return Err(EngineError::InvalidPath(format!(
            "path '{candidate_path}' escapes project root '{root_path}'"
        )));
    }

    let mut check = canonical_existing;
    for part in trailing.into_iter().rev() {
        let p = Path::new(&part);
        for c in p.components() {
            match c {
                Component::Normal(s) => check.push(s),
                _ => {
                    return Err(EngineError::InvalidPath(format!(
                        "path '{candidate_path}' contains invalid component"
                    )));
                }
            }
        }
    }

    if !check.starts_with(&canonical_root) {
        return Err(EngineError::InvalidPath(format!(
            "path '{candidate_path}' escapes project root '{root_path}'"
        )));
    }

    // If the candidate itself is a symlink, verify its target stays within root too.
    if let Ok(meta) = std::fs::symlink_metadata(candidate)
        && meta.file_type().is_symlink()
    {
        let target = candidate
            .canonicalize()
            .map_err(|e| EngineError::io_path(candidate.display().to_string(), e))?;
        if !target.starts_with(&canonical_root) {
            return Err(EngineError::InvalidPath(format!(
                "symlink '{candidate_path}' escapes project root '{root_path}'"
            )));
        }
    }

    Ok(())
}

/// Converts a filesystem path relative to `project_root` into a normalized forward-slash string.
pub fn fs_rel_to_string(project_root: &Path, full_path: &Path) -> Option<String> {
    let rel = full_path.strip_prefix(project_root).ok()?;
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(s) => parts.push(s.to_str()?.to_string()),
            _ => return None,
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rel_path_accepts_only_normalized_visible_paths() {
        for ok in ["a", "a/b/c.md", "billing-service/payments", "café/x.md"] {
            assert_eq!(RelPath::parse(ok).unwrap().as_str(), ok);
        }
        for bad in [
            "",
            "/a",
            "a/",
            "a//b",
            ".",
            "..",
            "a/./b",
            "a/../b",
            "../a",
            ".git",
            "a/.hidden",
            "a\\b",
            "a\0b",
            "_assets",
            "_assets/flow.png",
        ] {
            let err = RelPath::parse(bad).unwrap_err();
            assert!(matches!(err, EngineError::InvalidPath(_)), "{bad:?}");
        }
    }

    #[test]
    fn only_the_top_level_assets_folder_is_reserved() {
        assert!(RelPath::parse("billing/_assets").is_ok());
    }

    #[test]
    fn document_paths_need_a_lowercase_md_suffix_and_a_free_name() {
        for ok in ["a.md", "sub/a.md", "sub/_index.md"] {
            assert!(RelPath::parse_doc(ok).is_ok(), "{ok}");
        }
        for bad in [
            "a.txt",
            "a.MD",
            "a",
            "config.yaml",
            "knowledge.db",
            "knowledge.db-wal",
            "_index.md",
            "sub/.md",
        ] {
            assert!(RelPath::parse_doc(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn project_slug_is_one_visible_folder_name() {
        for ok in ["big-project", "Big Project", "café"] {
            assert!(validate_project_slug(ok).is_ok(), "{ok}");
        }
        for bad in ["", ".", "..", ".hidden", "a/b", "a\\b", "a\0"] {
            assert!(validate_project_slug(bad).is_err(), "{bad:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_that_leave_the_project_are_rejected() {
        let outside = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        std::fs::create_dir(root.join("inside")).unwrap();
        std::fs::write(outside.path().join("secret.md"), "secret").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("out")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret.md"), root.join("link.md")).unwrap();
        std::os::unix::fs::symlink(root.join("inside"), root.join("alias")).unwrap();

        for bad in ["out", "out/new.md", "out/new/deep.md", "link.md"] {
            assert!(ensure_within_root(root, &root.join(bad)).is_err(), "{bad}");
        }
        for ok in ["inside/new.md", "new/deep/a.md", "alias/a.md"] {
            assert!(ensure_within_root(root, &root.join(ok)).is_ok(), "{ok}");
        }
    }
}
