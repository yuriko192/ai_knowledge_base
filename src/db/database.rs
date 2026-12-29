use std::{path::Path, sync::Once, time::Duration};

use jiff::{Timestamp, civil::Date, tz::TimeZone};
use rusqlite::{
    Connection, ErrorCode, MAIN_DB, OpenFlags, OptionalExtension,
    auto_extension::{RawAutoExtension, register_auto_extension},
};

use crate::{
    db::migrations::run_migrations,
    error::{EngineError, Result},
    path::PROJECT_DB_FILE,
    search::index,
};

pub const CURRENT_SCHEMA_VERSION: i64 = 5;

/// The `busy_timeout` of a project database.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// Long enough for a running save to finish, and short enough that a page does not hang.
const READ_BUSY_TIMEOUT: Duration = Duration::from_millis(500);

/// Runs a write that a read does on the side, like recording an outside edit. Returns `None` if
/// another connection keeps the write lock, so that the read can go on without it.
pub fn try_write<T>(
    conn: &mut Connection,
    work: impl FnOnce(&mut Connection) -> Result<T>,
) -> Result<Option<T>> {
    conn.busy_timeout(READ_BUSY_TIMEOUT)?;
    let result = work(conn);
    conn.busy_timeout(BUSY_TIMEOUT)?;
    match result {
        Err(EngineError::Database(err))
            if matches!(
                err.sqlite_error_code(),
                Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
            ) =>
        {
            Ok(None)
        }
        other => other.map(Some),
    }
}

/// Current UTC timestamp formatted as RFC 3339 with millisecond precision
/// (e.g., `2026-12-26T06:13:25.123Z`).
pub fn utc_now_rfc3339() -> String {
    format_timestamp(Timestamp::now())
}

fn format_timestamp(ts: Timestamp) -> String {
    let secs = ts.as_second();
    let millis = ts.subsec_nanosecond().rem_euclid(1_000_000_000) / 1_000_000;
    let rounded = Timestamp::new(secs, millis * 1_000_000).unwrap_or(ts);
    format!("{rounded:.3}")
}

/// Converts a hand-written timestamp or plain date (read as UTC midnight) to the stored format.
pub fn normalize_timestamp(raw: &str) -> Option<String> {
    let ts = raw.parse::<Timestamp>().ok().or_else(|| {
        let date = raw.parse::<Date>().ok()?;
        Some(date.to_zoned(TimeZone::UTC).ok()?.timestamp())
    })?;
    Some(format_timestamp(ts))
}

/// The cause of an error that says the database is out of reach, not damaged.
fn unavailable_cause(code: ErrorCode) -> Option<&'static str> {
    Some(match code {
        ErrorCode::DatabaseBusy
        | ErrorCode::DatabaseLocked
        | ErrorCode::FileLockingProtocolFailed => "locked by another connection or program",
        ErrorCode::PermissionDenied => "no permission to access the database",
        ErrorCode::CannotOpen => "the database file cannot be opened",
        ErrorCode::ReadOnly => "the database is read-only",
        ErrorCode::DiskFull => "the disk is full",
        ErrorCode::SystemIoFailure => "a disk I/O error occurred",
        _ => return None,
    })
}

fn is_wrong_type(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::InvalidColumnType(..)
            | rusqlite::Error::FromSqlConversionFailure(..)
            | rusqlite::Error::IntegralValueOutOfRange(..)
            | rusqlite::Error::Utf8Error(..)
    )
}

/// Separates a database that is only out of reach (locked, no permission, disk full) from a damaged
/// one. Only known damage counts as corrupted, because a healthy file must never be offered for
/// removal.
pub fn classify_db_error(db_path: &Path, err: EngineError) -> EngineError {
    let EngineError::Database(source) = err else {
        return err;
    };
    let db_file = db_path.display();
    let code = source.sqlite_error_code();
    if let Some(cause) = code.and_then(unavailable_cause) {
        return EngineError::DatabaseUnavailable(format!("{db_file}: {cause}: {source}"));
    }
    if matches!(
        code,
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
    ) || is_wrong_type(&source)
    {
        return EngineError::DatabaseCorruption(format!(
            "Database corruption detected: {db_file}: {source}"
        ));
    }
    EngineError::DatabaseUnavailable(format!("{db_file}: Failed to read database: {source}"))
}

