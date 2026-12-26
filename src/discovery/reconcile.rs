use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};

use rusqlite::{Connection, TransactionBehavior, params};
use uuid::Uuid;

use crate::{
    db::utc_now_rfc3339,
    document::{compute_blob_hash, parse_frontmatter, updated_at_after_outside_edit},
    error::Result,
    path::{PROJECT_INDEX_FILE, RESERVED_ASSETS_DIR, RelPath, fs_rel_to_string},
};

#[derive(Debug, Clone, Default)]
pub struct ReconcileStats {
    pub unchanged: usize,
    pub modified: usize,
    pub added: usize,
    pub renamed: usize,
    pub deleted: usize,
}

#[derive(Debug)]
struct DiskDoc {
    rel_path: RelPath,
    blob_hash: String,
    title: String,
    tags_json: String,
    file_id: Option<String>,
    created_at: Option<String>,
    updated_at: Option<String>,
}

#[derive(Debug)]
struct DbDoc {
    id: String,
    subproject_id: Option<String>,
    rel_path: String,
    blob_hash: String,
    title: String,
    tags_json: String,
    created_at: String,
    updated_at: String,
}

/// Follows an `id` that was changed in the file, unless another document already uses it, as
/// happens when a file is copied.
fn resolve_id(
    file_id: Option<&String>,
    current: Option<&str>,
    used: &mut HashSet<String>,
) -> String {
    if let Some(id) = file_id
        && (current == Some(id.as_str()) || !used.contains(id))
    {
        used.insert(id.clone());
        return id.clone();
    }
    match current {
        Some(id) => id.to_string(),
        None => Uuid::new_v4().to_string(),
    }
}

fn collect_markdown_files(
    project_root: &Path,
    dir: &Path,
    is_root: bool,
    out: &mut Vec<DiskDoc>,
) -> Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!(dir = %dir.display(), error = %e, "skipping unreadable directory during reconcile");
            return Ok(());
        }
    };

    for entry in entries.flatten() {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if is_root && name == RESERVED_ASSETS_DIR {
            continue;
        }

        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };

        // Ignore symlinks to prevent escaping project root or loops
        if file_type.is_symlink() {
            continue;
        }

        if file_type.is_dir() {
            collect_markdown_files(project_root, &path, false, out)?;
        } else if is_root && name.eq_ignore_ascii_case(PROJECT_INDEX_FILE) {
            continue;
        } else if file_type.is_file() && name.to_ascii_lowercase().ends_with(".md") {
            let Some(rel_str) = fs_rel_to_string(project_root, &path) else {
                continue;
            };
            let Ok(rel_path) = RelPath::parse(&rel_str) else {
                continue;
            };
            let Ok(content) = std::fs::read_to_string(&path) else {
                tracing::warn!(path = %path.display(), "skipping unreadable markdown file during reconcile");
                continue;
            };
            let blob_hash = compute_blob_hash(&content);
            let fm = parse_frontmatter(&content, &rel_path);
            let title = fm.title.unwrap_or_else(|| rel_path.file_stem().to_string());
            let tags_json = serde_json::to_string(&fm.tags).unwrap_or_else(|_| "[]".to_string());
            out.push(DiskDoc {
                rel_path,
                blob_hash,
                title,
                tags_json,
                file_id: fm.id,
                created_at: fm.created_at,
                updated_at: fm.updated_at,
            });
        }
    }

    Ok(())
}

