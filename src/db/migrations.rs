use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use uuid::Uuid;

use crate::{
    db::database::{CURRENT_SCHEMA_VERSION, utc_now_rfc3339},
    error::{EngineError, Result},
    search::index::{INDEX_VERSION, TABLES_SQL, set_parameter},
};

const SCHEMA_BOOTSTRAP_SQL: &str = "
CREATE TABLE IF NOT EXISTS project_parameters (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
";

const MIGRATION_V1_SQL: &str = "
CREATE TABLE IF NOT EXISTS project_parameters (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS subprojects (
    id            TEXT PRIMARY KEY,
    parent_id     TEXT NULL,
    name          TEXT NOT NULL,
    relative_path TEXT NOT NULL UNIQUE,
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_subprojects_parent_id
    ON subprojects (parent_id);

CREATE TABLE IF NOT EXISTS documents (
    id            TEXT PRIMARY KEY,
    subproject_id TEXT NULL,
    rel_path      TEXT NOT NULL UNIQUE,
    title         TEXT NOT NULL,
    blob_hash     TEXT NOT NULL,
    tags_json     TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_documents_subproject_path
    ON documents (subproject_id, rel_path);
CREATE INDEX IF NOT EXISTS idx_documents_blob_hash
    ON documents (blob_hash);
CREATE INDEX IF NOT EXISTS idx_documents_updated_at
    ON documents (updated_at DESC);
";

const MIGRATION_V3_SQL: &str = "
CREATE TABLE IF NOT EXISTS blobs (
    blob_hash    TEXT PRIMARY KEY,
    content_type TEXT NOT NULL,
    compression  TEXT NOT NULL,
    storage_kind TEXT NOT NULL,
    base_hash    TEXT NULL,
    payload      BLOB NOT NULL,
    raw_size     INTEGER NOT NULL,
    created_at   TEXT NOT NULL,
    updated_at   TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_blobs_base_hash
    ON blobs (base_hash) WHERE base_hash IS NOT NULL;

CREATE TABLE IF NOT EXISTS trees (
    tree_hash    TEXT PRIMARY KEY,
    entries_json TEXT NOT NULL,
    created_at   TEXT NOT NULL,
    updated_at   TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS commits (
    commit_hash        TEXT PRIMARY KEY,
    parent_hashes_json TEXT NOT NULL,
    root_tree_hash     TEXT NOT NULL,
    author_type        TEXT NOT NULL,
    author_name        TEXT NOT NULL,
    summary            TEXT NOT NULL,
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_commits_created_at
    ON commits (created_at DESC);

CREATE TABLE IF NOT EXISTS refs (
    name        TEXT PRIMARY KEY,
    commit_hash TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS commit_changes (
    commit_hash   TEXT NOT NULL,
    document_id   TEXT NULL,
    path          TEXT NOT NULL,
    old_path      TEXT NULL,
    old_blob_hash TEXT NULL,
    new_blob_hash TEXT NULL,
    change_kind   TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL,
    PRIMARY KEY (commit_hash, path)
);
CREATE INDEX IF NOT EXISTS idx_commit_changes_document_id
    ON commit_changes (document_id, commit_hash);
CREATE INDEX IF NOT EXISTS idx_commit_changes_path
    ON commit_changes (path, commit_hash);

CREATE TABLE IF NOT EXISTS document_drafts (
    draft_id        TEXT PRIMARY KEY,
    document_id     TEXT UNIQUE,
    subproject_id   TEXT NULL,
    rel_path        TEXT NOT NULL UNIQUE,
    base_blob_hash  TEXT NULL,
    content         TEXT NOT NULL,
    draft_hash      TEXT NOT NULL,
    version         INTEGER NOT NULL,
    updated_by_type TEXT NOT NULL,
    updated_by_name TEXT NOT NULL,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_document_drafts_subproject_id
    ON document_drafts (subproject_id);

CREATE TABLE IF NOT EXISTS attachments (
    id                       TEXT PRIMARY KEY,
    document_id              TEXT NULL,
    draft_id                 TEXT NULL,
    rel_path                 TEXT NOT NULL UNIQUE,
    filename                 TEXT NOT NULL,
    mime_type                TEXT NOT NULL,
    size_bytes               INTEGER NOT NULL,
    blob_hash                TEXT NOT NULL,
    confluence_attachment_id TEXT NULL,
    confluence_version       INTEGER NULL,
    created_at               TEXT NOT NULL,
    updated_at               TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_attachments_document_id
    ON attachments (document_id);
CREATE INDEX IF NOT EXISTS idx_attachments_draft_id
    ON attachments (draft_id) WHERE draft_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_attachments_blob_hash
    ON attachments (blob_hash);
";

const MIGRATION_V5_SQL: &str = "
CREATE TABLE IF NOT EXISTS confluence_pages (
    document_id     TEXT PRIMARY KEY,
    profile         TEXT NOT NULL,
    page_id         TEXT NOT NULL UNIQUE,
    page_url        TEXT NOT NULL,
    space_key       TEXT NOT NULL,
    page_status     TEXT NOT NULL,
    base_version    INTEGER NULL,
    base_enc        BLOB NULL,
    base_local_hash TEXT NULL,
    latest_version  INTEGER NULL,
    latest_enc      BLOB NULL,
    drifted         INTEGER NOT NULL DEFAULT 0,
    draft_enc       BLOB NULL,
    last_checked_at TEXT NULL,
    last_synced_at  TEXT NULL,
    last_error      TEXT NULL,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS confluence_attachments (
    id                       TEXT PRIMARY KEY,
    document_id              TEXT NOT NULL,
    confluence_attachment_id TEXT NOT NULL,
    filename                 TEXT NOT NULL,
    mime_type                TEXT NOT NULL,
    remote_version           INTEGER NOT NULL,
    payload_enc              BLOB NOT NULL,
    created_at               TEXT NOT NULL,
    updated_at               TEXT NOT NULL,
    UNIQUE (document_id, confluence_attachment_id, remote_version)
);

CREATE TABLE IF NOT EXISTS confluence_cards (
    url         TEXT PRIMARY KEY,
    payload_enc BLOB NOT NULL,
    fetched_at  TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS confluence_events (
    id             TEXT PRIMARY KEY,
    document_id    TEXT NOT NULL,
    kind           TEXT NOT NULL,
    remote_version INTEGER NULL,
    commit_hash    TEXT NULL,
    author_type    TEXT NOT NULL,
    author_name    TEXT NOT NULL,
    created_at     TEXT NOT NULL,
    updated_at     TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS merge_tokens (
    token_mac             TEXT PRIMARY KEY,
    document_id           TEXT NOT NULL,
    target_remote_version INTEGER NOT NULL,
    payload_enc           BLOB NOT NULL,
    status                TEXT NOT NULL,
    expires_at            TEXT NOT NULL,
    created_at            TEXT NOT NULL,
    updated_at            TEXT NOT NULL
);
";

fn add_confluence_tables(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(MIGRATION_V5_SQL)?;
    let exists: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('attachments')
                        WHERE name = 'confluence_blob_hash')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        tx.execute_batch("ALTER TABLE attachments ADD COLUMN confluence_blob_hash TEXT NULL")?;
    }
    Ok(())
}

/// Version 1 used the folder path as the subproject `id`.
fn assign_subproject_uuids(tx: &Transaction<'_>) -> Result<()> {
    let old_ids = tx
        .prepare("SELECT id FROM subprojects")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for old_id in old_ids {
        let new_id = Uuid::new_v4().to_string();
        for sql in [
            "UPDATE subprojects SET id = ?1 WHERE id = ?2",
            "UPDATE subprojects SET parent_id = ?1 WHERE parent_id = ?2",
            "UPDATE documents SET subproject_id = ?1 WHERE subproject_id = ?2",
        ] {
            tx.execute(sql, params![new_id, old_id])?;
        }
    }
    Ok(())
}

pub fn run_migrations(conn: &mut Connection) -> Result<()> {
    conn.execute_batch(SCHEMA_BOOTSTRAP_SQL)?;

    let current_raw: Option<String> = conn
        .query_row(
            "SELECT value FROM project_parameters WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .optional()?;

    let current_version: i64 = match current_raw {
        None => 0,
        Some(v) => v.parse::<i64>().map_err(|_| {
            EngineError::DatabaseCorruption(format!(
                "Database corruption detected: invalid schema_version value '{v}' in project_parameters"
            ))
        })?,
    };

    if current_version > CURRENT_SCHEMA_VERSION {
        return Err(EngineError::UnsupportedSchemaVersion {
            found: current_version,
            supported: CURRENT_SCHEMA_VERSION,
        });
    }

    if current_version < 0 {
        return Err(EngineError::DatabaseCorruption(format!(
            "Database corruption detected: negative schema_version value {current_version}"
        )));
    }

    for version in (current_version + 1)..=CURRENT_SCHEMA_VERSION {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        match version {
            1 => {
                tx.execute_batch(MIGRATION_V1_SQL)?;
            }
            2 => assign_subproject_uuids(&tx)?,
            3 => tx.execute_batch(MIGRATION_V3_SQL)?,
            4 => {
                tx.execute_batch(TABLES_SQL)?;
                set_parameter(&tx, "search_index_version", &INDEX_VERSION.to_string())?;
            }
            5 => add_confluence_tables(&tx)?,
            _ => unreachable!("unhandled migration version {version}"),
        }
        let now = utc_now_rfc3339();
        tx.execute(
            "INSERT INTO project_parameters (key, value, created_at, updated_at)
             VALUES ('schema_version', ?1, ?2, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![version.to_string(), now],
        )?;
        tx.commit()?;
    }

    Ok(())
}
