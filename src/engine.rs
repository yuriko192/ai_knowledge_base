use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use rusqlite::params;
use tokio::sync::RwLock;

use crate::{
    config::{
        ProjectConfig, RootConfig, SubprojectConfig, load_or_create_root_config,
        load_root_config, save_project_config,
    },
    db::utc_now_rfc3339,
    discovery::{
        DiscoveredProject, DiscoveredProjectSummary, HealthIssue, ProjectHandle, ProjectHealth,
        SubprojectInfo, discover_all, discover_project, list_subprojects_from_db,
    },
    document::{
        DocumentRecord, DocumentWithContent, DocumentWriteResult,
        create_document as doc_create, delete_document as doc_delete,
        list_documents as doc_list, move_document as doc_move, read_document as doc_read,
        update_document as doc_update,
    },
    error::{EngineError, Result},
    path::{RelPath, ensure_within_root, validate_project_slug},
};

pub struct KnowledgeEngine {
    data_dir: PathBuf,
    root_config: RwLock<RootConfig>,
    projects: RwLock<BTreeMap<String, DiscoveredProject>>,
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
        let projects = discover_all(&abs_dir, &root_config)?;

        Ok((
            Self {
                data_dir: abs_dir,
                root_config: RwLock::new(root_config),
                projects: RwLock::new(projects),
            },
            created,
        ))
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
        {
            *self.root_config.write().await = new_root_cfg;
        }
        {
            *self.projects.write().await = new_projects;
        }
        Ok(self.list_project_summaries().await)
    }

    pub async fn list_project_summaries(&self) -> Vec<DiscoveredProjectSummary> {
        let snapshot: Vec<(String, String, ProjectHealth, Vec<HealthIssue>, Option<Arc<ProjectHandle>>)> = {
            let guard = self.projects.read().await;
            guard
                .values()
                .map(|p| {
                    (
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
        for (slug, name, health, issues, handle) in snapshot {
            let (document_count, subprojects) = match handle {
                Some(h) => {
                    let conn = h.conn.lock().await;
                    let count: usize = conn
                        .query_row("SELECT COUNT(*) FROM documents", [], |r| r.get::<_, i64>(0))
                        .unwrap_or(0)
                        .max(0) as usize;
                    let subs = list_subprojects_from_db(&conn).unwrap_or_default();
                    (count, subs)
                }
                None => (0, Vec::new()),
            };
            out.push(DiscoveredProjectSummary {
                slug,
                name,
                health,
                document_count,
                subprojects,
                issues,
            });
        }
        out
    }

    pub async fn get_project_summary(&self, slug: &str) -> Result<DiscoveredProjectSummary> {
        let (name, health, issues, handle) = {
            let guard = self.projects.read().await;
            let p = guard
                .get(slug)
                .ok_or_else(|| EngineError::ProjectNotFound(slug.to_string()))?;
            (p.name.clone(), p.health, p.issues.clone(), p.handle.clone())
        };

        let (document_count, subprojects) = match handle {
            Some(h) => {
                let conn = h.conn.lock().await;
                let count: usize = conn
                    .query_row("SELECT COUNT(*) FROM documents", [], |r| r.get::<_, i64>(0))
                    .unwrap_or(0)
                    .max(0) as usize;
                let subs = list_subprojects_from_db(&conn).unwrap_or_default();
                (count, subs)
            }
            None => (0, Vec::new()),
        };

        Ok(DiscoveredProjectSummary {
            slug: slug.to_string(),
            name,
            health,
            document_count,
            subprojects,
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
        if name.is_empty() {
            return Err(EngineError::InvalidConfig(
                "project name cannot be empty".to_string(),
            ));
        }

        let profile = default_confluence_profile
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());

        let project_dir = self.data_dir.join(slug);
        if project_dir.exists() {
            return Err(EngineError::AlreadyExists(format!(
                "project directory '{slug}' already exists"
            )));
        }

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
        {
            self.projects
                .write()
                .await
                .insert(slug.to_string(), discovered);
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
        if target_dir.exists() {
            return Err(EngineError::AlreadyExists(format!(
                "subproject '{}' already exists in project '{project_slug}'",
                rel.as_str()
            )));
        }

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
        doc_move(&handle.root_dir, &mut conn, doc_ref, new_rel_path)
    }

    pub async fn delete_document(
        &self,
        project_slug: &str,
        doc_ref: &str,
    ) -> Result<DocumentRecord> {
        let handle = self.get_project_handle(project_slug).await?;
        let _write_guard = handle.write_lock.lock().await;
        let mut conn = handle.conn.lock().await;
        doc_delete(&handle.root_dir, &mut conn, doc_ref)
    }
}