/// Classifies an error of a project that is already loaded. It only reports: the next scan decides
/// whether a rebuild is offered.
pub fn loaded_db_error(slug: &str, err: EngineError) -> EngineError {
    let EngineError::Database(source) = err else {
        return err;
    };
    match source.sqlite_error_code().and_then(unavailable_cause) {
        Some(cause) => EngineError::DatabaseUnavailable(format!(
            "the database of '{slug}' cannot be used: {cause}: {source}"
        )),
        None => EngineError::DatabaseCorruption(format!(
            "The database of '{slug}' is corrupted. Click Rescan to check it. ({source})"
        )),
    }
}

/// Each table with the schema version that introduced it.
const SCHEMA_TABLES: &[(i64, &str, &[&str])] = &[
    (
        1,
        "project_parameters",
        &["key", "value", "created_at", "updated_at"],
    ),
    (
        1,
        "subprojects",
        &[
            "id",
            "parent_id",
            "name",
            "relative_path",
            "created_at",
            "updated_at",
        ],
    ),
    (
        1,
        "documents",
        &[
            "id",
            "subproject_id",
            "rel_path",
            "title",
            "blob_hash",
            "tags_json",
            "created_at",
            "updated_at",
        ],
    ),
    (
        3,
        "blobs",
        &[
            "blob_hash",
            "content_type",
            "compression",
            "storage_kind",
            "base_hash",
            "payload",
            "raw_size",
            "created_at",
            "updated_at",
        ],
    ),
    (
        3,
        "trees",
        &["tree_hash", "entries_json", "created_at", "updated_at"],
    ),
    (
        3,
        "commits",
        &[
            "commit_hash",
            "parent_hashes_json",
            "root_tree_hash",
            "author_type",
            "author_name",
            "summary",
            "created_at",
            "updated_at",
        ],
    ),
    (
        3,
        "refs",
        &["name", "commit_hash", "created_at", "updated_at"],
    ),
    (
        3,
        "commit_changes",
        &[
            "commit_hash",
            "document_id",
            "path",
            "old_path",
            "old_blob_hash",
            "new_blob_hash",
            "change_kind",
            "created_at",
            "updated_at",
        ],
    ),
    (
        3,
        "document_drafts",
        &[
            "draft_id",
            "document_id",
            "subproject_id",
            "rel_path",
            "base_blob_hash",
            "content",
            "draft_hash",
            "version",
            "updated_by_type",
            "updated_by_name",
            "created_at",
            "updated_at",
        ],
    ),
    (
        3,
        "attachments",
        &[
            "id",
            "document_id",
            "draft_id",
            "rel_path",
            "filename",
            "mime_type",
            "size_bytes",
            "blob_hash",
            "confluence_attachment_id",
            "confluence_version",
            "created_at",
            "updated_at",
        ],
    ),
    (
        5,
        "confluence_pages",
        &[
            "document_id",
            "profile",
            "page_id",
            "page_url",
            "space_key",
            "page_status",
            "base_version",
            "base_enc",
            "base_local_hash",
            "latest_version",
            "latest_enc",
            "drifted",
            "draft_enc",
            "last_checked_at",
            "last_synced_at",
            "last_error",
            "created_at",
            "updated_at",
        ],
    ),
    (
        5,
        "confluence_attachments",
        &[
            "id",
            "document_id",
            "confluence_attachment_id",
            "filename",
            "mime_type",
            "remote_version",
            "payload_enc",
            "created_at",
            "updated_at",
        ],
    ),
    (
        5,
        "confluence_cards",
        &[
            "url",
            "payload_enc",
            "fetched_at",
            "created_at",
            "updated_at",
        ],
    ),
    (
        5,
        "confluence_events",
        &[
            "id",
            "document_id",
            "kind",
            "remote_version",
            "commit_hash",
            "author_type",
            "author_name",
            "created_at",
            "updated_at",
        ],
    ),
    (
        5,
        "merge_tokens",
        &[
            "token_mac",
            "document_id",
            "target_remote_version",
            "payload_enc",
            "status",
            "expires_at",
            "created_at",
            "updated_at",
        ],
    ),
    // The other columns of this table are older.
    (5, "attachments", &["confluence_blob_hash"]),
];

