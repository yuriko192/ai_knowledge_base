use std::{collections::BTreeMap, convert::Infallible, future::Future, sync::Arc, time::Duration};

use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::sync::mpsc;
use tokio_stream::{StreamExt, wrappers::ReceiverStream};

use crate::{
    config::{ProjectConfig, SubprojectConfig},
    discovery::RecoveryAction,
    error::{EngineError, Result},
    markdown::render_html,
    server::{
        links::render_document_html, server::AppState, views::components::render_preview_fragment,
    },
};

pub(super) fn is_htmx(headers: &HeaderMap) -> bool {
    headers
        .get("hx-request")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

pub(super) fn hx_redirect(url: &str) -> Response {
    let mut resp = (StatusCode::OK, "").into_response();
    if let Ok(val) = HeaderValue::from_str(url) {
        resp.headers_mut().insert("HX-Redirect", val);
    }
    resp
}

fn hx_refresh() -> Response {
    let mut resp = (StatusCode::OK, "").into_response();
    resp.headers_mut()
        .insert("HX-Refresh", HeaderValue::from_static("true"));
    resp
}

enum ContentType {
    Json,
    FormUrlEncoded,
    MultipartFormData,
    TextPlain,
    TextHtml,
    TextMarkdown,
    Xml,
    OctetStream,
    Unknown,
}

impl ContentType {
    fn from_headers(headers: &HeaderMap) -> Self {
        let media_type = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|ct| ct.split(';').next())
            .map(str::trim)
            .unwrap_or_default();
        match media_type {
            "application/json" => Self::Json,
            "application/x-www-form-urlencoded" => Self::FormUrlEncoded,
            "multipart/form-data" => Self::MultipartFormData,
            "text/plain" => Self::TextPlain,
            "text/html" => Self::TextHtml,
            "text/markdown" => Self::TextMarkdown,
            "application/xml" | "text/xml" => Self::Xml,
            "application/octet-stream" => Self::OctetStream,
            _ => Self::Unknown,
        }
    }
}

/// Every change of a live document has to say which version it is based on.
pub(super) fn required<'a>(value: Option<&'a str>, name: &str) -> Result<&'a str> {
    value
        .filter(|v| !v.is_empty())
        .ok_or_else(|| EngineError::InvalidConfig(format!("'{name}' is required")))
}

/// Adds the current `HEAD`, which live reads and writes return.
pub(super) async fn with_commit_hash(
    state: &AppState,
    slug: &str,
    value: impl Serialize,
) -> Result<serde_json::Value> {
    let mut json = serde_json::to_value(value).map_err(std::io::Error::other)?;
    if let Some(map) = json.as_object_mut() {
        map.insert(
            "commit_hash".to_string(),
            state.engine.head(slug).await?.into(),
        );
    }
    Ok(json)
}

/// Parses either `application/json` or `application/x-www-form-urlencoded` payloads cleanly.
pub(super) fn parse_payload<T: DeserializeOwned>(headers: &HeaderMap, body: &Bytes) -> Result<T> {
    match ContentType::from_headers(headers) {
        ContentType::Json => parse_json(body),
        ContentType::FormUrlEncoded => parse_form(body),
        _ => Err(EngineError::UnsupportedContentType),
    }
}

fn parse_json<T: DeserializeOwned>(body: &Bytes) -> Result<T> {
    serde_json::from_slice(body)
        .map_err(|e| EngineError::InvalidConfig(format!("invalid JSON payload: {e}")))
}

fn parse_form<T: DeserializeOwned>(body: &Bytes) -> Result<T> {
    let json_val = serde_json::Value::Object(
        parse_form_pairs(body)?
            .into_iter()
            .map(|(k, v)| (k, serde_json::Value::String(v)))
            .collect(),
    );
    serde_json::from_value(json_val)
        .map_err(|e| EngineError::InvalidConfig(format!("invalid form payload: {e}")))
}

fn parse_form_pairs(body: &Bytes) -> Result<Vec<(String, String)>> {
    let s = String::from_utf8_lossy(body);
    s.split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            parse_form_element(k)
                .zip(parse_form_element(v))
                .ok_or_else(|| {
                    EngineError::InvalidConfig(format!("invalid form encoding in field '{k}'"))
                })
        })
        .collect()
}

fn parse_form_element(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = hex_val(bytes[i + 1])?;
                let lo = hex_val(bytes[i + 2])?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[derive(Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub version: &'static str,
}

pub async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
    })
}

