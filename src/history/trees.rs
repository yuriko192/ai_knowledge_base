//! Immutable directory snapshots.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{
    db::utc_now_rfc3339,
    error::{EngineError, Result},
    history::blobs::hash_bytes,
};

/// Fields are in the order that the hash is made of.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TreeEntry {
    pub name: String,
    pub kind: String,
    pub hash: String,
}

/// Blob hashes by path relative to the project.
pub type Files = BTreeMap<String, String>;

#[derive(Debug, Clone)]
pub struct FileDiff {
    pub path: String,
    pub old: Option<String>,
    pub new: Option<String>,
}

fn store(conn: &Connection, entries: &[TreeEntry]) -> Result<String> {
    let json = serde_json::to_string(entries).map_err(std::io::Error::other)?;
    let hash = hash_bytes(json.as_bytes());
    conn.execute(
        "INSERT OR IGNORE INTO trees (tree_hash, entries_json, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?3)",
        params![hash, json, utc_now_rfc3339()],
    )?;
    Ok(hash)
}

/// Stores the trees of these files and returns the hash of the root.
pub fn write(conn: &Connection, files: &Files) -> Result<String> {
    let list: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, hash)| (path.as_str(), hash.as_str()))
        .collect();
    write_folder(conn, &list)
}

fn write_folder(conn: &Connection, files: &[(&str, &str)]) -> Result<String> {
    let mut entries: BTreeMap<&str, TreeEntry> = BTreeMap::new();
    let mut folders: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    for &(path, hash) in files {
        match path.split_once('/') {
            Some((folder, rest)) => folders.entry(folder).or_default().push((rest, hash)),
            None => {
                entries.insert(
                    path,
                    TreeEntry {
                        name: path.to_string(),
                        kind: "blob".to_string(),
                        hash: hash.to_string(),
                    },
                );
            }
        }
    }
    for (name, inside) in folders {
        entries.insert(
            name,
            TreeEntry {
                name: name.to_string(),
                kind: "tree".to_string(),
                hash: write_folder(conn, &inside)?,
            },
        );
    }
    store(conn, &entries.into_values().collect::<Vec<_>>())
}