fn column_names(conn: &Connection, table: &str) -> Result<Vec<String>> {
    let names = conn
        .prepare("SELECT name FROM pragma_table_info(?1)")?
        .query_map([table], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(names)
}

/// Checks that the tables and columns of the stored schema version exist. Without this, the
/// migrations would run again on a damaged database and give every subproject a new ID.
fn check_schema(conn: &Connection, db_path: &Path) -> Result<()> {
    let damaged = |reason: String| {
        let db_file = db_path.display();
        Err(EngineError::DatabaseCorruption(format!(
            "Database corruption detected: {db_file}: {reason}"
        )))
    };

    let version: Option<String> = if column_names(conn, "project_parameters")?.is_empty() {
        None
    } else {
        let stored = conn
            .query_row(
                "SELECT value FROM project_parameters WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )
            .optional();
        match stored {
            Ok(version) => version,
            Err(err) if is_wrong_type(&err) => {
                return damaged(format!("invalid schema_version: {err}"));
            }
            // A missing column is reported by name below.
            Err(err) => {
                let columns = column_names(conn, "project_parameters")?;
                match ["key", "value"]
                    .iter()
                    .find(|c| !columns.iter().any(|have| have == *c))
                {
                    Some(column) => {
                        return damaged(format!("missing column 'project_parameters.{column}'"));
                    }
                    None => return Err(err.into()),
                }
            }
        }
    };

    let Some(version) = version else {
        let has_tables = !column_names(conn, "subprojects")?.is_empty()
            || !column_names(conn, "documents")?.is_empty();
        return if has_tables {
            damaged("schema_version is missing, but the database already has tables".to_string())
        } else {
            Ok(())
        };
    };

    let stored = match version.parse::<i64>() {
        // `run_migrations` refuses a newer version.
        Ok(v) if v > CURRENT_SCHEMA_VERSION => return Ok(()),
        Ok(v) if v >= 1 => v,
        _ => return damaged(format!("invalid schema_version value '{version}'")),
    };

    // A table of a later version does not exist yet.
    for (_, table, columns) in SCHEMA_TABLES.iter().filter(|(since, ..)| *since <= stored) {
        let have = column_names(conn, table)?;
        if have.is_empty() {
            return damaged(format!("missing table '{table}'"));
        }
        if let Some(column) = columns.iter().find(|c| !have.iter().any(|h| h == *c)) {
            return damaged(format!("missing column '{table}.{column}'"));
        }
    }
    Ok(())
}

/// Adds `sqlite-vec` to every connection that is opened from now on.
fn register_vector_extension() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: `sqlite3_vec_init` is an SQLite extension entry point, which the crate declares
        // without its arguments.
        let result = unsafe {
            let init = std::mem::transmute::<*const (), RawAutoExtension>(
                sqlite_vec::sqlite3_vec_init as *const (),
            );
            register_auto_extension(init)
        };
        if let Err(err) = result {
            tracing::warn!(error = %err, "semantic search is not available");
        }
    });
}

/// The index is not worth a rebuild of the whole database, so its damage never counts.
fn quick_check(conn: &mut Connection) -> Result<String> {
    let run = |conn: &Connection| {
        conn.query_row("PRAGMA quick_check(1)", [], |row| row.get::<_, String>(0))
    };
    let first = run(conn);
    let report = match &first {
        Ok(report) => report.clone(),
        Err(err) => err.to_string(),
    };
    if !report.contains("chunks_fts") {
        return Ok(first?);
    }
    tracing::warn!(
        report,
        "the search index is damaged, so it is created again"
    );
    index::reset(conn)?;
    Ok(run(conn)?)
}

