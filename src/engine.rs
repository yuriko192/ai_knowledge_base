use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use rusqlite::{Connection, params};
use tokio::sync::{Mutex, RwLock};

use crate::{
    config::{
        ProjectConfig, RootConfig, SubprojectConfig, load_or_create_root_config, load_root_config,
        save_project_config,
    },
    db::{ensure_project_id, open_global_db, utc_now_rfc3339},
    discovery::{
        DiscoveredProject, DiscoveredProjectSummary, HealthIssue, ProjectHandle, ProjectHealth,
        SubprojectInfo, discover_all, discover_project, list_subprojects_from_db,
    },
    document::{
        DocumentRecord, DocumentWithContent, DocumentWriteResult, create_document as doc_create,
        delete_document as doc_delete, list_documents as doc_list, move_document as doc_move,
        read_document as doc_read, resolve_document_row, update_document as doc_update,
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
        let (root_config, created) = load_or_create_root_config(&abs_dir)?;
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
            created,
        ))
    }

    /// Resolves a project route reference (UUID id or directory slug) to `(id, slug)`.
    pub async fn resolve_project_ref(&self, project_ref: &str) -> Result<(String, String)> {
        {
            let id_to_slug = self.id_to_slug.read().await;
            if let Some(slug) = id_to_slug.get(project_ref) {
                return Ok((project_ref.to_string(), slug.clone()));
            }
        }
        {
            let slug_to_id = self.slug_to_id.read().await;
            if let Some(id) = slug_to_id.get(project_ref) {
                return Ok((id.clone(), project_ref.to_string()));
            }
        }
        Err(EngineError::ProjectNotFound(project_ref.to_string()))
    }

    pub async fn resolve_project_slug(&self, project_ref: &str) -> Result<String> {
        let (_, slug) = self.resolve_project_ref(project_ref).await?;
        Ok(slug)
    }

    pub async fn resolve_project_id(&self, slug: &str) -> Result<String> {
        let slug_to_id = self.slug_to_id.read().await;
        slug_to_id
            .get(slug)
            .cloned()
            .ok_or_else(|| EngineError::ProjectNotFound(slug.to_string()))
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
            *self.projects.write().await = new_projects;
        }
        {
            *self.slug_to_id.write().await = new_slug_to_id;
            *self.id_to_slug.write().await = new_id_to_slug;
        }
        Ok(self.list_project_summaries().await)
    }

    pub async fn list_project_summaries(&self) -> Vec<DiscoveredProjectSummary> {
        let snapshot: Vec<(
            String,
            String,
            String,
            ProjectHealth,
            Vec<HealthIssue>,
            Option<Arc<ProjectHandle>>,
        )> = {
            let guard = self.projects.read().await;
            let slug_to_id = self.slug_to_id.read().await;
            guard
                .values()
                .map(|p| {
                    let id = slug_to_id
                        .get(&p.slug)
                        .cloned()
                        .unwrap_or_else(|| p.slug.clone());
                    (
                        id,
                        p.slug.clone(),
                        p.name.clone(),
                        p.health,
                        p.issues.clone(),
                        p.handle.clone(),
                    )
                })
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

    pub async fn get_project_config(&self, slug: &str) -> Result<ProjectConfig> {
        let handle = self.get_project_handle(slug).await?;
        Ok(handle.config.clone())
    }

    pub async fn list_subprojects(&self, slug: &str) -> Result<Vec<SubprojectInfo>> {
        let handle = self.get_project_handle(slug).await?;
        let conn = handle.conn.lock().await;
        list_subprojects_from_db(&conn)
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
        let handle = self.get_project_handle(project_slug).await?;
        let rel = RelPath::parse(raw_relative_path.trim())?;
        let target_dir = rel.join_fs(&handle.root_dir);
        ensure_within_root(&handle.root_dir, &target_dir)?;

        let _write_guard = handle.write_lock.lock().await;
        validate_new_subproject_dir(&target_dir, &rel, project_slug)?;

        std::fs::create_dir_all(&target_dir)
            .map_err(|e| EngineError::io_path(target_dir.display().to_string(), e))?;

        let trimmed_name = display_name
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty());

        let now = utc_now_rfc3339();
        {
            let conn = handle.conn.lock().await;
            for anc in rel.self_and_ancestors() {
                let id = anc.as_str();
                let parent_id = anc.parent().map(RelPath::into_string);
                let name = if anc == rel {
                    trimmed_name
                        .clone()
                        .unwrap_or_else(|| anc.file_name().to_string())
                } else {
                    handle
                        .config
                        .subprojects
                        .get(id)
                        .map(|s| s.name.clone())
                        .unwrap_or_else(|| anc.file_name().to_string())
                };
                conn.execute(
                    "INSERT INTO subprojects (id, parent_id, name, relative_path, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?1, ?4, ?4)
                     ON CONFLICT(id) DO UPDATE SET name = excluded.name, parent_id = excluded.parent_id, updated_at = excluded.updated_at",
                    params![id, parent_id, name, now],
                )?;
            }
        }

        if let Some(name) = trimmed_name {
            let mut updated_cfg = handle.config.clone();
            updated_cfg
                .subprojects
                .insert(rel.as_str().to_string(), SubprojectConfig { name });
            save_project_config(&handle.root_dir, &updated_cfg)?;
            let root_cfg = self.root_config.read().await.clone();
            let refreshed = discover_project(&root_cfg, &handle.root_dir, project_slug);
            self.projects
                .write()
                .await
                .insert(project_slug.to_string(), refreshed);
        }

        let updated_subs = self.list_subprojects(project_slug).await?;
        updated_subs
            .into_iter()
            .find(|s| s.id == rel.as_str())
            .ok_or_else(|| EngineError::SubprojectNotFound(rel.into_string()))
    }

    pub async fn rename_project(
        &self,
        project_slug: &str,
        new_name: &str,
    ) -> Result<ProjectConfig> {
        let trimmed = new_name.trim();
        validate_name("project", trimmed)?;
        let mut cfg = self.get_project_config(project_slug).await?;
        cfg.name = trimmed.to_string();
        self.update_project_config(project_slug, cfg).await
    }

    pub async fn rename_subproject(
        &self,
        project_slug: &str,
        subproject_id: &str,
        new_name: &str,
    ) -> Result<SubprojectInfo> {
        let trimmed = new_name.trim();
        validate_name("subproject", trimmed)?;

        let handle = self.get_project_handle(project_slug).await?;
        let rel = RelPath::parse(subproject_id.trim())?;
        let _write_guard = handle.write_lock.lock().await;

        let now = utc_now_rfc3339();
        let affected = {
            let conn = handle.conn.lock().await;
            conn.execute(
                "UPDATE subprojects SET name = ?1, updated_at = ?2 WHERE id = ?3",
                params![trimmed, now, rel.as_str()],
            )?
        };
        if affected == 0 {
            return Err(EngineError::SubprojectNotFound(rel.into_string()));
        }

        let mut updated_cfg = handle.config.clone();
        updated_cfg.subprojects.insert(
            rel.as_str().to_string(),
            SubprojectConfig {
                name: trimmed.to_string(),
            },
        );
        save_project_config(&handle.root_dir, &updated_cfg)?;

        let root_cfg = self.root_config.read().await.clone();
        let refreshed = discover_project(&root_cfg, &handle.root_dir, project_slug);
        self.projects
            .write()
            .await
            .insert(project_slug.to_string(), refreshed);

        let updated_subs = self.list_subprojects(project_slug).await?;
        updated_subs
            .into_iter()
            .find(|s| s.id == rel.as_str())
            .ok_or_else(|| EngineError::SubprojectNotFound(rel.into_string()))
    }

    pub async fn update_project_config(
        &self,
        project_slug: &str,
        mut updated: ProjectConfig,
    ) -> Result<ProjectConfig> {
        let handle = self.get_project_handle(project_slug).await?;
        let _write_guard = handle.write_lock.lock().await;

        updated.name = updated.name.trim().to_string();
        updated.default_confluence_profile = updated
            .default_confluence_profile
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());

        // Preserve existing embeddings override if caller omitted it.
        if updated.embeddings.is_none() {
            updated.embeddings = handle.config.embeddings.clone();
        }

        // Remove empty subproject names? Keep validate enforcing non-empty.
        save_project_config(&handle.root_dir, &updated)?;

        let root_cfg = self.root_config.read().await.clone();
        let refreshed = discover_project(&root_cfg, &handle.root_dir, project_slug);
        {
            let global_conn = self.global_db.lock().await;
            ensure_project_id(&global_conn, &refreshed.slug, &refreshed.name)?;
        }
        self.projects
            .write()
            .await
            .insert(project_slug.to_string(), refreshed);

        Ok(updated)
    }

    pub async fn list_documents(
        &self,
        project_slug: &str,
        subproject_id: Option<&str>,
        recursive: bool,
    ) -> Result<Vec<DocumentRecord>> {
        let handle = self.get_project_handle(project_slug).await?;
        let conn = handle.conn.lock().await;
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
        let handle = self.get_project_handle(project_slug).await?;
        let _write_guard = handle.write_lock.lock().await;
        let mut conn = handle.conn.lock().await;
        doc_create(&handle.root_dir, &mut conn, rel_path, content)
    }

    pub async fn update_document(
        &self,
        project_slug: &str,
        doc_ref: &str,
        content: &str,
    ) -> Result<DocumentWriteResult> {
        let handle = self.get_project_handle(project_slug).await?;
        let _write_guard = handle.write_lock.lock().await;
        let mut conn = handle.conn.lock().await;
        doc_update(&handle.root_dir, &mut conn, doc_ref, content)
    }

    pub async fn move_document(
        &self,
        project_slug: &str,
        doc_ref: &str,
        new_rel_path: &str,
    ) -> Result<DocumentRecord> {
        let handle = self.get_project_handle(project_slug).await?;
        let _write_guard = handle.write_lock.lock().await;
        let mut conn = handle.conn.lock().await;
        let old_rel_path = resolve_document_row(&conn, doc_ref)?.rel_path;
        let moved = doc_move(&handle.root_dir, &mut conn, doc_ref, new_rel_path)?;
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

        let src_handle = self.get_project_handle(source_project_slug).await?;
        let dst_handle = self.get_project_handle(target_project_slug).await?;

        let (_lock_first, _lock_second) = if source_project_slug < target_project_slug {
            (
                src_handle.write_lock.lock().await,
                dst_handle.write_lock.lock().await,
            )
        } else {
            (
                dst_handle.write_lock.lock().await,
                src_handle.write_lock.lock().await,
            )
        };

        let source_doc = {
            let src_conn = src_handle.conn.lock().await;
            doc_read(&src_handle.root_dir, &src_conn, doc_ref)?
        };

        let created = {
            let mut dst_conn = dst_handle.conn.lock().await;
            doc_create(
                &dst_handle.root_dir,
                &mut dst_conn,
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
        let handle = self.get_project_handle(project_slug).await?;
        let _write_guard = handle.write_lock.lock().await;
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
        let handle = self.get_project_handle(project_slug).await?;
        let _write_guard = handle.write_lock.lock().await;
        let conn = handle.conn.lock().await;
        let subprojects = list_subprojects_from_db(&conn)?;
        if let Some(id) = parent
            && !subprojects.iter().any(|s| s.id == id)
        {
            return Err(EngineError::SubprojectNotFound(id.to_string()));
        }
        let docs = doc_list(&conn, parent, false)?;

        let entries = ordered_children(parent, &subprojects, &docs, paths);
        let current = read_index_file(&handle.root_dir)?;
        write_index_file(
            &handle.root_dir,
            &with_folder_order(&current, parent, &entries),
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
    if target_dir.exists() {
        return Err(EngineError::AlreadyExists(format!(
            "subproject '{}' already exists in project '{project_slug}'",
            rel.as_str()
        )));
    }
    Ok(())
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
}
