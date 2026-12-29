//! The one write path for live files.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use tempfile::NamedTempFile;
use uuid::Uuid;

use crate::{
    attachment::{self, Attachment, links::linked_assets},
    config::ProjectConfig,
    confluence::store,
    db::utc_now_rfc3339,
    discovery::ProjectHandle,
    document::{
        DocumentRecord, document::ensure_subproject_rows, document::is_case_variant_of_same_file,
        frontmatter::has_frontmatter_field, frontmatter::normalize_newlines,
        frontmatter::parse_frontmatter, frontmatter::set_frontmatter_field, list_documents,
    },
    error::{EngineError, Result},
    history::{self, Commit, CommitInfo, blobs},
    path::{RelPath, ensure_within_root},
};

pub enum Change {
    Create {
        rel_path: RelPath,
        content: String,
        id: Option<String>,
    },
    Update {
        document_id: String,
        content: String,
    },
    /// `content` is written as it is.
    Move {
        document_id: String,
        new_rel_path: RelPath,
        content: String,
    },
    Delete {
        document_id: String,
    },
}

/// An attachment that is written together with the documents.
pub struct AssetWrite {
    pub rel_path: String,
    pub bytes: Vec<u8>,
    pub filename: String,
    pub mime_type: String,
    pub document_id: Option<String>,
}

pub type Finish = Box<dyn FnOnce(&Connection, &Applied) -> Result<()> + Send>;

#[derive(Default)]
pub struct Extra {
    /// Revert and restore write old bytes without touching the frontmatter.
    pub raw: bool,
    pub assets: Vec<AssetWrite>,
    /// The draft that is being saved. It is deleted in the same transaction.
    pub saved_draft: Option<String>,
    /// Attachments to remove if nothing links to them.
    pub release: BTreeSet<String>,
    /// Drafts that a revert removes. They do not block the changes.
    pub discard_drafts: BTreeSet<String>,
    /// A folder that moves with its documents, so that its subprojects keep their IDs.
    pub moved_folder: Option<(RelPath, RelPath)>,
    /// Gets the position of the change whose path was refused, so that an error can name it.
    pub refused: Arc<OnceLock<usize>>,
    /// Runs last in the transaction, so that rows of a page are never without their document.
    pub finish: Option<Finish>,
}

pub struct Applied {
    pub commit: Option<Commit>,
    /// The documents after the changes, and the deleted ones as they were, in the same order.
    pub documents: Vec<DocumentRecord>,
    pub changed: bool,
}

pub fn apply_changes(
    project: &ProjectHandle,
    conn: &mut Connection,
    changes: Vec<Change>,
    info: &CommitInfo,
) -> Result<Option<Commit>> {
    let applied = apply(
        &project.root_dir,
        &project.config,
        conn,
        changes,
        info,
        Extra::default(),
    )?;
    Ok(applied.commit)
}

/// One document after planning.
struct Planned {
    old: Option<DocumentRecord>,
    new: Option<DocumentRecord>,
    content: Option<String>,
}

