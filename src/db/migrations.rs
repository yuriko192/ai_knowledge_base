use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use uuid::Uuid;

use crate::{
    db::database::{CURRENT_SCHEMA_VERSION, utc_now_rfc3339},
    error::{EngineError, Result},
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
