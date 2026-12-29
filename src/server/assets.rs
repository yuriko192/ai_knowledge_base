use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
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

pub async fn serve_static(Path(path): Path<String>, request: HeaderMap) -> Response {
    let trimmed = path.trim_start_matches('/');
    match StaticAssets::get(trimmed) {
        Some(file) => {
            let hash: String = file
                .metadata
                .sha256_hash()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            let etag = format!("\"{hash}\"");
            let unchanged = request
                .get(header::IF_NONE_MATCH)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.split(',').any(|tag| tag.trim() == etag));
            let mut resp = if unchanged {
                StatusCode::NOT_MODIFIED.into_response()
            } else {
                let mut resp = (StatusCode::OK, file.data.into_owned()).into_response();
                resp.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static(content_type_for(trimmed)),
                );
                resp
            };
            let headers = resp.headers_mut();
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            // A hash is only hex, so this cannot fail.
            if let Ok(value) = HeaderValue::from_str(&etag) {
                headers.insert(header::ETAG, value);
            }
            resp
        }
        None => (StatusCode::NOT_FOUND, "Not Found").into_response(),
    }
}

#[derive(Deserialize)]
pub struct AssetQuery {
    commit: Option<String>,
}

/// An SVG or HTML file from this address could run scripts with the rights of the Web UI, so every
/// file is sandboxed and only images are shown in the browser.
pub(super) fn file_response(bytes: Vec<u8>, mime: &'static str) -> Response {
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
    resp
}

/// A file from `_assets/`.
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

    Ok(file_response(bytes, mime))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_unchanged_static_file_is_not_sent_again() {
        let path = StaticAssets::iter()
            .next()
            .expect("the frontend is built")
            .to_string();
        let get = async |tag: Option<&str>| {
            let mut request = HeaderMap::new();
            if let Some(tag) = tag {
                request.insert(header::IF_NONE_MATCH, tag.parse().unwrap());
            }
            let response = serve_static(Path(path.clone()), request).await;
            let (parts, body) = response.into_parts();
            let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            (parts.status, parts.headers, body)
        };

        let (status, headers, body) = get(None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body[..], StaticAssets::get(&path).unwrap().data[..]);
        let etag = headers[header::ETAG].to_str().unwrap();

        for tags in [etag.to_string(), format!("\"old\", {etag}")] {
            let (status, headers, body) = get(Some(&tags)).await;
            assert_eq!(status, StatusCode::NOT_MODIFIED);
            assert_eq!(headers[header::ETAG], etag);
            assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
            assert!(body.is_empty());
        }
        assert_eq!(get(Some("\"old\"")).await.0, StatusCode::OK);
    }
}
