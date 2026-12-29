//! What a request has to show before any handler runs.

use std::{
    net::{IpAddr, Ipv6Addr, SocketAddr},
    sync::LazyLock,
};

use axum::{
    body::{Body, HttpBody, to_bytes},
    extract::{ConnectInfo, OriginalUri, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use jiff::Timestamp;
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, watch};
use tokio_stream::{StreamExt, wrappers::ReceiverStream};

use crate::{
    attachment::MAX_ATTACHMENT_BYTES,
    auth::session::{CookieHash, SignedRequest, cookie_hash},
    config::McpAccess,
    error::{EngineError, Result},
    server::{server::AppState, views::layout::INLINE_SCRIPT},
};

/// A file, plus the form data around it.
const MAX_SIGNED_BODY: usize = MAX_ATTACHMENT_BYTES as usize + 1024 * 1024;

static PAGE_POLICY: LazyLock<String> = LazyLock::new(|| {
    let hash = STANDARD.encode(Sha256::digest(INLINE_SCRIPT.as_bytes()));
    format!(
        "default-src 'self'; script-src 'self' 'sha256-{hash}'; style-src 'self' 'unsafe-inline'; \
         img-src * data:; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; \
         base-uri 'none'; object-src 'none'"
    )
});

/// The session of a signed request.
#[derive(Clone, Copy)]
pub struct CurrentSession(pub CookieHash);

fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
}

/// Browsers do not separate cookies by port, so the name does.
pub fn cookie_name(port: u16) -> String {
    format!("ak_session_{port}")
}

pub fn session_cookie(headers: &HeaderMap, port: u16) -> Option<CookieHash> {
    let name = cookie_name(port);
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, token)| cookie_hash(token))
}

/// Stops other websites from sending requests with the browser of the user.
fn check_origin(method: &Method, headers: &HeaderMap) -> Result<()> {
    let foreign = Err(EngineError::InvalidSignature);
    match headers.get(header::ORIGIN) {
        Some(origin) => {
            let authority = origin
                .to_str()
                .ok()
                .and_then(|origin| origin.split_once("://"))
                .map(|(_, authority)| authority);
            let host = header_text(headers, "host");
            if !authority.is_some_and(|authority| authority.eq_ignore_ascii_case(host)) {
                return foreign;
            }
        }
        None if method != Method::GET && method != Method::HEAD => return foreign,
        None => {}
    }
    // Browsers do not send it over plain HTTP to another computer.
    if headers
        .get("sec-fetch-site")
        .is_some_and(|site| site.as_bytes() != b"same-origin")
    {
        return foreign;
    }
    Ok(())
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Who may use `/mcp` and the upload address below it.
pub async fn mcp(State(state): State<AppState>, request: Request, next: Next) -> Response {
    // Browsers send it with every write, and agents do not.
    if request.headers().contains_key(header::ORIGIN) {
        return (
            StatusCode::FORBIDDEN,
            "Requests from websites are not accepted.",
        )
            .into_response();
    }
    if state.engine.mcp_access().await == McpAccess::Local {
        let peer = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0.ip());
        let listening = state
            .engine
            .address()
            .and_then(|address| address.parse::<SocketAddr>().ok())
            .map(|address| address.ip());
        let host = header_text(request.headers(), "host");
        if !peer.is_some_and(|peer| is_local(peer, host, listening)) {
            return EngineError::McpLocalOnly.into_response();
        }
    }
    next.run(request).await
}

/// `Host` counts too, because behind a proxy on this computer every connection comes from it.
fn is_local(peer: IpAddr, host: &str, listening: Option<IpAddr>) -> bool {
    let listening = listening
        .map(|ip| ip.to_canonical())
        .filter(|ip| !ip.is_unspecified());
    let peer = peer.to_canonical();
    if !peer.is_loopback() && Some(peer) != listening {
        return false;
    }
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split_once(']').map_or("", |(name, _)| name),
        None => host.rsplit_once(':').map_or(host, |(name, _)| name),
    };
    name.eq_ignore_ascii_case("localhost")
        || name.parse::<IpAddr>().is_ok_and(|ip| {
            ip == IpAddr::from([127, 0, 0, 1])
                || ip == IpAddr::from(Ipv6Addr::LOCALHOST)
                || Some(ip) == listening
        })
}

