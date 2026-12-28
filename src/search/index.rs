//! The search index inside `knowledge.db`. It can always be created again from the documents, so
//! nothing in it is ever worth more than a new one.

use std::collections::{HashMap, HashSet, VecDeque};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::{
    db::utc_now_rfc3339,
    error::Result,
    history::blobs,
    search::{chunks, ollama::section_text},
};

/// Increased when the rules for splitting change.
pub const INDEX_VERSION: i64 = 2;

pub const TABLES_SQL: &str = "
CREATE TABLE IF NOT EXISTS chunks (
    id               INTEGER PRIMARY KEY,
    document_id      TEXT NOT NULL,
    chunk_index      INTEGER NOT NULL,
    heading_path     TEXT NOT NULL,
    heading_id       TEXT NULL,
    content          TEXT NOT NULL,
    content_hash     TEXT NOT NULL,
    start_line       INTEGER NOT NULL,
    end_line         INTEGER NOT NULL,
    embedding_status TEXT NOT NULL,
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_chunks_document_order
    ON chunks (document_id, chunk_index);
CREATE INDEX IF NOT EXISTS idx_chunks_content_hash
    ON chunks (content_hash);
CREATE INDEX IF NOT EXISTS idx_chunks_pending_embedding
    ON chunks (id) WHERE embedding_status = 'pending_embedding';

CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5 (
    title, heading_path, tags, rel_path, content,
    tokenize = 'unicode61 remove_diacritics 2'
);

CREATE TABLE IF NOT EXISTS search_documents (
    document_id TEXT PRIMARY KEY,
    blob_hash   TEXT NOT NULL,
    rel_path    TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);
";

const TABLE_COLUMNS: [(&str, usize); 3] =
    [("chunks", 12), ("chunks_fts", 5), ("search_documents", 5)];

/// The tables in which `vec0` keeps the content of `chunks_vec`.
const VECTOR_TABLES: [&str; 4] = [
    "chunks_vec_info",
    "chunks_vec_chunks",
    "chunks_vec_rowids",
    "chunks_vec_vector_chunks00",
];

pub fn parameter(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT value FROM project_parameters WHERE key = ?1",
            [key],
            |row| row.get(0),
        )
        .optional()?)
}

pub fn set_parameter(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO project_parameters (key, value, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?3)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        params![key, value, utc_now_rfc3339()],
    )?;
    Ok(())
}

/// Empties the index by creating its tables again.
pub fn reset(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    drop_vectors(&tx)?;
    tx.execute_batch(
        "DROP TABLE IF EXISTS chunks_fts;
         DROP TABLE IF EXISTS chunks;
         DROP TABLE IF EXISTS search_documents;
         DELETE FROM project_parameters WHERE key = 'embedding_model';",
    )?;
    tx.execute_batch(TABLES_SQL)?;
    set_parameter(&tx, "search_index_version", &INDEX_VERSION.to_string())?;
    tx.commit()?;
    Ok(())
}

fn column_count(conn: &Connection, table: &str) -> Result<usize> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info(?1)",
        [table],
        |row| row.get(0),
    )?)
}

fn drop_vectors(conn: &Connection) -> Result<()> {
    // `vec0` cannot drop itself while one of its tables is missing.
    if has_vectors(conn)? {
        for table in VECTOR_TABLES {
            conn.execute_batch(&format!("CREATE TABLE IF NOT EXISTS {table} (placeholder)"))?;
        }
    }
    conn.execute_batch(
        "DROP TABLE IF EXISTS chunks_vec;
         DELETE FROM project_parameters WHERE key = 'embedding_dim';",
    )?;
    Ok(())
}

