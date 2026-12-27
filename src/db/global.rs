use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use uuid::Uuid;

use crate::{
    config::{load_project_config, write_project_id},
    db::database::{classify_db_error, utc_now_rfc3339},
    error::{EngineError, Result},
    path::{GLOBAL_DB_FILE, PROJECT_CONFIG_FILE},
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
            "Database corruption detected: {db_file}: quick_check failed: {check}"
        )));
    }

    conn.execute_batch(GLOBAL_SCHEMA_SQL)?;
    Ok(conn)
}

/// Returns the UUID of the project in `<data_dir>/<slug>`, and records it in `global.db`.
///
/// The `id` in `config.yaml` wins, so a renamed or restored folder keeps its UUID. A config without
/// one keeps the UUID of its folder name and gets it written, and a copy of an existing project gets a new one.
pub fn ensure_project_id(
    conn: &Connection,
    data_dir: &Path,
    slug: &str,
    name: &str,
) -> Result<String> {
    find_or_insert_project(conn, data_dir, slug, name).map_err(|err| {
        let db_path = Path::new(conn.path().unwrap_or(GLOBAL_DB_FILE));
        classify_db_error(db_path, err)
    })
}

/// Removes a project whose folder is gone, so that a new folder with the same name gets a new UUID.
pub fn forget_project(conn: &Connection, slug: &str) -> Result<()> {
    conn.execute("DELETE FROM projects WHERE slug = ?1", params![slug])
        .map_err(|err| {
            let db_path = Path::new(conn.path().unwrap_or(GLOBAL_DB_FILE));
            classify_db_error(db_path, err.into())
        })?;
    Ok(())
}

