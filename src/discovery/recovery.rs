//! The file operations of the repairs. The engine decides when they run.

use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
};

use jiff::{Timestamp, tz::TimeZone};
use rusqlite::{
    Connection, OpenFlags, Row, TransactionBehavior, params, params_from_iter, types::Value,
};
use uuid::Uuid;

use crate::{
    attachment,
    config::{ProjectConfig, load_project_config, to_yaml, write_in_existing_dir, write_new_file},
    confluence::store,
    db::{open_project_db, utc_now_rfc3339},
    discovery::{PathCheck, check_subproject_path, reconcile::restore_rows_from_commit},
    error::{EngineError, Result},
    history::{self, Commit, blobs, trees},
    path::{PROJECT_CONFIG_FILE, PROJECT_DB_FILE, RelPath, ensure_within_root},
};

/// A UTC timestamp that is safe in a file name on every system, e.g. `20261227T061325123Z`.
pub fn file_timestamp(ts: Timestamp) -> String {
    ts.to_zoned(TimeZone::UTC)
        .strftime("%Y%m%dT%H%M%S%3fZ")
        .to_string()
}

pub fn init_project_config(project_dir: &Path, slug: &str, id: Option<String>) -> Result<()> {
    let config = ProjectConfig {
        id,
        name: slug.to_string(),
        default_confluence_profile: None,
        embeddings: None,
        subprojects: BTreeMap::new(),
    };
    let path = project_dir.join(PROJECT_CONFIG_FILE);
    config.validate(&path)?;
    if !write_new_file(&path, to_yaml(&path, &config)?.as_bytes())? {
        return Err(EngineError::already_exists_in(
            project_dir,
            PROJECT_CONFIG_FILE,
        ));
    }
    Ok(())
}

/// Saves `config.yaml` without creating the project folder.
pub fn save_existing_project_config(project_dir: &Path, config: &ProjectConfig) -> Result<()> {
    let path = project_dir.join(PROJECT_CONFIG_FILE);
    config.validate(&path)?;
    write_in_existing_dir(&path, to_yaml(&path, config)?.as_bytes())
}

/// Creates the missing folders of a configured subproject and returns them, outermost first.
pub fn restore_subproject(project_dir: &Path, relative_path: &str) -> Result<Vec<PathBuf>> {
    let rel = RelPath::parse(relative_path)?;
    ensure_within_root(project_dir, &rel.join_fs(project_dir))?;
    let missing = match check_subproject_path(project_dir, &rel) {
        PathCheck::Missing(parts) => parts,
        PathCheck::InTheWay { part, .. } => {
            return Err(EngineError::already_exists_in(project_dir, part.as_str()));
        }
    };
    let mut created = Vec::new();
    for part in missing {
        let dir = part.join_fs(project_dir);
        if let Err(err) = std::fs::create_dir(&dir) {
            remove_created_folders(&created);
            return Err(if err.kind() == std::io::ErrorKind::AlreadyExists {
                EngineError::already_exists_in(project_dir, part.as_str())
            } else {
                EngineError::io_path(dir.display().to_string(), err)
            });
        }
        created.push(dir);
    }
    Ok(created)
}

/// `remove_dir` only removes empty folders, so nothing of the user is lost.
pub fn remove_created_folders(created: &[PathBuf]) {
    for dir in created.iter().rev() {
        if let Err(err) = std::fs::remove_dir(dir) {
            tracing::warn!(dir = %dir.display(), error = %err, "could not remove a new folder");
        }
    }
}

/// Removes one entry from `config.yaml`. It reads the file again to keep edits made since the last
/// scan.
pub fn remove_subproject(project_dir: &Path, relative_path: &str) -> Result<()> {
    let mut config = load_project_config(project_dir)?;
    config.subprojects.remove(relative_path);
    save_existing_project_config(project_dir, &config)
}

struct SubprojectRow {
    id: String,
    parent_id: Option<String>,
    name: String,
    relative_path: String,
    created_at: String,
    updated_at: String,
}

