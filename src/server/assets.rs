use axum::{
    extract::{Path, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use rust_embed::Embed;
use serde::Deserialize;

use crate::{
    attachment,
    error::{EngineError, Result},
    path::RESERVED_ASSETS_DIR,
    server::server::AppState,
};

#[derive(Embed)]
#[folder = "static/dist/"]
struct StaticAssets;

fn content_type_for(path: &str) -> &'static str {
    if path.ends_with(".js") || path.ends_with(".mjs") {
        "application/javascript; charset=utf-8"
    } else if path.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if path.ends_with(".svg") {
        "image/svg+xml"
    } else if path.ends_with(".png") {
        "image/png"
    } else if path.ends_with(".woff2") {
        "font/woff2"
    } else if path.ends_with(".map") {
        "application/json; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

pub async fn serve_static(Path(path): Path<String>) -> Response {
    let trimmed = path.trim_start_matches('/');
    match StaticAssets::get(trimmed) {
        Some(file) => {
            let mut resp = (StatusCode::OK, file.data.into_owned()).into_response();
            let headers = resp.headers_mut();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static(content_type_for(trimmed)),
            );
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            resp
        }
        None => (StatusCode::NOT_FOUND, "Not Found").into_response(),
    }
}

#[derive(Deserialize)]
pub struct AssetQuery {
    commit: Option<String>,
}

/// A file from `_assets/`. An SVG or HTML file from this address could run scripts with the rights
/// of the Web UI, so every response is sandboxed and only images are shown in the browser.
pub async fn serve_attachment(
    State(state): State<AppState>,
    Path((project_id, path)): Path<(String, String)>,
    Query(query): Query<AssetQuery>,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let handle = state.engine.get_project_handle(&slug).await?;
    let rel_path = format!("{RESERVED_ASSETS_DIR}/{path}");
    let file = attachment::asset_path(&handle.root_dir, &rel_path)?;
    let missing = || EngineError::AttachmentNotFound(rel_path.clone());
    let bytes = match &query.commit {
        Some(commit) => state.engine.asset_at(&slug, commit, &rel_path).await?,
        None => {
            if !std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_file()) {
                return Err(missing());
            }
            tokio::fs::read(&file).await.map_err(|_| missing())?
        }
    };
    let name = rel_path.rsplit('/').next().unwrap_or(&rel_path);
    let mime = attachment::mime_type(&bytes, name);

    let mut resp = (StatusCode::OK, bytes).into_response();
    let headers = resp.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    if !mime.starts_with("image/") {
        headers.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment"),
        );
    }
    Ok(resp)
}
