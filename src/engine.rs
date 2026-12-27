use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use rusqlite::{Connection, params};
use tokio::sync::{Mutex, OwnedMutexGuard, RwLock};

use crate::{
    config::{
        ProjectConfig, RootConfig, SubprojectConfig, load_or_create_root_config,
        load_project_config, load_root_config, save_project_config,
    },
    db::{ensure_project_id, open_global_db, utc_now_rfc3339},
    discovery::{
        DiscoveredProject, DiscoveredProjectSummary, HealthIssue, ProjectHandle, ProjectHealth,
        SubprojectInfo, discover_all, discover_project, list_subprojects_from_db,
        sync_subprojects_table, walk_subprojects,
    },
    document::{
        DocumentRecord, DocumentWithContent, DocumentWriteResult, create_document as doc_create,
        delete_document as doc_delete, list_documents as doc_list, move_document as doc_move,
        read_document as doc_read, rename_document as doc_rename, resolve_document_row,
        update_document as doc_update,
    },
    error::{EngineError, Result},
    ordering::{
        load_order, ordered_children, read_index_file, with_document_moved, with_folder_order,
        write_index_file,
    },
    path::{RelPath, ensure_within_root, validate_project_slug},
};

pub struct KnowledgeEngine {
    data_dir: PathBuf,
    global_db: Mutex<Connection>,
    root_config: RwLock<RootConfig>,
    projects: RwLock<BTreeMap<String, DiscoveredProject>>,
    slug_to_id: RwLock<BTreeMap<String, String>>,
    id_to_slug: RwLock<BTreeMap<String, String>>,
}

/// Replaces a project after a scan. The write lock moves to the new handle, because a change that
/// started with the old one may still be running.
fn replace_project(
    projects: &mut BTreeMap<String, DiscoveredProject>,
    mut refreshed: DiscoveredProject,
) {
    if let Some(old) = projects
        .get(&refreshed.slug)
        .and_then(|p| p.handle.as_ref())
        && let Some(new) = refreshed.handle.as_mut().and_then(Arc::get_mut)
    {
        new.write_lock = Arc::clone(&old.write_lock);
    }
    projects.insert(refreshed.slug.clone(), refreshed);
}

