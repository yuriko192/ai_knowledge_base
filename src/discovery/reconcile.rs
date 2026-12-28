use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::Path,
};

use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use uuid::Uuid;

use crate::{
    attachment::{self, links, links::linked_assets},
    db::utc_now_rfc3339,
    document::{DocumentRecord, changes::delete_draft_of, compute_blob_hash, parse_frontmatter},
    draft,
    error::Result,
    history::{self, CommitInfo, blobs},
    path::{PROJECT_INDEX_FILE, RESERVED_ASSETS_DIR, RelPath, fs_rel_to_string, is_unreadable},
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
    confluence_page_id: Option<String>,
    content: String,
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
    unreadable: &mut BTreeSet<String>,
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
            collect_markdown_files(project_root, &path, false, out, unreadable)?;
        } else if is_root && name.eq_ignore_ascii_case(PROJECT_INDEX_FILE) {
            continue;
        } else if file_type.is_file() && name.to_ascii_lowercase().ends_with(".md") {
            let Some(rel_str) = fs_rel_to_string(project_root, &path) else {
                continue;
            };
            let Ok(rel_path) = RelPath::parse(&rel_str) else {
                continue;
            };
            let content = match std::fs::read_to_string(&path) {
                Ok(content) => content,
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "keeping an unreadable markdown file");
                    unreadable.insert(rel_path.into_string());
                    continue;
                }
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
                confluence_page_id: fm.confluence_page_id,
                content,
            });
        }
    }

    Ok(())
}

/// Adds back the rows of the documents in a commit, so that the scan after a rebuild treats them as
/// known documents and keeps their IDs. Rows that are already there win, and so do IDs that files
/// declare.
pub(super) fn restore_rows_from_commit(
    project_root: &Path,
    conn: &Connection,
    commit: &history::Commit,
) -> Result<()> {
    let mut disk_docs = Vec::new();
    collect_markdown_files(
        project_root,
        project_root,
        true,
        &mut disk_docs,
        &mut BTreeSet::new(),
    )?;
    let with_id: HashSet<&str> = disk_docs
        .iter()
        .filter(|d| d.file_id.is_some())
        .map(|d| d.rel_path.as_str())
        .collect();
    let declared: HashSet<&str> = disk_docs
        .iter()
        .filter_map(|d| d.file_id.as_deref())
        .collect();

    let files = history::trees::flatten(conn, &commit.root_tree)?;
    let paths: Vec<&str> = files.keys().map(String::as_str).collect();
    let now = utc_now_rfc3339();
    // Deleted documents are not in the tree, so their IDs are not used again.
    for (path, id) in history::ids_at(conn, &commit.hash, &paths)? {
        if with_id.contains(path.as_str())
            || declared.contains(id.as_str())
            || Uuid::parse_str(&id).is_err()
            || RelPath::parse(&path).is_err()
        {
            continue;
        }
        conn.execute(
            "INSERT OR IGNORE INTO documents
             (id, subproject_id, rel_path, title, blob_hash, tags_json, created_at, updated_at)
             VALUES (?1, NULL, ?2, '', ?3, '[]', ?4, ?4)",
            params![id, path, files[&path], now],
        )?;
    }
    Ok(())
}

/// Reconciles live `.md` files on disk into the `documents` table,
/// detecting renames by matching frontmatter `id` or BLAKE3 `blob_hash` (1-to-1 sorted greedy match)
/// so `documents.id` is preserved across offline moves/renames.
pub fn reconcile_documents(project_root: &Path, conn: &mut Connection) -> Result<ReconcileStats> {
    reconcile_with(project_root, conn, &CommitInfo::external())
}

