//! The rows of `document_drafts`.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use crate::{
    attachment,
    config::ProjectConfig,
    db::utc_now_rfc3339,
    document::{DocumentRecord, document::ensure_subproject_rows},
    draft::changeset,
    error::{EngineError, Result, StaleReason},
    history::{self, CommitInfo, blobs::hash_bytes},
    path::{RelPath, ensure_within_root},
};

#[derive(Debug, Clone, Serialize)]
pub struct Draft {
    pub draft_id: String,
    pub document_id: Option<String>,
    pub subproject_id: Option<String>,
    pub rel_path: String,
    pub base_blob_hash: Option<String>,
    pub content: String,
    #[serde(rename = "hash")]
    pub draft_hash: String,
    pub version: i64,
    pub updated_by_type: String,
    pub updated_by_name: String,
    pub created_at: String,
    pub updated_at: String,
}

impl Draft {
    /// An unchanged draft of an existing document contains nothing new and is not shown.
    pub fn is_visible(&self) -> bool {
        self.version >= 1 || self.document_id.is_none()
    }
}

const COLUMNS: &str = "draft_id, document_id, subproject_id, rel_path, base_blob_hash, content,
                       draft_hash, version, updated_by_type, updated_by_name, created_at,
                       updated_at";

fn row_to_draft(row: &Row<'_>) -> rusqlite::Result<Draft> {
    Ok(Draft {
        draft_id: row.get(0)?,
        document_id: row.get(1)?,
        subproject_id: row.get(2)?,
        rel_path: row.get(3)?,
        base_blob_hash: row.get(4)?,
        content: row.get(5)?,
        draft_hash: row.get(6)?,
        version: row.get(7)?,
        updated_by_type: row.get(8)?,
        updated_by_name: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
    })
}

fn find_by(conn: &Connection, column: &str, value: &str) -> Result<Option<Draft>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM document_drafts WHERE {column} = ?1"),
            [value],
            row_to_draft,
        )
        .optional()?)
}

pub fn find(conn: &Connection, draft_id: &str) -> Result<Option<Draft>> {
    find_by(conn, "draft_id", draft_id)
}

pub fn get(conn: &Connection, draft_id: &str) -> Result<Draft> {
    find(conn, draft_id)?.ok_or_else(|| EngineError::DraftNotFound(draft_id.to_string()))
}

pub fn of_document(conn: &Connection, document_id: &str) -> Result<Option<Draft>> {
    find_by(conn, "document_id", document_id)
}

/// The draft of a new document at this path.
pub fn new_at(conn: &Connection, rel_path: &str) -> Result<Option<Draft>> {
    Ok(find_by(conn, "rel_path", rel_path)?.filter(|d| d.document_id.is_none()))
}

/// Whether the document is locked by a draft that contains a change.
pub fn has_changes(conn: &Connection, document_id: &str) -> Result<bool> {
    Ok(of_document(conn, document_id)?.is_some_and(|d| d.version >= 1))
}

pub fn list_visible(conn: &Connection) -> Result<Vec<Draft>> {
    let drafts = conn
        .prepare(&format!(
            "SELECT {COLUMNS} FROM document_drafts
             WHERE version >= 1 OR document_id IS NULL
             ORDER BY rel_path"
        ))?
        .query_map([], row_to_draft)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(drafts)
}

/// What a list of drafts on a page shows. It leaves out the text, which can be large.
#[derive(Debug, Clone)]
pub struct DraftSummary {
    pub draft_id: String,
    pub document_id: Option<String>,
    pub rel_path: String,
    pub updated_by_type: String,
    pub updated_by_name: String,
    pub updated_at: String,
}

impl DraftSummary {
    pub fn file_name(&self) -> &str {
        self.rel_path.rsplit('/').next().unwrap_or(&self.rel_path)
    }
}

