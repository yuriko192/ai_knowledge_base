use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, PoisonError, Weak},
    time::Duration,
};

use rusqlite::{Connection, params};
use serde::Serialize;
use tokio::{
    sync::{Mutex, OwnedMutexGuard, RwLock},
    time::Instant,
};

use uuid::Uuid;

use crate::{
    attachment::{
        self,
        links::{self, linked_assets},
    },
    auth::Auth,
    config::{
        ProjectConfig, RootConfig, SubprojectConfig, load_or_create_root_config,
        load_project_config, load_root_config, save_project_config,
    },
    db::{
        ensure_project_id, forget_missing_projects, forget_project, loaded_db_error,
        open_global_db, utc_now_rfc3339,
    },
    discovery::{
        Backup, DiscoveredProject, DiscoveredProjectSummary, HealthIssue, PathCheck, ProjectHandle,
        ProjectHealth, RecoveryAction, SubprojectInfo, check_subproject_path, copy_history,
        create_database, discover_all, discover_project, discover_with, init_project_config,
        is_project_dir_name, list_subprojects_from_db, read_old_rows, reconnect_drafts,
        remove_created_folders, remove_subproject, restore_subproject,
        save_existing_project_config, sync_subprojects_table, walk_subprojects,
    },
    document::{
        DocumentRecord, DocumentWithContent, DocumentWriteResult,
        changes::{self, AssetWrite, Change, Extra},
        create_document as doc_create, delete_document as doc_delete,
        edit::{self, Edit},
        list_documents as doc_list, move_document as doc_move, normalize_newlines,
        read_document as doc_read, rename_document as doc_rename, resolve_document_row,
        sync_document, update_document as doc_update,
    },
    draft::{self, session::Sessions},
    error::{EngineError, Result, StaleReason},
    history::{self, CommitInfo},
    ordering::{
        load_order, ordered_children, read_index_file, with_documents_moved, with_folder_order,
        with_project_order, without_folder, write_index_file,
    },
    path::{PROJECT_DB_FILE, RelPath, ensure_within_root, validate_project_slug},
    trash::move_to_trash,
};

mod agent;
mod drafts;
mod folder_move;
mod history_ops;
mod live;
mod search;
mod settings;

pub use agent::{BatchChange, BatchError, BatchResult, Committed};
pub use drafts::{DraftView, SaveRequest, SavedDraft};
pub use history_ops::{CommitDetail, FileChange, LogEntry, RevertDraft, RevertFile, RevertPreview};
pub use live::ScanOutcome;
pub use search::{
    DisconnectedOllama, GrepMatch, GrepRequest, GrepResponse, IndexStatus, ModelMismatch,
    SearchBanners, SearchMode, SearchRequest, SearchResponse, SearchResult, SemanticInfo,
    SemanticState,
};
pub use settings::{Credentials, ProfileView};

/// How long a rebuild or delete waits for running requests to close the old database.
const HANDLE_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize)]
pub struct RecoveryOutcome {
    pub changed: bool,
    /// Relative to the data directory; set only by a rebuild.
    pub backup_path: Option<String>,
    pub project: DiscoveredProjectSummary,
}

/// By project and document ID, or path for a new document.
type FileLocks = HashMap<(String, String), Arc<Mutex<()>>>;

pub struct KnowledgeEngine {
    data_dir: PathBuf,
    global_db: Mutex<Connection>,
    root_config: RwLock<RootConfig>,
    projects: RwLock<BTreeMap<String, DiscoveredProject>>,
    slug_to_id: RwLock<BTreeMap<String, String>>,
    id_to_slug: RwLock<BTreeMap<String, String>>,
    /// Only one repair, delete or full rescan runs at a time. Always taken before a `write_lock`.
    recovery_lock: Mutex<()>,
    /// Every handle that was registered, to see when the old database connections are closed.
    handles: std::sync::Mutex<Vec<(String, Weak<ProjectHandle>)>>,
    /// Stops two changes of one document at the same moment. Held here and not by the project
    /// handle, which every scan replaces.
    file_locks: std::sync::Mutex<FileLocks>,
    pub(crate) sessions: Sessions,
    live: live::Live,
    search: search::SearchState,
    auth: Auth,
    /// Where the server listens, for messages that name a page.
    address: OnceLock<String>,
    /// Kept from the start, because a change of it needs a restart.
    mcp_path: String,
}

fn sync_project_registry(
    global_conn: &Connection,
    data_dir: &Path,
    projects: &BTreeMap<String, DiscoveredProject>,
) -> Result<(BTreeMap<String, String>, BTreeMap<String, String>)> {
    let mut slug_to_id = BTreeMap::new();
    let mut id_to_slug = BTreeMap::new();
    for p in projects.values() {
        let id = ensure_project_id(global_conn, data_dir, &p.slug, &p.name)?;
        slug_to_id.insert(p.slug.clone(), id.clone());
        id_to_slug.insert(id, p.slug.clone());
    }
    // After the loop, so that a renamed folder has taken over its row.
    forget_missing_projects(global_conn, |slug| projects.contains_key(slug))?;
    Ok((slug_to_id, id_to_slug))
}

impl KnowledgeEngine {
    pub fn open(data_dir: PathBuf) -> Result<(Self, bool)> {
        let abs_dir = if data_dir.is_absolute() {
            data_dir
        } else {
            std::env::current_dir()?.join(data_dir)
        };
        let (root_config, is_new) = load_or_create_root_config(&abs_dir)?;
        let abs_dir = abs_dir.canonicalize().unwrap_or(abs_dir);
        let global_conn = open_global_db(&abs_dir)?;
        let projects = discover_all(&abs_dir, &root_config)?;
        let (slug_to_id, id_to_slug) = sync_project_registry(&global_conn, &abs_dir, &projects)?;
        let handles = projects
            .values()
            .filter_map(|p| p.handle.as_ref())
            .map(|h| (h.slug.clone(), Arc::downgrade(h)))
            .collect();

        Ok((
            Self {
                data_dir: abs_dir,
                global_db: Mutex::new(global_conn),
                auth: Auth::new(root_config.auth.clone()),
                address: OnceLock::new(),
                mcp_path: root_config.server.mcp_path.clone(),
                root_config: RwLock::new(root_config),
                projects: RwLock::new(projects),
                slug_to_id: RwLock::new(slug_to_id),
                id_to_slug: RwLock::new(id_to_slug),
                recovery_lock: Mutex::new(()),
                handles: std::sync::Mutex::new(handles),
                file_locks: std::sync::Mutex::new(HashMap::new()),
                sessions: Sessions::default(),
                live: live::Live::default(),
                search: search::SearchState::default(),
            },
            is_new,
        ))
    }

    pub async fn resolve_project_slug(&self, project_id: &str) -> Result<String> {
        let id_to_slug = self.id_to_slug.read().await;
        id_to_slug
            .get(project_id)
            .cloned()
            .ok_or_else(|| EngineError::ProjectNotFound(project_id.to_string()))
    }

    /// Fails at once if the same document is being changed. Keys are taken in sorted order.
    fn lock_files(&self, slug: &str, keys: &[&str]) -> Result<Vec<OwnedMutexGuard<()>>> {
        let mut keys: Vec<&str> = keys.to_vec();
        keys.sort_unstable();
        keys.dedup();
        let mut locks = self
            .file_locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // A lock that nothing holds can be forgotten.
        locks.retain(|_, lock| Arc::strong_count(lock) > 1 || lock.try_lock().is_err());
        keys.into_iter()
            .map(|key| {
                let lock = locks
                    .entry((slug.to_string(), key.to_string()))
                    .or_default();
                Arc::clone(lock)
                    .try_lock_owned()
                    .map_err(|_| EngineError::WriteInProgress)
            })
            .collect()
    }