struct DocumentRow {
    id: String,
    subproject_id: Option<String>,
    rel_path: String,
    title: String,
    blob_hash: String,
    tags_json: String,
    created_at: String,
    updated_at: String,
}

/// What could still be read from a damaged database, so that links keep working.
#[derive(Default)]
pub struct OldRows {
    subprojects: Vec<SubprojectRow>,
    documents: Vec<DocumentRow>,
}

/// Keeps every row before the first read error. A row with an unusable value is skipped, which
/// includes the path-based subproject IDs of a version 1 database.
fn read_rows<T>(
    conn: &Connection,
    sql: &str,
    read: impl Fn(&Row<'_>) -> rusqlite::Result<(String, String, T)>,
) -> Vec<T> {
    let mut out = Vec::new();
    let Ok(mut statement) = conn.prepare(sql) else {
        return out;
    };
    let Ok(mut rows) = statement.query([]) else {
        return out;
    };
    while let Ok(Some(row)) = rows.next() {
        if let Ok((id, path, value)) = read(row)
            && Uuid::parse_str(&id).is_ok()
            && RelPath::parse(&path).is_ok()
        {
            out.push(value);
        }
    }
    out
}

pub fn read_old_rows(project_dir: &Path) -> OldRows {
    let db_path = project_dir.join(PROJECT_DB_FILE);
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = Connection::open_with_flags(&db_path, flags) else {
        return OldRows::default();
    };
    OldRows {
        subprojects: read_rows(
            &conn,
            "SELECT id, parent_id, name, relative_path, created_at, updated_at FROM subprojects",
            |row| {
                let value = SubprojectRow {
                    id: row.get(0)?,
                    parent_id: row.get(1)?,
                    name: row.get(2)?,
                    relative_path: row.get(3)?,
                    created_at: row.get(4)?,
                    updated_at: row.get(5)?,
                };
                Ok((value.id.clone(), value.relative_path.clone(), value))
            },
        ),
        documents: read_rows(
            &conn,
            "SELECT id, subproject_id, rel_path, title, blob_hash, tags_json, created_at, updated_at
             FROM documents",
            |row| {
                let value = DocumentRow {
                    id: row.get(0)?,
                    subproject_id: row.get(1)?,
                    rel_path: row.get(2)?,
                    title: row.get(3)?,
                    blob_hash: row.get(4)?,
                    tags_json: row.get(5)?,
                    created_at: row.get(6)?,
                    updated_at: row.get(7)?,
                };
                Ok((value.id.clone(), value.rel_path.clone(), value))
            },
        ),
    }
}

fn insert_old_rows(conn: &mut Connection, old: &OldRows) -> rusqlite::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for row in &old.subprojects {
        tx.execute(
            "INSERT OR IGNORE INTO subprojects
             (id, parent_id, name, relative_path, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                row.id,
                row.parent_id,
                row.name,
                row.relative_path,
                row.created_at,
                row.updated_at
            ],
        )?;
    }
    for row in &old.documents {
        tx.execute(
            "INSERT OR IGNORE INTO documents
             (id, subproject_id, rel_path, title, blob_hash, tags_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                row.id,
                row.subproject_id,
                row.rel_path,
                row.title,
                row.blob_hash,
                row.tags_json,
                row.created_at,
                row.updated_at
            ],
        )?;
    }
    tx.commit()
}

/// Creates the new database. The scan that follows aligns it with the files.
pub fn create_database(project_dir: &Path, old: &OldRows) -> Result<()> {
    let mut conn = open_project_db(project_dir)?;
    // A dropped transaction rolls back, and the files alone are enough to go on.
    if let Err(err) = insert_old_rows(&mut conn, old) {
        tracing::warn!(error = %err, "rebuilding without the old rows");
    }
    Ok(())
}

