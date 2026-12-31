//! Drafts, their open editors, and attachments that are uploaded to them.

use std::{path::Path, sync::PoisonError};

use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;
use uuid::Uuid;

use super::{Committed, KnowledgeEngine, committed, with_db};
use crate::{
    attachment::{self, Attachment, MAX_ATTACHMENT_BYTES, links, links::linked_assets},
    db::try_write,
    discovery::ProjectHandle,
    document::{
        DocumentRecord,
        changes::{self, Change, Extra},
        edit::{self, Edit},
        normalize_newlines, resolve_document_row, sync_document,
    },
    draft::{
        self, Draft, DraftSummary,
        session::{CloseReason, Event, LiveState, Session, Update},
    },
    error::{EngineError, Result, StaleReason},
    history::{self, CommitInfo, blobs},
    path::RelPath,
};

/// A draft with what an editor needs to show it.
#[derive(Debug, Clone, Serialize)]
pub struct DraftView {
    #[serde(flatten)]
    pub draft: Draft,
    pub session: String,
    pub live: LiveState,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SaveRequest {
    #[serde(default)]
    pub expected_hash: String,
    /// The live version from the note, which tells the server that the user knows it.
    #[serde(default)]
    pub base_blob_hash: Option<String>,
    #[serde(default)]
    pub subproject_id: Option<String>,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SavedDraft {
    pub document_id: String,
}

/// Whether the live document differs from the one the draft started from, and since when.
fn live_state(project_root: &Path, conn: &Connection, draft: &Draft) -> Result<LiveState> {
    let none = LiveState {
        live_hash: String::new(),
        commit_hash: String::new(),
        changed_at: String::new(),
    };
    let Some(id) = &draft.document_id else {
        return Ok(none);
    };
    let Ok(doc) = resolve_document_row(conn, id) else {
        return Ok(none);
    };
    if draft.base_blob_hash.as_deref() == Some(doc.hash.as_str())
        || !project_root.join(&doc.rel_path).is_file()
    {
        return Ok(none);
    }
    let commit = history::list_commits(
        conn,
        &history::CommitFilter {
            document_id: Some(doc.id.clone()),
            ..Default::default()
        },
        1,
        None,
    )?
    .commits
    .into_iter()
    .next();
    Ok(LiveState {
        live_hash: doc.hash,
        commit_hash: commit.as_ref().map(|c| c.hash.clone()).unwrap_or_default(),
        changed_at: commit.map(|c| c.created_at).unwrap_or_default(),
    })
}

/// Whether the live file of a draft was edited outside the app since the last look. The file is
/// compared first, because this runs often and recording an edit needs a write transaction.
fn record_outside_edit(project_root: &Path, conn: &mut Connection, draft_id: &str) -> Result<bool> {
    let Some(id) = draft::find(conn, draft_id)?.and_then(|d| d.document_id) else {
        return Ok(false);
    };
    let known = resolve_document_row(conn, &id)?;
    // A missing file is left to the scan, which can tell a rename from a deletion.
    let Ok(bytes) = std::fs::read(project_root.join(&known.rel_path)) else {
        return Ok(false);
    };
    if blobs::hash_bytes(&bytes) == known.hash {
        return Ok(false);
    }
    let (current, _) = sync_document(project_root, conn, &id)?;
    Ok(current.hash != known.hash)
}

/// Brings a session up to date with a draft that the server changed, or that the file has moved
/// away from.
fn refresh_session(session: &mut Session, draft: &Draft, live: LiveState) {
    if draft.version != session.version || draft.draft_hash != session.hash {
        session.reset(&draft.content, draft.version, &draft.draft_hash);
    }
    let known = session
        .live
        .as_ref()
        .map_or("", |live| live.live_hash.as_str());
    if known != live.live_hash {
        session.send(&Event::LiveChanged(live.clone()));
    }
    session.live = Some(live);
}

impl KnowledgeEngine {
    /// Tells the open editors of a project what happened to their drafts.
    pub(crate) async fn sync_sessions(&self, slug: &str) {
        let sessions = self.sessions.of_project(slug);
        if sessions.is_empty() {
            return;
        }
        let Ok(handle) = self.get_project_handle(slug).await else {
            return;
        };
        let conn = handle.conn.lock().await;
        for (draft_id, session) in sessions {
            match draft::find(&conn, &draft_id) {
                Ok(Some(found)) => {
                    let Ok(live) = live_state(&handle.root_dir, &conn, &found) else {
                        continue;
                    };
                    let mut session = session.lock().unwrap_or_else(PoisonError::into_inner);
                    refresh_session(&mut session, &found, live);
                }
                Ok(None) => self
                    .sessions
                    .close(slug, &draft_id, CloseReason::Deleted, None),
                Err(err) => tracing::warn!(error = %err, "could not read a draft"),
            }
        }
    }

    /// Records outside edits of the documents whose drafts are open, and tells their editors.
    pub async fn check_open_drafts(&self) {
        for (slug, draft_id) in self.sessions.watched() {
            let Ok(handle) = self.get_project_handle(&slug).await else {
                continue;
            };
            let edited = with_db(&handle, |conn| {
                record_outside_edit(&handle.root_dir, conn, &draft_id)
            })
            .await;
            drop(handle);
            match edited {
                Ok(true) => self.changed(&slug).await,
                Ok(false) => {}
                // It is tried again soon, and a scan reports a lasting problem.
                Err(err) => tracing::debug!(error = %err, "could not check an open draft"),
            }
        }
    }

    pub fn stop_streams(&self) {
        self.sessions.stop();
        self.live.stop();
    }

    async fn view(&self, slug: &str, handle: &ProjectHandle, draft_id: &str) -> Result<DraftView> {
        with_db(handle, |conn| {
            let draft = draft::get(conn, draft_id)?;
            let live = live_state(&handle.root_dir, conn, &draft)?;
            let session = self
                .sessions
                .open(slug, draft_id, draft.version, &draft.draft_hash);
            let mut session = session.lock().unwrap_or_else(PoisonError::into_inner);
            refresh_session(&mut session, &draft, live.clone());
            Ok(DraftView {
                session: session.id.clone(),
                live,
                draft,
            })
        })
        .await
    }

    /// Opens the draft of a document, or creates it. Returns whether it is new.
    pub async fn open_draft(&self, slug: &str, document_id: &str) -> Result<(DraftView, bool)> {
        let handle = self.get_project_handle(slug).await?;
        let (draft_id, created) = with_db(&handle, |conn| {
            let synced = try_write(conn, |conn| {
                sync_document(&handle.root_dir, conn, document_id)
            })?;
            let (doc, content) = match synced {
                Some(found) => found,
                // An existing draft can be shown. A new one needs the recorded text as its base.
                None => match draft::of_document(conn, document_id)? {
                    Some(draft) => return Ok((draft.draft_id, false)),
                    None => sync_document(&handle.root_dir, conn, document_id)?,
                },
            };
            let (draft, created) = draft::open_for_document(conn, &doc, &content)?;
            Ok((draft.draft_id, created))
        })
        .await?;
        self.publish(slug).await;
        Ok((self.view(slug, &handle, &draft_id).await?, created))
    }

    pub async fn create_new_draft(&self, slug: &str, rel_path: &str) -> Result<DraftView> {
        let info = CommitInfo::user("");
        let draft = self.create_new_draft_as(slug, rel_path, "", &info).await?;
        let handle = self.get_project_handle(slug).await?;
        self.view(slug, &handle, &draft.draft_id).await
    }

    /// The text is stored together with the draft in one step.
    pub async fn create_new_draft_as(
        &self,
        slug: &str,
        rel_path: &str,
        content: &str,
        author: &CommitInfo,
    ) -> Result<Draft> {
        let rel = RelPath::parse_doc(rel_path)?;
        let (handle, _write_guard) = self.lock_project(slug).await?;
        let draft = with_db(&handle, |conn| {
            draft::create_new(
                &handle.root_dir,
                &handle.config,
                conn,
                &rel,
                content,
                author,
            )
        })
        .await?;
        self.publish(slug).await;
        Ok(draft)
    }

    /// The draft and the hash of its live document, after an outside edit of it was recorded.
    /// `reference` is a draft ID, a document ID or a path.
    pub async fn read_draft(&self, slug: &str, reference: &str) -> Result<(Draft, Option<String>)> {
        let handle = self.get_project_handle(slug).await?;
        let result = with_db(&handle, |conn| {
            let not_found = || EngineError::DraftNotFound(reference.to_string());
            let found = find_draft(conn, reference)?.ok_or_else(not_found)?;
            let live = match &found.document_id {
                Some(id) => Some(sync_document(&handle.root_dir, conn, id)?.0.hash),
                None => None,
            };
            let found = draft::get(conn, &found.draft_id)?;
            // A draft that nothing was changed in does not count, as in the Web UI.
            if !found.is_visible() {
                return Err(not_found());
            }
            Ok((found, live))
        })
        .await;
        // The read may have recorded an outside edit.
        self.changed(slug).await;
        result
    }

    /// Replaces text in a draft, as a change that open editors receive. The draft is created from
    /// the live document if there is none.
    pub async fn edit_draft(
        &self,
        slug: &str,
        reference: &str,
        edits: &[Edit],
        author: &CommitInfo,
    ) -> Result<Draft> {
        let handle = self.get_project_handle(slug).await?;
        let result = with_db(&handle, |conn| {
            let found = match find_draft(conn, reference)? {
                // An unchanged draft follows its document, which may have been edited outside.
                Some(draft) if draft.version > 0 || draft.document_id.is_none() => draft,
                other => {
                    let id = other
                        .and_then(|draft| draft.document_id)
                        .unwrap_or_else(|| reference.to_string());
                    let (doc, content) = sync_document(&handle.root_dir, conn, &id)?;
                    draft::open_for_document(conn, &doc, &content)?.0
                }
            };
            // The database stays held from here, so the version cannot move.
            let mut text = found.content.clone();
            let mut changes = Vec::with_capacity(edits.len());
            for edit in edits {
                changes.push(edit::change_set(&text, edit, &found.rel_path)?);
                text = edit::replace(&text, edit, &found.rel_path)?;
            }
            self.accept_changes(slug, conn, &found, found.version, "agent", changes, author)
        })
        .await;
        self.publish(slug).await;
        result
    }

    /// The one way the text of a draft changes. The caller holds the database of the project.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn accept_changes(
        &self,
        slug: &str,
        conn: &mut Connection,
        current: &Draft,
        version: i64,
        client_id: &str,
        changes: Vec<Value>,
        author: &CommitInfo,
    ) -> Result<Draft> {
        let session = self.sessions.open(
            slug,
            &current.draft_id,
            current.version,
            &current.draft_hash,
        );
        // Held until the changes are sent, so that editors get them in order.
        let mut session = session.lock().unwrap_or_else(PoisonError::into_inner);
        let updated = draft::apply_changes(conn, &current.draft_id, version, &changes, author)?;
        // An unchanged draft that followed an outside edit keeps its version.
        if session.version != current.version || session.hash != current.draft_hash {
            session.reset(&current.content, current.version, &current.draft_hash);
        }
        session.accept(
            changes
                .into_iter()
                .map(|changes| Update {
                    client_id: client_id.to_string(),
                    changes,
                })
                .collect(),
            &updated.draft_hash,
        );
        Ok(updated)
    }

    pub async fn get_draft(&self, slug: &str, draft_id: &str) -> Result<DraftView> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            // Looking at a draft is also when an outside edit of its document is noticed.
            if let Some(id) = draft::get(conn, draft_id)?.document_id {
                // A busy database leaves the edit to the next scan or read.
                match try_write(conn, |conn| sync_document(&handle.root_dir, conn, &id)) {
                    Ok(_) | Err(EngineError::DocumentNotFound(_)) => {}
                    Err(err) => return Err(err),
                }
            }
            Ok(())
        })
        .await?;
        self.publish(slug).await;
        self.view(slug, &handle, draft_id).await
    }

    /// The drafts that the Web UI shows.
    pub async fn list_drafts(&self, slug: &str) -> Result<Vec<Draft>> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| draft::list_visible(conn)).await
    }

    /// The drafts that the Web UI lists, without their text.
    pub async fn list_draft_summaries(&self, slug: &str) -> Result<Vec<DraftSummary>> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| draft::list_visible_summaries(conn)).await
    }

    pub async fn draft_of_document(&self, slug: &str, document_id: &str) -> Result<Option<Draft>> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            Ok(draft::of_document(conn, document_id)?.filter(Draft::is_visible))
        })
        .await
    }

    /// The live text and the draft text.
    pub async fn draft_texts(&self, slug: &str, draft_id: &str) -> Result<(String, String)> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let draft = draft::get(conn, draft_id)?;
            let live = match &draft.document_id {
                Some(id) => {
                    let doc = resolve_document_row(conn, id)?;
                    std::fs::read_to_string(handle.root_dir.join(&doc.rel_path)).unwrap_or_default()
                }
                None => String::new(),
            };
            Ok((normalize_newlines(&live), draft.content))
        })
        .await
    }

    /// Accepts the changes of one editor and sends them to the others.
    pub async fn change_draft(
        &self,
        slug: &str,
        draft_id: &str,
        version: i64,
        client_id: &str,
        session_id: Option<&str>,
        changes: Vec<Value>,
    ) -> Result<(i64, String)> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let current = draft::get(conn, draft_id)?;
            // An unchanged draft that was replaced has the same version as before.
            if current.version == 0
                && let Some(known) = session_id
            {
                let session =
                    self.sessions
                        .open(slug, draft_id, current.version, &current.draft_hash);
                let session = session.lock().unwrap_or_else(PoisonError::into_inner);
                if known != session.id {
                    return Err(EngineError::stale(
                        StaleReason::DraftChanged,
                        current.draft_hash,
                    ));
                }
            }
            let author = CommitInfo::user("");
            let updated =
                self.accept_changes(slug, conn, &current, version, client_id, changes, &author)?;
            Ok((updated.version, updated.draft_hash))
        })
        .await
    }

    /// The lines of a stream. It holds no project handle, so a rebuild or delete is not blocked.
    pub async fn draft_stream(
        &self,
        slug: &str,
        draft_id: &str,
        version: i64,
        session_id: &str,
    ) -> Result<mpsc::Receiver<String>> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let draft = draft::get(conn, draft_id)?;
            let live = live_state(&handle.root_dir, conn, &draft)?;
            let session = self
                .sessions
                .open(slug, draft_id, draft.version, &draft.draft_hash);
            let mut session = session.lock().unwrap_or_else(PoisonError::into_inner);
            refresh_session(&mut session, &draft, live);
            let stream = session.subscribe(version, session_id, &draft.content);
            // Checked last, because `stop` ends only the streams that are there already.
            if self.sessions.is_stopped() {
                return Err(EngineError::DatabaseUnavailable(
                    "the server is shutting down".to_string(),
                ));
            }
            Ok(stream)
        })
        .await
    }

    pub async fn discard_draft(&self, slug: &str, draft_id: &str) -> Result<Draft> {
        let (handle, _write_guard) = self.lock_project(slug).await?;
        let result = with_db(&handle, |conn| {
            let discarded = draft::discard(&handle.root_dir, conn, draft_id)?;
            // While the database is locked, so that nobody finds the draft gone and tells the
            // editors that the document was deleted.
            self.sessions.close(
                slug,
                draft_id,
                CloseReason::Discarded,
                discarded.document_id.clone(),
            );
            Ok(discarded)
        })
        .await;
        self.publish(slug).await;
        result
    }

    /// Save to Live: writes the file, creates a commit and deletes the draft.
    pub async fn save_draft(
        &self,
        slug: &str,
        draft_id: &str,
        request: SaveRequest,
    ) -> Result<SavedDraft> {
        let info = CommitInfo::user(request.summary.trim());
        let saved = self
            .save_draft_as(slug, draft_id, request, &info)
            .await?
            .value;
        Ok(SavedDraft {
            document_id: saved.id,
        })
    }

    /// Returns the live document as it is after the save.
    pub async fn save_draft_as(
        &self,
        slug: &str,
        draft_id: &str,
        request: SaveRequest,
        info: &CommitInfo,
    ) -> Result<Committed<DocumentRecord>> {
        let handle = self.get_project_handle(slug).await?;
        let key = with_db(&handle, |conn| {
            let found = draft::get(conn, draft_id)?;
            Ok(found.document_id.unwrap_or(found.rel_path))
        })
        .await?;
        drop(handle);
        let _file_guard = self.lock_files(slug, &[&key])?;
        let (handle, _write_guard) = self.lock_project(slug).await?;
        let result = with_db(&handle, |conn| {
            let saved = committed(conn, |conn| {
                let id = save(&handle, conn, draft_id, &request, info)?;
                resolve_document_row(conn, &id)
            })?;
            // While the database is locked, as in `discard_draft`.
            self.sessions.close(
                slug,
                draft_id,
                CloseReason::Saved,
                Some(saved.value.id.clone()),
            );
            Ok(saved)
        })
        .await;
        // After a failure too, because the note about a changed live document appears or is updated.
        self.changed(slug).await;
        result
    }

    pub async fn draft_attachments(&self, slug: &str, draft_id: &str) -> Result<Vec<Attachment>> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let draft = draft::get(conn, draft_id)?;
            let linked = linked_assets(&draft.content, &draft.rel_path);
            Ok(attachment::list(conn)?
                .into_iter()
                .filter(|a| a.draft_id.as_deref() == Some(draft_id) || linked.contains(&a.rel_path))
                .collect())
        })
        .await
    }

    /// The folder for the temporary file of an upload to this draft.
    pub async fn upload_folder(&self, slug: &str, draft_id: &str) -> Result<std::path::PathBuf> {
        let handle = self.get_project_handle(slug).await?;
        let draft = with_db(&handle, |conn| draft::get(conn, draft_id)).await?;
        let stem = RelPath::parse(&draft.rel_path)?.file_stem().to_string();
        let rel = format!("_assets/{}/x", attachment::safe_name(&stem));
        let path = attachment::asset_path(&handle.root_dir, &rel)?;
        let folder = path.parent().unwrap_or(&handle.root_dir).to_path_buf();
        std::fs::create_dir_all(&folder)
            .map_err(|e| EngineError::io_path(folder.display().to_string(), e))?;
        Ok(folder)
    }

    /// Takes over an uploaded file. Returns it with the link for the text.
    pub async fn add_attachment(
        &self,
        slug: &str,
        draft_id: &str,
        filename: &str,
        upload: tempfile::NamedTempFile,
    ) -> Result<(Attachment, String)> {
        let (handle, _write_guard) = self.lock_project(slug).await?;
        with_db(&handle, |conn| {
            let bytes = std::fs::read(upload.path())?;
            if bytes.len() as u64 > MAX_ATTACHMENT_BYTES {
                return Err(EngineError::AttachmentTooLarge(
                    MAX_ATTACHMENT_BYTES / 1024 / 1024,
                ));
            }
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let draft = draft::get(&tx, draft_id)?;
            let stem = RelPath::parse(&draft.rel_path)?.file_stem().to_string();
            let folder = attachment::safe_name(&stem);
            let name = attachment::safe_name(filename);
            let rel_path = attachment::new_rel_path(&tx, &folder, &name)?;
            let target = attachment::asset_path(&handle.root_dir, &rel_path)?;
            let added = Attachment {
                id: Uuid::new_v4().to_string(),
                document_id: draft.document_id.clone(),
                draft_id: Some(draft_id.to_string()),
                rel_path: rel_path.clone(),
                filename: filename.to_string(),
                mime_type: attachment::mime_type(&bytes, filename).to_string(),
                size_bytes: bytes.len() as i64,
                blob_hash: blobs::hash_bytes(&bytes),
            };
            attachment::insert(&tx, &added)?;
            upload
                .persist_noclobber(&target)
                .map_err(|e| EngineError::io_path(target.display().to_string(), e.error))?;
            if let Err(err) = tx.commit() {
                let _ = std::fs::remove_file(&target);
                return Err(err.into());
            }
            let link = links::link_to(&draft.rel_path, &rel_path);
            let markdown = if added.mime_type.starts_with("image/") {
                let alt = name
                    .rsplit_once('.')
                    .map_or(name.as_str(), |(stem, _)| stem);
                format!("![{alt}]({link})")
            } else {
                format!("[{name}]({link})")
            };
            Ok((added, markdown))
        })
        .await
    }

    /// Removes a file that belongs to the draft. A live file is removed by removing its links.
    pub async fn delete_attachment(
        &self,
        slug: &str,
        draft_id: &str,
        attachment_id: &str,
    ) -> Result<()> {
        let (handle, _write_guard) = self.lock_project(slug).await?;
        with_db(&handle, |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            draft::get(&tx, draft_id)?;
            let found = attachment::list(&tx)?
                .into_iter()
                .find(|a| a.id == attachment_id && a.draft_id.as_deref() == Some(draft_id))
                .ok_or_else(|| EngineError::AttachmentNotFound(attachment_id.to_string()))?;
            attachment::delete_row(&tx, &found.id)?;
            tx.commit()?;
            attachment::remove_files(&handle.root_dir, &[found.rel_path]);
            Ok(())
        })
        .await
    }
}

