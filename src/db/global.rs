use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use uuid::Uuid;

use crate::{
    db::database::{classify_db_error, utc_now_rfc3339},
    error::{EngineError, Result},
    path::GLOBAL_DB_FILE,
};

const GLOBAL_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS projects (
    id         TEXT PRIMARY KEY,
    slug       TEXT NOT NULL UNIQUE,
    name       TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
";

/// Opens (or creates) `<data_dir>/global.db`, applies SQLite PRAGMAs, runs
/// `PRAGMA quick_check(1)`, and ensures the `projects` mapping table exists.
pub fn open_global_db(data_dir: &Path) -> Result<Connection> {
    let db_path = data_dir.join(GLOBAL_DB_FILE);
    open_and_create_table(&db_path).map_err(|err| classify_db_error(&db_path, err))
}

fn open_and_create_table(db_path: &Path) -> Result<Connection> {
    let db_file = db_path.display();
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;

    let conn = Connection::open_with_flags(db_path, flags)?;

    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 5000;
         PRAGMA temp_store = MEMORY;",
    )?;

    let check: String = conn.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    if check != "ok" {
        return Err(EngineError::DatabaseCorruption(format!(
            "{db_file}: quick_check failed: {check}"
        )));
    }

    conn.execute_batch(GLOBAL_SCHEMA_SQL)?;
    Ok(conn)
}

/// Ensures a project directory `slug` has a stable UUID in `global.db`, updating
/// its stored display `name` if it changed, and returns the project's UUID.
pub fn ensure_project_id(conn: &Connection, slug: &str, name: &str) -> Result<String> {
    find_or_insert_project(conn, slug, name).map_err(|err| {
        let db_path = Path::new(conn.path().unwrap_or(GLOBAL_DB_FILE));
        classify_db_error(db_path, err)
    })
}

fn find_or_insert_project(conn: &Connection, slug: &str, name: &str) -> Result<String> {
    let existing: Option<(String, String)> = conn
        .query_row(
            "SELECT id, name FROM projects WHERE slug = ?1",
            params![slug],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;

    let now = utc_now_rfc3339();
    match existing {
        Some((id, stored_name)) => {
            if stored_name != name {
                conn.execute(
                    "UPDATE projects SET name = ?1, updated_at = ?2 WHERE id = ?3",
                    params![name, now, id],
                )?;
            }
            Ok(id)
        }
        None => {
            let id = Uuid::new_v4().to_string();
            conn.execute(
                "INSERT INTO projects (id, slug, name, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?4)",
                params![id, slug, name, now],
            )?;
            Ok(id)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_id_depends_on_the_folder_and_not_on_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let id = {
            let conn = open_global_db(dir.path()).unwrap();
            ensure_project_id(&conn, "big", "Big").unwrap()
        };
        assert!(Uuid::parse_str(&id).is_ok());

        let conn = open_global_db(dir.path()).unwrap();
        assert_eq!(ensure_project_id(&conn, "big", "Renamed").unwrap(), id);
        assert_ne!(ensure_project_id(&conn, "big-2", "Renamed").unwrap(), id);
        let name: String = conn
            .query_row("SELECT name FROM projects WHERE id = ?1", [&id], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(name, "Renamed");
    }
}
