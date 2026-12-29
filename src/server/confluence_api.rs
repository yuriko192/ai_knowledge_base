//! JSON and HTMX handlers of the link to Confluence. All of them need a signature, so that an
//! agent without the browser of the user can neither publish nor create a merge token.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;

use crate::{
    engine::{LinkMode, NewPage, PublishRequest},
    error::{EngineError, Result},
    server::{
        api::{build_doc_rel_path, hx_redirect, is_htmx, parse_payload, run_to_end},
        server::AppState,
        views::confluence::{render_import_preview, render_link_preview, render_merge_token},
    },
};

type DocumentPath = Path<(String, String)>;

fn document_url(project_id: &str, id: &str) -> String {
    format!("/projects/{project_id}/doc/{id}")
}

fn confluence_url(project_id: &str, id: &str) -> String {
    format!("/projects/{project_id}/doc/{id}/confluence")
}

fn given(value: Option<&String>) -> Option<&str> {
    value
        .map(|text| text.trim())
        .filter(|text| !text.is_empty())
}

#[derive(Deserialize)]
struct AddressRequest {
    url: String,
    #[serde(default)]
    profile: Option<String>,
}

pub async fn preview_import(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let request: AddressRequest = parse_payload(&headers, &body)?;
    let page = state
        .engine
        .preview_confluence_page(&slug, &request.url, given(request.profile.as_ref()))
        .await?;
    if is_htmx(&headers) {
        let project = state.engine.get_project_summary(&slug).await?;
        return Ok(render_import_preview(&project, &request.url, &page).into_response());
    }
    Ok(Json(page).into_response())
}

#[derive(Deserialize)]
struct ImportRequest {
    url: String,
    #[serde(default)]
    profile: Option<String>,
    #[serde(default)]
    rel_path: String,
    #[serde(default)]
    subproject_id: Option<String>,
    #[serde(default)]
    filename: Option<String>,
}

pub async fn import(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let request: ImportRequest = parse_payload(&headers, &body)?;
    let rel_path = build_doc_rel_path(
        &state,
        &slug,
        &request.rel_path,
        request.subproject_id.as_deref(),
        request.filename.as_deref(),
    )
    .await?;
    let engine = Arc::clone(&state.engine);
    let document = run_to_end(async move {
        let profile = given(request.profile.as_ref());
        engine
            .import_confluence_page(&slug, &request.url, profile, &rel_path)
            .await
    })
    .await?;
    if is_htmx(&headers) {
        return Ok(hx_redirect(&document_url(&project_id, &document.id)));
    }
    Ok((StatusCode::CREATED, Json(document)).into_response())
}

pub async fn preview_link(
    State(state): State<AppState>,
    Path((project_id, id)): DocumentPath,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let request: AddressRequest = parse_payload(&headers, &body)?;
    let review = state
        .engine
        .review_link(&slug, &id, &request.url, given(request.profile.as_ref()))
        .await?;
    if is_htmx(&headers) {
        return Ok(render_link_preview(&project_id, &id, &request.url, &review).into_response());
    }
    Ok(Json(review).into_response())
}

#[derive(Deserialize)]
struct LinkRequest {
    url: String,
    #[serde(default)]
    profile: Option<String>,
    /// `replace` or `keep`.
    mode: String,
    expected_hash: String,
}

pub async fn link(
    State(state): State<AppState>,
    Path((project_id, id)): DocumentPath,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let request: LinkRequest = parse_payload(&headers, &body)?;
    let mode = match request.mode.as_str() {
        "replace" => LinkMode::ReplaceWithPage,
        "keep" => LinkMode::KeepDocument,
        other => {
            return Err(EngineError::InvalidConfig(format!(
                "mode must be replace or keep, not '{other}'"
            )));
        }
    };
    let engine = Arc::clone(&state.engine);
    let document = run_to_end(async move {
        engine
            .link_confluence_page(
                &slug,
                &id,
                &request.url,
                given(request.profile.as_ref()),
                mode,
                &request.expected_hash,
            )
            .await
    })
    .await?;
    if is_htmx(&headers) {
        return Ok(hx_redirect(&document_url(&project_id, &document.id)));
    }
    Ok(Json(document).into_response())
}

#[derive(Deserialize)]
struct HashRequest {
    expected_hash: String,
}

pub async fn unlink(
    State(state): State<AppState>,
    Path((project_id, id)): DocumentPath,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let request: HashRequest = parse_payload(&headers, &body)?;
    let document = state
        .engine
        .unlink_confluence_page(&slug, &id, &request.expected_hash)
        .await?;
    if is_htmx(&headers) {
        return Ok(hx_redirect(&document_url(&project_id, &document.id)));
    }
    Ok(Json(document).into_response())
}

pub async fn check(
    State(state): State<AppState>,
    Path((project_id, id)): DocumentPath,
    headers: HeaderMap,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let engine = Arc::clone(&state.engine);
    let (target, document) = (slug.clone(), id.clone());
    run_to_end(async move { engine.check_confluence_page(&target, &document).await }).await?;
    if is_htmx(&headers) {
        return Ok(hx_redirect(&confluence_url(&project_id, &id)));
    }
    let status = state.engine.sync_state(&slug, &id).await?;
    Ok(Json(status).into_response())
}

#[derive(Deserialize)]
struct SeenRequest {
    expected_hash: String,
    /// The version of the page that the user looked at. A form sends it as text.
    version: Number,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(try_from = "serde_json::Value")]
struct Number(i64);