    /// The hash of `HEAD`, or an empty string before the first commit.
    pub async fn head(&self, slug: &str) -> Result<String> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| Ok(history::head(conn)?.unwrap_or_default())).await
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn auth(&self) -> &Auth {
        &self.auth
    }

    pub async fn root_config(&self) -> RootConfig {
        self.root_config.read().await.clone()
    }

    /// Where the Jira issues of a project are, from its Confluence profile.
    pub async fn jira_site(&self, slug: &str) -> Option<String> {
        let handle = self.get_project_handle(slug).await.ok()?;
        let profile = handle.config.default_confluence_profile.as_ref()?;
        let config = self.root_config.read().await;
        let url = &config.confluence.profiles.get(profile)?.base_url;
        let url = url.trim().trim_end_matches('/');
        let url = url.strip_suffix("/wiki").unwrap_or(url);
        (url.starts_with("http://") || url.starts_with("https://")).then(|| url.to_string())
    }

    pub async fn confluence_profile_names(&self) -> Vec<String> {
        self.root_config
            .read()
            .await
            .confluence
            .profiles
            .keys()
            .cloned()
            .collect()
    }

    /// Replaces a project after a scan. The write lock moves to the new handle, because a change
    /// that started with an old one may still be running.
    fn register(
        &self,
        projects: &mut BTreeMap<String, DiscoveredProject>,
        mut refreshed: DiscoveredProject,
    ) {
        let mut handles = self.handles.lock().unwrap_or_else(PoisonError::into_inner);
        handles.retain(|(_, handle)| handle.strong_count() > 0);
        let old_lock = projects
            .get(&refreshed.slug)
            .and_then(|p| p.handle.clone())
            .or_else(|| {
                handles
                    .iter()
                    .rev()
                    .filter(|(slug, _)| *slug == refreshed.slug)
                    .find_map(|(_, handle)| handle.upgrade())
            })
            .map(|h| Arc::clone(&h.write_lock));
        // `get_mut` needs a handle without weak references, so it is tracked afterwards.
        if let Some(lock) = old_lock
            && let Some(new) = refreshed.handle.as_mut().and_then(Arc::get_mut)
        {
            new.write_lock = lock;
        }
        if let Some(new) = &refreshed.handle {
            handles.push((refreshed.slug.clone(), Arc::downgrade(new)));
        }
        projects.insert(refreshed.slug.clone(), refreshed);
    }

    pub async fn refresh_all(&self) -> Result<Vec<DiscoveredProjectSummary>> {
        let _recovery_guard = self.recovery_lock.lock().await;
        let new_root_cfg = load_root_config(&self.data_dir)?;
        let new_projects = discover_all(&self.data_dir, &new_root_cfg)?;
        let (new_slug_to_id, new_id_to_slug) = {
            let global_conn = self.global_db.lock().await;
            sync_project_registry(&global_conn, &self.data_dir, &new_projects)?
        };
        self.take_root_config(new_root_cfg).await;
        let gone: Vec<String> = {
            let mut projects = self.projects.write().await;
            let gone = projects
                .keys()
                .filter(|slug| !new_projects.contains_key(*slug))
                .cloned()
                .collect();
            projects.retain(|slug, _| new_projects.contains_key(slug));
            for refreshed in new_projects.into_values() {
                self.register(&mut projects, refreshed);
            }
            gone
        };
        {
            *self.slug_to_id.write().await = new_slug_to_id;
            *self.id_to_slug.write().await = new_id_to_slug;
        }
        self.set_config_problem(None);
        for slug in gone {
            self.sessions.drop_project(&slug);
            self.publish(&slug).await;
        }
        let summaries = self.list_project_summaries().await;
        for project in &summaries {
            self.changed(&project.slug).await;
        }
        Ok(summaries)
    }

    pub async fn list_project_summaries(&self) -> Vec<DiscoveredProjectSummary> {
        let snapshot: Vec<ProjectSnapshot> = {
            let guard = self.projects.read().await;
            let slug_to_id = self.slug_to_id.read().await;
            guard
                .values()
                .map(|p| snapshot_project(p, &slug_to_id))
                .collect()
        };

        let mut out = Vec::with_capacity(snapshot.len());
        for (id, slug, name, health, issues, handle) in snapshot {
            let (document_count, subprojects, order) = match handle {
                Some(h) => match read_contents(&h).await {
                    Ok(contents) => contents,
                    // The other projects stay usable.
                    Err(err) => {
                        tracing::warn!(project = %slug, error = %err, "could not read a project");
                        (0, Vec::new(), Vec::new())
                    }
                },
                None => (0, Vec::new(), Vec::new()),
            };
            out.push(DiscoveredProjectSummary {
                id,
                slug,
                name,
                health,
                document_count,
                subprojects,
                order,
                issues,
            });
        }
        let order = load_order(&self.data_dir);
        // The sort is stable, so unlisted projects stay sorted by folder name.
        out.sort_by_cached_key(|p| {
            order
                .iter()
                .position(|s| *s == p.slug)
                .unwrap_or(usize::MAX)
        });
        out
    }

    /// Saves the order of the projects and returns their IDs in that order. Like
    /// `reorder_entries`, it tolerates a page that is older than the data directory.
    pub async fn reorder_projects(&self, ids: &[String]) -> Result<Vec<String>> {
        let _recovery_guard = self.recovery_lock.lock().await;
        let mut projects = self.list_project_summaries().await;
        projects
            .sort_by_cached_key(|p| ids.iter().position(|id| *id == p.id).unwrap_or(usize::MAX));
        let current = read_index_file(&self.data_dir)?;
        let updated = with_project_order(&current, projects.iter().map(|p| p.slug.as_str()));
        if updated != current {
            write_index_file(&self.data_dir, &updated)?;
            self.live.bump();
        }
        Ok(projects.into_iter().map(|p| p.id).collect())
    }

    pub async fn get_project_summary(&self, slug: &str) -> Result<DiscoveredProjectSummary> {
        let (id, name, health, issues, handle) = {
            let guard = self.projects.read().await;
            let slug_to_id = self.slug_to_id.read().await;
            let p = guard
                .get(slug)
                .ok_or_else(|| EngineError::ProjectNotFound(slug.to_string()))?;
            let id = slug_to_id
                .get(slug)
                .cloned()
                .unwrap_or_else(|| slug.to_string());
            (
                id,
                p.name.clone(),
                p.health,
                p.issues.clone(),
                p.handle.clone(),
            )
        };

        let (document_count, subprojects, order) = match handle {
            Some(h) => read_contents(&h).await?,
            None => (0, Vec::new(), Vec::new()),
        };

        Ok(DiscoveredProjectSummary {
            id,
            slug: slug.to_string(),
            name,
            health,
            document_count,
            subprojects,
            order,
            issues,
        })
    }

    pub async fn get_project_handle(&self, slug: &str) -> Result<Arc<ProjectHandle>> {
        let guard = self.projects.read().await;
        let project = guard
            .get(slug)
            .ok_or_else(|| EngineError::ProjectNotFound(slug.to_string()))?;
        match &project.handle {
            Some(h) => Ok(Arc::clone(h)),
            None => {
                let reason = project
                    .issues
                    .first()
                    .map(|i| i.message.clone())
                    .unwrap_or_else(|| "project failed discovery".to_string());
                Err(EngineError::ProjectUnhealthy {
                    slug: slug.to_string(),
                    reason,
                })
            }
        }
    }

    /// Takes the write lock and returns the handle that is current once the lock is held, because
    /// the change that held it before may have replaced the handle.
    async fn lock_project(&self, slug: &str) -> Result<(Arc<ProjectHandle>, OwnedMutexGuard<()>)> {
        let mut handle = self.get_project_handle(slug).await?;
        loop {
            let guard = Arc::clone(&handle.write_lock).lock_owned().await;
            let current = self.get_project_handle(slug).await?;
            if Arc::ptr_eq(&handle.write_lock, &current.write_lock) {
                return Ok((current, guard));
            }
            handle = current;
        }
    }

    /// Every scan of a single project goes through here. A folder that was deleted is removed from
    /// the registry, so that a repair cannot offer to create it again.
    async fn scan_project(&self, slug: &str) -> Result<DiscoveredProject> {
        self.scan_as(slug, &CommitInfo::external()).await
    }

    async fn scan_as(&self, slug: &str, info: &CommitInfo) -> Result<DiscoveredProject> {
        let project_dir = self.data_dir.join(slug);
        let is_dir = std::fs::symlink_metadata(&project_dir).is_ok_and(|meta| meta.is_dir());
        if !is_dir || !is_project_dir_name(slug) {
            self.unregister(slug).await;
            if let Err(err) = forget_project(&*self.global_db.lock().await, slug) {
                tracing::warn!(project = %slug, error = %err, "could not forget a missing project");
            }
            return Err(EngineError::ProjectNotFound(slug.to_string()));
        }
        let root_cfg = self.root_config.read().await.clone();
        Ok(discover_with(&root_cfg, &project_dir, slug, info))
    }

    /// Puts a scan result into the registry. The repair already happened, so a failure to store the
    /// name in `global.db` is only logged.
    async fn register_scan(&self, project: DiscoveredProject, known_id: Option<String>) {
        let slug = project.slug.clone();
        let id = {
            let global_conn = self.global_db.lock().await;
            match ensure_project_id(&global_conn, &self.data_dir, &slug, &project.name) {
                Ok(id) => Some(id),
                Err(err) => {
                    tracing::warn!(project = %slug, error = %err, "could not update global.db");
                    known_id
                }
            }
        };
        self.register(&mut *self.projects.write().await, project);
        if let Some(id) = id {
            self.slug_to_id
                .write()
                .await
                .insert(slug.clone(), id.clone());
            self.id_to_slug.write().await.insert(id, slug.clone());
        }
        self.publish(&slug).await;
    }

    async fn unregister(&self, slug: &str) {
        self.projects.write().await.remove(slug);
        if let Some(id) = self.slug_to_id.write().await.remove(slug) {
            let mut id_to_slug = self.id_to_slug.write().await;
            // A renamed folder that was scanned first has taken over the ID.
            if id_to_slug.get(&id).is_some_and(|owner| owner == slug) {
                id_to_slug.remove(&id);
            }
        }
        self.publish(slug).await;
    }

    async fn known_id(&self, slug: &str) -> Option<String> {
        self.slug_to_id.read().await.get(slug).cloned()
    }

    async fn rescan_project(&self, handle: &ProjectHandle) {
        self.rescan_as(handle, &CommitInfo::external()).await;
    }

    /// `info` describes the commit of the changes that the scan finds.
    async fn rescan_as(&self, handle: &ProjectHandle, info: &CommitInfo) {
        let known_id = self.known_id(&handle.slug).await;
        match self.scan_as(&handle.slug, info).await {
            Ok(refreshed) => self.register_scan(refreshed, known_id).await,
            Err(err) => tracing::warn!(error = %err, "could not rescan a project"),
        }
        self.changed(&handle.slug).await;
    }

    /// The caller must not hold a handle of this project.
    async fn wait_for_closed_handles(&self, slug: &str) -> Result<()> {
        let deadline = Instant::now() + HANDLE_WAIT;
        loop {
            let in_use = {
                let handles = self.handles.lock().unwrap_or_else(PoisonError::into_inner);
                handles
                    .iter()
                    .any(|(s, handle)| s == slug && handle.strong_count() > 0)
            };
            if !in_use {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(EngineError::DatabaseUnavailable(format!(
                    "the database of '{slug}' is still in use, so nothing was changed"
                )));
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Locks the project if it is loaded. A project in `Error` state has no write lock.
    async fn lock_if_loaded(&self, slug: &str) -> Result<Option<OwnedMutexGuard<()>>> {
        match self.lock_project(slug).await {
            Ok((_, guard)) => Ok(Some(guard)),
            Err(EngineError::ProjectUnhealthy { .. }) => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub async fn recover_project(
        &self,
        slug: &str,
        action: RecoveryAction,
    ) -> Result<RecoveryOutcome> {
        let _recovery_guard = self.recovery_lock.lock().await;
        let write_guard = self.lock_if_loaded(slug).await?;
        let known_id = self.known_id(slug).await;
        // The page may be old, and the user may have fixed the problem on disk.
        let scan = self.scan_project(slug).await?;

        if !scan.issues.iter().any(|i| i.actions.contains(&action)) {
            let failed = scan.has_errors().then(|| first_reason(&scan));
            let project_dir = scan.root_dir.clone();
            self.register_scan(scan, known_id).await;
            if let Some(reason) = failed {
                return Err(EngineError::ProjectUnhealthy {
                    slug: slug.to_string(),
                    reason,
                });
            }
            if let RecoveryAction::RestoreSubproject { relative_path } = &action
                && let Ok(rel) = RelPath::parse(relative_path)
                && load_project_config(&project_dir)
                    .is_ok_and(|c| c.subprojects.contains_key(relative_path))
                && let PathCheck::InTheWay { part, .. } = check_subproject_path(&project_dir, &rel)
            {
                return Err(EngineError::already_exists_in(&project_dir, part.as_str()));
            }
            return Ok(RecoveryOutcome {
                changed: false,
                backup_path: None,
                project: self.get_project_summary(slug).await?,
            });
        }

        let project_dir = scan.root_dir.clone();
        let mut backup_path = None;
        let mut created = Vec::new();
        let mut rebuilt = None;
        let result = match &action {
            RecoveryAction::InitProjectConfig => {
                drop(scan);
                init_project_config(&project_dir, slug, known_id.clone())
            }
            RecoveryAction::RebuildProjectDb => {
                // New requests now get `PROJECT_UNHEALTHY`. A save that waits for the lock gets it,
                // sees that, and closes its handle without writing.
                self.register_scan(scan, known_id.clone()).await;
                drop(write_guard);
                self.rebuild_database(slug, &project_dir)
                    .await
                    .map(|(project, path)| {
                        rebuilt = Some(project);
                        backup_path = Some(path);
                    })
            }
            RecoveryAction::RestoreSubproject { relative_path } => {
                drop(scan);
                restore_subproject(&project_dir, relative_path).map(|folders| created = folders)
            }
            RecoveryAction::RemoveSubproject { relative_path } => {
                drop(scan);
                remove_subproject(&project_dir, relative_path)
            }
        };

        // The registry has to match the disk even after a failure.
        let after = match rebuilt {
            Some(project) => project,
            None => self.scan_project(slug).await?,
        };
        // A filesystem can report that it made a folder which the scan then does not find.
        let still_missing = after.issues.iter().any(|i| {
            matches!(&action, RecoveryAction::RestoreSubproject { relative_path }
                if i.target_path == format!("{slug}/{relative_path}"))
        });
        let result = match created.last() {
            Some(dir) if still_missing => Err(EngineError::io_path(
                dir.display().to_string(),
                std::io::Error::other("the new folder was reported as created but is not there"),
            )),
            _ => result,
        };
        let after = if result.is_err() {
            drop(after);
            remove_created_folders(&created);
            self.scan_project(slug).await?
        } else {
            after
        };
        self.register_scan(after, known_id).await;
        result?;

        Ok(RecoveryOutcome {
            changed: true,
            backup_path,
            project: self.get_project_summary(slug).await?,
        })
    }

    /// Returns the loaded project and the backup path, relative to the data directory.
    async fn rebuild_database(
        &self,
        slug: &str,
        project_dir: &Path,
    ) -> Result<(DiscoveredProject, String)> {
        // Editors reconnect and continue with a `reset`.
        self.sessions.drop_project(slug);
        self.wait_for_closed_handles(slug).await?;
        let old_rows = read_old_rows(project_dir);
        let mut backup = Backup::new(project_dir);
        let backup_path = format!("{slug}/{}", backup.file_name());

        let mut created_new = false;
        let rebuilt = async {
            backup.rename_old_files()?;
            created_new = true;
            create_database(project_dir, &old_rows)?;
            if let Err(err) = copy_history(&project_dir.join(backup.file_name()), project_dir) {
                tracing::warn!(project = %slug, error = %err, "rebuilding without the old history");
            }
            let project = self.scan_project(slug).await?;
            if project.has_errors() {
                return Err(EngineError::DatabaseCorruption(first_reason(&project)));
            }
            if let Some(handle) = &project.handle {
                with_db(handle, |conn| reconnect_drafts(conn)).await?;
            }
            Ok(project)
        }
        .await;

        match rebuilt {
            Ok(project) => Ok((project, backup_path)),
            Err(original) => match backup.roll_back(created_new) {
                Ok(()) => Err(original),
                Err(rollback) => {
                    let err = EngineError::RollbackFailed {
                        original: original.to_string(),
                        rollback: rollback.to_string(),
                        backup_path,
                    };
                    tracing::error!(project = %slug, database = PROJECT_DB_FILE, error = %err, "rebuild failed");
                    Err(err)
                }
            },
        }
    }

    /// Moves the project folder to the trash and returns where it is, relative to the data
    /// directory.
    pub async fn delete_project(&self, slug: &str) -> Result<String> {
        let _recovery_guard = self.recovery_lock.lock().await;
        let write_guard = self.lock_if_loaded(slug).await?;
        let known_id = self.known_id(slug).await;
        // Only to see that the folder is still there.
        drop(self.scan_project(slug).await?);
        self.unregister(slug).await;
        drop(write_guard);
        self.sessions.drop_project(slug);

        // A running save could create the folder again, so it has to finish first.
        let moved = match self.wait_for_closed_handles(slug).await {
            Ok(()) => move_to_trash(&self.data_dir, slug),
            Err(err) => Err(err),
        };
        if moved.is_ok() {
            // The folder is gone, so this must not report a failed delete.
            if let Err(err) = forget_project(&*self.global_db.lock().await, slug) {
                tracing::warn!(project = %slug, error = %err, "could not forget a deleted project");
            }
        } else {
            let project = self.scan_project(slug).await?;
            self.register_scan(project, known_id).await;
        }
        moved
    }

    /// Moves the folder of a subproject to the trash. Returns where it is, and the parent
    /// subproject that is left.
    pub async fn delete_subproject(
        &self,
        slug: &str,
        subproject_id: &str,
    ) -> Result<(String, Option<String>)> {
        let _recovery_guard = self.recovery_lock.lock().await;
        let (handle, _write_guard) = self.lock_project(slug).await?;
        // Outside edits get their own commit first, so that the delete does not claim them.
        self.rescan_project(&handle).await;
        // A scan that finds the project broken must not block the delete.
        let handle = self.get_project_handle(slug).await.unwrap_or(handle);
        let subproject = with_db(&handle, |conn| find_subproject(conn, subproject_id)).await?;
        let rel = RelPath::parse(&subproject.relative_path)?;
        let dir = rel.join_fs(&handle.root_dir);
        ensure_within_root(&handle.root_dir, &dir)?;
        if !std::fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir()) {
            return Err(EngineError::SubprojectNotFound(subproject_id.to_string()));
        }
        let trash_path = move_to_trash(&self.data_dir, &format!("{slug}/{rel}"))?;
        // Drafts of new documents have no file whose deletion the scan would notice.
        let prefix = format!("{rel}/");
        if let Err(err) = with_db(&handle, |conn| {
            discard_new_drafts(&handle.root_dir, conn, &prefix)
        })
        .await
        {
            tracing::warn!(project = %slug, error = %err, "could not delete the drafts of a subproject");
        }

        // The folder is gone, so the rest is cleanup that must not report a failed delete.
        if let Err(err) = forget_subproject(&handle.root_dir, rel.as_str()) {
            tracing::warn!(project = %slug, error = %err, "could not remove a deleted subproject");
        }
        let info = CommitInfo::user(format!("Delete subproject '{rel}'"));
        self.rescan_as(&handle, &info).await;
        Ok((trash_path, subproject.parent_id))
    }

    pub async fn get_project_config(&self, slug: &str) -> Result<ProjectConfig> {
        let handle = self.get_project_handle(slug).await?;
        Ok(handle.config.clone())
    }

    pub async fn list_subprojects(&self, slug: &str) -> Result<Vec<SubprojectInfo>> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| list_subprojects_from_db(conn)).await
    }

    pub async fn get_subproject(&self, slug: &str, subproject_id: &str) -> Result<SubprojectInfo> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| find_subproject(conn, subproject_id)).await
    }

    pub async fn create_project(
        &self,
        slug: &str,
        name: &str,
        default_confluence_profile: Option<String>,
    ) -> Result<DiscoveredProjectSummary> {
        let slug = slug.trim();
        let name = name.trim();
        validate_project_slug(slug)?;
        validate_name("project", name)?;
        // A scan must not see the new folder before its `config.yaml` exists.
        let _recovery_guard = self.recovery_lock.lock().await;

        let profile = default_confluence_profile
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());

        let project_dir = self.data_dir.join(slug);
        validate_new_project_dir(&project_dir, slug)?;

        std::fs::create_dir(&project_dir)
            .map_err(|e| EngineError::io_path(project_dir.display().to_string(), e))?;

        let cfg = ProjectConfig {
            id: Some(Uuid::new_v4().to_string()),
            name: name.to_string(),
            default_confluence_profile: profile,
            embeddings: None,
            subprojects: BTreeMap::new(),
        };
        if let Err(err) = save_project_config(&project_dir, &cfg) {
            let _ = std::fs::remove_dir_all(&project_dir);
            return Err(err);
        }

        let root_cfg = self.root_config.read().await.clone();
        let discovered = discover_project(&root_cfg, &project_dir, slug);
        let id = {
            let global_conn = self.global_db.lock().await;
            ensure_project_id(
                &global_conn,
                &self.data_dir,
                &discovered.slug,
                &discovered.name,
            )?
        };
        {
            self.register(&mut *self.projects.write().await, discovered);
            self.slug_to_id
                .write()
                .await
                .insert(slug.to_string(), id.clone());
            self.id_to_slug.write().await.insert(id, slug.to_string());
        }
        self.publish(slug).await;
        self.get_project_summary(slug).await
    }

    pub async fn create_subproject(
        &self,
        project_slug: &str,
        raw_relative_path: &str,
        display_name: Option<String>,
    ) -> Result<SubprojectInfo> {
        let rel = RelPath::parse(raw_relative_path.trim())?;
        let (handle, _write_guard) = self.lock_project(project_slug).await?;
        let target_dir = rel.join_fs(&handle.root_dir);
        ensure_within_root(&handle.root_dir, &target_dir)?;
        let mut config = load_project_config(&handle.root_dir)?;
        validate_new_subproject_dir(&handle.root_dir, &target_dir, &rel)?;

        std::fs::create_dir_all(&target_dir)
            .map_err(|e| EngineError::io_path(target_dir.display().to_string(), e))?;

        let trimmed_name = display_name
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty());

        with_db(&handle, |conn| {
            let on_disk = walk_subprojects(&handle.root_dir);
            sync_subprojects_table(conn, &on_disk, &config)
        })
        .await?;

        if let Some(name) = trimmed_name {
            config
                .subprojects
                .insert(rel.as_str().to_string(), SubprojectConfig { name });
            save_project_config(&handle.root_dir, &config)?;
            self.rescan_project(&handle).await;
        }
        self.publish(project_slug).await;

        let updated_subs = self.list_subprojects(project_slug).await?;
        updated_subs
            .into_iter()
            .find(|s| s.relative_path == rel.as_str())
            .ok_or_else(|| EngineError::SubprojectNotFound(rel.into_string()))
    }

    pub async fn rename_project(
        &self,
        project_slug: &str,
        new_name: &str,
    ) -> Result<ProjectConfig> {
        let trimmed = new_name.trim();
        validate_name("project", trimmed)?;
        let (handle, _write_guard) = self.lock_project(project_slug).await?;
        let mut config = load_project_config(&handle.root_dir)?;
        config.name = trimmed.to_string();
        self.apply_project_config(&handle, &config).await?;
        Ok(config)
    }

    pub async fn rename_subproject(
        &self,
        project_slug: &str,
        subproject_id: &str,
        new_name: &str,
    ) -> Result<SubprojectInfo> {
        let trimmed = new_name.trim();
        validate_name("subproject", trimmed)?;

        let (handle, _write_guard) = self.lock_project(project_slug).await?;
        let mut config = load_project_config(&handle.root_dir)?;
        let rel_path = with_db(&handle, |conn| {
            let rel_path = find_subproject(conn, subproject_id)?.relative_path;
            conn.execute(
                "UPDATE subprojects SET name = ?1, updated_at = ?2 WHERE id = ?3",
                params![trimmed, utc_now_rfc3339(), subproject_id],
            )?;
            Ok(rel_path)
        })
        .await?;

        config.subprojects.insert(
            rel_path,
            SubprojectConfig {
                name: trimmed.to_string(),
            },
        );
        save_project_config(&handle.root_dir, &config)?;
        self.rescan_project(&handle).await;

        self.get_subproject(project_slug, subproject_id).await
    }

    pub async fn update_project_config(
        &self,
        project_slug: &str,
        mut updated: ProjectConfig,
    ) -> Result<ProjectConfig> {
        let (handle, _write_guard) = self.lock_project(project_slug).await?;

        updated.name = updated.name.trim().to_string();
        updated.default_confluence_profile = updated
            .default_confluence_profile
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());

        let current = load_project_config(&handle.root_dir)?;
        // The caller cannot change the UUID.
        updated.id = current.id;
        // Preserve existing embeddings override if caller omitted it.
        if updated.embeddings.is_none() {
            updated.embeddings = current.embeddings;
        }

        self.apply_project_config(&handle, &updated).await?;
        Ok(updated)
    }

    /// The caller holds the write lock of the project.
    async fn apply_project_config(
        &self,
        handle: &ProjectHandle,
        config: &ProjectConfig,
    ) -> Result<()> {
        // Remove empty subproject names? Keep validate enforcing non-empty.
        save_project_config(&handle.root_dir, config)?;
        self.rescan_project(handle).await;
        let global_conn = self.global_db.lock().await;
        ensure_project_id(&global_conn, &self.data_dir, &handle.slug, &config.name)?;
        Ok(())
    }

    pub async fn list_documents(
        &self,
        project_slug: &str,
        subproject_id: Option<&str>,
        recursive: bool,
    ) -> Result<Vec<DocumentRecord>> {
        let handle = self.get_project_handle(project_slug).await?;
        with_db(&handle, |conn| {
            if let Some(id) = subproject_id {
                find_subproject(conn, id)?;
            }
            doc_list(conn, subproject_id, recursive)
        })
        .await
    }

    pub async fn read_document(
        &self,
        project_slug: &str,
        doc_ref: &str,
    ) -> Result<DocumentWithContent> {
        let handle = self.get_project_handle(project_slug).await?;
        let doc = with_db(&handle, |conn| doc_read(&handle.root_dir, conn, doc_ref)).await?;
        // Opening a document records an outside edit.
        self.changed(project_slug).await;
        Ok(doc)
    }

    pub async fn create_document(
        &self,
        project_slug: &str,
        rel_path: &str,
        content: &str,
    ) -> Result<DocumentWriteResult> {
        let info = CommitInfo::user("");
        let created = self
            .create_document_as(project_slug, rel_path, content, &info)
            .await?;
        Ok(created.value)
    }

    pub async fn create_document_as(
        &self,
        project_slug: &str,
        rel_path: &str,
        content: &str,
        info: &CommitInfo,
    ) -> Result<Committed<DocumentWriteResult>> {
        let _file_guard = self.lock_files(project_slug, &[rel_path])?;
        let (handle, _write_guard) = self.lock_project(project_slug).await?;
        let result = with_db(&handle, |conn| {
            committed(conn, |conn| {
                doc_create(
                    &handle.root_dir,
                    conn,
                    &handle.config,
                    rel_path,
                    content,
                    info,
                )
            })
        })
        .await;
        self.publish(project_slug).await;
        result
    }

    /// Resolves a document and locks it, so that a second change at the same moment fails.
    async fn lock_document(
        &self,
        project_slug: &str,
        doc_ref: &str,
    ) -> Result<(String, Vec<OwnedMutexGuard<()>>)> {
        let handle = self.get_project_handle(project_slug).await?;
        let id = with_db(&handle, |conn| Ok(resolve_document_row(conn, doc_ref)?.id)).await;
        drop(handle);
        let id = match id {
            Ok(id) => id,
            Err(err @ EngineError::DocumentNotFound(_)) => return Err(err),
            // A damaged database is reported once the project is locked, because a running
            // rebuild may be what the change has to wait for.
            Err(_) => doc_ref.to_string(),
        };
        let guards = self.lock_files(project_slug, &[&id])?;
        Ok((id, guards))
    }

    pub async fn update_document(
        &self,
        project_slug: &str,
        doc_ref: &str,
        content: &str,
        expected_hash: Option<&str>,
        summary: &str,
    ) -> Result<DocumentWriteResult> {
        let (id, _file_guard) = self.lock_document(project_slug, doc_ref).await?;
        let (handle, _write_guard) = self.lock_project(project_slug).await?;
        let result = with_db(&handle, |conn| {
            check_expected(&handle.root_dir, conn, &id, expected_hash)?;
            doc_update(
                &handle.root_dir,
                conn,
                &handle.config,
                &id,
                content,
                &CommitInfo::user(summary),
            )
        })
        .await;
        self.changed(project_slug).await;
        result
    }

    /// Replaces text in a live document. Reading, replacing and writing happen under the same
    /// locks.
    pub async fn edit_document(
        &self,
        project_slug: &str,
        doc_ref: &str,
        edits: &[Edit],
        expected_hash: &str,
        info: &CommitInfo,
    ) -> Result<Committed<DocumentWriteResult>> {
        let (id, _file_guard) = self.lock_document(project_slug, doc_ref).await?;
        let (handle, _write_guard) = self.lock_project(project_slug).await?;
        let result = with_db(&handle, |conn| {
            // Before the text is searched, so that an outdated text is reported as such.
            check_expected(&handle.root_dir, conn, &id, Some(expected_hash))?;
            let (record, content) = sync_document(&handle.root_dir, conn, &id)?;
            let content = edit::apply_all(&normalize_newlines(&content), edits, &record.rel_path)?;
            committed(conn, |conn| {
                doc_update(&handle.root_dir, conn, &handle.config, &id, &content, info)
            })
        })
        .await;
        self.changed(project_slug).await;
        result
    }

    pub async fn rename_document(
        &self,
        project_slug: &str,
        doc_ref: &str,
        new_title: &str,
        expected_hash: Option<&str>,
    ) -> Result<DocumentRecord> {
        let (id, _file_guard) = self.lock_document(project_slug, doc_ref).await?;
        let (handle, _write_guard) = self.lock_project(project_slug).await?;
        let result = with_db(&handle, |conn| {
            check_expected(&handle.root_dir, conn, &id, expected_hash)?;
            let old_rel_path = resolve_document_row(conn, &id)?.rel_path;
            let renamed = doc_rename(&handle.root_dir, conn, &handle.config, &id, new_title)?;
            sync_order_after_move(&handle.root_dir, &old_rel_path, Some(&renamed.rel_path));
            Ok(renamed)
        })
        .await;
        self.changed(project_slug).await;
        result
    }

    pub async fn move_document(
        &self,
        project_slug: &str,
        doc_ref: &str,
        new_rel_path: &str,
        expected_hash: Option<&str>,
    ) -> Result<DocumentRecord> {
        let info = CommitInfo::user("");
        let moved = self
            .move_document_as(project_slug, doc_ref, new_rel_path, expected_hash, &info)
            .await?;
        Ok(moved.value)
    }

    pub async fn move_document_as(
        &self,
        project_slug: &str,
        doc_ref: &str,
        new_rel_path: &str,
        expected_hash: Option<&str>,
        info: &CommitInfo,
    ) -> Result<Committed<DocumentRecord>> {
        let (id, _file_guard) = self.lock_document(project_slug, doc_ref).await?;
        let (handle, _write_guard) = self.lock_project(project_slug).await?;
        let result = with_db(&handle, |conn| {
            check_expected(&handle.root_dir, conn, &id, expected_hash)?;
            let old_rel_path = resolve_document_row(conn, &id)?.rel_path;
            let moved = committed(conn, |conn| {
                doc_move(
                    &handle.root_dir,
                    conn,
                    &handle.config,
                    &id,
                    new_rel_path,
                    info,
                )
            })?;
            sync_order_after_move(&handle.root_dir, &old_rel_path, Some(&moved.value.rel_path));
            Ok(moved)
        })
        .await;
        self.changed(project_slug).await;
        result
    }

    pub async fn move_document_across_projects(
        &self,
        source_project_slug: &str,
        doc_ref: &str,
        target_project_slug: &str,
        new_rel_path: &str,
        expected_hash: Option<&str>,
    ) -> Result<DocumentRecord> {
        let info = CommitInfo::user("");
        let moved = self
            .move_document_across_projects_as(
                source_project_slug,
                doc_ref,
                target_project_slug,
                new_rel_path,
                expected_hash,
                &info,
            )
            .await?;
        Ok(moved.value)
    }

    /// The commit hash of the result is the one in the target project.
    pub async fn move_document_across_projects_as(
        &self,
        source_project_slug: &str,
        doc_ref: &str,
        target_project_slug: &str,
        new_rel_path: &str,
        expected_hash: Option<&str>,
        info: &CommitInfo,
    ) -> Result<Committed<DocumentRecord>> {
        if source_project_slug == target_project_slug {
            return self
                .move_document_as(
                    source_project_slug,
                    doc_ref,
                    new_rel_path,
                    expected_hash,
                    info,
                )
                .await;
        }

        let (id, _file_guard) = self.lock_document(source_project_slug, doc_ref).await?;
        let (src_handle, dst_handle, _guards);
        if source_project_slug < target_project_slug {
            let (src, src_guard) = self.lock_project(source_project_slug).await?;
            let (dst, dst_guard) = self.lock_project(target_project_slug).await?;
            (src_handle, dst_handle, _guards) = (src, dst, [src_guard, dst_guard]);
        } else {
            let (dst, dst_guard) = self.lock_project(target_project_slug).await?;
            let (src, src_guard) = self.lock_project(source_project_slug).await?;
            (src_handle, dst_handle, _guards) = (src, dst, [src_guard, dst_guard]);
        }

        let new_rel = RelPath::parse_doc(new_rel_path)?;
        let (source_doc, files) = with_db(&src_handle, |conn| {
            check_expected(&src_handle.root_dir, conn, &id, expected_hash)?;
            if draft::has_changes(conn, &id)? {
                return Err(changes::draft_exists_error(
                    &resolve_document_row(conn, &id)?.rel_path,
                ));
            }
            let doc = doc_read(&src_handle.root_dir, conn, &id)?;
            // The linked files have to be there before the document is.
            let mut files = Vec::new();
            for rel_path in linked_assets(&doc.content, &doc.rel_path) {
                if let Some(row) = attachment::find(conn, &rel_path)?
                    && let Some(bytes) = attachment::read_asset(&src_handle.root_dir, &rel_path)
                {
                    files.push((row, bytes));
                }
            }
            Ok((doc, files))
        })
        .await?;

        let created = with_db(&dst_handle, |conn| {
            let mut renamed = BTreeMap::new();
            let mut assets = Vec::new();
            for (row, bytes) in files {
                let taken = attachment::asset_path(&dst_handle.root_dir, &row.rel_path)?.exists();
                let rel_path = if taken {
                    let folder = attachment::safe_name(new_rel.file_stem());
                    let name = attachment::safe_name(&row.filename);
                    let new_path = attachment::new_rel_path(conn, &folder, &name)?;
                    renamed.insert(row.rel_path.clone(), new_path.clone());
                    new_path
                } else {
                    row.rel_path.clone()
                };
                assets.push(AssetWrite {
                    rel_path,
                    bytes,
                    filename: row.filename,
                    mime_type: row.mime_type,
                    document_id: None,
                });
            }
            let content = links::rewrite(
                &source_doc.content,
                &source_doc.rel_path,
                new_rel.as_str(),
                &renamed,
            );
            let applied = changes::apply(
                &dst_handle.root_dir,
                &dst_handle.config,
                conn,
                vec![Change::Create {
                    rel_path: new_rel.clone(),
                    content,
                    id: None,
                }],
                info,
                Extra {
                    assets,
                    ..Extra::default()
                },
            )?;
            Ok(Committed {
                commit_hash: applied.commit.map(|commit| commit.hash),
                value: applied
                    .documents
                    .into_iter()
                    .next()
                    .expect("one change gives one document"),
            })
        })
        .await?;

        let delete_result = with_db(&src_handle, |conn| {
            doc_delete(&src_handle.root_dir, conn, &src_handle.config, &id, info)
        })
        .await;

        if let Err(err) = delete_result {
            let mut dst_conn = dst_handle.conn.lock().await;
            let _ = doc_delete(
                &dst_handle.root_dir,
                &mut dst_conn,
                &dst_handle.config,
                &created.value.id,
                info,
            );
            drop(dst_conn);
            self.publish(source_project_slug).await;
            self.publish(target_project_slug).await;
            return Err(err);
        }
        sync_order_after_move(&src_handle.root_dir, &source_doc.rel_path, None);
        self.changed(source_project_slug).await;
        self.publish(target_project_slug).await;

        Ok(created)
    }

    pub async fn delete_document(
        &self,
        project_slug: &str,
        doc_ref: &str,
        expected_hash: Option<&str>,
    ) -> Result<DocumentRecord> {
        let info = CommitInfo::user("");
        let deleted = self
            .delete_document_as(project_slug, doc_ref, expected_hash, &info)
            .await?;
        Ok(deleted.value.0)
    }

    /// Also says whether a draft with changes was deleted with the document.
    pub async fn delete_document_as(
        &self,
        project_slug: &str,
        doc_ref: &str,
        expected_hash: Option<&str>,
        info: &CommitInfo,
    ) -> Result<Committed<(DocumentRecord, bool)>> {
        let (id, _file_guard) = self.lock_document(project_slug, doc_ref).await?;
        let (handle, _write_guard) = self.lock_project(project_slug).await?;
        let result = with_db(&handle, |conn| {
            check_expected(&handle.root_dir, conn, &id, expected_hash)?;
            let had_draft = draft::has_changes(conn, &id)?;
            let deleted = committed(conn, |conn| {
                doc_delete(&handle.root_dir, conn, &handle.config, &id, info)
            })?;
            sync_order_after_move(&handle.root_dir, &deleted.value.rel_path, None);
            Ok(Committed {
                commit_hash: deleted.commit_hash,
                value: (deleted.value, had_draft),
            })
        })
        .await;
        self.changed(project_slug).await;
        result
    }

    /// Saves the order of the entries directly inside `parent` (`None` for the project root) and
    /// returns the resulting paths. Unknown paths are dropped and missing ones go last, because
    /// the caller's page may be older than the files on disk.
    pub async fn reorder_entries(
        &self,
        project_slug: &str,
        parent: Option<&str>,
        paths: &[String],
    ) -> Result<Vec<String>> {
        let (handle, _write_guard) = self.lock_project(project_slug).await?;
        let (subprojects, parent_path, docs) = with_db(&handle, |conn| {
            let subprojects = list_subprojects_from_db(conn)?;
            let parent_path = match parent {
                Some(id) => Some(find_subproject(conn, id)?.relative_path),
                None => None,
            };
            Ok((subprojects, parent_path, doc_list(conn, parent, false)?))
        })
        .await?;

        let entries = ordered_children(parent, &subprojects, &docs, paths);
        let current = read_index_file(&handle.root_dir)?;
        write_index_file(
            &handle.root_dir,
            &with_folder_order(&current, parent_path.as_deref(), &entries),
        )?;
        self.publish(project_slug).await;
        Ok(entries.iter().map(|e| e.path().to_string()).collect())
    }
}