/// Removes every project whose folder is gone. A folder that comes back has its UUID in
/// `config.yaml`.
pub fn forget_missing_projects<'a>(
    conn: &Connection,
    present: impl Fn(&str) -> bool + 'a,
) -> Result<()> {
    let slugs = conn
        .prepare("SELECT slug FROM projects")
        .and_then(|mut statement| {
            statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(|err| {
            let db_path = Path::new(conn.path().unwrap_or(GLOBAL_DB_FILE));
            classify_db_error(db_path, err.into())
        })?;
    for slug in slugs.iter().filter(|slug| !present(slug)) {
        forget_project(conn, slug)?;
    }
    Ok(())
}

/// Whether the folder `slug` still is the project `id`. A config that cannot be read counts, so
/// that a copy does not take the UUID of a broken project.
fn still_owns(data_dir: &Path, slug: &str, id: &str) -> bool {
    let project_dir = data_dir.join(slug);
    match load_project_config(&project_dir) {
        Ok(config) => config.id.as_deref() == Some(id),
        Err(_) => project_dir.join(PROJECT_CONFIG_FILE).exists(),
    }
}

fn find_or_insert_project(
    conn: &Connection,
    data_dir: &Path,
    slug: &str,
    name: &str,
) -> Result<String> {
    let project_dir = data_dir.join(slug);
    let config = load_project_config(&project_dir).ok();
    let config_id = config.as_ref().and_then(|c| c.id.clone());

    let by_slug: Option<String> = conn
        .query_row(
            "SELECT id FROM projects WHERE slug = ?1",
            params![slug],
            |row| row.get(0),
        )
        .optional()?;

    let id = match &config_id {
        Some(id) => {
            let owner: Option<String> = conn
                .query_row(
                    "SELECT slug FROM projects WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()?;
            match owner {
                // A copy. Reuse its own UUID if an earlier write to its config failed.
                Some(owner) if owner != slug && still_owns(data_dir, &owner, id) => {
                    by_slug.unwrap_or_else(|| Uuid::new_v4().to_string())
                }
                _ => id.clone(),
            }
        }
        None => by_slug.unwrap_or_else(|| Uuid::new_v4().to_string()),
    };

    if config.is_some()
        && config_id.as_ref() != Some(&id)
        && let Err(err) = write_project_id(&project_dir, &id)
    {
        tracing::warn!(project = %slug, error = %err, "could not write the project id");
    }

    let now = utc_now_rfc3339();
    // Another row with this name belongs to a project that is no longer in this folder.
    conn.execute(
        "DELETE FROM projects WHERE slug = ?1 AND id != ?2",
        params![slug, id],
    )?;
    conn.execute(
        "INSERT INTO projects (id, slug, name, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?4)
         ON CONFLICT (id) DO UPDATE SET slug = ?2, name = ?3, updated_at = ?4
         WHERE slug != ?2 OR name != ?3",
        params![id, slug, name, now],
    )?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_id_depends_on_the_folder_and_not_on_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let id = {
            let conn = open_global_db(dir.path()).unwrap();
            ensure_project_id(&conn, dir.path(), "big", "Big").unwrap()
        };
        assert!(Uuid::parse_str(&id).is_ok());

        let conn = open_global_db(dir.path()).unwrap();
        assert_eq!(
            ensure_project_id(&conn, dir.path(), "big", "Renamed").unwrap(),
            id
        );
        assert_ne!(
            ensure_project_id(&conn, dir.path(), "big-2", "Renamed").unwrap(),
            id
        );
        let name: String = conn
            .query_row("SELECT name FROM projects WHERE id = ?1", [&id], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(name, "Renamed");
    }

    struct Projects {
        dir: tempfile::TempDir,
        conn: Connection,
    }

    impl Projects {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let conn = open_global_db(dir.path()).unwrap();
            Self { dir, conn }
        }

        fn write(&self, slug: &str, config: &str) {
            let folder = self.dir.path().join(slug);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(PROJECT_CONFIG_FILE), config).unwrap();
        }

        fn id(&self, slug: &str) -> String {
            ensure_project_id(&self.conn, self.dir.path(), slug, "P").unwrap()
        }

        fn config_id(&self, slug: &str) -> Option<String> {
            load_project_config(&self.dir.path().join(slug)).unwrap().id
        }

        fn rename(&self, from: &str, to: &str) {
            let path = |slug: &str| self.dir.path().join(slug);
            std::fs::rename(path(from), path(to)).unwrap();
        }
    }

    #[test]
    fn the_id_moves_with_the_folder_and_survives_a_new_global_db() {
        let mut p = Projects::new();
        p.write("a", "name: P\n");
        let id = p.id("a");
        assert_eq!(p.config_id("a").as_deref(), Some(id.as_str()));

        p.rename("a", "b");
        assert_eq!(p.id("b"), id);

        p.conn = Connection::open_in_memory().unwrap();
        p.conn.execute_batch(GLOBAL_SCHEMA_SQL).unwrap();
        assert_eq!(p.id("b"), id);
    }

    #[test]
    fn folders_that_swap_names_keep_their_ids() {
        let p = Projects::new();
        for slug in ["a", "b"] {
            p.write(slug, "name: P\n");
        }
        let (a, b) = (p.id("a"), p.id("b"));
        p.rename("a", "tmp");
        p.rename("b", "a");
        p.rename("tmp", "b");
        assert_eq!((p.id("a"), p.id("b")), (b, a));
    }

    #[test]
    fn a_copy_gets_its_own_id_and_the_original_keeps_its_id() {
        let p = Projects::new();
        p.write("big", "name: P\n");
        let id = p.id("big");
        // The copy is scanned first, because its name sorts first.
        p.write("a-copy", &format!("id: {id}\nname: P\n"));
        let copy = p.id("a-copy");
        assert_ne!(copy, id);
        assert_eq!(p.config_id("a-copy").as_deref(), Some(copy.as_str()));
        assert_eq!((p.id("a-copy"), p.id("big")), (copy, id.clone()));

        // A broken config still belongs to its project.
        p.write("big", "name: [\n");
        p.write("other-copy", &format!("id: {id}\nname: P\n"));
        assert_ne!(p.id("other-copy"), id);
        assert_eq!(p.id("big"), id);
    }

    #[test]
    fn only_projects_without_a_folder_are_forgotten() {
        let p = Projects::new();
        let (gone, kept) = (p.id("gone"), p.id("kept"));
        forget_missing_projects(&p.conn, |slug| slug == "kept").unwrap();
        assert_ne!(p.id("gone"), gone);
        assert_eq!(p.id("kept"), kept);
    }
}
