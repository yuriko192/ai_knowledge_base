use std::{collections::BTreeMap, path::Path};

use uuid::Uuid;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;

use crate::{
    attachment::{self, links::linked_assets},
    config::ProjectConfig,
    db::{try_write, utc_now_rfc3339},
    document::{
        changes::{self, Change, Extra, apply},
        edit::{self, Edit},
        frontmatter::{
            compute_blob_hash, has_frontmatter_field, normalize_newlines, parse_frontmatter,
            set_frontmatter_field,
        },
    },
    error::{EngineError, Result},
    history::{self, CommitInfo, blobs},
    path::{RelPath, ensure_within_root},
};

#[derive(Debug, Clone, Serialize)]
pub struct DocumentRecord {
    pub id: String,
    pub subproject_id: Option<String>,
    pub rel_path: String,
    pub title: String,
    pub tags: Vec<String>,
    pub hash: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocumentWithContent {
    pub id: String,
    pub subproject_id: Option<String>,
    pub rel_path: String,
    pub title: String,
    pub tags: Vec<String>,
    pub content: String,
    pub hash: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocumentWriteResult {
    pub id: String,
    pub subproject_id: Option<String>,
    pub rel_path: String,
    pub title: String,
    pub tags: Vec<String>,
    pub hash: String,
    pub changed: bool,
    pub created_at: String,
    pub updated_at: String,
}

fn parse_tags_json(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<DocumentRecord> {
    let tags_json: String = row.get(5)?;
    Ok(DocumentRecord {
        id: row.get(0)?,
        subproject_id: row.get(1)?,
        rel_path: row.get(2)?,
        title: row.get(3)?,
        hash: row.get(4)?,
        tags: parse_tags_json(&tags_json),
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
    })
}

pub fn list_documents(
    conn: &Connection,
    subproject_id: Option<&str>,
    recursive: bool,
) -> Result<Vec<DocumentRecord>> {
    let mut out = Vec::new();
    match subproject_id {
        None if recursive => {
            let mut stmt = conn.prepare(
                "SELECT id, subproject_id, rel_path, title, blob_hash, tags_json, created_at, updated_at
                 FROM documents
                 ORDER BY rel_path ASC",
            )?;
            let rows = stmt.query_map([], row_to_record)?;
            for r in rows {
                out.push(r?);
            }
        }
        None => {
            let mut stmt = conn.prepare(
                "SELECT id, subproject_id, rel_path, title, blob_hash, tags_json, created_at, updated_at
                 FROM documents
                 WHERE subproject_id IS NULL
                 ORDER BY rel_path ASC",
            )?;
            let rows = stmt.query_map([], row_to_record)?;
            for r in rows {
                out.push(r?);
            }
        }
        Some(sp) if recursive => {
            let mut stmt = conn.prepare(
                "WITH RECURSIVE tree(id) AS (
                     SELECT ?1
                     UNION
                     SELECT s.id FROM subprojects s JOIN tree ON s.parent_id = tree.id
                 )
                 SELECT id, subproject_id, rel_path, title, blob_hash, tags_json, created_at, updated_at
                 FROM documents
                 WHERE subproject_id IN (SELECT id FROM tree)
                 ORDER BY rel_path ASC",
            )?;
            let rows = stmt.query_map(params![sp], row_to_record)?;
            for r in rows {
                out.push(r?);
            }
        }
        Some(sp) => {
            let mut stmt = conn.prepare(
                "SELECT id, subproject_id, rel_path, title, blob_hash, tags_json, created_at, updated_at
                 FROM documents
                 WHERE subproject_id = ?1
                 ORDER BY rel_path ASC",
            )?;
            let rows = stmt.query_map(params![sp], row_to_record)?;
            for r in rows {
                out.push(r?);
            }
        }
    }
    Ok(out)
}

pub fn resolve_document_row(conn: &Connection, doc_ref: &str) -> Result<DocumentRecord> {
    let by_id = conn
        .query_row(
            "SELECT id, subproject_id, rel_path, title, blob_hash, tags_json, created_at, updated_at
             FROM documents
             WHERE id = ?1",
            params![doc_ref],
            row_to_record,
        )
        .optional()?;
    if let Some(doc) = by_id {
        return Ok(doc);
    }

    let by_path = conn
        .query_row(
            "SELECT id, subproject_id, rel_path, title, blob_hash, tags_json, created_at, updated_at
             FROM documents
             WHERE rel_path = ?1",
            params![doc_ref],
            row_to_record,
        )
        .optional()?;
    by_path.ok_or_else(|| EngineError::DocumentNotFound(doc_ref.to_string()))
}

pub fn get_document_record(conn: &Connection, doc_ref: &str) -> Result<DocumentRecord> {
    resolve_document_row(conn, doc_ref)
}

/// The path and the text of the file of a document.
fn read_file(project_root: &Path, record: &DocumentRecord) -> Result<(RelPath, String)> {
    let rel = RelPath::parse(&record.rel_path)?;
    let full_path = rel.join_fs(project_root);
    ensure_within_root(project_root, &full_path)?;
    let content = std::fs::read_to_string(&full_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            EngineError::DocumentNotFound(record.rel_path.clone())
        } else {
            EngineError::io_path(full_path.display().to_string(), e)
        }
    })?;
    Ok((rel, content))
}