/// Compares the hash the caller loaded with the file on disk. An outside edit is recorded as its
/// own commit first, so that a save can never replace it unnoticed.
fn check_expected(
    project_root: &Path,
    conn: &mut Connection,
    document_id: &str,
    expected_hash: Option<&str>,
) -> Result<()> {
    let current = match sync_document(project_root, conn, document_id) {
        Ok((record, _)) => record.hash,
        // A missing file has nothing to protect. The change itself decides what that means.
        Err(EngineError::DocumentNotFound(_)) => return Ok(()),
        Err(err) => return Err(err),
    };
    match expected_hash {
        Some(expected) if expected != current => {
            Err(EngineError::stale(StaleReason::DocumentChanged, current))
        }
        _ => Ok(()),
    }
}

/// Runs a change and reports the commit that it made, if any.
fn committed<T>(
    conn: &mut Connection,
    work: impl FnOnce(&mut Connection) -> Result<T>,
) -> Result<Committed<T>> {
    let before = history::head(conn)?;
    let value = work(conn)?;
    let after = history::head(conn)?;
    Ok(Committed {
        value,
        commit_hash: after.filter(|hash| Some(hash) != before.as_ref()),
    })
}

/// Runs database work on a loaded project, and names the project if the database fails.
async fn with_db<T>(
    handle: &ProjectHandle,
    work: impl FnOnce(&mut Connection) -> Result<T>,
) -> Result<T> {
    let mut conn = handle.conn.lock().await;
    work(&mut conn).map_err(|err| loaded_db_error(&handle.slug, err))
}

