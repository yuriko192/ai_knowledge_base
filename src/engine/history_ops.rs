//! Project history, document history, restore and revert.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, params};
use serde::Serialize;
use uuid::Uuid;

use super::{KnowledgeEngine, with_db};
use crate::{
    attachment::{
        self,
        links::{self, linked_assets},
    },
    discovery::ProjectHandle,
    document::{
        DocumentRecord, DocumentWithContent,
        changes::{self, AssetWrite, Change, Extra},
        list_documents, resolve_document_row, sync_document,
    },
    draft::{self, session::CloseReason},
    error::{EngineError, Result, StaleReason},
    history::{
        self, AuthorType, Commit, CommitChange, CommitFilter, CommitInfo, CommitPage, blobs, diff,
        trees,
    },
    path::{RESERVED_ASSETS_DIR, RelPath},
};

/// One changed file of a commit, or of the difference between two commits.
#[derive(Debug, Clone, Serialize)]
pub struct FileChange {
    #[serde(flatten)]
    pub change: CommitChange,
    /// Left out unless it was asked for, and for files that are not text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<Vec<Vec<diff::Row>>>,
    /// The sizes in bytes of an attachment before and after.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_size: Option<u64>,
    /// Set if one of the versions cannot be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CommitDetail {
    pub commit: Commit,
    pub changes: Vec<FileChange>,
    pub is_head: bool,
    pub head: String,
}

