use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use rusqlite::{Connection, TransactionBehavior, params};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::{
    config::{ProjectConfig, RootConfig, load_project_config},
    db::{open_project_db, utc_now_rfc3339},
    discovery::{
        health::{HealthIssue, HealthIssueCode, IssueSeverity, ProjectHealth, SubprojectInfo},
        reconcile::reconcile_documents,
    },
    error::{EngineError, Result},
    path::{PROJECT_CONFIG_FILE, PROJECT_DB_FILE, RESERVED_ASSETS_DIR, RelPath, fs_rel_to_string},
};

pub struct ProjectHandle {
    pub slug: String,
    pub root_dir: PathBuf,
    pub config: ProjectConfig,
    pub conn: Mutex<Connection>,
    pub write_lock: Mutex<()>,
}

pub struct DiscoveredProject {
    pub slug: String,
    pub name: String,
    pub root_dir: PathBuf,
    pub health: ProjectHealth,
    pub issues: Vec<HealthIssue>,
    pub handle: Option<Arc<ProjectHandle>>,
}

impl DiscoveredProject {
    pub fn has_errors(&self) -> bool {
        self.health == ProjectHealth::Error
    }
}

/// Recursively walks a project directory to discover all non-hidden, non-`_assets` subprojects.
pub fn walk_subprojects(project_root: &Path) -> Result<Vec<RelPath>> {
    let mut out = Vec::new();
    walk_subprojects_inner(project_root, project_root, true, &mut out);
    out.sort();
    Ok(out)
}

fn walk_subprojects_inner(project_root: &Path, dir: &Path, is_root: bool, out: &mut Vec<RelPath>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if is_root && name == RESERVED_ASSETS_DIR {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() || !file_type.is_dir() {
            continue;
        }

        let path = entry.path();
        if let Some(rel_str) = fs_rel_to_string(project_root, &path)
            && let Ok(rel) = RelPath::parse(&rel_str)
        {
            out.push(rel);
            walk_subprojects_inner(project_root, &path, false, out);
        }
    }
}

/// Synchronizes discovered subprojects on disk into the `subprojects` SQLite table.
pub fn sync_subprojects_table(
    conn: &mut Connection,
    discovered: &[RelPath],
    config: &ProjectConfig,
) -> Result<()> {
    let now = utc_now_rfc3339();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let mut existing: BTreeMap<String, (String, Option<String>, String)> = BTreeMap::new();
    {
        let mut stmt = tx.prepare("SELECT relative_path, id, parent_id, name FROM subprojects")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        for r in rows {
            let (rel_path, id, parent_id, name) = r?;
            existing.insert(rel_path, (id, parent_id, name));
        }
    }

    let discovered_set: BTreeSet<&str> = discovered.iter().map(RelPath::as_str).collect();

    // `discovered` is sorted, so a parent always gets its id before its children need it.
    let mut ids: BTreeMap<&str, String> = BTreeMap::new();
    for rel in discovered {
        let rel_path = rel.as_str();
        let parent_id = rel.parent().and_then(|p| ids.get(p.as_str()).cloned());
        let name = config
            .subprojects
            .get(rel_path)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| rel.file_name().to_string());

        let id = match existing.get(rel_path) {
            Some((id, old_parent, old_name)) => {
                if old_parent != &parent_id || old_name != &name {
                    tx.execute(
                        "UPDATE subprojects
                         SET parent_id = ?1, name = ?2, updated_at = ?3
                         WHERE id = ?4",
                        params![parent_id, name, now, id],
                    )?;
                }
                id.clone()
            }
            None => {
                let id = Uuid::new_v4().to_string();
                tx.execute(
                    "INSERT INTO subprojects (id, parent_id, name, relative_path, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                    params![id, parent_id, name, rel_path, now],
                )?;
                id
            }
        };
        ids.insert(rel_path, id);
    }

    for (rel_path, (id, _, _)) in &existing {
        if !discovered_set.contains(rel_path.as_str()) {
            tx.execute("DELETE FROM subprojects WHERE id = ?1", params![id])?;
        }
    }

    tx.commit()?;
    Ok(())
}