/// The file as it is now, without recording it. The next scan or read does that.
fn unrecorded_document(
    project_root: &Path,
    conn: &Connection,
    doc_ref: &str,
) -> Result<(DocumentRecord, String)> {
    let mut record = resolve_document_row(conn, doc_ref)?;
    let (rel, content) = read_file(project_root, &record)?;
    let fm = parse_frontmatter(&content, &rel);
    record.hash = compute_blob_hash(&content);
    record.title = fm.title.unwrap_or_else(|| rel.file_stem().to_string());
    record.tags = fm.tags;
    Ok((record, content))
}

/// Records an outside edit of one file, found since the last scan, as its own commit. The `id` is
/// left to the scan, because the caller is using the current one.
pub fn sync_document(
    project_root: &Path,
    conn: &mut Connection,
    doc_ref: &str,
) -> Result<(DocumentRecord, String)> {
    // Almost always the file is unchanged. Seeing that needs no write lock, so a long scan or save
    // does not block it. A difference is checked again below, under the write lock.
    {
        let tx = conn.transaction()?;
        let record = resolve_document_row(&tx, doc_ref)?;
        if let Ok((_, content)) = read_file(project_root, &record)
            && compute_blob_hash(&content) == record.hash
            && blobs::exists(&tx, &record.hash)?
        {
            return Ok((record, content));
        }
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut record = resolve_document_row(&tx, doc_ref)?;

    // Read inside the transaction, so that a running save is seen completely or not at all.
    let (rel, content) = read_file(project_root, &record)?;
    let hash = compute_blob_hash(&content);
    if hash == record.hash && blobs::exists(&tx, &hash)? {
        tx.commit()?;
        return Ok((record, content));
    }

    let old_ids = history::document_ids(&tx)?;
    blobs::put_text(&tx, &content, Some(&record.hash))?;
    let fm = parse_frontmatter(&content, &rel);
    let edited = hash != record.hash;
    record.hash = hash;
    record.title = fm.title.unwrap_or_else(|| rel.file_stem().to_string());
    record.tags = fm.tags;
    if edited {
        record.updated_at = utc_now_rfc3339();
    }
    if let Some(created_at) = fm.created_at {
        record.created_at = created_at;
    }
    let tags_json = serde_json::to_string(&record.tags).unwrap_or_else(|_| "[]".to_string());
    tx.execute(
        "UPDATE documents
         SET title = ?1, blob_hash = ?2, tags_json = ?3, created_at = ?4, updated_at = ?5
         WHERE id = ?6",
        params![
            record.title,
            record.hash,
            tags_json,
            record.created_at,
            record.updated_at,
            record.id
        ],
    )?;
    let links = linked_assets(&content, &record.rel_path)
        .into_iter()
        .map(|link| (link, record.id.clone()))
        .collect();
    attachment::adopt(project_root, &tx, &links)?;
    crate::draft::refresh_unchanged(&tx, &record, &content)?;
    history::record(&tx, &CommitInfo::external(), &old_ids)?;
    tx.commit()?;
    Ok((record, content))
}

pub fn read_document(
    project_root: &Path,
    conn: &mut Connection,
    doc_ref: &str,
) -> Result<DocumentWithContent> {
    let synced = try_write(conn, |conn| sync_document(project_root, conn, doc_ref))?;
    let (record, content) = match synced {
        Some(found) => found,
        None => unrecorded_document(project_root, conn, doc_ref)?,
    };

    Ok(DocumentWithContent {
        id: record.id,
        subproject_id: record.subproject_id,
        rel_path: record.rel_path,
        title: record.title,
        tags: record.tags,
        content,
        hash: record.hash,
        created_at: record.created_at,
        updated_at: record.updated_at,
    })
}

/// Adds any missing subproject rows down to `rel` and returns the id of `rel`.
pub(crate) fn ensure_subproject_rows(
    tx: &Connection,
    config: &ProjectConfig,
    rel: &RelPath,
    now: &str,
) -> Result<Option<String>> {
    let mut parent_id: Option<String> = None;
    for anc in rel.self_and_ancestors() {
        let existing: Option<String> = tx
            .query_row(
                "SELECT id FROM subprojects WHERE relative_path = ?1",
                params![anc.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        let id = match existing {
            Some(id) => id,
            None => {
                let id = Uuid::new_v4().to_string();
                tx.execute(
                    "INSERT INTO subprojects (id, parent_id, name, relative_path, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                    params![id, parent_id, config.subproject_name(&anc), anc.as_str(), now],
                )?;
                id
            }
        };
        parent_id = Some(id);
    }
    Ok(parent_id)
}

/// Whether both paths name one file that differs only in letter case, which happens on
/// case-insensitive filesystems. The names are compared too, because a symlink can also resolve to
/// the same file.
pub(crate) fn is_case_variant_of_same_file(old_path: &Path, new_path: &Path) -> bool {
    let lowercase = |path: &Path| path.to_string_lossy().to_lowercase();
    old_path != new_path
        && lowercase(old_path) == lowercase(new_path)
        && matches!(
            (old_path.canonicalize(), new_path.canonicalize()),
            (Ok(old), Ok(new)) if old == new
        )
}

fn validate_move_source(old_path: &Path, old_rel: &RelPath) -> Result<()> {
    if !old_path.exists() {
        return Err(EngineError::DocumentNotFound(old_rel.as_str().to_string()));
    }
    Ok(())
}

fn write_result(record: DocumentRecord, changed: bool) -> DocumentWriteResult {
    DocumentWriteResult {
        id: record.id,
        subproject_id: record.subproject_id,
        rel_path: record.rel_path,
        title: record.title,
        tags: record.tags,
        hash: record.hash,
        changed,
        created_at: record.created_at,
        updated_at: record.updated_at,
    }
}

/// Runs one change and returns the document.
fn apply_one(
    project_root: &Path,
    conn: &mut Connection,
    config: &ProjectConfig,
    change: Change,
    info: &CommitInfo,
) -> Result<(DocumentRecord, bool)> {
    let applied = apply(
        project_root,
        config,
        conn,
        vec![change],
        info,
        Extra::default(),
    )?;
    let record = applied
        .documents
        .into_iter()
        .next()
        .expect("one change gives one document");
    Ok((record, applied.changed))
}

pub fn create_document(
    project_root: &Path,
    conn: &mut Connection,
    config: &ProjectConfig,
    raw_rel_path: &str,
    content: &str,
    info: &CommitInfo,
) -> Result<DocumentWriteResult> {
    let change = Change::Create {
        rel_path: RelPath::parse_doc(raw_rel_path)?,
        content: content.to_string(),
        id: None,
    };
    let (record, changed) = apply_one(project_root, conn, config, change, info)?;
    Ok(write_result(record, changed))
}

pub fn update_document(
    project_root: &Path,
    conn: &mut Connection,
    config: &ProjectConfig,
    doc_ref: &str,
    content: &str,
    info: &CommitInfo,
) -> Result<DocumentWriteResult> {
    let change = Change::Update {
        document_id: resolve_document_row(conn, doc_ref)?.id,
        content: content.to_string(),
    };
    let (record, changed) = apply_one(project_root, conn, config, change, info)?;
    Ok(write_result(record, changed))
}

/// Turns a title into a filename stem. The result differs from the title if the title holds
/// characters a filename cannot have, or is too long.
pub(crate) fn file_stem_from_title(title: &str) -> Result<String> {
    // Most filesystems allow 255 bytes per name, including the `.md` suffix.
    const MAX_STEM_BYTES: usize = 252;
    let replaced: String = title
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\') || c.is_control() {
                '-'
            } else {
                c
            }
        })
        .collect();
    let mut stem = replaced.trim_start_matches('.').trim();
    if stem.len() > MAX_STEM_BYTES {
        stem = stem[..stem.floor_char_boundary(MAX_STEM_BYTES)].trim_end();
    }
    if stem.is_empty() {
        return Err(EngineError::InvalidPath(format!(
            "title '{title}' cannot be used as a filename"
        )));
    }
    Ok(stem.to_string())
}

