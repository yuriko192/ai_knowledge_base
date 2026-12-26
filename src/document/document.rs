use std::path::Path;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use uuid::Uuid;

use crate::{
    config::write_bytes_atomic,
    db::utc_now_rfc3339,
    document::frontmatter::{
        DocumentFrontmatterMeta, compute_blob_hash, parse_frontmatter, upsert_frontmatter_metadata,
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
            let prefix = format!("{sp}/%");
            let mut stmt = conn.prepare(
                "SELECT id, subproject_id, rel_path, title, blob_hash, tags_json, created_at, updated_at
                 FROM documents
                 WHERE subproject_id = ?1 OR rel_path LIKE ?2
                 ORDER BY rel_path ASC",
            )?;
            let rows = stmt.query_map(params![sp, prefix], row_to_record)?;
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

pub fn read_document(
    project_root: &Path,
    conn: &Connection,
    doc_ref: &str,
) -> Result<DocumentWithContent> {
    let record = resolve_document_row(conn, doc_ref)?;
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

fn ensure_subproject_rows(
    tx: &rusqlite::Transaction<'_>,
    parent_rel: &RelPath,
    now: &str,
) -> Result<()> {
    for anc in parent_rel.self_and_ancestors() {
        let id = anc.as_str().to_string();
        let parent_id = anc.parent().map(RelPath::into_string);
        let name = anc.file_name().to_string();
        tx.execute(
            "INSERT INTO subprojects (id, parent_id, name, relative_path, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?1, ?4, ?4)
             ON CONFLICT(id) DO NOTHING",
            params![id, parent_id, name, now],
        )?;
    }
    Ok(())
}

fn validate_free_on_disk(label: &str, path: &Path, rel: &RelPath) -> Result<()> {
    let rel_path = rel.as_str();
    if path.exists() {
        return Err(EngineError::AlreadyExists(format!(
            "{label} '{rel_path}' already exists on disk"
        )));
    }
    Ok(())
}

fn validate_free_in_db(
    tx: &rusqlite::Transaction<'_>,
    label: &str,
    rel: &RelPath,
    exclude_id: Option<&str>,
) -> Result<()> {
    let rel_path = rel.as_str();
    // `IS NOT` matches every row when there is no id to exclude.
    let conflict: Option<String> = tx
        .query_row(
            "SELECT id FROM documents WHERE rel_path = ?1 AND id IS NOT ?2",
            params![rel.as_str(), exclude_id],
            |row| row.get(0),
        )
        .optional()?;
    if conflict.is_some() {
        return Err(EngineError::AlreadyExists(format!(
            "{label} '{rel_path}' already exists in database"
        )));
    }
    Ok(())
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
    raw_rel_path: &str,
    content: &str,
) -> Result<DocumentWriteResult> {
    let rel = RelPath::parse_doc(raw_rel_path)?;
    let target = rel.join_fs(project_root);
    ensure_within_root(project_root, &target)?;

    validate_free_on_disk("document", &target, &rel)?;

    let parent_rel = rel.parent();
    if let Some(p) = &parent_rel {
        let dir = p.join_fs(project_root);
        std::fs::create_dir_all(&dir)
            .map_err(|e| EngineError::io_path(dir.display().to_string(), e))?;
        ensure_within_root(project_root, &dir)?;
    }

    let fm = parse_frontmatter(content, &rel);
    let title = fm.title.unwrap_or_else(|| rel.file_stem().to_string());
    let tags = fm.tags;
    let tags_json = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".to_string());
    let id = Uuid::new_v4().to_string();
    let subproject_id = parent_rel
        .as_ref()
        .map(RelPath::as_str)
        .map(ToString::to_string);
    let now = utc_now_rfc3339();
    let final_content = upsert_frontmatter_metadata(
        content,
        &DocumentFrontmatterMeta {
            id: &id,
            title: &title,
            tags: &tags,
            created_at: &now,
            updated_at: &now,
        },
    );
    let hash = compute_blob_hash(&final_content);

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    validate_free_in_db(&tx, "document", &rel, None)?;

    if let Some(p) = &parent_rel {
        ensure_subproject_rows(&tx, p, &now)?;
    }

    tx.execute(
        "INSERT INTO documents (id, subproject_id, rel_path, title, blob_hash, tags_json, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
        params![id, subproject_id, rel.as_str(), title, hash, tags_json, now],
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
        created_at: now.clone(),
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
    let final_content = upsert_frontmatter_metadata(
        content,
        &DocumentFrontmatterMeta {
            id: &record.id,
            title: &title,
            tags: &tags,
            created_at: &record.created_at,
            updated_at: &now,
        },
    );
    let new_hash = compute_blob_hash(&final_content);

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE documents
         SET title = ?1, blob_hash = ?2, tags_json = ?3, updated_at = ?4
         WHERE id = ?5",
        params![title, new_hash, tags_json, now, record.id],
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
        created_at: record.created_at,
        updated_at: now,
    })
}

pub fn move_document(
    project_root: &Path,
    conn: &mut Connection,
    doc_ref: &str,
    new_raw_rel_path: &str,
) -> Result<DocumentRecord> {
    let record = resolve_document_row(conn, doc_ref)?;
    let old_rel = RelPath::parse(&record.rel_path)?;
    let new_rel = RelPath::parse_doc(new_raw_rel_path)?;

    if old_rel == new_rel {
        return Ok(record);
    }

    let old_path = old_rel.join_fs(project_root);
    let new_path = new_rel.join_fs(project_root);
    ensure_within_root(project_root, &old_path)?;
    ensure_within_root(project_root, &new_path)?;

    validate_move_source(&old_path, &old_rel)?;

    let case_only = old_rel.as_str().eq_ignore_ascii_case(new_rel.as_str());
    if !case_only {
        validate_free_on_disk("destination", &new_path, &new_rel)?;
    }

    let content = std::fs::read_to_string(&old_path)
        .map_err(|e| EngineError::io_path(old_path.display().to_string(), e))?;
    let fm = parse_frontmatter(&content, &new_rel);
    let title = fm.title.unwrap_or_else(|| new_rel.file_stem().to_string());
    let tags = fm.tags;
    let tags_json = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".to_string());
    let new_hash = compute_blob_hash(&content);
    let new_parent = new_rel.parent();
    let new_subproject_id = new_parent
        .as_ref()
        .map(RelPath::as_str)
        .map(ToString::to_string);
    let now = utc_now_rfc3339();

    if let Some(p) = &new_parent {
        let dir = p.join_fs(project_root);
        std::fs::create_dir_all(&dir)
            .map_err(|e| EngineError::io_path(dir.display().to_string(), e))?;
        ensure_within_root(project_root, &dir)?;
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !case_only {
        validate_free_in_db(&tx, "destination", &new_rel, Some(&record.id))?;
    }

    if let Some(p) = &new_parent {
        ensure_subproject_rows(&tx, p, &now)?;
    }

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
    } else {
        std::fs::rename(&old_path, &new_path)
            .map_err(|e| EngineError::io_path(new_path.display().to_string(), e))?;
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