pub(crate) fn draft_blocks(
    conn: &Connection,
    document_id: &str,
    saved: Option<&str>,
) -> Result<bool> {
    let draft: Option<String> = conn
        .query_row(
            "SELECT draft_id FROM document_drafts WHERE document_id = ?1 AND version >= 1",
            [document_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(draft.is_some_and(|id| saved != Some(id.as_str())))
}

pub fn draft_exists_error(rel_path: &str) -> EngineError {
    let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    EngineError::DraftExists(format!("'{name}' has a draft. Save or discard it first."))
}

fn metadata(record: &mut DocumentRecord, rel: &RelPath, content: &str) {
    let fm = parse_frontmatter(content, rel);
    record.title = fm.title.unwrap_or_else(|| rel.file_stem().to_string());
    record.tags = fm.tags;
    record.hash = blobs::hash_bytes(content.as_bytes());
    if let Some(created_at) = fm.created_at {
        record.created_at = created_at;
    }
}

fn plan(
    conn: &Connection,
    current: &BTreeMap<String, DocumentRecord>,
    change: Change,
    extra: &Extra,
    now: &str,
) -> Result<Planned> {
    let find = |id: &str| {
        current
            .get(id)
            .cloned()
            .ok_or_else(|| EngineError::DocumentNotFound(id.to_string()))
    };
    let check_draft = |record: &DocumentRecord| {
        if draft_blocks(conn, &record.id, extra.saved_draft.as_deref())? {
            return Err(draft_exists_error(&record.rel_path));
        }
        Ok(())
    };
    Ok(match change {
        Change::Create {
            rel_path,
            content,
            id,
        } => {
            let id = id.unwrap_or_else(|| Uuid::new_v4().to_string());
            let content = if extra.raw {
                content
            } else {
                new_document_content(&content, &rel_path, &id)
            };
            let mut record = DocumentRecord {
                id,
                subproject_id: None,
                rel_path: rel_path.into_string(),
                title: String::new(),
                tags: Vec::new(),
                hash: String::new(),
                created_at: now.to_string(),
                updated_at: now.to_string(),
            };
            let rel = RelPath::parse(&record.rel_path)?;
            metadata(&mut record, &rel, &content);
            Planned {
                old: None,
                new: Some(record),
                content: Some(content),
            }
        }
        Change::Update {
            document_id,
            content,
        } => {
            let old = find(&document_id)?;
            check_draft(&old)?;
            let content = if extra.raw {
                content
            } else {
                normalize_newlines(&content)
            };
            if blobs::hash_bytes(content.as_bytes()) == old.hash {
                return Ok(Planned {
                    old: Some(old.clone()),
                    new: Some(old),
                    content: None,
                });
            }
            let rel = RelPath::parse(&old.rel_path)?;
            let mut record = old.clone();
            metadata(&mut record, &rel, &content);
            record.updated_at = now.to_string();
            Planned {
                old: Some(old),
                new: Some(record),
                content: Some(content),
            }
        }
        Change::Move {
            document_id,
            new_rel_path,
            content,
        } => {
            let old = find(&document_id)?;
            check_draft(&old)?;
            let mut record = old.clone();
            metadata(&mut record, &new_rel_path, &content);
            record.rel_path = new_rel_path.into_string();
            record.updated_at = now.to_string();
            Planned {
                old: Some(old),
                new: Some(record),
                content: Some(content),
            }
        }
        Change::Delete { document_id } => Planned {
            old: Some(find(&document_id)?),
            new: None,
            content: None,
        },
    })
}

/// Fills `id` of a new document.
fn new_document_content(content: &str, rel: &RelPath, id: &str) -> String {
    let content = normalize_newlines(content);
    let fm = parse_frontmatter(&content, rel);
    let mut out = content.clone();
    // A UUID was copied from another document, but any other `id` is the user's own.
    if fm.id.is_some() || !has_frontmatter_field(&content, "id") {
        out = set_frontmatter_field(&out, "id", id);
    }
    out
}

/// Checks the paths against the result of all changes together, so that two documents can swap.
fn check_paths(
    root: &Path,
    conn: &Connection,
    current: &BTreeMap<String, DocumentRecord>,
    planned: &[Planned],
    extra: &Extra,
) -> Result<()> {
    let vacated: Vec<PathBuf> = planned
        .iter()
        .filter_map(|p| match (&p.old, &p.new) {
            (Some(old), new) if new.as_ref().is_none_or(|n| n.rel_path != old.rel_path) => {
                Some(root.join(&old.rel_path))
            }
            _ => None,
        })
        .collect();
    let changed_ids: BTreeSet<&str> = planned
        .iter()
        .filter_map(|p| p.old.as_ref().or(p.new.as_ref()))
        .map(|d| d.id.as_str())
        .collect();
    let mut taken: BTreeSet<String> = current
        .values()
        .filter(|d| !changed_ids.contains(d.id.as_str()))
        .map(|d| d.rel_path.clone())
        .collect();

    let mut check = |p: &Planned| -> Result<()> {
        let Some(new) = &p.new else { return Ok(()) };
        let target = root.join(&new.rel_path);
        ensure_within_root(root, &target)?;
        let moved = p
            .old
            .as_ref()
            .is_none_or(|old| old.rel_path != new.rel_path);
        if moved {
            let vacates = vacated
                .iter()
                .any(|old| *old == target || is_case_variant_of_same_file(old, &target));
            if !vacates && std::fs::symlink_metadata(&target).is_ok() {
                return Err(EngineError::already_exists_in(root, &new.rel_path));
            }
            let draft: Option<String> = conn
                .query_row(
                    "SELECT draft_id FROM document_drafts
                         WHERE rel_path = ?1 AND document_id IS NULL",
                    [&new.rel_path],
                    |row| row.get(0),
                )
                .optional()?;
            if draft.is_some_and(|id| extra.saved_draft.as_deref() != Some(id.as_str())) {
                return Err(EngineError::AlreadyExists(format!(
                    "a draft of a new document already uses '{}'",
                    new.rel_path
                )));
            }
        }
        if !taken.insert(new.rel_path.clone()) {
            let mut err = EngineError::already_exists_in(root, &new.rel_path);
            if !target.exists()
                && let EngineError::AlreadyExists(message) = &mut err
            {
                message.push_str(". The file is no longer on disk. Click Rescan and try again.");
            }
            return Err(err);
        }
        Ok(())
    };
    for (index, p) in planned.iter().enumerate() {
        check(p).inspect_err(|_| {
            let _ = extra.refused.set(index);
        })?;
    }
    Ok(())
}

struct Pending {
    target: PathBuf,
    temp: NamedTempFile,
    previous: Option<Vec<u8>>,
}

fn io_at(path: &Path, err: std::io::Error) -> EngineError {
    EngineError::io_path(path.display().to_string(), err)
}

fn temp_for(root: &Path, target: PathBuf, bytes: &[u8], undo: &mut Undo) -> Result<Pending> {
    let parent = target.parent().unwrap_or(root);
    undo.create_folders(root, parent)?;
    ensure_within_root(root, parent)?;
    let mut temp = NamedTempFile::new_in(parent).map_err(|e| io_at(parent, e))?;
    temp.write_all(bytes).map_err(|e| io_at(&target, e))?;
    temp.as_file().sync_all().map_err(|e| io_at(&target, e))?;
    let previous = match std::fs::read(&target) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(io_at(&target, e)),
    };
    Ok(Pending {
        target,
        temp,
        previous,
    })
}

/// What was changed on disk, to put it back after a failure.
#[derive(Default)]
struct Undo {
    /// Paths with the bytes they had before, or `None` if they did not exist.
    steps: Vec<(PathBuf, Option<Vec<u8>>)>,
    /// New folders, outermost first.
    folders: Vec<PathBuf>,
}

impl Undo {
    fn create_folders(&mut self, root: &Path, folder: &Path) -> Result<()> {
        let mut missing: Vec<PathBuf> = folder
            .ancestors()
            .take_while(|path| *path != root && !path.exists())
            .map(Path::to_path_buf)
            .collect();
        missing.reverse();
        self.folders.append(&mut missing);
        std::fs::create_dir_all(folder).map_err(|e| io_at(folder, e))
    }

    fn remove(&mut self, path: &Path) -> Result<()> {
        let previous = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(io_at(path, e)),
        };
        std::fs::remove_file(path).map_err(|e| io_at(path, e))?;
        self.steps.push((path.to_path_buf(), Some(previous)));
        Ok(())
    }

    fn write(&mut self, write: Pending) -> Result<()> {
        write
            .temp
            .persist(&write.target)
            .map_err(|e| io_at(&write.target, e.error))?;
        self.steps.push((write.target, write.previous));
        Ok(())
    }

    fn run(self) {
        for (path, previous) in self.steps.into_iter().rev() {
            let result = match previous {
                Some(bytes) => std::fs::write(&path, bytes),
                None => std::fs::remove_file(&path),
            };
            if let Err(err) = result {
                tracing::error!(path = %path.display(), error = %err, "could not restore a file");
            }
        }
        // The next scan would show them as subprojects. Only empty folders are removed.
        for folder in self.folders.iter().rev() {
            let _ = std::fs::remove_dir(folder);
        }
    }
}