impl TryFrom<serde_json::Value> for Number {
    type Error = String;

    fn try_from(value: serde_json::Value) -> std::result::Result<Self, Self::Error> {
        value
            .as_i64()
            .or_else(|| value.as_str()?.parse().ok())
            .map(Self)
            .ok_or_else(|| "expected a number".to_string())
    }
}

/// A checkbox of a form sends `true`, and nothing if it is not set.
fn is_set(value: Option<&serde_json::Value>) -> bool {
    value.is_some_and(|value| value == true || value == "true")
}

pub async fn merge(
    State(state): State<AppState>,
    Path((project_id, id)): DocumentPath,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let request: SeenRequest = parse_payload(&headers, &body)?;
    let draft_id = state
        .engine
        .merge_into_draft(&slug, &id, &request.expected_hash, request.version.0)
        .await?;
    if is_htmx(&headers) {
        let url = format!("{}/edit", document_url(&project_id, &id));
        return Ok(hx_redirect(&url));
    }
    Ok(Json(json!({ "draft_id": draft_id })).into_response())
}

async fn settle(
    state: AppState,
    project_id: String,
    id: String,
    headers: HeaderMap,
    body: Bytes,
    take_page: bool,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let request: SeenRequest = parse_payload(&headers, &body)?;
    let engine = Arc::clone(&state.engine);
    let settled = run_to_end(async move {
        let (hash, version) = (&request.expected_hash, request.version.0);
        if take_page {
            engine.take_over_page(&slug, &id, hash, version).await
        } else {
            engine.resolve_drift(&slug, &id, hash, version).await
        }
    })
    .await?;
    if is_htmx(&headers) {
        return Ok(hx_redirect(&document_url(
            &project_id,
            &settled.document.id,
        )));
    }
    Ok(Json(settled).into_response())
}

pub async fn take_over(
    State(state): State<AppState>,
    Path((project_id, id)): DocumentPath,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    settle(state, project_id, id, headers, body, true).await
}

pub async fn resolve(
    State(state): State<AppState>,
    Path((project_id, id)): DocumentPath,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    settle(state, project_id, id, headers, body, false).await
}

#[derive(Deserialize)]
struct PublishBody {
    expected_hash: String,
    base_version: Number,
    /// `draft` or `current`.
    #[serde(default)]
    status: String,
    #[serde(default)]
    replace_draft: Option<serde_json::Value>,
}

pub async fn publish(
    State(state): State<AppState>,
    Path((project_id, id)): DocumentPath,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let body: PublishBody = parse_payload(&headers, &body)?;
    let request = PublishRequest {
        expected_hash: body.expected_hash,
        base_version: body.base_version.0,
        draft: body.status == "draft",
        replace_draft: is_set(body.replace_draft.as_ref()),
    };
    let engine = Arc::clone(&state.engine);
    let document = id.clone();
    let status =
        run_to_end(async move { engine.publish_document(&slug, &document, &request).await })
            .await?;
    if is_htmx(&headers) {
        return Ok(hx_redirect(&document_url(&project_id, &id)));
    }
    Ok(Json(status).into_response())
}

#[derive(Deserialize)]
struct NewPageBody {
    expected_hash: String,
    parent_url: String,
    #[serde(default)]
    profile: Option<String>,
    #[serde(default)]
    status: String,
}

pub async fn publish_new(
    State(state): State<AppState>,
    Path((project_id, id)): DocumentPath,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let body: NewPageBody = parse_payload(&headers, &body)?;
    let request = NewPage {
        expected_hash: body.expected_hash,
        parent_url: body.parent_url,
        profile: given(body.profile.as_ref()).map(str::to_string),
        draft: body.status == "draft",
    };
    let engine = Arc::clone(&state.engine);
    let document = id.clone();
    let status =
        run_to_end(async move { engine.publish_new_page(&slug, &document, &request).await })
            .await?;
    if is_htmx(&headers) {
        return Ok(hx_redirect(&document_url(&project_id, &id)));
    }
    Ok((StatusCode::CREATED, Json(status)).into_response())
}

pub async fn create_token(
    State(state): State<AppState>,
    Path((project_id, id)): DocumentPath,
    headers: HeaderMap,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let token = state.engine.create_merge_token(&slug, &id).await?;
    let mut response = if is_htmx(&headers) {
        let document = state.engine.read_document(&slug, &id).await?;
        render_merge_token(&slug, &document.rel_path, &token).into_response()
    } else {
        Json(token).into_response()
    };
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

pub async fn revoke_token(
    State(state): State<AppState>,
    Path((project_id, id)): DocumentPath,
    headers: HeaderMap,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    state.engine.revoke_merge_token(&slug, &id).await?;
    if is_htmx(&headers) {
        let url = format!("{}/changes", confluence_url(&project_id, &id));
        return Ok(hx_redirect(&url));
    }
    Ok(Json(json!({})).into_response())
}

/// Asks for the titles on the cards of a document. An open page reloads itself if one is new. A
/// failure is only logged, because the page is complete without them.
pub async fn refresh_cards(
    State(state): State<AppState>,
    Path((project_id, id)): DocumentPath,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let document = state.engine.read_document(&slug, &id).await?;
    let engine = &state.engine;
    match engine
        .refresh_cards(&slug, &document.rel_path, &document.content)
        .await
    {
        Ok(true) => engine.show_changes(),
        Ok(false) => {}
        Err(err) => tracing::info!(code = err.code(), "the titles of cards could not be loaded"),
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}