/// By draft ID, then the document by ID or path, then the path of the draft of a new document.
fn find_draft(conn: &Connection, reference: &str) -> Result<Option<Draft>> {
    if let Some(found) = draft::find(conn, reference)? {
        return Ok(Some(found));
    }
    match resolve_document_row(conn, reference) {
        Ok(doc) => draft::of_document(conn, &doc.id),
        Err(EngineError::DocumentNotFound(_)) => draft::new_at(conn, reference),
        Err(err) => Err(err),
    }
}

/// The lines around the two sides of a conflict that a merge with Confluence leaves in a draft.
pub(super) const CONFLICT_START: &str = "<<<<<<< This document";
pub(super) const CONFLICT_MIDDLE: &str = "======= Or in Confluence";
pub(super) const CONFLICT_END: &str = ">>>>>>> Confluence";

fn has_conflicts(content: &str) -> bool {
    content
        .lines()
        .any(|line| [CONFLICT_START, CONFLICT_MIDDLE, CONFLICT_END].contains(&line))
}

/// The path of a new document, which can still be changed when it is saved.
fn new_target(conn: &Connection, draft: &Draft, request: &SaveRequest) -> Result<RelPath> {
    let Some(filename) = request.filename.as_deref().map(str::trim) else {
        return RelPath::parse_doc(&draft.rel_path);
    };
    let mut name = filename.trim_start_matches('/').to_string();
    if !name.is_empty() && !name.to_ascii_lowercase().ends_with(".md") {
        name.push_str(".md");
    }
    let parent = match request.subproject_id.as_deref().map(str::trim) {
        Some(id) if !id.is_empty() => Some(
            conn.query_row(
                "SELECT relative_path FROM subprojects WHERE id = ?1",
                [id],
                |row| row.get::<_, String>(0),
            )
            .map_err(|_| EngineError::SubprojectNotFound(id.to_string()))?,
        ),
        // The location of a draft in a folder that does not exist yet has no ID.
        None if request.subproject_id.is_none() => draft
            .rel_path
            .rsplit_once('/')
            .map(|(parent, _)| parent.to_string()),
        _ => None,
    };
    RelPath::parse_doc(&match parent {
        Some(parent) => format!("{parent}/{name}"),
        None => name,
    })
}

