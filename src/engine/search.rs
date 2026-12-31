//! Search, and the background task that keeps the index and the embeddings up to date.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use rusqlite::{Connection, TransactionBehavior, params};
use serde::Serialize;
use tokio::{sync::Notify, task::JoinSet, time::Instant};

use super::KnowledgeEngine;
use crate::{
    config::EmbeddingsConfig,
    db::{loaded_db_error, try_write},
    discovery::{ProjectHandle, list_subprojects_from_db},
    error::{EngineError, Result},
    search::{
        grep, index,
        ollama::{self, Failure, Ollama, QueryVector, RETRY_AFTER, section_text, settings_problem},
        query::{self, Fragment, KeywordHit},
    },
};

const MAX_QUERY_CHARS: usize = 500;
const DEFAULT_RESULTS: usize = 20;
const MAX_RESULTS: usize = 50;
const RESULTS_PER_DOCUMENT: usize = 3;
const DEFAULT_LINES: usize = 100;
const MAX_LINES: usize = 1000;
/// Documents per transaction, so that a save does not have to wait long.
const INDEX_BATCH: usize = 50;
/// Documents that a search indexes itself, which covers what was just saved.
const INDEX_BEFORE_SEARCH: usize = 20;
const EMBED_BATCH: usize = 32;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SearchMode {
    #[default]
    Hybrid,
    Keyword,
    Semantic,
}