/// Sets the document title and renames the file to match, within the same folder.
/// The title goes to the frontmatter if it already has one or the filename cannot hold it exactly.
pub fn rename_document(
    project_root: &Path,
    conn: &mut Connection,
    config: &ProjectConfig,
    doc_ref: &str,
    new_title: &str,
) -> Result<DocumentRecord> {
    let title = new_title.trim();
    let title = title.strip_suffix(".md").unwrap_or(title).trim_end();
    let stem = file_stem_from_title(title)?;
    let record = resolve_document_row(conn, doc_ref)?;
    let new_rel_path = match record.rel_path.rsplit_once('/') {
        Some((dir, _)) => format!("{dir}/{stem}.md"),
        None => format!("{stem}.md"),
    };
    let change = relocation(project_root, conn, &record, &new_rel_path, Some(title), &[])?;
    relocate(
        project_root,
        conn,
        config,
        record,
        change,
        &CommitInfo::user(""),
    )
}

pub fn move_document(
    project_root: &Path,
    conn: &mut Connection,
    config: &ProjectConfig,
    doc_ref: &str,
    new_raw_rel_path: &str,
    info: &CommitInfo,
) -> Result<DocumentRecord> {
    let record = resolve_document_row(conn, doc_ref)?;
    let change = relocation(project_root, conn, &record, new_raw_rel_path, None, &[])?;
    relocate(project_root, conn, config, record, change, info)
}