/// The same drafts as `list_visible`, in the same order.
pub fn list_visible_summaries(conn: &Connection) -> Result<Vec<DraftSummary>> {
    let drafts = conn
        .prepare(
            "SELECT draft_id, document_id, rel_path, updated_by_type, updated_by_name, updated_at
             FROM document_drafts
             WHERE version >= 1 OR document_id IS NULL
             ORDER BY rel_path",
        )?
        .query_map([], |row| {
            Ok(DraftSummary {
                draft_id: row.get(0)?,
                document_id: row.get(1)?,
                rel_path: row.get(2)?,
                updated_by_type: row.get(3)?,
                updated_by_name: row.get(4)?,
                updated_at: row.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(drafts)
}

/// CodeMirror counts `\r\n` and `\r` as one line break, and every position has to match.
fn editor_text(content: &str) -> String {
    content.replace("\r\n", "\n").replace('\r', "\n")
}

/// An unchanged draft follows the live document.
pub fn refresh_unchanged(conn: &Connection, doc: &DocumentRecord, content: &str) -> Result<()> {
    let text = editor_text(content);
    let updated = conn.execute(
        "UPDATE OR IGNORE document_drafts
         SET rel_path = ?1, subproject_id = ?2, base_blob_hash = ?3, content = ?4,
             draft_hash = ?5, updated_at = ?6
         WHERE document_id = ?7 AND version = 0",
        params![
            doc.rel_path,
            doc.subproject_id,
            doc.hash,
            text,
            hash_bytes(text.as_bytes()),
            utc_now_rfc3339(),
            doc.id
        ],
    )?;
    if updated == 0 {
        // Another draft holds the path, so the unchanged one is dropped.
        conn.execute(
            "DELETE FROM document_drafts WHERE document_id = ?1 AND version = 0 AND rel_path != ?2",
            params![doc.id, doc.rel_path],
        )?;
    }
    Ok(())
}

fn insert(conn: &Connection, draft: &Draft) -> Result<()> {
    conn.execute(
        "INSERT INTO document_drafts (draft_id, document_id, subproject_id, rel_path,
             base_blob_hash, content, draft_hash, version, updated_by_type, updated_by_name,
             created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            draft.draft_id,
            draft.document_id,
            draft.subproject_id,
            draft.rel_path,
            draft.base_blob_hash,
            draft.content,
            draft.draft_hash,
            draft.version,
            draft.updated_by_type,
            draft.updated_by_name,
            draft.created_at,
            draft.updated_at
        ],
    )?;
    Ok(())
}

fn blank(rel_path: String, content: String) -> Draft {
    let now = utc_now_rfc3339();
    Draft {
        draft_id: Uuid::new_v4().to_string(),
        document_id: None,
        subproject_id: None,
        rel_path,
        base_blob_hash: None,
        draft_hash: hash_bytes(content.as_bytes()),
        content,
        version: 0,
        updated_by_type: "user".to_string(),
        updated_by_name: "user".to_string(),
        created_at: now.clone(),
        updated_at: now,
    }
}

/// Opens the draft of a document, or creates it from the live text. Returns whether it is new.
pub fn open_for_document(
    conn: &mut Connection,
    doc: &DocumentRecord,
    live: &str,
) -> Result<(Draft, bool)> {
    // A draft that is already up to date is only read.
    if let Some(draft) = of_document(conn, &doc.id)?
        && (draft.version >= 1
            || (draft.base_blob_hash.as_deref() == Some(doc.hash.as_str())
                && draft.rel_path == doc.rel_path
                && draft.subproject_id == doc.subproject_id
                && draft.content == editor_text(live)))
    {
        return Ok((draft, false));
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing = of_document(&tx, &doc.id)?;
    let created = existing.is_none();
    match existing {
        Some(draft) if draft.version >= 1 => {}
        Some(_) => refresh_unchanged(&tx, doc, live)?,
        None => {
            if find_by(&tx, "rel_path", &doc.rel_path)?.is_some() {
                return Err(EngineError::AlreadyExists(format!(
                    "a draft of a new document already uses '{}'",
                    doc.rel_path
                )));
            }
            let mut draft = blank(doc.rel_path.clone(), editor_text(live));
            draft.document_id = Some(doc.id.clone());
            draft.subproject_id = doc.subproject_id.clone();
            draft.base_blob_hash = Some(doc.hash.clone());
            insert(&tx, &draft)?;
        }
    }
    let draft =
        of_document(&tx, &doc.id)?.ok_or_else(|| EngineError::DraftNotFound(doc.id.clone()))?;
    tx.commit()?;
    Ok((draft, created))
}

/// Fails if a document, a file or another draft has this path.
pub fn check_new_path(
    project_root: &Path,
    conn: &Connection,
    rel: &RelPath,
    own_draft: Option<&str>,
) -> Result<()> {
    let target = rel.join_fs(project_root);
    ensure_within_root(project_root, &target)?;
    let document: Option<String> = conn
        .query_row(
            "SELECT id FROM documents WHERE rel_path = ?1",
            [rel.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    let draft =
        find_by(conn, "rel_path", rel.as_str())?.filter(|d| Some(d.draft_id.as_str()) != own_draft);
    if document.is_some() || draft.is_some() || std::fs::symlink_metadata(&target).is_ok() {
        return Err(EngineError::already_exists_in(project_root, rel.as_str()));
    }
    Ok(())
}

pub fn create_new(
    project_root: &Path,
    config: &ProjectConfig,
    conn: &mut Connection,
    rel: &RelPath,
    content: &str,
    author: &CommitInfo,
) -> Result<Draft> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check_new_path(project_root, &tx, rel, None)?;
    let mut draft = blank(rel.as_str().to_string(), editor_text(content));
    draft.updated_by_type = author.author_type.as_str().to_string();
    draft.updated_by_name = author.author_name.clone();
    if let Some(parent) = rel.parent() {
        // The folder may not exist yet. The row is added when the document is saved.
        let known: Option<String> = tx
            .query_row(
                "SELECT id FROM subprojects WHERE relative_path = ?1",
                [parent.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        draft.subproject_id = match known {
            Some(id) => Some(id),
            None if parent.join_fs(project_root).is_dir() => {
                ensure_subproject_rows(&tx, config, &parent, &draft.created_at)?
            }
            None => None,
        };
    }
    insert(&tx, &draft)?;
    tx.commit()?;
    Ok(draft)
}

/// Applies the changes of an editor or an agent if it knows the current version.
pub fn apply_changes(
    conn: &mut Connection,
    draft_id: &str,
    version: i64,
    changes: &[Value],
    author: &CommitInfo,
) -> Result<Draft> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut draft = get(&tx, draft_id)?;
    if draft.version != version {
        return Err(EngineError::stale(
            StaleReason::DraftChanged,
            draft.draft_hash,
        ));
    }
    for change in changes {
        draft.content = changeset::apply(&draft.content, change)?;
        draft.version += 1;
    }
    draft.draft_hash = hash_bytes(draft.content.as_bytes());
    draft.updated_at = utc_now_rfc3339();
    draft.updated_by_type = author.author_type.as_str().to_string();
    draft.updated_by_name = author.author_name.clone();
    tx.execute(
        "UPDATE document_drafts SET content = ?1, draft_hash = ?2, version = ?3, updated_at = ?4,
             updated_by_type = ?5, updated_by_name = ?6
         WHERE draft_id = ?7",
        params![
            draft.content,
            draft.draft_hash,
            draft.version,
            draft.updated_at,
            draft.updated_by_type,
            draft.updated_by_name,
            draft_id
        ],
    )?;
    tx.commit()?;
    Ok(draft)
}

/// Deletes the draft and the files that only it uses, which can include a live file that no
/// document links to anymore. The live document does not change.
pub fn discard(project_root: &Path, conn: &mut Connection, draft_id: &str) -> Result<Draft> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let draft = get(&tx, draft_id)?;
    let files = attachment::files_of_draft(&tx, draft_id, &draft.content, &draft.rel_path)?;
    tx.execute(
        "DELETE FROM document_drafts WHERE draft_id = ?1",
        [draft_id],
    )?;
    let released = attachment::release(project_root, &tx, &files)?;
    if !released.is_empty() {
        // Creates a commit only if a live file is among them.
        let ids = history::document_ids(&tx)?;
        history::record(&tx, &CommitInfo::user(""), &ids)?;
    }
    tx.commit()?;
    attachment::remove_files(project_root, &released);
    Ok(draft)
}
