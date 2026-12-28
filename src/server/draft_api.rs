//! JSON and HTMX handlers of history, drafts and attachments.

use std::{convert::Infallible, sync::Arc};

use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Multipart, Path, Query, State, multipart::MultipartError},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio_stream::{Stream, StreamExt, wrappers::ReceiverStream};

use crate::{
    attachment::{Attachment, MAX_ATTACHMENT_BYTES},
    engine::SaveRequest,
    error::{EngineError, Result},
    history::{CommitChange, CommitFilter, diff},
    server::{
        api::{
            build_doc_rel_path, hx_redirect, is_htmx, parse_payload, required, run_to_end,
            with_commit_hash,
        },
        server::AppState,
    },
};

const PAGE_SIZE: usize = 50;

async fn slug_of(state: &AppState, project_id: &str) -> Result<String> {
    state.engine.resolve_project_slug(project_id).await
}

#[derive(Deserialize)]
pub struct PageQuery {
    limit: Option<usize>,
    cursor: Option<String>,
}

pub async fn document_history(
    State(state): State<AppState>,
    Path((project_id, id)): Path<(String, String)>,
    Query(query): Query<PageQuery>,
) -> Result<Response> {
    let slug = slug_of(&state, &project_id).await?;
    let filter = CommitFilter {
        document_id: Some(id),
        ..CommitFilter::default()
    };
    let page = state
        .engine
        .list_commits(
            &slug,
            filter,
            query.limit.unwrap_or(PAGE_SIZE),
            query.cursor.as_deref(),
        )
        .await?;
    Ok(Json(page).into_response())
}

#[derive(Deserialize)]
struct RestoreRequest {
    commit_hash: String,
    #[serde(default)]
    expected_hash: Option<String>,
    /// As in `RevertRequest`.
    #[serde(default)]
    discard_drafts: String,
}

