//! Setup, login, logout and the password.

use std::net::SocketAddr;

use axum::{
    Extension, Json,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, HeaderValue, header},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::json;
use zeroize::Zeroizing;

use crate::{
    auth::session::{NewSession, SessionKey, parse_public_key},
    error::{EngineError, Result},
    server::{
        api::parse_payload,
        guard::{CurrentSession, cookie_name, session_cookie},
        server::AppState,
    },
};

/// 400 days, the longest that Chrome keeps a cookie.
const COOKIE_SECONDS: u32 = 34_560_000;

#[derive(Deserialize)]
struct Credentials {
    password: String,
    public_key: String,
}

#[derive(Deserialize)]
struct PasswordChange {
    current_password: String,
    new_password: String,
}

fn key_reply(key: &SessionKey) -> Json<serde_json::Value> {
    Json(json!({
        "key_id": key.key_id,
        "wrap_key": STANDARD.encode(*key.wrap_key),
        "server_time": Timestamp::now().as_millisecond(),
    }))
}

fn set_cookie(response: &mut Response, request: &HeaderMap, port: u16, token: &str, age: u32) {
    let secure = request
        .get(header::ORIGIN)
        .is_some_and(|origin| origin.as_bytes().starts_with(b"https://"));
    let cookie = format!(
        "{}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={age}{}",
        cookie_name(port),
        if secure { "; Secure" } else { "" }
    );
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
}

fn logged_in(headers: &HeaderMap, port: u16, session: &NewSession) -> Response {
    let mut response = key_reply(&session.key).into_response();
    set_cookie(
        &mut response,
        headers,
        port,
        &session.cookie,
        COOKIE_SECONDS,
    );
    response
}

fn logged_out(headers: &HeaderMap, port: u16) -> Response {
    let mut response = Json(json!({})).into_response();
    set_cookie(&mut response, headers, port, "", 0);
    response
}

pub async fn setup(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let request: Credentials = parse_payload(&headers, &body)?;
    let password = Zeroizing::new(request.password);
    let session = state
        .engine
        .setup_password(password, &request.public_key)
        .await?;
    Ok(logged_in(&headers, state.port, &session))
}

pub async fn login(
    State(state): State<AppState>,
    ConnectInfo(client): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let request: Credentials = parse_payload(&headers, &body)?;
    let password = Zeroizing::new(request.password);
    let public_key = parse_public_key(&request.public_key)?;
    let old = session_cookie(&headers, state.port);
    let session = state
        .engine
        .auth()
        .login(client.ip(), password, public_key, old)
        .await?;
    Ok(logged_in(&headers, state.port, &session))
}

pub async fn session_key(State(state): State<AppState>, headers: HeaderMap) -> Result<Response> {
    let cookie = session_cookie(&headers, state.port).ok_or(EngineError::LoginRequired)?;
    let key = state.engine.auth().session_key(&cookie)?;
    Ok(key_reply(&key).into_response())
}

pub async fn logout(
    State(state): State<AppState>,
    Extension(CurrentSession(cookie)): Extension<CurrentSession>,
    headers: HeaderMap,
) -> Response {
    state.engine.auth().logout(&cookie);
    logged_out(&headers, state.port)
}

pub async fn lock(State(state): State<AppState>, headers: HeaderMap) -> Response {
    state.engine.auth().lock();
    logged_out(&headers, state.port)
}

pub async fn change_password(
    State(state): State<AppState>,
    ConnectInfo(client): ConnectInfo<SocketAddr>,
    Extension(CurrentSession(cookie)): Extension<CurrentSession>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let request: PasswordChange = parse_payload(&headers, &body)?;
    state
        .engine
        .change_password(
            client.ip(),
            &cookie,
            Zeroizing::new(request.current_password),
            Zeroizing::new(request.new_password),
        )
        .await?;
    Ok(Json(json!({})).into_response())
}