fn vectors_damaged(conn: &Connection) -> Result<bool> {
    if !has_vectors(conn)? {
        return Ok(false);
    }
    for table in VECTOR_TABLES {
        if column_count(conn, table)? == 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Drops the embeddings only, so that they are calculated again.
fn reset_vectors(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    drop_vectors(&tx)?;
    tx.execute(
        "UPDATE chunks SET embedding_status = 'pending_embedding'
         WHERE embedding_status = 'ready'",
        [],
    )?;
    tx.commit()?;
    Ok(())
}

/// Creates the index again if a table is damaged or was built by other rules.
pub fn ensure_tables(conn: &mut Connection) -> Result<()> {
    let mut complete = true;
    for (table, columns) in TABLE_COLUMNS {
        complete &= column_count(conn, table)? == columns;
    }
    let current =
        parameter(conn, "search_index_version")?.as_deref() == Some(&INDEX_VERSION.to_string());
    if !complete || !current {
        return reset(conn);
    }
    if vectors_damaged(conn)? {
        tracing::warn!("the embeddings are damaged, so they are calculated again");
        reset_vectors(conn)?;
    }
    Ok(())
}

pub fn has_vectors(conn: &Connection) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE name = 'chunks_vec'",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// The model that the index was built for.
#[derive(Debug, Clone)]
pub struct IndexModel {
    pub name: String,
    /// The settings name another model, and only a reindex may replace the embeddings.
    pub mismatch: bool,
}

pub fn index_model(conn: &mut Connection, configured: &str) -> Result<IndexModel> {
    let stored = parameter(conn, "embedding_model")?;
    let model = |name: &str, mismatch| IndexModel {
        name: name.to_string(),
        mismatch,
    };
    match stored {
        Some(stored) if stored == configured => Ok(model(configured, false)),
        Some(stored) if has_vectors(conn)? => Ok(model(&stored, true)),
        _ => {
            use_model(conn, configured)?;
            Ok(model(configured, false))
        }
    }
}

/// Drops all embeddings and prepares every section for `model`.
pub fn use_model(conn: &mut Connection, model: &str) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    drop_vectors(&tx)?;
    set_parameter(&tx, "embedding_model", model)?;
    {
        let mut select = tx.prepare(
            "SELECT c.id, COALESCE(d.title, ''), c.heading_path, c.content
             FROM chunks c LEFT JOIN documents d ON d.id = c.document_id",
        )?;
        let mut update = tx.prepare(
            "UPDATE chunks SET content_hash = ?2, embedding_status = 'pending_embedding',
             updated_at = ?3 WHERE id = ?1",
        )?;
        let now = utc_now_rfc3339();
        let mut rows = select.query([])?;
        while let Some(row) = rows.next()? {
            let (title, path, content): (String, String, String) =
                (row.get(1)?, row.get(2)?, row.get(3)?);
            let hash = content_hash(model, &title, &path, &content);
            update.execute(params![row.get::<_, i64>(0)?, hash, now])?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn content_hash(model: &str, title: &str, heading_path: &str, content: &str) -> String {
    blake3::hash(section_text(model, title, heading_path, content).as_bytes())
        .to_hex()
        .to_string()
}

const STALE_DOCUMENTS: &str = "
FROM documents d
LEFT JOIN search_documents s
  ON s.document_id = d.id AND s.blob_hash = d.blob_hash AND s.rel_path = d.rel_path
WHERE s.document_id IS NULL";

pub fn waiting_documents(conn: &Connection) -> Result<usize> {
    let sql = format!("SELECT COUNT(*) {STALE_DOCUMENTS}");
    Ok(conn.query_row(&sql, [], |row| row.get(0))?)
}

struct Stale {
    id: String,
    title: String,
    blob_hash: String,
    rel_path: String,
    tags: Vec<String>,
}

/// Indexes up to `limit` documents in one transaction. Documents in `skip` cannot be read and are
/// left for another time. Returns whether more are waiting.
pub fn update(
    conn: &mut Connection,
    model: &str,
    limit: usize,
    skip: &mut HashSet<String>,
) -> Result<bool> {
    let skipped = serde_json::to_string(skip).unwrap_or_default();
    let sql = format!(
        "SELECT d.id, d.title, d.blob_hash, d.rel_path, d.tags_json {STALE_DOCUMENTS}
         AND d.id NOT IN (SELECT value FROM json_each(?1)) ORDER BY d.id LIMIT ?2"
    );
    let mut stale = conn
        .prepare(&sql)?
        .query_map(params![skipped, limit + 1], |row| {
            let tags: String = row.get(4)?;
            Ok(Stale {
                id: row.get(0)?,
                title: row.get(1)?,
                blob_hash: row.get(2)?,
                rel_path: row.get(3)?,
                tags: serde_json::from_str(&tags).unwrap_or_default(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let more = stale.len() > limit;
    stale.truncate(limit);

    let removed: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM search_documents
         WHERE document_id NOT IN (SELECT id FROM documents))",
        [],
        |row| row.get(0),
    )?;
    if stale.is_empty() && !removed {
        return Ok(false);
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for document in &stale {
        match blobs::read_text(&tx, &document.blob_hash) {
            Ok(text) => index_document(&tx, model, document, &text)?,
            Err(err) => {
                tracing::warn!(path = %document.rel_path, error = %err, "could not index a document");
                skip.insert(document.id.clone());
            }
        }
    }
    // Last, so that a document whose ID changed can still copy its embeddings.
    if !more {
        remove_deleted(&tx)?;
    }
    tx.commit()?;
    Ok(more)
}

fn delete_chunk(conn: &Connection, id: i64, vectors: bool) -> Result<()> {
    conn.prepare_cached("DELETE FROM chunks WHERE id = ?1")?
        .execute([id])?;
    conn.prepare_cached("DELETE FROM chunks_fts WHERE rowid = ?1")?
        .execute([id])?;
    if vectors {
        conn.prepare_cached("DELETE FROM chunks_vec WHERE chunk_id = ?1")?
            .execute([id])?;
    }
    Ok(())
}

fn remove_deleted(conn: &Connection) -> Result<()> {
    let vectors = has_vectors(conn)?;
    let ids = conn
        .prepare("SELECT id FROM chunks WHERE document_id NOT IN (SELECT id FROM documents)")?
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in ids {
        delete_chunk(conn, id, vectors)?;
    }
    conn.execute(
        "DELETE FROM search_documents WHERE document_id NOT IN (SELECT id FROM documents)",
        [],
    )?;
    Ok(())
}

/// Copies the embedding of a section with the same text.
fn copy_embedding(conn: &Connection, id: i64, hash: &str) -> Result<()> {
    let embedding: Option<Vec<u8>> = conn
        .prepare_cached(
            "SELECT embedding FROM chunks_vec WHERE chunk_id =
             (SELECT id FROM chunks WHERE content_hash = ?1 AND embedding_status = 'ready' LIMIT 1)",
        )?
        .query_row([hash], |row| row.get(0))
        .optional()?;
    if let Some(embedding) = embedding {
        store_embedding(conn, id, &embedding)?;
    }
    Ok(())
}

pub fn store_embedding(conn: &Connection, id: i64, embedding: &[u8]) -> Result<()> {
    // `vec0` does not replace a row.
    conn.prepare_cached("DELETE FROM chunks_vec WHERE chunk_id = ?1")?
        .execute([id])?;
    conn.prepare_cached("INSERT INTO chunks_vec (chunk_id, embedding) VALUES (?1, ?2)")?
        .execute(params![id, embedding])?;
    conn.prepare_cached(
        "UPDATE chunks SET embedding_status = 'ready', updated_at = ?2 WHERE id = ?1",
    )?
    .execute(params![id, utc_now_rfc3339()])?;
    Ok(())
}

fn index_document(conn: &Connection, model: &str, document: &Stale, text: &str) -> Result<()> {
    let vectors = has_vectors(conn)?;
    let mut old: HashMap<String, VecDeque<i64>> = HashMap::new();
    {
        let mut select = conn.prepare_cached(
            "SELECT content_hash, id FROM chunks WHERE document_id = ?1 ORDER BY chunk_index",
        )?;
        let mut rows = select.query([&document.id])?;
        while let Some(row) = rows.next()? {
            old.entry(row.get(0)?).or_default().push_back(row.get(1)?);
        }
    }

    let now = utc_now_rfc3339();
    let tags = document.tags.join(" ");
    for (position, chunk) in chunks::split(text).into_iter().enumerate() {
        let hash = content_hash(model, &document.title, &chunk.heading_path, &chunk.content);
        let id = match old.get_mut(&hash).and_then(VecDeque::pop_front) {
            Some(id) => {
                conn.prepare_cached(
                    "UPDATE chunks SET chunk_index = ?2, heading_path = ?3, heading_id = ?4,
                     content = ?5, start_line = ?6, end_line = ?7, updated_at = ?8 WHERE id = ?1",
                )?
                .execute(params![
                    id,
                    position,
                    chunk.heading_path,
                    chunk.heading_id,
                    chunk.content,
                    chunk.start_line,
                    chunk.end_line,
                    now
                ])?;
                id
            }
            None => {
                conn.prepare_cached(
                    "INSERT INTO chunks (document_id, chunk_index, heading_path, heading_id,
                     content, content_hash, start_line, end_line, embedding_status,
                     created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending_embedding', ?9, ?9)",
                )?
                .execute(params![
                    document.id,
                    position,
                    chunk.heading_path,
                    chunk.heading_id,
                    chunk.content,
                    hash,
                    chunk.start_line,
                    chunk.end_line,
                    now
                ])?;
                let id = conn.last_insert_rowid();
                if vectors {
                    copy_embedding(conn, id, &hash)?;
                }
                id
            }
        };
        conn.prepare_cached("DELETE FROM chunks_fts WHERE rowid = ?1")?
            .execute([id])?;
        conn.prepare_cached(
            "INSERT INTO chunks_fts (rowid, title, heading_path, tags, rel_path, content)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?
        .execute(params![
            id,
            document.title,
            chunk.heading_path,
            tags,
            document.rel_path,
            chunk.content
        ])?;
    }
    for id in old.into_values().flatten() {
        delete_chunk(conn, id, vectors)?;
    }

    conn.prepare_cached(
        "INSERT INTO search_documents (document_id, blob_hash, rel_path, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?4)
         ON CONFLICT(document_id) DO UPDATE SET blob_hash = excluded.blob_hash,
         rel_path = excluded.rel_path, updated_at = excluded.updated_at",
    )?
    .execute(params![
        document.id,
        document.blob_hash,
        document.rel_path,
        now
    ])?;
    Ok(())
}