fn save(
    handle: &ProjectHandle,
    conn: &mut Connection,
    draft_id: &str,
    request: &SaveRequest,
    info: &CommitInfo,
) -> Result<String> {
    let found = draft::get(conn, draft_id)?;
    // An outside edit of the live file is recorded before anything is compared.
    let live: Option<DocumentRecord> = match &found.document_id {
        Some(id) => Some(sync_document(&handle.root_dir, conn, id)?.0),
        None => None,
    };
    let found = draft::get(conn, draft_id)?;
    if found.draft_hash != request.expected_hash {
        return Err(EngineError::stale(
            StaleReason::DraftChanged,
            found.draft_hash,
        ));
    }
    let content = found.content.clone();
    if has_conflicts(&content) {
        return Err(EngineError::MergeConflicts);
    }
    let change = match &live {
        Some(doc) => {
            let known = request
                .base_blob_hash
                .as_deref()
                .or(found.base_blob_hash.as_deref());
            if Some(doc.hash.as_str()) != found.base_blob_hash.as_deref()
                && known != Some(doc.hash.as_str())
            {
                return Err(EngineError::stale(
                    StaleReason::LiveChanged,
                    doc.hash.clone(),
                ));
            }
            let current = std::fs::read_to_string(handle.root_dir.join(&doc.rel_path))?;
            if normalize_newlines(&current) == content {
                // Nothing to save.
                draft::discard(&handle.root_dir, conn, draft_id)?;
                return Ok(doc.id.clone());
            }
            Change::Update {
                document_id: doc.id.clone(),
                content,
            }
        }
        None => {
            let target = new_target(conn, &found, request)?;
            draft::check_new_path(&handle.root_dir, conn, &target, Some(draft_id))?;
            let content = links::rewrite(
                &content,
                &found.rel_path,
                target.as_str(),
                &Default::default(),
            );
            Change::Create {
                rel_path: target,
                content,
                id: None,
            }
        }
    };
    let applied = changes::apply(
        &handle.root_dir,
        &handle.config,
        conn,
        vec![change],
        info,
        Extra {
            saved_draft: Some(draft_id.to_string()),
            ..Extra::default()
        },
    )?;
    Ok(applied
        .documents
        .into_iter()
        .next()
        .expect("one change gives one document")
        .id)
}

