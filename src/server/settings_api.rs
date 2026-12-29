//! The Ollama address and the Confluence profiles. No response contains a token.

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;
use zeroize::Zeroizing;

use crate::{
    error::Result,
    server::{api::parse_payload, server::AppState},
};

#[derive(Deserialize)]
struct ProfileRequest {
    /// The name of the edited profile, if the form changes it.
    #[serde(default)]
    previous_name: String,
    base_url: String,
    email: String,
    #[serde(default)]
    api_token: String,
}

#[derive(Deserialize)]
struct EmbeddingsRequest {
    base_url: String,
}

pub async fn save_embeddings(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let request: EmbeddingsRequest = parse_payload(&headers, &body)?;
    state.engine.save_ollama_url(&request.base_url).await?;
    Ok(Json(json!({})).into_response())
}

pub async fn list_profiles(State(state): State<AppState>) -> Result<Response> {
    let profiles = state.engine.confluence_profiles().await?;
    Ok(Json(json!({ "profiles": profiles })).into_response())
}

pub async fn save_profile(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let request: ProfileRequest = parse_payload(&headers, &body)?;
    let token = Zeroizing::new(request.api_token);
    let (engine, url, email) = (&state.engine, &request.base_url, &request.email);
    match request.previous_name.as_str() {
        "" => {
            engine
                .save_confluence_profile(&name, url, email, token)
                .await?
        }
        previous => {
            engine
                .rename_confluence_profile(previous, &name, url, email, token)
                .await?
        }
    }
    Ok(Json(json!({})).into_response())
}

pub async fn test_profile(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Response> {
    state.engine.test_confluence_profile(&name).await?;
    Ok(Json(json!({})).into_response())
}

pub async fn delete_profile(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Response> {
    state.engine.delete_confluence_profile(&name).await?;
    Ok(Json(json!({})).into_response())
}