pub fn list_subprojects_from_db(conn: &Connection) -> Result<Vec<SubprojectInfo>> {
    let mut stmt = conn.prepare(
        "SELECT id, parent_id, name, relative_path, created_at, updated_at
         FROM subprojects
         ORDER BY relative_path ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(SubprojectInfo {
            id: row.get(0)?,
            parent_id: row.get(1)?,
            name: row.get(2)?,
            relative_path: row.get(3)?,
            created_at: row.get(4)?,
            updated_at: row.get(5)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn discover_project(
    root_config: &RootConfig,
    project_dir: &Path,
    slug: &str,
) -> DiscoveredProject {
    let config_path = project_dir.join(PROJECT_CONFIG_FILE);
    let rel_config = format!("{slug}/{PROJECT_CONFIG_FILE}");
    let rel_db = format!("{slug}/{PROJECT_DB_FILE}");

    // 1. Check config.yaml presence
    if !config_path.exists() {
        return DiscoveredProject {
            slug: slug.to_string(),
            name: slug.to_string(),
            root_dir: project_dir.to_path_buf(),
            health: ProjectHealth::Error,
            issues: vec![HealthIssue {
                code: HealthIssueCode::MissingProjectConfig,
                severity: IssueSeverity::Error,
                target_path: rel_config,
                message: "Project config.yaml is missing.".to_string(),
                manual_hint: format!(
                    "Create '{slug}/config.yaml' with at least 'name: <Project Name>' and click Rescan, or remove the empty directory."
                ),
            }],
            handle: None,
        };
    }

    // 2. Parse & validate config.yaml
    let project_config = match load_project_config(project_dir) {
        Ok(cfg) => cfg,
        Err(err) => {
            return DiscoveredProject {
                slug: slug.to_string(),
                name: slug.to_string(),
                root_dir: project_dir.to_path_buf(),
                health: ProjectHealth::Error,
                issues: vec![HealthIssue {
                    code: HealthIssueCode::InvalidProjectConfig,
                    severity: IssueSeverity::Error,
                    target_path: rel_config,
                    message: err.to_string(),
                    manual_hint: format!(
                        "Fix the YAML syntax or schema validation error in '{slug}/config.yaml' and click Rescan."
                    ),
                }],
                handle: None,
            };
        }
    };

    let mut issues = Vec::new();

    // 3. Cross-validate default_confluence_profile
    if let Some(profile) = &project_config.default_confluence_profile
        && !root_config.confluence.profiles.contains_key(profile)
    {
        issues.push(HealthIssue {
            code: HealthIssueCode::UnknownConfluenceProfile,
            severity: IssueSeverity::Warning,
            target_path: rel_config.clone(),
            message: format!(
                "default_confluence_profile '{profile}' is not defined in root config.yaml under confluence.profiles."
            ),
            manual_hint: format!(
                "Add profile '{profile}' to root config.yaml or update/clear default_confluence_profile in Project Settings."
            ),
        });
    }

    // 4. Open SQLite DB, quick_check, and migrate
    let mut conn = match open_project_db(project_dir) {
        Ok(c) => c,
        Err(err) => {
            let hint = match err {
                EngineError::UnsupportedSchemaVersion { .. } => format!(
                    "This '{slug}/knowledge.db' was created by a newer version of ai_knowledge. Upgrade the binary or move the DB aside and click Rescan."
                ),
                _ => format!(
                    "Inspect, restore, or remove the corrupted '{slug}/knowledge.db' (and any -wal/-shm files), then click Rescan to rebuild it from Markdown files."
                ),
            };
            issues.push(HealthIssue {
                code: HealthIssueCode::CorruptedDatabase,
                severity: IssueSeverity::Error,
                target_path: rel_db,
                message: err.to_string(),
                manual_hint: hint,
            });
            return DiscoveredProject {
                slug: slug.to_string(),
                name: project_config.name,
                root_dir: project_dir.to_path_buf(),
                health: ProjectHealth::Error,
                issues,
                handle: None,
            };
        }
    };

    // 5. Discover subprojects and sync subprojects table
    let discovered_subs = match walk_subprojects(project_dir) {
        Ok(s) => s,
        Err(err) => {
            issues.push(HealthIssue {
                code: HealthIssueCode::CorruptedDatabase,
                severity: IssueSeverity::Error,
                target_path: slug.to_string(),
                message: err.to_string(),
                manual_hint: "Check directory permissions on disk and click Rescan.".to_string(),
            });
            return DiscoveredProject {
                slug: slug.to_string(),
                name: project_config.name,
                root_dir: project_dir.to_path_buf(),
                health: ProjectHealth::Error,
                issues,
                handle: None,
            };
        }
    };

    if let Err(err) = sync_subprojects_table(&mut conn, &discovered_subs, &project_config) {
        issues.push(HealthIssue {
            code: HealthIssueCode::CorruptedDatabase,
            severity: IssueSeverity::Error,
            target_path: rel_db,
            message: format!("Failed to sync subprojects table: {err}"),
            manual_hint: format!(
                "Inspect or remove '{slug}/knowledge.db' and click Rescan to rebuild from disk."
            ),
        });
        return DiscoveredProject {
            slug: slug.to_string(),
            name: project_config.name,
            root_dir: project_dir.to_path_buf(),
            health: ProjectHealth::Error,
            issues,
            handle: None,
        };
    }

    let discovered_set: BTreeSet<&str> = discovered_subs.iter().map(RelPath::as_str).collect();
    for cfg_path in project_config.subprojects.keys() {
        if !discovered_set.contains(cfg_path.as_str()) {
            issues.push(HealthIssue {
                code: HealthIssueCode::MissingSubprojectPath,
                severity: IssueSeverity::Warning,
                target_path: format!("{slug}/{cfg_path}"),
                message: format!(
                    "Subproject '{cfg_path}' is configured in config.yaml but its directory does not exist on disk."
                ),
                manual_hint: format!(
                    "Create the directory '{slug}/{cfg_path}' or remove its entry from '{slug}/config.yaml', then click Rescan."
                ),
            });
        }
    }

    // 6. Reconcile working-tree .md files into documents table
    if let Err(err) = reconcile_documents(project_dir, &mut conn) {
        issues.push(HealthIssue {
            code: HealthIssueCode::CorruptedDatabase,
            severity: IssueSeverity::Error,
            target_path: rel_db,
            message: format!("Failed to reconcile documents: {err}"),
            manual_hint: format!(
                "Inspect or remove '{slug}/knowledge.db' and click Rescan to rebuild from disk."
            ),
        });
        return DiscoveredProject {
            slug: slug.to_string(),
            name: project_config.name,
            root_dir: project_dir.to_path_buf(),
            health: ProjectHealth::Error,
            issues,
            handle: None,
        };
    }

    let health = if issues.iter().any(|i| i.severity == IssueSeverity::Error) {
        ProjectHealth::Error
    } else if !issues.is_empty() {
        ProjectHealth::Warning
    } else {
        ProjectHealth::Healthy
    };

    let name = project_config.name.clone();
    let handle = Arc::new(ProjectHandle {
        slug: slug.to_string(),
        root_dir: project_dir.to_path_buf(),
        config: project_config,
        conn: Mutex::new(conn),
        write_lock: Mutex::new(()),
    });

    DiscoveredProject {
        slug: slug.to_string(),
        name,
        root_dir: project_dir.to_path_buf(),
        health,
        issues,
        handle: Some(handle),
    }
}

pub fn discover_all(
    data_dir: &Path,
    root_config: &RootConfig,
) -> Result<BTreeMap<String, DiscoveredProject>> {
    let entries = std::fs::read_dir(data_dir)
        .map_err(|e| EngineError::io_path(data_dir.display().to_string(), e))?;

    let mut projects = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|e| EngineError::io_path(data_dir.display().to_string(), e))?;
        let name_os = entry.file_name();
        let Some(slug) = name_os.to_str() else {
            continue;
        };
        if slug.starts_with('.') {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }

        let project_dir = entry.path();
        let discovered = discover_project(root_config, &project_dir, slug);
        projects.insert(slug.to_string(), discovered);
    }

    Ok(projects)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    struct Project {
        dir: TempDir,
        document_id: String,
    }

    impl Project {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join(PROJECT_CONFIG_FILE), "name: P\n").unwrap();
            fs::write(dir.path().join("a.md"), "x").unwrap();
            let mut project = Self {
                dir,
                document_id: String::new(),
            };
            assert_eq!(project.discover().health, ProjectHealth::Healthy);
            project.document_id = project.stored_id();
            project
        }

        fn discover(&self) -> DiscoveredProject {
            discover_project(&RootConfig::default(), self.dir.path(), "p")
        }

        fn db_path(&self) -> PathBuf {
            self.dir.path().join(PROJECT_DB_FILE)
        }

        fn db(&self) -> Connection {
            Connection::open(self.db_path()).unwrap()
        }

        /// SQLite gives the `-wal` and `-shm` files the mode of the database, so all of them change.
        #[cfg(unix)]
        fn set_db_mode(&self, mode: u32) {
            use std::os::unix::fs::PermissionsExt;

            for suffix in ["", "-wal", "-shm"] {
                let path = self.dir.path().join(format!("{PROJECT_DB_FILE}{suffix}"));
                if path.exists() {
                    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
                }
            }
        }

        fn stored_id(&self) -> String {
            self.db()
                .query_row("SELECT id FROM documents", [], |row| row.get(0))
                .unwrap()
        }

        fn issue_code(&self) -> HealthIssueCode {
            let project = self.discover();
            assert_eq!(project.health, ProjectHealth::Error);
            assert_eq!(project.issues.len(), 1);
            assert_eq!(project.issues[0].target_path, "p/knowledge.db");
            project.issues[0].code
        }

        fn assert_loads_with_the_same_data(&self) {
            assert_eq!(self.discover().health, ProjectHealth::Healthy);
            assert_eq!(self.stored_id(), self.document_id);
        }
    }

    #[test]
    fn damaged_databases_are_reported_as_corrupted() {
        let garbage = Project::new();
        fs::write(garbage.db_path(), "garbage ".repeat(500)).unwrap();
        assert_eq!(garbage.issue_code(), HealthIssueCode::CorruptedDatabase);

        let no_table = Project::new();
        no_table.db().execute_batch("DROP TABLE documents").unwrap();
        assert_eq!(no_table.issue_code(), HealthIssueCode::CorruptedDatabase);
    }

    // EXPECTED FAILURE (phase 2 spec 2.1): a write lock is reported as corruption.
    // Ask the user before you change the code, the spec or this test.
    #[test]
    fn a_database_with_a_write_lock_is_not_corrupted() {
        let project = Project::new();
        let other = project.db();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let code = project.issue_code();
        drop(other);
        project.assert_loads_with_the_same_data();
        assert_ne!(code, HealthIssueCode::CorruptedDatabase);
    }

    // EXPECTED FAILURE (phase 2 spec 2.1): an exclusive lock is reported as corruption.
    // Ask the user before you change the code, the spec or this test.
    #[test]
    fn a_database_with_an_exclusive_lock_is_not_corrupted() {
        let project = Project::new();
        let other = project.db();
        other
            .execute_batch("PRAGMA locking_mode = EXCLUSIVE; UPDATE documents SET title = title;")
            .unwrap();
        let code = project.issue_code();
        drop(other);
        project.assert_loads_with_the_same_data();
        assert_ne!(code, HealthIssueCode::CorruptedDatabase);
    }

    // EXPECTED FAILURE (phase 2 spec 2.1): a permission error is reported as corruption,
    // which phase 1 spec 4.1 still asks for.
    // Ask the user before you change the code, the spec or this test.
    #[cfg(unix)]
    #[test]
    fn a_database_without_permission_is_not_corrupted() {
        let project = Project::new();
        project.set_db_mode(0o000);
        let code = project.issue_code();
        project.set_db_mode(0o644);
        project.assert_loads_with_the_same_data();
        assert_ne!(code, HealthIssueCode::CorruptedDatabase);
    }

    // EXPECTED FAILURE (phase 2 spec 2.1): a newer version is reported as corruption,
    // which phase 1 spec 4.1 still asks for.
    // Ask the user before you change the code, the spec or this test.
    #[test]
    fn a_database_from_a_newer_version_is_not_corrupted() {
        let project = Project::new();
        let set_version = |version: &str| {
            project
                .db()
                .execute(
                    "UPDATE project_parameters SET value = ?1 WHERE key = 'schema_version'",
                    [version],
                )
                .unwrap();
        };
        set_version("3");
        let code = project.issue_code();
        set_version("2");
        project.assert_loads_with_the_same_data();
        assert_ne!(code, HealthIssueCode::CorruptedDatabase);
    }

    // EXPECTED FAILURE (not in the phase 2 spec yet): the project looks healthy, but every save fails.
    // Ask the user before you change the code, the spec or this test.
    #[cfg(unix)]
    #[test]
    fn a_read_only_database_is_reported() {
        let project = Project::new();
        project.set_db_mode(0o444);
        let health = project.discover().health;
        project.set_db_mode(0o644);
        project.assert_loads_with_the_same_data();
        assert_ne!(health, ProjectHealth::Healthy);
    }

    // EXPECTED FAILURE (phase 2 spec 2.1): a read-only file is reported as corruption when a scan
    // has something to write.
    // Ask the user before you change the code, the spec or this test.
    #[cfg(unix)]
    #[test]
    fn a_read_only_database_with_pending_changes_is_not_corrupted() {
        let project = Project::new();
        let added = project.dir.path().join("b.md");
        fs::write(&added, "y").unwrap();
        project.set_db_mode(0o444);
        let code = project.issue_code();
        project.set_db_mode(0o644);
        fs::remove_file(added).unwrap();
        project.assert_loads_with_the_same_data();
        assert_ne!(code, HealthIssueCode::CorruptedDatabase);
    }
}