/// For setup, login and `session-key`, which cannot be signed.
pub async fn unsigned(request: Request, next: Next) -> Response {
    let response = match check_origin(request.method(), request.headers()) {
        Ok(()) => next.run(request).await,
        Err(err) => err.into_response(),
    };
    no_store(response)
}

async fn verify(state: &AppState, request: Request) -> Result<(Request, watch::Receiver<()>)> {
    let (mut parts, body) = request.into_parts();
    check_origin(&parts.method, &parts.headers)?;
    let cookie = session_cookie(&parts.headers, state.port).ok_or(EngineError::LoginRequired)?;
    // The router removes `/api` from `parts.uri`.
    let uri = parts
        .extensions
        .get::<OriginalUri>()
        .map_or(&parts.uri, |original| &original.0);
    let content_hash = header_text(&parts.headers, "x-content-sha256");
    let ended = state.engine.auth().verify(
        &cookie,
        &SignedRequest {
            method: parts.method.as_str(),
            path_and_query: uri.path_and_query().map_or("", |path| path.as_str()),
            key_id: header_text(&parts.headers, "x-key-id"),
            timestamp: header_text(&parts.headers, "x-timestamp"),
            nonce: header_text(&parts.headers, "x-nonce"),
            content_hash,
            signature: header_text(&parts.headers, "x-signature"),
        },
        Timestamp::now().as_millisecond(),
    )?;
    let bytes = to_bytes(body, MAX_SIGNED_BODY)
        .await
        .map_err(|_| EngineError::AttachmentTooLarge(MAX_ATTACHMENT_BYTES / (1024 * 1024)))?;
    let actual: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if actual != content_hash {
        return Err(EngineError::InvalidSignature);
    }
    parts.extensions.insert(CurrentSession(cookie));
    Ok((Request::from_parts(parts, Body::from(bytes)), ended))
}

/// Ends a response that stays open once its session does.
fn end_with_session(response: Response, mut ended: watch::Receiver<()>) -> Response {
    if response.body().size_hint().exact().is_some() {
        return response;
    }
    let (parts, body) = response.into_parts();
    let (sender, receiver) = mpsc::channel(1);
    tokio::spawn(async move {
        let mut chunks = body.into_data_stream();
        let forward = async {
            loop {
                let chunk = tokio::select! {
                    chunk = chunks.next() => chunk,
                    () = sender.closed() => break,
                };
                let Some(chunk) = chunk else { break };
                if sender.send(chunk).await.is_err() {
                    break;
                }
            }
        };
        tokio::select! {
            biased;
            _ = ended.changed() => {}
            () = forward => {}
        }
    });
    Response::from_parts(parts, Body::from_stream(ReceiverStream::new(receiver)))
}

/// Every `/api` route except the three without a signature.
pub async fn signed(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let for_auth = request
        .extensions()
        .get::<OriginalUri>()
        .is_some_and(|uri| uri.path().starts_with("/api/auth/"));
    let response = match verify(&state, request).await {
        Ok((request, ended)) => end_with_session(next.run(request).await, ended),
        Err(err) => err.into_response(),
    };
    if for_auth {
        no_store(response)
    } else {
        response
    }
}

pub async fn page_headers(request: Request, next: Next) -> Response {
    let mut response = no_store(next.run(request).await);
    if let Ok(policy) = HeaderValue::from_str(&PAGE_POLICY) {
        response
            .headers_mut()
            .insert(header::CONTENT_SECURITY_POLICY, policy);
    }
    response
}

