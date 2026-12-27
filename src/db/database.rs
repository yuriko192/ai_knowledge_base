use std::path::Path;

use jiff::{Timestamp, civil::Date, tz::TimeZone};
use rusqlite::{Connection, ErrorCode, MAIN_DB, OpenFlags};

use crate::{
    db::migrations::run_migrations,
    error::{EngineError, Result},
    path::PROJECT_DB_FILE,
};

pub const CURRENT_SCHEMA_VERSION: i64 = 2;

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

/// Separates a database that is only out of reach (locked, no permission, disk full) from a damaged
/// one, because a healthy file must never be offered for removal. Other errors stay as they are.
pub fn classify_db_error(db_path: &Path, err: EngineError) -> EngineError {
    let EngineError::Database(source) = err else {
        return err;
    };
    let db_file = db_path.display();
    let message = format!("{db_file}: {source}");
    match source.sqlite_error_code() {
        Some(
            ErrorCode::DatabaseBusy
            | ErrorCode::DatabaseLocked
            | ErrorCode::PermissionDenied
            | ErrorCode::CannotOpen
            | ErrorCode::ReadOnly
            | ErrorCode::DiskFull
            | ErrorCode::SystemIoFailure,
        ) => EngineError::DatabaseUnavailable(message),
        _ => EngineError::DatabaseCorruption(message),
    }
}

/// Opens (or creates) `<project_dir>/knowledge.db`, applies required PRAGMAs,
/// runs `PRAGMA quick_check(1)`, and applies incremental migrations up to
/// `CURRENT_SCHEMA_VERSION`.
pub fn open_project_db(project_dir: &Path) -> Result<Connection> {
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

    let check: String = conn.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    if check != "ok" {
        return Err(EngineError::DatabaseCorruption(format!(
            "{db_file}: quick_check failed: {check}"
        )));
    }

    // SQLite silently falls back to read-only access, and then only a later save would fail.
    if conn.is_readonly(MAIN_DB)? {
        return Err(EngineError::DatabaseUnavailable(format!(
            "{db_file}: the file is read-only"
        )));
    }

    run_migrations(&mut conn)?;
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
    fn a_new_database_has_only_the_phase_1_schema() {
        let dir = tempfile::tempdir().unwrap();
        let conn = open_project_db(dir.path()).unwrap();
        assert_eq!(schema_version(&conn), "2");
        assert_eq!(
            names(&conn, "table"),
            ["documents", "project_parameters", "subprojects"]
        );
        assert_eq!(
            names(&conn, "index"),
            [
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
        set_version("3");
        for _ in 0..2 {
            assert!(matches!(
                open_project_db(dir.path()),
                Err(EngineError::UnsupportedSchemaVersion {
                    found: 3,
                    supported: 2
                })
            ));
        }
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
        assert_eq!(schema_version(&conn), "2");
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
}