pub async fn list_projects(State(state): State<AppState>) -> Response {
    let projects = state.engine.list_project_summaries().await;
    Json(serde_json::json!({ "projects": projects })).into_response()
}

pub async fn refresh_projects(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response> {
    let projects = state.engine.refresh_all().await?;
    if is_htmx(&headers) {
        return Ok(hx_refresh());
    }
    Ok(Json(serde_json::json!({ "projects": projects })).into_response())
}

#[derive(Deserialize)]
struct PreviewRequest {
    #[serde(default)]
    content: String,
}

#[derive(Deserialize)]
pub struct PreviewQuery {
    project_id: Option<String>,
    doc_id: Option<String>,
    draft_id: Option<String>,
}

pub async fn preview_markdown(
    State(state): State<AppState>,
    Query(query): Query<PreviewQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let req: PreviewRequest = if body.is_empty() {
        PreviewRequest {
            content: String::new(),
        }
    } else {
        parse_payload(&headers, &body)?
    };
    let rendered = match query.project_id {
        Some(project_id) if query.doc_id.is_some() || query.draft_id.is_some() => {
            let slug = state.engine.resolve_project_slug(&project_id).await?;
            let project = state.engine.get_project_summary(&slug).await?;
            let rel_path = match (query.draft_id, query.doc_id) {
                (Some(draft_id), _) => {
                    state
                        .engine
                        .get_draft(&slug, &draft_id)
                        .await?
                        .draft
                        .rel_path
                }
                (None, Some(doc_id)) => state.engine.read_document(&slug, &doc_id).await?.rel_path,
                (None, None) => String::new(),
            };
            render_document_html(&state.engine, &project, &rel_path, &req.content, None).await
        }
        _ => render_html(&req.content),
    };
    Ok(render_preview_fragment(&rendered).into_response())
}

#[derive(Deserialize)]
struct CreateProjectRequest {
    slug: String,
    name: String,
    #[serde(default)]
    default_confluence_profile: Option<String>,
}

pub async fn create_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let req: CreateProjectRequest = parse_payload(&headers, &body)?;
    let summary = state
        .engine
        .create_project(&req.slug, &req.name, req.default_confluence_profile)
        .await?;

    if is_htmx(&headers) {
        let project_id = &summary.id;
        return Ok(hx_redirect(&format!("/projects/{project_id}")));
    }
    Ok((StatusCode::CREATED, Json(summary)).into_response())
}

async fn config_from_form(state: &AppState, slug: &str, body: &Bytes) -> Result<ProjectConfig> {
    let existing = state.engine.get_project_config(slug).await?;
    let mut name = existing.name;
    let mut default_confluence_profile: Option<String> = None;
    let mut subprojects: BTreeMap<String, SubprojectConfig> = BTreeMap::new();

    for (k, v) in parse_form_pairs(body)? {
        if k == "name" {
            name = v;
        } else if k == "default_confluence_profile" {
            let trimmed = v.trim().to_string();
            default_confluence_profile = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            };
        } else if let Some(sp_key) = k.strip_prefix("subproject_name:") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                subprojects.insert(
                    sp_key.to_string(),
                    SubprojectConfig {
                        name: trimmed.to_string(),
                    },
                );
            }
        }
    }

    Ok(ProjectConfig {
        id: existing.id,
        name,
        default_confluence_profile,
        embeddings: existing.embeddings,
        subprojects,
    })
}

pub async fn update_project_config(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let updated: ProjectConfig = match ContentType::from_headers(&headers) {
        ContentType::Json => parse_json(&body)?,
        ContentType::FormUrlEncoded => config_from_form(&state, &slug, &body).await?,
        _ => return Err(EngineError::UnsupportedContentType),
    };

    let saved = state.engine.update_project_config(&slug, updated).await?;
    if is_htmx(&headers) {
        return Ok(hx_redirect(&format!("/projects/{project_id}/settings")));
    }
    Ok(Json(saved).into_response())
}

#[derive(Deserialize)]
struct RenameProjectRequest {
    name: String,
}

pub async fn rename_project(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let req: RenameProjectRequest = parse_payload(&headers, &body)?;
    let saved = state.engine.rename_project(&slug, &req.name).await?;

    if is_htmx(&headers) {
        return Ok(hx_redirect(&format!("/projects/{project_id}")));
    }
    Ok(Json(saved).into_response())
}