#[cfg(test)]
pub(super) mod tests {
    use std::{collections::BTreeSet, fs, io::Write};

    use serde_json::json;

    use super::*;
    use crate::{engine::tests::Fixture, history::CommitFilter};

    impl Fixture {
        pub(in crate::engine) async fn open_draft(&self, document_id: &str) -> DraftView {
            self.engine.open_draft("proj", document_id).await.unwrap().0
        }

        /// Types at the end of the draft and returns the new version and hash.
        pub(in crate::engine) async fn type_text(
            &self,
            draft_id: &str,
            text: &str,
        ) -> (i64, String) {
            let view = self.engine.get_draft("proj", draft_id).await.unwrap();
            let length = view.draft.content.encode_utf16().count();
            let mut insert = vec![json!(0)];
            insert.extend(text.split('\n').map(|line| json!(line)));
            let change = if length == 0 {
                json!([insert])
            } else {
                json!([length, insert])
            };
            self.engine
                .change_draft(
                    "proj",
                    draft_id,
                    view.draft.version,
                    "test",
                    Some(&view.session),
                    vec![change],
                )
                .await
                .unwrap()
        }

        pub(in crate::engine) async fn upload(
            &self,
            draft_id: &str,
            name: &str,
            bytes: &[u8],
        ) -> (Attachment, String) {
            let folder = self.engine.upload_folder("proj", draft_id).await.unwrap();
            let mut file = tempfile::NamedTempFile::new_in(folder).unwrap();
            file.write_all(bytes).unwrap();
            self.engine
                .add_attachment("proj", draft_id, name, file)
                .await
                .unwrap()
        }

        pub(in crate::engine) async fn save(&self, draft_id: &str) -> Result<SavedDraft> {
            let expected_hash = self
                .engine
                .get_draft("proj", draft_id)
                .await?
                .draft
                .draft_hash;
            let request = SaveRequest {
                expected_hash,
                ..SaveRequest::default()
            };
            self.engine.save_draft("proj", draft_id, request).await
        }

        /// The summaries of all commits, newest first.
        pub(in crate::engine) async fn summaries(&self) -> Vec<String> {
            let page = self
                .engine
                .list_commits("proj", CommitFilter::default(), 200, None)
                .await
                .unwrap();
            page.commits.into_iter().map(|c| c.summary).collect()
        }

        /// The files in `_assets/`, relative to the project.
        pub(in crate::engine) fn assets(&self) -> BTreeSet<String> {
            let mut out = BTreeSet::new();
            let Ok(folders) = fs::read_dir(self.path("proj/_assets")) else {
                return out;
            };
            for folder in folders.map(|f| f.unwrap().path()) {
                for file in fs::read_dir(&folder).unwrap() {
                    let path = file.unwrap().path();
                    let rel = path.strip_prefix(self.path("proj")).unwrap();
                    out.insert(rel.to_str().unwrap().to_string());
                }
            }
            out
        }
    }

    /// The events that are queued in a stream.
    fn events(stream: &mut mpsc::Receiver<String>) -> Vec<Value> {
        std::iter::from_fn(|| stream.try_recv().ok())
            .map(|line| serde_json::from_str(&line).unwrap())
            .collect()
    }

    fn stale(result: Result<impl Sized>) -> StaleReason {
        match result {
            Err(EngineError::StaleVersion { reason, .. }) => reason,
            Err(err) => panic!("{err}"),
            Ok(_) => panic!("it was not rejected"),
        }
    }

    #[tokio::test]
    async fn opening_an_editor_leaves_nothing_visible() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let before = (f.read("proj/a.md"), f.summaries().await);

        let (first, created) = f.engine.open_draft("proj", &doc.id).await.unwrap();
        assert!(created);
        assert_eq!((first.draft.version, &first.draft.content), (0, &before.0));
        let (second, created) = f.engine.open_draft("proj", &doc.id).await.unwrap();
        assert!(!created);
        assert_eq!(second.draft.draft_id, first.draft.draft_id);
        assert!(f.engine.list_drafts("proj").await.unwrap().is_empty());
        assert!(
            f.engine
                .draft_of_document("proj", &doc.id)
                .await
                .unwrap()
                .is_none()
        );