#[derive(Debug, Clone, Default)]
pub struct SearchRequest {
    pub query: String,
    pub mode: SearchMode,
    /// The slug of one project, otherwise all loaded projects.
    pub project: Option<String>,
    /// The ID of a subproject of `project`.
    pub subproject: Option<String>,
    pub tags: Vec<String>,
    pub path_prefix: Option<String>,
    /// Only documents with, or only those without, a page in Confluence.
    pub confluence_synced: Option<bool>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchResult {
    pub project_id: String,
    pub document_id: String,
    pub title: String,
    pub rel_path: String,
    pub tags: Vec<String>,
    pub heading_path: String,
    pub heading_id: Option<String>,
    pub start_line: i64,
    pub end_line: i64,
    pub snippet: Vec<Fragment>,
    pub score: f64,
    pub matched_by: Vec<&'static str>,
    /// The page changed in Confluence, so the document may be out of date.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub confluence_drift: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticState {
    Used,
    Off,
    Loading,
    Unavailable,
}

#[derive(Debug, Clone, Serialize)]
pub struct SemanticInfo {
    pub state: SemanticState,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchResponse {
    pub results: Vec<SearchResult>,
    pub semantic: SemanticInfo,
    pub waiting_documents: usize,
    pub waiting_sections: usize,
}

#[derive(Debug, Clone, Default)]
pub struct GrepRequest {
    pub pattern: String,
    pub project: Option<String>,
    pub subproject: Option<String>,
    pub tags: Vec<String>,
    pub path_prefix: Option<String>,
    pub confluence_synced: Option<bool>,
    pub ignore_case: bool,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GrepMatch {
    pub project_id: String,
    pub document_id: String,
    pub title: String,
    pub rel_path: String,
    pub line: i64,
    pub text: String,
    pub heading_path: String,
    pub heading_id: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub confluence_drift: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct GrepResponse {
    pub matches: Vec<GrepMatch>,
    pub more: bool,
    pub skipped: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct IndexStatus {
    pub project_id: String,
    pub name: String,
    pub model: String,
    pub base_url: String,
    pub documents: usize,
    pub sections: usize,
    pub embedded: usize,
    pub waiting: usize,
    pub failed: usize,
    pub needs_reindex: bool,
    pub problem: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DisconnectedOllama {
    pub url: String,
    /// Differs after every new loss of the connection and every server start.
    pub key: String,
}

#[derive(Debug, Clone)]
pub struct ModelMismatch {
    pub project_id: String,
    pub name: String,
    pub old: String,
    pub new: String,
}

#[derive(Debug, Clone, Default)]
pub struct SearchBanners {
    pub disconnected: Vec<DisconnectedOllama>,
    pub reindex: Vec<ModelMismatch>,
}

#[derive(Default)]
pub(super) struct SearchState {
    wake: Notify,
    recheck: Notify,
    ollama: Arc<Ollama>,
    /// By slug, the model of the index and the one in the settings.
    mismatched: Mutex<BTreeMap<String, (String, String)>>,
}

impl SearchState {
    pub(super) fn wake(&self) {
        self.wake.notify_one();
    }

    /// Asks for a connection check now, so that a new address does not wait for the next one.
    pub(super) fn recheck(&self) {
        self.recheck.notify_one();
    }

    fn mismatched(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, (String, String)>> {
        self.mismatched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Runs database work on a thread that serves no requests.
async fn on_index<T: Send + 'static>(
    handle: Arc<ProjectHandle>,
    work: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(move || {
        let mut conn = handle.conn.blocking_lock();
        work(&mut conn).map_err(|err| loaded_db_error(&handle.slug, err))
    })
    .await
    .map_err(std::io::Error::other)?
}

/// The documents that pass the filters, as a JSON array, or `None` without filters.
fn allowed_documents(
    conn: &Connection,
    folder: Option<&str>,
    path_prefix: Option<&str>,
    tags: &[String],
    confluence_synced: Option<bool>,
) -> Result<Option<String>> {
    if folder.is_none() && path_prefix.is_none() && tags.is_empty() && confluence_synced.is_none() {
        return Ok(None);
    }
    let folder = folder.map(|folder| format!("{folder}/"));
    let tags: Vec<String> = tags.iter().map(|tag| tag.to_lowercase()).collect();
    let mut statement = conn.prepare(
        "SELECT id, rel_path, tags_json,
             EXISTS (SELECT 1 FROM confluence_pages p WHERE p.document_id = documents.id)
         FROM documents",
    )?;
    let mut rows = statement.query([])?;
    let mut allowed: Vec<String> = Vec::new();
    while let Some(row) = rows.next()? {
        let rel_path: String = row.get(1)?;
        let has: Vec<String> =
            serde_json::from_str::<Vec<String>>(&row.get::<_, String>(2)?).unwrap_or_default();
        let has: Vec<String> = has.iter().map(|tag| tag.to_lowercase()).collect();
        if folder.as_deref().is_none_or(|f| rel_path.starts_with(f))
            && path_prefix.is_none_or(|p| rel_path.starts_with(p))
            && tags.iter().all(|tag| has.contains(tag))
            && confluence_synced.is_none_or(|synced| row.get(3) == Ok(synced))
        {
            allowed.push(row.get(0)?);
        }
    }
    Ok(Some(serde_json::to_string(&allowed).unwrap_or_default()))
}

fn subproject_folder(conn: &Connection, id: &str) -> Result<String> {
    list_subprojects_from_db(conn)?
        .into_iter()
        .find(|s| s.id == id)
        .map(|s| s.relative_path)
        .ok_or_else(|| EngineError::SubprojectNotFound(id.to_string()))
}

fn count(conn: &Connection, sql: &str) -> Result<usize> {
    Ok(conn.query_row(sql, [], |row| row.get(0))?)
}

const PENDING_SECTIONS: &str =
    "SELECT COUNT(*) FROM chunks WHERE embedding_status = 'pending_embedding'";

/// The model of the index, without a write that would have to wait.
fn current_model(conn: &mut Connection, configured: &str) -> Result<index::IndexModel> {
    if let Some(model) = try_write(conn, |conn| index::index_model(conn, configured))? {
        return Ok(model);
    }
    let name = index::parameter(conn, "embedding_model")?.unwrap_or_else(|| configured.to_string());
    let mismatch = name != configured;
    Ok(index::IndexModel { name, mismatch })
}

struct Prepared {
    slug: String,
    config: EmbeddingsConfig,
    mismatch: bool,
    waiting_documents: usize,
    waiting_sections: usize,
}

struct Section {
    document_id: String,
    title: String,
    rel_path: String,
    tags: Vec<String>,
    heading_path: String,
    heading_id: Option<String>,
    start_line: i64,
    end_line: i64,
    content: String,
    snippet: Option<Vec<Fragment>>,
}

#[derive(Default)]
struct ProjectHits {
    keyword: Vec<KeywordHit>,
    semantic: Vec<(i64, f64)>,
    sections: HashMap<i64, Section>,
}

struct Search {
    fts: Option<(String, String)>,
    vector: Option<(String, Arc<Vec<u8>>)>,
    subproject: Option<String>,
    tags: Vec<String>,
    path_prefix: Option<String>,
    confluence_synced: Option<bool>,
    wanted: usize,
}

fn search_project(conn: &mut Connection, search: &Search) -> Result<ProjectHits> {
    // One state of the database for the searches and the sections.
    let tx = conn.transaction()?;
    let folder = match &search.subproject {
        Some(id) => Some(subproject_folder(&tx, id)?),
        None => None,
    };
    let allowed = allowed_documents(
        &tx,
        folder.as_deref(),
        search.path_prefix.as_deref(),
        &search.tags,
        search.confluence_synced,
    )?;
    let mut hits = ProjectHits::default();
    if let Some((all, any)) = &search.fts {
        hits.keyword = query::keyword(&tx, all, any, allowed.as_deref(), search.wanted)?;
    }
    if let Some((model, vector)) = &search.vector
        && index::has_vectors(&tx)?
        && index::parameter(&tx, "embedding_model")?.as_deref() == Some(model)
        && index::parameter(&tx, "embedding_dim")? == Some((vector.len() / 4).to_string())
    {
        let minimum = ollama::min_similarity(model);
        hits.semantic = query::semantic(&tx, vector, allowed.as_deref(), minimum)?;
    }

    let ids: Vec<i64> = hits
        .keyword
        .iter()
        .map(|hit| hit.id)
        .chain(hits.semantic.iter().map(|(id, _)| *id))
        .collect();
    let mut snippets = match &search.fts {
        Some((_, any)) => query::snippets(&tx, any, &ids)?,
        None => HashMap::new(),
    };
    let json = serde_json::to_string(&ids).unwrap_or_default();
    hits.sections = tx
        .prepare(
            "SELECT c.id, c.document_id, d.title, d.rel_path, d.tags_json, c.heading_path,
                    c.heading_id, c.start_line, c.end_line, c.content
             FROM chunks c JOIN documents d ON d.id = c.document_id
             WHERE c.id IN (SELECT value FROM json_each(?1))",
        )?
        .query_map([json], |row| {
            let id: i64 = row.get(0)?;
            let tags: String = row.get(4)?;
            Ok((
                id,
                Section {
                    document_id: row.get(1)?,
                    title: row.get(2)?,
                    rel_path: row.get(3)?,
                    tags: serde_json::from_str(&tags).unwrap_or_default(),
                    heading_path: row.get(5)?,
                    heading_id: row.get(6)?,
                    start_line: row.get(7)?,
                    end_line: row.get(8)?,
                    content: row.get(9)?,
                    snippet: snippets.remove(&id),
                },
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(hits)
}

struct Pending {
    id: i64,
    hash: String,
    text: String,
}

fn pending_sections(conn: &mut Connection, model: &str) -> Result<Vec<Pending>> {
    let current = index::index_model(conn, model)?;
    if current.mismatch {
        return Ok(Vec::new());
    }
    if !index::has_vectors(conn)? {
        conn.execute(
            "UPDATE chunks SET embedding_status = 'pending_embedding'
             WHERE embedding_status = 'ready'",
            [],
        )?;
    }
    let sections = conn
        .prepare(
            "SELECT c.id, c.content_hash, d.title, c.heading_path, c.content
             FROM chunks c
             JOIN documents d ON d.id = c.document_id
             JOIN search_documents s ON s.document_id = d.id AND s.blob_hash = d.blob_hash
                  AND s.rel_path = d.rel_path
             WHERE c.embedding_status = 'pending_embedding' ORDER BY c.id LIMIT ?1",
        )?
        .query_map([EMBED_BATCH], |row| {
            let (title, path, content): (String, String, String) =
                (row.get(2)?, row.get(3)?, row.get(4)?);
            Ok(Pending {
                id: row.get(0)?,
                hash: row.get(1)?,
                text: section_text(model, &title, &path, &content),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(sections)
}

/// Stores the embeddings of the sections that still exist. Returns `false` if their size differs
/// from the ones in the index.
fn store_embeddings(
    conn: &mut Connection,
    model: &str,
    sections: &[(i64, String)],
    vectors: &[Vec<u8>],
) -> Result<bool> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if index::parameter(&tx, "embedding_model")?.as_deref() != Some(model) {
        return Ok(true);
    }
    let size = vectors.first().map_or(0, |v| v.len() / 4);
    if index::has_vectors(&tx)? {
        if index::parameter(&tx, "embedding_dim")?.is_some_and(|dim| dim != size.to_string()) {
            return Ok(false);
        }
    } else {
        tx.execute_batch(&format!(
            "CREATE VIRTUAL TABLE chunks_vec USING vec0(
                 chunk_id INTEGER PRIMARY KEY,
                 embedding FLOAT[{size}] distance_metric=cosine)"
        ))?;
        index::set_parameter(&tx, "embedding_dim", &size.to_string())?;
    }
    for ((id, hash), vector) in sections.iter().zip(vectors) {
        let waiting: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM chunks WHERE id = ?1 AND content_hash = ?2
             AND embedding_status = 'pending_embedding')",
            params![id, hash],
            |row| row.get(0),
        )?;
        if waiting {
            index::store_embedding(&tx, *id, vector)?;
        }
    }
    tx.commit()?;
    Ok(true)
}

impl KnowledgeEngine {
    async fn embedding_settings(&self, handle: &ProjectHandle) -> EmbeddingsConfig {
        match &handle.config.embeddings {
            Some(config) => config.clone(),
            None => self.root_config.read().await.embeddings.clone(),
        }
    }

    async fn loaded_slugs(&self) -> Vec<String> {
        self.projects
            .read()
            .await
            .values()
            .filter(|p| p.handle.is_some())
            .map(|p| p.slug.clone())
            .collect()
    }

    async fn project_name(&self, slug: &str) -> String {
        let projects = self.projects.read().await;
        projects
            .get(slug)
            .map_or_else(|| slug.to_string(), |p| p.name.clone())
    }

    async fn public_id(&self, slug: &str) -> String {
        self.known_id(slug)
            .await
            .unwrap_or_else(|| slug.to_string())
    }

    async fn searched_slugs(&self, project: Option<&str>) -> Result<Vec<String>> {
        match project {
            Some(slug) => {
                self.get_project_handle(slug).await?;
                Ok(vec![slug.to_string()])
            }
            None => Ok(self.loaded_slugs().await),
        }
    }

    async fn prepare_search(&self, slug: &str, mode: SearchMode) -> Result<Prepared> {
        let handle = self.get_project_handle(slug).await?;
        let config = self.embedding_settings(&handle).await;
        let configured = config.model.clone();
        let (mismatch, waiting_documents, waiting_sections) = on_index(handle, move |conn| {
            let model = current_model(conn, &configured)?;
            if mode != SearchMode::Semantic {
                try_write(conn, |conn| {
                    let mut skip = HashSet::new();
                    index::update(conn, &model.name, INDEX_BEFORE_SEARCH, &mut skip)
                })?;
            }
            let sections = match mode {
                SearchMode::Keyword => 0,
                _ => count(conn, PENDING_SECTIONS)?,
            };
            Ok((model.mismatch, index::waiting_documents(conn)?, sections))
        })
        .await?;
        Ok(Prepared {
            slug: slug.to_string(),
            config,
            mismatch,
            waiting_documents,
            waiting_sections,
        })
    }

    pub async fn search(&self, request: SearchRequest) -> Result<SearchResponse> {
        if request.query.chars().count() > MAX_QUERY_CHARS {
            return Err(EngineError::InvalidSearch(format!(
                "the query is longer than {MAX_QUERY_CHARS} characters"
            )));
        }
        if request.subproject.is_some() && request.project.is_none() {
            return Err(EngineError::InvalidSearch(
                "'subproject' needs 'project'".to_string(),
            ));
        }
        let mode = request.mode;
        let text = request.query.trim().to_string();
        let mut response = SearchResponse {
            results: Vec::new(),
            semantic: SemanticInfo {
                state: SemanticState::Off,
                reason: None,
            },
            waiting_documents: 0,
            waiting_sections: 0,
        };
        let named = request.project.as_deref();
        let slugs = self.searched_slugs(named).await?;
        if text.is_empty() {
            return Ok(response);
        }

        let mut prepared = Vec::new();
        for slug in slugs {
            match self.prepare_search(&slug, mode).await {
                Ok(project) => prepared.push(project),
                Err(err) if named.is_some() => return Err(err),
                Err(err) => tracing::warn!(project = %slug, error = %err, "not searched"),
            }
        }
        response.waiting_documents = prepared.iter().map(|p| p.waiting_documents).sum();
        response.waiting_sections = prepared.iter().map(|p| p.waiting_sections).sum();

        // Before any handle is taken, so that no rebuild waits for Ollama.
        let mut vectors: HashMap<(String, String), QueryVector> = HashMap::new();
        if mode != SearchMode::Keyword {
            let mut queries = JoinSet::new();
            let wanted: BTreeSet<(String, String)> = prepared
                .iter()
                .filter(|p| !p.mismatch && settings_problem(&p.config).is_none())
                .map(|p| (p.config.base_url.clone(), p.config.model.clone()))
                .collect();
            for (url, model) in wanted {
                let ollama = Arc::clone(&self.search.ollama);
                let text = text.clone();
                queries.spawn(async move {
                    let vector = ollama.query(&url, &model, &text).await;
                    ((url, model), vector)
                });
            }
            vectors = queries.join_all().await.into_iter().collect();
        }

        let fts = match mode {
            SearchMode::Semantic => None,
            _ => query::fts_queries(&request.query),
        };
        let limit = request
            .limit
            .unwrap_or(DEFAULT_RESULTS)
            .clamp(1, MAX_RESULTS);
        let disconnected: Vec<String> = self
            .search
            .ollama
            .disconnected()
            .into_iter()
            .map(|(url, _)| url)
            .collect();
        let mut used = false;
        let mut loading = false;
        let mut reasons: Vec<String> = Vec::new();
        // By reason, the names of the projects that it leaves out.
        let mut failed: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut keyword = Vec::new();
        let mut semantic: BTreeMap<String, Vec<(query::Key, f64)>> = BTreeMap::new();
        let mut sections: Vec<HashMap<i64, Section>> = Vec::new();
        let mut slugs = Vec::new();

        for project in prepared {
            let mut vector = None;
            if mode != SearchMode::Keyword {
                let mut problem = None;
                if project.mismatch {
                    let name = self.project_name(&project.slug).await;
                    reasons.push(format!("Project {name} needs a reindex"));
                } else if let Some(unusable) = settings_problem(&project.config) {
                    problem = Some(unusable);
                } else {
                    let url = &project.config.base_url;
                    let key = (url.clone(), project.config.model.clone());
                    match vectors.get(&key) {
                        Some(QueryVector::Ready(ready)) => {
                            used = true;
                            vector = Some((project.config.model.clone(), Arc::clone(ready)));
                        }
                        Some(QueryVector::Loading) if !disconnected.contains(url) => {
                            loading = true;
                        }
                        Some(QueryVector::Unavailable(reason)) => problem = Some(reason.clone()),
                        _ => problem = Some(format!("Ollama is not reachable at {url}")),
                    }
                }
                if let Some(problem) = problem {
                    let name = self.project_name(&project.slug).await;
                    failed.entry(problem).or_default().push(name);
                }
            }

            let search = Search {
                fts: fts.clone(),
                vector,
                subproject: request.subproject.clone(),
                tags: request.tags.clone(),
                path_prefix: request.path_prefix.clone(),
                confluence_synced: request.confluence_synced,
                wanted: limit,
            };
            let hits = match self.get_project_handle(&project.slug).await {
                Ok(handle) => on_index(handle, move |conn| search_project(conn, &search)).await,
                Err(err) => Err(err),
            };
            let hits = match hits {
                Ok(hits) => hits,
                Err(err) if named.is_some() => return Err(err),
                Err(err) => {
                    tracing::warn!(project = %project.slug, error = %err, "not searched");
                    continue;
                }
            };
            let at = slugs.len();
            keyword.extend(hits.keyword.into_iter().map(|hit| ((at, hit.id), hit)));
            semantic
                .entry(project.config.model.clone())
                .or_default()
                .extend(
                    hits.semantic
                        .into_iter()
                        .map(|(id, similarity)| ((at, id), similarity)),
                );
            sections.push(hits.sections);
            slugs.push(project.slug);
        }

        if mode != SearchMode::Keyword {
            let others_work = used || loading;
            reasons.extend(failed.into_iter().map(|(problem, names)| {
                if others_work {
                    format!("{problem} (left out: {})", names.join(", "))
                } else {
                    problem
                }
            }));
            let reason = (!reasons.is_empty()).then(|| reasons.join("; "));
            // Before `used`, so that the dialog asks again for the projects that still load.
            let state = if loading {
                SemanticState::Loading
            } else if used {
                SemanticState::Used
            } else if reason.is_some() {
                SemanticState::Unavailable
            } else {
                SemanticState::Used
            };
            response.semantic = SemanticInfo { state, reason };
        }

        let mut ids = Vec::with_capacity(slugs.len());
        let mut drifted = HashSet::new();
        for slug in &slugs {
            ids.push(self.public_id(slug).await);
            drifted.extend(self.drifted_documents(slug).await.unwrap_or_default());
        }
        let mut per_document: HashMap<(usize, String), usize> = HashMap::new();
        for ranked in query::fuse(keyword, semantic) {
            if response.results.len() >= limit {
                break;
            }
            let (at, id) = ranked.key;
            let Some(section) = sections[at].remove(&id) else {
                continue;
            };
            let taken = per_document
                .entry((at, section.document_id.clone()))
                .or_default();
            if *taken >= RESULTS_PER_DOCUMENT {
                continue;
            }
            *taken += 1;
            let mut matched_by = Vec::new();
            if ranked.keyword {
                matched_by.push("keyword");
            }
            if ranked.semantic {
                matched_by.push("semantic");
            }
            response.results.push(SearchResult {
                project_id: ids[at].clone(),
                confluence_drift: drifted.contains(&section.document_id),
                document_id: section.document_id,
                title: section.title,
                rel_path: section.rel_path,
                tags: section.tags,
                heading_path: section.heading_path,
                heading_id: section.heading_id,
                start_line: section.start_line,
                end_line: section.end_line,
                snippet: section
                    .snippet
                    .filter(|_| ranked.keyword)
                    .unwrap_or_else(|| query::opening(&section.content)),
                score: ranked.score,
                matched_by,
            });
        }
        Ok(response)
    }

    pub async fn grep_documents(&self, request: GrepRequest) -> Result<GrepResponse> {
        if request.subproject.is_some() && request.project.is_none() {
            return Err(EngineError::InvalidSearch(
                "'subproject' needs 'project'".to_string(),
            ));
        }
        let regex = grep::pattern(&request.pattern, request.ignore_case)?;
        let limit = request.limit.unwrap_or(DEFAULT_LINES).clamp(1, MAX_LINES);
        let named = request.project.as_deref();
        let mut response = GrepResponse {
            matches: Vec::new(),
            more: false,
            skipped: 0,
        };
        let slugs = self.searched_slugs(named).await?;
        if request.pattern.is_empty() {
            return Ok(response);
        }
        for slug in slugs {
            if response.matches.len() >= limit {
                break;
            }
            let files = match self.grep_files(&slug, &request).await {
                Ok(files) => files,
                Err(err) if named.is_some() => return Err(err),
                Err(err) => {
                    tracing::warn!(project = %slug, error = %err, "not searched");
                    continue;
                }
            };
            let (root, files) = files;
            let regex = regex.clone();
            let wanted = limit - response.matches.len();
            let (files, found) = tokio::task::spawn_blocking(move || {
                let found = grep::search(&root, &files, &regex, wanted);
                (files, found)
            })
            .await
            .map_err(std::io::Error::other)?;
            let project_id = self.public_id(&slug).await;
            let drifted = self.drifted_documents(&slug).await.unwrap_or_default();
            response.skipped += found.skipped;
            response.matches.extend(found.lines.into_iter().map(|line| {
                let file = &files[line.file];
                GrepMatch {
                    project_id: project_id.clone(),
                    document_id: file.document_id.clone(),
                    title: file.title.clone(),
                    rel_path: file.rel_path.clone(),
                    line: line.line,
                    text: line.text,
                    heading_path: line.heading_path,
                    heading_id: line.heading_id,
                    confluence_drift: drifted.contains(&file.document_id),
                }
            }));
        }
        response.more = response.matches.len() >= limit;
        Ok(response)
    }

    /// The project folder and the documents that pass the filters.
    async fn grep_files(
        &self,
        slug: &str,
        request: &GrepRequest,
    ) -> Result<(std::path::PathBuf, Vec<grep::File>)> {
        let handle = self.get_project_handle(slug).await?;
        let root = handle.root_dir.clone();
        let subproject = request.subproject.clone();
        let path_prefix = request.path_prefix.clone();
        let tags = request.tags.clone();
        let synced = request.confluence_synced;
        let files = on_index(handle, move |conn| {
            let folder = match &subproject {
                Some(id) => Some(subproject_folder(conn, id)?),
                None => None,
            };
            let allowed = allowed_documents(
                conn,
                folder.as_deref(),
                path_prefix.as_deref(),
                &tags,
                synced,
            )?;
            let files = conn
                .prepare(
                    "SELECT id, title, rel_path FROM documents
                     WHERE ?1 IS NULL OR id IN (SELECT value FROM json_each(?1))
                     ORDER BY rel_path",
                )?
                .query_map([allowed], |row| {
                    Ok(grep::File {
                        document_id: row.get(0)?,
                        title: row.get(1)?,
                        rel_path: row.get(2)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(files)
        })
        .await?;
        Ok((root, files))
    }

    pub async fn search_status(&self) -> Vec<IndexStatus> {
        let mut out = Vec::new();
        for slug in self.loaded_slugs().await {
            let Ok(handle) = self.get_project_handle(&slug).await else {
                continue;
            };
            let config = self.embedding_settings(&handle).await;
            let configured = config.model.clone();
            let counts = on_index(handle, move |conn| {
                let model = current_model(conn, &configured)?;
                Ok((
                    model.mismatch,
                    count(conn, "SELECT COUNT(*) FROM search_documents")?,
                    count(conn, "SELECT COUNT(*) FROM chunks")?,
                    count(
                        conn,
                        "SELECT COUNT(*) FROM chunks WHERE embedding_status = 'ready'",
                    )?,
                    count(conn, PENDING_SECTIONS)?,
                    count(
                        conn,
                        "SELECT COUNT(*) FROM chunks WHERE embedding_status = 'failed'",
                    )?,
                ))
            })
            .await;
            let (needs_reindex, documents, sections, embedded, waiting, failed) = match counts {
                Ok(counts) => counts,
                Err(err) => {
                    tracing::warn!(project = %slug, error = %err, "no state of the index");
                    continue;
                }
            };
            let problem = settings_problem(&config)
                .or_else(|| self.search.ollama.problem(&config.base_url, &config.model));
            out.push(IndexStatus {
                project_id: self.public_id(&slug).await,
                name: self.project_name(&slug).await,
                model: config.model,
                base_url: config.base_url,
                documents,
                sections,
                embedded,
                waiting,
                failed,
                needs_reindex,
                problem,
            });
        }
        out
    }

    /// Replaces the embeddings of a project with ones of the model in the settings.
    pub async fn reindex_search(&self, slug: &str) -> Result<()> {
        let handle = self.get_project_handle(slug).await?;
        let model = self.embedding_settings(&handle).await.model;
        on_index(handle, move |conn| index::use_model(conn, &model)).await?;
        self.search.mismatched().remove(slug);
        self.live.bump();
        self.search.wake();
        Ok(())
    }

    pub async fn search_banners(&self) -> SearchBanners {
        let disconnected = self
            .search
            .ollama
            .disconnected()
            .into_iter()
            .map(|(url, outage)| DisconnectedOllama {
                url,
                key: format!("{}-{outage}", self.live.start()),
            })
            .collect();
        let mismatched: Vec<(String, (String, String))> = self
            .search
            .mismatched()
            .iter()
            .map(|(slug, models)| (slug.clone(), models.clone()))
            .collect();
        let mut reindex = Vec::new();
        for (slug, (old, new)) in mismatched {
            reindex.push(ModelMismatch {
                project_id: self.public_id(&slug).await,
                name: self.project_name(&slug).await,
                old,
                new,
            });
        }
        SearchBanners {
            disconnected,
            reindex,
        }
    }

    /// Indexes and embeds until the server stops. A running request to Ollama is then cancelled.
    pub async fn run_search_tasks(&self) {
        let mut stopping = self.subscribe_stopping();
        tokio::select! {
            _ = stopping.wait_for(|stopping| *stopping) => {}
            () = self.index_loop() => {}
            () = self.check_loop() => {}
        }
    }

    async fn index_loop(&self) {
        let mut started = HashSet::new();
        loop {
            self.index_all(&mut started).await;
            if self.embed_next().await {
                continue;
            }
            let pause = self.search.ollama.next_retry().map_or(RETRY_AFTER, |next| {
                next.saturating_duration_since(Instant::now())
                    .min(RETRY_AFTER)
            });
            tokio::select! {
                () = self.search.wake.notified() => {}
                () = tokio::time::sleep(pause) => {}
            }
        }
    }

    async fn index_all(&self, started: &mut HashSet<String>) {
        let slugs = self.loaded_slugs().await;
        let mut mismatched = BTreeMap::new();
        for slug in &slugs {
            let mut skip = HashSet::new();
            loop {
                let Ok(handle) = self.get_project_handle(slug).await else {
                    break;
                };
                let configured = self.embedding_settings(&handle).await.model;
                let retry_failed = !started.contains(slug);
                let new = configured.clone();
                let step = on_index(handle, move |conn| {
                    if retry_failed {
                        conn.execute(
                            "UPDATE chunks SET embedding_status = 'pending_embedding'
                             WHERE embedding_status = 'failed'",
                            [],
                        )?;
                    }
                    let model = index::index_model(conn, &configured)?;
                    let more = index::update(conn, &model.name, INDEX_BATCH, &mut skip)?;
                    Ok((model, more, skip))
                })
                .await;
                let (model, more, skipped) = match step {
                    Ok(step) => step,
                    Err(err) => {
                        tracing::debug!(project = %slug, error = %err, "could not index");
                        break;
                    }
                };
                started.insert(slug.clone());
                skip = skipped;
                if model.mismatch {
                    mismatched.insert(slug.clone(), (model.name, new));
                }
                if !more {
                    break;
                }
            }
        }
        let changed = {
            let mut known = self.search.mismatched();
            let changed = *known != mismatched;
            *known = mismatched;
            changed
        };
        if changed {
            self.live.bump();
        }
    }

    /// Embeds one batch of one project. Returns whether there was one.
    async fn embed_next(&self) -> bool {
        for slug in self.loaded_slugs().await {
            let Ok(handle) = self.get_project_handle(&slug).await else {
                continue;
            };
            let config = self.embedding_settings(&handle).await;
            let ollama = &self.search.ollama;
            if settings_problem(&config).is_some()
                || ollama.retry_at(&config.base_url, &config.model).is_some()
            {
                continue;
            }
            let model = config.model.clone();
            let sections = match on_index(handle, move |conn| pending_sections(conn, &model)).await
            {
                Ok(sections) if !sections.is_empty() => sections,
                Ok(_) => continue,
                Err(err) => {
                    tracing::debug!(project = %slug, error = %err, "could not embed");
                    continue;
                }
            };
            match self.embed_sections(&slug, &config, &sections).await {
                Ok(()) => return true,
                Err(Failure::Other(_)) => {}
                Err(_) => return true,
            }
            // One section that Ollama rejects must not hold back the others.
            let mut stored = false;
            let mut rejected = Vec::new();
            for section in &sections {
                let one = std::slice::from_ref(section);
                match self.embed_sections(&slug, &config, one).await {
                    Ok(()) => stored = true,
                    Err(Failure::Other(reason)) => rejected.push((section, reason)),
                    Err(_) => break,
                }
            }
            if !rejected.is_empty() && (stored || self.embeds_anything(&config).await) {
                for (section, reason) in rejected {
                    tracing::warn!(project = %slug, reason, "a section could not be embedded");
                    self.mark_failed(&slug, section.id, section.hash.clone())
                        .await;
                }
            }
            return true;
        }
        false
    }

    /// Tells rejected sections apart from an Ollama that fails for every text.
    async fn embeds_anything(&self, config: &EmbeddingsConfig) -> bool {
        let ollama = &self.search.ollama;
        let probe = ["test".to_string()];
        match ollama.embed(&config.base_url, &config.model, &probe).await {
            Ok(_) => true,
            Err(failure) => {
                ollama.set_problem(&config.base_url, &config.model, Some(failure.reason()));
                false
            }
        }
    }

    /// No handle is held while Ollama works, so that a rebuild or delete does not wait for it.
    async fn embed_sections(
        &self,
        slug: &str,
        config: &EmbeddingsConfig,
        sections: &[Pending],
    ) -> std::result::Result<(), Failure> {
        let ollama = &self.search.ollama;
        let inputs: Vec<String> = sections.iter().map(|s| s.text.clone()).collect();
        let vectors = match ollama.embed(&config.base_url, &config.model, &inputs).await {
            Ok(vectors) => vectors,
            Err(failure) => {
                if !matches!(failure, Failure::Other(_)) {
                    ollama.set_problem(&config.base_url, &config.model, Some(failure.reason()));
                }
                if matches!(failure, Failure::Unreachable(_))
                    && ollama.set_connected(&config.base_url, false)
                {
                    self.live.bump();
                }
                return Err(failure);
            }
        };
        ollama.set_problem(&config.base_url, &config.model, None);
        if ollama.set_connected(&config.base_url, true) {
            self.live.bump();
        }

        let Ok(handle) = self.get_project_handle(slug).await else {
            return Ok(());
        };
        let model = config.model.clone();
        let ids: Vec<(i64, String)> = sections.iter().map(|s| (s.id, s.hash.clone())).collect();
        let stored = on_index(handle, move |conn| {
            store_embeddings(conn, &model, &ids, &vectors)
        })
        .await;
        match stored {
            Ok(true) => Ok(()),
            Ok(false) => Err(Failure::Other(
                "Ollama sent embeddings with another number of dimensions".to_string(),
            )),
            Err(err) => {
                tracing::warn!(project = %slug, error = %err, "could not store embeddings");
                // Waits, so that a database that stays busy does not keep Ollama working.
                tokio::time::sleep(Duration::from_secs(1)).await;
                Ok(())
            }
        }
    }

    async fn mark_failed(&self, slug: &str, id: i64, hash: String) {
        let Ok(handle) = self.get_project_handle(slug).await else {
            return;
        };
        let marked = on_index(handle, move |conn| {
            conn.execute(
                "UPDATE chunks SET embedding_status = 'failed' WHERE id = ?1 AND content_hash = ?2",
                params![id, hash],
            )?;
            Ok(())
        })
        .await;
        if let Err(err) = marked {
            tracing::warn!(project = %slug, error = %err, "could not mark a section");
        }
    }

    /// Without this, an idle server would not notice that Ollama stopped.
    async fn check_loop(&self) {
        let ollama = &self.search.ollama;
        loop {
            let mut urls = Vec::new();
            for slug in self.loaded_slugs().await {
                if let Ok(handle) = self.get_project_handle(&slug).await {
                    let config = self.embedding_settings(&handle).await;
                    if settings_problem(&config).is_none() && !urls.contains(&config.base_url) {
                        urls.push(config.base_url);
                    }
                }
            }
            let mut changed = ollama.keep_only(&urls);
            for url in &urls {
                let running = ollama.is_running(url).await;
                changed |= ollama.set_connected(url, running);
            }
            if changed {
                self.live.bump();
                self.search.wake();
            }
            tokio::select! {
                () = self.search.recheck.notified() => {}
                () = tokio::time::sleep(RETRY_AFTER) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::{
        engine::{RecoveryAction, tests::Fixture},
        search::ollama::tests::{Behavior, FakeOllama, closed_url},
    };

    const MODEL: &str = "embeddinggemma:300m";

    async fn configure(f: &Fixture, url: &str, model: &str) {
        let mut config = f.engine.root_config.write().await;
        config.embeddings.base_url = url.to_string();
        config.embeddings.model = model.to_string();
    }

    async fn with_ollama() -> (Fixture, FakeOllama) {
        let f = Fixture::new().await;
        let fake = FakeOllama::start().await;
        configure(&f, &fake.url, MODEL).await;
        (f, fake)
    }

    /// Does what the background task does until nothing is left. `started` is empty after a start
    /// of the server.
    async fn settle(f: &Fixture, started: &mut HashSet<String>) {
        f.engine.index_all(started).await;
        while f.engine.embed_next().await {}
    }

    fn request(query: &str, mode: SearchMode) -> SearchRequest {
        SearchRequest {
            query: query.to_string(),
            mode,
            ..SearchRequest::default()
        }
    }

    async fn search(f: &Fixture, query: &str, mode: SearchMode) -> SearchResponse {
        f.engine.search(request(query, mode)).await.unwrap()
    }

    fn paths(response: &SearchResponse) -> Vec<&str> {
        response
            .results
            .iter()
            .map(|r| r.rel_path.as_str())
            .collect()
    }

    /// The paths that a keyword search finds.
    async fn found(f: &Fixture, query: &str) -> Vec<String> {
        let response = search(f, query, SearchMode::Keyword).await;
        paths(&response).into_iter().map(str::to_string).collect()
    }

    async fn status(f: &Fixture) -> IndexStatus {
        f.engine.search_status().await.remove(0)
    }

    #[tokio::test]
    async fn the_next_search_knows_every_change_of_a_document() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "# One\n\nalpha\n").await;
        assert_eq!(found(&f, "alpha").await, ["a.md"]);

        let update = f
            .engine
            .update_document("proj", &doc.id, "# One\n\nbeta\n", None, "");
        update.await.unwrap();
        assert!(found(&f, "alpha").await.is_empty());
        assert_eq!(found(&f, "beta").await, ["a.md"]);

        let moved = f.engine.move_document("proj", &doc.id, "sub/b.md", None);
        moved.await.unwrap();
        assert_eq!(found(&f, "beta").await, ["sub/b.md"]);

        let text = f.read("proj/sub/b.md").replace("beta", "gamma");
        fs::write(f.path("proj/sub/b.md"), text).unwrap();
        f.engine.scan_outside_changes("proj").await;
        assert_eq!(found(&f, "gamma").await, ["sub/b.md"]);

        let deleted = f.engine.delete_document("proj", &doc.id, None);
        deleted.await.unwrap();
        assert!(found(&f, "gamma").await.is_empty());
        settle(&f, &mut HashSet::new()).await;
        let status = status(&f).await;
        assert_eq!((status.documents, status.sections), (0, 0));
    }

    #[tokio::test]
    async fn drafts_are_found_only_after_they_are_saved() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "live").await;
        let draft = f.open_draft(&doc.id).await.draft.draft_id;
        f.type_text(&draft, " unpublished").await;
        assert!(found(&f, "unpublished").await.is_empty());
        let grep = GrepRequest {
            pattern: "unpublished".to_string(),
            ..GrepRequest::default()
        };
        assert!(
            f.engine
                .grep_documents(grep.clone())
                .await
                .unwrap()
                .matches
                .is_empty()
        );

        f.save(&draft).await.unwrap();
        assert_eq!(found(&f, "unpublished").await, ["a.md"]);
        assert_eq!(
            f.engine.grep_documents(grep).await.unwrap().matches.len(),
            1
        );
    }

    #[tokio::test]
    async fn keyword_search_takes_any_text_and_finds_beginnings_and_accents() {
        let f = Fixture::new().await;
        let text = "# Deployment\n\nexpected_hash and v1.2.3 in the Café, not expected or a hash\n";
        f.create("a.md", text).await;
        for query in [
            "foo(",
            "\"",
            "---",
            "AND",
            "*",
            "NEAR(a b)",
            "title:x",
            "a\" OR \"b",
            "^x",
            "{a}:b",
        ] {
            search(&f, query, SearchMode::Keyword).await;
        }
        for query in [
            "expected_hash",
            "v1.2.3",
            "cafe",
            "deplo",
            "\"the café\"",
            "TITLE deplo",
        ] {
            assert_eq!(found(&f, query).await, ["a.md"], "{query}");
        }
        assert!(found(&f, "deplo ").await.is_empty());
        assert!(found(&f, "\"hash expected\"").await.is_empty());

        let response = search(&f, "cafe", SearchMode::Keyword).await;
        let marked: Vec<_> = response.results[0]
            .snippet
            .iter()
            .filter(|s| s.highlight)
            .collect();
        assert_eq!(marked.len(), 1);
        assert_eq!(marked[0].text, "Café");
        assert_eq!(response.results[0].matched_by, ["keyword"]);
        assert_eq!(response.semantic.state, SemanticState::Off);
    }

    #[tokio::test]
    async fn titles_and_sections_with_all_words_come_first() {
        let f = Fixture::new().await;
        f.create("only-one.md", "green green green").await;
        f.create("text.md", "a green tree").await;
        f.create("title.md", "---\ntitle: Green Tree\n---\nother\n")
            .await;
        assert_eq!(
            found(&f, "green tree").await,
            ["title.md", "text.md", "only-one.md"]
        );
        let mut limited = request("green tree", SearchMode::Keyword);
        limited.limit = Some(2);
        let limited = f.engine.search(limited).await.unwrap();
        assert_eq!(paths(&limited), ["title.md", "text.md"]);
    }

    #[tokio::test]
    async fn one_document_gives_at_most_three_results() {
        let f = Fixture::new().await;
        let many: String = (0..6).map(|i| format!("# H{i}\n\nword\n\n")).collect();
        f.create("many.md", &many).await;
        f.create("other.md", "some more text around the word here")
            .await;
        let found = found(&f, "word").await;
        assert_eq!(found.iter().filter(|p| *p == "many.md").count(), 3);
        assert_eq!(found.iter().filter(|p| *p == "other.md").count(), 1);
    }

    #[tokio::test]
    async fn a_search_says_how_many_documents_it_does_not_know_yet() {
        let f = Fixture::new().await;
        for i in 0..INDEX_BEFORE_SEARCH + 3 {
            f.create(&format!("{i}.md"), "word").await;
        }
        let first = search(&f, "word", SearchMode::Keyword).await;
        assert_eq!(first.waiting_documents, 3);
        let second = search(&f, "word", SearchMode::Keyword).await;
        assert_eq!(second.waiting_documents, 0);
    }

    #[tokio::test]
    async fn every_filter_limits_every_mode() {
        let (f, _fake) = with_ollama().await;
        f.create("a/x.md", "---\ntags: [API, Two]\n---\npassword\n")
            .await;
        f.create("a/deep/y.md", "---\ntags: [api]\n---\npassword\n")
            .await;
        f.create("ab/z.md", "password").await;
        f.engine
            .create_project("other", "Other", None)
            .await
            .unwrap();
        f.engine
            .create_document("other", "o.md", "password")
            .await
            .unwrap();
        settle(&f, &mut HashSet::new()).await;

        let sub = f.subproject("a").await.id;
        for mode in [
            SearchMode::Hybrid,
            SearchMode::Keyword,
            SearchMode::Semantic,
        ] {
            let find = async |change: &dyn Fn(&mut SearchRequest)| {
                let mut request = request("password", mode);
                change(&mut request);
                let response = f.engine.search(request).await.unwrap();
                let mut paths: Vec<_> = response.results.into_iter().map(|r| r.rel_path).collect();
                paths.sort();
                paths
            };
            let all = ["a/deep/y.md", "a/x.md", "ab/z.md", "o.md"];
            assert_eq!(find(&|_| ()).await, all, "{mode:?}");
            let project = |r: &mut SearchRequest| r.project = Some("proj".to_string());
            assert_eq!(find(&project).await, all[..3], "{mode:?}");
            let subproject = |r: &mut SearchRequest| {
                project(r);
                r.subproject = Some(sub.clone());
            };
            assert_eq!(find(&subproject).await, all[..2], "{mode:?}");
            let tag = |r: &mut SearchRequest| r.tags = vec!["Api".to_string()];
            assert_eq!(find(&tag).await, all[..2], "{mode:?}");
            let tags = |r: &mut SearchRequest| r.tags = vec!["api".to_string(), "two".to_string()];
            assert_eq!(find(&tags).await, ["a/x.md"], "{mode:?}");
            let prefix = |r: &mut SearchRequest| r.path_prefix = Some("a/d".to_string());
            assert_eq!(find(&prefix).await, ["a/deep/y.md"], "{mode:?}");
        }
    }

    #[tokio::test]
    async fn semantic_search_finds_other_words_and_leaves_out_what_is_not_similar() {
        let (f, _fake) = with_ollama().await;
        f.create("a.md", "# Forgotten Password\n\nAsk for a new one.\n")
            .await;
        f.create("b.md", "# Money\n\nPay the invoice.\n").await;
        settle(&f, &mut HashSet::new()).await;

        let response = search(&f, "sign in", SearchMode::Semantic).await;
        assert_eq!(paths(&response), ["a.md"]);
        let result = &response.results[0];
        assert_eq!(result.matched_by, ["semantic"]);
        assert_eq!(result.heading_id.as_deref(), Some("h-forgotten-password"));
        assert_eq!(result.snippet[0].text, "Ask for a new one.");
        assert_eq!(response.semantic.state, SemanticState::Used);
        assert_eq!(
            (response.waiting_sections, &response.semantic.reason),
            (0, &None)
        );

        let hybrid = search(&f, "password", SearchMode::Hybrid).await;
        assert_eq!(hybrid.results[0].matched_by, ["keyword", "semantic"]);
        assert!(
            search(&f, "pizza", SearchMode::Semantic)
                .await
                .results
                .is_empty()
        );
    }

    #[tokio::test]
    async fn only_new_text_is_sent_to_ollama() {
        let (f, fake) = with_ollama().await;
        let text = "---\ntitle: T\n---\n# One\n\nfirst\n\n# Two\n\nsecond\n";
        let doc = f.create("a.md", text).await;
        let mut started = HashSet::new();
        settle(&f, &mut started).await;
        let sent = [
            "title: T > One | text: first",
            "title: T > Two | text: second",
        ];
        assert_eq!(fake.requests(), [sent]);

        let changed = f.read("proj/a.md").replace("second", "third");
        let update = f
            .engine
            .update_document("proj", &doc.id, &changed, None, "");
        update.await.unwrap();
        settle(&f, &mut started).await;
        assert_eq!(fake.requests(), [["title: T > Two | text: third"]]);

        // Another path, another place in the file, and a second document with the same text.
        f.engine
            .move_document("proj", &doc.id, "b.md", None)
            .await
            .unwrap();
        let below = f.read("proj/b.md").replace("# One", "\n\n# One");
        let update = f.engine.update_document("proj", &doc.id, &below, None, "");
        update.await.unwrap();
        f.create("copy.md", &text.replace("second", "third")).await;
        settle(&f, &mut started).await;
        assert!(fake.requests().is_empty());
        let status = status(&f).await;
        assert_eq!(
            (status.sections, status.embedded, status.waiting),
            (4, 4, 0)
        );
        settle(&f, &mut started).await;
        assert!(fake.requests().is_empty());
    }

    #[tokio::test]
    async fn without_ollama_keyword_results_remain_and_the_rest_follows_later() {
        let f = Fixture::new().await;
        configure(&f, &closed_url().await, MODEL).await;
        f.create("a.md", "password").await;
        let mut started = HashSet::new();
        settle(&f, &mut started).await;

        let hybrid = search(&f, "password", SearchMode::Hybrid).await;
        assert_eq!(paths(&hybrid), ["a.md"]);
        assert_eq!(hybrid.semantic.state, SemanticState::Unavailable);
        assert!(hybrid.semantic.reason.unwrap().contains("not reachable"));
        assert_eq!(hybrid.waiting_sections, 1);
        let semantic = search(&f, "password", SearchMode::Semantic).await;
        assert!(semantic.results.is_empty());
        assert_eq!(f.engine.search_banners().await.disconnected.len(), 1);
        assert!(status(&f).await.problem.unwrap().contains("not reachable"));

        let fake = FakeOllama::start().await;
        configure(&f, &fake.url, MODEL).await;
        settle(&f, &mut started).await;
        let semantic = search(&f, "password", SearchMode::Semantic).await;
        assert_eq!(paths(&semantic), ["a.md"]);
    }

    #[tokio::test]
    async fn a_missing_model_names_the_command_and_keeps_the_sections_waiting() {
        let (f, fake) = with_ollama().await;
        fake.behave(Behavior::ModelMissing);
        f.create("a.md", "password").await;
        settle(&f, &mut HashSet::new()).await;
        let status = status(&f).await;
        assert_eq!((status.waiting, status.failed), (1, 0));
        let command = format!("ollama pull {MODEL}");
        assert!(status.problem.unwrap().contains(&command));
        let reason = search(&f, "password", SearchMode::Hybrid)
            .await
            .semantic
            .reason;
        assert!(reason.unwrap().contains(&command));
        assert!(f.engine.search_banners().await.disconnected.is_empty());
    }

    #[tokio::test]
    async fn a_rejected_section_does_not_hold_back_others_until_a_restart() {
        let (f, fake) = with_ollama().await;
        fake.behave(Behavior::Rejects("broken"));
        f.create("a.md", "broken").await;
        f.create("b.md", "password").await;
        let mut started = HashSet::new();
        settle(&f, &mut started).await;
        let counts = |s: IndexStatus| (s.embedded, s.waiting, s.failed);
        assert_eq!(counts(status(&f).await), (1, 0, 1));

        fake.behave(Behavior::Normal);
        fake.requests();
        settle(&f, &mut started).await;
        assert!(fake.requests().is_empty());
        settle(&f, &mut HashSet::new()).await;
        assert_eq!(counts(status(&f).await), (2, 0, 0));
    }

    #[tokio::test]
    async fn another_model_waits_for_a_reindex() {
        let (f, fake) = with_ollama().await;
        f.create("a.md", "password").await;
        let mut started = HashSet::new();
        settle(&f, &mut started).await;
        fake.requests();

        configure(&f, &fake.url, "new-model").await;
        f.create("b.md", "a new password").await;
        settle(&f, &mut started).await;
        let banner = f.engine.search_banners().await.reindex.remove(0);
        assert_eq!(
            (banner.old.as_str(), banner.new.as_str()),
            (MODEL, "new-model")
        );
        assert!(status(&f).await.needs_reindex);
        let hybrid = search(&f, "password", SearchMode::Hybrid).await;
        assert_eq!(hybrid.semantic.state, SemanticState::Unavailable);
        assert!(hybrid.semantic.reason.unwrap().contains("Proj"));
        assert_eq!(hybrid.results.len(), 2);
        assert!(fake.requests().is_empty());

        configure(&f, &fake.url, MODEL).await;
        settle(&f, &mut started).await;
        assert!(f.engine.search_banners().await.reindex.is_empty());
        assert_eq!(fake.requests(), [["title: b | text: a new password"]]);

        configure(&f, &fake.url, "new-model").await;
        settle(&f, &mut started).await;
        f.engine.reindex_search("proj").await.unwrap();
        assert!(f.engine.search_banners().await.reindex.is_empty());
        assert_eq!(status(&f).await.embedded, 0);
        settle(&f, &mut started).await;
        assert_eq!(fake.requests(), [["a\npassword", "b\na new password"]]);
        let semantic = search(&f, "password", SearchMode::Semantic).await;
        assert_eq!(semantic.results.len(), 2);
    }

    #[tokio::test]
    async fn without_embeddings_another_model_needs_no_reindex() {
        let f = Fixture::new().await;
        configure(&f, &closed_url().await, "one").await;
        f.create("a.md", "password").await;
        let mut started = HashSet::new();
        settle(&f, &mut started).await;
        let fake = FakeOllama::start().await;
        configure(&f, &fake.url, MODEL).await;
        settle(&f, &mut started).await;
        assert!(f.engine.search_banners().await.reindex.is_empty());
        assert_eq!(fake.requests(), [["title: a | text: password"]]);
    }

    #[tokio::test]
    async fn requests_are_checked() {
        let f = Fixture::new().await;
        let refused = async |change: &dyn Fn(&mut SearchRequest)| {
            let mut request = request("x", SearchMode::Keyword);
            change(&mut request);
            f.engine.search(request).await.unwrap_err().code()
        };
        let long = |r: &mut SearchRequest| r.query = "é".repeat(MAX_QUERY_CHARS + 1);
        assert_eq!(refused(&long).await, "INVALID_SEARCH");
        let subproject = |r: &mut SearchRequest| r.subproject = Some("x".to_string());
        assert_eq!(refused(&subproject).await, "INVALID_SEARCH");
        let unknown = |r: &mut SearchRequest| {
            r.project = Some("proj".to_string());
            r.subproject = Some("x".to_string());
        };
        assert_eq!(refused(&unknown).await, "NOT_FOUND");
        let project = |r: &mut SearchRequest| r.project = Some("x".to_string());
        assert_eq!(refused(&project).await, "NOT_FOUND");

        let grep = GrepRequest {
            pattern: "x".to_string(),
            subproject: Some("x".to_string()),
            ..GrepRequest::default()
        };
        let refused = f.engine.grep_documents(grep).await.unwrap_err();
        assert_eq!(refused.code(), "INVALID_SEARCH");
        let longest = "é".repeat(MAX_QUERY_CHARS);
        search(&f, &longest, SearchMode::Keyword).await;
        assert!(
            search(&f, "  ", SearchMode::Hybrid)
                .await
                .results
                .is_empty()
        );
    }

    #[tokio::test]
    async fn exact_search_reads_frontmatter_and_stops_at_its_limit() {
        let f = Fixture::new().await;
        f.create("a.md", "---\nMyKey: 1\n---\n# H\n\nmykey\n").await;
        f.create("sub/b.md", "mykey\nmykey\n").await;
        let grep = async |pattern: &str, ignore_case, limit, subproject| {
            let request = GrepRequest {
                pattern: pattern.to_string(),
                project: Some("proj".to_string()),
                subproject,
                ignore_case,
                limit,
                ..GrepRequest::default()
            };
            f.engine.grep_documents(request).await.unwrap()
        };
        let exact = grep("MyKey", false, None, None).await;
        assert_eq!(exact.matches.len(), 1);
        let line = exact.matches[0].line as usize;
        let text = f.read("proj/a.md");
        assert_eq!(text.lines().nth(line - 1), Some("MyKey: 1"));
        assert!(!exact.more);

        assert_eq!(grep("mykey", true, None, None).await.matches.len(), 4);
        let sub = f.subproject("sub").await.id;
        assert_eq!(grep("mykey", true, None, Some(sub)).await.matches.len(), 2);
        let limited = grep("mykey", true, Some(3), None).await;
        assert_eq!((limited.matches.len(), limited.more), (3, true));

        fs::remove_file(f.path("proj/a.md")).unwrap();
        assert_eq!(grep("mykey", true, None, None).await.skipped, 1);
    }

    #[tokio::test]
    async fn a_rebuilt_database_is_indexed_again() {
        let f = Fixture::new().await;
        f.create("a.md", "alpha").await;
        assert_eq!(found(&f, "alpha").await, ["a.md"]);
        f.db("proj").execute_batch("DROP TABLE documents").unwrap();
        f.engine.refresh_all().await.unwrap();
        f.recover("proj", RecoveryAction::RebuildProjectDb)
            .await
            .unwrap();
        assert_eq!(found(&f, "alpha").await, ["a.md"]);
    }

    #[tokio::test]
    async fn a_lost_index_table_comes_back_with_the_next_scan() {
        let f = Fixture::new().await;
        f.create("a.md", "alpha").await;
        assert_eq!(found(&f, "alpha").await, ["a.md"]);
        f.db("proj").execute_batch("DROP TABLE chunks").unwrap();
        f.engine.refresh_all().await.unwrap();
        assert_eq!(found(&f, "alpha").await, ["a.md"]);
    }
}