#[derive(Deserialize)]
struct RenameSubprojectRequest {
    subproject_id: String,
    name: String,
}

pub async fn rename_subproject(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let req: RenameSubprojectRequest = parse_payload(&headers, &body)?;
    let info = state
        .engine
        .rename_subproject(&slug, &req.subproject_id, &req.name)
        .await?;

    if is_htmx(&headers) {
        let subproject_id = &info.id;
        return Ok(hx_redirect(&format!(
            "/projects/{project_id}/subprojects/{subproject_id}"
        )));
    }
    Ok(Json(info).into_response())
}

#[derive(Deserialize)]
struct CreateSubprojectRequest {
    relative_path: String,
    #[serde(default)]
    name: Option<String>,
}

pub async fn create_subproject(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let req: CreateSubprojectRequest = parse_payload(&headers, &body)?;
    let info = state
        .engine
        .create_subproject(&slug, &req.relative_path, req.name)
        .await?;

    if is_htmx(&headers) {
        return Ok(hx_redirect(&format!("/projects/{project_id}")));
    }
    Ok((StatusCode::CREATED, Json(info)).into_response())
}

#[derive(Deserialize)]
struct ReorderProjectsRequest {
    paths: Vec<String>,
}

pub async fn reorder_projects(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let req: ReorderProjectsRequest = parse_payload(&headers, &body)?;
    let paths = state.engine.reorder_projects(&req.paths).await?;
    Ok(Json(serde_json::json!({ "paths": paths })).into_response())
}

#[derive(Deserialize)]
struct ReorderEntriesRequest {
    #[serde(default)]
    parent: Option<String>,
    paths: Vec<String>,
}

pub async fn reorder_entries(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let req: ReorderEntriesRequest = parse_payload(&headers, &body)?;
    let parent = req.parent.as_deref().filter(|p| !p.is_empty());
    let paths = state
        .engine
        .reorder_entries(&slug, parent, &req.paths)
        .await?;
    Ok(Json(serde_json::json!({ "paths": paths })).into_response())
}

#[derive(Deserialize)]
pub struct ListDocumentsQuery {
    pub subproject: Option<String>,
    pub recursive: Option<bool>,
}

pub async fn list_documents(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    Query(query): Query<ListDocumentsQuery>,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let recursive = query.recursive.unwrap_or(true);
    let docs = state
        .engine
        .list_documents(&slug, query.subproject.as_deref(), recursive)
        .await?;
    Ok(Json(serde_json::json!({ "documents": docs })).into_response())
}

#[derive(Deserialize)]
struct CreateDocumentRequest {
    #[serde(default)]
    rel_path: String,
    #[serde(default)]
    subproject_id: Option<String>,
    #[serde(default)]
    filename: Option<String>,
    #[serde(default)]
    content: String,
}

pub(super) async fn build_doc_rel_path(
    state: &AppState,
    slug: &str,
    rel_path: &str,
    subproject_id: Option<&str>,
    filename: Option<&str>,
) -> Result<String> {
    let trimmed = rel_path.trim();
    if !trimmed.is_empty() {
        return Ok(trimmed.to_string());
    }
    let mut fname = filename
        .unwrap_or_default()
        .trim()
        .trim_start_matches('/')
        .to_string();
    if !fname.is_empty() && !fname.to_ascii_lowercase().ends_with(".md") {
        fname.push_str(".md");
    }
    let subproject_id = subproject_id.map(str::trim).filter(|id| !id.is_empty());
    match subproject_id {
        Some(id) if !fname.is_empty() => {
            let parent = state.engine.get_subproject(slug, id).await?.relative_path;
            Ok(format!("{parent}/{fname}"))
        }
        _ => Ok(fname),
    }
}

pub async fn create_document(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let req: CreateDocumentRequest = parse_payload(&headers, &body)?;
    let rel_path = build_doc_rel_path(
        &state,
        &slug,
        &req.rel_path,
        req.subproject_id.as_deref(),
        req.filename.as_deref(),
    )
    .await?;

    let created = state
        .engine
        .create_document(&slug, &rel_path, &req.content)
        .await?;

    if is_htmx(&headers) {
        let doc_id = &created.id;
        return Ok(hx_redirect(&format!("/projects/{project_id}/doc/{doc_id}")));
    }
    let created = with_commit_hash(&state, &slug, created).await?;
    Ok((StatusCode::CREATED, Json(created)).into_response())
}