/// Calls `copy` for every row until the first read error.
fn each_row(old: &Connection, sql: &str, mut copy: impl FnMut(&Row<'_>) -> Result<()>) {
    let Ok(mut statement) = old.prepare(sql) else {
        return;
    };
    let Ok(mut rows) = statement.query([]) else {
        return;
    };
    while let Ok(Some(row)) = rows.next() {
        if let Err(err) = copy(row) {
            tracing::warn!(error = %err, "a row of the old database was not copied");
        }
    }
}

/// Copies one row unchanged.
fn copy_row(row: &Row<'_>, new: &Connection, table: &str, columns: &str) -> Result<()> {
    let count = columns.split(',').count();
    let values: Vec<Value> = (0..count)
        .map(|index| row.get(index))
        .collect::<rusqlite::Result<_>>()?;
    let places = vec!["?"; count].join(", ");
    new.execute(
        &format!("INSERT OR IGNORE INTO {table} ({columns}) VALUES ({places})"),
        params_from_iter(values),
    )?;
    Ok(())
}

const BLOB_COLUMNS: &str = "blob_hash, content_type, compression, storage_kind, base_hash, \
                            payload, raw_size, created_at, updated_at";
const TREE_COLUMNS: &str = "tree_hash, entries_json, created_at, updated_at";
const COMMIT_COLUMNS: &str = "commit_hash, parent_hashes_json, root_tree_hash, author_type, \
                              author_name, summary, created_at, updated_at";
const CHANGE_COLUMNS: &str = "commit_hash, document_id, path, old_path, old_blob_hash, \
                              new_blob_hash, change_kind, created_at, updated_at";
const DRAFT_COLUMNS: &str = "draft_id, document_id, subproject_id, rel_path, base_blob_hash, \
                             content, draft_hash, version, updated_by_type, updated_by_name, \
                             created_at, updated_at";
const ATTACHMENT_COLUMNS: &str = "id, document_id, draft_id, rel_path, filename, mime_type, \
                                  size_bytes, blob_hash, confluence_attachment_id, \
                                  confluence_version, created_at, updated_at";
/// What the page of a document needs. A damaged snapshot is noticed when it is decrypted.
const CONFLUENCE_TABLES: [(&str, &str); 5] = [
    ("confluence_pages", store::PAGE_COLUMNS),
    ("confluence_attachments", store::FILE_COLUMNS),
    ("confluence_cards", store::CARD_COLUMNS),
    ("confluence_events", store::EVENT_COLUMNS),
    ("merge_tokens", store::TOKEN_COLUMNS),
];

/// Copies history, drafts and attachments from the old database. It goes row by row, because blobs
/// can be too large for memory, and copies only what is still intact.
pub fn copy_history(backup: &Path, project_dir: &Path) -> Result<()> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(old) = Connection::open_with_flags(backup, flags) else {
        return Ok(());
    };
    let mut conn = open_project_db(project_dir)?;
    let new = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    each_row(&old, &format!("SELECT {TREE_COLUMNS} FROM trees"), |row| {
        let (hash, json): (String, String) = (row.get(0)?, row.get(1)?);
        if blobs::hash_bytes(json.as_bytes()) == hash {
            copy_row(row, &new, "trees", TREE_COLUMNS)?;
        }
        Ok(())
    });
    each_row(&old, &format!("SELECT {BLOB_COLUMNS} FROM blobs"), |row| {
        let hash: String = row.get(0)?;
        // A damaged snapshot also loses the older versions that depend on it.
        if blobs::read(&old, &hash).is_ok() {
            copy_row(row, &new, "blobs", BLOB_COLUMNS)?;
        }
        Ok(())
    });
    let mut copied = Vec::new();
    each_row(
        &old,
        &format!("SELECT {COMMIT_COLUMNS} FROM commits ORDER BY rowid"),
        |row| {
            let hash: String = row.get(0)?;
            if let Some(commit) = history::find_commit(&old, &hash)?
                && history::commit_hash(&commit) == hash
            {
                copy_row(row, &new, "commits", COMMIT_COLUMNS)?;
                copied.push(commit);
            }
            Ok(())
        },
    );
    let hashes: HashSet<&str> = copied.iter().map(|c| c.hash.as_str()).collect();
    each_row(
        &old,
        &format!("SELECT {CHANGE_COLUMNS} FROM commit_changes"),
        |row| {
            let hash: String = row.get(0)?;
            if hashes.contains(hash.as_str()) {
                copy_row(row, &new, "commit_changes", CHANGE_COLUMNS)?;
            }
            Ok(())
        },
    );

    let old_head = history::head(&old).ok().flatten();
    let complete = |commit: &&Commit| trees::flatten(&new, &commit.root_tree).is_ok();
    let head = copied
        .iter()
        .find(|c| Some(&c.hash) == old_head.as_ref())
        .filter(complete)
        .or_else(|| copied.iter().rev().find(complete));
    if let Some(head) = head {
        new.execute(
            "INSERT OR REPLACE INTO refs (name, commit_hash, created_at, updated_at)
             VALUES ('HEAD', ?1, ?2, ?2)",
            params![head.hash, utc_now_rfc3339()],
        )?;
        // Without this, a document without an `id` in its file loses its history.
        if let Err(err) = restore_rows_from_commit(project_dir, &new, head) {
            tracing::warn!(error = %err, "document IDs were not restored from the history");
        }
    }

    each_row(
        &old,
        &format!("SELECT {DRAFT_COLUMNS} FROM document_drafts"),
        |row| {
            let (id, rel_path, content): (String, String, String) =
                (row.get(0)?, row.get(3)?, row.get(5)?);
            // Not `parse_doc`, because a scan also finds files that end with `.MD`.
            if Uuid::parse_str(&id).is_ok() && RelPath::parse(&rel_path).is_ok() {
                copy_row(row, &new, "document_drafts", DRAFT_COLUMNS)?;
                new.execute(
                    "UPDATE document_drafts SET draft_hash = ?1 WHERE draft_id = ?2",
                    params![blobs::hash_bytes(content.as_bytes()), id],
                )?;
            }
            Ok(())
        },
    );
    each_row(
        &old,
        &format!("SELECT {ATTACHMENT_COLUMNS} FROM attachments"),
        |row| {
            let (id, rel_path): (String, String) = (row.get(0)?, row.get(3)?);
            if Uuid::parse_str(&id).is_ok()
                && attachment::asset_path(project_dir, &rel_path).is_ok()
            {
                copy_row(row, &new, "attachments", ATTACHMENT_COLUMNS)?;
            }
            Ok(())
        },
    );
    // Apart from the row, because a database before version 5 has no such column.
    each_row(
        &old,
        "SELECT id, confluence_blob_hash FROM attachments WHERE confluence_blob_hash IS NOT NULL",
        |row| {
            new.execute(
                "UPDATE attachments SET confluence_blob_hash = ?2 WHERE id = ?1",
                params![row.get::<_, String>(0)?, row.get::<_, String>(1)?],
            )?;
            Ok(())
        },
    );
    for (table, columns) in CONFLUENCE_TABLES {
        each_row(&old, &format!("SELECT {columns} FROM {table}"), |row| {
            copy_row(row, &new, table, columns)
        });
    }
    new.commit()?;
    Ok(())
}