pub fn read(conn: &Connection, hash: &str) -> Result<Vec<TreeEntry>> {
    let damaged =
        || EngineError::BlobIntegrityError(format!("Stored folder {hash} cannot be read"));
    let json: String = conn
        .query_row(
            "SELECT entries_json FROM trees WHERE tree_hash = ?1",
            [hash],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(damaged)?;
    if hash_bytes(json.as_bytes()) != hash {
        return Err(damaged());
    }
    serde_json::from_str(&json).map_err(|_| damaged())
}

pub fn flatten(conn: &Connection, root: &str) -> Result<Files> {
    let mut out = Files::new();
    for diff in diff(conn, None, Some(root))? {
        if let Some(hash) = diff.new {
            out.insert(diff.path, hash);
        }
    }
    Ok(out)
}

/// The files that differ between two trees. Folders with the same hash are skipped.
pub fn diff(conn: &Connection, old: Option<&str>, new: Option<&str>) -> Result<Vec<FileDiff>> {
    let mut out = Vec::new();
    diff_folder(conn, "", old, new, &mut out)?;
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn diff_folder(
    conn: &Connection,
    prefix: &str,
    old: Option<&str>,
    new: Option<&str>,
    out: &mut Vec<FileDiff>,
) -> Result<()> {
    if old == new {
        return Ok(());
    }
    let entries = |hash: Option<&str>| -> Result<BTreeMap<String, TreeEntry>> {
        let list = match hash {
            Some(hash) => read(conn, hash)?,
            None => Vec::new(),
        };
        Ok(list.into_iter().map(|e| (e.name.clone(), e)).collect())
    };
    let (old, new) = (entries(old)?, entries(new)?);
    let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    for name in names {
        let path = format!("{prefix}{name}");
        let pick = |map: &BTreeMap<String, TreeEntry>, kind: &str| {
            map.get(name)
                .filter(|e| e.kind == kind)
                .map(|e| e.hash.clone())
        };
        let (old_tree, new_tree) = (pick(&old, "tree"), pick(&new, "tree"));
        diff_folder(
            conn,
            &format!("{path}/"),
            old_tree.as_deref(),
            new_tree.as_deref(),
            out,
        )?;
        let (old_blob, new_blob) = (pick(&old, "blob"), pick(&new, "blob"));
        if old_blob != new_blob {
            out.push(FileDiff {
                path,
                old: old_blob,
                new: new_blob,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_project_db;

    fn files(list: &[(&str, &str)]) -> Files {
        list.iter()
            .map(|(path, hash)| (path.to_string(), hash.to_string()))
            .collect()
    }

    fn changed(conn: &Connection, old: &str, new: &str) -> Vec<String> {
        let diffs = diff(conn, Some(old), Some(new)).unwrap();
        diffs.into_iter().map(|d| d.path).collect()
    }

    #[test]
    fn a_tree_is_compact_json_sorted_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let conn = open_project_db(dir.path()).unwrap();
        let root = write(
            &conn,
            &files(&[("b.md", "2"), ("a/x.md", "1"), ("B.md", "3")]),
        )
        .unwrap();
        let json: String = conn
            .query_row(
                "SELECT entries_json FROM trees WHERE tree_hash = ?1",
                [&root],
                |row| row.get(0),
            )
            .unwrap();
        let folder = hash_bytes(br#"[{"name":"x.md","kind":"blob","hash":"1"}]"#);
        assert_eq!(
            json,
            format!(
                r#"[{{"name":"B.md","kind":"blob","hash":"3"}},{{"name":"a","kind":"tree","hash":"{folder}"}},{{"name":"b.md","kind":"blob","hash":"2"}}]"#
            )
        );
        assert_eq!(root, hash_bytes(json.as_bytes()));
    }

    #[test]
    fn flatten_returns_what_was_written() {
        let dir = tempfile::tempdir().unwrap();
        let conn = open_project_db(dir.path()).unwrap();
        for list in [
            files(&[]),
            files(&[("a.md", "1"), ("a/b/c.md", "2"), ("_assets/a/x.png", "3")]),
        ] {
            let root = write(&conn, &list).unwrap();
            assert_eq!(flatten(&conn, &root).unwrap(), list);
        }
    }

    #[test]
    fn only_different_files_are_compared() {
        let dir = tempfile::tempdir().unwrap();
        let conn = open_project_db(dir.path()).unwrap();
        let old = write(
            &conn,
            &files(&[("a/x.md", "1"), ("b/y.md", "2"), ("n", "3")]),
        )
        .unwrap();
        // `n` was a file and is now a folder.
        let new = write(
            &conn,
            &files(&[("a/x.md", "1"), ("b/z.md", "2"), ("n/f", "3")]),
        )
        .unwrap();
        // The folder `a` is the same, so its tree is not even read.
        let same = write_folder(&conn, &[("x.md", "1")]).unwrap();
        conn.execute("DELETE FROM trees WHERE tree_hash = ?1", [same])
            .unwrap();
        assert_eq!(changed(&conn, &old, &new), ["b/y.md", "b/z.md", "n", "n/f"]);
        assert!(changed(&conn, &old, &old).is_empty());
    }

    #[test]
    fn a_damaged_tree_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let conn = open_project_db(dir.path()).unwrap();
        let root = write(&conn, &files(&[("a.md", "1")])).unwrap();
        conn.execute("UPDATE trees SET entries_json = '[]'", [])
            .unwrap();
        for hash in [root.as_str(), "missing"] {
            assert!(matches!(
                flatten(&conn, hash),
                Err(EngineError::BlobIntegrityError(_))
            ));
        }
    }
}