pub async fn restore_document(
    State(state): State<AppState>,
    Path((project_id, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = slug_of(&state, &project_id).await?;
    let req: RestoreRequest = parse_payload(&headers, &body)?;
    // Only a deleted document has no hash to send.
    let expected = req.expected_hash.filter(|h| !h.is_empty());
    if expected.is_none() && state.engine.read_document(&slug, &id).await.is_ok() {
        required(None, "expected_hash")?;
    }
    let engine = Arc::clone(&state.engine);
    let target = slug.clone();
    let drafts: Vec<String> = req.discard_drafts.lines().map(str::to_string).collect();
    let doc = run_to_end(async move {
        engine
            .restore_document(&target, &id, &req.commit_hash, expected.as_deref(), &drafts)
            .await
    })
    .await?;
    if is_htmx(&headers) {
        return Ok(hx_redirect(&format!(
            "/projects/{project_id}/doc/{}",
            doc.id
        )));
    }
    Ok(Json(with_commit_hash(&state, &slug, doc).await?).into_response())
}

#[derive(Deserialize)]
pub struct CommitsQuery {
    subproject: Option<String>,
    author: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
}

/// Accepts a subproject ID or a folder path, which may not exist anymore.
pub async fn folder_of(state: &AppState, slug: &str, subproject: Option<&str>) -> Option<String> {
    let value = subproject.filter(|s| !s.is_empty())?;
    Some(match state.engine.get_subproject(slug, value).await {
        Ok(sub) => sub.relative_path,
        Err(_) => value.to_string(),
    })
}

pub async fn list_commits(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    Query(query): Query<CommitsQuery>,
) -> Result<Response> {
    let slug = slug_of(&state, &project_id).await?;
    let filter = CommitFilter {
        folder: folder_of(&state, &slug, query.subproject.as_deref()).await,
        author: query.author,
        document_id: None,
    };
    let page = state
        .engine
        .list_commits(
            &slug,
            filter,
            query.limit.unwrap_or(PAGE_SIZE),
            query.cursor.as_deref(),
        )
        .await?;
    Ok(Json(page).into_response())
}

#[derive(Deserialize)]
pub struct CommitQuery {
    path: Option<String>,
    base: Option<String>,
}

pub async fn get_commit(
    State(state): State<AppState>,
    Path((project_id, hash)): Path<(String, String)>,
    Query(query): Query<CommitQuery>,
) -> Result<Response> {
    let slug = slug_of(&state, &project_id).await?;
    let path = query.path;
    let wanted = |_: usize, change: &CommitChange| path.as_deref() == Some(change.path.as_str());
    let detail = state
        .engine
        .commit_detail(&slug, &hash, query.base.as_deref(), wanted)
        .await?;
    Ok(Json(detail).into_response())
}

#[derive(Deserialize)]
struct RevertRequest {
    #[serde(default)]
    expected_commit_hash: Option<String>,
    /// Paths of the drafts to remove, one per line. A string, so that a form can send it.
    #[serde(default)]
    discard_drafts: String,
}

pub async fn revert(
    State(state): State<AppState>,
    Path((project_id, hash)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = slug_of(&state, &project_id).await?;
    let req: RevertRequest = parse_payload(&headers, &body)?;
    let expected =
        required(req.expected_commit_hash.as_deref(), "expected_commit_hash")?.to_string();
    let engine = Arc::clone(&state.engine);
    let drafts: Vec<String> = req.discard_drafts.lines().map(str::to_string).collect();
    let commit =
        run_to_end(async move { engine.revert(&slug, &hash, &expected, &drafts).await }).await?;
    if is_htmx(&headers) {
        return Ok(hx_redirect(&format!("/projects/{project_id}/history")));
    }
    Ok(Json(commit).into_response())
}

#[derive(Deserialize)]
struct CreateDraftRequest {
    #[serde(default)]
    document_id: Option<String>,
    #[serde(default)]
    subproject_id: Option<String>,
    #[serde(default)]
    filename: Option<String>,
}

pub async fn create_draft(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = slug_of(&state, &project_id).await?;
    let req: CreateDraftRequest = parse_payload(&headers, &body)?;
    let (view, created) = match req.document_id.as_deref().filter(|id| !id.is_empty()) {
        Some(document_id) => state.engine.open_draft(&slug, document_id).await?,
        None => {
            let rel_path = build_doc_rel_path(
                &state,
                &slug,
                "",
                req.subproject_id.as_deref(),
                req.filename.as_deref(),
            )
            .await?;
            (state.engine.create_new_draft(&slug, &rel_path).await?, true)
        }
    };
    if is_htmx(&headers) {
        return Ok(hx_redirect(&format!(
            "/projects/{project_id}/drafts/{}/edit",
            view.draft.draft_id
        )));
    }
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(view)).into_response())
}

/// The list leaves out the text.
pub async fn list_drafts(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
) -> Result<Response> {
    let slug = slug_of(&state, &project_id).await?;
    let mut drafts = Vec::new();
    for draft in state.engine.list_drafts(&slug).await? {
        let mut value = serde_json::to_value(draft).map_err(std::io::Error::other)?;
        if let Some(map) = value.as_object_mut() {
            map.remove("content");
        }
        drafts.push(value);
    }
    Ok(Json(json!({ "drafts": drafts })).into_response())
}

pub async fn get_draft(
    State(state): State<AppState>,
    Path((project_id, draft_id)): Path<(String, String)>,
) -> Result<Response> {
    let slug = slug_of(&state, &project_id).await?;
    Ok(Json(state.engine.get_draft(&slug, &draft_id).await?).into_response())
}

pub async fn draft_diff(
    State(state): State<AppState>,
    Path((project_id, draft_id)): Path<(String, String)>,
) -> Result<Response> {
    let slug = slug_of(&state, &project_id).await?;
    let (live, draft) = state.engine.draft_texts(&slug, &draft_id).await?;
    Ok(Json(json!({ "hunks": diff::side_by_side(&live, &draft) })).into_response())
}

pub async fn discard_draft(
    State(state): State<AppState>,
    Path((project_id, draft_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response> {
    let slug = slug_of(&state, &project_id).await?;
    let discarded = state.engine.discard_draft(&slug, &draft_id).await?;
    if is_htmx(&headers) {
        return Ok(hx_redirect(&match &discarded.document_id {
            Some(id) => format!("/projects/{project_id}/doc/{id}"),
            None => format!("/projects/{project_id}"),
        }));
    }
    Ok(StatusCode::OK.into_response())
}

#[derive(Deserialize)]
struct ChangeRequest {
    version: i64,
    client_id: String,
    #[serde(default)]
    session: Option<String>,
    changes: Vec<Value>,
}

pub async fn change_draft(
    State(state): State<AppState>,
    Path((project_id, draft_id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = slug_of(&state, &project_id).await?;
    let req: ChangeRequest = parse_payload(&headers, &body)?;
    let (version, hash) = state
        .engine
        .change_draft(
            &slug,
            &draft_id,
            req.version,
            &req.client_id,
            req.session.as_deref(),
            req.changes,
        )
        .await?;
    Ok(Json(json!({ "version": version, "hash": hash })).into_response())
}

#[derive(Deserialize)]
pub struct StreamQuery {
    #[serde(default)]
    version: i64,
    #[serde(default)]
    session: String,
}

pub async fn draft_stream(
    State(state): State<AppState>,
    Path((project_id, draft_id)): Path<(String, String)>,
    Query(query): Query<StreamQuery>,
) -> Result<Response> {
    let slug = slug_of(&state, &project_id).await?;
    let receiver = state
        .engine
        .draft_stream(&slug, &draft_id, query.version, &query.session)
        .await?;
    let lines = ReceiverStream::new(receiver).map(Ok::<_, Infallible>);
    let mut resp = Body::from_stream(lines).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

pub async fn save_draft(
    State(state): State<AppState>,
    Path((project_id, draft_id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = slug_of(&state, &project_id).await?;
    let req: SaveRequest = parse_payload(&headers, &body)?;
    required(Some(&req.expected_hash), "expected_hash")?;
    let engine = Arc::clone(&state.engine);
    let target = slug.clone();
    let saved = run_to_end(async move { engine.save_draft(&target, &draft_id, req).await }).await?;
    if is_htmx(&headers) {
        return Ok(hx_redirect(&format!(
            "/projects/{project_id}/doc/{}",
            saved.document_id
        )));
    }
    let doc = state
        .engine
        .read_document(&slug, &saved.document_id)
        .await?;
    Ok(Json(with_commit_hash(&state, &slug, doc).await?).into_response())
}

pub async fn list_attachments(
    State(state): State<AppState>,
    Path((project_id, draft_id)): Path<(String, String)>,
) -> Result<Response> {
    let slug = slug_of(&state, &project_id).await?;
    let draft = state.engine.get_draft(&slug, &draft_id).await?.draft;
    let attachments: Vec<Value> = state
        .engine
        .draft_attachments(&slug, &draft_id)
        .await?
        .into_iter()
        .map(|a| {
            json!({
                "id": a.id,
                "rel_path": a.rel_path,
                "filename": a.filename,
                "mime_type": a.mime_type,
                "size_bytes": a.size_bytes,
                "owned": a.draft_id.as_deref() == Some(draft_id.as_str()),
                "link": crate::attachment::links::link_to(&draft.rel_path, &a.rel_path),
                "url": crate::server::links::asset_url(&project_id, &a.rel_path, None),
            })
        })
        .collect();
    Ok(Json(json!({ "attachments": attachments })).into_response())
}

fn multipart_error(err: MultipartError) -> EngineError {
    EngineError::InvalidConfig(format!("invalid upload: {err}"))
}

/// Writes a file that arrives to a temporary file in `folder`.
pub(crate) async fn receive_upload<E>(
    folder: &std::path::Path,
    mut chunks: impl Stream<Item = std::result::Result<Bytes, E>> + Unpin,
    failed: impl Fn(E) -> EngineError,
) -> Result<tempfile::NamedTempFile> {
    // Hidden until the whole file has arrived, and removed if it does not.
    let upload = tempfile::Builder::new()
        .prefix(".upload-")
        .tempfile_in(folder)
        .map_err(|e| EngineError::io_path(folder.display().to_string(), e))?;
    let mut file = tokio::fs::File::from_std(upload.reopen()?);
    let mut size = 0u64;
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(&failed)?;
        size += chunk.len() as u64;
        if size > MAX_ATTACHMENT_BYTES {
            return Err(EngineError::AttachmentTooLarge(
                MAX_ATTACHMENT_BYTES / (1024 * 1024),
            ));
        }
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    Ok(upload)
}

pub(crate) fn uploaded(added: &Attachment, markdown: &str) -> Response {
    let body = json!({
        "id": added.id,
        "rel_path": added.rel_path,
        "size_bytes": added.size_bytes,
        "mime_type": added.mime_type,
        "blob_hash": added.blob_hash,
        "markdown": markdown,
    });
    (StatusCode::CREATED, Json(body)).into_response()
}

pub async fn upload_attachment(
    State(state): State<AppState>,
    Path((project_id, draft_id)): Path<(String, String)>,
    mut multipart: Multipart,
) -> Result<Response> {
    let slug = slug_of(&state, &project_id).await?;
    let folder = state.engine.upload_folder(&slug, &draft_id).await?;
    while let Some(field) = multipart.next_field().await.map_err(multipart_error)? {
        let Some(filename) = field.file_name().map(str::to_string) else {
            continue;
        };
        let upload = receive_upload(&folder, field, multipart_error).await?;
        let (added, markdown) = state
            .engine
            .add_attachment(&slug, &draft_id, &filename, upload)
            .await?;
        return Ok(uploaded(&added, &markdown));
    }
    Err(EngineError::InvalidConfig("the upload has no file".into()))
}

pub async fn delete_attachment(
    State(state): State<AppState>,
    Path((project_id, draft_id, attachment_id)): Path<(String, String, String)>,
) -> Result<Response> {
    let slug = slug_of(&state, &project_id).await?;
    state
        .engine
        .delete_attachment(&slug, &draft_id, &attachment_id)
        .await?;
    Ok(StatusCode::OK.into_response())
}