pub async fn read_document(
    State(state): State<AppState>,
    Path((project_id, id)): Path<(String, String)>,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let doc = state.engine.read_document(&slug, &id).await?;
    Ok(Json(with_commit_hash(&state, &slug, doc).await?).into_response())
}

#[derive(Deserialize)]
struct UpdateDocumentRequest {
    content: String,
    #[serde(default)]
    expected_hash: Option<String>,
    #[serde(default)]
    summary: String,
}

pub async fn update_document(
    State(state): State<AppState>,
    Path((project_id, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let req: UpdateDocumentRequest = parse_payload(&headers, &body)?;
    let expected = required(req.expected_hash.as_deref(), "expected_hash")?.to_string();
    let engine = Arc::clone(&state.engine);
    let target = slug.clone();
    let updated = run_to_end(async move {
        engine
            .update_document(
                &target,
                &id,
                &req.content,
                Some(&expected),
                req.summary.trim(),
            )
            .await
    })
    .await?;

    if is_htmx(&headers) {
        let doc_id = &updated.id;
        return Ok(hx_redirect(&format!("/projects/{project_id}/doc/{doc_id}")));
    }
    Ok(Json(with_commit_hash(&state, &slug, updated).await?).into_response())
}

#[derive(Deserialize)]
struct RenameDocumentRequest {
    name: String,
    #[serde(default)]
    expected_hash: Option<String>,
}

pub async fn rename_document(
    State(state): State<AppState>,
    Path((project_id, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let req: RenameDocumentRequest = parse_payload(&headers, &body)?;
    let expected = required(req.expected_hash.as_deref(), "expected_hash")?;
    let renamed = state
        .engine
        .rename_document(&slug, &id, &req.name, Some(expected))
        .await?;

    if is_htmx(&headers) {
        let doc_id = &renamed.id;
        return Ok(hx_redirect(&format!("/projects/{project_id}/doc/{doc_id}")));
    }
    Ok(Json(with_commit_hash(&state, &slug, renamed).await?).into_response())
}

#[derive(Deserialize)]
struct MoveDocumentRequest {
    #[serde(default)]
    new_rel_path: String,
    #[serde(default)]
    target_project_id: Option<String>,
    #[serde(default)]
    subproject_id: Option<String>,
    #[serde(default)]
    filename: Option<String>,
    #[serde(default)]
    expected_hash: Option<String>,
}

pub async fn move_document(
    State(state): State<AppState>,
    Path((project_id, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let req: MoveDocumentRequest = parse_payload(&headers, &body)?;
    let target_ref = req
        .target_project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let target_project_id = target_ref.unwrap_or(&project_id);
    let target_slug = state.engine.resolve_project_slug(target_project_id).await?;

    let new_rel_path = build_doc_rel_path(
        &state,
        &target_slug,
        &req.new_rel_path,
        req.subproject_id.as_deref(),
        req.filename.as_deref(),
    )
    .await?;

    let expected = required(req.expected_hash.as_deref(), "expected_hash")?.to_string();
    let engine = Arc::clone(&state.engine);
    let (source, target) = (slug.clone(), target_slug.clone());
    let moved = run_to_end(async move {
        engine
            .move_document_across_projects(&source, &id, &target, &new_rel_path, Some(&expected))
            .await
    })
    .await?;

    if is_htmx(&headers) {
        let doc_id = &moved.id;
        return Ok(hx_redirect(&format!(
            "/projects/{target_project_id}/doc/{doc_id}"
        )));
    }
    Ok(Json(with_commit_hash(&state, &target_slug, moved).await?).into_response())
}

/// Repairs and deletes run as their own task, so a closed connection cannot stop one halfway.
pub(super) async fn run_to_end<T: Send + 'static>(
    work: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    tokio::spawn(work)
        .await
        .map_err(|e| EngineError::Io(std::io::Error::other(e)))?
}

pub async fn recover_project(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let action: RecoveryAction = parse_payload(&headers, &body)?;
    let rebuild = action == RecoveryAction::RebuildProjectDb;
    let engine = Arc::clone(&state.engine);
    let outcome = run_to_end(async move { engine.recover_project(&slug, action).await }).await?;
    if !is_htmx(&headers) {
        return Ok(Json(outcome).into_response());
    }
    // After a rebuild the current page may use an ID that no longer exists.
    Ok(if rebuild {
        hx_redirect(&format!("/projects/{project_id}"))
    } else {
        hx_refresh()
    })
}

pub async fn delete_project(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let engine = Arc::clone(&state.engine);
    let trash_path = run_to_end(async move { engine.delete_project(&slug).await }).await?;
    if is_htmx(&headers) {
        return Ok(hx_redirect("/"));
    }
    Ok(Json(serde_json::json!({ "trash_path": trash_path })).into_response())
}

pub async fn delete_subproject(
    State(state): State<AppState>,
    Path((project_id, subproject_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let engine = Arc::clone(&state.engine);
    let (trash_path, parent_id) =
        run_to_end(async move { engine.delete_subproject(&slug, &subproject_id).await }).await?;
    if is_htmx(&headers) {
        return Ok(hx_redirect(&match parent_id {
            Some(parent) => format!("/projects/{project_id}/subprojects/{parent}"),
            None => format!("/projects/{project_id}"),
        }));
    }
    Ok(Json(serde_json::json!({ "trash_path": trash_path })).into_response())
}

#[derive(Deserialize)]
struct MoveSubprojectRequest {
    #[serde(default)]
    target_project_id: Option<String>,
    #[serde(default)]
    target_parent_id: Option<String>,
}

pub async fn move_subproject(
    State(state): State<AppState>,
    Path((project_id, subproject_id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let req: MoveSubprojectRequest = parse_payload(&headers, &body)?;
    let target_project_id = req
        .target_project_id
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| project_id.clone());
    let target_slug = state
        .engine
        .resolve_project_slug(&target_project_id)
        .await?;
    let parent = req.target_parent_id.filter(|id| !id.is_empty());
    let engine = Arc::clone(&state.engine);
    let moved = run_to_end(async move {
        engine
            .move_subproject(&slug, &subproject_id, &target_slug, parent.as_deref())
            .await
    })
    .await?;
    if is_htmx(&headers) {
        return Ok(hx_redirect(&format!(
            "/projects/{target_project_id}/subprojects/{}",
            moved.id
        )));
    }
    Ok(Json(moved).into_response())
}

#[derive(Deserialize)]
pub struct DeleteDocumentQuery {
    expected_hash: Option<String>,
}

pub async fn delete_document(
    State(state): State<AppState>,
    Path((project_id, id)): Path<(String, String)>,
    Query(query): Query<DeleteDocumentQuery>,
    headers: HeaderMap,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let expected = required(query.expected_hash.as_deref(), "expected_hash")?;
    let deleted = state
        .engine
        .delete_document(&slug, &id, Some(expected))
        .await?;
    if is_htmx(&headers) {
        return Ok(hx_redirect(&format!("/projects/{project_id}")));
    }
    let body = serde_json::json!({ "deleted": deleted });
    Ok(Json(with_commit_hash(&state, &slug, body).await?).into_response())
}
/// An empty line now and then lets both sides notice a dead connection.
const HEARTBEAT: Duration = Duration::from_secs(15);

#[derive(Deserialize)]
pub struct EventsQuery {
    /// The revision that the page was made with.
    #[serde(default)]
    revision: String,
}

/// One line for each new revision, starting at once if the caller's one is old.
pub async fn events(State(state): State<AppState>, Query(query): Query<EventsQuery>) -> Response {
    let engine = Arc::clone(&state.engine);
    let mut changes = engine.subscribe_changes();
    let mut stopping = engine.subscribe_stopping();
    let (sender, receiver) = mpsc::channel::<String>(8);
    tokio::spawn(async move {
        let mut sent = query.revision;
        while !*stopping.borrow() {
            let revision = engine.revision();
            if revision != sent {
                let line = format!("{}\n", serde_json::json!({ "revision": revision }));
                sent = revision;
                if sender.send(line).await.is_err() {
                    break;
                }
            }
            tokio::select! {
                changed = changes.changed() => if changed.is_err() { break },
                _ = stopping.changed() => break,
                () = sender.closed() => break,
                () = tokio::time::sleep(HEARTBEAT) => {
                    if sender.send("\n".to_string()).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
    let lines = ReceiverStream::new(receiver).map(Ok::<_, Infallible>);
    (
        [
            (header::CONTENT_TYPE, "application/x-ndjson"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(lines),
    )
        .into_response()
}