/// Documents can get a new ID in a rebuild, so a draft of an unknown one is connected to the
/// document with the same path. Called after the scan.
pub fn reconnect_drafts(conn: &Connection) -> Result<()> {
    conn.execute(
        "UPDATE OR IGNORE document_drafts
         SET document_id = (SELECT id FROM documents d WHERE d.rel_path = document_drafts.rel_path)
         WHERE document_id IS NOT NULL AND document_id NOT IN (SELECT id FROM documents)
               AND rel_path IN (SELECT rel_path FROM documents)",
        [],
    )?;
    conn.execute(
        "DELETE FROM document_drafts
         WHERE document_id IS NOT NULL AND document_id NOT IN (SELECT id FROM documents)",
        [],
    )?;
    Ok(())
}

/// The main file is last, so a crash leaves either the old database or none.
const DB_SUFFIXES: [&str; 3] = ["-wal", "-shm", ""];

/// The renamed files of a damaged database.
pub struct Backup {
    project_dir: PathBuf,
    stem: String,
    renamed: Vec<&'static str>,
}

impl Backup {
    pub fn new(project_dir: &Path) -> Self {
        let timestamp = file_timestamp(Timestamp::now());
        Self {
            project_dir: project_dir.to_path_buf(),
            stem: format!("knowledge.corrupt-{timestamp}.db"),
            renamed: Vec::new(),
        }
    }