/// Reconciles live `.md` files on disk into the `documents` table,
/// detecting renames by matching frontmatter `id` or BLAKE3 `blob_hash` (1-to-1 sorted greedy match)
/// so `documents.id` is preserved across offline moves/renames.
pub fn reconcile_documents(project_root: &Path, conn: &mut Connection) -> Result<ReconcileStats> {
    let mut disk_docs = Vec::new();
    collect_markdown_files(project_root, project_root, true, &mut disk_docs)?;
    disk_docs.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let disk_map: BTreeMap<String, DiskDoc> = disk_docs
        .into_iter()
        .map(|d| (d.rel_path.as_str().to_string(), d))
        .collect();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let subproject_ids = tx
        .prepare("SELECT relative_path, id FROM subprojects")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<BTreeMap<String, String>>>()?;
    let subproject_id_of = |rel: &RelPath| {
        rel.parent()
            .and_then(|parent| subproject_ids.get(parent.as_str()).cloned())
    };

    let mut db_map: BTreeMap<String, DbDoc> = BTreeMap::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id, subproject_id, rel_path, blob_hash, title, tags_json, created_at, updated_at
             FROM documents
             ORDER BY rel_path ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(DbDoc {
                id: row.get(0)?,
                subproject_id: row.get(1)?,
                rel_path: row.get(2)?,
                blob_hash: row.get(3)?,
                title: row.get(4)?,
                tags_json: row.get(5)?,
                created_at: row.get(6)?,
                updated_at: row.get(7)?,
            })
        })?;
        for r in rows {
            let doc = r?;
            db_map.insert(doc.rel_path.clone(), doc);
        }
    }

    let now = utc_now_rfc3339();
    let mut stats = ReconcileStats::default();

    let mut added: Vec<&DiskDoc> = Vec::new();
    let mut deleted: BTreeMap<&str, &DbDoc> = BTreeMap::new();
    let mut existing: Vec<(&DiskDoc, &DbDoc)> = Vec::new();

    for (rel_str, disk) in &disk_map {
        match db_map.get(rel_str) {
            Some(db) => existing.push((disk, db)),
            None => added.push(disk),
        }
    }
    for (rel_str, db) in &db_map {
        if !disk_map.contains_key(rel_str) {
            deleted.insert(rel_str, db);
        }
    }

    // Rename detection: the frontmatter `id` also finds files that were edited while moving, and
    // identical content finds files without one.
    let mut renamed: Vec<(&DiskDoc, &DbDoc)> = Vec::new();
    for by_id in [true, false] {
        added.retain(|disk| {
            let matched = deleted.values().copied().find(|db| {
                if by_id {
                    disk.file_id.as_deref() == Some(db.id.as_str())
                } else {
                    disk.blob_hash == db.blob_hash
                }
            });
            if let Some(db) = matched {
                deleted.remove(db.rel_path.as_str());
                renamed.push((disk, db));
            }
            matched.is_none()
        });
    }

    for db in deleted.values() {
        tx.execute("DELETE FROM documents WHERE id = ?1", params![db.id])?;
        stats.deleted += 1;
    }

    let mut used_ids: HashSet<String> = existing
        .iter()
        .chain(&renamed)
        .map(|(_, db)| db.id.clone())
        .collect();

    let kept = existing
        .iter()
        .map(|pair| (pair, false))
        .chain(renamed.iter().map(|pair| (pair, true)));
    for ((disk, db), is_renamed) in kept {
        let id = resolve_id(disk.file_id.as_ref(), Some(&db.id), &mut used_ids);
        let subproject_id = subproject_id_of(&disk.rel_path);
        let created_at = disk.created_at.as_ref().unwrap_or(&db.created_at);
        let is_modified = db.blob_hash != disk.blob_hash;
        let updated_at = if is_modified {
            updated_at_after_outside_edit(disk.updated_at.as_deref(), &db.updated_at, &now)
        } else if is_renamed {
            now.clone()
        } else {
            db.updated_at.clone()
        };

        if is_renamed {
            stats.renamed += 1;
        } else if is_modified {
            stats.modified += 1;
        } else {
            stats.unchanged += 1;
        }

        let is_current = !is_renamed
            && !is_modified
            && db.id == id
            && db.subproject_id == subproject_id
            && db.title == disk.title
            && db.tags_json == disk.tags_json
            && &db.created_at == created_at;
        if is_current {
            continue;
        }
        tx.execute(
            "UPDATE documents
             SET id = ?1, subproject_id = ?2, rel_path = ?3, title = ?4, blob_hash = ?5,
                 tags_json = ?6, created_at = ?7, updated_at = ?8
             WHERE id = ?9",
            params![
                id,
                subproject_id,
                disk.rel_path.as_str(),
                disk.title,
                disk.blob_hash,
                disk.tags_json,
                created_at,
                updated_at,
                db.id
            ],
        )?;
    }

    for disk in added {
        let id = resolve_id(disk.file_id.as_ref(), None, &mut used_ids);
        let subproject_id = subproject_id_of(&disk.rel_path);
        tx.execute(
            "INSERT INTO documents (id, subproject_id, rel_path, title, blob_hash, tags_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                id,
                subproject_id,
                disk.rel_path.as_str(),
                disk.title,
                disk.blob_hash,
                disk.tags_json,
                disk.created_at.as_ref().unwrap_or(&now),
                disk.updated_at.as_ref().unwrap_or(&now)
            ],
        )?;
        stats.added += 1;
    }

    tx.commit()?;
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::{
        config::ProjectConfig,
        db::open_project_db,
        discovery::{sync_subprojects_table, walk_subprojects},
        document::{DocumentRecord, list_documents, resolve_document_row},
    };

    const ID_A: &str = "7f0c1d5e-3a0b-4a53-9c53-0f3b7c1f0a11";
    const ID_B: &str = "0d8a5d5c-52a7-4f7e-8f6e-5b1c2a3d4e5f";

    struct Project {
        dir: TempDir,
        conn: Connection,
    }

    impl Project {
        fn new(files: &[(&str, &str)]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let conn = open_project_db(dir.path()).unwrap();
            let mut project = Self { dir, conn };
            for (path, content) in files {
                project.write(path, content);
            }
            project.scan();
            project
        }

        fn write(&self, path: &str, content: &str) {
            let full = self.dir.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, content).unwrap();
        }

        fn read(&self, path: &str) -> String {
            std::fs::read_to_string(self.dir.path().join(path)).unwrap()
        }

        fn remove(&self, path: &str) {
            std::fs::remove_file(self.dir.path().join(path)).unwrap();
        }

        fn scan(&mut self) -> ReconcileStats {
            let config: ProjectConfig = serde_json::from_str(r#"{"name":"P"}"#).unwrap();
            let subprojects = walk_subprojects(self.dir.path()).unwrap();
            sync_subprojects_table(&mut self.conn, &subprojects, &config).unwrap();
            reconcile_documents(self.dir.path(), &mut self.conn).unwrap()
        }

        fn doc(&self, path: &str) -> DocumentRecord {
            resolve_document_row(&self.conn, path).unwrap()
        }

        fn paths(&self) -> Vec<String> {
            let docs = list_documents(&self.conn, None, true).unwrap();
            docs.into_iter().map(|d| d.rel_path).collect()
        }
    }

    fn with_id(id: &str, body: &str) -> String {
        format!("---\nid: {id}\n---\n{body}")
    }

    #[test]
    fn only_visible_markdown_outside_assets_is_indexed() {
        let project = Project::new(&[
            ("a.md", "a"),
            ("UPPER.MD", "b"),
            ("sub/_index.md", "c"),
            ("sub/deep/x.md", "d"),
            ("_index.md", "- a.md"),
            ("_assets/a.md", "e"),
            (".git/a.md", "f"),
            ("sub/.hidden.md", "g"),
            ("notes.txt", "h"),
        ]);
        assert_eq!(
            project.paths(),
            ["UPPER.MD", "a.md", "sub/_index.md", "sub/deep/x.md"]
        );
        assert_eq!(project.doc("a.md").hash, compute_blob_hash("a"));
        assert_eq!(project.doc("a.md").subproject_id, None);
        assert!(project.doc("sub/deep/x.md").subproject_id.is_some());
    }

    #[test]
    fn offline_edits_additions_and_deletions_are_synced() {
        let mut project =
            Project::new(&[("edit.md", "old"), ("gone.md", "gone"), ("same.md", "s")]);
        let (edited, same) = (project.doc("edit.md"), project.doc("same.md"));
        project.write("edit.md", "---\ntitle: New\ntags: [t]\n---\nnew");
        project.remove("gone.md");
        project.write("added.md", "added");

        let stats = project.scan();
        assert_eq!(
            (
                stats.unchanged,
                stats.modified,
                stats.added,
                stats.renamed,
                stats.deleted
            ),
            (1, 1, 1, 0, 1)
        );
        assert_eq!(project.paths(), ["added.md", "edit.md", "same.md"]);
        let after = project.doc("edit.md");
        assert_eq!(after.id, edited.id);
        assert_eq!(
            (after.title.as_str(), after.tags),
            ("New", vec!["t".to_string()])
        );
        assert_eq!(project.doc("same.md").updated_at, same.updated_at);
    }

    #[test]
    fn a_moved_file_keeps_its_id_by_content() {
        let mut project = Project::new(&[("a.md", "same text")]);
        let id = project.doc("a.md").id;
        project.remove("a.md");
        project.write("sub/b.md", "same text");

        assert_eq!(project.scan().renamed, 1);
        let moved = project.doc("sub/b.md");
        assert_eq!((moved.id, moved.title.as_str()), (id, "b"));
        assert!(moved.subproject_id.is_some());
        assert_eq!(project.paths(), ["sub/b.md"]);
    }

    #[test]
    fn a_moved_and_edited_file_keeps_its_id_by_frontmatter() {
        let mut project = Project::new(&[("a.md", &with_id(ID_A, "old"))]);
        project.remove("a.md");
        project.write("b.md", &with_id(ID_A, "new"));
        assert_eq!(project.scan().renamed, 1);
        assert_eq!(project.doc("b.md").id, ID_A);
    }

    #[test]
    fn frontmatter_id_wins_over_equal_content_and_each_row_is_used_once() {
        let mut project = Project::new(&[("a.md", &with_id(ID_A, "x")), ("b.md", "twin")]);
        let twin = project.doc("b.md").id;
        project.remove("a.md");
        project.remove("b.md");
        project.write("1.md", "twin");
        project.write("2.md", "twin");
        project.write("3.md", &with_id(ID_A, "x edited"));

        let stats = project.scan();
        assert_eq!((stats.renamed, stats.added, stats.deleted), (2, 1, 0));
        assert_eq!(project.doc("1.md").id, twin);
        assert_ne!(project.doc("2.md").id, twin);
        assert_eq!(project.doc("3.md").id, ID_A);
    }

    #[test]
    fn a_changed_id_is_followed_only_if_it_is_free() {
        let mut project = Project::new(&[("a.md", &with_id(ID_A, "a")), ("b.md", "b")]);
        let b = project.doc("b.md").id;
        project.write("b.md", &with_id(ID_A, "b"));
        project.scan();
        assert_eq!(project.doc("a.md").id, ID_A);
        assert_eq!(project.doc("b.md").id, b);

        project.write("b.md", &with_id(ID_B, "b"));
        project.scan();
        assert_eq!(project.doc("b.md").id, ID_B);
    }

    #[test]
    fn a_copied_file_gets_its_own_id() {
        let mut project = Project::new(&[("b.md", &with_id(ID_A, "x"))]);
        project.write("a.md", &with_id(ID_A, "x"));
        project.scan();
        assert_eq!(project.doc("b.md").id, ID_A);
        assert_ne!(project.doc("a.md").id, ID_A);
    }

    #[test]
    fn a_rebuilt_database_keeps_file_ids_and_never_writes_files() {
        let with_uuid = with_id(ID_A, "x");
        let files = [
            ("a.md", with_uuid.as_str()),
            ("own.md", "---\nid: my-key\n---\n"),
            ("plain.md", "plain"),
        ];
        let mut project = Project::new(&files);
        let plain = project.doc("plain.md").id;
        project.conn.execute("DELETE FROM documents", []).unwrap();
        project.scan();

        assert_eq!(project.doc("a.md").id, ID_A);
        assert_ne!(project.doc("plain.md").id, plain);
        assert!(Uuid::parse_str(&project.doc("own.md").id).is_ok());
        for (path, content) in files {
            assert_eq!(project.read(path), content);
        }
    }

    #[test]
    fn updated_at_comes_from_the_file_only_if_it_is_newer() {
        let dated = |date: &str, body: &str| {
            format!("---\ncreated_at: 2020-01-01T00:00:00.001Z\nupdated_at: {date}\n---\n{body}")
        };
        let mut project = Project::new(&[("a.md", &dated("2021-01-01T00:00:00.001Z", "1"))]);
        assert_eq!(project.doc("a.md").created_at, "2020-01-01T00:00:00.001Z");
        assert_eq!(project.doc("a.md").updated_at, "2021-01-01T00:00:00.001Z");

        project.write("a.md", &dated("2022-01-01T00:00:00.001Z", "2"));
        project.scan();
        assert_eq!(project.doc("a.md").updated_at, "2022-01-01T00:00:00.001Z");

        let before = utc_now_rfc3339();
        project.write("a.md", &dated("2022-01-01T00:00:00.001Z", "3"));
        project.scan();
        let scanned = project.doc("a.md").updated_at;
        let at = |s: &str| s.parse::<jiff::Timestamp>().unwrap();
        assert!(at(&scanned) >= at(&before), "{scanned}");
    }
}