/// Like [`reconcile_documents`], for changes that the app made itself.
pub fn reconcile_with(
    project_root: &Path,
    conn: &mut Connection,
    info: &CommitInfo,
) -> Result<ReconcileStats> {
    // The transaction starts before the files are read. A save writes its file inside its own
    // transaction, so the scan sees all of it or nothing.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let mut disk_docs = Vec::new();
    let mut unreadable = BTreeSet::new();
    collect_markdown_files(
        project_root,
        project_root,
        true,
        &mut disk_docs,
        &mut unreadable,
    )?;
    disk_docs.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let disk_map: BTreeMap<String, DiskDoc> = disk_docs
        .into_iter()
        .map(|d| (d.rel_path.as_str().to_string(), d))
        .collect();

    let mut old_ids = history::document_ids(&tx)?;
    let mut released = BTreeSet::new();
    let mut asset_links: BTreeMap<String, String> = BTreeMap::new();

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
        if !disk_map.contains_key(rel_str)
            && !unreadable.contains(rel_str)
            && !is_unreadable(project_root, rel_str)
        {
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
    rename_by_page_id(&tx, &mut added, &mut deleted, &mut renamed);

    for db in deleted.values() {
        released.extend(delete_draft_of(&tx, &db.id)?);
        tx.execute("DELETE FROM documents WHERE id = ?1", params![db.id])?;
        stats.deleted += 1;
    }

    // Unreadable documents keep their rows, so their IDs stay taken.
    let mut used_ids: HashSet<String> = db_map
        .values()
        .filter(|db| !deleted.contains_key(db.rel_path.as_str()))
        .map(|db| db.id.clone())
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
        let updated_at = if is_modified || is_renamed {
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

        if is_modified {
            blobs::put_text(&tx, &disk.content, Some(&db.blob_hash))?;
        } else {
            blobs::put_text(&tx, &disk.content, None)?;
        }
        for link in linked_assets(&disk.content, disk.rel_path.as_str()) {
            asset_links.insert(link, id.clone());
        }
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
        if db.id != id {
            // Before the draft is looked up by the new ID below.
            follow_id(&tx, &db.id, &id)?;
            for old in old_ids.values_mut().filter(|old| **old == db.id) {
                old.clone_from(&id);
            }
        }
        if is_renamed {
            move_draft(&tx, &id, &disk.rel_path, subproject_id.as_deref())?;
        }
        if is_modified || is_renamed {
            let record = DocumentRecord {
                id,
                subproject_id,
                rel_path: disk.rel_path.as_str().to_string(),
                title: disk.title.clone(),
                tags: Vec::new(),
                hash: disk.blob_hash.clone(),
                created_at: created_at.clone(),
                updated_at,
            };
            draft::refresh_unchanged(&tx, &record, &disk.content)?;
        }
    }

    for disk in added {
        let returned = match disk.file_id {
            Some(_) => None,
            None => returned_id(&tx, disk)?.filter(|id| !used_ids.contains(id)),
        };
        let id = match returned {
            Some(id) => {
                used_ids.insert(id.clone());
                id
            }
            None => resolve_id(disk.file_id.as_ref(), None, &mut used_ids),
        };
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
                &now
            ],
        )?;
        blobs::put_text(&tx, &disk.content, None)?;
        for link in linked_assets(&disk.content, disk.rel_path.as_str()) {
            asset_links.insert(link, id.clone());
        }
        stats.added += 1;
    }

    check_attachments(project_root, &tx)?;
    attachment::adopt(project_root, &tx, &asset_links)?;
    // A scan never deletes live files, only those of drafts whose document is gone.
    released.retain(|path| {
        attachment::find(&tx, path)
            .ok()
            .flatten()
            .is_some_and(|a| a.draft_id.is_some())
    });
    let released = attachment::release(project_root, &tx, &released)?;
    history::record(&tx, info, &old_ids)?;

    tx.commit()?;
    attachment::remove_files(project_root, &released);
    Ok(stats)
}

/// The third sign of a rename, checked last. A value that two deleted or two added files have says
/// nothing.
fn rename_by_page_id<'a>(
    tx: &Transaction<'_>,
    added: &mut Vec<&'a DiskDoc>,
    deleted: &mut BTreeMap<&str, &'a DbDoc>,
    renamed: &mut Vec<(&'a DiskDoc, &'a DbDoc)>,
) {
    if added.iter().all(|disk| disk.confluence_page_id.is_none()) {
        return;
    }
    let mut old: BTreeMap<String, Vec<&'a DbDoc>> = BTreeMap::new();
    for &db in deleted.values() {
        // The old value is in the last text of the document. A damaged one is no match.
        let Ok(text) = blobs::read_text(tx, &db.blob_hash) else {
            continue;
        };
        let Ok(rel_path) = RelPath::parse(&db.rel_path) else {
            continue;
        };
        if let Some(page) = parse_frontmatter(&text, &rel_path).confluence_page_id {
            old.entry(page).or_default().push(db);
        }
    }
    let mut new: BTreeMap<&str, usize> = BTreeMap::new();
    for page in added.iter().filter_map(|d| d.confluence_page_id.as_deref()) {
        *new.entry(page).or_default() += 1;
    }
    added.retain(|disk| {
        let Some(page) = disk.confluence_page_id.as_deref() else {
            return true;
        };
        match old.get(page).map(Vec::as_slice) {
            Some(&[db]) if new[page] == 1 => {
                deleted.remove(db.rel_path.as_str());
                renamed.push((disk, db));
                false
            }
            _ => true,
        }
    });
}

/// The ID of a file that comes back: the newest change of its path deleted a document with exactly
/// this content.
fn returned_id(tx: &Transaction<'_>, disk: &DiskDoc) -> Result<Option<String>> {
    Ok(history::deleted_at(tx, disk.rel_path.as_str())?
        .filter(|(_, hash)| *hash == disk.blob_hash)
        .map(|(id, _)| id))
}