    pub fn file_name(&self) -> &str {
        &self.stem
    }

    fn original(&self, suffix: &str) -> PathBuf {
        self.project_dir.join(format!("{PROJECT_DB_FILE}{suffix}"))
    }

    fn renamed_to(&self, suffix: &str) -> PathBuf {
        let stem = &self.stem;
        self.project_dir.join(format!("{stem}{suffix}"))
    }

    /// Stops at the first failure. `roll_back` then returns the files already renamed.
    pub fn rename_old_files(&mut self) -> Result<()> {
        for suffix in DB_SUFFIXES {
            let from = self.original(suffix);
            match std::fs::rename(&from, self.renamed_to(suffix)) {
                Ok(()) => self.renamed.push(suffix),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(EngineError::io_path(from.display().to_string(), e)),
            }
        }
        Ok(())
    }

    /// `remove_new` is set once a new database may exist under the original names.
    pub fn roll_back(&self, remove_new: bool) -> Result<()> {
        if remove_new {
            for suffix in DB_SUFFIXES {
                let path = self.original(suffix);
                match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    // An old database must not end up next to a new `-wal` file.
                    Err(e) => return Err(EngineError::io_path(path.display().to_string(), e)),
                }
            }
        }
        let mut restored = Vec::new();
        for &suffix in self.renamed.iter().rev() {
            if let Err(e) = std::fs::rename(self.renamed_to(suffix), self.original(suffix)) {
                for suffix in restored {
                    if let Err(err) =
                        std::fs::rename(self.original(suffix), self.renamed_to(suffix))
                    {
                        tracing::error!(error = %err, "the backup files are split");
                    }
                }
                let path = self.original(suffix);
                return Err(EngineError::io_path(path.display().to_string(), e));
            }
            restored.push(suffix);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn project_with_db_files() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (suffix, text) in [("", "main"), ("-wal", "wal"), ("-shm", "shm")] {
            fs::write(dir.path().join(format!("{PROJECT_DB_FILE}{suffix}")), text).unwrap();
        }
        dir
    }

    #[test]
    fn timestamps_are_utc_and_safe_in_file_names() {
        for (raw, name) in [
            ("2026-12-27T06:13:25.123456Z", "20261227T061325123Z"),
            ("2026-12-27T06:13:25+07:00", "20261226T231325000Z"),
        ] {
            assert_eq!(file_timestamp(raw.parse().unwrap()), name);
        }
    }