/// Opens (or creates) `<project_dir>/knowledge.db`, applies required PRAGMAs,
/// runs `PRAGMA quick_check(1)`, and applies incremental migrations up to
/// `CURRENT_SCHEMA_VERSION`.
pub fn open_project_db(project_dir: &Path) -> Result<Connection> {
    register_vector_extension();
    let db_path = project_dir.join(PROJECT_DB_FILE);
    open_and_migrate(&db_path).map_err(|err| classify_db_error(&db_path, err))
}

fn open_and_migrate(db_path: &Path) -> Result<Connection> {
    let db_file = db_path.display();
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;

    let mut conn = Connection::open_with_flags(db_path, flags)?;

    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 5000;
         PRAGMA foreign_keys = OFF;
         PRAGMA temp_store = MEMORY;",
    )?;

    let check = quick_check(&mut conn)?;
    if check != "ok" {
        return Err(EngineError::DatabaseCorruption(format!(
            "Database corruption detected: {db_file}: quick_check failed: {check}"
        )));
    }

    // SQLite silently falls back to read-only access, and then only a later save would fail.
    if conn.is_readonly(MAIN_DB)? {
        return Err(EngineError::DatabaseUnavailable(format!(
            "{db_file}: the file is read-only"
        )));
    }

    check_schema(&conn, db_path)?;
    run_migrations(&mut conn)?;
    index::ensure_tables(&mut conn)?;
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use rusqlite::params;
    use uuid::Uuid;

    use super::*;

    fn names(conn: &Connection, kind: &str) -> Vec<String> {
        conn.prepare(
            "SELECT name FROM sqlite_master WHERE type = ?1 AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .unwrap()
        .query_map([kind], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    fn schema_version(conn: &Connection) -> String {
        conn.query_row(
            "SELECT value FROM project_parameters WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn a_new_database_has_the_current_schema() {
        let dir = tempfile::tempdir().unwrap();
        let conn = open_project_db(dir.path()).unwrap();
        assert_eq!(schema_version(&conn), CURRENT_SCHEMA_VERSION.to_string());
        assert_eq!(
            names(&conn, "table"),
            [
                "attachments",
                "blobs",
                "chunks",
                "chunks_fts",
                "chunks_fts_config",
                "chunks_fts_content",
                "chunks_fts_data",
                "chunks_fts_docsize",
                "chunks_fts_idx",
                "commit_changes",
                "commits",
                "confluence_attachments",
                "confluence_cards",
                "confluence_events",
                "confluence_pages",
                "document_drafts",
                "documents",
                "merge_tokens",
                "project_parameters",
                "refs",
                "search_documents",
                "subprojects",
                "trees",
            ]
        );
        assert_eq!(
            names(&conn, "index"),
            [
                "idx_attachments_blob_hash",
                "idx_attachments_document_id",
                "idx_attachments_draft_id",
                "idx_blobs_base_hash",
                "idx_chunks_content_hash",
                "idx_chunks_document_order",
                "idx_chunks_pending_embedding",
                "idx_commit_changes_document_id",
                "idx_commit_changes_path",
                "idx_commits_created_at",
                "idx_document_drafts_subproject_id",
                "idx_documents_blob_hash",
                "idx_documents_subproject_path",
                "idx_documents_updated_at",
                "idx_subprojects_parent_id",
            ]
        );
    }

    #[test]
    fn the_connection_uses_the_required_pragmas() {
        let dir = tempfile::tempdir().unwrap();
        let conn = open_project_db(dir.path()).unwrap();
        let journal: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal, "wal");
        for (pragma, expected) in [
            ("synchronous", 1),
            ("busy_timeout", 5000),
            ("foreign_keys", 0),
            ("temp_store", 2),
        ] {
            let value: i64 = conn
                .query_row(&format!("PRAGMA {pragma}"), [], |row| row.get(0))
                .unwrap();
            assert_eq!(value, expected, "{pragma}");
        }
    }

    #[test]
    fn a_newer_database_is_refused_and_not_downgraded() {
        let dir = tempfile::tempdir().unwrap();
        let set_version = |version: &str| {
            open_project_db(dir.path())
                .unwrap()
                .execute(
                    "UPDATE project_parameters SET value = ?1 WHERE key = 'schema_version'",
                    [version],
                )
                .unwrap();
        };
        set_version("99");
        for _ in 0..2 {
            assert!(matches!(
                open_project_db(dir.path()),
                Err(EngineError::UnsupportedSchemaVersion {
                    found: 99,
                    supported: CURRENT_SCHEMA_VERSION
                })
            ));
        }
    }

    #[test]
    fn a_version_2_database_is_upgraded_and_not_reported_as_damaged() {
        let dir = tempfile::tempdir().unwrap();
        {
            let conn = open_project_db(dir.path()).unwrap();
            for (_, table, _) in SCHEMA_TABLES.iter().filter(|(since, ..)| *since == 3) {
                conn.execute_batch(&format!("DROP TABLE {table}")).unwrap();
            }
            conn.execute_batch(
                "UPDATE project_parameters SET value = '2' WHERE key = 'schema_version';
                 INSERT INTO documents VALUES ('d', NULL, 'a.md', 'T', 'h', '[]', 't', 't');",
            )
            .unwrap();
        }
        let conn = open_project_db(dir.path()).unwrap();
        assert_eq!(schema_version(&conn), CURRENT_SCHEMA_VERSION.to_string());
        for (_, table, _) in SCHEMA_TABLES {
            assert!(
                names(&conn, "table").contains(&table.to_string()),
                "{table}"
            );
        }
        let id: String = conn
            .query_row("SELECT id FROM documents", [], |row| row.get(0))
            .unwrap();
        assert_eq!(id, "d");

        // From now on the new tables have to be there.
        conn.execute_batch("DROP TABLE blobs").unwrap();
        drop(conn);
        let err = open_project_db(dir.path()).unwrap_err();
        assert!(err.to_string().contains("missing table 'blobs'"), "{err}");
    }

    #[test]
    fn version_1_subprojects_get_uuids_and_keep_their_links() {
        let dir = tempfile::tempdir().unwrap();
        {
            let conn = open_project_db(dir.path()).unwrap();
            for (path, parent) in [("a", None), ("a/b", Some("a"))] {
                conn.execute(
                    "INSERT INTO subprojects VALUES (?1, ?2, ?1, ?1, 't', 't')",
                    params![path, parent],
                )
                .unwrap();
            }
            for (id, sub, path) in [("d1", None, "r.md"), ("d2", Some("a/b"), "a/b/x.md")] {
                conn.execute(
                    "INSERT INTO documents VALUES (?1, ?2, ?3, 'T', 'h', '[]', 't', 't')",
                    params![id, sub, path],
                )
                .unwrap();
            }
            conn.execute(
                "UPDATE project_parameters SET value = '1' WHERE key = 'schema_version'",
                [],
            )
            .unwrap();
        }

        let conn = open_project_db(dir.path()).unwrap();
        assert_eq!(schema_version(&conn), CURRENT_SCHEMA_VERSION.to_string());
        let subproject = |path: &str| -> (String, Option<String>) {
            conn.query_row(
                "SELECT id, parent_id FROM subprojects WHERE relative_path = ?1",
                [path],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
        };
        let document_subproject = |id: &str| -> Option<String> {
            conn.query_row(
                "SELECT subproject_id FROM documents WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap()
        };
        let (a, a_parent) = subproject("a");
        let (b, b_parent) = subproject("a/b");
        assert!(Uuid::parse_str(&a).is_ok() && Uuid::parse_str(&b).is_ok());
        assert_eq!(a_parent, None);
        assert_eq!(b_parent, Some(a));
        assert_eq!(document_subproject("d1"), None);
        assert_eq!(document_subproject("d2"), Some(b));
    }

    #[test]
    fn a_corrupt_file_is_reported_with_its_path() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(PROJECT_DB_FILE),
            "not a database".repeat(100),
        )
        .unwrap();
        let err = open_project_db(dir.path()).unwrap_err();
        assert!(matches!(err, EngineError::DatabaseCorruption(_)));
        assert!(err.to_string().contains(PROJECT_DB_FILE), "{err}");
    }

    #[test]
    fn timestamps_are_converted_to_utc() {
        assert_eq!(
            normalize_timestamp("2026-12-26T13:13:25.123456+07:00").as_deref(),
            Some("2026-12-26T06:13:25.123Z")
        );
        assert_eq!(normalize_timestamp("yesterday"), None);
    }

    #[test]
    fn timestamps_always_have_three_fraction_digits() {
        for (raw, stored) in [
            ("2026-12-26T06:13:25.12Z", "2026-12-26T06:13:25.120Z"),
            ("2026-12-26T06:13:25Z", "2026-12-26T06:13:25.000Z"),
            ("2026-12-26", "2026-12-26T00:00:00.000Z"),
        ] {
            assert_eq!(normalize_timestamp(raw).as_deref(), Some(stored));
        }
    }

    fn sqlite_error(code: i32) -> EngineError {
        EngineError::Database(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(code),
            None,
        ))
    }

    #[test]
    fn only_known_damage_counts_as_corrupted() {
        use rusqlite::ffi;

        let path = Path::new("p/knowledge.db");
        for (code, corrupted, cause) in [
            (ffi::SQLITE_CORRUPT, true, ""),
            (ffi::SQLITE_NOTADB, true, ""),
            (ffi::SQLITE_BUSY, false, "locked by another"),
            (ffi::SQLITE_LOCKED, false, "locked by another"),
            (ffi::SQLITE_PROTOCOL, false, "locked by another"),
            (ffi::SQLITE_PERM, false, "no permission"),
            (ffi::SQLITE_CANTOPEN, false, "cannot be opened"),
            (ffi::SQLITE_READONLY, false, "read-only"),
            (ffi::SQLITE_FULL, false, "disk is full"),
            (ffi::SQLITE_IOERR, false, "disk I/O error"),
            (ffi::SQLITE_NOMEM, false, "Failed to read database"),
            (ffi::SQLITE_ERROR, false, "Failed to read database"),
        ] {
            let err = classify_db_error(path, sqlite_error(code));
            let message = err.to_string();
            assert_eq!(
                matches!(err, EngineError::DatabaseCorruption(_)),
                corrupted,
                "{message}"
            );
            assert_eq!(
                matches!(err, EngineError::DatabaseUnavailable(_)),
                !corrupted,
                "{message}"
            );
            assert!(message.contains("p/knowledge.db"), "{message}");
            assert!(message.contains(cause), "{message}");
        }
        let other = classify_db_error(path, EngineError::ProjectNotFound("x".to_string()));
        assert!(matches!(other, EngineError::ProjectNotFound(_)));
    }

    #[test]
    fn a_loaded_project_reports_every_unknown_error_as_damage() {
        use rusqlite::ffi;

        let locked = loaded_db_error("proj", sqlite_error(ffi::SQLITE_BUSY));
        assert!(matches!(locked, EngineError::DatabaseUnavailable(_)));
        assert!(locked.to_string().contains("'proj'"), "{locked}");
        for code in [ffi::SQLITE_CORRUPT, ffi::SQLITE_ERROR] {
            let err = loaded_db_error("proj", sqlite_error(code));
            assert!(matches!(err, EngineError::DatabaseCorruption(_)));
            let expected = "The database of 'proj' is corrupted. Click Rescan to check it. (";
            assert!(err.to_string().contains(expected), "{err}");
        }
    }

    #[test]
    fn damaged_schemas_are_named_and_not_migrated() {
        for (damage, reason) in [
            ("DROP TABLE documents", "missing table 'documents'"),
            ("DROP TABLE subprojects", "missing table 'subprojects'"),
            (
                "ALTER TABLE documents DROP COLUMN tags_json",
                "missing column 'documents.tags_json'",
            ),
            (
                "ALTER TABLE project_parameters RENAME COLUMN value TO v",
                "missing column 'project_parameters.value'",
            ),
            (
                "DROP TABLE project_parameters",
                "schema_version is missing, but the database already has tables",
            ),
            (
                "DELETE FROM project_parameters; DROP TABLE documents",
                "schema_version is missing, but the database already has tables",
            ),
            (
                "UPDATE project_parameters SET value = 'two'",
                "invalid schema_version value 'two'",
            ),
            (
                "UPDATE project_parameters SET value = '0'",
                "invalid schema_version value '0'",
            ),
            (
                "UPDATE project_parameters SET value = X'FF'",
                "invalid schema_version",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let conn = open_project_db(dir.path()).unwrap();
            conn.execute_batch(damage).unwrap();
            drop(conn);
            for _ in 0..2 {
                let err = open_project_db(dir.path()).unwrap_err();
                assert!(matches!(err, EngineError::DatabaseCorruption(_)), "{err}");
                assert!(err.to_string().contains(reason), "{damage}: {err}");
                assert!(err.to_string().contains(PROJECT_DB_FILE), "{err}");
            }
        }
    }

    #[test]
    fn an_empty_database_file_is_new() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(PROJECT_DB_FILE), "").unwrap();
        assert_eq!(
            schema_version(&open_project_db(dir.path()).unwrap()),
            CURRENT_SCHEMA_VERSION.to_string()
        );
    }

    /// Fills the index by hand, because no document is needed to damage it.
    fn index_a_row(dir: &Path) {
        let conn = open_project_db(dir).unwrap();
        conn.execute_batch(
            "INSERT INTO chunks_fts (rowid, title, heading_path, tags, rel_path, content)
             VALUES (1, 't', '', '', 'a.md', 'word');
             INSERT INTO search_documents VALUES ('d', 'h', 'a.md', '', '');
             INSERT INTO project_parameters VALUES ('embedding_model', 'm', '', '');",
        )
        .unwrap();
    }

    fn rows(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
    }

    #[test]
    fn a_damaged_search_index_is_emptied_and_not_reported() {
        for damage in [
            "UPDATE chunks_fts_content SET c4 = 'changed'",
            "DROP TABLE chunks",
            "DROP TABLE search_documents",
            "UPDATE project_parameters SET value = '0' WHERE key = 'search_index_version'",
        ] {
            let dir = tempfile::tempdir().unwrap();
            index_a_row(dir.path());
            let conn = open_project_db(dir.path()).unwrap();
            assert_eq!(rows(&conn, "search_documents"), 1, "{damage}");
            conn.execute_batch(damage).unwrap();
            drop(conn);

            let conn = open_project_db(dir.path()).unwrap();
            for table in ["chunks", "chunks_fts", "search_documents"] {
                assert_eq!(rows(&conn, table), 0, "{damage}: {table}");
            }
            assert_eq!(index::parameter(&conn, "embedding_model").unwrap(), None);
            let version = index::parameter(&conn, "search_index_version").unwrap();
            assert_eq!(version, Some(index::INDEX_VERSION.to_string()));
        }
    }

    #[test]
    fn every_project_database_can_compare_vectors() {
        let dir = tempfile::tempdir().unwrap();
        let conn = open_project_db(dir.path()).unwrap();
        let version: String = conn
            .query_row("SELECT vec_version()", [], |row| row.get(0))
            .unwrap();
        assert!(version.starts_with('v'), "{version}");
        assert!(!index::has_vectors(&conn).unwrap());
    }

    #[test]
    fn a_version_4_database_gets_the_confluence_tables() {
        let dir = tempfile::tempdir().unwrap();
        let conn = open_project_db(dir.path()).unwrap();
        conn.execute_batch(
            "DROP TABLE confluence_pages;
             DROP TABLE confluence_attachments;
             DROP TABLE confluence_events;
             DROP TABLE confluence_cards;
             DROP TABLE merge_tokens;
             ALTER TABLE attachments DROP COLUMN confluence_blob_hash;
             UPDATE project_parameters SET value = '4' WHERE key = 'schema_version';",
        )
        .unwrap();
        drop(conn);
        let conn = open_project_db(dir.path()).unwrap();
        assert_eq!(schema_version(&conn), CURRENT_SCHEMA_VERSION.to_string());
        let tables = names(&conn, "table");
        assert!(tables.contains(&"confluence_pages".to_string()));
        assert!(tables.contains(&"merge_tokens".to_string()));
        conn.prepare("SELECT confluence_blob_hash FROM attachments")
            .unwrap();
    }
}