/// What a revert would do.
#[derive(Debug, Clone, Default, Serialize)]
pub struct RevertPreview {
    pub changed: usize,
    pub moved: usize,
    pub created: usize,
    pub deleted: usize,
    /// Documents and attachments that the revert writes or removes.
    pub files: Vec<RevertFile>,
    /// Drafts that the revert removes.
    pub drafts: Vec<RevertDraft>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RevertFile {
    /// What happens to the file.
    pub action: &'static str,
    pub path: String,
    /// `None` for an attachment.
    pub document_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RevertDraft {
    pub draft_id: String,
    pub path: String,
}

impl RevertPreview {
    fn file(&mut self, action: &'static str, path: &str, document_id: Option<&str>) {
        self.files.push(RevertFile {
            action,
            path: path.to_string(),
            document_id: document_id.map(str::to_string),
        });
    }
}

fn is_asset(path: &str) -> bool {
    path.strip_prefix(RESERVED_ASSETS_DIR)
        .is_some_and(|rest| rest.starts_with('/'))
}

fn lines_of(conn: &Connection, change: &mut FileChange) {
    let text = |hash: &Option<String>| -> Result<String> {
        hash.as_deref()
            .map_or_else(|| Ok(String::new()), |hash| blobs::read_text(conn, hash))
    };
    let both = text(&change.change.old_blob_hash)
        .and_then(|old| Ok((old, text(&change.change.new_blob_hash)?)));
    match both {
        Ok((old, new)) => change.diff = Some(diff::side_by_side(&old, &new)),
        Err(err) => change.error = Some(err.to_string()),
    }
}

fn sizes_of(conn: &Connection, change: &mut FileChange) -> Result<()> {
    let size = |hash: &Option<String>| -> Result<Option<u64>> {
        hash.as_deref()
            .map_or(Ok(None), |hash| blobs::size(conn, hash))
    };
    change.old_size = size(&change.change.old_blob_hash)?;
    change.new_size = size(&change.change.new_blob_hash)?;
    Ok(())
}

/// The changes between two commits, matched by path.
fn between(conn: &Connection, base: &Commit, commit: &Commit) -> Result<Vec<CommitChange>> {
    let paths = trees::diff(conn, Some(&base.root_tree), Some(&commit.root_tree))?;
    Ok(paths
        .into_iter()
        .map(|d| CommitChange {
            document_id: None,
            change_kind: match (&d.old, &d.new) {
                (None, _) => "added",
                (_, None) => "deleted",
                _ => "modified",
            }
            .to_string(),
            path: d.path,
            old_path: None,
            old_blob_hash: d.old,
            new_blob_hash: d.new,
        })
        .collect())
}

/// A commit with the files that it changed.
#[derive(Debug, Clone)]
pub struct LogEntry {
    pub commit: Commit,
    pub changes: Vec<CommitChange>,
}

/// The part of a unified diff that belongs to one file.
fn unified(conn: &Connection, commit: &Commit, change: &CommitChange) -> Result<String> {
    let old_path = change.old_path.as_deref().unwrap_or(&change.path);
    if is_asset(&change.path) {
        let size = |hash: &Option<String>| -> Result<String> {
            let size = match hash {
                Some(hash) => blobs::size(conn, hash)?,
                None => None,
            };
            Ok(size.map_or_else(|| "none".to_string(), |size| format!("{size} bytes")))
        };
        return Ok(format!(
            "Attachment {}: {} before, {} after\n",
            change.path,
            size(&change.old_blob_hash)?,
            size(&change.new_blob_hash)?
        ));
    }
    // Users and agents choose their summaries, so the summary alone does not identify the import.
    if commit.parents.is_empty() && commit.author_type == AuthorType::ExternalFs.as_str() {
        return Ok(format!("Added {}\n", change.path));
    }
    let side = |hash: &Option<String>, prefix: &str, path: &str| match hash {
        Some(_) => format!("{prefix}/{path}"),
        None => "/dev/null".to_string(),
    };
    let header = format!(
        "--- {}\n+++ {}\n",
        side(&change.old_blob_hash, "a", old_path),
        side(&change.new_blob_hash, "b", &change.path)
    );
    let text = |hash: &Option<String>| -> Result<String> {
        hash.as_deref()
            .map_or_else(|| Ok(String::new()), |hash| blobs::read_text(conn, hash))
    };
    let both = text(&change.old_blob_hash).and_then(|old| Ok((old, text(&change.new_blob_hash)?)));
    Ok(match both {
        Ok((old, new)) => {
            let patch = diffy::create_patch(&old, &new).to_string();
            let hunks = patch.find("\n@@").map_or("", |at| &patch[at + 1..]);
            format!("{header}{hunks}")
        }
        // The other files can still be shown.
        Err(err) => format!("{header}This version cannot be read: {err}\n"),
    })
}

struct RevertPlan {
    changes: Vec<Change>,
    extra: Extra,
    preview: RevertPreview,
}

/// Compares the state of a commit with the current rows. Only the old versions that differ from
/// them are read, all before anything is written, so that a damaged one changes nothing.
fn plan_revert(conn: &Connection, target: &Commit) -> Result<RevertPlan> {
    let files = trees::flatten(conn, &target.root_tree)?;
    let read = |path: &str, hash: &str| {
        blobs::read(conn, hash).map_err(|err| {
            EngineError::BlobIntegrityError(format!("'{path}' cannot be restored. {err}"))
        })
    };
    let read_text = |path: &str, hash: &str| {
        String::from_utf8(read(path, hash)?).map_err(|_| {
            EngineError::BlobIntegrityError(format!("'{path}' cannot be restored. It is not text."))
        })
    };
    let current: Vec<DocumentRecord> = list_documents(conn, None, true)?;
    let by_path: BTreeMap<&str, &DocumentRecord> =
        current.iter().map(|d| (d.rel_path.as_str(), d)).collect();
    let by_id: BTreeMap<&str, &DocumentRecord> =
        current.iter().map(|d| (d.id.as_str(), d)).collect();
    let paths: Vec<&str> = files
        .keys()
        .map(String::as_str)
        .filter(|p| !is_asset(p))
        .collect();
    let ids = history::ids_at(conn, &target.hash, &paths)?;

    let mut used = BTreeSet::new();
    let mut plan = RevertPlan {
        changes: Vec::new(),
        extra: Extra {
            raw: true,
            ..Extra::default()
        },
        preview: RevertPreview::default(),
    };
    let mut affected = Vec::new();
    for path in paths {
        let hash = &files[path];
        let rel = RelPath::parse(path)?;
        let mut content = None;
        let id = match ids
            .get(path)
            .cloned()
            .or_else(|| by_path.get(path).map(|d| d.id.clone()))
        {
            Some(id) => Some(id),
            None => {
                let text = read_text(path, hash)?;
                let id = crate::document::parse_frontmatter(&text, &rel).id;
                content = Some(text);
                id
            }
        }
        .filter(|id| !used.contains(id))
        .unwrap_or_else(|| Uuid::new_v4().to_string());
        used.insert(id.clone());

        let doc = by_id.get(id.as_str()).copied();
        if doc.is_some_and(|d| d.rel_path == rel.as_str() && &d.hash == hash) {
            continue;
        }
        let content = match content {
            Some(text) => text,
            None => read_text(path, hash)?,
        };
        match doc {
            Some(doc) if doc.rel_path == rel.as_str() => {
                plan.preview.changed += 1;
                plan.preview.file("changed", path, Some(&id));
                affected.push(doc);
                plan.changes.push(Change::Update {
                    document_id: id,
                    content,
                });
            }
            Some(doc) => {
                plan.preview.moved += 1;
                plan.preview.file("moved back", path, Some(&id));
                affected.push(doc);
                plan.changes.push(Change::Move {
                    document_id: id,
                    new_rel_path: rel,
                    content,
                });
            }
            None => {
                plan.preview.created += 1;
                plan.preview.file("created again", path, Some(&id));
                plan.changes.push(Change::Create {
                    rel_path: rel,
                    content,
                    id: Some(id),
                });
            }
        }
    }
    for doc in &current {
        if !used.contains(&doc.id) {
            plan.preview.deleted += 1;
            plan.preview.file("deleted", &doc.rel_path, Some(&doc.id));
            affected.push(doc);
            plan.changes.push(Change::Delete {
                document_id: doc.id.clone(),
            });
        }
    }
    for doc in affected {
        if let Some(draft) = draft::of_document(conn, &doc.id)?
            && draft.version >= 1
        {
            plan.preview.drafts.push(RevertDraft {
                draft_id: draft.draft_id.clone(),
                path: doc.rel_path.clone(),
            });
            plan.extra.discard_drafts.insert(draft.draft_id);
        }
    }
    // A draft of a new document also goes if the revert puts a document on its path.
    let targets: BTreeSet<&str> = plan
        .changes
        .iter()
        .filter_map(|change| match change {
            Change::Create { rel_path, .. } => Some(rel_path.as_str()),
            Change::Move { new_rel_path, .. } => Some(new_rel_path.as_str()),
            _ => None,
        })
        .collect();
    for draft in draft::list_visible(conn)? {
        if draft.document_id.is_none() && targets.contains(draft.rel_path.as_str()) {
            plan.preview.drafts.push(RevertDraft {
                draft_id: draft.draft_id.clone(),
                path: draft.rel_path,
            });
            plan.extra.discard_drafts.insert(draft.draft_id);
        }
    }

    let live = attachment::list(conn)?;
    for (path, hash) in files.iter().filter(|(path, _)| is_asset(path)) {
        let existing = live.iter().find(|a| &a.rel_path == path);
        if existing.is_some_and(|a| a.draft_id.is_none() && &a.blob_hash == hash) {
            continue;
        }
        let bytes = read(path, hash)?;
        plan.preview.file("restored", path, None);
        let filename = existing.map_or_else(
            || path.rsplit('/').next().unwrap_or(path).to_string(),
            |a| a.filename.clone(),
        );
        plan.extra.assets.push(AssetWrite {
            rel_path: path.clone(),
            mime_type: attachment::mime_type(&bytes, &filename).to_string(),
            filename,
            bytes,
            document_id: existing.and_then(|a| a.document_id.clone()),
        });
    }
    plan.extra.release = live
        .into_iter()
        .filter(|a| a.draft_id.is_none() && !files.contains_key(&a.rel_path))
        .map(|a| a.rel_path)
        .collect();
    for path in &plan.extra.release {
        plan.preview
            .file("removed if nothing links to it", path, None);
    }
    Ok(plan)
}

/// The drafts that a restore removes: the one of the document, and for a deleted document also a
/// draft of a new document on the path that the restore fills.
fn drafts_of_restore(
    conn: &Connection,
    id: &str,
    current: Option<&DocumentRecord>,
    target: &str,
) -> Result<Vec<draft::Draft>> {
    let mut drafts: Vec<_> = draft::of_document(conn, id)?
        .filter(|d| d.version >= 1)
        .into_iter()
        .collect();
    if current.is_none() {
        drafts.extend(
            draft::list_visible(conn)?
                .into_iter()
                .filter(|d| d.document_id.is_none() && d.rel_path == target),
        );
    }
    Ok(drafts)
}

/// The attachments that an old text needs and that are not on disk.
fn missing_assets(
    handle: &ProjectHandle,
    conn: &Connection,
    content: &str,
    doc_path: &str,
    commit: &str,
) -> Result<Vec<AssetWrite>> {
    let tree = trees::flatten(conn, &history::get_commit(conn, commit)?.root_tree)?;
    let mut out = Vec::new();
    for rel_path in linked_assets(content, doc_path) {
        if attachment::asset_path(&handle.root_dir, &rel_path)?.exists() {
            continue;
        }
        let hash = match tree.get(&rel_path) {
            Some(hash) => Some(hash.clone()),
            None => conn
                .query_row(
                    "SELECT COALESCE(cc.new_blob_hash, cc.old_blob_hash) FROM commit_changes cc
                     JOIN commits c ON c.commit_hash = cc.commit_hash
                     WHERE cc.path = ?1 ORDER BY c.rowid DESC LIMIT 1",
                    params![rel_path],
                    |row| row.get::<_, Option<String>>(0),
                )
                .unwrap_or(None),
        };
        let Some(hash) = hash else { continue };
        let bytes = blobs::read(conn, &hash)?;
        let filename = rel_path.rsplit('/').next().unwrap_or(&rel_path).to_string();
        out.push(AssetWrite {
            mime_type: attachment::mime_type(&bytes, &filename).to_string(),
            rel_path,
            filename,
            bytes,
            document_id: None,
        });
    }
    Ok(out)
}

impl KnowledgeEngine {
    pub async fn list_commits(
        &self,
        slug: &str,
        filter: CommitFilter,
        limit: usize,
        cursor: Option<&str>,
    ) -> Result<CommitPage> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            history::list_commits(conn, &filter, limit, cursor)
        })
        .await
    }

    /// Like `list_commits`, with the changed files of each commit.
    pub async fn commit_log(
        &self,
        slug: &str,
        filter: CommitFilter,
        limit: usize,
        cursor: Option<&str>,
    ) -> Result<(Vec<LogEntry>, Option<String>)> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let page = history::list_commits(conn, &filter, limit, cursor)?;
            let entries = page
                .commits
                .into_iter()
                .map(|commit| {
                    let changes = history::changes_of(conn, &commit.hash)?;
                    Ok(LogEntry { commit, changes })
                })
                .collect::<Result<_>>()?;
            Ok((entries, page.next_cursor))
        })
        .await
    }

    /// The ID of a document that may be deleted, named by its ID or its last path.
    pub async fn history_document_id(&self, slug: &str, reference: &str) -> Result<String> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            match resolve_document_row(conn, reference) {
                Ok(doc) => return Ok(doc.id),
                Err(EngineError::DocumentNotFound(_)) => {}
                Err(err) => return Err(err),
            }
            if let Some((id, _)) = history::deleted_at(conn, reference)? {
                return Ok(id);
            }
            let filter = CommitFilter {
                document_id: Some(reference.to_string()),
                ..CommitFilter::default()
            };
            if history::list_commits(conn, &filter, 1, None)?
                .commits
                .is_empty()
            {
                return Err(EngineError::DocumentNotFound(reference.to_string()));
            }
            Ok(reference.to_string())
        })
        .await
    }

    /// The changes of a commit as a unified diff, limited to the files that `wanted` selects.
    pub async fn commit_diff(
        &self,
        slug: &str,
        hash: &str,
        wanted: impl Fn(&CommitChange) -> bool + Send,
    ) -> Result<(Commit, String)> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let commit = history::get_commit(conn, hash)?;
            let mut text = String::new();
            for change in history::changes_of(conn, hash)? {
                if wanted(&change) {
                    text.push_str(&unified(conn, &commit, &change)?);
                }
            }
            Ok((commit, text))
        })
        .await
    }

    pub async fn has_lost_history(&self, slug: &str) -> Result<bool> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| history::has_lost_history(conn)).await
    }

    /// The changes of a commit, or its difference to `base`. `diff_of` selects the files whose
    /// lines are included.
    pub async fn commit_detail(
        &self,
        slug: &str,
        hash: &str,
        base: Option<&str>,
        diff_of: impl Fn(usize, &CommitChange) -> bool + Send,
    ) -> Result<CommitDetail> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let commit = history::get_commit(conn, hash)?;
            let changes = match base {
                Some(base) => between(conn, &history::get_commit(conn, base)?, &commit)?,
                None => history::changes_of(conn, hash)?,
            };
            let changes = changes
                .into_iter()
                .enumerate()
                .map(|(index, change)| {
                    let asset = is_asset(&change.path);
                    let wanted = diff_of(index, &change) && !asset;
                    let mut change = FileChange {
                        change,
                        diff: None,
                        old_size: None,
                        new_size: None,
                        error: None,
                    };
                    if asset {
                        sizes_of(conn, &mut change)?;
                    }
                    if wanted {
                        lines_of(conn, &mut change);
                    }
                    Ok(change)
                })
                .collect::<Result<_>>()?;
            let head = history::head(conn)?.unwrap_or_default();
            Ok(CommitDetail {
                is_head: head == commit.hash,
                head,
                commit,
                changes,
            })
        })
        .await
    }

    /// Whether the commit `older` came before the commit `newer`.
    pub async fn is_older(&self, slug: &str, older: &str, newer: &str) -> Result<bool> {
        let handle = self.get_project_handle(slug).await?;
        let (older, newer) = (older.to_string(), newer.to_string());
        with_db(&handle, move |conn| history::is_older(conn, &older, &newer)).await
    }

    /// The bytes of a version of a document.
    pub async fn version_content(
        &self,
        slug: &str,
        document_id: &str,
        commit: &str,
    ) -> Result<(history::Version, String)> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let version = history::version_at(conn, document_id, commit)?;
            let content = blobs::read_text(conn, &version.blob_hash)?;
            Ok((version, content))
        })
        .await
    }

    /// An attachment as it was at a commit.
    pub async fn asset_at(&self, slug: &str, commit: &str, rel_path: &str) -> Result<Vec<u8>> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let commit = history::get_commit(conn, commit)?;
            let hash = trees::flatten(conn, &commit.root_tree)?
                .remove(rel_path)
                .ok_or_else(|| EngineError::AttachmentNotFound(rel_path.to_string()))?;
            blobs::read(conn, &hash)
        })
        .await
    }

    /// Paths of the drafts that restoring this version would remove.
    pub async fn restore_preview(
        &self,
        slug: &str,
        document_id: &str,
        commit: &str,
    ) -> Result<Vec<String>> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let current = resolve_document_row(conn, document_id).ok();
            let target = match &current {
                Some(doc) => doc.rel_path.clone(),
                None => history::version_at(conn, document_id, commit)?.path,
            };
            Ok(
                drafts_of_restore(conn, document_id, current.as_ref(), &target)?
                    .into_iter()
                    .map(|d| d.rel_path)
                    .collect(),
            )
        })
        .await
    }

    /// Writes an old version into one document, and creates it again if it was deleted.
    /// `discard_drafts` names the drafts that the user agreed to lose.
    pub async fn restore_document(
        &self,
        slug: &str,
        document_id: &str,
        commit: &str,
        expected_hash: Option<&str>,
        discard_drafts: &[String],
    ) -> Result<DocumentWithContent> {
        let _file_guard = self.lock_files(slug, &[document_id])?;
        let (handle, _write_guard) = self.lock_project(slug).await?;
        let id = with_db(&handle, |conn| {
            let current = match sync_document(&handle.root_dir, conn, document_id) {
                Ok((record, _)) => Some(record),
                Err(EngineError::DocumentNotFound(_)) => {
                    resolve_document_row(conn, document_id).ok()
                }
                Err(err) => return Err(err),
            };
            // A path is accepted as a reference to a live document.
            let id = current
                .as_ref()
                .map_or_else(|| document_id.to_string(), |d| d.id.clone());
            let version = history::version_at(conn, &id, commit)?;
            let content = blobs::read_text(conn, &version.blob_hash)?;
            let target = current
                .as_ref()
                .map_or_else(|| version.path.clone(), |d| d.rel_path.clone());
            let drafts = drafts_of_restore(conn, &id, current.as_ref(), &target)?;
            if let Some(draft) = drafts
                .iter()
                .find(|d| !discard_drafts.contains(&d.rel_path))
            {
                return Err(EngineError::DraftExists(format!(
                    "Nothing was restored. '{}' has a draft. Reload the page and confirm that \
                     the draft is removed.",
                    draft.rel_path
                )));
            }
            if let Some(doc) = &current
                && expected_hash.is_some_and(|expected| expected != doc.hash)
            {
                return Err(EngineError::stale(
                    StaleReason::DocumentChanged,
                    doc.hash.clone(),
                ));
            }
            let assets = missing_assets(&handle, conn, &content, &version.path, commit)?;
            let content = links::rewrite(&content, &version.path, &target, &BTreeMap::new());
            let change = match &current {
                Some(doc) => Change::Update {
                    document_id: doc.id.clone(),
                    content,
                },
                None => Change::Create {
                    rel_path: RelPath::parse(&target)?,
                    content,
                    id: Some(id.clone()),
                },
            };
            let name = target.rsplit('/').next().unwrap_or(&target);
            let summary = format!("Restore {name} from {}", &commit[..commit.len().min(8)]);
            changes::apply(
                &handle.root_dir,
                &handle.config,
                conn,
                vec![change],
                &CommitInfo::user(summary),
                Extra {
                    raw: true,
                    assets,
                    discard_drafts: drafts.iter().map(|d| d.draft_id.clone()).collect(),
                    ..Extra::default()
                },
            )?;
            // While the database is locked, as in `discard_draft`.
            for draft in drafts {
                self.sessions.close(
                    slug,
                    &draft.draft_id,
                    CloseReason::Discarded,
                    draft.document_id,
                );
            }
            Ok(id)
        })
        .await?;
        let doc = with_db(&handle, |conn| {
            crate::document::read_document(&handle.root_dir, conn, &id)
        })
        .await?;
        self.changed(slug).await;
        Ok(doc)
    }

    pub async fn revert_preview(&self, slug: &str, hash: &str) -> Result<RevertPreview> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            Ok(plan_revert(conn, &history::get_commit(conn, hash)?)?.preview)
        })
        .await
    }

    /// Brings every document and attachment back to its state at a commit, as one new commit.
    /// `discard_drafts` names the drafts that the user agreed to lose.
    pub async fn revert(
        &self,
        slug: &str,
        hash: &str,
        expected_head: &str,
        discard_drafts: &[String],
    ) -> Result<Commit> {
        let _recovery_guard = self.recovery_lock.lock().await;
        let (handle, write_guard) = self.lock_project(slug).await?;
        // Outside edits get their own commit first, and then `HEAD` no longer matches.
        self.rescan_project(&handle).await;
        drop(handle);
        let handle = self.get_project_handle(slug).await?;
        let _write_guard = write_guard;

        let ids: Vec<String> = with_db(&handle, |conn| {
            Ok(list_documents(conn, None, true)?
                .into_iter()
                .map(|d| d.id)
                .collect())
        })
        .await?;
        let _file_guards =
            self.lock_files(slug, &ids.iter().map(String::as_str).collect::<Vec<_>>())?;

        let commit = with_db(&handle, |conn| {
            let target = history::get_commit(conn, hash)?;
            let head = history::head(conn)?.unwrap_or_default();
            if head != expected_head {
                return Err(EngineError::stale(StaleReason::ProjectChanged, head));
            }
            let plan = plan_revert(conn, &target)?;
            let unconfirmed: Vec<&str> = plan
                .preview
                .drafts
                .iter()
                .map(|draft| draft.path.as_str())
                .filter(|path| !discard_drafts.iter().any(|d| d == path))
                .collect();
            if !unconfirmed.is_empty() {
                return Err(EngineError::DraftExists(format!(
                    "Nothing was reverted. These documents have a draft: {}. Reload the page \
                     and confirm that the drafts are removed.",
                    unconfirmed.join(", ")
                )));
            }
            let mut discarded = Vec::new();
            for draft_id in &plan.extra.discard_drafts {
                let draft = draft::get(conn, draft_id)?;
                discarded.push((draft.draft_id, draft.document_id));
            }
            let deleted: BTreeSet<String> = plan
                .changes
                .iter()
                .filter_map(|change| match change {
                    Change::Delete { document_id } => Some(document_id.clone()),
                    _ => None,
                })
                .collect();
            let short = &target.hash[..target.hash.len().min(8)];
            let summary = format!("Revert to {short}: {}", target.summary);
            let applied = changes::apply(
                &handle.root_dir,
                &handle.config,
                conn,
                plan.changes,
                &CommitInfo::user(summary),
                plan.extra,
            )?;
            let commit = match applied.commit {
                Some(commit) => commit,
                None => history::get_commit(conn, &head)?,
            };
            // While the database is locked, as in `discard_draft`.
            for (draft_id, document_id) in discarded {
                let (reason, document_id) = match document_id {
                    Some(id) if deleted.contains(&id) => (CloseReason::Deleted, None),
                    other => (CloseReason::Discarded, other),
                };
                self.sessions.close(slug, &draft_id, reason, document_id);
            }
            Ok(commit)
        })
        .await?;
        self.rescan_project(&handle).await;
        Ok(commit)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::{discovery::RecoveryAction, engine::tests::Fixture};

    impl Fixture {
        async fn head_changes(&self) -> Vec<(String, Option<String>, String)> {
            let head = self.engine.head("proj").await.unwrap();
            let detail = self
                .engine
                .commit_detail("proj", &head, None, |_, _| false)
                .await
                .unwrap();
            detail
                .changes
                .into_iter()
                .map(|c| (c.change.change_kind, c.change.old_path, c.change.path))
                .collect()
        }

        async fn revert(&self, commit: &str) -> Result<Commit> {
            let head = self.engine.head("proj").await.unwrap();
            self.engine.revert("proj", commit, &head, &[]).await
        }

        /// The path, ID and exact text of every document, and the files in `_assets/`.
        async fn state(&self) -> Vec<(String, String, String)> {
            let mut out = Vec::new();
            for doc in self.all("proj").await {
                let text = self.read(&format!("proj/{}", doc.rel_path));
                out.push((doc.rel_path, doc.id, text));
            }
            for path in self.assets() {
                let bytes = fs::read(self.path("proj").join(&path)).unwrap();
                out.push((path, String::new(), blobs::hash_bytes(&bytes)));
            }
            out
        }

        /// A document that shows an image, saved from a draft.
        async fn create_with_image(&self, path: &str) -> String {
            let doc = self.create(path, "text\n").await;
            let id = self.open_draft(&doc.id).await.draft.draft_id;
            let (_, markdown) = self.upload(&id, "flow.png", b"\x89PNG \x00\xff").await;
            self.type_text(&id, &markdown).await;
            self.save(&id).await.unwrap();
            doc.id
        }
    }

    fn change(kind: &str, old: Option<&str>, path: &str) -> (String, Option<String>, String) {
        (kind.to_string(), old.map(str::to_string), path.to_string())
    }

    #[tokio::test]
    async fn every_change_in_the_app_is_one_commit() {
        let f = Fixture::new().await;
        assert_eq!(f.summaries().await, ["Initial import"]);
        let e = &f.engine;
        let doc = f.create("a.md", "text").await;
        assert_eq!(f.head_changes().await, [change("added", None, "a.md")]);
        let text = f.read("proj/a.md");
        e.update_document("proj", &doc.id, &text, None, "")
            .await
            .unwrap();
        assert_eq!(f.summaries().await.len(), 2, "nothing changed");
        e.update_document("proj", &doc.id, "new", None, "")
            .await
            .unwrap();
        assert_eq!(f.head_changes().await, [change("modified", None, "a.md")]);
        e.rename_document("proj", &doc.id, "b", None).await.unwrap();
        assert_eq!(
            f.head_changes().await,
            [change("renamed", Some("a.md"), "b.md")]
        );
        e.move_document("proj", &doc.id, "x/b.md", None)
            .await
            .unwrap();
        e.delete_document("proj", &doc.id, None).await.unwrap();
        assert_eq!(f.head_changes().await, [change("deleted", None, "x/b.md")]);
        assert_eq!(
            f.summaries().await,
            [
                "Delete b.md",
                "Move b.md",
                "Rename a.md to b.md",
                "Edit a.md",
                "Add a.md",
                "Initial import"
            ]
        );
        e.refresh_all().await.unwrap();
        assert_eq!(f.summaries().await.len(), 6, "a scan finds nothing new");

        let filter = CommitFilter {
            document_id: Some(doc.id),
            ..CommitFilter::default()
        };
        let versions = e.list_commits("proj", filter, 50, None).await.unwrap();
        assert_eq!(versions.commits.len(), 5, "also from before the rename");
    }

    #[tokio::test]
    async fn an_old_hash_is_rejected_and_an_outside_edit_is_kept() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        f.write("proj/a.md", "outside");
        let e = &f.engine;
        let hash = Some(doc.hash.as_str());
        for err in [
            e.update_document("proj", &doc.id, "mine", hash, "")
                .await
                .err(),
            e.rename_document("proj", &doc.id, "b", hash).await.err(),
            e.move_document("proj", &doc.id, "x/a.md", hash).await.err(),
            e.delete_document("proj", &doc.id, hash).await.err(),
            e.restore_document("proj", &doc.id, &e.head("proj").await.unwrap(), hash, &[])
                .await
                .err(),
        ] {
            assert!(matches!(
                err,
                Some(EngineError::StaleVersion {
                    reason: StaleReason::DocumentChanged,
                    ..
                })
            ));
        }
        assert_eq!(f.read("proj/a.md"), "outside");
        assert_eq!(
            f.summaries().await,
            ["Edit a.md outside the app", "Add a.md", "Initial import"]
        );
    }

    #[tokio::test]
    async fn only_one_of_two_simultaneous_updates_succeeds() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let update = |text: &'static str| {
            f.engine
                .update_document("proj", &doc.id, text, Some(&doc.hash), "")
        };
        let (one, two) = tokio::join!(update("one"), update("two"));
        assert!(one.is_ok() != two.is_ok());
        assert_eq!(one.err().or(two.err()).unwrap().status_code(), 409);

        let held = f.engine.lock_files("proj", &[&doc.id]).unwrap();
        assert!(matches!(
            update("x").await,
            Err(EngineError::WriteInProgress)
        ));
        drop(held);
        assert_eq!(f.summaries().await.len(), 3);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_scan_during_a_save_records_no_outside_change() {
        let f = std::sync::Arc::new(Fixture::new().await);
        let doc = f.create("a.md", "text").await;
        let saves = {
            let f = std::sync::Arc::clone(&f);
            tokio::spawn(async move {
                for index in 0..30 {
                    let text = format!("text {index}");
                    f.engine
                        .update_document("proj", &doc.id, &text, None, "")
                        .await
                        .unwrap();
                }
            })
        };
        while !saves.is_finished() {
            f.engine.refresh_all().await.unwrap();
        }
        saves.await.unwrap();
        let summaries = f.summaries().await;
        assert_eq!(summaries.len(), 32);
        assert!(
            !summaries.iter().any(|s| s.contains("outside")),
            "{summaries:?}"
        );
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn commits_are_filtered_by_folder_and_author() {
        let f = Fixture::new().await;
        f.create("a_b/x.md", "x").await;
        f.write("proj/a-b/y.md", "y");
        f.engine.refresh_all().await.unwrap();
        let moved = f.create("a_b/z.md", "z").await;
        f.engine
            .move_document("proj", &moved.id, "z.md", None)
            .await
            .unwrap();

        let list = async |filter: CommitFilter| -> Vec<String> {
            let page = f
                .engine
                .list_commits("proj", filter, 50, None)
                .await
                .unwrap();
            page.commits.into_iter().map(|c| c.summary).collect()
        };
        let folder = |path: &str| CommitFilter {
            folder: Some(path.to_string()),
            ..CommitFilter::default()
        };
        assert_eq!(
            list(folder("a_b")).await,
            ["Move z.md", "Add z.md", "Add x.md"]
        );
        assert_eq!(list(folder("a-b")).await, ["Add y.md outside the app"]);
        let outside = CommitFilter {
            author: Some("external_fs".to_string()),
            ..CommitFilter::default()
        };
        assert_eq!(
            list(outside).await,
            ["Add y.md outside the app", "Initial import"]
        );
    }

    #[tokio::test]
    async fn new_commits_do_not_move_the_pages() {
        let f = Fixture::new().await;
        for index in 0..5 {
            f.create(&format!("{index}.md"), "x").await;
        }
        let page = async |cursor: Option<&str>| {
            let filter = CommitFilter::default();
            f.engine
                .list_commits("proj", filter, 3, cursor)
                .await
                .unwrap()
        };
        let first = page(None).await;
        f.create("later.md", "x").await;
        let second = page(first.next_cursor.as_deref()).await;
        let seen: Vec<_> = first
            .commits
            .iter()
            .chain(&second.commits)
            .map(|c| c.summary.as_str())
            .collect();
        assert_eq!(
            seen,
            [
                "Add 4.md",
                "Add 3.md",
                "Add 2.md",
                "Add 1.md",
                "Add 0.md",
                "Initial import"
            ]
        );
        assert_eq!(second.next_cursor, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_unreadable_file_or_folder_is_not_a_deletion() {
        use std::os::unix::fs::PermissionsExt;

        let f = Fixture::new().await;
        f.create("a.md", "x").await;
        f.create("sub/deep/b.md", "x").await;
        let (ids, commits) = (f.ids("proj").await, f.summaries().await);
        let set_mode = |path: &str, mode| {
            fs::set_permissions(f.path(path), fs::Permissions::from_mode(mode)).unwrap();
        };
        set_mode("proj/a.md", 0o000);
        set_mode("proj/sub", 0o000);
        // Root can read everything.
        let readable = fs::read(f.path("proj/a.md")).is_ok();
        f.engine.refresh_all().await.unwrap();
        let found = (f.ids("proj").await, f.summaries().await);
        set_mode("proj/a.md", 0o644);
        set_mode("proj/sub", 0o755);
        if !readable {
            assert_eq!(found, (ids, commits));
        }
    }

    #[tokio::test]
    async fn a_revert_restores_bytes_paths_ids_and_images_and_can_be_undone() {
        let f = Fixture::new().await;
        f.create_with_image("image.md").await;
        f.write("proj/crlf.md", "one\r\ntwo");
        let renamed = f.create("renamed.md", "x").await;
        let edited = f.create("edited.md", "x").await;
        let deleted = f.create("sub/deleted.md", "x").await;
        f.engine.refresh_all().await.unwrap();
        let old = (f.engine.head("proj").await.unwrap(), f.state().await);

        let e = &f.engine;
        e.move_document("proj", &renamed.id, "x/y/moved.md", None)
            .await
            .unwrap();
        e.update_document("proj", &edited.id, "new", None, "")
            .await
            .unwrap();
        e.delete_document("proj", &deleted.id, None).await.unwrap();
        e.delete_document("proj", "image.md", None).await.unwrap();
        e.update_document("proj", "crlf.md", "new", None, "")
            .await
            .unwrap();
        f.create("later.md", "x").await;
        assert!(f.assets().is_empty());
        let new = (e.head("proj").await.unwrap(), f.state().await);
        let commits = f.summaries().await.len();

        let preview = e.revert_preview("proj", &old.0).await.unwrap();
        assert_eq!(
            (
                preview.changed,
                preview.moved,
                preview.created,
                preview.deleted
            ),
            (2, 1, 2, 1)
        );
        let commit = f.revert(&old.0).await.unwrap();
        assert!(
            commit
                .summary
                .starts_with(&format!("Revert to {}: ", &old.0[..8]))
        );
        assert_eq!(f.state().await, old.1);
        assert_eq!(f.summaries().await.len(), commits + 1);
        f.assert_consistent("proj").await;

        let same = f.revert(&old.0).await.unwrap();
        assert_eq!(same.hash, commit.hash, "the state is already the same");
        f.revert(&new.0).await.unwrap();
        assert_eq!(f.state().await, new.1);
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn a_revert_swaps_names_back() {
        let f = Fixture::new().await;
        let a = f.create("a.md", "text of a").await;
        f.create("b.md", "text of b").await;
        let old = (f.engine.head("proj").await.unwrap(), f.state().await);
        for (from, to) in [("a.md", "t.md"), ("b.md", "a.md"), ("t.md", "b.md")] {
            f.engine
                .move_document("proj", from, to, None)
                .await
                .unwrap();
        }
        assert_eq!(f.ids("proj").await["b.md"], a.id);
        f.revert(&old.0).await.unwrap();
        assert_eq!(f.state().await, old.1);
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn a_revert_stops_at_an_outside_edit_that_was_not_scanned() {
        let f = Fixture::new().await;
        let first = f.engine.head("proj").await.unwrap();
        f.create("a.md", "text").await;
        f.write("proj/a.md", "outside");
        assert!(matches!(
            f.revert(&first).await,
            Err(EngineError::StaleVersion {
                reason: StaleReason::ProjectChanged,
                ..
            })
        ));
        assert_eq!(f.read("proj/a.md"), "outside");
        assert_eq!(f.summaries().await[0], "Edit a.md outside the app");
        f.revert(&first).await.unwrap();
        assert!(!f.path("proj/a.md").exists());
    }

    #[tokio::test]
    async fn a_revert_is_stopped_only_by_drafts_of_affected_documents() {
        let f = Fixture::new().await;
        let same = f.create("same.md", "x").await;
        let doc = f.create("a.md", "old").await;
        let old = f.engine.head("proj").await.unwrap();
        f.engine
            .update_document("proj", &doc.id, "new", None, "")
            .await
            .unwrap();
        let unaffected = f.open_draft(&same.id).await.draft.draft_id;
        f.type_text(&unaffected, "!").await;
        let blocking = f.open_draft(&doc.id).await.draft.draft_id;
        f.type_text(&blocking, "!").await;

        let state = f.state().await;
        let err = f.revert(&old).await.unwrap_err();
        assert!(
            matches!(&err, EngineError::DraftExists(m) if m.contains("draft: a.md.")),
            "{err}"
        );
        assert_eq!(f.state().await, state);
        f.engine.discard_draft("proj", &blocking).await.unwrap();
        f.revert(&old).await.unwrap();
        assert!(f.read("proj/a.md").ends_with("old"));
        assert_eq!(f.engine.list_drafts("proj").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_damaged_version_stops_the_whole_revert() {
        let f = Fixture::new().await;
        let a = f.create("a.md", "old a").await;
        let b = f.create("b.md", "old b").await;
        let old = f.engine.head("proj").await.unwrap();
        for id in [&a.id, &b.id] {
            f.engine
                .update_document("proj", id, "new", None, "")
                .await
                .unwrap();
        }
        f.db("proj")
            .execute(
                "UPDATE blobs SET payload = x'00' WHERE blob_hash = ?1",
                [&b.hash],
            )
            .unwrap();
        let state = f.state().await;
        let err = f.revert(&old).await.unwrap_err();
        assert!(
            matches!(&err, EngineError::BlobIntegrityError(m) if m.contains("'b.md'")),
            "{err}"
        );
        assert_eq!(f.state().await, state);
        assert!(f.engine.version_content("proj", &b.id, &old).await.is_err());
    }

    #[tokio::test]
    async fn restoring_changes_one_document_and_brings_back_its_image() {
        let f = Fixture::new().await;
        let id = f.create_with_image("a.md").await;
        let old = (f.engine.head("proj").await.unwrap(), f.state().await);
        f.create("b.md", "x").await;
        let e = &f.engine;
        e.move_document("proj", &id, "x/a.md", None).await.unwrap();
        e.update_document("proj", &id, "no image", None, "")
            .await
            .unwrap();
        assert!(f.assets().is_empty());
        let hash = f
            .all("proj")
            .await
            .iter()
            .find(|d| d.id == id)
            .unwrap()
            .hash
            .clone();

        let restored = e
            .restore_document("proj", &id, &old.0, Some(&hash), &[])
            .await
            .unwrap();
        assert_eq!(restored.rel_path, "x/a.md");
        assert!(
            restored.content.contains("](../_assets/a/"),
            "{}",
            restored.content
        );
        assert_eq!(
            f.summaries().await[0],
            format!("Restore a.md from {}", &old.0[..8])
        );
        assert_eq!(f.state().await.last(), old.1.last(), "identical bytes");

        // From the commit that deleted it, at its last path and with its ID.
        let before = f.state().await;
        e.delete_document("proj", &id, None).await.unwrap();
        let deleted = e.head("proj").await.unwrap();
        assert_eq!((f.all("proj").await.len(), f.assets().len()), (1, 0));
        e.restore_document("proj", &id, &deleted, None, &[])
            .await
            .unwrap();
        assert_eq!(f.state().await, before);
        f.assert_consistent("proj").await;

        e.delete_document("proj", &id, None).await.unwrap();
        f.create("x/a.md", "other").await;
        assert!(matches!(
            e.restore_document("proj", &id, &deleted, None, &[]).await,
            Err(EngineError::AlreadyExists(_))
        ));
    }

    #[tokio::test]
    async fn a_moved_document_keeps_its_images() {
        let f = Fixture::new().await;
        f.engine
            .create_project("other", "Other", None)
            .await
            .unwrap();
        let id = f.create_with_image("a.md").await;
        let image = f.assets().pop_first().unwrap();
        // The path is taken in the other project, so the copy gets a new one.
        f.write(&format!("other/{image}"), "something else");
        let moved = f
            .engine
            .move_document_across_projects("proj", &id, "other", "x/a.md", None)
            .await
            .unwrap();
        assert!(f.assets().is_empty());
        let text = f.read("other/x/a.md");
        let link = linked_assets(&text, "x/a.md").pop().unwrap();
        assert_ne!(link, image);
        assert_eq!(
            fs::read(f.path("other").join(&link)).unwrap(),
            b"\x89PNG \x00\xff"
        );
        assert_eq!(f.read(&format!("other/{image}")), "something else");
        assert_ne!(moved.id, id);
        f.assert_consistent("other").await;
    }

    #[tokio::test]
    async fn a_scan_never_deletes_an_image() {
        let f = Fixture::new().await;
        f.create_with_image("a.md").await;
        f.write("proj/a.md", "no link");
        f.engine.refresh_all().await.unwrap();
        assert_eq!(f.assets().len(), 1);
        assert_eq!(f.head_changes().await, [change("modified", None, "a.md")]);

        // A file added by hand is in the history once a document links to it.
        f.write("proj/_assets/hand/x.png", "by hand");
        f.write("proj/_assets/hand/unused.png", "by hand");
        f.write("proj/b.md", "![x](_assets/hand/x.png)");
        f.engine.refresh_all().await.unwrap();
        assert_eq!(
            f.head_changes().await,
            [
                change("added", None, "_assets/hand/x.png"),
                change("added", None, "b.md")
            ]
        );
    }

    #[tokio::test]
    async fn a_rebuild_keeps_history_drafts_and_attachments() {
        let f = Fixture::new().await;
        // Without an `id` in the file, so its ID comes from the history.
        f.write("proj/plain.md", "plain");
        f.engine.refresh_all().await.unwrap();
        let plain = f.ids("proj").await["plain.md"].clone();
        let image = f.create_with_image("a.md").await;
        let old = f.engine.head("proj").await.unwrap();
        f.engine
            .update_document("proj", &image, "new", None, "")
            .await
            .unwrap();
        let draft = f.open_draft(&plain).await.draft.draft_id;
        let (own, markdown) = f.upload(&draft, "own.png", b"\x89PNG own").await;
        f.type_text(&draft, &markdown).await;
        let new_document = f.engine.create_new_draft("proj", "new.md").await.unwrap();
        let commits = f.summaries().await;

        f.db("proj").execute_batch("DROP TABLE documents").unwrap();
        f.engine.refresh_all().await.unwrap();
        f.recover("proj", RecoveryAction::RebuildProjectDb)
            .await
            .unwrap();

        assert_eq!(f.summaries().await, commits);
        assert!(!f.engine.has_lost_history("proj").await.unwrap());
        let (_, text) = f
            .engine
            .version_content("proj", &image, &old)
            .await
            .unwrap();
        assert!(text.contains("![flow]"));
        let kept = f.engine.get_draft("proj", &draft).await.unwrap().draft;
        assert_eq!(
            kept.document_id.as_ref(),
            Some(&f.ids("proj").await["plain.md"])
        );
        assert_eq!(kept.document_id, Some(plain));
        assert!(kept.content.contains(&own.rel_path));
        f.engine
            .get_draft("proj", &new_document.draft.draft_id)
            .await
            .unwrap();
        f.save(&draft).await.unwrap();
        assert!(f.assets().contains(&own.rel_path));
    }

    #[tokio::test]
    async fn a_rebuild_drops_only_the_history_that_is_damaged() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "one").await;
        let mut versions = vec![(f.engine.head("proj").await.unwrap(), doc.hash)];
        for text in ["two", "three"] {
            let updated = f
                .engine
                .update_document("proj", &doc.id, text, None, "")
                .await
                .unwrap();
            versions.push((f.engine.head("proj").await.unwrap(), updated.hash));
        }
        let db = f.db("proj");
        db.execute(
            "UPDATE blobs SET payload = x'00' WHERE blob_hash = ?1",
            [&versions[0].1],
        )
        .unwrap();
        db.execute(
            "UPDATE commits SET summary = 'forged' WHERE parent_hashes_json = '[]'",
            [],
        )
        .unwrap();
        db.execute_batch("DROP TABLE documents").unwrap();
        drop(db);
        f.engine.refresh_all().await.unwrap();
        f.recover("proj", RecoveryAction::RebuildProjectDb)
            .await
            .unwrap();

        assert_eq!(f.summaries().await, ["Edit a.md", "Edit a.md", "Add a.md"]);
        assert!(f.engine.has_lost_history("proj").await.unwrap());
        for (index, (commit, _)) in versions.iter().enumerate() {
            let version = f.engine.version_content("proj", &doc.id, commit).await;
            assert_eq!(version.is_ok(), index > 0);
        }
    }

    #[tokio::test]
    async fn a_revert_does_not_change_the_order_of_the_sidebar() {
        let f = Fixture::new().await;
        for path in ["a.md", "b.md", "c.md"] {
            f.create(path, path).await;
        }
        let old = f.engine.head("proj").await.unwrap();
        for (from, to) in [("a.md", "t.md"), ("b.md", "a.md"), ("t.md", "b.md")] {
            f.engine
                .move_document("proj", from, to, None)
                .await
                .unwrap();
        }
        let order = ["c.md", "a.md", "b.md"].map(String::from);
        f.engine
            .reorder_entries("proj", None, &order)
            .await
            .unwrap();
        let index = f.read("proj/_index.md");
        f.revert(&old).await.unwrap();
        assert_eq!(f.read("proj/_index.md"), index);
    }

    #[tokio::test]
    async fn deleting_a_subproject_does_not_claim_outside_edits() {
        let f = Fixture::new().await;
        f.create("a.md", "x").await;
        f.create("sub/b.md", "x").await;
        f.write("proj/a.md", "outside");
        let sub = f.subproject("sub").await.id;
        f.engine.delete_subproject("proj", &sub).await.unwrap();
        assert_eq!(f.summaries().await[0], "Delete subproject 'sub'");
        assert_eq!(
            f.head_changes().await,
            [change("deleted", None, "sub/b.md")]
        );
    }

    /// The reason in the last event of a stream.
    fn close_reason(stream: &mut tokio::sync::mpsc::Receiver<String>) -> String {
        let last = std::iter::from_fn(|| stream.try_recv().ok()).last();
        let event: serde_json::Value = serde_json::from_str(&last.unwrap()).unwrap();
        event["reason"].as_str().unwrap_or_default().to_string()
    }

    #[tokio::test]
    async fn a_confirmed_revert_removes_the_drafts_and_tells_their_editors() {
        let f = Fixture::new().await;
        let changed = f.create("changed.md", "old").await;
        let gone = f.create("sub/gone.md", "text").await;
        let e = &f.engine;
        e.delete_document("proj", &gone.id, None).await.unwrap();
        let old = (e.head("proj").await.unwrap(), f.state().await);
        e.restore_document("proj", &gone.id, &old.0, None, &[])
            .await
            .unwrap();
        e.delete_document("proj", &gone.id, None).await.unwrap();
        e.update_document("proj", &changed.id, "new", None, "")
            .await
            .unwrap();
        let later = f.create("later.md", "x").await;

        let mut streams = Vec::new();
        for id in [&changed.id, &later.id] {
            let draft = f.open_draft(id).await.draft.draft_id;
            f.type_text(&draft, "!").await;
            let session = e.get_draft("proj", &draft).await.unwrap().session;
            streams.push(e.draft_stream("proj", &draft, 1, &session).await.unwrap());
        }
        let preview = e.revert_preview("proj", &old.0).await.unwrap();
        let mut paths: Vec<String> = preview.drafts.into_iter().map(|d| d.path).collect();
        paths.sort();
        assert_eq!(paths, ["changed.md", "later.md"]);

        let head = e.head("proj").await.unwrap();
        let partly = e.revert("proj", &old.0, &head, &paths[..1]).await;
        assert!(matches!(partly, Err(EngineError::DraftExists(_))));
        assert_eq!(e.list_drafts("proj").await.unwrap().len(), 2);

        e.revert("proj", &old.0, &head, &paths).await.unwrap();
        assert_eq!(f.state().await, old.1);
        assert!(e.list_drafts("proj").await.unwrap().is_empty());
        let reasons: Vec<_> = streams.iter_mut().map(close_reason).collect();
        assert_eq!(reasons, ["discarded", "deleted"]);
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn a_rebuild_keeps_the_id_and_the_draft_of_a_file_with_an_uppercase_extension() {
        let f = Fixture::new().await;
        f.write("proj/UPPER.MD", "plain");
        f.engine.refresh_all().await.unwrap();
        let id = f.ids("proj").await["UPPER.MD"].clone();
        let draft = f.open_draft(&id).await.draft.draft_id;
        f.type_text(&draft, "!").await;

        f.db("proj").execute_batch("DROP TABLE documents").unwrap();
        f.engine.refresh_all().await.unwrap();
        f.recover("proj", RecoveryAction::RebuildProjectDb)
            .await
            .unwrap();
        assert_eq!(f.ids("proj").await["UPPER.MD"], id);
        let kept = f.engine.get_draft("proj", &draft).await.unwrap().draft;
        assert_eq!(kept.content, "plain!");
    }

    #[tokio::test]
    async fn a_revert_does_not_replace_a_file_that_is_not_in_the_history() {
        let f = Fixture::new().await;
        let id = f.create_with_image("a.md").await;
        let old = f.engine.head("proj").await.unwrap();
        let image = f.assets().pop_first().unwrap();
        f.engine.delete_document("proj", &id, None).await.unwrap();
        assert!(f.assets().is_empty());
        f.write(&format!("proj/{image}"), "put here by hand");

        let before = f.state().await;
        let err = f.revert(&old).await.unwrap_err();
        let name = image.rsplit('/').next().unwrap();
        assert!(err.to_string().contains(name), "{err}");
        assert_eq!(f.state().await, before);

        // The same bytes are not in the way.
        fs::write(f.path("proj").join(&image), b"\x89PNG \x00\xff").unwrap();
        f.revert(&old).await.unwrap();
        assert!(f.path("proj/a.md").exists());
    }

    #[tokio::test]
    async fn a_phase_2_project_gets_one_first_commit_and_keeps_its_ids_and_files() {
        let f = Fixture::new().await;
        f.create("a.md", "one").await;
        f.write("proj/sub/plain.md", "no id\r\n");
        f.engine.refresh_all().await.unwrap();
        let before = (f.ids("proj").await, f.state().await);
        // What a version 2 database does not have.
        f.db("proj")
            .execute_batch(
                "DROP TABLE blobs; DROP TABLE trees; DROP TABLE commits; DROP TABLE refs;
                 DROP TABLE commit_changes; DROP TABLE document_drafts; DROP TABLE attachments;
                 UPDATE project_parameters SET value = '2' WHERE key = 'schema_version';",
            )
            .unwrap();

        for _ in 0..2 {
            let projects = f.engine.refresh_all().await.unwrap();
            assert!(projects[0].issues.is_empty());
            assert_eq!(f.summaries().await, ["Initial import"]);
            assert_eq!((f.ids("proj").await, f.state().await), before);
        }
    }

    #[tokio::test]
    async fn an_outside_change_is_one_commit_and_a_rename_keeps_the_history() {
        let f = Fixture::new().await;
        // Without an `id` in the file, so the rename is found by its content.
        f.write("proj/a.md", "first");
        f.engine.refresh_all().await.unwrap();
        let id = f.ids("proj").await["a.md"].clone();

        f.write("proj/a.md", "second");
        for _ in 0..2 {
            f.engine.read_document("proj", &id).await.unwrap();
        }
        fs::rename(f.path("proj/a.md"), f.path("proj/b.md")).unwrap();
        f.engine.refresh_all().await.unwrap();
        assert_eq!(
            f.summaries().await,
            [
                "Rename a.md to b.md outside the app",
                "Edit a.md outside the app",
                "Add a.md outside the app",
                "Initial import"
            ]
        );
        assert_eq!(f.ids("proj").await["b.md"], id);

        let filter = CommitFilter {
            document_id: Some(id.clone()),
            ..CommitFilter::default()
        };
        let page = f.engine.list_commits("proj", filter, 50, None).await;
        let mut versions = Vec::new();
        for commit in page.unwrap().commits {
            let found = f.engine.version_content("proj", &id, &commit.hash).await;
            let (version, text) = found.unwrap();
            versions.push((version.path, text));
        }
        let expected = [("b.md", "second"), ("a.md", "second"), ("a.md", "first")];
        assert_eq!(
            versions,
            expected.map(|(a, b)| (a.to_string(), b.to_string()))
        );
    }

    #[tokio::test]
    async fn fifty_saves_can_all_be_opened() {
        let f = Fixture::new().await;
        let filler = "The same line in every version.\n".repeat(50);
        let doc = f.create("a.md", &filler).await;
        let mut commits = Vec::new();
        for index in 0..50 {
            let text = format!("{filler}{index}\n");
            f.engine
                .update_document("proj", &doc.id, &text, None, "")
                .await
                .unwrap();
            commits.push((f.engine.head("proj").await.unwrap(), text));
        }
        for (commit, text) in commits {
            let found = f.engine.version_content("proj", &doc.id, &commit).await;
            assert_eq!(found.unwrap().1, text);
        }
    }

    #[tokio::test]
    async fn restoring_removes_a_changed_draft_only_if_it_was_confirmed() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "old").await;
        let old = f.engine.head("proj").await.unwrap();
        let e = &f.engine;
        e.update_document("proj", &doc.id, "new", None, "")
            .await
            .unwrap();
        let restore = async |drafts: &[String]| {
            e.restore_document("proj", &doc.id, &old, None, drafts)
                .await
        };

        // An editor without changes blocks nothing and gets the restored text.
        let unchanged = f.open_draft(&doc.id).await;
        restore(&[]).await.unwrap();
        let id = unchanged.draft.draft_id;
        let followed = e.get_draft("proj", &id).await.unwrap().draft;
        assert_eq!(followed.content, f.read("proj/a.md"));
        e.update_document("proj", &doc.id, "new", None, "")
            .await
            .unwrap();

        f.type_text(&id, "!").await;
        let session = e.get_draft("proj", &id).await.unwrap().session;
        let mut stream = e.draft_stream("proj", &id, 1, &session).await.unwrap();
        let before = (f.read("proj/a.md"), f.summaries().await);
        let lost = e.restore_preview("proj", &doc.id, &old).await.unwrap();
        assert_eq!(lost, ["a.md"]);
        assert!(matches!(
            restore(&[]).await,
            Err(EngineError::DraftExists(_))
        ));
        assert_eq!((f.read("proj/a.md"), f.summaries().await), before);
        assert!(e.get_draft("proj", &id).await.is_ok());

        restore(&lost).await.unwrap();
        assert!(f.read("proj/a.md").ends_with("old"));
        assert!(e.get_draft("proj", &id).await.is_err());
        assert_eq!(close_reason(&mut stream), "discarded");
    }

    #[tokio::test]
    async fn a_database_of_random_bytes_starts_a_new_history() {
        let f = Fixture::new().await;
        f.create("a.md", "text").await;
        let before = f.state().await;
        // Closed first, because an open connection still has the old pages and writes them back.
        let Fixture { dir, engine } = f;
        drop(engine);
        for side in ["-wal", "-shm"] {
            let _ = fs::remove_file(dir.path().join(format!("proj/knowledge.db{side}")));
        }
        fs::write(dir.path().join("proj/knowledge.db"), "garbage ".repeat(500)).unwrap();
        let (engine, _) = KnowledgeEngine::open(dir.path().to_path_buf()).unwrap();
        let f = Fixture { dir, engine };
        f.engine.refresh_all().await.unwrap();
        f.recover("proj", RecoveryAction::RebuildProjectDb)
            .await
            .unwrap();
        assert_eq!(f.state().await, before);
        assert_eq!(f.summaries().await, ["Initial import"]);
        assert!(!f.engine.has_lost_history("proj").await.unwrap());
    }

    #[tokio::test]
    async fn a_restored_image_belongs_to_its_document() {
        let f = Fixture::new().await;
        let id = f.create_with_image("a.md").await;
        let e = &f.engine;
        e.delete_document("proj", &id, None).await.unwrap();
        let deleted = e.head("proj").await.unwrap();
        e.restore_document("proj", &id, &deleted, None, &[])
            .await
            .unwrap();
        let owner: Option<String> = f
            .db("proj")
            .query_row("SELECT document_id FROM attachments", [], |row| row.get(0))
            .unwrap();
        assert_eq!(owner, Some(id));
    }

    fn replacing(old: &str, new: &str) -> Vec<crate::document::edit::Edit> {
        vec![crate::document::edit::Edit {
            old_string: old.to_string(),
            new_string: new.to_string(),
            replace_all: false,
        }]
    }

    #[tokio::test]
    async fn a_commit_is_shown_as_one_unified_diff() {
        let f = Fixture::new().await;
        let a = f.create("a.md", "one\ntwo\n").await;
        let b = f.create("b.md", "text\n").await;
        let e = &f.engine;
        let agent = CommitInfo::agent("claude", "Change both");
        let batch = [
            crate::engine::BatchChange::Move {
                document: a.id.clone(),
                expected_hash: a.hash.clone(),
                new_path: "x/a.md".to_string(),
                edits: replacing("two", "2"),
            },
            crate::engine::BatchChange::Delete {
                document: b.id.clone(),
                expected_hash: b.hash.clone(),
            },
        ];
        let done = e.batch_change("proj", &batch, &agent).await;
        let hash = done.ok().unwrap().commit_hash.unwrap();

        let (commit, all) = e.commit_diff("proj", &hash, |_| true).await.unwrap();
        assert_eq!(commit.author_name, "claude");
        for part in [
            "--- a/a.md\n+++ b/x/a.md\n@@",
            "\n-two\n+2\n",
            "--- a/b.md\n+++ /dev/null\n@@",
            "\n-text\n",
        ] {
            assert!(all.contains(part), "{part:?} is not in {all}");
        }
        let only_b = |c: &CommitChange| c.document_id.as_deref() == Some(&b.id);
        let (_, part) = e.commit_diff("proj", &hash, only_b).await.unwrap();
        assert!(part.starts_with("--- a/b.md"), "{part}");
        assert!(!part.contains("x/a.md"), "{part}");
        assert!(e.commit_diff("proj", "none", |_| true).await.is_err());

        let (log, next) = e
            .commit_log("proj", CommitFilter::default(), 1, None)
            .await
            .unwrap();
        let paths: Vec<&str> = log[0].changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, ["b.md", "x/a.md"]);
        // A new commit between two pages does not shift them.
        f.create("c.md", "text").await;
        let (older, _) = e
            .commit_log("proj", CommitFilter::default(), 1, next.as_deref())
            .await
            .unwrap();
        assert_eq!(older[0].commit.summary, "Add b.md");
    }

    #[tokio::test]
    async fn an_attachment_is_shown_with_its_sizes() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let draft = f.open_draft(&doc.id).await.draft.draft_id;
        let (added, markdown) = f.upload(&draft, "a.txt", b"12345").await;
        f.type_text(&draft, &markdown).await;
        f.save(&draft).await.unwrap();
        let head = f.engine.head("proj").await.unwrap();
        let (_, diff) = f.engine.commit_diff("proj", &head, |_| true).await.unwrap();
        let expected = format!(
            "Attachment {}: none before, 5 bytes after\n",
            added.rel_path
        );
        assert!(diff.contains(&expected), "{diff}");
    }

    #[tokio::test]
    async fn the_first_import_is_shown_as_a_list_of_paths() {
        let f = Fixture::new().await;
        f.write("two/config.yaml", "name: Two\n");
        f.write("two/a.md", "long text");
        f.engine.refresh_all().await.unwrap();
        let head = f.engine.head("two").await.unwrap();
        let (commit, diff) = f.engine.commit_diff("two", &head, |_| true).await.unwrap();
        assert_eq!(commit.summary, "Initial import");
        assert_eq!(diff, "Added a.md\n");
    }

    #[tokio::test]
    async fn a_summary_cannot_hide_the_change_of_an_agent() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "before").await;
        let agent = CommitInfo::agent("claude", "Initial import");
        let edits = replacing("before", "after");
        let edited = f
            .engine
            .edit_document("proj", "a.md", &edits, &doc.hash, &agent)
            .await
            .unwrap();
        let hash = edited.commit_hash.unwrap();
        let (_, diff) = f.engine.commit_diff("proj", &hash, |_| true).await.unwrap();
        assert!(diff.contains("-before"), "{diff}");
    }

    #[tokio::test]
    async fn a_deleted_document_is_found_by_id_and_by_its_last_path() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let e = &f.engine;
        e.move_document("proj", "a.md", "b.md", Some(&doc.hash))
            .await
            .unwrap();
        assert_eq!(e.history_document_id("proj", "b.md").await.unwrap(), doc.id);
        e.delete_document("proj", "b.md", None).await.unwrap();
        for reference in ["b.md", &doc.id] {
            let found = e.history_document_id("proj", reference).await.unwrap();
            assert_eq!(found, doc.id, "{reference}");
        }
        assert!(matches!(
            e.history_document_id("proj", "none.md").await,
            Err(EngineError::DocumentNotFound(_))
        ));
        // The path belongs to the new document now.
        let new = f.create("b.md", "other").await;
        assert_eq!(e.history_document_id("proj", "b.md").await.unwrap(), new.id);
    }
}