/// The document count, the subprojects and the order of a loaded project.
async fn read_contents(
    handle: &ProjectHandle,
) -> Result<(usize, Vec<SubprojectInfo>, Vec<String>)> {
    let (count, subprojects) = with_db(handle, |conn| {
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM documents", [], |r| r.get(0))?;
        Ok((count.max(0) as usize, list_subprojects_from_db(conn)?))
    })
    .await?;
    Ok((count, subprojects, load_order(&handle.root_dir)))
}

/// Discards the drafts of new documents under `prefix`, with the files that only they use.
fn discard_new_drafts(project_root: &Path, conn: &mut Connection, prefix: &str) -> Result<()> {
    let draft_ids: Vec<String> = conn
        .prepare(
            "SELECT draft_id FROM document_drafts
             WHERE document_id IS NULL AND substr(rel_path, 1, length(?1)) = ?1",
        )?
        .query_map([prefix], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for draft_id in draft_ids {
        draft::discard(project_root, conn, &draft_id)?;
    }
    Ok(())
}

/// Removes a deleted subproject and everything inside it from `config.yaml` and `_index.md`.
fn forget_subproject(project_root: &Path, folder: &str) -> Result<()> {
    let mut config = load_project_config(project_root)?;
    let before = config.subprojects.len();
    config.subprojects.retain(|path, _| {
        !path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    });
    if config.subprojects.len() != before {
        save_existing_project_config(project_root, &config)?;
    }
    match without_folder(&read_index_file(project_root)?, folder) {
        Some(updated) => write_index_file(project_root, &updated),
        None => Ok(()),
    }
}

fn first_reason(project: &DiscoveredProject) -> String {
    project.issues.first().map_or_else(
        || "project failed discovery".to_string(),
        |i| i.message.clone(),
    )
}

/// The document change is already on disk, so a failure here is logged instead of returned.
fn sync_order_after_move(project_root: &Path, old: &str, new: Option<&str>) {
    sync_order_after_moves(project_root, &[(old, new)]);
}

fn sync_order_after_moves(project_root: &Path, moves: &[(&str, Option<&str>)]) {
    let result =
        read_index_file(project_root).and_then(|text| match with_documents_moved(&text, moves) {
            Some(updated) => write_index_file(project_root, &updated),
            None => Ok(()),
        });
    if let Err(err) = result {
        tracing::warn!(error = %err, ?moves, "failed to update index file");
    }
}

fn find_subproject(conn: &Connection, id: &str) -> Result<SubprojectInfo> {
    list_subprojects_from_db(conn)?
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| EngineError::SubprojectNotFound(id.to_string()))
}

