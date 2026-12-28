use axum::{
    body::Body,
    extract::{Path, State},
    response::Response,
};

use crate::{
    error::{EngineError, Result},
    server::{
        AppState,
        draft_api::{receive_upload, uploaded},
    },
};

/// The body is the file. It is not an MCP call, so errors are those of `/api`.
pub(crate) async fn upload(
    State(state): State<AppState>,
    Path((project_id, draft_id, filename)): Path<(String, String, String)>,
    body: Body,
) -> Result<Response> {
    let engine = &state.engine;
    let slug = engine.resolve_project_slug(&project_id).await?;
    let folder = engine.upload_folder(&slug, &draft_id).await?;
    let upload = receive_upload(&folder, body.into_data_stream(), |err| {
        EngineError::InvalidConfig(format!("invalid upload: {err}"))
    })
    .await?;
    let (added, markdown) = engine
        .add_attachment(&slug, &draft_id, &filename, upload)
        .await?;
    Ok(uploaded(&added, &markdown))
}