fn encode_query_value(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

/// Pages need a session, but no signature, because a browser cannot sign the opening of a page.
pub async fn page(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let auth = state.engine.auth();
    if !auth.has_password() {
        return no_store(Redirect::to("/setup").into_response());
    }
    let logged_in =
        session_cookie(request.headers(), state.port).is_some_and(|c| auth.has_session(&c));
    if !logged_in {
        let next_page = request
            .uri()
            .path_and_query()
            .map_or("/", |path| path.as_str());
        let login = format!("/login?next={}", encode_query_value(next_page));
        return no_store(Redirect::to(&login).into_response());
    }
    page_headers(request, next).await
}

pub async fn file(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let logged_in = session_cookie(request.headers(), state.port)
        .is_some_and(|c| state.engine.auth().has_session(&c));
    if !logged_in {
        return EngineError::LoginRequired.into_response();
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    // A file of Confluence must not stay in the browser at all.
    if headers
        .get(header::CACHE_CONTROL)
        .is_none_or(|value| value != "no-store")
    {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-cache"),
        );
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(values: &[(&'static str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in values {
            headers.append(*name, value.parse().unwrap());
        }
        headers
    }

    #[test]
    fn the_cookie_of_another_port_is_ignored() {
        let two = headers(&[("cookie", "ak_session_1=a; ak_session_2=b")]);
        assert_eq!(session_cookie(&two, 1), Some(cookie_hash("a")));
        assert_eq!(session_cookie(&two, 2), Some(cookie_hash("b")));
        assert_eq!(session_cookie(&two, 3), None);
        let split = headers(&[("cookie", "other=x"), ("cookie", "ak_session_1=a")]);
        assert_eq!(session_cookie(&split, 1), Some(cookie_hash("a")));
    }

    #[test]
    fn a_request_from_another_website_is_refused() {
        let host = ("host", "192.168.0.2:6900");
        let own = ("origin", "http://192.168.0.2:6900");
        for (method, values, accepted) in [
            (Method::POST, vec![host, own], true),
            (Method::POST, vec![host], false),
            (Method::GET, vec![host], true),
            (Method::HEAD, vec![host], true),
            (Method::GET, vec![host, ("origin", "http://evil")], false),
            (
                Method::POST,
                vec![host, ("origin", "http://192.168.0.2:6901")],
                false,
            ),
            (Method::POST, vec![host, ("origin", "null")], false),
            (
                Method::POST,
                vec![host, own, ("sec-fetch-site", "same-origin")],
                true,
            ),
            (
                Method::POST,
                vec![host, own, ("sec-fetch-site", "same-site")],
                false,
            ),
            (
                Method::GET,
                vec![host, ("sec-fetch-site", "cross-site")],
                false,
            ),
        ] {
            let result = check_origin(&method, &headers(&values));
            assert_eq!(result.is_ok(), accepted, "{method} {values:?}");
        }
    }

    #[test]
    fn only_this_computer_counts_as_local() {
        let any = "0.0.0.0";
        for (peer, host, listening, accepted) in [
            ("127.0.0.1", "127.0.0.1:6900", any, true),
            ("127.0.0.1", "localhost", any, true),
            ("127.0.0.1", "LocalHost:1", any, true),
            ("::1", "[::1]:6900", "::", true),
            ("::ffff:127.0.0.1", "localhost:6900", "::", true),
            ("192.168.0.2", "192.168.0.2:6900", "192.168.0.2", true),
            ("::ffff:192.168.0.2", "localhost", "192.168.0.2", true),
            // Another computer, also with a forged `Host`.
            ("192.168.0.9", "localhost:6900", any, false),
            ("192.168.0.9", "192.168.0.2:6900", "192.168.0.2", false),
            ("::ffff:192.168.0.9", "localhost", "::", false),
            // A proxy on this computer that keeps `Host`.
            ("127.0.0.1", "docs.example.com", any, false),
            ("127.0.0.1", "192.168.0.2:6900", any, false),
            ("127.0.0.1", "localhost.evil.com", any, false),
            ("127.0.0.1", "0.0.0.0:6900", any, false),
            ("127.0.0.1", "[::1", any, false),
            ("127.0.0.1", "", any, false),
        ] {
            assert_eq!(
                is_local(
                    peer.parse().unwrap(),
                    host,
                    Some(listening.parse().unwrap())
                ),
                accepted,
                "{peer} {host} {listening}"
            );
        }
        assert!(is_local("127.0.0.1".parse().unwrap(), "localhost", None));
        assert!(!is_local("10.0.0.1".parse().unwrap(), "10.0.0.1", None));
    }

    #[test]
    fn the_next_page_is_one_query_value() {
        assert_eq!(
            encode_query_value("/a%20b?x=1&y=ü#z"),
            "/a%2520b%3Fx%3D1%26y%3D%C3%BC%23z"
        );
    }
}