        f.type_text(&first.draft.draft_id, "!").await;
        assert_eq!(f.engine.list_drafts("proj").await.unwrap().len(), 1);
        assert_eq!((f.read("proj/a.md"), f.summaries().await), before);
    }

    #[tokio::test]
    async fn save_to_live_writes_the_file_in_one_commit_and_deletes_the_draft() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let id = f.open_draft(&doc.id).await.draft.draft_id;
        let (_, hash) = f.type_text(&id, "\nmore 😀").await;
        let commits = f.summaries().await.len();

        let old = SaveRequest {
            expected_hash: doc.hash.clone(),
            ..SaveRequest::default()
        };
        assert_eq!(
            stale(f.engine.save_draft("proj", &id, old).await),
            StaleReason::DraftChanged
        );
        assert!(!f.read("proj/a.md").contains("more"));

        let request = SaveRequest {
            expected_hash: hash,
            summary: " Say more ".to_string(),
            ..SaveRequest::default()
        };
        let saved = f.engine.save_draft("proj", &id, request).await.unwrap();
        assert_eq!(saved.document_id, doc.id);
        assert!(f.read("proj/a.md").ends_with("\ntext\nmore 😀"));
        let summaries = f.summaries().await;
        assert_eq!(
            (summaries.len(), summaries[0].as_str()),
            (commits + 1, "Say more")
        );
        assert!(matches!(
            f.engine.get_draft("proj", &id).await,
            Err(EngineError::DraftNotFound(_))
        ));
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn a_draft_with_the_live_text_is_only_deleted() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let before = (f.read("proj/a.md"), f.summaries().await);
        let id = f.open_draft(&doc.id).await.draft.draft_id;
        let (version, _) = f.type_text(&id, "x").await;
        let length = before.0.encode_utf16().count();
        f.engine
            .change_draft(
                "proj",
                &id,
                version,
                "test",
                None,
                vec![json!([length, [1]])],
            )
            .await
            .unwrap();
        f.save(&id).await.unwrap();
        assert_eq!((f.read("proj/a.md"), f.summaries().await), before);
        assert!(f.engine.get_draft("proj", &id).await.is_err());
    }

    #[tokio::test]
    async fn a_changed_draft_locks_the_live_document() {
        let f = Fixture::new().await;
        f.engine
            .create_project("other", "Other", None)
            .await
            .unwrap();
        let doc = f.create("a.md", "text").await;
        let id = f.open_draft(&doc.id).await.draft.draft_id;
        f.type_text(&id, "!").await;
        let before = (f.read("proj/a.md"), f.summaries().await);

        let e = &f.engine;
        let hash = Some(doc.hash.as_str());
        for err in [
            e.update_document("proj", &doc.id, "new", hash, "")
                .await
                .err(),
            e.rename_document("proj", &doc.id, "b", hash).await.err(),
            e.move_document("proj", &doc.id, "x/a.md", hash).await.err(),
            e.move_document_across_projects("proj", &doc.id, "other", "a.md", hash)
                .await
                .err(),
        ] {
            assert_eq!(
                err.unwrap().to_string(),
                "'a.md' has a draft. Save or discard it first."
            );
        }
        assert_eq!((f.read("proj/a.md"), f.summaries().await), before);
        assert!(f.all("other").await.is_empty());

        e.discard_draft("proj", &id).await.unwrap();
        assert_eq!((f.read("proj/a.md"), f.summaries().await), before);
        e.rename_document("proj", &doc.id, "b", hash).await.unwrap();
    }

    #[tokio::test]
    async fn an_outside_edit_is_replaced_only_after_the_note_was_seen() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let id = f.open_draft(&doc.id).await.draft.draft_id;
        let (version, _) = f.type_text(&id, "\nfrom the draft").await;
        let session = f.engine.get_draft("proj", &id).await.unwrap().session;
        let mut stream = f
            .engine
            .draft_stream("proj", &id, version, &session)
            .await
            .unwrap();
        assert_eq!(events(&mut stream).len(), 1);

        f.write("proj/a.md", "outside");
        // Not `f.save`, because looking at the draft would already notice the edit.
        let expected_hash = blobs::hash_bytes(
            f.engine.list_drafts("proj").await.unwrap()[0]
                .content
                .as_bytes(),
        );
        let mut request = SaveRequest {
            expected_hash,
            ..SaveRequest::default()
        };
        assert_eq!(
            stale(f.engine.save_draft("proj", &id, request.clone()).await),
            StaleReason::LiveChanged
        );
        assert_eq!(f.read("proj/a.md"), "outside");
        assert_eq!(f.summaries().await[0], "Edit a.md outside the app");
        let note = events(&mut stream).pop().unwrap();
        assert_eq!(note["type"], "live_changed");
        // Still there after a reload.
        let view = f.engine.get_draft("proj", &id).await.unwrap();
        assert_eq!(
            (view.live.live_hash.as_str(), view.draft.version),
            (note["live_hash"].as_str().unwrap(), 1)
        );

        request.base_blob_hash = Some(view.live.live_hash.clone());
        f.engine.save_draft("proj", &id, request).await.unwrap();
        assert!(f.read("proj/a.md").ends_with("from the draft"));
        let (_, old) = f
            .engine
            .version_content("proj", &doc.id, &view.live.commit_hash)
            .await
            .unwrap();
        assert_eq!(old, "outside");
        assert_eq!(events(&mut stream).pop().unwrap()["reason"], "saved");
    }

    #[tokio::test]
    async fn an_idle_editor_is_told_about_an_outside_edit() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let original = f.read("proj/a.md");
        let id = f.open_draft(&doc.id).await.draft.draft_id;
        f.type_text(&id, "!").await;
        let view = f.engine.get_draft("proj", &id).await.unwrap();
        let mut stream = f
            .engine
            .draft_stream("proj", &id, 1, &view.session)
            .await
            .unwrap();
        events(&mut stream);
        f.engine.check_open_drafts().await;
        assert!(events(&mut stream).is_empty(), "nothing changed");

        f.write("proj/a.md", "outside");
        f.engine.check_open_drafts().await;
        f.engine.check_open_drafts().await;
        let received = events(&mut stream);
        assert_eq!(received.len(), 1, "{received:?}");
        assert_eq!(received[0]["type"], "live_changed");
        assert_eq!(received[0]["live_hash"], blobs::hash_bytes(b"outside"));
        assert_eq!(f.summaries().await[0], "Edit a.md outside the app");
        // The outside edit stays, and so does the draft.
        assert_eq!(f.read("proj/a.md"), "outside");
        let draft = f.engine.get_draft("proj", &id).await.unwrap().draft;
        assert_eq!(draft.content, view.draft.content);

        // The app itself still cannot change the live document.
        let update = f.engine.update_document("proj", &doc.id, "app", None, "");
        assert!(matches!(update.await, Err(EngineError::DraftExists(_))));
        assert_eq!(f.read("proj/a.md"), "outside");

        f.write("proj/a.md", &original);
        f.engine.check_open_drafts().await;
        assert_eq!(events(&mut stream)[0]["live_hash"], "", "the note is gone");
    }

    #[tokio::test]
    async fn only_drafts_with_an_open_editor_are_checked() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let view = f.open_draft(&doc.id).await;
        let id = view.draft.draft_id;
        let stream = f
            .engine
            .draft_stream("proj", &id, 0, &view.session)
            .await
            .unwrap();
        drop(stream);
        f.write("proj/a.md", "outside");
        let commits = f.summaries().await;
        f.engine.check_open_drafts().await;
        assert_eq!(f.summaries().await, commits);

        // An editor that comes back is told at the next check.
        let mut stream = f
            .engine
            .draft_stream("proj", &id, 0, &view.session)
            .await
            .unwrap();
        events(&mut stream);
        fs::remove_file(f.path("proj/a.md")).unwrap();
        f.engine.check_open_drafts().await;
        assert!(events(&mut stream).is_empty(), "left to the scan");
        f.write("proj/a.md", "outside");
        f.engine.check_open_drafts().await;
        // Without changes, the draft takes over the new text.
        let received = events(&mut stream);
        assert_eq!(received[0]["type"], "reset");
        assert_eq!(received[0]["content"], "outside");
    }

    #[tokio::test]
    async fn the_note_disappears_if_the_file_gets_its_old_text_back() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let original = f.read("proj/a.md");
        let id = f.open_draft(&doc.id).await.draft.draft_id;
        f.type_text(&id, "!").await;
        f.write("proj/a.md", "outside");
        f.engine.refresh_all().await.unwrap();
        assert!(
            !f.engine
                .get_draft("proj", &id)
                .await
                .unwrap()
                .live
                .live_hash
                .is_empty()
        );
        f.write("proj/a.md", &original);
        f.engine.refresh_all().await.unwrap();
        assert!(
            f.engine
                .get_draft("proj", &id)
                .await
                .unwrap()
                .live
                .live_hash
                .is_empty()
        );
        f.save(&id).await.unwrap();
    }

    #[tokio::test]
    async fn changes_need_the_current_version_and_reach_every_editor() {
        let f = Fixture::new().await;
        let view = f.engine.create_new_draft("proj", "new.md").await.unwrap();
        let id = view.draft.draft_id;
        let mut stream = f
            .engine
            .draft_stream("proj", &id, 0, &view.session)
            .await
            .unwrap();
        let change = |version, change: Value| {
            f.engine.change_draft(
                "proj",
                &id,
                version,
                "me",
                Some(&view.session),
                vec![change],
            )
        };
        assert_eq!(change(0, json!([[0, "ab"]])).await.unwrap().0, 1);
        assert_eq!(
            stale(change(0, json!([[0, "x"]])).await),
            StaleReason::DraftChanged
        );
        assert_eq!(change(1, json!([1])).await.unwrap_err().status_code(), 400);
        let (version, hash) = change(1, json!([2, [0, "c"]])).await.unwrap();
        assert_eq!((version, hash), (2, blobs::hash_bytes(b"abc")));

        let received = events(&mut stream);
        let changes: Vec<_> = received
            .iter()
            .skip(1)
            .map(|e| (&e["version"], &e["updates"][0]["changes"]))
            .collect();
        assert_eq!(
            changes,
            [
                (&json!(0), &json!([[0, "ab"]])),
                (&json!(1), &json!([2, [0, "c"]]))
            ]
        );
    }

    #[tokio::test]
    async fn an_unchanged_draft_follows_the_live_document() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let view = f.open_draft(&doc.id).await;
        let id = view.draft.draft_id;
        let mut stream = f
            .engine
            .draft_stream("proj", &id, 0, &view.session)
            .await
            .unwrap();
        events(&mut stream);

        let updated = f
            .engine
            .update_document("proj", &doc.id, "new text", Some(&doc.hash), "")
            .await
            .unwrap();
        f.engine
            .move_document("proj", &doc.id, "x/b.md", Some(&updated.hash))
            .await
            .unwrap();
        let received = events(&mut stream);
        assert!(
            received.iter().all(|e| e["type"] == "reset"),
            "{received:?}"
        );
        let now = f.engine.get_draft("proj", &id).await.unwrap();
        assert_eq!(
            (now.draft.version, now.draft.rel_path.as_str()),
            (0, "x/b.md")
        );
        assert_eq!(now.draft.content, f.read("proj/x/b.md"));
        assert_eq!(received.last().unwrap()["content"], now.draft.content);
        // An editor that missed the reset has the right version, but not the right text.
        let late =
            f.engine
                .change_draft("proj", &id, 0, "me", Some(&view.session), vec![json!([])]);
        assert_eq!(stale(late.await), StaleReason::DraftChanged);
    }

    #[tokio::test]
    async fn a_draft_follows_an_outside_rename_with_its_links() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let id = f.open_draft(&doc.id).await.draft.draft_id;
        let (_, markdown) = f.upload(&id, "flow.png", b"\x89PNG 1").await;
        assert!(markdown.starts_with("![flow](./_assets/a/"), "{markdown}");
        f.type_text(&id, &markdown).await;

        fs::create_dir(f.path("proj/x")).unwrap();
        fs::rename(f.path("proj/a.md"), f.path("proj/x/b.md")).unwrap();
        f.engine.refresh_all().await.unwrap();
        let draft = f.engine.get_draft("proj", &id).await.unwrap().draft;
        assert_eq!(draft.rel_path, "x/b.md");
        assert_eq!(draft.document_id.as_deref(), Some(doc.id.as_str()));
        assert!(
            draft.content.contains("![flow](../_assets/a/"),
            "{}",
            draft.content
        );

        f.save(&id).await.unwrap();
        assert_eq!(f.assets().len(), 1);
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn deleting_the_document_deletes_the_draft_and_its_files() {
        for outside in [false, true] {
            let f = Fixture::new().await;
            let doc = f.create("x/a.md", "text").await;
            let id = f.open_draft(&doc.id).await.draft.draft_id;
            f.upload(&id, "flow.png", b"\x89PNG 1").await;
            f.type_text(&id, "!").await;
            let session = f.engine.get_draft("proj", &id).await.unwrap().session;
            let mut stream = f
                .engine
                .draft_stream("proj", &id, 1, &session)
                .await
                .unwrap();
            events(&mut stream);

            if outside {
                fs::remove_dir_all(f.path("proj/x")).unwrap();
                // Not noticed yet, so the draft stays.
                assert!(matches!(
                    f.save(&id).await,
                    Err(EngineError::DocumentNotFound(_))
                ));
                assert!(!f.path("proj/x").exists());
                f.engine.refresh_all().await.unwrap();
            } else {
                f.engine
                    .delete_document("proj", &doc.id, Some(&doc.hash))
                    .await
                    .unwrap();
            }
            assert_eq!(events(&mut stream).pop().unwrap()["reason"], "deleted");
            assert!(matches!(
                f.save(&id).await,
                Err(EngineError::DraftNotFound(_))
            ));
            assert!(f.assets().is_empty(), "outside: {outside}");
            assert!(!f.path("proj/x/a.md").exists());
        }
    }

    #[tokio::test]
    async fn a_new_document_is_a_visible_draft_until_it_is_saved() {
        let f = Fixture::new().await;
        f.create("taken.md", "x").await;
        f.create("sub/x.md", "x").await;
        let sub = f.subproject("sub").await.id;
        let id = f
            .engine
            .create_new_draft("proj", "new.md")
            .await
            .unwrap()
            .draft
            .draft_id;
        assert_eq!(f.engine.list_drafts("proj").await.unwrap().len(), 1);
        assert!(!f.path("proj/new.md").exists());
        for path in ["taken.md", "new.md"] {
            assert!(matches!(
                f.engine.create_new_draft("proj", path).await,
                Err(EngineError::AlreadyExists(_))
            ));
        }
        assert!(matches!(
            f.engine.create_document("proj", "new.md", "x").await,
            Err(EngineError::AlreadyExists(_))
        ));

        let (_, markdown) = f.upload(&id, "spec.pdf", b"%PDF-1").await;
        let (_, hash) = f.type_text(&id, &markdown).await;
        let mut request = SaveRequest {
            expected_hash: hash,
            subproject_id: Some(sub),
            filename: Some("x".to_string()),
            ..SaveRequest::default()
        };
        assert!(matches!(
            f.engine.save_draft("proj", &id, request.clone()).await,
            Err(EngineError::AlreadyExists(_))
        ));
        request.filename = Some("moved".to_string());
        f.engine.save_draft("proj", &id, request).await.unwrap();
        let text = f.read("proj/sub/moved.md");
        assert!(text.contains("[spec.pdf](../_assets/new/"), "{text}");
        assert_eq!(f.assets().len(), 1);
        assert!(f.engine.list_drafts("proj").await.unwrap().is_empty());
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn saving_keeps_linked_files_and_deletes_the_others() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let id = f.open_draft(&doc.id).await.draft.draft_id;
        let (linked, markdown) = f.upload(&id, "a b.png", b"\x89PNG 1").await;
        f.upload(&id, "a b.png", b"\x89PNG 2").await;
        assert_eq!(f.assets().len(), 2);
        f.type_text(&id, &markdown).await;
        f.save(&id).await.unwrap();
        assert_eq!(f.assets(), BTreeSet::from([linked.rel_path.clone()]));

        // The next draft links the live file and has one of its own.
        let id = f.open_draft(&doc.id).await.draft.draft_id;
        let (own, markdown) = f.upload(&id, "own.png", b"\x89PNG 3").await;
        f.type_text(&id, &markdown).await;
        let listed = f.engine.draft_attachments("proj", &id).await.unwrap();
        assert_eq!(listed.len(), 2);
        let live_id = &listed.iter().find(|a| a.draft_id.is_none()).unwrap().id;
        assert!(matches!(
            f.engine.delete_attachment("proj", &id, live_id).await,
            Err(EngineError::AttachmentNotFound(_))
        ));
        f.engine.discard_draft("proj", &id).await.unwrap();
        assert!(!f.assets().contains(&own.rel_path));
        assert_eq!(f.assets(), BTreeSet::from([linked.rel_path]));
    }

    #[tokio::test]
    async fn a_shared_image_stays_until_the_last_link_is_gone() {
        let f = Fixture::new().await;
        let a = f.create("a.md", "text").await;
        let id = f.open_draft(&a.id).await.draft.draft_id;
        let (_, markdown) = f.upload(&id, "flow.png", b"\x89PNG 1").await;
        f.type_text(&id, &markdown).await;
        f.save(&id).await.unwrap();
        let b = f.create("b.md", &markdown).await;

        f.engine
            .update_document("proj", &a.id, "no link", None, "")
            .await
            .unwrap();
        assert_eq!(f.assets().len(), 1);
        // A draft counts too.
        let c = f.create("c.md", "text").await;
        let draft = f.open_draft(&c.id).await.draft.draft_id;
        f.type_text(&draft, &markdown).await;
        f.engine
            .update_document("proj", &b.id, "no link", None, "")
            .await
            .unwrap();
        assert_eq!(f.assets().len(), 1);
        f.save(&draft).await.unwrap();
        f.engine
            .update_document("proj", &c.id, "no link", None, "")
            .await
            .unwrap();
        assert!(f.assets().is_empty());
        f.assert_consistent("proj").await;
    }

    /// A live image that no document links to anymore, only the returned draft of `b.md`.
    async fn image_of_one_draft(f: &Fixture) -> String {
        let a = f.create("a.md", "text").await;
        let id = f.open_draft(&a.id).await.draft.draft_id;
        let (_, markdown) = f.upload(&id, "flow.png", b"\x89PNG 1").await;
        f.type_text(&id, &markdown).await;
        f.save(&id).await.unwrap();
        let b = f.create("b.md", "text").await;
        let draft = f.open_draft(&b.id).await.draft.draft_id;
        f.type_text(&draft, &markdown).await;
        f.engine
            .update_document("proj", &a.id, "no link", None, "")
            .await
            .unwrap();
        assert_eq!(f.assets().len(), 1);
        draft
    }

    #[tokio::test]
    async fn discarding_the_last_draft_that_links_a_live_file_deletes_it() {
        let f = Fixture::new().await;
        let draft = image_of_one_draft(&f).await;
        let image = f.assets().pop_first().unwrap();
        let before = f.engine.head("proj").await.unwrap();

        f.engine.discard_draft("proj", &draft).await.unwrap();
        assert!(f.assets().is_empty());
        let name = image.rsplit('/').next().unwrap();
        let summaries = f.summaries().await;
        assert_eq!(summaries[0], format!("Delete {name}"));
        // The scan has nothing left to report as an outside change.
        f.engine.refresh_all().await.unwrap();
        assert_eq!(f.summaries().await, summaries);
        assert_eq!(
            f.engine.asset_at("proj", &before, &image).await.unwrap(),
            b"\x89PNG 1"
        );
    }

    #[tokio::test]
    async fn discarding_a_draft_keeps_a_live_file_that_is_still_used() {
        // By another draft.
        let f = Fixture::new().await;
        let draft = image_of_one_draft(&f).await;
        let image = f.assets();
        let link = format!("![x](./{})", image.first().unwrap());
        let other = f
            .engine
            .create_new_draft("proj", "new.md")
            .await
            .unwrap()
            .draft
            .draft_id;
        f.type_text(&other, &link).await;
        let commits = f.summaries().await;
        f.engine.discard_draft("proj", &draft).await.unwrap();
        assert_eq!((f.assets(), f.summaries().await), (image, commits));

        // By a document that was moved outside the app and not scanned yet.
        let f = Fixture::new().await;
        let draft = image_of_one_draft(&f).await;
        let image = f.assets();
        let link = format!("![x](./{})", image.first().unwrap());
        f.create("c.md", &link).await;
        fs::rename(f.path("proj/c.md"), f.path("proj/d.md")).unwrap();
        f.engine.discard_draft("proj", &draft).await.unwrap();
        assert_eq!(f.assets(), image);
    }

    #[tokio::test]
    async fn deleting_a_subproject_keeps_the_live_files_of_its_documents() {
        let f = Fixture::new().await;
        let doc = f.create("sub/a.md", "text").await;
        let id = f.open_draft(&doc.id).await.draft.draft_id;
        let (_, markdown) = f.upload(&id, "flow.png", b"\x89PNG 1").await;
        f.type_text(&id, &markdown).await;
        f.save(&id).await.unwrap();
        // The draft of a new document in the same folder links the same image.
        let new = f
            .engine
            .create_new_draft("proj", "sub/new.md")
            .await
            .unwrap()
            .draft
            .draft_id;
        f.type_text(&new, &markdown).await;
        let sub = f.subproject("sub").await.id;
        f.engine.delete_subproject("proj", &sub).await.unwrap();
        assert_eq!(f.assets().len(), 1);
    }

    #[tokio::test]
    async fn an_open_stream_blocks_neither_a_rebuild_nor_a_delete() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let id = f.open_draft(&doc.id).await.draft.draft_id;
        f.type_text(&id, "!").await;
        let session = f.engine.get_draft("proj", &id).await.unwrap().session;
        let mut stream = f
            .engine
            .draft_stream("proj", &id, 1, &session)
            .await
            .unwrap();

        f.db("proj").execute_batch("DROP TABLE documents").unwrap();
        f.engine.refresh_all().await.unwrap();
        f.recover("proj", crate::discovery::RecoveryAction::RebuildProjectDb)
            .await
            .unwrap();
        events(&mut stream);
        assert!(matches!(
            stream.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        ));
        let view = f.engine.get_draft("proj", &id).await.unwrap();
        assert!(view.draft.content.ends_with("text!"));
        assert_ne!(view.session, session);

        let _stream = f
            .engine
            .draft_stream("proj", &id, 1, &view.session)
            .await
            .unwrap();
        f.engine.delete_project("proj").await.unwrap();
        f.engine.stop_streams();
        assert!(f.engine.draft_stream("proj", &id, 1, "").await.is_err());
    }

    #[tokio::test]
    async fn deleting_a_subproject_deletes_the_files_of_its_new_document_drafts() {
        let f = Fixture::new().await;
        f.create("sub/x.md", "x").await;
        let id = f
            .engine
            .create_new_draft("proj", "sub/new.md")
            .await
            .unwrap()
            .draft
            .draft_id;
        f.upload(&id, "flow.png", b"\x89PNG 1").await;
        let sub = f.subproject("sub").await.id;
        f.engine.delete_subproject("proj", &sub).await.unwrap();
        assert!(f.engine.list_drafts("proj").await.unwrap().is_empty());
        assert!(f.assets().is_empty(), "{:?}", f.assets());
    }

    #[tokio::test]
    async fn a_draft_survives_a_restart_and_its_editor_gets_the_whole_text() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let live = f.read("proj/a.md");
        let id = f.open_draft(&doc.id).await.draft.draft_id;
        let (version, hash) = f.type_text(&id, " typed 😀").await;
        let session = f.engine.get_draft("proj", &id).await.unwrap().session;
        let Fixture { dir, engine } = f;
        drop(engine);

        let (engine, _) = KnowledgeEngine::open(dir.path().to_path_buf()).unwrap();
        let mut stream = engine
            .draft_stream("proj", &id, version, &session)
            .await
            .unwrap();
        let received = events(&mut stream);
        assert_eq!(received[1]["type"], "reset", "{received:?}");
        assert_eq!(received[1]["content"], format!("{live} typed 😀"));
        assert_eq!(received[1]["hash"], hash);
        assert_ne!(received[1]["session"], session);
        assert_eq!(
            fs::read_to_string(dir.path().join("proj/a.md")).unwrap(),
            live
        );
    }

    #[tokio::test]
    async fn an_upload_that_is_too_large_leaves_nothing() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let id = f.open_draft(&doc.id).await.draft.draft_id;
        let folder = f.engine.upload_folder("proj", &id).await.unwrap();
        let file = tempfile::NamedTempFile::new_in(folder).unwrap();
        file.as_file().set_len(MAX_ATTACHMENT_BYTES + 1).unwrap();
        let result = f.engine.add_attachment("proj", &id, "a.bin", file).await;
        assert_eq!(result.unwrap_err().status_code(), 413);
        assert!(f.assets().is_empty(), "{:?}", f.assets());
        let listed = f.engine.draft_attachments("proj", &id).await.unwrap();
        assert!(listed.is_empty());
    }

    #[tokio::test]
    async fn a_new_document_stays_in_its_folder_if_no_location_is_sent() {
        let f = Fixture::new().await;
        // The folder does not exist yet, so it has no ID that could be sent.
        let view = f.engine.create_new_draft("proj", "later/new.md").await;
        let id = view.unwrap().draft.draft_id;
        let (_, hash) = f.type_text(&id, "text").await;
        assert!(!f.path("proj/later").exists());
        let request = SaveRequest {
            expected_hash: hash,
            filename: Some("renamed".to_string()),
            ..SaveRequest::default()
        };
        f.engine.save_draft("proj", &id, request).await.unwrap();
        assert!(f.read("proj/later/renamed.md").ends_with("text"));
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn no_stream_is_opened_once_the_server_stops() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let view = f.open_draft(&doc.id).await;
        let id = view.draft.draft_id;
        let open = || f.engine.draft_stream("proj", &id, 0, &view.session);
        let mut stream = open().await.unwrap();
        f.engine.stop_streams();
        events(&mut stream);
        assert!(stream.recv().await.is_none());
        assert_eq!(open().await.unwrap_err().status_code(), 503);
    }

    fn replacing(old: &str, new: &str) -> [Edit; 1] {
        [Edit {
            old_string: old.to_string(),
            new_string: new.to_string(),
            replace_all: false,
        }]
    }

    #[tokio::test]
    async fn an_edit_of_an_agent_reaches_the_open_editor() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "😀 one\n\ntwo").await;
        let id = f.open_draft(&doc.id).await.draft.draft_id;
        let (version, _) = f.type_text(&id, " typed").await;
        let view = f.engine.get_draft("proj", &id).await.unwrap();
        let mut stream = f
            .engine
            .draft_stream("proj", &id, version, &view.session)
            .await
            .unwrap();
        events(&mut stream);

        let agent = CommitInfo::agent("claude", "");
        let edited = f
            .engine
            .edit_draft("proj", "a.md", &replacing("one", "1"), &agent)
            .await
            .unwrap();
        assert!(edited.content.ends_with("😀 1\n\ntwo typed"));
        assert_eq!(edited.draft_id, id);
        assert_eq!(
            (
                edited.updated_by_type.as_str(),
                edited.updated_by_name.as_str()
            ),
            ("agent", "claude")
        );
        let received = events(&mut stream);
        assert_eq!(received.len(), 1, "{received:?}");
        assert_eq!(received[0]["type"], "changes");
        assert_eq!(received[0]["version"], version);
        assert_eq!(received[0]["updates"][0]["client_id"], "agent");
        let change = &received[0]["updates"][0]["changes"];
        assert_eq!(
            draft::changeset::apply(&view.draft.content, change).unwrap(),
            edited.content
        );
        assert!(!f.read("proj/a.md").contains("typed"));

        f.type_text(&id, "!").await;
        let last = f.engine.get_draft("proj", &id).await.unwrap().draft;
        assert_eq!(last.updated_by_type, "user");
    }

    #[tokio::test]
    async fn an_idle_editor_gets_an_outside_edit_before_the_edit_of_an_agent() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let view = f.open_draft(&doc.id).await;
        let id = view.draft.draft_id;
        let mut stream = f
            .engine
            .draft_stream("proj", &id, 0, &view.session)
            .await
            .unwrap();
        events(&mut stream);

        f.write("proj/a.md", "a longer text from outside");
        let agent = CommitInfo::agent("claude", "");
        let edited = f
            .engine
            .edit_draft("proj", &doc.id, &replacing("outside", "elsewhere"), &agent)
            .await
            .unwrap();

        // Follows the stream as an editor does.
        let mut shown = Ok(view.draft.content);
        for event in events(&mut stream) {
            if event["type"] == "reset" {
                shown = Ok(event["content"].as_str().unwrap().to_string());
            }
            for update in event["updates"].as_array().into_iter().flatten() {
                shown = shown.and_then(|text| draft::changeset::apply(&text, &update["changes"]));
            }
        }
        assert_eq!(shown.unwrap(), edited.content);
    }

    #[tokio::test]
    async fn an_agent_writes_a_new_document_as_a_draft() {
        let f = Fixture::new().await;
        let agent = CommitInfo::agent("claude", "Add it");
        let e = &f.engine;
        let commits = f.summaries().await;
        let created = e
            .create_new_draft_as("proj", "x/new.md", "one\r\ntwo", &agent)
            .await
            .unwrap();
        assert_eq!(created.content, "one\ntwo");
        assert_eq!(created.updated_by_name, "claude");
        assert!(!f.path("proj/x/new.md").exists());
        assert_eq!(f.summaries().await, commits);

        let (read, live_hash) = e.read_draft("proj", "x/new.md").await.unwrap();
        assert_eq!(
            (&read.draft_id, live_hash),
            (&created.draft_id, None::<String>)
        );
        let edited = e
            .edit_draft("proj", "x/new.md", &replacing("two", "2"), &agent)
            .await
            .unwrap();
        let save = |hash: &str| {
            let request = SaveRequest {
                expected_hash: hash.to_string(),
                ..SaveRequest::default()
            };
            e.save_draft_as("proj", &created.draft_id, request, &agent)
        };
        assert_eq!(
            stale(save(&created.draft_hash).await),
            StaleReason::DraftChanged
        );
        let saved = save(&edited.draft_hash).await.unwrap();
        assert_eq!(saved.value.rel_path, "x/new.md");
        assert!(f.read("proj/x/new.md").ends_with("one\n2"));
        assert_eq!(f.summaries().await[0], "Add it");
        assert_eq!(Some(e.head("proj").await.unwrap()), saved.commit_hash);
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn a_failed_edit_leaves_no_draft_that_counts() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let agent = CommitInfo::agent("claude", "");
        let e = &f.engine;
        let failed = e
            .edit_draft("proj", "a.md", &replacing("missing", "x"), &agent)
            .await;
        assert_eq!(failed.unwrap_err().code(), "TEXT_NOT_FOUND");
        assert!(e.list_drafts("proj").await.unwrap().is_empty());
        assert!(matches!(
            e.read_draft("proj", "a.md").await,
            Err(EngineError::DraftNotFound(_))
        ));
        e.update_document("proj", &doc.id, "live", Some(&doc.hash), "")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn reading_a_draft_shows_that_the_live_document_changed() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let agent = CommitInfo::agent("claude", "Merge");
        let e = &f.engine;
        let edited = e
            .edit_draft("proj", &doc.id, &replacing("text", "draft"), &agent)
            .await
            .unwrap();
        let (_, live) = e.read_draft("proj", &edited.draft_id).await.unwrap();
        assert_eq!(live, edited.base_blob_hash);

        f.write("proj/a.md", "outside");
        let (read, live) = e.read_draft("proj", "a.md").await.unwrap();
        assert_eq!(live, Some(blobs::hash_bytes(b"outside")));
        assert_ne!(live, read.base_blob_hash);
        let mut request = SaveRequest {
            expected_hash: read.draft_hash,
            ..SaveRequest::default()
        };
        let save = |request| e.save_draft_as("proj", &edited.draft_id, request, &agent);
        assert_eq!(stale(save(request.clone()).await), StaleReason::LiveChanged);
        request.base_blob_hash = live;
        save(request).await.unwrap();
        assert!(f.read("proj/a.md").ends_with("draft"));
    }

    #[tokio::test]
    async fn an_outside_edit_found_while_reading_a_draft_refreshes_the_pages() {
        let f = Fixture::new().await;
        f.create("a.md", "text").await;
        let agent = CommitInfo::agent("claude", "");
        f.engine
            .edit_draft("proj", "a.md", &replacing("text", "draft"), &agent)
            .await
            .unwrap();
        f.write("proj/a.md", "outside");
        let before = f.engine.revision();
        f.engine.read_draft("proj", "a.md").await.unwrap();
        assert_eq!(f.summaries().await[0], "Edit a.md outside the app");
        assert_ne!(f.engine.revision(), before);
    }
}