/// Records changed and missing files of live attachments.
fn check_attachments(project_root: &Path, tx: &Transaction<'_>) -> Result<()> {
    for mut file in attachment::list(tx)? {
        if file.draft_id.is_some() {
            continue;
        }
        let Ok(path) = attachment::asset_path(project_root, &file.rel_path) else {
            continue;
        };
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !is_unreadable(project_root, &file.rel_path) {
                    attachment::delete_row(tx, &file.id)?;
                }
            }
            _ => {
                let Some(bytes) = attachment::read_asset(project_root, &file.rel_path) else {
                    continue;
                };
                let hash = blobs::hash_bytes(&bytes);
                if hash != file.blob_hash || !blobs::exists(tx, &hash)? {
                    file.blob_hash = blobs::put_file(tx, &bytes)?;
                    file.size_bytes = bytes.len() as i64;
                    attachment::insert(tx, &file)?;
                }
            }
        }
    }
    Ok(())
}

/// Keeps the history, the draft and the files of a document whose `id` was changed in the file.
fn follow_id(tx: &Transaction<'_>, old: &str, new: &str) -> Result<()> {
    for table in ["commit_changes", "document_drafts", "attachments"] {
        tx.execute(
            &format!("UPDATE OR IGNORE {table} SET document_id = ?1 WHERE document_id = ?2"),
            params![new, old],
        )?;
    }
    Ok(())
}