fn sync_project_registry(
    global_conn: &Connection,
    projects: &BTreeMap<String, DiscoveredProject>,
) -> Result<(BTreeMap<String, String>, BTreeMap<String, String>)> {
    let mut slug_to_id = BTreeMap::new();
    let mut id_to_slug = BTreeMap::new();
    for p in projects.values() {
        let id = ensure_project_id(global_conn, &p.slug, &p.name)?;
        slug_to_id.insert(p.slug.clone(), id.clone());
        id_to_slug.insert(id, p.slug.clone());
    }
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
        let (slug_to_id, id_to_slug) = sync_project_registry(&global_conn, &projects)?;

        Ok((
            Self {
                data_dir: abs_dir,
                global_db: Mutex::new(global_conn),
                root_config: RwLock::new(root_config),
                projects: RwLock::new(projects),
                slug_to_id: RwLock::new(slug_to_id),
                id_to_slug: RwLock::new(id_to_slug),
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

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub async fn root_config(&self) -> RootConfig {
        self.root_config.read().await.clone()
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

    pub async fn refresh_all(&self) -> Result<Vec<DiscoveredProjectSummary>> {
        let new_root_cfg = load_root_config(&self.data_dir)?;
        let new_projects = discover_all(&self.data_dir, &new_root_cfg)?;
        let (new_slug_to_id, new_id_to_slug) = {
            let global_conn = self.global_db.lock().await;
            sync_project_registry(&global_conn, &new_projects)?
        };
        {
            *self.root_config.write().await = new_root_cfg;
        }
        {
            let mut projects = self.projects.write().await;
            projects.retain(|slug, _| new_projects.contains_key(slug));
            for refreshed in new_projects.into_values() {
                replace_project(&mut projects, refreshed);
            }
        }
        {
            *self.slug_to_id.write().await = new_slug_to_id;
            *self.id_to_slug.write().await = new_id_to_slug;
        }
        Ok(self.list_project_summaries().await)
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
                Some(h) => {
                    let conn = h.conn.lock().await;
                    let count: usize = conn
                        .query_row("SELECT COUNT(*) FROM documents", [], |r| r.get::<_, i64>(0))
                        .unwrap_or(0)
                        .max(0) as usize;
                    let subs = list_subprojects_from_db(&conn).unwrap_or_default();
                    (count, subs, load_order(&h.root_dir))
                }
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
        out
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
            Some(h) => {
                let conn = h.conn.lock().await;
                let count: usize = conn
                    .query_row("SELECT COUNT(*) FROM documents", [], |r| r.get::<_, i64>(0))
                    .unwrap_or(0)
                    .max(0) as usize;
                let subs = list_subprojects_from_db(&conn).unwrap_or_default();
                (count, subs, load_order(&h.root_dir))
            }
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

    async fn rescan_project(&self, handle: &ProjectHandle) {
        let root_cfg = self.root_config.read().await.clone();
        let refreshed = discover_project(&root_cfg, &handle.root_dir, &handle.slug);
        replace_project(&mut *self.projects.write().await, refreshed);
    }

    pub async fn get_project_config(&self, slug: &str) -> Result<ProjectConfig> {
        let handle = self.get_project_handle(slug).await?;
        Ok(handle.config.clone())
    }

    pub async fn list_subprojects(&self, slug: &str) -> Result<Vec<SubprojectInfo>> {
        let handle = self.get_project_handle(slug).await?;
        let conn = handle.conn.lock().await;
        list_subprojects_from_db(&conn)
    }

    pub async fn get_subproject(&self, slug: &str, subproject_id: &str) -> Result<SubprojectInfo> {
        let handle = self.get_project_handle(slug).await?;
        let conn = handle.conn.lock().await;
        find_subproject(&conn, subproject_id)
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

        let profile = default_confluence_profile
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());

        let project_dir = self.data_dir.join(slug);
        validate_new_project_dir(&project_dir, slug)?;

        std::fs::create_dir(&project_dir)
            .map_err(|e| EngineError::io_path(project_dir.display().to_string(), e))?;

        let cfg = ProjectConfig {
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
            ensure_project_id(&global_conn, &discovered.slug, &discovered.name)?
        };
        {
            self.projects
                .write()
                .await
                .insert(slug.to_string(), discovered);
            self.slug_to_id
                .write()
                .await
                .insert(slug.to_string(), id.clone());
            self.id_to_slug.write().await.insert(id, slug.to_string());
        }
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
        validate_new_subproject_dir(&target_dir, &rel, project_slug)?;

        std::fs::create_dir_all(&target_dir)
            .map_err(|e| EngineError::io_path(target_dir.display().to_string(), e))?;

        let trimmed_name = display_name
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty());

        {
            let mut conn = handle.conn.lock().await;
            let on_disk = walk_subprojects(&handle.root_dir);
            sync_subprojects_table(&mut conn, &on_disk, &config)?;
        }

        if let Some(name) = trimmed_name {
            config
                .subprojects
                .insert(rel.as_str().to_string(), SubprojectConfig { name });
            save_project_config(&handle.root_dir, &config)?;
            self.rescan_project(&handle).await;
        }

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
        let rel_path = {
            let conn = handle.conn.lock().await;
            let rel_path = find_subproject(&conn, subproject_id)?.relative_path;
            conn.execute(
                "UPDATE subprojects SET name = ?1, updated_at = ?2 WHERE id = ?3",
                params![trimmed, utc_now_rfc3339(), subproject_id],
            )?;
            rel_path
        };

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

        // Preserve existing embeddings override if caller omitted it.
        if updated.embeddings.is_none() {
            updated.embeddings = load_project_config(&handle.root_dir)?.embeddings;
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
        ensure_project_id(&global_conn, &handle.slug, &config.name)?;
        Ok(())
    }

    pub async fn list_documents(
        &self,
        project_slug: &str,
        subproject_id: Option<&str>,
        recursive: bool,
    ) -> Result<Vec<DocumentRecord>> {
        let handle = self.get_project_handle(project_slug).await?;
        let conn = handle.conn.lock().await;
        if let Some(id) = subproject_id {
            find_subproject(&conn, id)?;
        }
        doc_list(&conn, subproject_id, recursive)
    }

    pub async fn read_document(
        &self,
        project_slug: &str,
        doc_ref: &str,
    ) -> Result<DocumentWithContent> {
        let handle = self.get_project_handle(project_slug).await?;
        let conn = handle.conn.lock().await;
        doc_read(&handle.root_dir, &conn, doc_ref)
    }

    pub async fn create_document(
        &self,
        project_slug: &str,
        rel_path: &str,
        content: &str,
    ) -> Result<DocumentWriteResult> {
        let (handle, _write_guard) = self.lock_project(project_slug).await?;
        let mut conn = handle.conn.lock().await;
        doc_create(
            &handle.root_dir,
            &mut conn,
            &handle.config,
            rel_path,
            content,
        )
    }

    pub async fn update_document(
        &self,
        project_slug: &str,
        doc_ref: &str,
        content: &str,
    ) -> Result<DocumentWriteResult> {
        let (handle, _write_guard) = self.lock_project(project_slug).await?;
        let mut conn = handle.conn.lock().await;
        doc_update(&handle.root_dir, &mut conn, doc_ref, content)
    }

    pub async fn rename_document(
        &self,
        project_slug: &str,
        doc_ref: &str,
        new_title: &str,
    ) -> Result<DocumentRecord> {
        let (handle, _write_guard) = self.lock_project(project_slug).await?;
        let mut conn = handle.conn.lock().await;
        let old_rel_path = resolve_document_row(&conn, doc_ref)?.rel_path;
        let renamed = doc_rename(
            &handle.root_dir,
            &mut conn,
            &handle.config,
            doc_ref,
            new_title,
        )?;
        sync_order_after_move(&handle.root_dir, &old_rel_path, Some(&renamed.rel_path));
        Ok(renamed)
    }

    pub async fn move_document(
        &self,
        project_slug: &str,
        doc_ref: &str,
        new_rel_path: &str,
    ) -> Result<DocumentRecord> {
        let (handle, _write_guard) = self.lock_project(project_slug).await?;
        let mut conn = handle.conn.lock().await;
        let old_rel_path = resolve_document_row(&conn, doc_ref)?.rel_path;
        let moved = doc_move(
            &handle.root_dir,
            &mut conn,
            &handle.config,
            doc_ref,
            new_rel_path,
        )?;
        sync_order_after_move(&handle.root_dir, &old_rel_path, Some(&moved.rel_path));
        Ok(moved)
    }

    pub async fn move_document_across_projects(
        &self,
        source_project_slug: &str,
        doc_ref: &str,
        target_project_slug: &str,
        new_rel_path: &str,
    ) -> Result<DocumentRecord> {
        if source_project_slug == target_project_slug {
            return self
                .move_document(source_project_slug, doc_ref, new_rel_path)
                .await;
        }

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

        let source_doc = {
            let src_conn = src_handle.conn.lock().await;
            doc_read(&src_handle.root_dir, &src_conn, doc_ref)?
        };

        let created = {
            let mut dst_conn = dst_handle.conn.lock().await;
            doc_create(
                &dst_handle.root_dir,
                &mut dst_conn,
                &dst_handle.config,
                new_rel_path,
                &source_doc.content,
            )?
        };

        let delete_result = {
            let mut src_conn = src_handle.conn.lock().await;
            doc_delete(&src_handle.root_dir, &mut src_conn, &source_doc.id)
        };

        if let Err(err) = delete_result {
            let mut dst_conn = dst_handle.conn.lock().await;
            let _ = doc_delete(&dst_handle.root_dir, &mut dst_conn, &created.id);
            return Err(err);
        }
        sync_order_after_move(&src_handle.root_dir, &source_doc.rel_path, None);

        Ok(DocumentRecord {
            id: created.id,
            subproject_id: created.subproject_id,
            rel_path: created.rel_path,
            title: created.title,
            tags: created.tags,
            hash: created.hash,
            created_at: created.created_at,
            updated_at: created.updated_at,
        })
    }

    pub async fn delete_document(
        &self,
        project_slug: &str,
        doc_ref: &str,
    ) -> Result<DocumentRecord> {
        let (handle, _write_guard) = self.lock_project(project_slug).await?;
        let mut conn = handle.conn.lock().await;
        let deleted = doc_delete(&handle.root_dir, &mut conn, doc_ref)?;
        sync_order_after_move(&handle.root_dir, &deleted.rel_path, None);
        Ok(deleted)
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
        let conn = handle.conn.lock().await;
        let subprojects = list_subprojects_from_db(&conn)?;
        let parent_path = match parent {
            Some(id) => Some(find_subproject(&conn, id)?.relative_path),
            None => None,
        };
        let docs = doc_list(&conn, parent, false)?;

        let entries = ordered_children(parent, &subprojects, &docs, paths);
        let current = read_index_file(&handle.root_dir)?;
        write_index_file(
            &handle.root_dir,
            &with_folder_order(&current, parent_path.as_deref(), &entries),
        )?;
        Ok(entries.iter().map(|e| e.path().to_string()).collect())
    }
}

/// The document change is already on disk, so a failure here is logged instead of returned.
fn sync_order_after_move(project_root: &Path, old: &str, new: Option<&str>) {
    let result =
        read_index_file(project_root).and_then(|text| match with_document_moved(&text, old, new) {
            Some(updated) => write_index_file(project_root, &updated),
            None => Ok(()),
        });
    if let Err(err) = result {
        tracing::warn!(error = %err, path = old, "failed to update index file");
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
        return Err(EngineError::AlreadyExists(format!(
            "project directory '{slug}' already exists"
        )));
    }
    Ok(())
}

fn validate_new_subproject_dir(target_dir: &Path, rel: &RelPath, project_slug: &str) -> Result<()> {
    let rel_path = rel.as_str();
    if target_dir.exists() {
        return Err(EngineError::AlreadyExists(format!(
            "subproject '{rel_path}' already exists in project '{project_slug}'"
        )));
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
mod tests {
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

        engine.move_document("proj", "b.md", "z.md").await.unwrap();
        engine.delete_document("proj", "a.md").await.unwrap();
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

    struct Fixture {
        dir: tempfile::TempDir,
        engine: KnowledgeEngine,
    }

    impl Fixture {
        async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let (engine, _) = KnowledgeEngine::open(dir.path().to_path_buf()).unwrap();
            engine.create_project("proj", "Proj", None).await.unwrap();
            Self { dir, engine }
        }

        fn path(&self, rel: &str) -> PathBuf {
            self.dir.path().join(rel)
        }

        fn read(&self, rel: &str) -> String {
            fs::read_to_string(self.path(rel)).unwrap()
        }

        async fn create(&self, path: &str, content: &str) -> DocumentWriteResult {
            self.engine
                .create_document("proj", path, content)
                .await
                .unwrap()
        }

        async fn all(&self, project: &str) -> Vec<DocumentRecord> {
            self.engine
                .list_documents(project, None, true)
                .await
                .unwrap()
        }

        async fn subproject(&self, path: &str) -> SubprojectInfo {
            let subs = self.engine.list_subprojects("proj").await.unwrap();
            subs.into_iter().find(|s| s.relative_path == path).unwrap()
        }

        /// Compares the stored rows with the files, because the two must never drift apart.
        async fn assert_consistent(&self, project: &str) {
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
        for line in [
            format!("id: {}\n", doc.id),
            format!("created_at: {}\n", doc.created_at),
            format!("updated_at: {}\n", doc.updated_at),
        ] {
            assert!(text.contains(&line), "{text}");
        }
        assert!(!text.contains("title:"), "{text}");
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
        assert_eq!(copy.created_at, first.created_at);
        assert!(!f.read("proj/b.md").contains(&first.id));

        f.create("c.md", "---\nid: my-key\n---\n").await;
        assert!(f.read("proj/c.md").contains("id: my-key\n"));
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn update_changes_only_the_updated_at_line() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "x").await;
        let content = "---\n# mine\nconfluence_page_id: 0012\nupdated_at: 2020-01-01T00:00:00.001Z\ntitle: T\ntags: [one, one, two]\n---\nnew\n";
        let updated = f
            .engine
            .update_document("proj", &doc.id, content)
            .await
            .unwrap();
        assert!(updated.changed);
        assert_eq!((updated.id, updated.title.as_str()), (doc.id.clone(), "T"));
        assert_eq!(updated.tags, ["one", "two"]);
        let saved = f.read("proj/a.md");
        assert_eq!(
            saved,
            content.replace("2020-01-01T00:00:00.001Z", &updated.updated_at)
        );
        f.assert_consistent("proj").await;

        let again = f
            .engine
            .update_document("proj", &doc.id, &saved)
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
            .update_document("proj", &doc.id, "---\nk: 1\n---\r\ntwo\r\n")
            .await
            .unwrap();
        assert!(!f.read("proj/a.md").contains('\r'));

        fs::write(f.path("proj/a.md"), "outside\r\n").unwrap();
        f.engine.refresh_all().await.unwrap();
        assert_eq!(f.read("proj/a.md"), "outside\r\n");
        f.engine
            .move_document("proj", &doc.id, "b.md")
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
            .rename_document("proj", &plain.id, " New name.md ")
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
            .rename_document("proj", &titled.id, "Fresh")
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
                .rename_document("proj", &doc.id, title)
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
                    .rename_document("proj", &doc.id, bad)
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
            f.engine.rename_document("proj", &doc.id, "taken").await,
            Err(EngineError::AlreadyExists(_))
        ));
        assert!(matches!(
            f.engine.rename_document("proj", &broken.id, "x/y").await,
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
            .move_document("proj", &titled.id, "new/deep/z.md")
            .await
            .unwrap();
        assert_eq!((moved.id, moved.title.as_str()), (titled.id, "Fixed"));
        assert_eq!(moved.subproject_id, Some(f.subproject("new/deep").await.id));
        let moved = f
            .engine
            .move_document("proj", &plain.id, "B.md")
            .await
            .unwrap();
        assert_eq!(
            (moved.id.as_str(), moved.title.as_str()),
            (plain.id.as_str(), "B")
        );
        assert!(!f.path("proj/a.md").exists());

        assert!(matches!(
            f.engine.move_document("proj", &plain.id, "taken.md").await,
            Err(EngineError::AlreadyExists(_))
        ));
        assert!(
            f.engine
                .move_document("proj", &plain.id, "../x.md")
                .await
                .is_err()
        );
        assert!(
            f.engine
                .move_document("proj", &plain.id, "x.txt")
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
            .rename_document("proj", &doc.id, "école")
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
        f.engine.delete_document("proj", &doc.id).await.unwrap();
        assert!(!f.path("proj/a.md").exists());
        assert!(f.all("proj").await.is_empty());
        assert!(matches!(
            f.engine.delete_document("proj", &doc.id).await,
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
            .move_document_across_projects("proj", &doc.id, "other", "taken.md")
            .await;
        assert!(matches!(conflict, Err(EngineError::AlreadyExists(_))));
        assert_eq!(f.read("proj/a.md"), source);

        let moved = f
            .engine
            .move_document_across_projects("proj", &doc.id, "other", "sub/a.md")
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
                assert!(!issue.message.is_empty() && !issue.manual_hint.is_empty());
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
}
