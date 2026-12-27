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
    db::{classify_db_error, open_project_db, utc_now_rfc3339},
    discovery::{
        health::{
            HealthIssue, HealthIssueCode, IssueSeverity, ProjectHealth, RecoveryAction,
            SubprojectInfo,
        },
        reconcile::reconcile_with,
    },
    error::{EngineError, Result},
    history::CommitInfo,
    path::{
        PROJECT_CONFIG_FILE, PROJECT_DB_FILE, RESERVED_ASSETS_DIR, RelPath, fs_rel_to_string,
        is_unreadable,
    },
};

pub struct ProjectHandle {
    pub slug: String,
    pub root_dir: PathBuf,
    pub config: ProjectConfig,
    pub conn: Mutex<Connection>,
    /// Shared with the handle that replaces this one after a scan, so both block each other.
    pub write_lock: Arc<Mutex<()>>,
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
pub fn walk_subprojects(project_root: &Path) -> Vec<RelPath> {
    let mut out = Vec::new();
    walk_subprojects_inner(project_root, project_root, true, &mut out);
    out.sort();
    out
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
        let name = config.subproject_name(rel);

        let id = match existing.get(rel_path) {
            Some((id, old_parent, old_name)) => {
                if old_parent != &parent_id || old_name != name {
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

const UNAVAILABLE_HINT: &str =
    "The database may be healthy, so do not remove it. Fix the cause, then click Rescan.";

fn database_issue(slug: &str, db_path: &Path, err: EngineError) -> HealthIssue {
    let (code, message) = match &err {
        EngineError::UnsupportedSchemaVersion { .. } => (
            HealthIssueCode::DatabaseUnavailable,
            format!("{}: {err}", db_path.display()),
        ),
        EngineError::DatabaseUnavailable(_) => {
            (HealthIssueCode::DatabaseUnavailable, err.to_string())
        }
        _ => (HealthIssueCode::CorruptedDatabase, err.to_string()),
    };
    let unavailable = code == HealthIssueCode::DatabaseUnavailable;
    HealthIssue {
        code,
        severity: IssueSeverity::Error,
        target_path: format!("{slug}/{PROJECT_DB_FILE}"),
        message,
        hint: unavailable.then(|| UNAVAILABLE_HINT.to_string()),
        actions: if unavailable {
            Vec::new()
        } else {
            vec![RecoveryAction::RebuildProjectDb]
        },
    }
}

/// Why the scan did not find a configured subproject.
pub enum PathCheck {
    /// These parts of the path do not exist, outermost first. Empty if every part is a folder.
    Missing(Vec<RelPath>),
    /// Something at `part` of the path stops a folder from being there.
    InTheWay { part: RelPath, reason: String },
}

/// Compares names with what `read_dir` returns, because a case-insensitive filesystem also finds a
/// name in a different letter case.
pub fn check_subproject_path(project_root: &Path, rel: &RelPath) -> PathCheck {
    let parts = rel.self_and_ancestors();
    let mut dir = project_root.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        let name = part.file_name();
        let in_the_way = |reason: String| PathCheck::InTheWay {
            part: part.clone(),
            reason,
        };
        let entries = std::fs::read_dir(&dir)
            .and_then(|entries| entries.collect::<std::io::Result<Vec<_>>>());
        let entries = match entries {
            Ok(entries) => entries,
            Err(err) => {
                return in_the_way(format!("the folder that holds it cannot be read: {err}"));
            }
        };
        let path = dir.join(name);
        match entries.iter().find(|entry| entry.file_name() == name) {
            Some(entry) => match entry.file_type() {
                Ok(kind) if kind.is_dir() => dir = path,
                Ok(kind) if kind.is_file() => {
                    return in_the_way(format!("'{part}' is a file, not a folder"));
                }
                _ => return in_the_way(format!("'{part}' is not a folder")),
            },
            None if std::fs::symlink_metadata(&path).is_ok() => {
                return in_the_way(format!("'{part}' exists with a different letter case"));
            }
            None => return PathCheck::Missing(parts[index..].to_vec()),
        }
    }
    PathCheck::Missing(Vec::new())
}

fn missing_subproject_issue(project_root: &Path, slug: &str, cfg_path: &str) -> HealthIssue {
    let relative_path = cfg_path.to_string();
    let restore = RecoveryAction::RestoreSubproject {
        relative_path: relative_path.clone(),
    };
    let remove = RecoveryAction::RemoveSubproject { relative_path };
    let check = RelPath::parse(cfg_path).map(|rel| check_subproject_path(project_root, &rel));
    let (reason, actions) = match check {
        Ok(PathCheck::InTheWay { reason, .. }) => (reason, vec![remove]),
        _ => (
            "its directory does not exist on disk".to_string(),
            vec![restore, remove],
        ),
    };
    HealthIssue {
        code: HealthIssueCode::MissingSubprojectPath,
        severity: IssueSeverity::Warning,
        target_path: format!("{slug}/{cfg_path}"),
        message: format!("Subproject '{cfg_path}' is configured in config.yaml, but {reason}."),
        hint: None,
        actions,
    }
}

pub fn discover_project(
    root_config: &RootConfig,
    project_dir: &Path,
    slug: &str,
) -> DiscoveredProject {
    discover_with(root_config, project_dir, slug, &CommitInfo::external())
}

/// Like [`discover_project`]. `info` describes the commit of the changes that the scan finds.
pub fn discover_with(
    root_config: &RootConfig,
    project_dir: &Path,
    slug: &str,
    info: &CommitInfo,
) -> DiscoveredProject {
    let config_path = project_dir.join(PROJECT_CONFIG_FILE);
    let rel_config = format!("{slug}/{PROJECT_CONFIG_FILE}");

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
                hint: None,
                actions: vec![RecoveryAction::InitProjectConfig],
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
                    hint: None,
                    actions: Vec::new(),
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
            hint: None,
            actions: Vec::new(),
        });
    }

    // 4. Open SQLite DB, quick_check, and migrate
    let db_path = project_dir.join(PROJECT_DB_FILE);
    let locked = |name: String, mut issues: Vec<HealthIssue>, err: EngineError| {
        issues.push(database_issue(
            slug,
            &db_path,
            classify_db_error(&db_path, err),
        ));
        DiscoveredProject {
            slug: slug.to_string(),
            name,
            root_dir: project_dir.to_path_buf(),
            health: ProjectHealth::Error,
            issues,
            handle: None,
        }
    };
    let mut conn = match open_project_db(project_dir) {
        Ok(c) => c,
        Err(err) => return locked(project_config.name, issues, err),
    };

    // 5. Discover subprojects and sync subprojects table
    let mut discovered_subs = walk_subprojects(project_dir);
    // A folder that cannot be read is not deleted, and neither are the folders inside it.
    match list_subprojects_from_db(&conn) {
        Ok(known) => {
            for sub in known {
                if let Ok(rel) = RelPath::parse(&sub.relative_path)
                    && !discovered_subs.contains(&rel)
                    && is_unreadable(project_dir, &sub.relative_path)
                {
                    discovered_subs.push(rel);
                }
            }
            discovered_subs.sort();
        }
        Err(err) => return locked(project_config.name, issues, err),
    }
    if let Err(err) = sync_subprojects_table(&mut conn, &discovered_subs, &project_config) {
        return locked(project_config.name, issues, err);
    }

    let discovered_set: BTreeSet<&str> = discovered_subs.iter().map(RelPath::as_str).collect();
    for cfg_path in project_config.subprojects.keys() {
        if !discovered_set.contains(cfg_path.as_str()) {
            issues.push(missing_subproject_issue(project_dir, slug, cfg_path));
        }
    }

    // 6. Reconcile working-tree .md files into documents table
    if let Err(err) = reconcile_with(project_dir, &mut conn, info) {
        return locked(project_config.name, issues, err);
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
        write_lock: Arc::new(Mutex::new(())),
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

/// Hidden folders, such as `.trash`, are not projects.
pub fn is_project_dir_name(name: &str) -> bool {
    !name.starts_with('.')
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
        if !is_project_dir_name(slug) {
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
        set_version("99");
        let code = project.issue_code();
        set_version(&crate::db::CURRENT_SCHEMA_VERSION.to_string());
        project.assert_loads_with_the_same_data();
        assert_ne!(code, HealthIssueCode::CorruptedDatabase);
    }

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

    fn issue_with(config: &str) -> (TempDir, HealthIssue) {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(PROJECT_CONFIG_FILE), config).unwrap();
        fs::write(dir.path().join("file"), "x").unwrap();
        fs::create_dir(dir.path().join("folder")).unwrap();
        let mut project = discover_project(&RootConfig::default(), dir.path(), "p");
        assert_eq!(project.health, ProjectHealth::Warning);
        assert_eq!(project.issues.len(), 1);
        (dir, project.issues.remove(0))
    }

    #[test]
    fn only_unavailable_databases_have_a_hint_and_no_action() {
        let corrupted = Project::new();
        fs::write(corrupted.db_path(), "garbage ".repeat(500)).unwrap();
        let issue = corrupted.discover().issues.remove(0);
        assert_eq!(issue.actions, [RecoveryAction::RebuildProjectDb]);
        assert_eq!(issue.hint, None);

        let newer = Project::new();
        newer
            .db()
            .execute_batch("UPDATE project_parameters SET value = '99'")
            .unwrap();
        let issue = newer.discover().issues.remove(0);
        assert_eq!(issue.code, HealthIssueCode::DatabaseUnavailable);
        assert!(issue.actions.is_empty());
        assert_eq!(issue.hint.as_deref(), Some(UNAVAILABLE_HINT));
        assert!(issue.message.contains("version 99"), "{}", issue.message);
    }

    #[test]
    fn config_problems_offer_a_repair_only_if_the_file_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let discover = || discover_project(&RootConfig::default(), dir.path(), "p");
        let issue = discover().issues.remove(0);
        assert_eq!(issue.actions, [RecoveryAction::InitProjectConfig]);
        assert_eq!(issue.hint, None);

        fs::write(dir.path().join(PROJECT_CONFIG_FILE), "name: [").unwrap();
        let issue = discover().issues.remove(0);
        assert_eq!(issue.code, HealthIssueCode::InvalidProjectConfig);
        assert!(issue.actions.is_empty() && issue.hint.is_none());
    }

    #[test]
    fn a_missing_subproject_names_what_is_in_the_way() {
        let restore = |path: &str| RecoveryAction::RestoreSubproject {
            relative_path: path.to_string(),
        };
        let remove = |path: &str| RecoveryAction::RemoveSubproject {
            relative_path: path.to_string(),
        };
        for (path, reason, can_restore) in [
            ("gone", "its directory does not exist on disk", true),
            ("folder/gone", "its directory does not exist on disk", true),
            ("file", "'file' is a file, not a folder", false),
            ("file/deep", "'file' is a file, not a folder", false),
        ] {
            let (_dir, issue) =
                issue_with(&format!("name: P\nsubprojects:\n  {path}:\n    name: N\n"));
            assert_eq!(issue.code, HealthIssueCode::MissingSubprojectPath);
            assert_eq!(issue.target_path, format!("p/{path}"));
            assert_eq!(
                issue.message,
                format!("Subproject '{path}' is configured in config.yaml, but {reason}.")
            );
            let mut actions = vec![remove(path)];
            if can_restore {
                actions.insert(0, restore(path));
            }
            assert_eq!(issue.actions, actions, "{path}");
        }
    }

    #[test]
    fn the_path_check_returns_the_missing_parts_outermost_first() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("a")).unwrap();
        let missing =
            |path: &str| match check_subproject_path(dir.path(), &RelPath::parse(path).unwrap()) {
                PathCheck::Missing(parts) => parts.into_iter().map(RelPath::into_string).collect(),
                PathCheck::InTheWay { reason, .. } => vec![reason],
            };
        assert_eq!(missing("a/b/c"), ["a/b", "a/b/c"]);
        assert!(missing("a").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_in_the_way_and_its_target_is_not_named() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        for (name, target) in [("link", outside.path()), ("dangling", Path::new("/nope"))] {
            std::os::unix::fs::symlink(target, dir.path().join(name)).unwrap();
            let rel = RelPath::parse(&format!("{name}/deep")).unwrap();
            let PathCheck::InTheWay { part, reason } = check_subproject_path(dir.path(), &rel)
            else {
                panic!("{name} is not in the way");
            };
            assert_eq!(part.as_str(), name);
            assert_eq!(reason, format!("'{name}' is not a folder"));
        }
    }
}
