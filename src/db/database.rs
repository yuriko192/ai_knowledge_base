use std::path::Path;

use jiff::{Timestamp, civil::Date, tz::TimeZone};
use rusqlite::{Connection, OpenFlags};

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
    rounded.to_string()
}

/// Converts a hand-written timestamp or plain date (read as UTC midnight) to the stored format.
pub fn normalize_timestamp(raw: &str) -> Option<String> {
    let ts = raw.parse::<Timestamp>().ok().or_else(|| {
        let date = raw.parse::<Date>().ok()?;
        Some(date.to_zoned(TimeZone::UTC).ok()?.timestamp())
    })?;
    Some(format_timestamp(ts))
}

/// Opens (or creates) `<project_dir>/knowledge.db`, applies required PRAGMAs,
/// runs `PRAGMA quick_check(1)`, and applies incremental migrations up to
/// `CURRENT_SCHEMA_VERSION`.
pub fn open_project_db(project_dir: &Path) -> Result<Connection> {
    let db_path = project_dir.join(PROJECT_DB_FILE);
    let db_file = db_path.display();
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;

    let mut conn = Connection::open_with_flags(&db_path, flags)
        .map_err(|e| EngineError::DatabaseCorruption(format!("{db_file}: {e}")))?;

    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 5000;
         PRAGMA foreign_keys = OFF;
         PRAGMA temp_store = MEMORY;",
    )
    .map_err(|e| EngineError::DatabaseCorruption(format!("{db_file}: {e}")))?;

    let check: String = conn
        .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
        .map_err(|e| EngineError::DatabaseCorruption(format!("{db_file}: {e}")))?;

    if check != "ok" {
        return Err(EngineError::DatabaseCorruption(format!(
            "{db_file}: quick_check failed: {check}"
        )));
    }

    run_migrations(&mut conn)?;
    Ok(conn)
}