fn validate_name(kind: &str, name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(EngineError::InvalidConfig(format!(
            "{kind} name cannot be empty"
        )));
    }
    Ok(())
}

fn validate_new_project_dir(project_dir: &Path, slug: &str) -> Result<()> {
    if project_dir.exists() {
        return Err(EngineError::already_exists(slug));
    }
    Ok(())
}

fn validate_new_subproject_dir(
    project_root: &Path,
    target_dir: &Path,
    rel: &RelPath,
) -> Result<()> {
    if target_dir.exists() {
        return Err(EngineError::already_exists_in(project_root, rel.as_str()));
    }
    Ok(())
}

type ProjectSnapshot = (
    String,
    String,
    String,
    ProjectHealth,
    Vec<HealthIssue>,
    Option<Arc<ProjectHandle>>,
);

fn snapshot_project(
    project: &DiscoveredProject,
    slug_to_id: &BTreeMap<String, String>,
) -> ProjectSnapshot {
    let id = slug_to_id
        .get(&project.slug)
        .cloned()
        .unwrap_or_else(|| project.slug.clone());
    (
        id,
        project.slug.clone(),
        project.name.clone(),
        project.health,
        project.issues.clone(),
        project.handle.clone(),
    )
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[tokio::test]
    async fn index_file_follows_reorders_and_document_changes() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, _) = KnowledgeEngine::open(dir.path().to_path_buf()).unwrap();
        engine.create_project("proj", "Proj", None).await.unwrap();
        for path in ["a.md", "b.md", "billing/x.md"] {
            engine.create_document("proj", path, "text").await.unwrap();
        }

        let submitted = ["b.md", "gone.md", "billing"].map(String::from);
        let saved = engine
            .reorder_entries("proj", None, &submitted)
            .await
            .unwrap();
        assert_eq!(saved, ["b.md", "billing", "a.md"]);

        engine.refresh_all().await.unwrap();
        let summary = engine.get_project_summary("proj").await.unwrap();
        assert_eq!(summary.order, ["b.md", "billing", "a.md"]);
        assert_eq!(summary.document_count, 3);

        engine
            .move_document("proj", "b.md", "z.md", None)
            .await
            .unwrap();
        engine.delete_document("proj", "a.md", None).await.unwrap();
        let summary = engine.get_project_summary("proj").await.unwrap();
        assert_eq!(summary.order, ["z.md", "billing"]);

        assert!(matches!(
            engine.reorder_entries("proj", Some("nope"), &[]).await,
            Err(EngineError::SubprojectNotFound(_))
        ));
        assert!(
            engine
                .create_document("proj", "_index.md", "x")
                .await
                .is_err()
        );
    }

    use std::fs;

    use crate::{
        config::save_root_config, discovery::HealthIssueCode, document::compute_blob_hash,
    };

    pub(super) struct Fixture {
        pub(super) dir: tempfile::TempDir,
        pub(super) engine: KnowledgeEngine,
    }

    impl Fixture {
        pub(super) async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let (engine, _) = KnowledgeEngine::open(dir.path().to_path_buf()).unwrap();
            engine.create_project("proj", "Proj", None).await.unwrap();
            Self { dir, engine }
        }

        pub(super) fn path(&self, rel: &str) -> PathBuf {
            self.dir.path().join(rel)
        }

        pub(super) fn read(&self, rel: &str) -> String {
            fs::read_to_string(self.path(rel)).unwrap()
        }

        pub(super) async fn create(&self, path: &str, content: &str) -> DocumentWriteResult {
            self.engine
                .create_document("proj", path, content)
                .await
                .unwrap()
        }

        pub(super) async fn all(&self, project: &str) -> Vec<DocumentRecord> {
            self.engine
                .list_documents(project, None, true)
                .await
                .unwrap()
        }

        pub(super) async fn subproject(&self, path: &str) -> SubprojectInfo {
            let subs = self.engine.list_subprojects("proj").await.unwrap();
            subs.into_iter().find(|s| s.relative_path == path).unwrap()
        }

        /// Compares the stored rows with the files, because the two must never drift apart.
        pub(super) async fn assert_consistent(&self, project: &str) {
            let before = self.all(project).await;
            for doc in &before {
                let text = self.read(&format!("{project}/{}", doc.rel_path));
                assert_eq!(doc.hash, compute_blob_hash(&text), "{}", doc.rel_path);
            }
            let rows = |docs: Vec<DocumentRecord>| serde_json::to_value(docs).unwrap();
            self.engine.refresh_all().await.unwrap();
            assert_eq!(rows(before), rows(self.all(project).await));
        }
    }

    #[tokio::test]
    async fn create_writes_the_file_and_registers_its_folders() {
        let f = Fixture::new().await;
        let doc = f.create("a/b/x.md", "body").await;
        assert_eq!(doc.title, "x");
        let text = f.read("proj/a/b/x.md");
        assert!(text.contains(&format!("id: {}\n", doc.id)), "{text}");
        assert!(!text.contains("created_at:"), "{text}");
        assert!(!text.contains("title:"), "{text}");
        assert!(!text.contains("updated_at:"), "{text}");
        assert!(text.ends_with("\nbody"));

        let (a, b) = (f.subproject("a").await, f.subproject("a/b").await);
        assert_eq!(b.parent_id, Some(a.id));
        assert_eq!(doc.subproject_id, Some(b.id));
        f.assert_consistent("proj").await;

        assert!(matches!(
            f.engine.create_document("proj", "a/b/x.md", "other").await,
            Err(EngineError::AlreadyExists(_))
        ));
        assert_eq!(f.read("proj/a/b/x.md"), text);
    }

    #[tokio::test]
    async fn create_replaces_a_copied_uuid_but_keeps_other_ids() {
        let f = Fixture::new().await;
        let first = f.create("a.md", "x").await;
        let copy = f.create("b.md", &f.read("proj/a.md")).await;
        assert_ne!(copy.id, first.id);
        assert!(!f.read("proj/b.md").contains(&first.id));

        f.create("c.md", "---\nid: my-key\n---\n").await;
        assert!(f.read("proj/c.md").contains("id: my-key\n"));
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn update_keeps_the_frontmatter_as_sent() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "x").await;
        let content = "---\n# mine\nconfluence_page_id: 0012\nupdated_at: 2020-01-01T00:00:00.001Z\ntitle: T\ntags: [one, one, two]\n---\nnew\n";
        let updated = f
            .engine
            .update_document("proj", &doc.id, content, None, "")
            .await
            .unwrap();
        assert!(updated.changed);
        assert_eq!((updated.id, updated.title.as_str()), (doc.id.clone(), "T"));
        assert_eq!(updated.tags, ["one", "two"]);
        let saved = f.read("proj/a.md");
        assert_eq!(saved, content);
        f.assert_consistent("proj").await;

        let again = f
            .engine
            .update_document("proj", &doc.id, &saved, None, "")
            .await
            .unwrap();
        assert!(!again.changed);
        assert_eq!(again.updated_at, updated.updated_at);
        assert_eq!(f.read("proj/a.md"), saved);
    }

    #[tokio::test]
    async fn saved_documents_use_unix_line_endings() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "---\r\nk: 1\r\n---\r\none\r\n").await;
        assert!(!f.read("proj/a.md").contains('\r'));
        f.engine
            .update_document("proj", &doc.id, "---\nk: 1\n---\r\ntwo\r\n", None, "")
            .await
            .unwrap();
        assert!(!f.read("proj/a.md").contains('\r'));

        fs::write(f.path("proj/a.md"), "outside\r\n").unwrap();
        f.engine.refresh_all().await.unwrap();
        assert_eq!(f.read("proj/a.md"), "outside\r\n");
        f.engine
            .move_document("proj", &doc.id, "b.md", None)
            .await
            .unwrap();
        assert_eq!(f.read("proj/b.md"), "outside\n");
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn malformed_frontmatter_does_not_block_a_save() {
        let f = Fixture::new().await;
        let broken = "---\ntitle: [broken\n---\nbody";
        let doc = f.create("a.md", broken).await;
        assert_eq!((doc.title.as_str(), doc.tags.len()), ("a", 0));
        assert_eq!(f.read("proj/a.md"), broken);
    }

    #[tokio::test]
    async fn reading_syncs_outside_edits_but_not_the_id() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "x").await;
        let text = "---\nid: 7f0c1d5e-3a0b-4a53-9c53-0f3b7c1f0a11\ntitle: Outside\n---\n";
        fs::write(f.path("proj/a.md"), text).unwrap();

        for doc_ref in [doc.id.as_str(), "a.md"] {
            let read = f.engine.read_document("proj", doc_ref).await.unwrap();
            assert_eq!(
                (read.id.as_str(), read.title.as_str()),
                (doc.id.as_str(), "Outside")
            );
            assert_eq!(
                (read.content.as_str(), read.hash),
                (text, compute_blob_hash(text))
            );
        }
        assert_eq!(f.all("proj").await[0].title, "Outside");
        assert_eq!(f.read("proj/a.md"), text);

        fs::remove_file(f.path("proj/a.md")).unwrap();
        assert!(matches!(
            f.engine.read_document("proj", &doc.id).await,
            Err(EngineError::DocumentNotFound(_))
        ));
    }

    #[tokio::test]
    async fn rename_changes_the_filename_and_an_existing_title() {
        let f = Fixture::new().await;
        let plain = f.create("sub/a.md", "x").await;
        let renamed = f
            .engine
            .rename_document("proj", &plain.id, " New name.md ", None)
            .await
            .unwrap();
        assert_eq!(
            (
                renamed.id.as_str(),
                renamed.rel_path.as_str(),
                renamed.title.as_str()
            ),
            (plain.id.as_str(), "sub/New name.md", "New name")
        );
        assert!(!f.path("proj/sub/a.md").exists());
        assert!(!f.read("proj/sub/New name.md").contains("title:"));

        let titled = f.create("t.md", "---\ntitle: Old\n---\n").await;
        f.engine
            .rename_document("proj", &titled.id, "Fresh", None)
            .await
            .unwrap();
        assert!(f.read("proj/Fresh.md").contains("title: Fresh\n"));
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn rename_keeps_a_title_that_a_filename_cannot_hold() {
        let f = Fixture::new().await;
        let long = "é".repeat(200);
        for (title, file) in [
            ("a/b\\c\td", "a-b-c-d.md".to_string()),
            ("..config", "config.md".to_string()),
            (long.as_str(), format!("{}.md", "é".repeat(126))),
        ] {
            let doc = f.create("start.md", "x").await;
            let renamed = f
                .engine
                .rename_document("proj", &doc.id, title, None)
                .await
                .unwrap();
            assert_eq!(
                (renamed.rel_path.as_str(), renamed.title.as_str()),
                (file.as_str(), title)
            );
            assert!(file.len() <= 255);
            let read = f.engine.read_document("proj", &doc.id).await.unwrap();
            assert_eq!(read.title, title);
        }
        f.assert_consistent("proj").await;
        let doc = f.create("start.md", "x").await;
        for bad in ["", " .md ", "..."] {
            assert!(
                f.engine
                    .rename_document("proj", &doc.id, bad, None)
                    .await
                    .is_err(),
                "{bad:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_failed_rename_changes_nothing() {
        let f = Fixture::new().await;
        f.create("taken.md", "x").await;
        let doc = f.create("a.md", "---\ntitle: A\n---\n").await;
        let broken = f.create("broken.md", "---\ntitle: [broken\n---\n").await;
        let before = (f.read("proj/a.md"), f.read("proj/broken.md"));

        assert!(matches!(
            f.engine
                .rename_document("proj", &doc.id, "taken", None)
                .await,
            Err(EngineError::AlreadyExists(_))
        ));
        assert!(matches!(
            f.engine
                .rename_document("proj", &broken.id, "x/y", None)
                .await,
            Err(EngineError::InvalidFrontmatter { .. })
        ));
        assert_eq!((f.read("proj/a.md"), f.read("proj/broken.md")), before);
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn move_keeps_the_id_and_the_frontmatter_title() {
        let f = Fixture::new().await;
        let titled = f.create("a.md", "---\ntitle: Fixed\n---\n").await;
        let plain = f.create("b.md", "x").await;
        f.create("taken.md", "x").await;

        let moved = f
            .engine
            .move_document("proj", &titled.id, "new/deep/z.md", None)
            .await
            .unwrap();
        assert_eq!((moved.id, moved.title.as_str()), (titled.id, "Fixed"));
        assert_eq!(moved.subproject_id, Some(f.subproject("new/deep").await.id));
        let moved = f
            .engine
            .move_document("proj", &plain.id, "B.md", None)
            .await
            .unwrap();
        assert_eq!(
            (moved.id.as_str(), moved.title.as_str()),
            (plain.id.as_str(), "B")
        );
        assert!(!f.path("proj/a.md").exists());

        assert!(matches!(
            f.engine
                .move_document("proj", &plain.id, "taken.md", None)
                .await,
            Err(EngineError::AlreadyExists(_))
        ));
        assert!(
            f.engine
                .move_document("proj", &plain.id, "../x.md", None)
                .await
                .is_err()
        );
        assert!(
            f.engine
                .move_document("proj", &plain.id, "x.txt", None)
                .await
                .is_err()
        );
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn a_case_only_rename_works_for_non_ascii_names() {
        let f = Fixture::new().await;
        let doc = f.create("École.md", "x").await;
        let renamed = f
            .engine
            .rename_document("proj", &doc.id, "école", None)
            .await
            .unwrap();
        assert_eq!(
            (renamed.id, renamed.rel_path.as_str()),
            (doc.id, "école.md")
        );
    }

    #[tokio::test]
    async fn delete_removes_the_file_and_the_row() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "x").await;
        f.engine
            .delete_document("proj", &doc.id, None)
            .await
            .unwrap();
        assert!(!f.path("proj/a.md").exists());
        assert!(f.all("proj").await.is_empty());
        assert!(matches!(
            f.engine.delete_document("proj", &doc.id, None).await,
            Err(EngineError::DocumentNotFound(_))
        ));
    }

    #[tokio::test]
    async fn a_cross_project_move_gets_a_new_id_and_a_conflict_keeps_the_source() {
        let f = Fixture::new().await;
        f.engine
            .create_project("other", "Other", None)
            .await
            .unwrap();
        let doc = f.create("a.md", "---\ntitle: T\n---\nbody").await;
        f.engine
            .create_document("other", "taken.md", "x")
            .await
            .unwrap();
        let source = f.read("proj/a.md");

        let conflict = f
            .engine
            .move_document_across_projects("proj", &doc.id, "other", "taken.md", None)
            .await;
        assert!(matches!(conflict, Err(EngineError::AlreadyExists(_))));
        assert_eq!(f.read("proj/a.md"), source);

        let moved = f
            .engine
            .move_document_across_projects("proj", &doc.id, "other", "sub/a.md", None)
            .await
            .unwrap();
        assert_ne!(moved.id, doc.id);
        assert_eq!(moved.title, "T");
        assert!(f.read("other/sub/a.md").ends_with("body"));
        assert!(!f.path("proj/a.md").exists());
        assert!(f.all("proj").await.is_empty());
        f.assert_consistent("other").await;
    }

    #[tokio::test]
    async fn a_recursive_listing_follows_ids_and_not_similar_names() {
        let f = Fixture::new().await;
        for path in ["root.md", "a_b/1.md", "a_b/deep/2.md", "a-b/3.md"] {
            f.create(path, "x").await;
        }
        let id = f.subproject("a_b").await.id;
        let list = async |sub: Option<&str>, recursive| -> Vec<String> {
            let docs = f
                .engine
                .list_documents("proj", sub, recursive)
                .await
                .unwrap();
            docs.into_iter().map(|d| d.rel_path).collect()
        };
        assert_eq!(list(Some(&id), true).await, ["a_b/1.md", "a_b/deep/2.md"]);
        assert_eq!(list(Some(&id), false).await, ["a_b/1.md"]);
        assert_eq!(list(None, false).await, ["root.md"]);
        assert_eq!(list(None, true).await.len(), 4);
    }

    #[tokio::test]
    async fn listing_an_unknown_subproject_is_an_error() {
        let f = Fixture::new().await;
        assert!(matches!(
            f.engine.list_documents("proj", Some("nope"), true).await,
            Err(EngineError::SubprojectNotFound(_))
        ));
    }

    #[tokio::test]
    async fn projects_need_a_free_folder_and_a_name() {
        let f = Fixture::new().await;
        fs::create_dir(f.path("existing")).unwrap();
        assert!(matches!(
            f.engine.create_project("existing", "E", None).await,
            Err(EngineError::AlreadyExists(_))
        ));
        assert_eq!(fs::read_dir(f.path("existing")).unwrap().count(), 0);
        assert!(f.engine.create_project("ok", "  ", None).await.is_err());
        assert!(f.engine.create_project("../up", "Up", None).await.is_err());
        assert!(!f.path("ok").exists());
    }

    #[tokio::test]
    async fn renaming_changes_only_display_names() {
        let f = Fixture::new().await;
        let project = f.engine.get_project_summary("proj").await.unwrap();
        let sub = f
            .engine
            .create_subproject("proj", "café/menu", None)
            .await
            .unwrap();
        assert_eq!(sub.name, "menu");
        f.engine.rename_project("proj", "New").await.unwrap();
        f.engine
            .rename_subproject("proj", &sub.id, "Menu!")
            .await
            .unwrap();
        f.engine.refresh_all().await.unwrap();

        let after = f.engine.get_project_summary("proj").await.unwrap();
        assert_eq!((after.id, after.name.as_str()), (project.id, "New"));
        let renamed = f.subproject("café/menu").await;
        assert_eq!((renamed.id, renamed.name.as_str()), (sub.id, "Menu!"));
        assert!(f.path("proj/café/menu").is_dir());
        assert!(matches!(
            f.engine.create_subproject("proj", "café", None).await,
            Err(EngineError::AlreadyExists(_))
        ));
    }

    #[tokio::test]
    async fn a_config_update_keeps_the_embeddings_override() {
        let f = Fixture::new().await;
        fs::write(
            f.path("proj/config.yaml"),
            "name: P\nembeddings:\n  model: custom\n",
        )
        .unwrap();
        f.engine.refresh_all().await.unwrap();
        f.engine.rename_project("proj", "Q").await.unwrap();
        let cfg = crate::config::load_project_config(&f.path("proj")).unwrap();
        assert_eq!(
            (cfg.name.as_str(), cfg.embeddings.unwrap().model.as_str()),
            ("Q", "custom")
        );
    }

    #[tokio::test]
    async fn a_document_in_a_configured_folder_uses_its_display_name() {
        let f = Fixture::new().await;
        fs::write(
            f.path("proj/config.yaml"),
            "name: P\nsubprojects:\n  billing:\n    name: Billing Service\n",
        )
        .unwrap();
        f.engine.refresh_all().await.unwrap();
        f.create("billing/a.md", "x").await;
        assert_eq!(f.subproject("billing").await.name, "Billing Service");
    }

    #[tokio::test]
    async fn simultaneous_renames_are_all_saved() {
        let f = Fixture::new().await;
        let a = f.engine.create_subproject("proj", "a", None).await.unwrap();
        let b = f.engine.create_subproject("proj", "b", None).await.unwrap();
        let handle = f.engine.get_project_handle("proj").await.unwrap();
        let busy = handle.write_lock.lock().await;
        let (first, second, ()) = tokio::join!(
            f.engine.rename_subproject("proj", &a.id, "First"),
            f.engine.rename_subproject("proj", &b.id, "Second"),
            async { drop(busy) },
        );
        first.unwrap();
        second.unwrap();
        assert_eq!(f.subproject("a").await.name, "First");
        assert_eq!(f.subproject("b").await.name, "Second");
    }

    #[tokio::test]
    async fn broken_projects_are_isolated_and_recover_after_a_rescan() {
        let f = Fixture::new().await;
        f.create("a.md", "x").await;
        let write = |rel: &str, text: &str| {
            fs::create_dir_all(f.path(rel).parent().unwrap()).unwrap();
            fs::write(f.path(rel), text).unwrap();
        };
        fs::create_dir(f.path("missing")).unwrap();
        write("invalid/config.yaml", "name: ''\n");
        write("corrupt/config.yaml", "name: Corrupt\n");
        write("corrupt/knowledge.db", &"garbage ".repeat(200));
        write(
            "warned/config.yaml",
            "name: W\ndefault_confluence_profile: nope\nsubprojects:\n  gone:\n    name: G\n",
        );
        write("warned/a.md", "x");
        fs::create_dir(f.path(".hidden")).unwrap();

        let projects = f.engine.refresh_all().await.unwrap();
        let slugs: Vec<_> = projects.iter().map(|p| p.slug.as_str()).collect();
        assert_eq!(slugs, ["corrupt", "invalid", "missing", "proj", "warned"]);
        let issues = |slug: &str| -> Vec<(HealthIssueCode, String)> {
            let project = projects.iter().find(|p| p.slug == slug).unwrap();
            assert!(!project.id.is_empty());
            for issue in &project.issues {
                assert!(!issue.message.is_empty());
            }
            project
                .issues
                .iter()
                .map(|i| (i.code, i.target_path.clone()))
                .collect()
        };
        for (slug, code, path) in [
            (
                "missing",
                HealthIssueCode::MissingProjectConfig,
                "missing/config.yaml",
            ),
            (
                "invalid",
                HealthIssueCode::InvalidProjectConfig,
                "invalid/config.yaml",
            ),
            (
                "corrupt",
                HealthIssueCode::CorruptedDatabase,
                "corrupt/knowledge.db",
            ),
        ] {
            assert_eq!(issues(slug), [(code, path.to_string())]);
            assert!(matches!(
                f.engine.list_documents(slug, None, true).await,
                Err(EngineError::ProjectUnhealthy { .. })
            ));
        }
        assert_eq!(
            issues("warned"),
            [
                (
                    HealthIssueCode::UnknownConfluenceProfile,
                    "warned/config.yaml".to_string()
                ),
                (
                    HealthIssueCode::MissingSubprojectPath,
                    "warned/gone".to_string()
                ),
            ]
        );
        assert_eq!(f.all("warned").await.len(), 1);
        assert!(issues("proj").is_empty());
        f.create("b.md", "still works").await;

        write("missing/config.yaml", "name: M\n");
        write("invalid/config.yaml", "name: I\n");
        fs::remove_file(f.path("corrupt/knowledge.db")).unwrap();
        fs::create_dir(f.path("warned/gone")).unwrap();
        let mut root = f.engine.root_config().await;
        root.confluence =
            serde_json::from_str(r#"{"profiles":{"nope":{"base_url":"https://x"}}}"#).unwrap();
        save_root_config(f.dir.path(), &root).unwrap();
        for project in f.engine.refresh_all().await.unwrap() {
            assert_eq!(project.health, ProjectHealth::Healthy, "{}", project.slug);
        }
    }

    #[tokio::test]
    async fn assets_and_hidden_folders_are_not_subprojects() {
        let f = Fixture::new().await;
        for dir in ["_assets/img", ".git/refs", "a/b", "a/.jj"] {
            fs::create_dir_all(f.path("proj").join(dir)).unwrap();
        }
        f.engine.refresh_all().await.unwrap();
        let ids = f.engine.list_subprojects("proj").await.unwrap();
        let paths: Vec<_> = ids.iter().map(|s| s.relative_path.as_str()).collect();
        assert_eq!(paths, ["a", "a/b"]);

        fs::remove_dir(f.path("proj/a/b")).unwrap();
        f.engine.refresh_all().await.unwrap();
        let after = f.engine.list_subprojects("proj").await.unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].id, ids[0].id);
    }

    #[test]
    fn a_corrupt_global_db_stops_the_application() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("global.db"), "garbage ".repeat(200)).unwrap();
        let err = KnowledgeEngine::open(dir.path().to_path_buf())
            .err()
            .unwrap();
        assert_eq!(err.exit_code(), 6);
        assert!(err.to_string().contains("global.db"), "{err}");
    }

    const FIXED_ID: &str = "7f0c1d5e-3a0b-4a53-9c53-0f3b7c1f0a11";

    impl Fixture {
        pub(super) fn write(&self, rel: &str, text: &str) {
            fs::create_dir_all(self.path(rel).parent().unwrap()).unwrap();
            fs::write(self.path(rel), text).unwrap();
        }

        /// A project made by hand, with one document that has an `id` and one without.
        pub(super) fn write_project(&self, slug: &str) {
            self.write(&format!("{slug}/config.yaml"), "name: Made # by hand\n");
            self.write(&format!("{slug}/_index.md"), "- plain.md\n- sub/\n");
            self.write(&format!("{slug}/plain.md"), "plain\n");
            self.write(
                &format!("{slug}/sub/fixed.md"),
                &format!("---\nid: {FIXED_ID}\n---\nfixed\n"),
            );
        }

        pub(super) fn db(&self, slug: &str) -> Connection {
            Connection::open(self.path(slug).join(PROJECT_DB_FILE)).unwrap()
        }

        pub(super) fn names(&self, rel: &str) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(self.path(rel))
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }

        pub(super) fn backups(&self, slug: &str) -> Vec<String> {
            let mut names = self.names(slug);
            names.retain(|n| n.starts_with("knowledge.corrupt-") && n.ends_with(".db"));
            names
        }

        pub(super) async fn recover(
            &self,
            slug: &str,
            action: RecoveryAction,
        ) -> Result<RecoveryOutcome> {
            self.engine.recover_project(slug, action).await
        }

        pub(super) async fn summary(&self, slug: &str) -> DiscoveredProjectSummary {
            self.engine.get_project_summary(slug).await.unwrap()
        }

        /// The IDs of the subprojects and documents by path.
        pub(super) async fn ids(&self, slug: &str) -> BTreeMap<String, String> {
            let docs = self.all(slug).await.into_iter().map(|d| (d.rel_path, d.id));
            let subs = self.engine.list_subprojects(slug).await.unwrap();
            docs.chain(subs.into_iter().map(|s| (s.relative_path, s.id)))
                .collect()
        }
    }

    fn restore(path: &str) -> RecoveryAction {
        RecoveryAction::RestoreSubproject {
            relative_path: path.to_string(),
        }
    }

    fn remove(path: &str) -> RecoveryAction {
        RecoveryAction::RemoveSubproject {
            relative_path: path.to_string(),
        }
    }

    #[tokio::test]
    async fn a_folder_without_a_config_loads_after_one_repair() {
        let f = Fixture::new().await;
        f.write("notes/a.md", "x");
        f.engine.refresh_all().await.unwrap();
        let id = f.summary("notes").await.id;

        let first = f
            .recover("notes", RecoveryAction::InitProjectConfig)
            .await
            .unwrap();
        assert!(first.changed && first.backup_path.is_none());
        assert_eq!(first.project.health, ProjectHealth::Healthy);
        assert_eq!(
            (first.project.id, first.project.name.as_str()),
            (id, "notes")
        );
        assert_eq!(f.all("notes").await.len(), 1);

        let again = f
            .recover("notes", RecoveryAction::InitProjectConfig)
            .await
            .unwrap();
        assert!(!again.changed);
    }

    #[tokio::test]
    async fn a_config_that_appeared_in_the_meantime_is_loaded_and_not_changed() {
        let f = Fixture::new().await;
        fs::create_dir(f.path("notes")).unwrap();
        f.engine.refresh_all().await.unwrap();
        f.write("notes/config.yaml", "name: Mine # comment\n");
        let outcome = f
            .recover("notes", RecoveryAction::InitProjectConfig)
            .await
            .unwrap();
        assert!(!outcome.changed);
        assert_eq!(outcome.project.name, "Mine");
        let config = f.read("notes/config.yaml");
        assert!(config.starts_with("id: "), "{config}");
        assert!(config.ends_with("\nname: Mine # comment\n"), "{config}");

        f.write("notes/config.yaml", "name: ''\n");
        assert!(matches!(
            f.recover("notes", RecoveryAction::InitProjectConfig).await,
            Err(EngineError::ProjectUnhealthy { .. })
        ));
        assert_eq!(f.read("notes/config.yaml"), "name: ''\n");
    }

    #[tokio::test]
    async fn a_rebuild_keeps_the_old_file_and_changes_no_document() {
        let f = Fixture::new().await;
        f.write_project("made");
        let garbage = "garbage ".repeat(500);
        f.write("made/knowledge.db", &garbage);
        f.engine.refresh_all().await.unwrap();
        let id = f.summary("made").await.id;
        let files = ["config.yaml", "_index.md", "plain.md", "sub/fixed.md"];
        let read_all = || files.map(|file| f.read(&format!("made/{file}")));
        let before = read_all();

        let outcome = f
            .recover("made", RecoveryAction::RebuildProjectDb)
            .await
            .unwrap();
        assert!(outcome.changed);
        assert_eq!(outcome.project.health, ProjectHealth::Healthy);
        assert_eq!(outcome.project.id, id);
        assert_eq!(outcome.project.order, ["plain.md", "sub"]);
        assert_eq!(f.read(&outcome.backup_path.unwrap()), garbage);
        assert_eq!(read_all(), before);
        assert_eq!(f.ids("made").await["sub/fixed.md"], FIXED_ID);
        f.assert_consistent("made").await;

        // A double click.
        let again = f
            .recover("made", RecoveryAction::RebuildProjectDb)
            .await
            .unwrap();
        assert!(!again.changed && again.backup_path.is_none());
        assert_eq!(f.backups("made").len(), 1);
    }

    #[tokio::test]
    async fn a_rebuild_keeps_the_ids_that_are_still_readable() {
        for (damage, kept, lost) in [
            ("DROP TABLE documents", "sub", ""),
            ("DROP TABLE subprojects", "plain.md", "sub"),
            ("DELETE FROM project_parameters", "sub", ""),
        ] {
            let f = Fixture::new().await;
            f.write_project("made");
            f.engine.refresh_all().await.unwrap();
            let before = f.ids("made").await;
            f.db("made").execute_batch(damage).unwrap();
            let projects = f.engine.refresh_all().await.unwrap();
            let made = projects.iter().find(|p| p.slug == "made").unwrap();
            assert_eq!(made.issues[0].actions, [RecoveryAction::RebuildProjectDb]);

            f.recover("made", RecoveryAction::RebuildProjectDb)
                .await
                .unwrap();
            let after = f.ids("made").await;
            assert_eq!(after[kept], before[kept], "{damage}");
            assert_eq!(after["sub/fixed.md"], FIXED_ID, "{damage}");
            if lost.is_empty() {
                assert_eq!(after, before, "{damage}");
            } else {
                assert_ne!(after[lost], before[lost], "{damage}");
            }
        }
    }

    #[tokio::test]
    async fn files_win_over_the_old_rows_in_a_rebuild() {
        let f = Fixture::new().await;
        f.write_project("made");
        f.write("made/deleted.md", "deleted");
        f.engine.refresh_all().await.unwrap();
        let before = f.ids("made").await;
        f.db("made")
            .execute_batch("DROP TABLE subprojects")
            .unwrap();
        fs::remove_file(f.path("made/deleted.md")).unwrap();
        fs::rename(f.path("made/plain.md"), f.path("made/renamed.md")).unwrap();
        f.engine.refresh_all().await.unwrap();

        f.recover("made", RecoveryAction::RebuildProjectDb)
            .await
            .unwrap();
        let after = f.ids("made").await;
        assert_eq!(after["renamed.md"], before["plain.md"]);
        assert!(!after.contains_key("deleted.md") && !after.contains_key("plain.md"));
        f.assert_consistent("made").await;
    }

    #[tokio::test]
    async fn an_unavailable_database_is_never_rebuilt() {
        let f = Fixture::new().await;
        f.write_project("made");
        f.engine.refresh_all().await.unwrap();
        let set_version = |version: &str| {
            f.db("made")
                .execute("UPDATE project_parameters SET value = ?1", [version])
                .unwrap();
        };
        let before = f.ids("made").await;
        set_version("99");
        assert!(matches!(
            f.recover("made", RecoveryAction::RebuildProjectDb).await,
            Err(EngineError::ProjectUnhealthy { .. })
        ));
        assert!(f.backups("made").is_empty());

        set_version(&crate::db::CURRENT_SCHEMA_VERSION.to_string());
        f.engine.refresh_all().await.unwrap();
        assert_eq!(f.ids("made").await, before);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_rebuild_leaves_the_original_files() {
        use std::os::unix::fs::PermissionsExt;

        let f = Fixture::new().await;
        f.write_project("made");
        f.write("made/knowledge.db", &"garbage ".repeat(500));
        f.engine.refresh_all().await.unwrap();
        let before = (f.names("made"), f.read("made/knowledge.db"));
        let set_mode = |mode| {
            fs::set_permissions(f.path("made"), fs::Permissions::from_mode(mode)).unwrap();
        };
        set_mode(0o555);
        let result = f.recover("made", RecoveryAction::RebuildProjectDb).await;
        set_mode(0o755);

        assert!(matches!(result, Err(EngineError::IoPath { .. })));
        assert_eq!((f.names("made"), f.read("made/knowledge.db")), before);
        let made = f.summary("made").await;
        assert_eq!(made.issues[0].actions, [RecoveryAction::RebuildProjectDb]);
        f.create("a.md", "other projects still work").await;
    }

    #[tokio::test]
    async fn a_database_in_use_is_not_rebuilt() {
        let f = Fixture::new().await;
        let running = f.engine.get_project_handle("proj").await.unwrap();
        f.db("proj").execute_batch("DROP TABLE documents").unwrap();
        let rebuild = f.recover("proj", RecoveryAction::RebuildProjectDb).await;
        assert!(matches!(rebuild, Err(EngineError::DatabaseUnavailable(_))));
        assert!(f.backups("proj").is_empty());
        let project = f.summary("proj").await;
        assert_eq!(
            project.issues[0].actions,
            [RecoveryAction::RebuildProjectDb]
        );

        drop(running);
        f.recover("proj", RecoveryAction::RebuildProjectDb)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_database_in_use_is_not_deleted() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "x").await;
        let running = f.engine.get_project_handle("proj").await.unwrap();
        let deleted = f.engine.delete_project("proj").await;
        assert!(matches!(deleted, Err(EngineError::DatabaseUnavailable(_))));
        assert!(!f.path(".trash").exists());
        // The project is usable again, and shares the lock with the request that still runs.
        assert_eq!(f.all("proj").await[0].id, doc.id);
        let current = f.engine.get_project_handle("proj").await.unwrap();
        assert!(Arc::ptr_eq(&running.write_lock, &current.write_lock));
    }

    #[tokio::test]
    async fn a_save_that_waits_for_a_rebuild_does_not_write() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "old").await;
        f.db("proj").execute_batch("DROP TABLE documents").unwrap();
        let before = f.read("proj/a.md");
        let handle = f.engine.get_project_handle("proj").await.unwrap();
        let busy = Arc::clone(&handle.write_lock).lock_owned().await;
        drop(handle);
        let (rebuild, save, ()) = tokio::join!(
            f.recover("proj", RecoveryAction::RebuildProjectDb),
            f.engine.update_document("proj", &doc.id, "new", None, ""),
            async { drop(busy) },
        );
        assert!(rebuild.unwrap().changed);
        assert!(matches!(save, Err(EngineError::ProjectUnhealthy { .. })));
        assert_eq!(f.read("proj/a.md"), before);
        assert_eq!(f.all("proj").await[0].id, doc.id);
    }

    #[tokio::test]
    async fn damage_of_a_loaded_project_is_shown_and_a_rescan_offers_the_rebuild() {
        let f = Fixture::new().await;
        f.write_project("made");
        f.engine.refresh_all().await.unwrap();
        f.db("made").execute_batch("DROP TABLE documents").unwrap();

        let err = f.engine.get_project_summary("made").await.unwrap_err();
        assert!(matches!(err, EngineError::DatabaseCorruption(_)));
        assert!(err.to_string().contains("Click Rescan"), "{err}");
        let listed = f.engine.list_project_summaries().await;
        assert_eq!(listed.len(), 2);
        assert!(listed.iter().all(|p| p.issues.is_empty()));
        f.create("a.md", "other projects still work").await;

        f.engine.refresh_all().await.unwrap();
        let made = f.summary("made").await;
        assert_eq!(made.issues[0].actions, [RecoveryAction::RebuildProjectDb]);
        assert!(made.issues[0].message.contains("missing table 'documents'"));
    }

    #[tokio::test]
    async fn a_missing_subproject_can_be_restored_with_its_parents() {
        let f = Fixture::new().await;
        f.write(
            "proj/config.yaml",
            "name: P\nsubprojects:\n  a/b:\n    name: Inner\n",
        );
        let outcome = f.recover("proj", restore("a/b")).await.unwrap();
        assert!(outcome.changed);
        assert_eq!(outcome.project.health, ProjectHealth::Healthy);
        assert!(f.path("proj/a/b").is_dir());
        assert_eq!(f.subproject("a/b").await.name, "Inner");
        assert!(!f.recover("proj", restore("a/b")).await.unwrap().changed);
        assert!(!f.recover("proj", restore("other")).await.unwrap().changed);
        assert!(!f.path("proj/other").exists());
    }

    #[tokio::test]
    async fn a_missing_subproject_can_be_removed_from_the_config() {
        let f = Fixture::new().await;
        let config = "name: P\nembeddings:\n  model: custom\nsubprojects:\n  gone:\n    name: G\n  gone/deep:\n    name: D\n";
        f.write("proj/config.yaml", config);
        f.engine.refresh_all().await.unwrap();
        // This edit is newer than the last scan.
        f.write("proj/config.yaml", &config.replace("name: P", "name: Q"));

        let outcome = f.recover("proj", remove("gone")).await.unwrap();
        assert!(outcome.changed);
        assert_eq!(outcome.project.name, "Q");
        let left: Vec<_> = outcome.project.issues.iter().map(|i| &i.actions).collect();
        assert_eq!(left, [&vec![restore("gone/deep"), remove("gone/deep")]]);
        let config = load_project_config(&f.path("proj")).unwrap();
        assert_eq!(config.embeddings.unwrap().model, "custom");
    }

    #[tokio::test]
    async fn create_folder_reports_a_file_that_appeared_in_the_way() {
        let f = Fixture::new().await;
        f.write(
            "proj/config.yaml",
            "name: P\nsubprojects:\n  a/b:\n    name: B\n",
        );
        f.engine.refresh_all().await.unwrap();
        f.write("proj/a", "a file");
        let err = f.recover("proj", restore("a/b")).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "Already exists: 'a' already exists in the directory 'proj'"
        );
        assert_eq!(f.read("proj/a"), "a file");
        assert_eq!(f.summary("proj").await.issues[0].actions, [remove("a/b")]);
    }

    #[tokio::test]
    async fn no_repair_brings_back_a_deleted_project() {
        for action in [
            RecoveryAction::InitProjectConfig,
            RecoveryAction::RebuildProjectDb,
            restore("a"),
            remove("a"),
        ] {
            let f = Fixture::new().await;
            fs::remove_dir_all(f.path("proj")).unwrap();
            assert!(matches!(
                f.recover("proj", action).await,
                Err(EngineError::ProjectNotFound(_))
            ));
            assert!(!f.path("proj").exists());
            assert!(f.engine.list_project_summaries().await.is_empty());
        }
    }

    #[tokio::test]
    async fn a_deleted_project_can_be_moved_back() {
        let f = Fixture::new().await;
        f.write_project("made");
        f.engine.refresh_all().await.unwrap();
        let (id, ids) = (f.summary("made").await.id, f.ids("made").await);

        let trash_path = f.engine.delete_project("made").await.unwrap();
        assert!(trash_path.starts_with(".trash/") && trash_path.ends_with("/made"));
        assert!(!f.path("made").exists());
        assert_eq!(f.read(&format!("{trash_path}/plain.md")), "plain\n");
        assert!(matches!(
            f.engine
                .update_document("made", &ids["plain.md"], "late", None, "")
                .await,
            Err(EngineError::ProjectNotFound(_))
        ));
        assert!(matches!(
            f.engine.delete_project("made").await,
            Err(EngineError::ProjectNotFound(_))
        ));
        let slugs = |list: Vec<DiscoveredProjectSummary>| -> Vec<String> {
            list.into_iter().map(|p| p.slug).collect()
        };
        assert_eq!(slugs(f.engine.refresh_all().await.unwrap()), ["proj"]);

        fs::rename(f.path(&trash_path), f.path("made")).unwrap();
        f.engine.refresh_all().await.unwrap();
        assert_eq!(f.summary("made").await.id, id);
        assert_eq!(f.ids("made").await, ids);
    }

    #[tokio::test]
    async fn broken_projects_can_be_deleted() {
        let f = Fixture::new().await;
        f.write("no-config/a.md", "x");
        f.write_project("corrupt");
        f.write("corrupt/knowledge.db", &"garbage ".repeat(500));
        f.engine.refresh_all().await.unwrap();
        for (slug, file) in [("no-config", "a.md"), ("corrupt", "plain.md")] {
            let trash_path = f.engine.delete_project(slug).await.unwrap();
            assert!(f.path(&trash_path).join(file).exists());
            assert!(!f.path(slug).exists());
        }
    }

    #[tokio::test]
    async fn a_failed_delete_leaves_the_project_usable() {
        let f = Fixture::new().await;
        let doc = f.create("sub/a.md", "x").await;
        f.write(".trash", "a file is in the way");
        assert!(f.engine.delete_project("proj").await.is_err());
        let sub = f.subproject("sub").await.id;
        assert!(f.engine.delete_subproject("proj", &sub).await.is_err());
        assert_eq!(f.all("proj").await[0].id, doc.id);
        f.engine
            .update_document("proj", &doc.id, "still works", None, "")
            .await
            .unwrap();
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn deleting_a_subproject_forgets_it_and_everything_inside() {
        let f = Fixture::new().await;
        for path in ["billing", "billing/deep", "billing-old"] {
            f.engine
                .create_subproject("proj", path, Some(format!("Name of {path}")))
                .await
                .unwrap();
        }
        let gone = f.create("billing/deep/a.md", "x").await;
        f.create("billing-old/b.md", "x").await;
        f.create("billing.md", "x").await;
        f.write(
            "proj/_index.md",
            "- billing-old/\n- billing/\n- billing.md\n- billing/deep/\n",
        );
        f.engine.refresh_all().await.unwrap();
        let before = f.ids("proj").await;

        let deep = f.subproject("billing/deep").await;
        let billing = f.subproject("billing").await;
        assert_eq!(deep.parent_id.as_deref(), Some(billing.id.as_str()));
        let (trash_path, parent) = f
            .engine
            .delete_subproject("proj", &billing.id)
            .await
            .unwrap();
        assert_eq!(parent, None);
        assert!(trash_path.ends_with("/proj/billing"), "{trash_path}");
        assert!(f.path(&trash_path).join("deep/a.md").exists());

        let mut expected = before;
        expected.retain(|path, _| !path.starts_with("billing/") && path != "billing");
        assert_eq!(f.ids("proj").await, expected);
        assert_eq!(f.read("proj/_index.md"), "- billing-old/\n- billing.md\n");
        let config = load_project_config(&f.path("proj")).unwrap();
        assert_eq!(
            config.subprojects.keys().collect::<Vec<_>>(),
            ["billing-old"]
        );
        assert_eq!(f.summary("proj").await.health, ProjectHealth::Healthy);

        // A document that was open in an editor.
        assert!(matches!(
            f.engine
                .update_document("proj", &gone.id, "late", None, "")
                .await,
            Err(EngineError::DocumentNotFound(_))
        ));
        assert!(!f.path("proj/billing").exists());
        assert!(matches!(
            f.engine.delete_subproject("proj", &billing.id).await,
            Err(EngineError::SubprojectNotFound(_))
        ));
    }

    #[tokio::test]
    async fn a_name_that_only_the_index_knows_asks_for_a_rescan() {
        let f = Fixture::new().await;
        f.create("sub/a.md", "x").await;
        let message = async || {
            let err = f.engine.create_document("proj", "sub/a.md", "y").await;
            err.unwrap_err().to_string()
        };
        let taken = "Already exists: 'a.md' already exists in the directory 'proj/sub'";
        assert_eq!(message().await, taken);
        fs::remove_file(f.path("proj/sub/a.md")).unwrap();
        assert_eq!(
            message().await,
            format!("{taken}. The file is no longer on disk. Click Rescan and try again.")
        );
    }

    #[tokio::test]
    async fn a_new_project_does_not_take_over_a_deleted_one() {
        let f = Fixture::new().await;
        let old = f.summary("proj").await.id;
        let trash_path = f.engine.delete_project("proj").await.unwrap();
        let new = f.engine.create_project("proj", "New", None).await.unwrap();
        assert_ne!(new.id, old);

        // The old folder comes back under a free name and keeps its links.
        fs::rename(f.path(&trash_path), f.path("restored")).unwrap();
        f.engine.refresh_all().await.unwrap();
        assert_eq!(
            f.engine.resolve_project_slug(&old).await.unwrap(),
            "restored"
        );
        assert_eq!(
            f.engine.resolve_project_slug(&new.id).await.unwrap(),
            "proj"
        );
    }

    #[tokio::test]
    async fn a_repair_works_without_the_global_db() {
        let f = Fixture::new().await;
        let id = f.summary("proj").await.id;
        f.write(
            "proj/config.yaml",
            &format!("id: {id}\nname: P\nsubprojects:\n  a:\n    name: A\n"),
        );
        Connection::open(f.path("global.db"))
            .unwrap()
            .execute_batch("DROP TABLE projects")
            .unwrap();
        let outcome = f.recover("proj", restore("a")).await.unwrap();
        assert!(outcome.changed);
        assert_eq!(outcome.project.id, id);
        assert_eq!(f.engine.resolve_project_slug(&id).await.unwrap(), "proj");
    }

    #[tokio::test]
    async fn a_rebuild_keeps_the_old_timestamps() {
        let f = Fixture::new().await;
        f.write_project("made");
        f.engine.refresh_all().await.unwrap();
        let (created, updated) = ("2020-01-01T00:00:00.000Z", "2021-01-01T00:00:00.000Z");
        let db = f.db("made");
        db.execute(
            "UPDATE documents SET created_at = ?1, updated_at = ?2",
            [created, updated],
        )
        .unwrap();
        db.execute_batch("DROP TABLE subprojects").unwrap();
        drop(db);
        f.engine.refresh_all().await.unwrap();
        f.recover("made", RecoveryAction::RebuildProjectDb)
            .await
            .unwrap();
        for doc in f.all("made").await {
            assert_eq!(
                (doc.created_at.as_str(), doc.updated_at.as_str()),
                (created, updated)
            );
        }
    }

    #[tokio::test]
    async fn a_subproject_is_deleted_even_if_the_config_cannot_be_cleaned() {
        let f = Fixture::new().await;
        f.create("sub/a.md", "x").await;
        let sub = f.subproject("sub").await.id;
        f.write("proj/config.yaml", "name: [\n");
        let (trash_path, _) = f.engine.delete_subproject("proj", &sub).await.unwrap();
        assert!(f.path(&trash_path).join("a.md").exists());
        assert!(!f.path("proj/sub").exists());
        assert_eq!(f.read("proj/config.yaml"), "name: [\n");
        let project = f.summary("proj").await;
        assert_eq!(
            project.issues[0].code,
            HealthIssueCode::InvalidProjectConfig
        );
    }
}