/// The draft follows a document that was moved outside the app. Its links are adjusted if the
/// level changed.
fn move_draft(
    tx: &Transaction<'_>,
    document_id: &str,
    new_rel: &RelPath,
    subproject_id: Option<&str>,
) -> Result<()> {
    let Some(found) = draft::of_document(tx, document_id)? else {
        return Ok(());
    };
    if found.version == 0 {
        return Ok(());
    }
    let content = links::rewrite(
        &found.content,
        &found.rel_path,
        new_rel.as_str(),
        &BTreeMap::new(),
    );
    let version = found.version + i64::from(content != found.content);
    tx.execute(
        "UPDATE OR IGNORE document_drafts
         SET rel_path = ?1, subproject_id = ?2, content = ?3, draft_hash = ?4, version = ?5
         WHERE draft_id = ?6",
        params![
            new_rel.as_str(),
            subproject_id,
            content,
            compute_blob_hash(&content),
            version,
            found.draft_id
        ],
    )?;
    Ok(())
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
            let subprojects = walk_subprojects(self.dir.path());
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
    fn updated_at_is_not_taken_from_the_file() {
        let dated = |body: &str| {
            format!(
                "---\ncreated_at: 2020-01-01T00:00:00.001Z\nupdated_at: 2099-01-01T00:00:00.001Z\n---\n{body}"
            )
        };
        let before = utc_now_rfc3339();
        let mut project = Project::new(&[("a.md", &dated("1"))]);
        assert_eq!(project.doc("a.md").created_at, "2020-01-01T00:00:00.001Z");
        let added = project.doc("a.md").updated_at;

        project.write("a.md", &dated("2"));
        project.scan();
        let scanned = project.doc("a.md").updated_at;
        let at = |s: &str| s.parse::<jiff::Timestamp>().unwrap();
        for stored in [added, scanned] {
            assert!(at(&stored) >= at(&before), "{stored}");
            assert!(!stored.starts_with("2099"), "{stored}");
        }
    }

    #[test]
    fn a_changed_id_takes_the_history_and_the_draft_with_it() {
        for typed in [false, true] {
            let mut project = Project::new(&[("a.md", "old")]);
            let doc = project.doc("a.md");
            let (draft, _) = draft::open_for_document(&mut project.conn, &doc, "old").unwrap();
            if typed {
                let change = serde_json::json!([3, [0, "!"]]);
                let author = CommitInfo::user("");
                draft::apply_changes(&mut project.conn, &draft.draft_id, 0, &[change], &author)
                    .unwrap();
            }
            let text = with_id(ID_A, "new");
            project.write("a.md", &text);
            project.scan();

            assert_eq!(project.doc("a.md").id, ID_A);
            let commits = history::list_commits(
                &project.conn,
                &history::CommitFilter {
                    document_id: Some(ID_A.to_string()),
                    ..Default::default()
                },
                50,
                None,
            )
            .unwrap();
            assert_eq!(commits.commits.len(), 2);

            let kept = draft::get(&project.conn, &draft.draft_id).unwrap();
            assert_eq!(kept.document_id.as_deref(), Some(ID_A));
            // Only a draft without changes takes over the new text.
            let expected = if typed { "old!" } else { text.as_str() };
            assert_eq!(kept.content, expected);
            let follows = kept.base_blob_hash == Some(compute_blob_hash(&text));
            assert_eq!(follows, !typed);
        }
    }

    fn with_page(page: &str, body: &str) -> String {
        format!("---\nconfluence_page_id: {page}\n---\n{body}")
    }

    /// The kinds of all changes of a document, newest first.
    fn kinds(project: &Project, id: &str) -> Vec<String> {
        let filter = history::CommitFilter {
            document_id: Some(id.to_string()),
            ..Default::default()
        };
        let page = history::list_commits(&project.conn, &filter, 50, None).unwrap();
        page.commits
            .iter()
            .flat_map(|c| history::changes_of(&project.conn, &c.hash).unwrap())
            .filter(|c| c.document_id.as_deref() == Some(id))
            .map(|c| c.change_kind)
            .collect()
    }

    #[test]
    fn a_moved_and_edited_file_keeps_its_id_and_draft_by_page_id() {
        let mut project = Project::new(&[("a.md", &with_page("123", "old"))]);
        let doc = project.doc("a.md");
        let (draft, _) = draft::open_for_document(&mut project.conn, &doc, "old").unwrap();
        project.remove("a.md");
        project.write("sub/b.md", &with_page("'123'", "new"));

        let stats = project.scan();
        assert_eq!((stats.renamed, stats.added, stats.deleted), (1, 0, 0));
        assert_eq!(project.doc("sub/b.md").id, doc.id);
        assert_eq!(kinds(&project, &doc.id), ["renamed", "added"]);
        let kept = draft::get(&project.conn, &draft.draft_id).unwrap();
        assert_eq!(kept.document_id, Some(doc.id));
    }

    #[test]
    fn a_page_id_that_is_not_unique_is_no_rename() {
        let (one, two) = (with_page("1", "one"), with_page("1", "two"));
        let (three, four) = (with_page("1", "three"), with_page("1", "four"));
        for (before, after) in [
            (vec![("a.md", &one), ("b.md", &two)], vec![("c.md", &three)]),
            (
                vec![("a.md", &one)],
                vec![("c.md", &three), ("d.md", &four)],
            ),
        ] {
            let mut project = Project::new(&[]);
            before
                .iter()
                .for_each(|(path, text)| project.write(path, text));
            project.scan();
            before.iter().for_each(|(path, _)| project.remove(path));
            after
                .iter()
                .for_each(|(path, text)| project.write(path, text));

            let stats = project.scan();
            assert_eq!(
                (stats.renamed, stats.added, stats.deleted),
                (0, after.len(), before.len())
            );
        }
    }

    #[test]
    fn the_page_id_is_checked_after_the_id_and_the_content() {
        let mut project = Project::new(&[
            ("a.md", &with_page("1", "same")),
            (
                "b.md",
                &format!("---\nid: {ID_A}\nconfluence_page_id: 2\n---\nb"),
            ),
        ]);
        let a = project.doc("a.md").id;
        project.remove("a.md");
        project.remove("b.md");
        // Each file has the page ID of the other document.
        project.write("c.md", &with_page("1", "same"));
        project.write(
            "d.md",
            &format!("---\nid: {ID_A}\nconfluence_page_id: 1\n---\nnew"),
        );
        assert_eq!(project.scan().renamed, 2);
        assert_eq!(project.doc("c.md").id, a);
        assert_eq!(project.doc("d.md").id, ID_A);
    }

    #[test]
    fn a_file_that_comes_back_unchanged_keeps_its_id_and_history() {
        let mut project = Project::new(&[("a.md", "text")]);
        let id = project.doc("a.md").id;
        // More than once, because the newest change of the path decides.
        for _ in 0..2 {
            project.remove("a.md");
            project.scan();
            project.write("a.md", "text");
            assert_eq!(project.scan().added, 1);
            assert_eq!(project.doc("a.md").id, id);
        }
        assert_eq!(
            kinds(&project, &id),
            ["added", "deleted", "added", "deleted", "added"]
        );
    }

    #[test]
    fn a_file_that_comes_back_different_or_elsewhere_is_a_new_document() {
        for (path, text) in [("a.md", "other"), ("b.md", "text")] {
            let mut project = Project::new(&[("a.md", "text")]);
            let id = project.doc("a.md").id;
            project.remove("a.md");
            project.scan();
            project.write(path, text);
            project.scan();
            assert_ne!(project.doc(path).id, id, "{path}");
        }
    }

    #[test]
    fn a_returning_file_does_not_take_an_id_that_is_in_use() {
        let mut project = Project::new(&[("a.md", "text")]);
        let id = project.doc("a.md").id;
        project.remove("a.md");
        project.scan();
        project.write("b.md", &with_id(&id, "b"));
        project.scan();
        assert_eq!(project.doc("b.md").id, id);

        project.write("a.md", "text");
        project.scan();
        assert_eq!(project.doc("b.md").id, id);
        assert_ne!(project.doc("a.md").id, id);
    }
}