    #[test]
    fn a_new_config_has_only_the_name_and_never_replaces_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(PROJECT_CONFIG_FILE);
        init_project_config(dir.path(), "my-notes", None).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap().trim(), "name: my-notes");

        fs::write(&file, "name: Mine # comment\n").unwrap();
        assert!(matches!(
            init_project_config(dir.path(), "my-notes", None),
            Err(EngineError::AlreadyExists(_))
        ));
        assert_eq!(fs::read_to_string(&file).unwrap(), "name: Mine # comment\n");
        assert_eq!(names(dir.path()), [PROJECT_CONFIG_FILE]);
    }

    #[test]
    fn a_config_repair_does_not_bring_back_a_deleted_project() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("gone");
        assert!(init_project_config(&gone, "gone", None).is_err());
        assert!(remove_subproject(&gone, "x").is_err());
        assert!(!gone.exists());
    }

    #[test]
    fn restore_creates_only_the_missing_folders() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("a")).unwrap();
        let created = restore_subproject(dir.path(), "a/b/c").unwrap();
        assert_eq!(created, ["a/b", "a/b/c"].map(|p| dir.path().join(p)));

        remove_created_folders(&created);
        assert!(dir.path().join("a").is_dir());
        assert!(!dir.path().join("a/b").exists());
    }

    #[test]
    fn removing_created_folders_keeps_files() {
        let dir = tempfile::tempdir().unwrap();
        let created = restore_subproject(dir.path(), "a/b").unwrap();
        fs::write(dir.path().join("a/user.md"), "x").unwrap();
        remove_created_folders(&created);
        assert!(!dir.path().join("a/b").exists());
        assert!(dir.path().join("a/user.md").exists());
    }

    #[test]
    fn restore_refuses_a_path_that_is_taken_or_outside() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("proj");
        fs::create_dir(&project).unwrap();
        fs::write(project.join("a"), "a file").unwrap();
        let err = restore_subproject(&project, "a/b").unwrap_err();
        assert_eq!(
            err.to_string(),
            "Already exists: 'a' already exists in the directory 'proj'"
        );
        assert!(matches!(
            restore_subproject(&project, "../b"),
            Err(EngineError::InvalidPath(_))
        ));
        assert_eq!(names(root.path()), ["proj"]);
        assert_eq!(fs::read_to_string(project.join("a")).unwrap(), "a file");
    }

    #[cfg(unix)]
    #[test]
    fn restore_does_not_write_through_a_symlink() {
        let root = tempfile::tempdir().unwrap();
        let (project, outside) = (root.path().join("proj"), root.path().join("outside"));
        fs::create_dir(&project).unwrap();
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, project.join("link")).unwrap();
        assert!(restore_subproject(&project, "link/new").is_err());
        assert!(names(&outside).is_empty());
    }

    #[test]
    fn remove_deletes_one_key_of_the_file_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(PROJECT_CONFIG_FILE),
            "name: P\nembeddings:\n  model: custom\nsubprojects:\n  a:\n    name: A\n  a/b:\n    name: B\n",
        )
        .unwrap();
        remove_subproject(dir.path(), "a").unwrap();
        let config = load_project_config(dir.path()).unwrap();
        assert_eq!(config.subprojects.keys().collect::<Vec<_>>(), ["a/b"]);
        assert_eq!(config.embeddings.unwrap().model, "custom");
    }

    #[test]
    fn unusable_old_rows_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let ids: Vec<_> = (0..4).map(|_| Uuid::new_v4().to_string()).collect();
        {
            let conn = open_project_db(dir.path()).unwrap();
            for (id, path) in [(ids[0].as_str(), "good"), ("a/b", "a/b"), (&ids[1], "../x")] {
                conn.execute(
                    "INSERT INTO subprojects VALUES (?1, NULL, 'n', ?2, 't', 't')",
                    params![id, path],
                )
                .unwrap();
            }
            let insert = "INSERT INTO documents VALUES (?1, NULL, ?2, ?3, 'h', '[]', 't', 't')";
            conn.execute(insert, params![ids[2], "good.md", "T"])
                .unwrap();
            conn.execute(insert, params![ids[3], "blob.md", vec![255u8]])
                .unwrap();
            conn.execute(insert, params!["not-a-uuid", "id.md", "T"])
                .unwrap();
        }
        let old = read_old_rows(dir.path());
        let subprojects: Vec<_> = old.subprojects.iter().map(|r| &r.id).collect();
        let documents: Vec<_> = old.documents.iter().map(|r| &r.id).collect();
        assert_eq!((subprojects, documents), (vec![&ids[0]], vec![&ids[2]]));
    }

    #[test]
    fn duplicate_old_rows_do_not_stop_a_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let row = |path: &str| SubprojectRow {
            id: "same".to_string(),
            parent_id: None,
            name: "n".to_string(),
            relative_path: path.to_string(),
            created_at: "t".to_string(),
            updated_at: "t".to_string(),
        };
        let old = OldRows {
            subprojects: vec![row("a"), row("b")],
            documents: Vec::new(),
        };
        create_database(dir.path(), &old).unwrap();
        let count: i64 = open_project_db(dir.path())
            .unwrap()
            .query_row("SELECT COUNT(*) FROM subprojects", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn unreadable_old_databases_give_no_rows() {
        let dir = tempfile::tempdir().unwrap();
        for garbage in [None, Some("garbage ".repeat(500))] {
            if let Some(text) = garbage {
                fs::write(dir.path().join(PROJECT_DB_FILE), text).unwrap();
            }
            let old = read_old_rows(dir.path());
            assert!(old.subprojects.is_empty() && old.documents.is_empty());
        }
    }

    #[test]
    fn the_three_files_share_a_backup_name_and_can_be_moved_back() {
        let dir = project_with_db_files();
        let mut backup = Backup::new(dir.path());
        backup.rename_old_files().unwrap();
        let main = backup.file_name().to_string();
        assert!(main.starts_with("knowledge.corrupt-") && main.ends_with("Z.db"));
        assert_eq!(
            names(dir.path()),
            [main.clone(), format!("{main}-shm"), format!("{main}-wal")]
        );

        // The new database is removed before the old files go back.
        fs::write(dir.path().join(PROJECT_DB_FILE), "new").unwrap();
        fs::write(dir.path().join("knowledge.db-journal-note"), "user").unwrap();
        backup.roll_back(true).unwrap();
        for (suffix, text) in [("", "main"), ("-wal", "wal"), ("-shm", "shm")] {
            let file = dir.path().join(format!("{PROJECT_DB_FILE}{suffix}"));
            assert_eq!(fs::read_to_string(file).unwrap(), text);
        }
        assert_eq!(names(dir.path()).len(), 4);
    }

    #[test]
    fn the_main_file_moves_last_and_a_half_finished_rename_can_be_undone() {
        let dir = project_with_db_files();
        let mut backup = Backup::new(dir.path());
        let main = backup.file_name().to_string();
        let blocked = dir.path().join(format!("{main}-shm"));
        fs::create_dir(&blocked).unwrap();

        assert!(backup.rename_old_files().is_err());
        assert_eq!(
            names(dir.path()),
            [
                format!("{main}-shm"),
                format!("{main}-wal"),
                PROJECT_DB_FILE.to_string(),
                format!("{PROJECT_DB_FILE}-shm"),
            ]
        );
        fs::remove_dir(&blocked).unwrap();
        backup.roll_back(false).unwrap();
        for (suffix, text) in [("", "main"), ("-wal", "wal"), ("-shm", "shm")] {
            let file = dir.path().join(format!("{PROJECT_DB_FILE}{suffix}"));
            assert_eq!(fs::read_to_string(file).unwrap(), text);
        }
        assert_eq!(names(dir.path()).len(), 3);
    }

    #[test]
    fn missing_side_files_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(PROJECT_DB_FILE), "main").unwrap();
        let mut backup = Backup::new(dir.path());
        backup.rename_old_files().unwrap();
        assert_eq!(names(dir.path()), [backup.file_name()]);
        backup.roll_back(false).unwrap();
        assert_eq!(names(dir.path()), [PROJECT_DB_FILE]);
    }

    #[test]
    fn a_failed_rollback_keeps_the_backup_files_together() {
        // A folder in the way makes the removal or the rename fail.
        for (blocked, remove_new) in [("", true), ("-wal", false)] {
            let dir = project_with_db_files();
            let mut backup = Backup::new(dir.path());
            backup.rename_old_files().unwrap();
            let folder = dir.path().join(format!("{PROJECT_DB_FILE}{blocked}"));
            fs::create_dir(&folder).unwrap();

            assert!(backup.roll_back(remove_new).is_err());
            let main = backup.file_name();
            for (suffix, text) in [("", "main"), ("-wal", "wal"), ("-shm", "shm")] {
                let file = dir.path().join(format!("{main}{suffix}"));
                assert_eq!(fs::read_to_string(file).unwrap(), text);
            }
            assert_eq!(names(dir.path()).len(), 4);
        }
    }
}
