use std::path::Path;

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use uuid::Uuid;

use crate::{
    config::{ProjectConfig, write_bytes_atomic},
    db::utc_now_rfc3339,
    document::frontmatter::{
        compute_blob_hash, has_frontmatter_field, normalize_newlines, parse_frontmatter,
        set_frontmatter_field,
    },
    error::{EngineError, Result},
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

/// The file keeps its old `updated_at` when someone edits only the body in another editor, so
/// the file's value is used only if it is newer than the stored one.
pub fn updated_at_after_outside_edit(in_file: Option<&str>, stored: &str, now: &str) -> String {
    let parse = |s: &str| s.parse::<Timestamp>().ok();
    in_file
        .filter(|s| parse(s) > parse(stored))
        .unwrap_or(now)
        .to_string()
}

/// Brings the stored metadata up to date when the file was edited outside the app since the last
/// scan. The `id` is left to the scan, because the caller is using the current one.
fn sync_record_with_content(
    conn: &Connection,
    record: &mut DocumentRecord,
    rel: &RelPath,
    content: &str,
) -> Result<()> {
    let hash = compute_blob_hash(content);
    if hash == record.hash {
        return Ok(());
    }
    let fm = parse_frontmatter(content, rel);
    record.hash = hash;
    record.title = fm.title.unwrap_or_else(|| rel.file_stem().to_string());
    record.tags = fm.tags;
    record.updated_at = updated_at_after_outside_edit(
        fm.updated_at.as_deref(),
        &record.updated_at,
        &utc_now_rfc3339(),
    );
    if let Some(created_at) = fm.created_at {
        record.created_at = created_at;
    }
    let tags_json = serde_json::to_string(&record.tags).unwrap_or_else(|_| "[]".to_string());
    conn.execute(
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
    Ok(())
}

pub fn read_document(
    project_root: &Path,
    conn: &Connection,
    doc_ref: &str,
) -> Result<DocumentWithContent> {
    let mut record = resolve_document_row(conn, doc_ref)?;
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
    sync_record_with_content(conn, &mut record, &rel, &content)?;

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
fn ensure_subproject_rows(
    tx: &rusqlite::Transaction<'_>,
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

fn validate_free_on_disk(project_root: &Path, path: &Path, rel: &RelPath) -> Result<()> {
    if path.exists() {
        return Err(EngineError::already_exists_in(project_root, rel.as_str()));
    }
    Ok(())
}

fn validate_free_in_db(
    tx: &rusqlite::Transaction<'_>,
    project_root: &Path,
    rel: &RelPath,
    exclude_id: Option<&str>,
) -> Result<()> {
    // `IS NOT` matches every row when there is no id to exclude.
    let conflict: Option<String> = tx
        .query_row(
            "SELECT id FROM documents WHERE rel_path = ?1 AND id IS NOT ?2",
            params![rel.as_str(), exclude_id],
            |row| row.get(0),
        )
        .optional()?;
    if conflict.is_none() {
        return Ok(());
    }
    let mut err = EngineError::already_exists_in(project_root, rel.as_str());
    if !rel.join_fs(project_root).exists()
        && let EngineError::AlreadyExists(message) = &mut err
    {
        message.push_str(". The file is no longer on disk. Click Rescan and try again.");
    }
    Err(err)
}

/// Whether both paths name one file that differs only in letter case, which happens on
/// case-insensitive filesystems. The names are compared too, because a symlink can also resolve to
/// the same file.
fn is_case_variant_of_same_file(old_path: &Path, new_path: &Path) -> bool {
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

pub fn create_document(
    project_root: &Path,
    conn: &mut Connection,
    config: &ProjectConfig,
    raw_rel_path: &str,
    content: &str,
) -> Result<DocumentWriteResult> {
    let rel = RelPath::parse_doc(raw_rel_path)?;
    let target = rel.join_fs(project_root);
    ensure_within_root(project_root, &target)?;

    validate_free_on_disk(project_root, &target, &rel)?;

    let parent_rel = rel.parent();
    if let Some(p) = &parent_rel {
        let dir = p.join_fs(project_root);
        std::fs::create_dir_all(&dir)
            .map_err(|e| EngineError::io_path(dir.display().to_string(), e))?;
        ensure_within_root(project_root, &dir)?;
    }

    let content = &normalize_newlines(content);
    let fm = parse_frontmatter(content, &rel);
    let title = fm.title.unwrap_or_else(|| rel.file_stem().to_string());
    let tags = fm.tags;
    let tags_json = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".to_string());
    let id = Uuid::new_v4().to_string();
    let now = utc_now_rfc3339();
    let created_at = fm.created_at.unwrap_or_else(|| now.clone());
    let mut final_content = content.to_string();
    // A UUID was copied from another document, but any other `id` is the user's own.
    if fm.id.is_some() || !has_frontmatter_field(content, "id") {
        final_content = set_frontmatter_field(&final_content, "id", &id);
    }
    if !has_frontmatter_field(content, "created_at") {
        final_content = set_frontmatter_field(&final_content, "created_at", &created_at);
    }
    final_content = set_frontmatter_field(&final_content, "updated_at", &now);
    let hash = compute_blob_hash(&final_content);

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    validate_free_in_db(&tx, project_root, &rel, None)?;

    let subproject_id = match &parent_rel {
        Some(p) => ensure_subproject_rows(&tx, config, p, &now)?,
        None => None,
    };

    tx.execute(
        "INSERT INTO documents (id, subproject_id, rel_path, title, blob_hash, tags_json, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            id,
            subproject_id,
            rel.as_str(),
            title,
            hash,
            tags_json,
            created_at,
            now
        ],
    )?;

    write_bytes_atomic(&target, final_content.as_bytes())?;
    tx.commit()?;

    Ok(DocumentWriteResult {
        id,
        subproject_id,
        rel_path: rel.into_string(),
        title,
        tags,
        hash,
        changed: true,
        created_at,
        updated_at: now,
    })
}

pub fn update_document(
    project_root: &Path,
    conn: &mut Connection,
    doc_ref: &str,
    content: &str,
) -> Result<DocumentWriteResult> {
    let record = resolve_document_row(conn, doc_ref)?;
    let rel = RelPath::parse(&record.rel_path)?;
    let target = rel.join_fs(project_root);
    ensure_within_root(project_root, &target)?;

    let content = &normalize_newlines(content);
    let new_hash = compute_blob_hash(content);
    if new_hash == record.hash {
        return Ok(DocumentWriteResult {
            id: record.id,
            subproject_id: record.subproject_id,
            rel_path: record.rel_path,
            title: record.title,
            tags: record.tags,
            hash: record.hash,
            changed: false,
            created_at: record.created_at,
            updated_at: record.updated_at,
        });
    }

    let fm = parse_frontmatter(content, &rel);
    let title = fm.title.unwrap_or_else(|| rel.file_stem().to_string());
    let tags = fm.tags;
    let tags_json = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".to_string());
    let now = utc_now_rfc3339();
    let created_at = fm.created_at.unwrap_or(record.created_at);
    let final_content = set_frontmatter_field(content, "updated_at", &now);
    let new_hash = compute_blob_hash(&final_content);

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE documents
         SET title = ?1, blob_hash = ?2, tags_json = ?3, created_at = ?4, updated_at = ?5
         WHERE id = ?6",
        params![title, new_hash, tags_json, created_at, now, record.id],
    )?;

    write_bytes_atomic(&target, final_content.as_bytes())?;
    tx.commit()?;

    Ok(DocumentWriteResult {
        id: record.id,
        subproject_id: record.subproject_id,
        rel_path: record.rel_path,
        title,
        tags,
        hash: new_hash,
        changed: true,
        created_at,
        updated_at: now,
    })
}

/// Turns a title into a filename stem. The result differs from the title if the title holds
/// characters a filename cannot have, or is too long.
fn file_stem_from_title(title: &str) -> Result<String> {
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
    relocate_document(
        project_root,
        conn,
        config,
        record,
        &new_rel_path,
        Some(title),
    )
}

pub fn move_document(
    project_root: &Path,
    conn: &mut Connection,
    config: &ProjectConfig,
    doc_ref: &str,
    new_raw_rel_path: &str,
) -> Result<DocumentRecord> {
    let record = resolve_document_row(conn, doc_ref)?;
    relocate_document(project_root, conn, config, record, new_raw_rel_path, None)
}

fn relocate_document(
    project_root: &Path,
    conn: &mut Connection,
    config: &ProjectConfig,
    record: DocumentRecord,
    new_raw_rel_path: &str,
    new_title: Option<&str>,
) -> Result<DocumentRecord> {
    let old_rel = RelPath::parse(&record.rel_path)?;
    let new_rel = RelPath::parse_doc(new_raw_rel_path)?;
    let same_path = old_rel == new_rel;

    if same_path && new_title.is_none() {
        return Ok(record);
    }

    let old_path = old_rel.join_fs(project_root);
    let new_path = new_rel.join_fs(project_root);
    ensure_within_root(project_root, &old_path)?;
    ensure_within_root(project_root, &new_path)?;

    validate_move_source(&old_path, &old_rel)?;

    let case_only = is_case_variant_of_same_file(&old_path, &new_path);
    if !case_only && !same_path {
        validate_free_on_disk(project_root, &new_path, &new_rel)?;
    }

    let original = std::fs::read_to_string(&old_path)
        .map_err(|e| EngineError::io_path(old_path.display().to_string(), e))?;
    let now = utc_now_rfc3339();
    let normalized = normalize_newlines(&original);
    let mut content = normalized.clone();
    if let Some(title) = new_title
        && (has_frontmatter_field(&original, "title") || new_rel.file_stem() != title)
    {
        content = set_frontmatter_field(&content, "title", title);
        if parse_frontmatter(&content, &new_rel).title.as_deref() != Some(title) {
            return Err(EngineError::InvalidFrontmatter {
                field: "title",
                path: record.rel_path,
            });
        }
    }
    if same_path && content == normalized {
        return Ok(record);
    }
    if has_frontmatter_field(&original, "updated_at") {
        content = set_frontmatter_field(&content, "updated_at", &now);
    }
    let fm = parse_frontmatter(&content, &new_rel);
    let title = fm.title.unwrap_or_else(|| new_rel.file_stem().to_string());
    let tags = fm.tags;
    let tags_json = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".to_string());
    let new_hash = compute_blob_hash(&content);
    let new_parent = new_rel.parent();

    if let Some(p) = &new_parent {
        let dir = p.join_fs(project_root);
        std::fs::create_dir_all(&dir)
            .map_err(|e| EngineError::io_path(dir.display().to_string(), e))?;
        ensure_within_root(project_root, &dir)?;
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !case_only {
        validate_free_in_db(&tx, project_root, &new_rel, Some(&record.id))?;
    }

    let new_subproject_id = match &new_parent {
        Some(p) => ensure_subproject_rows(&tx, config, p, &now)?,
        None => None,
    };

    tx.execute(
        "UPDATE documents
         SET subproject_id = ?1, rel_path = ?2, title = ?3, blob_hash = ?4, tags_json = ?5, updated_at = ?6
         WHERE id = ?7",
        params![
            new_subproject_id,
            new_rel.as_str(),
            title,
            new_hash,
            tags_json,
            now,
            record.id
        ],
    )?;

    if case_only {
        let temp_id = Uuid::new_v4();
        let temp_name = format!(".rename-tmp-{temp_id}.md");
        let temp_path = old_path.parent().unwrap_or(project_root).join(temp_name);
        std::fs::rename(&old_path, &temp_path)
            .map_err(|e| EngineError::io_path(old_path.display().to_string(), e))?;
        if let Err(e) = std::fs::rename(&temp_path, &new_path) {
            let _ = std::fs::rename(&temp_path, &old_path);
            return Err(EngineError::io_path(new_path.display().to_string(), e));
        }
    } else if !same_path {
        std::fs::rename(&old_path, &new_path)
            .map_err(|e| EngineError::io_path(new_path.display().to_string(), e))?;
    }
    if content != original
        && let Err(err) = write_bytes_atomic(&new_path, content.as_bytes())
    {
        let _ = std::fs::rename(&new_path, &old_path);
        return Err(err);
    }

    tx.commit()?;

    Ok(DocumentRecord {
        id: record.id,
        subproject_id: new_subproject_id,
        rel_path: new_rel.into_string(),
        title,
        tags,
        hash: new_hash,
        created_at: record.created_at,
        updated_at: now,
    })
}

pub fn delete_document(
    project_root: &Path,
    conn: &mut Connection,
    doc_ref: &str,
) -> Result<DocumentRecord> {
    let record = resolve_document_row(conn, doc_ref)?;
    let rel = RelPath::parse(&record.rel_path)?;
    let full_path = rel.join_fs(project_root);
    ensure_within_root(project_root, &full_path)?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute("DELETE FROM documents WHERE id = ?1", params![record.id])?;

    match std::fs::remove_file(&full_path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(EngineError::io_path(full_path.display().to_string(), e)),
    }

    tx.commit()?;
    Ok(record)
}