/// Applies the changes to rows, files and history in one transaction. A crash before the commit
/// leaves new files with old rows, which the next scan records as an outside change.
pub fn apply(
    root: &Path,
    config: &ProjectConfig,
    conn: &mut Connection,
    changes: Vec<Change>,
    info: &CommitInfo,
    extra: Extra,
) -> Result<Applied> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut undo = Undo::default();
    match apply_in(root, config, &tx, &mut undo, changes, info, extra) {
        Ok((applied, released)) => match tx.commit() {
            Ok(()) => {
                attachment::remove_files(root, &released);
                Ok(applied)
            }
            Err(err) => {
                undo.run();
                Err(err.into())
            }
        },
        Err(err) => {
            undo.run();
            Err(err)
        }
    }
}

fn apply_in(
    root: &Path,
    config: &ProjectConfig,
    tx: &Transaction<'_>,
    undo: &mut Undo,
    changes: Vec<Change>,
    info: &CommitInfo,
    extra: Extra,
) -> Result<(Applied, Vec<String>)> {
    let now = utc_now_rfc3339();
    let current: BTreeMap<String, DocumentRecord> = list_documents(tx, None, true)?
        .into_iter()
        .map(|d| (d.id.clone(), d))
        .collect();
    let old_ids = history::document_ids(tx)?;
    // Before the checks, so that these drafts neither lock a document nor take a path.
    let mut release = extra.release.clone();
    for draft_id in &extra.discard_drafts {
        let draft = crate::draft::get(tx, draft_id)?;
        release.extend(attachment::files_of_draft(
            tx,
            draft_id,
            &draft.content,
            &draft.rel_path,
        )?);
        tx.execute(
            "DELETE FROM document_drafts WHERE draft_id = ?1",
            [draft_id],
        )?;
    }
    let mut planned = Vec::with_capacity(changes.len());
    for change in changes {
        planned.push(plan(tx, &current, change, &extra, &now)?);
    }
    check_paths(root, tx, &current, &planned, &extra)?;

    // Every temporary file is written before the first live file changes.
    let mut writes = Vec::new();
    let mut removals = Vec::new();
    let mut links = BTreeMap::new();
    let mut texts = Vec::new();
    for p in &planned {
        let old_rel = p.old.as_ref().map(|d| d.rel_path.as_str());
        let new_rel = p.new.as_ref().map(|d| d.rel_path.as_str());
        if let Some(old) = &p.old
            && (p.content.is_some() || p.new.is_none())
        {
            let path = root.join(&old.rel_path);
            ensure_within_root(root, &path)?;
            let text = match std::fs::read_to_string(&path) {
                Ok(text) => Some(text),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && p.new.is_none() => None,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(EngineError::DocumentNotFound(old.rel_path.clone()));
                }
                Err(e) => return Err(io_at(&path, e)),
            };
            if let Some(text) = text {
                release.extend(linked_assets(&text, &old.rel_path));
            }
        }
        if old_rel != new_rel
            && let Some(old_rel) = old_rel
        {
            removals.push((root.join(old_rel), new_rel.map(|n| root.join(n))));
        }
        if let (Some(new), Some(content)) = (&p.new, &p.content) {
            writes.push(temp_for(
                root,
                root.join(&new.rel_path),
                content.as_bytes(),
                undo,
            )?);
            for link in linked_assets(content, &new.rel_path) {
                links.insert(link, new.id.clone());
            }
            texts.push((content, p.old.as_ref().map(|d| d.hash.as_str())));
        }
    }
    for asset in &extra.assets {
        let target = attachment::asset_path(root, &asset.rel_path)?;
        let write = temp_for(root, target, &asset.bytes, undo)?;
        // A file without a row is not in the history, so replacing it would lose it.
        if write.previous.as_ref().is_some_and(|b| *b != asset.bytes)
            && attachment::find(tx, &asset.rel_path)?.is_none()
        {
            return Err(EngineError::already_exists_in(root, &asset.rel_path));
        }
        writes.push(write);
    }

    for (text, replaced) in texts {
        blobs::put_text(tx, text, replaced)?;
    }
    // Deleted and moved rows go first, so that paths can be swapped.
    for p in &planned {
        if let Some(old) = &p.old
            && p.new.as_ref().is_none_or(|n| n.rel_path != old.rel_path)
        {
            tx.execute("DELETE FROM documents WHERE id = ?1", [&old.id])?;
        }
    }
    if let Some((old, new)) = &extra.moved_folder {
        tx.execute(
            "UPDATE subprojects
             SET relative_path = ?2 || substr(relative_path, length(?1) + 1), updated_at = ?3
             WHERE relative_path = ?1 OR substr(relative_path, 1, length(?1) + 1) = ?1 || '/'",
            params![old.as_str(), new.as_str(), now],
        )?;
    }
    let mut documents = Vec::new();
    let mut changed = false;
    for p in &mut planned {
        let Some(new) = &mut p.new else {
            let old = p.old.clone().expect("a delete has an old document");
            release.extend(delete_draft_of(tx, &old.id)?);
            store::delete_page(tx, &old.id)?;
            changed = true;
            documents.push(old);
            continue;
        };
        if let Some(content) = &p.content {
            changed = true;
            let rel = RelPath::parse(&new.rel_path)?;
            new.subproject_id = match rel.parent() {
                Some(parent) => ensure_subproject_rows(tx, config, &parent, &now)?,
                None => None,
            };
            tx.execute(
                "INSERT INTO documents (id, subproject_id, rel_path, title, blob_hash, tags_json,
                                        created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(id) DO UPDATE SET subproject_id = excluded.subproject_id,
                     rel_path = excluded.rel_path, title = excluded.title,
                     blob_hash = excluded.blob_hash, tags_json = excluded.tags_json,
                     created_at = excluded.created_at, updated_at = excluded.updated_at",
                params![
                    new.id,
                    new.subproject_id,
                    new.rel_path,
                    new.title,
                    new.hash,
                    serde_json::to_string(&new.tags).unwrap_or_else(|_| "[]".to_string()),
                    new.created_at,
                    new.updated_at
                ],
            )?;
            crate::draft::refresh_unchanged(tx, new, content)?;
        }
        documents.push(new.clone());
    }

    // A case-only rename names one file twice, so the old name has to go first.
    let mut later = Vec::new();
    for (old, new) in removals {
        match &new {
            Some(new) if is_case_variant_of_same_file(&old, new) => undo.remove(&old)?,
            _ => later.push(old),
        }
    }
    let targets: BTreeSet<PathBuf> = writes.iter().map(|w| w.target.clone()).collect();
    for write in writes {
        undo.write(write)?;
    }
    for old in later {
        if !targets.contains(&old) {
            undo.remove(&old)?;
        }
    }

    if let Some(draft_id) = &extra.saved_draft {
        let owned: Vec<String> = tx
            .prepare("SELECT rel_path FROM attachments WHERE draft_id = ?1")?
            .query_map([draft_id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        release.extend(owned);
        tx.execute(
            "DELETE FROM document_drafts WHERE draft_id = ?1",
            [draft_id],
        )?;
    }
    for asset in extra.assets {
        let existing = attachment::find(tx, &asset.rel_path)?;
        let blob_hash = blobs::put_file(tx, &asset.bytes)?;
        attachment::insert(
            tx,
            &Attachment {
                id: existing
                    .as_ref()
                    .map_or_else(|| Uuid::new_v4().to_string(), |a| a.id.clone()),
                document_id: asset
                    .document_id
                    .or_else(|| links.get(&asset.rel_path).cloned()),
                // A file that a draft owns stays its own until a live document links to it.
                draft_id: existing.and_then(|a| a.draft_id),
                rel_path: asset.rel_path,
                filename: asset.filename,
                mime_type: asset.mime_type,
                size_bytes: asset.bytes.len() as i64,
                blob_hash,
            },
        )?;
    }
    attachment::adopt(root, tx, &links)?;
    let released = attachment::release(root, tx, &release)?;
    let commit = history::record(tx, info, &old_ids)?;
    let applied = Applied {
        commit,
        documents,
        changed,
    };
    if let Some(finish) = extra.finish {
        finish(tx, &applied)?;
    }
    Ok((applied, released))
}

/// Deletes the draft of a deleted document and returns the files to check.
pub fn delete_draft_of(conn: &Connection, document_id: &str) -> Result<BTreeSet<String>> {
    let draft = conn
        .query_row(
            "SELECT draft_id, content, rel_path FROM document_drafts WHERE document_id = ?1",
            [document_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((draft_id, content, rel_path)) = draft else {
        return Ok(BTreeSet::new());
    };
    let files = attachment::files_of_draft(conn, &draft_id, &content, &rel_path)?;
    conn.execute(
        "DELETE FROM document_drafts WHERE draft_id = ?1",
        [draft_id],
    )?;
    Ok(files)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::db::open_project_db;

    struct Project {
        dir: tempfile::TempDir,
        conn: Connection,
        config: ProjectConfig,
    }

    impl Project {
        fn new(paths: &[&str]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let conn = open_project_db(dir.path()).unwrap();
            let config = serde_json::from_str(r#"{"name":"P"}"#).unwrap();
            let mut project = Self { dir, conn, config };
            let create = |path: &&str| Change::Create {
                rel_path: RelPath::parse_doc(path).unwrap(),
                content: format!("text of {path}"),
                id: None,
            };
            project.apply(paths.iter().map(create).collect()).unwrap();
            project
        }

        fn apply(&mut self, changes: Vec<Change>) -> Result<Applied> {
            let info = CommitInfo::user("");
            apply(
                self.dir.path(),
                &self.config,
                &mut self.conn,
                changes,
                &info,
                Extra::default(),
            )
        }

        fn id(&self, path: &str) -> String {
            history::document_ids(&self.conn).unwrap()[path].clone()
        }

        fn update(&self, path: &str) -> Change {
            Change::Update {
                document_id: self.id(path),
                content: "new".to_string(),
            }
        }

        fn rename(&self, from: &str, to: &str) -> Change {
            Change::Move {
                document_id: self.id(from),
                new_rel_path: RelPath::parse_doc(to).unwrap(),
                content: self.read(from),
            }
        }

        fn read(&self, path: &str) -> String {
            fs::read_to_string(self.dir.path().join(path)).unwrap()
        }

        /// The rows, the text of their files, and `HEAD`.
        fn state(&self) -> (Vec<(String, String, String)>, Option<String>) {
            let docs = list_documents(&self.conn, None, true).unwrap();
            let docs = docs.into_iter().map(|d| {
                let text = self.read(&d.rel_path);
                assert_eq!(d.hash, blobs::hash_bytes(text.as_bytes()));
                (d.id, d.rel_path, text)
            });
            (docs.collect(), history::head(&self.conn).unwrap())
        }
    }

    #[test]
    fn several_changes_are_one_commit() {
        let mut p = Project::new(&["a.md", "b.md", "c.md"]);
        let changes = vec![
            p.update("a.md"),
            Change::Delete {
                document_id: p.id("b.md"),
            },
            p.rename("c.md", "x/c.md"),
        ];
        let commit = p.apply(changes).unwrap().commit.unwrap();
        assert_eq!(commit.summary, "3 files changed");
        let kinds: Vec<_> = history::changes_of(&p.conn, &commit.hash)
            .unwrap()
            .into_iter()
            .map(|c| (c.path, c.change_kind))
            .collect();
        let expected = [
            ("a.md", "modified"),
            ("b.md", "deleted"),
            ("x/c.md", "renamed"),
        ];
        assert_eq!(kinds, expected.map(|(a, b)| (a.to_string(), b.to_string())));
        assert_eq!(p.state().0.len(), 2);
    }

    #[test]
    fn paths_are_checked_against_the_result_of_all_changes() {
        let mut p = Project::new(&["a.md", "b.md", "c.md"]);
        let (a, b) = (p.id("a.md"), p.id("b.md"));
        p.apply(vec![p.rename("a.md", "b.md"), p.rename("b.md", "a.md")])
            .unwrap();
        assert_eq!((p.id("b.md"), p.id("a.md")), (a, b));
        assert_eq!(p.read("b.md"), p.state().0[1].2);

        let before = p.state();
        for changes in [
            vec![p.update("a.md"), p.rename("b.md", "c.md")],
            vec![p.rename("a.md", "new.md"), p.rename("b.md", "new.md")],
            vec![
                p.update("a.md"),
                Change::Update {
                    document_id: "unknown".to_string(),
                    content: String::new(),
                },
            ],
        ] {
            assert!(p.apply(changes).is_err());
            assert_eq!(p.state(), before);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_failure_halfway_puts_every_file_back() {
        use std::os::unix::fs::PermissionsExt;

        let mut p = Project::new(&["a.md", "b.md", "locked/c.md"]);
        let before = p.state();
        let changes = vec![
            p.update("a.md"),
            p.rename("b.md", "moved.md"),
            Change::Delete {
                document_id: p.id("locked/c.md"),
            },
        ];
        let folder = p.dir.path().join("locked");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
        // Root can write everywhere.
        let writable = fs::write(folder.join("probe"), "").is_ok();
        let result = p.apply(changes);
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        if !writable {
            assert!(result.is_err());
            assert_eq!(p.state(), before);
            assert!(!p.dir.path().join("moved.md").exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_failure_leaves_no_new_folder() {
        use std::os::unix::fs::PermissionsExt;

        let mut p = Project::new(&["a.md", "locked/b.md"]);
        let before = p.state();
        let changes = vec![
            p.rename("a.md", "new/deep/a.md"),
            Change::Delete {
                document_id: p.id("locked/b.md"),
            },
        ];
        let folder = p.dir.path().join("locked");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
        // Root can write everywhere.
        let writable = fs::write(folder.join("probe"), "").is_ok();
        let result = p.apply(changes);
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        if !writable {
            assert!(result.is_err());
            assert_eq!(p.state(), before);
            // The next scan would show it as a new subproject.
            assert!(!p.dir.path().join("new").exists());
        }
    }
}