fn relocate(
    project_root: &Path,
    conn: &mut Connection,
    config: &ProjectConfig,
    record: DocumentRecord,
    change: Option<Change>,
    info: &CommitInfo,
) -> Result<DocumentRecord> {
    match change {
        Some(change) => Ok(apply_one(project_root, conn, config, change, info)?.0),
        None => Ok(record),
    }
}

/// The change that moves or retitles a document, after `edits` to its text. `None` if nothing
/// would change.
pub fn relocation(
    project_root: &Path,
    conn: &Connection,
    record: &DocumentRecord,
    new_raw_rel_path: &str,
    new_title: Option<&str>,
    edits: &[Edit],
) -> Result<Option<Change>> {
    let old_rel = RelPath::parse(&record.rel_path)?;
    let new_rel = RelPath::parse_doc(new_raw_rel_path)?;
    let same_path = old_rel == new_rel;

    if same_path && new_title.is_none() && edits.is_empty() {
        return Ok(None);
    }

    if crate::draft::has_changes(conn, &record.id)? {
        return Err(changes::draft_exists_error(&record.rel_path));
    }
    let old_path = old_rel.join_fs(project_root);
    ensure_within_root(project_root, &old_path)?;
    validate_move_source(&old_path, &old_rel)?;

    let original = std::fs::read_to_string(&old_path)
        .map_err(|e| EngineError::io_path(old_path.display().to_string(), e))?;
    let normalized = normalize_newlines(&original);
    let mut content = edit::apply_all(&normalized, edits, &record.rel_path)?;
    if let Some(title) = new_title
        && (has_frontmatter_field(&original, "title") || new_rel.file_stem() != title)
    {
        content = set_frontmatter_field(&content, "title", title);
        if parse_frontmatter(&content, &new_rel).title.as_deref() != Some(title) {
            return Err(EngineError::InvalidFrontmatter {
                field: "title",
                path: record.rel_path.clone(),
            });
        }
    }
    if same_path && content == normalized {
        return Ok(None);
    }
    content = attachment::links::rewrite(
        &content,
        &record.rel_path,
        new_rel.as_str(),
        &BTreeMap::new(),
    );
    Ok(Some(if same_path {
        Change::Update {
            document_id: record.id.clone(),
            content,
        }
    } else {
        Change::Move {
            document_id: record.id.clone(),
            new_rel_path: new_rel,
            content,
        }
    }))
}

pub fn delete_document(
    project_root: &Path,
    conn: &mut Connection,
    config: &ProjectConfig,
    doc_ref: &str,
    info: &CommitInfo,
) -> Result<DocumentRecord> {
    let change = Change::Delete {
        document_id: resolve_document_row(conn, doc_ref)?.id,
    };
    Ok(apply_one(project_root, conn, config, change, info)?.0)
}
