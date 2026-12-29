use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::StatusCode,
    middleware,
    routing::{delete, get, post, put},
};
use jiff::Timestamp;
use tokio::net::TcpListener;

use crate::{
    attachment::MAX_ATTACHMENT_BYTES,
    config::McpAccess,
    engine::KnowledgeEngine,
    error::{EngineError, Result},
    mcp,
    server::{
        api, assets, auth_api, confluence_api, confluence_pages, draft_api, guard, history_pages,
        pages, search_api, settings_api,
    },
    trash,
    watcher::watch_data_dir,
};

/// A request can carry the whole text of a document, so it gets the same limit as a file.
const MAX_BODY_BYTES: usize = MAX_ATTACHMENT_BYTES as usize;

#[derive(Clone)]
pub struct AppState {
    pub engine: Arc<KnowledgeEngine>,
    /// The port that the server listens on. It is part of the name of the session cookie.
    pub port: u16,
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        // Public & static routes
        .route("/health", get(api::health))
        .route("/static/{*path}", get(assets::serve_static))
        .merge(page_router(state.clone()))
        .merge(api_router(state.clone()))
        .merge(mcp_router(state.clone()))
        .with_state(state)
}

// The agent endpoint. It has its own guard, and neither a session nor a signature.
fn mcp_router(state: AppState) -> Router<AppState> {
    let path = state.engine.mcp_path().to_string();
    Router::new()
        .route_service(&path, mcp::service(state.clone()))
        .route(
            &format!("{path}/attachments/{{project_id}}/{{draft_id}}/{{filename}}"),
            put(mcp::upload),
        )
        .route_layer(middleware::from_fn_with_state(state, guard::mcp))
}

// Server-rendered HTML pages (Maud)
fn page_router(state: AppState) -> Router<AppState> {
    let open = Router::new()
        .route("/setup", get(pages::setup_page))
        .route("/login", get(pages::login_page))
        .route_layer(middleware::from_fn(guard::page_headers));
    let files = Router::new()
        .route(
            "/projects/{project_id}/assets/{*path}",
            get(assets::serve_attachment),
        )
        .route(
            "/projects/{project_id}/doc/{id}/confluence/files/{attachment_id}",
            get(confluence_pages::confluence_file),
        )
        .route_layer(middleware::from_fn_with_state(state.clone(), guard::file));
    let pages = Router::new()
        .route("/", get(pages::dashboard))
        .route("/settings", get(pages::settings_page))
        .nest(
            "/projects/{project_id}",
            Router::new()
                .route("/", get(pages::project_overview))
                .route("/settings", get(pages::project_settings))
                .route("/new", get(pages::new_document_page))
                .route(
                    "/subprojects/{subproject_id}",
                    get(pages::subproject_overview),
                )
                .route("/import", get(confluence_pages::import_page))
                .route("/doc/{id}", get(pages::document_view))
                .route(
                    "/doc/{id}/confluence",
                    get(confluence_pages::confluence_page),
                )
                .route(
                    "/doc/{id}/confluence/link",
                    get(confluence_pages::link_page),
                )
                .route(
                    "/doc/{id}/confluence/changes",
                    get(confluence_pages::changes_page),
                )
                .route(
                    "/doc/{id}/confluence/publish",
                    get(confluence_pages::publish_page),
                )
                .route("/doc/{id}/edit", get(history_pages::document_edit))
                .route("/drafts/{draft_id}/edit", get(history_pages::draft_edit))
                .route("/doc/{id}/history", get(history_pages::document_history))
                .route(
                    "/doc/{id}/history/{commit_hash}",
                    get(history_pages::document_version),
                )
                .route("/history", get(history_pages::project_history))
                .route("/commits/{commit_hash}", get(history_pages::commit))
                .route(
                    "/commits/{commit_hash}/revert",
                    get(history_pages::revert_preview),
                ),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            pages::with_revision,
        ))
        .route_layer(middleware::from_fn_with_state(state, guard::page));
    open.merge(files).merge(pages)
}

// API & HTMX endpoints. A new route belongs in `signed`, which also covers unknown addresses.
fn api_router(state: AppState) -> Router<AppState> {
    let unsigned = Router::new()
        .route("/auth/setup", post(auth_api::setup))
        .route("/auth/login", post(auth_api::login))
        .route("/auth/session-key", post(auth_api::session_key))
        .layer(middleware::from_fn(guard::unsigned));
    let signed = Router::new()
        .route("/auth/logout", post(auth_api::logout))
        .route("/auth/lock", post(auth_api::lock))
        .route("/auth/password", put(auth_api::change_password))
        .route("/settings/embeddings", put(settings_api::save_embeddings))
        .route(
            "/settings/confluence/profiles",
            get(settings_api::list_profiles),
        )
        .route(
            "/settings/confluence/profiles/{name}",
            put(settings_api::save_profile).delete(settings_api::delete_profile),
        )
        .route(
            "/settings/confluence/profiles/{name}/test",
            post(settings_api::test_profile),
        )
        .route("/search", get(search_api::search))
        .route("/search/status", get(search_api::status))
        .route("/search/reindex", post(search_api::reindex))
        .route("/system/projects", get(api::list_projects))
        .route("/system/projects/refresh", post(api::refresh_projects))
        .route("/system/projects/order", put(api::reorder_projects))
        .route("/events", get(api::events))
        .route("/preview", post(api::preview_markdown))
        .route("/projects", post(api::create_project))
        .merge(project_router())
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(state, guard::signed));
    Router::new().nest("/api", signed.merge(unsigned))
}

fn project_router() -> Router<AppState> {
    Router::new().nest(
        "/projects/{project_id}",
        Router::new()
            .route("/", delete(api::delete_project))
            .route("/recover", post(api::recover_project))
            .route(
                "/subprojects/{subproject_id}",
                delete(api::delete_subproject),
            )
            .route(
                "/subprojects/{subproject_id}/move",
                post(api::move_subproject),
            )
            .route("/config", put(api::update_project_config))
            .route("/rename", post(api::rename_project))
            .route("/subprojects", post(api::create_subproject))
            .route("/subprojects/rename", post(api::rename_subproject))
            .route("/order", put(api::reorder_entries))
            .route(
                "/documents",
                get(api::list_documents).post(api::create_document),
            )
            .route(
                "/documents/{id}",
                get(api::read_document)
                    .put(api::update_document)
                    .delete(api::delete_document),
            )
            .route("/documents/{id}/rename", post(api::rename_document))
            .route("/documents/{id}/move", post(api::move_document))
            .route("/documents/{id}/history", get(draft_api::document_history))
            .route("/documents/{id}/restore", post(draft_api::restore_document))
            .route("/confluence/preview", post(confluence_api::preview_import))
            .route("/confluence/import", post(confluence_api::import))
            .nest("/documents/{id}/confluence", confluence_router())
            .route("/commits", get(draft_api::list_commits))
            .route("/commits/{commit_hash}", get(draft_api::get_commit))
            .route("/commits/{commit_hash}/revert", post(draft_api::revert))
            .route(
                "/drafts",
                get(draft_api::list_drafts).post(draft_api::create_draft),
            )
            .route(
                "/drafts/{draft_id}",
                get(draft_api::get_draft).delete(draft_api::discard_draft),
            )
            .route("/drafts/{draft_id}/diff", get(draft_api::draft_diff))
            .route("/drafts/{draft_id}/changes", post(draft_api::change_draft))
            .route("/drafts/{draft_id}/stream", get(draft_api::draft_stream))
            .route("/drafts/{draft_id}/save", post(draft_api::save_draft))
            .route(
                "/drafts/{draft_id}/attachments",
                get(draft_api::list_attachments)
                    .post(draft_api::upload_attachment)
                    // The limit of 50 MB is checked while receiving.
                    .layer(DefaultBodyLimit::disable()),
            )
            .route(
                "/drafts/{draft_id}/attachments/{attachment_id}",
                delete(draft_api::delete_attachment),
            ),
    )
}

fn confluence_router() -> Router<AppState> {
    Router::new()
        .route("/link/preview", post(confluence_api::preview_link))
        .route("/link", post(confluence_api::link))
        .route("/unlink", post(confluence_api::unlink))
        .route("/check", post(confluence_api::check))
        .route("/merge", post(confluence_api::merge))
        .route("/take-over", post(confluence_api::take_over))
        .route("/resolve", post(confluence_api::resolve))
        .route("/publish", post(confluence_api::publish))
        .route("/publish-new", post(confluence_api::publish_new))
        .route(
            "/merge-token",
            post(confluence_api::create_token).delete(confluence_api::revoke_token),
        )
        .route("/cards", post(confluence_api::refresh_cards))
}

pub async fn run_server(engine: Arc<KnowledgeEngine>, host: &str, port: u16) -> Result<()> {
    let addr_str = format!("{host}:{port}");
    let addr: SocketAddr = addr_str.parse().map_err(|e| {
        EngineError::InvalidConfig(format!("invalid bind address '{addr_str}': {e}"))
    })?;

    tokio::spawn(erase_old_trash_daily(engine.data_dir().to_path_buf()));
    tokio::spawn(watch_data_dir(Arc::clone(&engine)));
    let search = Arc::clone(&engine);
    tokio::spawn(async move { search.run_search_tasks().await });
    let checks = Arc::clone(&engine);
    tokio::spawn(async move { checks.run_confluence_checks().await });
    let streams = Arc::clone(&engine);
    let listener = TcpListener::bind(addr).await?;
    let local_addr = listener.local_addr()?;
    engine.set_address(local_addr.to_string());
    engine.warn_if_no_password();
    if engine.mcp_access().await == McpAccess::Network {
        tracing::warn!(
            "Agents can connect from the network. Everyone who can reach this server can read and \
             change all documents without a password."
        );
    }
    let app = build_router(AppState {
        engine,
        port: local_addr.port(),
    });

    tracing::info!(url = %format!("http://{local_addr}"), "cowrite server listening");
    println!("cowrite listening on http://{local_addr}");

    let app = app.into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, app)
        // An open stream would keep the server from shutting down.
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            streams.stop_streams();
        })
        .await?;

    tracing::info!("cowrite server shut down cleanly");
    Ok(())
}

/// The first tick is immediate, so the trash is also checked at startup.
async fn erase_old_trash_daily(data_dir: PathBuf) {
    let mut interval = tokio::time::interval(Duration::from_secs(24 * 60 * 60));
    loop {
        interval.tick().await;
        let data_dir = data_dir.clone();
        let erased =
            tokio::task::spawn_blocking(move || trash::erase_old(&data_dir, Timestamp::now()))
                .await;
        if let Err(err) = erased {
            tracing::warn!(error = %err, "the trash check failed");
        }
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::auth::vault;
    use crate::confluence::fake::Fake;

    struct Reply {
        status: u16,
        head: String,
        body: String,
    }

    impl Reply {
        fn json(&self) -> Value {
            serde_json::from_str(&self.body).unwrap()
        }

        fn header(&self, name: &str) -> Option<&str> {
            self.head.lines().find_map(|line| {
                let (key, value) = line.split_once(": ")?;
                key.eq_ignore_ascii_case(name).then_some(value)
            })
        }

        fn error_code(&self) -> String {
            self.json()["error"]["code"].as_str().unwrap().to_string()
        }
    }

    struct TestServer {
        dir: tempfile::TempDir,
        engine: Arc<KnowledgeEngine>,
        addr: SocketAddr,
        project: String,
        cookie: String,
        key_id: String,
    }

    fn signing_key() -> SigningKey {
        SigningKey::from_bytes(&[7; 32])
    }

    impl TestServer {
        async fn start() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let (engine, _) = KnowledgeEngine::open(dir.path().to_path_buf()).unwrap();
            let project = engine
                .create_project("proj", "Proj", None)
                .await
                .unwrap()
                .id;
            let engine = Arc::new(engine);
            let public_key = STANDARD.encode(signing_key().verifying_key().to_bytes());
            let session = engine
                .setup_password("correct horse battery".to_string().into(), &public_key)
                .await
                .unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let app = build_router(AppState {
                engine: Arc::clone(&engine),
                port: addr.port(),
            })
            .into_make_service_with_connect_info::<SocketAddr>();
            tokio::spawn(async move { axum::serve(listener, app).await });
            Self {
                dir,
                engine,
                addr,
                project,
                cookie: session.cookie,
                key_id: session.key.key_id,
            }
        }

        /// The headers that a logged-in browser adds.
        fn signed(&self, method: &str, path: &str, body: &str) -> String {
            let timestamp = Timestamp::now().as_millisecond();
            let nonce = STANDARD.encode(vault::random::<16>().unwrap());
            let hash: String = Sha256::digest(body.as_bytes())
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            let text = format!("ak-v1\n{method}\n{path}\n{timestamp}\n{nonce}\n{hash}");
            let signature = STANDARD.encode(signing_key().sign(text.as_bytes()).to_bytes());
            format!(
                "Origin: http://x\r\nCookie: ak_session_{}={}\r\nX-Key-Id: {}\r\nX-Timestamp: {timestamp}\r\n\
                 X-Nonce: {nonce}\r\nX-Content-SHA256: {hash}\r\nX-Signature: {signature}\r\n",
                self.addr.port(),
                self.cookie,
                self.key_id,
            )
        }

        async fn send(&self, method: &str, path: &str, headers: &str, body: &str) -> Reply {
            let signed = self.signed(method, path, body);
            self.send_unsigned(method, path, &format!("{signed}{headers}"), body)
                .await
        }

        /// Sends only the given headers.
        async fn send_unsigned(
            &self,
            method: &str,
            path: &str,
            headers: &str,
            body: &str,
        ) -> Reply {
            self.send_to("x", method, path, headers, body).await
        }

        async fn send_to(
            &self,
            host: &str,
            method: &str,
            path: &str,
            headers: &str,
            body: &str,
        ) -> Reply {
            let addr = self.addr;
            let length = body.len();
            let request = format!(
                "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {length}\r\n{headers}\r\n{body}"
            );
            let raw = tokio::task::spawn_blocking(move || {
                let mut stream = std::net::TcpStream::connect(addr).unwrap();
                stream.write_all(request.as_bytes()).unwrap();
                let mut raw = String::new();
                stream.read_to_string(&mut raw).unwrap();
                raw
            })
            .await
            .unwrap();
            let (head, body) = raw.split_once("\r\n\r\n").unwrap();
            Reply {
                status: head.split(' ').nth(1).unwrap().parse().unwrap(),
                head: head.to_string(),
                body: body.to_string(),
            }
        }

        async fn get(&self, path: &str) -> Reply {
            self.send("GET", path, "", "").await
        }

        fn cookie_header(&self) -> String {
            format!(
                "Cookie: ak_session_{}={}\r\n",
                self.addr.port(),
                self.cookie
            )
        }

        /// Setup or login with the key of `signing_key`.
        async fn authenticate(&self, action: &str, password: &str) -> Reply {
            let public_key = STANDARD.encode(signing_key().verifying_key().to_bytes());
            let body = json!({ "password": password, "public_key": public_key }).to_string();
            let headers = "Origin: http://x\r\nContent-Type: application/json\r\n";
            self.send_unsigned("POST", &format!("/api/auth/{action}"), headers, &body)
                .await
        }

        async fn json(&self, method: &str, path: &str, body: Value) -> Reply {
            let headers = "Content-Type: application/json\r\n";
            self.send(method, path, headers, &body.to_string()).await
        }

        async fn htmx(&self, method: &str, path: &str, form: &str) -> Reply {
            let headers = "Content-Type: application/x-www-form-urlencoded\r\nHX-Request: true\r\n";
            self.send(method, path, headers, form).await
        }

        fn api(&self, rest: &str) -> String {
            format!("/api/projects/{}{rest}", self.project)
        }

        fn page(&self, rest: &str) -> String {
            format!("/projects/{}{rest}", self.project)
        }

        async fn create(&self, path: &str, content: &str) -> Value {
            let body = json!({ "rel_path": path, "content": content });
            let reply = self.json("POST", &self.api("/documents"), body).await;
            assert_eq!(reply.status, 201, "{}", reply.body);
            reply.json()
        }
    }

    #[tokio::test]
    async fn health_reports_the_version() {
        let s = TestServer::start().await;
        let reply = s.get("/health").await;
        assert_eq!(reply.status, 200);
        assert_eq!(
            reply.json(),
            json!({ "status": "ok", "version": env!("CARGO_PKG_VERSION") })
        );
        assert_eq!(s.get("/static/missing.js").await.status, 404);
    }

    #[tokio::test]
    async fn json_clients_can_manage_a_document() {
        let s = TestServer::start().await;
        let id = s.create("sub/a.md", "one").await["id"]
            .as_str()
            .unwrap()
            .to_string();
        let doc = s.api(&format!("/documents/{id}"));

        let read = s.get(&doc).await.json();
        for key in [
            "id",
            "subproject_id",
            "rel_path",
            "title",
            "tags",
            "content",
            "hash",
            "created_at",
            "updated_at",
        ] {
            assert!(!read[key].is_null(), "{key}");
        }
        let updated = s
            .json(
                "PUT",
                &doc,
                json!({ "content": "two", "expected_hash": read["hash"] }),
            )
            .await
            .json();
        assert_eq!(updated["changed"], true);
        let renamed = s
            .json(
                "POST",
                &format!("{doc}/rename"),
                json!({ "name": "b", "expected_hash": updated["hash"] }),
            )
            .await
            .json();
        assert_eq!(
            (&renamed["id"], &renamed["rel_path"]),
            (&json!(id), &json!("sub/b.md"))
        );
        let moved = s
            .json(
                "POST",
                &format!("{doc}/move"),
                json!({ "subproject_id": "", "filename": "c", "expected_hash": renamed["hash"] }),
            )
            .await
            .json();
        assert_eq!(
            (&moved["id"], &moved["rel_path"]),
            (&json!(id), &json!("c.md"))
        );

        let listed = s.get(&s.api("/documents")).await.json();
        assert_eq!(listed["documents"].as_array().unwrap().len(), 1);
        let url = format!("{doc}?expected_hash={}", moved["hash"].as_str().unwrap());
        assert_eq!(s.send("DELETE", &url, "", "").await.status, 200);
        let missing = s.get(&doc).await;
        assert_eq!(
            (missing.status, missing.error_code().as_str()),
            (404, "NOT_FOUND")
        );
    }

    #[tokio::test]
    async fn htmx_clients_are_redirected_to_uuid_urls() {
        let s = TestServer::start().await;
        let redirect = |reply: Reply| {
            assert_eq!(reply.status, 200, "{}", reply.body);
            reply.header("hx-redirect").unwrap().to_string()
        };
        let created = s
            .htmx(
                "POST",
                &s.api("/subprojects"),
                "relative_path=caf%C3%A9&name=",
            )
            .await;
        assert_eq!(redirect(created), s.page(""));
        let summary = s.get("/api/system/projects").await.json();
        let sub = summary["projects"][0]["subprojects"][0]["id"]
            .as_str()
            .unwrap()
            .to_string();

        let form = format!("subproject_id={sub}&name=Caf%C3%A9+bar");
        let renamed = s.htmx("POST", &s.api("/subprojects/rename"), &form).await;
        assert_eq!(redirect(renamed), s.page(&format!("/subprojects/{sub}")));

        let form = format!("subproject_id={sub}&filename=a&content=x+%26+y");
        let url = redirect(s.htmx("POST", &s.api("/documents"), &form).await);
        let id = url.rsplit('/').next().unwrap();
        assert_eq!(url, s.page(&format!("/doc/{id}")));
        let doc = s.get(&s.api(&format!("/documents/{id}"))).await.json();
        assert_eq!(doc["rel_path"], "café/a.md");
        assert!(doc["content"].as_str().unwrap().ends_with("x & y"));

        let config = s.htmx("PUT", &s.api("/config"), "name=Renamed").await;
        assert_eq!(redirect(config), s.page("/settings"));
        let hash = doc["hash"].as_str().unwrap();
        let url = s.api(&format!("/documents/{id}?expected_hash={hash}"));
        let deleted = s.htmx("DELETE", &url, "").await;
        assert_eq!(redirect(deleted), s.page(""));
        let rescan = s.htmx("POST", "/api/system/projects/refresh", "").await;
        assert_eq!(rescan.header("hx-refresh"), Some("true"));
    }

    #[tokio::test]
    async fn errors_use_the_documented_status_and_code() {
        let s = TestServer::start().await;
        s.create("a.md", "x").await;
        let documents = s.api("/documents");
        let post = async |path: &str, body: Value| {
            let reply = s.json("POST", path, body).await;
            (reply.status, reply.error_code())
        };
        let expect = |status: u16, code: &str| (status, code.to_string());

        assert_eq!(
            post(&documents, json!({ "rel_path": "a.md" })).await,
            expect(409, "ALREADY_EXISTS")
        );
        assert_eq!(
            post(&documents, json!({ "rel_path": "../a.md" })).await,
            expect(400, "INVALID_INPUT")
        );
        assert_eq!(
            post("/api/projects", json!({ "slug": "proj", "name": "P" })).await,
            expect(409, "ALREADY_EXISTS")
        );
        assert_eq!(
            post(
                "/api/projects/proj/documents",
                json!({ "rel_path": "b.md" })
            )
            .await,
            expect(404, "NOT_FOUND")
        );
        let plain = s
            .send("POST", &documents, "Content-Type: text/plain\r\n", "x")
            .await;
        assert_eq!(
            (plain.status, plain.error_code()),
            expect(415, "UNSUPPORTED_MEDIA_TYPE")
        );

        std::fs::write(s.dir.path().join("proj/config.yaml"), "name: ''\n").unwrap();
        let rescan = s
            .send("POST", "/api/system/projects/refresh", "", "")
            .await
            .json();
        assert_eq!(rescan["projects"][0]["health"], "error");
        assert_eq!(rescan["projects"][0]["id"], s.project);
        let locked = s.get(&documents).await;
        assert_eq!(
            (locked.status, locked.error_code()),
            expect(503, "PROJECT_UNHEALTHY")
        );
        let page = s.get(&s.page("")).await;
        assert_eq!(page.status, 200);
        assert!(page.body.contains("proj/config.yaml"));
        assert!(page.body.contains("cannot be empty"));
    }

    #[tokio::test]
    async fn preview_and_live_view_render_the_same_html() {
        let s = TestServer::start().await;
        s.create("sub/target.md", "x").await;
        let content = "[t](target.md#top) <!-- note -->\n\n<script>alert(1)</script>";
        let id = s.create("sub/a.md", content).await["id"]
            .as_str()
            .unwrap()
            .to_string();

        let body = json!({ "content": content });
        let path = format!("/api/preview?project_id={}&doc_id={id}", s.project);
        let preview = s.json("POST", &path, body.clone()).await;
        assert!(
            preview
                .header("content-type")
                .unwrap()
                .starts_with("text/html")
        );
        for expected in [
            format!("href=\"{}", s.page("/doc/")),
            "#top\"".to_string(),
            "&lt;!-- note --&gt;".to_string(),
            "script-warning-banner".to_string(),
        ] {
            assert!(
                preview.body.contains(&expected),
                "{expected}: {}",
                preview.body
            );
        }
        assert!(!preview.body.contains("<script>alert"));

        let body_of = |html: &str| {
            let start = html.find("<div class=\"gfm-body").unwrap();
            let rest = &html[start..];
            rest[rest.find('>').unwrap()..rest.find("</div>").unwrap()].to_string()
        };
        let page = s.get(&s.page(&format!("/doc/{id}"))).await;
        assert!(page.body.contains("script-warning-banner"));
        assert_eq!(body_of(&page.body), body_of(&preview.body));

        let unlinked = s.json("POST", "/api/preview", body).await;
        assert!(unlinked.body.contains("href=\"target.md#top\""));
    }

    #[tokio::test]
    async fn jira_badges_lead_to_the_site_of_the_project_on_every_page() {
        let s = TestServer::start().await;
        let doc = s.create("a.md", ":jira[AB-1]").await;
        let id = doc["id"].as_str().unwrap();
        let commit = doc["commit_hash"].as_str().unwrap();
        let live = s.page(&format!("/doc/{id}"));
        let link = "href=\"https://example.atlassian.net/browse/AB-1\"";
        let unlinked = s.get(&live).await.body;
        assert!(unlinked.contains("<span class=\"cfm-jira\">AB-1</span>"));

        let profile = json!({
            "base_url": "https://example.atlassian.net/wiki/",
            "email": "me@example.com",
            "api_token": "token-1234",
        });
        let saved = s
            .json("PUT", "/api/settings/confluence/profiles/work", profile)
            .await;
        assert_eq!(saved.status, 200, "{}", saved.body);
        let config = "name=Proj&default_confluence_profile=work";
        assert_eq!(s.htmx("PUT", &s.api("/config"), config).await.status, 200);

        for path in [live.clone(), format!("{live}/history/{commit}")] {
            let page = s.get(&path).await.body;
            assert!(page.contains(link), "{path}");
        }
        let draft = s.engine.create_new_draft("proj", "new.md").await.unwrap();
        let preview = format!(
            "/api/preview?project_id={}&draft_id={}",
            s.project, draft.draft.draft_id
        );
        let body = json!({ "content": ":jira[AB-1]" });
        let preview = s.json("POST", &preview, body).await.body;
        assert!(preview.contains(link), "{preview}");
    }

    #[tokio::test]
    async fn breadcrumbs_show_every_parent_by_display_name() {
        let s = TestServer::start().await;
        let body = json!({ "relative_path": "a/b", "name": "Inner B" });
        let sub = s.json("POST", &s.api("/subprojects"), body).await;
        assert_eq!(sub.status, 201);
        let sub = sub.json()["id"].as_str().unwrap().to_string();
        let doc = s.create("a/b/x.md", "text").await["id"]
            .as_str()
            .unwrap()
            .to_string();

        for (path, labels) in [
            (format!("/subprojects/{sub}"), vec!["Proj", "a", "Inner B"]),
            (format!("/doc/{doc}"), vec!["Proj", "a", "Inner B", "x.md"]),
            (
                format!("/doc/{doc}/edit"),
                vec!["Proj", "a", "Inner B", "x.md", "Edit"],
            ),
            (
                format!("/new?subproject={sub}"),
                vec!["Proj", "a", "Inner B"],
            ),
        ] {
            let page = s.get(&s.page(&path)).await;
            assert_eq!(page.status, 200, "{path}");
            let start = page.body.find("<nav class=\"breadcrumbs\"").unwrap();
            let nav = &page.body[start..start + page.body[start..].find("</nav>").unwrap()];
            let mut from = 0;
            for label in labels {
                let at = nav[from..].find(&format!(">{label}<"));
                from += at.unwrap_or_else(|| panic!("{path}: '{label}' missing in {nav}"));
            }
        }
    }

    #[tokio::test]
    async fn pages_reject_slugs_and_unknown_ids() {
        let s = TestServer::start().await;
        s.create("a/x.md", "text").await;
        assert_eq!(s.get("/").await.status, 200);
        assert_eq!(s.get(&s.page("/settings")).await.status, 200);
        for path in [
            "/projects/proj".to_string(),
            s.page("/subprojects/a"),
            s.page("/doc/nope"),
            s.page("/doc/nope/edit"),
        ] {
            assert_eq!(s.get(&path).await.status, 404, "{path}");
        }
    }

    #[tokio::test]
    async fn order_is_saved_for_one_folder() {
        let s = TestServer::start().await;
        for path in ["a.md", "b.md", "sub/c.md"] {
            s.create(path, "x").await;
        }
        let body = json!({ "parent": "", "paths": ["b.md", "sub", "a.md"] });
        let reply = s.json("PUT", &s.api("/order"), body).await;
        assert_eq!(reply.json(), json!({ "paths": ["b.md", "sub", "a.md"] }));
        let index = std::fs::read_to_string(s.dir.path().join("proj/_index.md")).unwrap();
        assert!(index.ends_with("\n- b.md\n- sub/\n- a.md\n"), "{index}");
    }

    impl TestServer {
        fn write(&self, rel: &str, text: &str) {
            let path = self.dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        /// Scans the folders again and returns the project.
        async fn rescan(&self, slug: &str) -> Value {
            let reply = self.send("POST", "/api/system/projects/refresh", "", "");
            let projects = reply.await.json()["projects"].take();
            let mut projects = projects.as_array().unwrap().iter();
            projects.find(|p| p["slug"] == slug).unwrap().clone()
        }
    }

    #[tokio::test]
    async fn issues_list_actions_that_the_recover_route_accepts() {
        let s = TestServer::start().await;
        s.write(
            "proj/config.yaml",
            "name: P\nsubprojects:\n  a/b:\n    name: B\n",
        );
        let issue = s.rescan("proj").await["issues"][0].clone();
        assert_eq!(
            issue["actions"],
            json!([
                { "action": "restore_subproject", "relative_path": "a/b" },
                { "action": "remove_subproject", "relative_path": "a/b" },
            ])
        );
        assert!(issue["hint"].is_null() && issue.get("manual_hint").is_none());

        let action = issue["actions"][0].clone();
        let reply = s.json("POST", &s.api("/recover"), action).await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        let outcome = reply.json();
        assert_eq!(outcome["changed"], true);
        assert!(outcome["backup_path"].is_null());
        assert_eq!(outcome["project"]["health"], "healthy");
        assert!(s.dir.path().join("proj/a/b").is_dir());

        for body in [
            json!({ "action": "erase" }),
            json!({ "action": "remove_subproject" }),
        ] {
            let reply = s.json("POST", &s.api("/recover"), body).await;
            assert_eq!(
                (reply.status, reply.error_code().as_str()),
                (400, "INVALID_INPUT")
            );
        }
    }

    #[tokio::test]
    async fn repairs_reload_the_page_only_if_they_work() {
        let s = TestServer::start().await;
        s.write(
            "proj/config.yaml",
            "name: P\nsubprojects:\n  a b:\n    name: B\n",
        );
        let form = "action=restore_subproject&relative_path=a+b";
        let restored = s.htmx("POST", &s.api("/recover"), form).await;
        assert_eq!(restored.header("hx-refresh"), Some("true"));
        assert!(s.dir.path().join("proj/a b").is_dir());

        s.write("bad/config.yaml", "name: B\n");
        s.write("bad/knowledge.db", &"garbage ".repeat(500));
        let id = s.rescan("bad").await["id"].as_str().unwrap().to_string();
        let recover = format!("/api/projects/{id}/recover");
        let rebuilt = s.htmx("POST", &recover, "action=rebuild_project_db").await;
        assert_eq!(rebuilt.status, 200, "{}", rebuilt.body);
        let url = format!("/projects/{id}");
        assert_eq!(rebuilt.header("hx-redirect"), Some(url.as_str()));

        s.write("bad/config.yaml", "name: ''\n");
        let failed = s.htmx("POST", &recover, "action=rebuild_project_db").await;
        assert_eq!(
            (failed.status, failed.error_code().as_str()),
            (503, "PROJECT_UNHEALTHY")
        );
        assert_eq!(failed.header("hx-redirect"), None);
        assert_eq!(failed.header("hx-refresh"), None);
    }

    #[tokio::test]
    async fn deletes_return_the_trash_path_or_the_next_page() {
        let s = TestServer::start().await;
        s.create("a/b/x.md", "x").await;
        s.create("c/y.md", "y").await;
        let subprojects = s.rescan("proj").await["subprojects"].take();
        let id = |path: &str| {
            let mut all = subprojects.as_array().unwrap().iter();
            let sub = all.find(|p| p["relative_path"] == path).unwrap();
            sub["id"].as_str().unwrap().to_string()
        };
        let url = |path: &str| s.api(&format!("/subprojects/{}", id(path)));

        let nested = s.htmx("DELETE", &url("a/b"), "").await;
        let parent = s.page(&format!("/subprojects/{}", id("a")));
        assert_eq!(nested.header("hx-redirect"), Some(parent.as_str()));
        let top = s.htmx("DELETE", &url("a"), "").await;
        assert_eq!(top.header("hx-redirect"), Some(s.page("").as_str()));
        let json = s.send("DELETE", &url("c"), "", "").await.json();
        let trash_path = json["trash_path"].as_str().unwrap();
        assert!(s.dir.path().join(trash_path).join("y.md").exists());
        assert_eq!(s.send("DELETE", &url("c"), "", "").await.status, 404);

        let project = s.htmx("DELETE", &s.api(""), "").await;
        assert_eq!(project.header("hx-redirect"), Some("/"));
        assert!(!s.dir.path().join("proj").exists());
        assert_eq!(s.send("DELETE", &s.api(""), "", "").await.status, 404);
    }

    #[tokio::test]
    async fn an_error_page_shows_each_button_once() {
        let s = TestServer::start().await;
        s.write("bad/config.yaml", "name: Bad\n");
        s.write("bad/knowledge.db", &"garbage ".repeat(500));
        s.write("empty/a.md", "x");
        let id = s.rescan("bad").await["id"].as_str().unwrap().to_string();

        let page = s.get(&format!("/projects/{id}")).await.body;
        let count = |text: &str| page.matches(text).count();
        assert_eq!(count(">Rebuild database<"), 1);
        assert_eq!(count(">Delete project<"), 1);
        // Another project is still in the banner, and the top bar counts both.
        assert_eq!(count(">Create config.yaml<"), 1);
        assert!(page.contains("2 error(s)"));
        assert!(page.contains("Delete the project 'Bad'? The folder is kept"));
        assert!(page.contains("isolated until fixed)"));
        assert!(!page.contains("Manual fix"));

        let home = s.get("/").await.body;
        assert_eq!(home.matches(">Rebuild database<").count(), 1);
        assert!(!home.contains(">Delete project<"));
        assert!(home.contains("role=\"alert\" data-toasts"));
    }

    #[tokio::test]
    async fn delete_buttons_count_what_goes_with_them() {
        let s = TestServer::start().await;
        for path in ["root.md", "a/x.md", "a/b/y.md", "a-b/z.md"] {
            s.create(path, "x").await;
        }
        let project = s.rescan("proj").await;
        let settings = s.get(&s.page("/settings")).await.body;
        assert!(settings.contains("Delete the project 'Proj' with 4 documents and 3 subprojects?"));
        let mut subprojects = project["subprojects"].as_array().unwrap().iter();
        let a = subprojects.find(|p| p["relative_path"] == "a").unwrap();
        let url = s.page(&format!("/subprojects/{}", a["id"].as_str().unwrap()));
        let page = s.get(&url).await.body;
        assert!(
            page.contains("Delete the subproject 'a' with 2 documents and 1 nested subprojects?")
        );
    }

    #[tokio::test]
    async fn a_page_of_a_damaged_loaded_project_shows_the_error() {
        let s = TestServer::start().await;
        s.create("a.md", "x").await;
        let db = rusqlite::Connection::open(s.dir.path().join("proj/knowledge.db")).unwrap();
        db.execute_batch("DROP TABLE documents").unwrap();
        let page = s.get(&s.page("")).await;
        assert_eq!(page.status, 500);
        assert!(
            page.body
                .contains("The database of 'proj' is corrupted. Click Rescan")
        );
        assert!(!page.body.contains("Project Not Found"));
        assert_eq!(s.get("/").await.status, 200);
    }

    #[tokio::test]
    async fn documents_that_cannot_be_read_are_not_shown_as_an_empty_project() {
        let s = TestServer::start().await;
        let doc = s.create("a/x.md", "x").await;
        let (id, sub) = (doc["id"].as_str().unwrap(), doc["subproject_id"].as_str());
        // Counting the documents still works, but reading them does not.
        rusqlite::Connection::open(s.dir.path().join("proj/knowledge.db"))
            .unwrap()
            .execute_batch("ALTER TABLE documents DROP COLUMN tags_json")
            .unwrap();
        for path in [
            String::new(),
            format!("/subprojects/{}", sub.unwrap()),
            format!("/doc/{id}"),
            format!("/doc/{id}/edit"),
        ] {
            let page = s.get(&s.page(&path)).await;
            assert_eq!(page.status, 500, "{path}");
            assert!(page.body.contains("The database of 'proj' is corrupted"));
            assert!(!page.body.contains("Nothing here yet"), "{path}");
            assert!(!page.body.contains("Not Found"), "{path}");
        }
        assert_eq!(s.get("/").await.status, 200);
    }

    #[tokio::test]
    async fn an_unavailable_database_has_a_hint_and_no_rebuild() {
        let s = TestServer::start().await;
        rusqlite::Connection::open(s.dir.path().join("proj/knowledge.db"))
            .unwrap()
            .execute_batch("UPDATE project_parameters SET value = '99'")
            .unwrap();
        let project = s.rescan("proj").await;
        assert_eq!(project["issues"][0]["code"], "database_unavailable");
        let page = s.get(&s.page("")).await.body;
        assert!(page.contains("do not remove it. Fix the cause, then click Rescan."));
        assert!(!page.contains(">Rebuild database<"));

        let body = json!({ "action": "rebuild_project_db" });
        let reply = s.json("POST", &s.api("/recover"), body).await;
        assert_eq!(
            (reply.status, reply.error_code().as_str()),
            (503, "PROJECT_UNHEALTHY")
        );
        let mut files = std::fs::read_dir(s.dir.path().join("proj")).unwrap();
        assert!(!files.any(|f| f.unwrap().file_name().to_string_lossy().contains("corrupt")));
    }

    impl TestServer {
        async fn upload(&self, draft: &str, name: &str, content: &str) -> Reply {
            let body = format!(
                "--B\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\r\n{content}\r\n--B--\r\n"
            );
            let headers = "Content-Type: multipart/form-data; boundary=B\r\n";
            let url = self.api(&format!("/drafts/{draft}/attachments"));
            self.send("POST", &url, headers, &body).await
        }

        /// Opens a draft and types `text` into it. Returns its ID.
        async fn draft(&self, document: &Value, text: &str) -> String {
            let body = json!({ "document_id": document["id"] });
            let draft = self.json("POST", &self.api("/drafts"), body).await.json();
            let id = draft["draft_id"].as_str().unwrap().to_string();
            let length = draft["content"].as_str().unwrap().encode_utf16().count();
            // The number of replaced characters, and then the new lines.
            let mut insert = vec![json!(0)];
            insert.extend(text.split('\n').map(Value::from));
            let body = json!({
                "version": 0, "client_id": "c", "session": draft["session"],
                "changes": [[length, insert]],
            });
            let url = self.api(&format!("/drafts/{id}/changes"));
            let reply = self.json("POST", &url, body).await;
            assert_eq!(reply.status, 200, "{}", reply.body);
            assert_eq!(reply.json()["version"], 1);
            id
        }
    }

    #[tokio::test]
    async fn live_changes_need_the_hash_they_are_based_on() {
        let s = TestServer::start().await;
        let doc = s.create("a.md", "x").await;
        assert_eq!(doc["commit_hash"].as_str().unwrap().len(), 64);
        let url = s.api(&format!("/documents/{}", doc["id"].as_str().unwrap()));
        let requests = |hash: Option<&str>| {
            let with = |mut body: Value| {
                body["expected_hash"] = json!(hash);
                body
            };
            let query = hash.map_or_else(String::new, |h| format!("?expected_hash={h}"));
            [
                ("PUT", url.clone(), with(json!({ "content": "new" }))),
                (
                    "POST",
                    format!("{url}/rename"),
                    with(json!({ "name": "b" })),
                ),
                (
                    "POST",
                    format!("{url}/move"),
                    with(json!({ "filename": "b" })),
                ),
                (
                    "POST",
                    format!("{url}/restore"),
                    with(json!({ "commit_hash": doc["commit_hash"] })),
                ),
                ("DELETE", format!("{url}{query}"), json!({})),
            ]
        };
        for (method, path, body) in requests(None) {
            let reply = s.json(method, &path, body).await;
            assert_eq!(reply.status, 400, "{method} {path}: {}", reply.body);
            assert!(reply.body.contains("'expected_hash' is required"));
        }
        for (method, path, body) in requests(Some("old")) {
            let reply = s.json(method, &path, body).await;
            assert_eq!(reply.status, 409, "{method} {path}: {}", reply.body);
            let error = &reply.json()["error"];
            assert_eq!(error["code"], "STALE_VERSION");
            assert_eq!(
                error["details"],
                json!({ "reason": "document_changed", "current_hash": doc["hash"] })
            );
        }
        let revert = s.api(&format!(
            "/commits/{}/revert",
            doc["commit_hash"].as_str().unwrap()
        ));
        assert_eq!(s.json("POST", &revert, json!({})).await.status, 400);
        let stale = s
            .json("POST", &revert, json!({ "expected_commit_hash": "old" }))
            .await;
        assert_eq!(
            stale.json()["error"]["details"]["reason"],
            "project_changed"
        );
    }

    #[tokio::test]
    async fn uploaded_files_cannot_run_scripts() {
        let s = TestServer::start().await;
        let doc = s.create("sub/a.md", "x").await;
        let draft = s.draft(&doc, "!").await;
        for (name, mime, shown) in [
            ("a.svg", "image/svg+xml", true),
            ("a.html", "text/html; charset=utf-8", false),
            ("a.pdf", "application/octet-stream", false),
        ] {
            let reply = s.upload(&draft, name, "<svg onload='alert(1)'/>").await;
            assert_eq!(reply.status, 201, "{}", reply.body);
            let file = reply.json();
            let markdown = file["markdown"].as_str().unwrap();
            assert_eq!(markdown.starts_with('!'), shown, "{markdown}");
            assert!(markdown.contains("](../_assets/a/"), "{markdown}");

            let rel_path = file["rel_path"].as_str().unwrap();
            let url = s.page(&format!(
                "/assets/{}",
                rel_path.strip_prefix("_assets/").unwrap()
            ));
            let served = s.get(&url).await;
            assert_eq!(served.header("x-content-type-options"), Some("nosniff"));
            let policy = served.header("content-security-policy").unwrap();
            assert_eq!(
                policy,
                "default-src 'none'; style-src 'unsafe-inline'; sandbox"
            );
            let disposition = served.header("content-disposition");
            assert_eq!(disposition, (!shown).then_some("attachment"), "{name}");
            if name != "a.pdf" {
                assert_eq!(served.header("content-type"), Some(mime));
            }
        }
        for path in [
            "..%2Fconfig.yaml",
            "../config.yaml",
            ".hidden",
            "missing.png",
        ] {
            let reply = s.get(&s.page(&format!("/assets/{path}"))).await;
            assert!(
                matches!(reply.status, 400 | 404),
                "{path}: {}",
                reply.status
            );
        }
        let empty = s.upload("unknown", "a.png", "x").await;
        assert_eq!(
            (empty.status, empty.error_code().as_str()),
            (404, "NOT_FOUND")
        );
    }

    #[tokio::test]
    async fn an_old_version_shows_its_deleted_image() {
        let s = TestServer::start().await;
        let doc = s.create("a.md", "x").await;
        let id = doc["id"].as_str().unwrap();
        let body = json!({ "document_id": id });
        let draft = s.json("POST", &s.api("/drafts"), body).await.json();
        let draft_id = draft["draft_id"].as_str().unwrap();
        let file = s.upload(draft_id, "flow.svg", "<svg/>").await.json();
        s.draft(&doc, file["markdown"].as_str().unwrap()).await;
        let hash = s.get(&s.api(&format!("/drafts/{draft_id}"))).await.json()["hash"].take();
        let save = s.api(&format!("/drafts/{draft_id}/save"));
        let saved = s
            .json("POST", &save, json!({ "expected_hash": hash }))
            .await
            .json();
        let commit = saved["commit_hash"].as_str().unwrap();
        let update = json!({ "content": "no image", "expected_hash": saved["hash"] });
        s.json("PUT", &s.api(&format!("/documents/{id}")), update)
            .await;

        let name = file["rel_path"]
            .as_str()
            .unwrap()
            .strip_prefix("_assets/")
            .unwrap();
        let live = s.page(&format!("/assets/{name}"));
        assert_eq!(s.get(&live).await.status, 404);
        let old = format!("{live}?commit={commit}");
        assert_eq!(s.get(&old).await.body, "<svg/>");
        let version = s.get(&s.page(&format!("/doc/{id}/history/{commit}"))).await;
        assert!(version.body.contains(&format!("src=\"{old}\"")));
    }

    #[tokio::test]
    async fn pages_show_drafts_and_history() {
        let s = TestServer::start().await;
        let doc = s.create("a.md", "x").await;
        let id = doc["id"].as_str().unwrap();
        let page = s.page(&format!("/doc/{id}"));
        assert!(!s.get(&page).await.body.contains("Draft available"));
        // Opening the editor alone shows nothing.
        assert!(
            s.get(&format!("{page}/edit"))
                .await
                .body
                .contains("data-draft-id")
        );
        assert!(!s.get(&page).await.body.contains("Draft available"));

        let draft = s.draft(&doc, "!").await;
        let body = s.get(&page).await.body;
        assert!(body.contains("Draft available"));
        assert!(body.contains("Its draft is deleted too and cannot be restored."));
        assert_eq!(
            body.matches("This document has a draft. Save or discard it first.")
                .count(),
            2
        );
        // The list of documents has no label for it.
        assert!(!s.get(&s.page("")).await.body.contains(">Draft</span>"));
        let discarded = s
            .htmx("DELETE", &s.api(&format!("/drafts/{draft}")), "")
            .await;
        assert_eq!(discarded.header("hx-redirect"), Some(page.as_str()));

        let form = "subproject_id=&filename=new";
        let new = s.htmx("POST", &s.api("/drafts"), form).await;
        let editor = new.header("hx-redirect").unwrap().to_string();
        assert!(s.get(&editor).await.body.contains("data-editor-filename"));
        assert!(s.get(&s.page("")).await.body.contains(">Draft</span>"));

        let commit = doc["commit_hash"].as_str().unwrap();
        for (path, text) in [
            ("/history".to_string(), "Add a.md"),
            ("/history?author=agent".to_string(), "No commits match."),
            (format!("/commits/{commit}"), "Add a.md"),
            (format!("/doc/{id}/history"), "Restore This Version"),
            (format!("/doc/{id}/history/{commit}"), "All Versions"),
        ] {
            let reply = s.get(&s.page(&path)).await;
            assert_eq!(reply.status, 200, "{path}");
            assert!(reply.body.contains(text), "{path}");
        }
        for path in [
            "/commits/unknown",
            "/doc/unknown/history",
            "/drafts/unknown/edit",
        ] {
            assert_eq!(s.get(&s.page(path)).await.status, 404, "{path}");
        }
    }

    #[tokio::test]
    async fn a_new_document_does_not_bring_back_a_deleted_subproject() {
        let s = TestServer::start().await;
        let doc = s.create("a/x.md", "x").await;
        let sub = doc["subproject_id"].as_str().unwrap();
        let deleted = s.api(&format!("/subprojects/{sub}"));
        assert_eq!(s.send("DELETE", &deleted, "", "").await.status, 200);
        let form = format!("subproject_id={sub}&filename=new&content=late");
        let reply = s.htmx("POST", &s.api("/documents"), &form).await;
        assert_eq!(
            (reply.status, reply.error_code().as_str()),
            (404, "NOT_FOUND")
        );
        assert!(!s.dir.path().join("proj/a").exists());
    }

    #[tokio::test]
    async fn the_draft_api_opens_changes_compares_and_saves() {
        let s = TestServer::start().await;
        let doc = s.create("a.md", "x").await;
        let body = json!({ "document_id": doc["id"] });
        let first = s.json("POST", &s.api("/drafts"), body.clone()).await;
        assert_eq!(first.status, 201);
        assert_eq!(s.json("POST", &s.api("/drafts"), body).await.status, 200);
        let listed = s.get(&s.api("/drafts")).await.json();
        assert_eq!(listed, json!({ "drafts": [] }), "nothing was typed yet");

        let id = s.draft(&doc, "\ntyped").await;
        let url = s.api(&format!("/drafts/{id}"));
        let listed = s.get(&s.api("/drafts")).await.json()["drafts"][0].take();
        assert_eq!(listed["draft_id"], id);
        assert!(listed.get("content").is_none());
        let diff = s.get(&format!("{url}/diff")).await.json();
        let rows = diff["hunks"][0].as_array().unwrap().last().unwrap().clone();
        assert_eq!(
            (&rows["old"], &rows["new"]["text"]),
            (&json!(null), &json!("typed"))
        );

        let change = |version: i64, change: Value| json!({ "version": version, "client_id": "c", "changes": [change] });
        let changes = format!("{url}/changes");
        let stale = s.json("POST", &changes, change(0, json!([[0, "x"]]))).await;
        assert_eq!(stale.status, 409);
        assert_eq!(stale.json()["error"]["details"]["reason"], "draft_changed");
        let invalid = s.json("POST", &changes, change(1, json!([1]))).await;
        assert_eq!(
            (invalid.status, invalid.error_code().as_str()),
            (400, "INVALID_INPUT")
        );

        // The first save after an outside edit shows the note, the second one knows it.
        let save = format!("{url}/save");
        let hash = s.get(&url).await.json()["hash"].take();
        assert_eq!(s.json("POST", &save, json!({})).await.status, 400);
        s.write("proj/a.md", "outside");
        let refused = s
            .json("POST", &save, json!({ "expected_hash": hash }))
            .await;
        let details = refused.json()["error"]["details"].take();
        assert_eq!(
            (refused.status, &details["reason"]),
            (409, &json!("live_changed"))
        );
        let known = json!({ "expected_hash": hash, "base_blob_hash": details["current_hash"] });
        let saved = s.json("POST", &save, known).await;
        assert_eq!(saved.status, 200, "{}", saved.body);
        assert!(saved.json()["content"].as_str().unwrap().ends_with("typed"));
        assert_eq!(s.get(&url).await.status, 404);
    }

    #[tokio::test]
    async fn a_stream_sends_json_lines_until_the_draft_is_gone() {
        let s = std::sync::Arc::new(TestServer::start().await);
        let doc = s.create("a.md", "x").await;
        let id = s.draft(&doc, "!").await;
        let url = s.api(&format!("/drafts/{id}"));
        let stream = {
            let (s, url) = (std::sync::Arc::clone(&s), format!("{url}/stream?version=0"));
            tokio::spawn(async move { s.get(&url).await })
        };
        // The reply only ends with the stream, so wait until the editor is connected.
        while s.engine.sessions.watched().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(s.send("DELETE", &url, "", "").await.status, 200);
        let reply = stream.await.unwrap();
        assert_eq!(reply.header("content-type"), Some("application/x-ndjson"));
        let events: Vec<Value> = reply
            .body
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .filter(Value::is_object)
            .collect();
        let types: Vec<_> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
        assert_eq!(types, ["hello", "reset", "closed"], "{}", reply.body);
        assert_eq!(events[2]["reason"], "discarded");
        assert_eq!(events[2]["document_id"], doc["id"]);
    }

    #[tokio::test]
    async fn versions_are_compared_only_from_older_to_newer() {
        let s = TestServer::start().await;
        let doc = s.create("a.md", "first").await;
        let id = doc["id"].as_str().unwrap();
        let body = json!({ "content": "second", "expected_hash": doc["hash"] });
        let updated = s
            .json("PUT", &s.api(&format!("/documents/{id}")), body)
            .await
            .json();
        let (old, new) = (
            doc["commit_hash"].as_str().unwrap(),
            updated["commit_hash"].as_str().unwrap(),
        );
        let compare = async |from: &str, to: &str| {
            let path = format!("/doc/{id}/history?compare=true&from={from}&to={to}");
            let reply = s.get(&s.page(&path)).await;
            assert_eq!(reply.status, 200);
            reply.body
        };
        let shown = compare(old, new).await;
        assert!(shown.contains("diff-added") && shown.contains("second"));
        assert!(!shown.contains("Invalid Comparison"));
        for (from, to, message) in [
            (new, old, "must be older than"),
            (old, old, "are the same version"),
            (old, "unknown", "Commit not found"),
        ] {
            let page = compare(from, to).await;
            assert!(page.contains("Invalid Comparison"), "{message}");
            assert!(page.contains(message), "{message}");
            assert!(!page.contains("diff-added"), "{message}");
        }
    }

    #[tokio::test]
    async fn a_revert_page_names_what_is_lost_and_the_form_confirms_it() {
        let s = TestServer::start().await;
        let doc = s.create("a.md", "first").await;
        let old = doc["commit_hash"].as_str().unwrap();
        s.create("b.md", "later").await;
        let id = doc["id"].as_str().unwrap();
        let body = json!({ "content": "second", "expected_hash": doc["hash"] });
        let url = s.api(&format!("/documents/{id}"));
        let updated = s.json("PUT", &url, body).await.json();
        let head = updated["commit_hash"].as_str().unwrap();
        s.draft(&updated, "!").await;

        let page = s.get(&s.page(&format!("/commits/{old}/revert"))).await.body;
        assert!(
            page.contains("1 documents are changed, 0 moved back"),
            "{page}"
        );
        assert!(page.contains("Reverting removes these drafts."));
        let current = s.get(&s.page(&format!("/commits/{head}"))).await.body;
        assert!(current.contains("disabled title=\"This is the current version\""));

        let revert = s.api(&format!("/commits/{old}/revert"));
        let form = format!("expected_commit_hash={head}");
        let refused = s.htmx("POST", &revert, &form).await;
        assert_eq!(
            (refused.status, refused.error_code().as_str()),
            (409, "DRAFT_EXISTS")
        );
        let form = format!("{form}&discard_drafts=other.md%0D%0Aa.md");
        let reverted = s.htmx("POST", &revert, &form).await;
        assert_eq!(
            reverted.header("hx-redirect"),
            Some(s.page("/history").as_str())
        );
        assert_eq!(s.get(&url).await.json()["hash"], doc["hash"]);
        assert!(!s.dir.path().join("proj/b.md").exists());

        let commits = s.get(&s.api("/commits?limit=1")).await.json();
        assert!(!commits["next_cursor"].is_null());
        let summary = commits["commits"][0]["summary"].as_str().unwrap();
        assert!(summary.starts_with(&format!("Revert to {}", &old[..8])));
        let history = s.get(&format!("{url}/history")).await.json();
        assert_eq!(history["commits"].as_array().unwrap().len(), 3);
        let detail = s.get(&s.api(&format!("/commits/{head}?path=a.md"))).await;
        assert!(detail.json()["changes"][0]["diff"].is_array());
    }

    #[tokio::test]
    async fn a_damaged_version_is_an_error_and_not_shown() {
        let s = TestServer::start().await;
        let doc = s.create("a.md", "secret text").await;
        let (id, commit) = (
            doc["id"].as_str().unwrap(),
            doc["commit_hash"].as_str().unwrap(),
        );
        rusqlite::Connection::open(s.dir.path().join("proj/knowledge.db"))
            .unwrap()
            .execute("UPDATE blobs SET payload = x'00'", [])
            .unwrap();
        let page = s.get(&s.page(&format!("/doc/{id}/history/{commit}"))).await;
        assert_eq!(page.status, 500);
        assert!(page.body.contains("STORAGE_CORRUPTION"));
        assert!(!page.body.contains("secret text"));
        // The version stays in the list.
        let list = s.get(&s.page(&format!("/doc/{id}/history"))).await;
        assert_eq!(list.status, 200);
        assert!(list.body.contains("Add a.md"));
    }

    #[tokio::test]
    async fn the_editor_of_a_missing_file_offers_to_remove_it_from_the_index() {
        let s = TestServer::start().await;
        let doc = s.create("a.md", "x").await;
        let id = doc["id"].as_str().unwrap();
        std::fs::remove_file(s.dir.path().join("proj/a.md")).unwrap();
        for path in [format!("/doc/{id}"), format!("/doc/{id}/edit")] {
            let page = s.get(&s.page(&path)).await;
            assert_eq!(page.status, 404, "{path}");
            assert!(page.body.contains("Remove it from the index?"), "{path}");
        }
        let unknown = s.get(&s.page("/doc/unknown/edit")).await;
        assert_eq!(unknown.status, 404);
        assert!(!unknown.body.contains("Remove it from the index?"));
    }

    /// The next line of an open stream that is not a heartbeat, or `None` at its end.
    async fn next_line(lines: &mut (impl tokio::io::AsyncBufRead + Unpin)) -> Option<String> {
        use tokio::io::AsyncBufReadExt;
        loop {
            let mut line = String::new();
            let read = tokio::time::timeout(Duration::from_secs(5), lines.read_line(&mut line));
            if read.await.expect("the stream sent nothing").unwrap() == 0 {
                return None;
            }
            if line.starts_with('{') {
                return Some(line);
            }
        }
    }

    #[tokio::test]
    async fn the_event_stream_sends_new_revisions_and_ends_on_shutdown() {
        use tokio::io::{AsyncWriteExt, BufReader};
        let s = TestServer::start().await;
        let open = async |revision: &str| {
            let mut socket = tokio::net::TcpStream::connect(s.addr).await.unwrap();
            let path = format!("/api/events?revision={revision}");
            let signed = s.signed("GET", &path, "");
            let request =
                format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{signed}\r\n");
            socket.write_all(request.as_bytes()).await.unwrap();
            BufReader::new(socket)
        };
        let revision = |line: Option<String>| {
            let line: Value = serde_json::from_str(&line.unwrap()).unwrap();
            line["revision"].as_str().unwrap().to_string()
        };

        // An old revision, such as from before a restart, is answered at once.
        let current = s.engine.revision();
        let mut old = open("other-1").await;
        assert_eq!(revision(next_line(&mut old).await), current);

        // A current one waits for the next change.
        let mut lines = open(&current).await;
        s.create("a.md", "x").await;
        let next = revision(next_line(&mut lines).await);
        assert_ne!(next, current);
        assert_eq!(next, s.engine.revision());

        s.engine.stop_streams();
        assert_eq!(next_line(&mut lines).await, None);
        assert_eq!(next_line(&mut open("other-1").await).await, None);
    }

    /// The hash of a part that open pages replace.
    fn live_hash(page: &str, name: &str) -> String {
        let marker = format!("data-live=\"{name}\" data-hash=\"");
        let (_, rest) = page.split_once(&marker).unwrap_or_else(|| panic!("{name}"));
        rest.split('"').next().unwrap().to_string()
    }

    #[tokio::test]
    async fn only_the_parts_of_a_page_that_changed_get_a_new_hash() {
        let s = TestServer::start().await;
        let id = s.create("a.md", "# One").await["id"]
            .as_str()
            .unwrap()
            .to_string();
        let page = async || s.get(&s.page(&format!("/doc/{id}"))).await.body;
        let hashes =
            |page: &str| ["counters", "sidebar", "main", "toc"].map(|name| live_hash(page, name));
        let first = page().await;
        let revision = s.engine.revision();
        assert!(first.contains(&format!("data-revision=\"{revision}\"")));
        assert_eq!(hashes(&first), hashes(&page().await));

        // Another project changes only the sidebar.
        s.engine.create_project("two", "Two", None).await.unwrap();
        s.engine.create_document("two", "b.md", "b").await.unwrap();
        let (before, after) = (hashes(&first), hashes(&page().await));
        assert_ne!(before[1], after[1]);
        assert_eq!((&before[0], &before[2..]), (&after[0], &after[2..]));

        // An outside edit changes the text and its headings.
        let file = s.dir.path().join("proj/a.md");
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, text.replace("# One", "# Two")).unwrap();
        s.engine.scan_outside_changes("proj").await;
        let edited = hashes(&page().await);
        assert_ne!(after[2], edited[2]);
        assert_ne!(after[3], edited[3]);
    }

    #[tokio::test]
    async fn a_page_has_the_revision_from_before_its_data_was_read() {
        let s = TestServer::start().await;
        let id = s.create("a.md", "x").await["id"]
            .as_str()
            .unwrap()
            .to_string();
        std::fs::write(s.dir.path().join("proj/a.md"), "outside").unwrap();
        let before = s.engine.revision();
        // Showing the document records the edit.
        let page = s.get(&s.page(&format!("/doc/{id}"))).await.body;
        assert_ne!(s.engine.revision(), before);
        assert!(page.contains(&format!("data-revision=\"{before}\"")));
    }

    #[tokio::test]
    async fn only_old_versions_and_commits_have_fixed_content() {
        let s = TestServer::start().await;
        let doc = s.create("a.md", "x").await;
        let (id, commit) = (
            doc["id"].as_str().unwrap(),
            doc["commit_hash"].as_str().unwrap(),
        );
        for (path, fixed) in [
            (format!("/doc/{id}"), false),
            (format!("/doc/{id}/history"), false),
            ("/history".to_string(), false),
            (format!("/doc/{id}/history/{commit}"), true),
            (format!("/commits/{commit}"), true),
        ] {
            let page = s.get(&s.page(&path)).await;
            assert_eq!(page.status, 200, "{path}");
            assert_eq!(page.body.contains("data-fixed-content"), fixed, "{path}");
        }
    }

    #[tokio::test]
    async fn every_page_shows_that_watching_does_not_work() {
        let s = TestServer::start().await;
        let notice = "are not noticed automatically: a &lt;reason&gt;.";
        s.engine.set_watch_problem(Some("a <reason>".to_string()));
        for path in ["/".to_string(), s.page(""), s.page("/history")] {
            assert!(s.get(&path).await.body.contains(notice), "{path}");
        }
        s.engine.set_watch_problem(None);
        assert!(!s.get("/").await.body.contains("not noticed automatically"));
    }

    #[tokio::test]
    async fn a_change_in_another_project_updates_the_move_dialog_but_not_the_content() {
        let s = TestServer::start().await;
        let doc = s.create("a.md", "x").await;
        let path = s.page(&format!("/doc/{}", doc["id"].as_str().unwrap()));
        let hashes = |page: &str| ["dialogs", "main"].map(|name| live_hash(page, name));
        let before = hashes(&s.get(&path).await.body);
        s.engine.create_project("two", "Two", None).await.unwrap();
        let after = hashes(&s.get(&path).await.body);
        assert_ne!(before[0], after[0]);
        assert_eq!(before[1], after[1]);
    }

    #[tokio::test]
    async fn the_page_of_something_deleted_still_lists_what_is_left() {
        let s = TestServer::start().await;
        let doc = s.create("a.md", "x").await;
        let path = s.page(&format!("/doc/{}", doc["id"].as_str().unwrap()));
        let link = format!("href=\"{}\"", s.page(""));

        // The bar of an open page links to the project if the sidebar still has it.
        std::fs::remove_file(s.dir.path().join("proj/a.md")).unwrap();
        s.engine.scan_outside_changes("proj").await;
        let page = s.get(&path).await;
        assert_eq!(page.status, 404);
        live_hash(&page.body, "counters");
        live_hash(&page.body, "sidebar");
        assert!(page.body.contains(&link));

        std::fs::remove_dir_all(s.dir.path().join("proj")).unwrap();
        s.engine.scan_outside_changes("proj").await;
        let page = s.get(&path).await;
        assert_eq!(page.status, 404);
        live_hash(&page.body, "sidebar");
        assert!(!page.body.contains(&link));
    }

    #[tokio::test]
    async fn every_api_route_needs_a_session_and_a_signature() {
        let s = TestServer::start().await;
        let project = |rest: &str| format!("/api/projects/p{rest}");
        let routes = [
            ("POST", "/api/auth/logout".to_string()),
            ("POST", "/api/auth/lock".to_string()),
            ("PUT", "/api/auth/password".to_string()),
            ("GET", "/api/settings/confluence/profiles".to_string()),
            ("PUT", "/api/settings/confluence/profiles/a".to_string()),
            ("DELETE", "/api/settings/confluence/profiles/a".to_string()),
            ("GET", "/api/search".to_string()),
            ("GET", "/api/search/status".to_string()),
            ("POST", "/api/search/reindex".to_string()),
            ("GET", "/api/system/projects".to_string()),
            ("POST", "/api/system/projects/refresh".to_string()),
            ("GET", "/api/events".to_string()),
            ("POST", "/api/preview".to_string()),
            ("POST", "/api/projects".to_string()),
            ("DELETE", project("")),
            ("POST", project("/recover")),
            ("DELETE", project("/subprojects/s")),
            ("PUT", project("/config")),
            ("POST", project("/rename")),
            ("POST", project("/subprojects")),
            ("POST", project("/subprojects/rename")),
            ("PUT", project("/order")),
            ("GET", project("/documents")),
            ("POST", project("/documents")),
            ("GET", project("/documents/d")),
            ("PUT", project("/documents/d")),
            ("DELETE", project("/documents/d")),
            ("POST", project("/documents/d/rename")),
            ("POST", project("/documents/d/move")),
            ("GET", project("/documents/d/history")),
            ("POST", project("/documents/d/restore")),
            ("GET", project("/commits")),
            ("GET", project("/commits/c")),
            ("POST", project("/commits/c/revert")),
            ("GET", project("/drafts")),
            ("POST", project("/drafts")),
            ("GET", project("/drafts/d")),
            ("DELETE", project("/drafts/d")),
            ("GET", project("/drafts/d/diff")),
            ("POST", project("/drafts/d/changes")),
            ("GET", project("/drafts/d/stream")),
            ("POST", project("/drafts/d/save")),
            ("GET", project("/drafts/d/attachments")),
            ("POST", project("/drafts/d/attachments")),
            ("DELETE", project("/drafts/d/attachments/a")),
            ("POST", project("/confluence/preview")),
            ("POST", project("/confluence/import")),
            ("POST", project("/documents/d/confluence/link/preview")),
            ("POST", project("/documents/d/confluence/link")),
            ("POST", project("/documents/d/confluence/unlink")),
            ("POST", project("/documents/d/confluence/check")),
            ("POST", project("/documents/d/confluence/merge")),
            ("POST", project("/documents/d/confluence/take-over")),
            ("POST", project("/documents/d/confluence/resolve")),
            ("POST", project("/documents/d/confluence/publish")),
            ("POST", project("/documents/d/confluence/publish-new")),
            ("POST", project("/documents/d/confluence/merge-token")),
            ("POST", project("/documents/d/confluence/cards")),
            ("DELETE", project("/documents/d/confluence/merge-token")),
            ("GET", "/api/unknown".to_string()),
        ];
        let origin = "Origin: http://x\r\n";
        let with_cookie = format!("{origin}{}", s.cookie_header());
        for (method, path) in &routes {
            let reply = s.send_unsigned(method, path, origin, "").await;
            assert_eq!(reply.status, 401, "{method} {path}");
            assert_eq!(reply.error_code(), "LOGIN_REQUIRED", "{method} {path}");
            let reply = s.send_unsigned(method, path, &with_cookie, "").await;
            assert_eq!(reply.status, 403, "{method} {path}");
            assert_eq!(reply.error_code(), "INVALID_SIGNATURE", "{method} {path}");
        }
        assert_eq!(s.get("/api/unknown").await.status, 404);
    }

    #[tokio::test]
    async fn a_recorded_request_cannot_be_sent_again_or_changed() {
        let s = TestServer::start().await;
        let path = s.api("/documents");
        let body = json!({ "rel_path": "a.md", "content": "one" }).to_string();
        let json = "Content-Type: application/json\r\n";
        let sign = || format!("{}{json}", s.signed("POST", &path, &body));

        let changed_body = body.replace("one", "two");
        let changed_path = format!("{path}?x=1");
        for (path, body) in [(&path, &changed_body), (&changed_path, &body)] {
            let reply = s.send_unsigned("POST", path, &sign(), body).await;
            assert_eq!(reply.status, 403, "{path} {body}");
        }
        let foreign = sign().replace("Origin: http://x", "Origin: http://evil");
        let reply = s.send_unsigned("POST", &path, &foreign, &body).await;
        assert_eq!(reply.status, 403);
        assert!(s.get(&path).await.json()["documents"] == json!([]));

        let recorded = sign();
        let first = s.send_unsigned("POST", &path, &recorded, &body).await;
        assert_eq!(first.status, 201, "{}", first.body);
        let again = s.send_unsigned("POST", &path, &recorded, &body).await;
        assert_eq!(
            (again.status, again.error_code().as_str()),
            (403, "INVALID_SIGNATURE")
        );
    }

    #[tokio::test]
    async fn an_address_is_signed_exactly_as_it_was_sent() {
        let s = TestServer::start().await;
        for query in ["a%20b", "%C3%BC", "a|b", "a+b", "a%2Fb"] {
            let path = format!("/api/system/projects?x={query}");
            assert_eq!(s.get(&path).await.status, 200, "{path}");
        }
    }

    #[tokio::test]
    async fn routes_without_a_signature_refuse_other_websites() {
        let s = TestServer::start().await;
        for action in ["setup", "login", "session-key"] {
            let path = format!("/api/auth/{action}");
            for origin in ["", "Origin: http://evil\r\n"] {
                let headers = format!("{origin}{}", s.cookie_header());
                let reply = s.send_unsigned("POST", &path, &headers, "{}").await;
                assert_eq!(reply.status, 403, "{path} {origin}");
                assert_eq!(reply.header("cache-control"), Some("no-store"));
            }
        }
    }

    #[tokio::test]
    async fn the_session_key_needs_only_the_cookie() {
        let s = TestServer::start().await;
        let origin = "Origin: http://x\r\n";
        let path = "/api/auth/session-key";
        let reply = s.send_unsigned("POST", path, origin, "").await;
        assert_eq!(reply.error_code(), "LOGIN_REQUIRED");

        let headers = format!("{origin}{}", s.cookie_header());
        let reply = s.send_unsigned("POST", path, &headers, "").await;
        assert_eq!(reply.status, 200);
        assert_eq!(reply.header("cache-control"), Some("no-store"));
        let key = reply.json();
        assert_eq!(key["key_id"], json!(s.key_id));
        let wrap_key = STANDARD.decode(key["wrap_key"].as_str().unwrap()).unwrap();
        assert_eq!(wrap_key.len(), 32);
        assert!(key["server_time"].is_i64());
    }

    #[tokio::test]
    async fn a_login_sets_the_cookie_and_wrong_passwords_have_to_wait() {
        let s = TestServer::start().await;
        let reply = s.authenticate("login", "correct horse battery").await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        let cookie = reply.header("set-cookie").unwrap();
        let name = format!("ak_session_{}=", s.addr.port());
        assert!(cookie.starts_with(&name), "{cookie}");
        assert!(
            cookie.ends_with("; HttpOnly; SameSite=Strict; Path=/; Max-Age=34560000"),
            "{cookie}"
        );
        let setup = s.authenticate("setup", "correct horse battery").await;
        assert_eq!(
            (setup.status, setup.error_code().as_str()),
            (409, "ALREADY_EXISTS")
        );

        for _ in 0..5 {
            let reply = s.authenticate("login", "a wrong password").await;
            assert_eq!(
                (reply.status, reply.error_code().as_str()),
                (401, "WRONG_PASSWORD")
            );
        }
        let reply = s.authenticate("login", "correct horse battery").await;
        assert_eq!(
            (reply.status, reply.error_code().as_str()),
            (429, "TOO_MANY_ATTEMPTS")
        );
        assert_eq!(reply.header("retry-after"), Some("1"));
    }

    #[tokio::test]
    async fn pages_and_files_need_a_session() {
        let s = TestServer::start().await;
        let page = s.page("/doc/a?x=1");
        let reply = s.send_unsigned("GET", &page, "", "").await;
        assert_eq!(reply.status, 303);
        let next = page.replace('?', "%3F").replace('=', "%3D");
        assert_eq!(
            reply.header("location"),
            Some(format!("/login?next={next}").as_str())
        );
        assert_eq!(reply.header("cache-control"), Some("no-store"));
        for path in ["/", "/settings", &s.page(""), &s.page("/history")] {
            let reply = s.send_unsigned("GET", path, "", "").await;
            assert_eq!(reply.status, 303, "{path}");
            assert!(!reply.body.contains("Proj"), "{path}");
        }

        let assets = s.dir.path().join("proj/_assets/a");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(assets.join("x.txt"), "file").unwrap();
        let file = s.page("/assets/a/x.txt");
        assert_eq!(s.send_unsigned("GET", &file, "", "").await.status, 401);
        let served = s.send_unsigned("GET", &file, &s.cookie_header(), "").await;
        assert_eq!((served.status, served.body.as_str()), (200, "file"));
        assert_eq!(served.header("cache-control"), Some("private, no-cache"));
    }

    #[tokio::test]
    async fn the_policy_of_a_page_allows_its_one_inline_script() {
        let s = TestServer::start().await;
        let doc = s.create("a.md", "# One").await;
        let doc = s.page(&format!("/doc/{}", doc["id"].as_str().unwrap()));
        for path in ["/", "/settings", &s.page(""), &doc, "/login"] {
            let reply = s.get(path).await;
            assert_eq!(reply.status, 200, "{path}");
            assert_eq!(reply.header("cache-control"), Some("no-store"), "{path}");
            let policy = reply.header("content-security-policy").unwrap();
            let inline: Vec<&str> = reply
                .body
                .split("<script>")
                .skip(1)
                .map(|rest| rest.split("</script>").next().unwrap())
                .collect();
            assert_eq!(inline.len(), usize::from(path != "/login"), "{path}");
            for script in inline {
                let hash = STANDARD.encode(Sha256::digest(script.as_bytes()));
                assert!(policy.contains(&format!("'sha256-{hash}'")), "{path}");
            }
        }
    }

    #[tokio::test]
    async fn without_a_password_every_page_leads_to_the_setup() {
        let s = TestServer::start().await;
        assert_eq!(s.get("/setup").await.header("location"), Some("/login"));

        let file = s.dir.path().join("config.yaml");
        let config = std::fs::read_to_string(&file).unwrap();
        let (without, _) = config.split_once("auth:").unwrap();
        std::fs::write(&file, without).unwrap();
        s.engine.reload_root_config().await.unwrap();

        for path in ["/", "/settings", "/login"] {
            assert_eq!(s.get(path).await.header("location"), Some("/setup"));
        }
        assert_eq!(s.get("/api/system/projects").await.status, 401);
        let login = s.authenticate("login", "correct horse battery").await;
        assert_eq!(
            (login.status, login.error_code().as_str()),
            (409, "SETUP_REQUIRED")
        );
        assert_eq!(s.get("/setup").await.status, 200);
        let setup = s.authenticate("setup", "another long password").await;
        assert_eq!(setup.status, 200, "{}", setup.body);
        assert!(setup.header("set-cookie").is_some());
    }

    #[tokio::test]
    async fn the_end_of_a_session_ends_its_streams() {
        use tokio::io::{AsyncWriteExt, BufReader};
        for action in ["logout", "lock"] {
            let s = TestServer::start().await;
            let mut socket = tokio::net::TcpStream::connect(s.addr).await.unwrap();
            let path = "/api/events?revision=other-1";
            let signed = s.signed("GET", path, "");
            let request =
                format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{signed}\r\n");
            socket.write_all(request.as_bytes()).await.unwrap();
            let mut lines = BufReader::new(socket);
            assert!(next_line(&mut lines).await.is_some());

            let path = format!("/api/auth/{action}");
            let reply = s.send("POST", &path, "", "").await;
            assert_eq!(reply.status, 200, "{}", reply.body);
            assert!(reply.header("set-cookie").unwrap().contains("Max-Age=0"));
            assert_eq!(next_line(&mut lines).await, None);
            assert_eq!(s.get("/api/system/projects").await.status, 401);
            assert_eq!(s.get("/").await.status, 303);
            assert_eq!(s.engine.auth().vault_key().is_ok(), action == "logout");
        }
    }

    #[tokio::test]
    async fn profiles_are_managed_without_showing_the_token() {
        let s = TestServer::start().await;
        let list = "/api/settings/confluence/profiles";
        let work = format!("{list}/work");
        let profile = json!({
            "base_url": "https://example.atlassian.net/wiki",
            "email": "me@example.com",
            "api_token": "token-1234",
        });
        let saved = s.json("PUT", &work, profile).await;
        assert_eq!(saved.status, 200, "{}", saved.body);
        let listed = s.get(list).await;
        assert_eq!(
            listed.json(),
            json!({ "profiles": [{
                "name": "work",
                "base_url": "https://example.atlassian.net/wiki",
                "email": "me@example.com",
                "credentials": "saved",
                "insecure": false,
            }] })
        );
        let page = s.get("/settings").await.body;
        assert!(page.contains("me@example.com"));
        assert!(!page.contains("token-1234") && !page.contains("enc:v1:"));

        let config = "name=Proj&default_confluence_profile=work";
        let used = s.htmx("PUT", &s.api("/config"), config).await;
        assert_eq!(used.status, 200, "{}", used.body);
        let refused = s.send("DELETE", &work, "", "").await;
        assert_eq!(
            (refused.status, refused.error_code().as_str()),
            (409, "PROFILE_IN_USE")
        );
        assert!(refused.body.contains("proj"), "{}", refused.body);
    }

    #[tokio::test]
    async fn drafts_of_new_documents_are_listed_in_their_folder() {
        let s = TestServer::start().await;
        s.create("sub/a.md", "x").await;
        let mut hrefs = Vec::new();
        for path in ["sub/new.md", "missing/deep.md"] {
            let draft = s.engine.create_new_draft("proj", path).await.unwrap();
            let id = draft.draft.draft_id;
            hrefs.push(format!(
                "data-href=\"{}\"",
                s.page(&format!("/drafts/{id}/edit"))
            ));
        }
        let summary = s.engine.get_project_summary("proj").await.unwrap();
        let sub = s.page(&format!("/subprojects/{}", summary.subprojects[0].id));

        let shown = async |path: &str| {
            let page = s.get(path).await.body;
            // The sidebar of every page lists both.
            assert!(
                page.contains("sub/new.md (draft)") && page.contains("missing/deep.md (draft)")
            );
            hrefs
                .iter()
                .map(|href| page.contains(href))
                .collect::<Vec<_>>()
        };
        // A folder that does not exist yet hides no draft.
        assert_eq!(shown(&s.page("")).await, [false, true]);
        assert_eq!(shown(&sub).await, [true, false]);
    }

    #[tokio::test]
    async fn search_understands_filters_and_scopes() {
        let s = TestServer::start().await;
        s.create("sub/a.md", "---\ntags: [api]\n---\nneedle one\n")
            .await;
        s.create("b.md", "needle two").await;
        s.engine.create_project("two", "Two", None).await.unwrap();
        s.engine
            .create_document("two", "c.md", "needle three")
            .await
            .unwrap();
        let sub = s.engine.list_subprojects("proj").await.unwrap()[0]
            .id
            .clone();
        let page = format!("&project={}&subproject={sub}", s.project);

        for (mode, list) in [("keyword", "results"), ("exact", "matches")] {
            let paths = async |rest: &str| {
                let reply = s.get(&format!("/api/search?mode={mode}&{rest}")).await;
                assert_eq!(reply.status, 200, "{}", reply.body);
                let mut paths: Vec<String> = reply.json()[list]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| r["rel_path"].as_str().unwrap().to_string())
                    .collect();
                paths.sort();
                paths
            };
            let all = ["b.md", "c.md", "sub/a.md"];
            assert_eq!(paths("query=NEEDLE").await, all, "{mode}");
            assert_eq!(paths("query=needle+tag%3Aapi").await, all[2..], "{mode}");
            assert_eq!(paths("query=path%3Asub/+needle").await, all[2..], "{mode}");
            assert_eq!(paths("query=needle&tags=api").await, all[2..], "{mode}");
            assert_eq!(
                paths("query=needle&path_prefix=b").await,
                all[..1],
                "{mode}"
            );
            assert_eq!(paths("query=needle&limit=1").await.len(), 1, "{mode}");
            assert!(paths("query=tag%3Aapi").await.is_empty(), "{mode}");

            let scope = |name: &str| format!("query=needle&scope={name}{page}");
            assert_eq!(paths(&scope("all")).await, all, "{mode}");
            assert_eq!(
                paths(&scope("project")).await,
                ["b.md", "sub/a.md"],
                "{mode}"
            );
            assert_eq!(paths(&scope("subproject")).await, all[2..], "{mode}");
        }
        // The dialog sends plain text, not a pattern.
        let reply = s.get("/api/search?mode=exact&query=n..dle").await;
        assert_eq!(reply.json()["matches"], json!([]));
    }

    #[tokio::test]
    async fn invalid_searches_are_refused() {
        let s = TestServer::start().await;
        let long = "x".repeat(501);
        for query in [
            "mode=other&query=x".to_string(),
            "limit=many&query=x".to_string(),
            "subproject=x&query=x&mode=keyword".to_string(),
            "subproject=x&query=x&mode=exact".to_string(),
            format!("query={long}"),
            format!("query={long}&mode=exact"),
        ] {
            let reply = s.get(&format!("/api/search?{query}")).await;
            assert_eq!(reply.status, 400, "{query}");
            assert_eq!(reply.error_code(), "INVALID_SEARCH", "{query}");
        }
        let unknown = s.get("/api/search?query=x&project=unknown").await;
        assert_eq!(unknown.status, 404);
    }

    #[tokio::test]
    async fn found_text_is_shown_as_text_and_links_to_its_heading() {
        let s = TestServer::start().await;
        let text = "# Same\n\nother\n\n# Same\n\n<script>needle</script>\n";
        let id = s.create("a.md", text).await["id"]
            .as_str()
            .unwrap()
            .to_string();
        let href = format!("href=\"{}#h-same-1\"", s.page(&format!("/doc/{id}")));
        for mode in ["keyword", "exact"] {
            let path = format!("/api/search?mode={mode}&query=needle");
            let html = s.htmx("GET", &path, "").await.body;
            assert!(html.contains(&href), "{html}");
            assert!(html.contains("&lt;script&gt;<mark>needle</mark>"), "{html}");
            assert!(!html.contains("<script>"), "{html}");
            assert!(html.contains("Proj · a.md"), "{html}");
        }
        let nothing = s
            .htmx("GET", "/api/search?mode=keyword&query=zzz", "")
            .await;
        assert!(nothing.body.contains("No results."));
        let empty = s.htmx("GET", "/api/search?mode=keyword&query=", "").await;
        assert_eq!(empty.body, "");
    }

    #[tokio::test]
    async fn the_state_of_the_index_is_shown_and_can_be_reset() {
        let s = TestServer::start().await;
        let config = s.dir.path().join("proj/config.yaml");
        let text = std::fs::read_to_string(&config).unwrap();
        let text = format!("{text}\nembeddings:\n  provider: other\n  model: m1\n");
        std::fs::write(&config, text).unwrap();
        s.engine.refresh_all().await.unwrap();
        s.create("a.md", "needle").await;

        let search = s.get("/api/search?query=needle").await.json();
        assert_eq!(search["results"][0]["matched_by"], json!(["keyword"]));
        assert_eq!(search["semantic"]["state"], "unavailable");
        assert!(
            search["semantic"]["reason"]
                .as_str()
                .unwrap()
                .contains("'other'")
        );
        assert_eq!(search["waiting_sections"], 1);
        let html = s.htmx("GET", "/api/search?query=needle", "").await.body;
        assert!(
            html.contains("Semantic search is not available: "),
            "{html}"
        );

        let status = s.get("/api/search/status").await.json();
        let project = &status["projects"][0];
        assert_eq!(project["project_id"], s.project.as_str());
        assert_eq!(
            (&project["model"], &project["documents"]),
            (&json!("m1"), &json!(1))
        );
        let settings = s.get("/settings").await.body;
        assert!(settings.contains("id=\"search-status\"") && settings.contains("0 of 1"));

        let reindex = async |id: &str| {
            let body = json!({ "project": id });
            s.json("POST", "/api/search/reindex", body).await.status
        };
        assert_eq!(reindex(&s.project).await, 200);
        assert_eq!(reindex("unknown").await, 404);
    }

    #[tokio::test]
    async fn every_page_has_the_search_dialog_with_its_scopes() {
        let s = TestServer::start().await;
        let id = s.create("sub/a.md", "x").await["id"]
            .as_str()
            .unwrap()
            .to_string();
        let scopes = async |path: &str| {
            let page = s.get(path).await.body;
            assert!(page.contains("data-search-dialog"), "{path}");
            ["subproject", "project", "all"]
                .map(|scope| page.contains(&format!("<option value=\"{scope}\"")))
        };
        assert_eq!(scopes("/").await, [false, false, true]);
        assert_eq!(scopes("/settings").await, [false, false, true]);
        assert_eq!(scopes(&s.page("")).await, [false, true, true]);
        assert_eq!(scopes(&s.page(&format!("/doc/{id}"))).await, [true; 3]);
        assert_eq!(
            scopes(&s.page(&format!("/doc/{id}/edit"))).await[1..],
            [true; 2]
        );
    }

    const NEW_MCP: &str = "2026-07-28";

    /// The result of a tool: its text blocks, and whether it is an error.
    struct ToolReply {
        blocks: Vec<Value>,
        is_error: bool,
    }

    impl ToolReply {
        fn text(&self, block: usize) -> &str {
            self.blocks[block]["text"].as_str().unwrap()
        }

        fn json(&self) -> Value {
            assert!(!self.is_error, "{}", self.text(0));
            serde_json::from_str(self.text(0)).unwrap()
        }

        fn error(&self) -> &str {
            assert!(self.is_error, "{}", self.text(0));
            self.text(0)
        }
    }

    impl TestServer {
        fn local_host(&self) -> String {
            format!("127.0.0.1:{}", self.addr.port())
        }

        async fn mcp(&self, host: &str, headers: &str, body: &Value) -> Reply {
            let headers = format!(
                "Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n{headers}"
            );
            self.send_to(host, "POST", "/mcp", &headers, &body.to_string())
                .await
        }

        async fn new_client(&self, method: &str, mut params: Value) -> Reply {
            params["_meta"] = json!({
                "io.modelcontextprotocol/protocolVersion": NEW_MCP,
                "io.modelcontextprotocol/clientInfo": { "name": "test-client", "version": "1" },
                "io.modelcontextprotocol/clientCapabilities": {},
            });
            let mut headers =
                format!("MCP-Protocol-Version: {NEW_MCP}\r\nMcp-Method: {method}\r\n");
            if let Some(name) = params["name"].as_str() {
                headers.push_str(&format!("Mcp-Name: {name}\r\n"));
            }
            let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
            self.mcp(&self.local_host(), &headers, &body).await
        }

        async fn tool(&self, name: &str, arguments: Value) -> ToolReply {
            let params = json!({ "name": name, "arguments": arguments });
            let reply = self.new_client("tools/call", params).await;
            assert_eq!(reply.status, 200, "{}", reply.body);
            let result = reply.json()["result"].take();
            ToolReply {
                blocks: result["content"].as_array().unwrap().clone(),
                is_error: result["isError"] == true,
            }
        }

        async fn newest_commit(&self) -> Value {
            let history = self
                .tool("get_project_history", json!({ "project": "proj" }))
                .await;
            history.json()["commits"][0].clone()
        }
    }

    #[tokio::test]
    async fn an_agent_sees_every_tool_with_its_hints() {
        let s = TestServer::start().await;
        let listed = s.new_client("tools/list", json!({})).await.json();
        let tools = listed["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names.len(), 23, "{names:?}");
        assert!(names.is_sorted(), "{names:?}");
        for tool in tools {
            let name = tool["name"].as_str().unwrap();
            let hints = &tool["annotations"];
            // They load content from Confluence.
            let is_outside = [
                "import_confluence_page",
                "link_confluence_page",
                "resolve_confluence_drift",
            ]
            .contains(&name);
            assert_eq!(hints["openWorldHint"], is_outside, "{name}");
            let reads = ["list_", "read_", "get_", "search_", "grep_"]
                .iter()
                .any(|prefix| name.starts_with(prefix));
            // It binds the merge token to the first agent.
            let binds = name == "get_confluence_drift";
            if reads && !binds {
                assert_eq!(hints["readOnlyHint"], true, "{name}");
            } else {
                let destroys = ["delete_document", "batch_update_documents"].contains(&name);
                assert_eq!(hints["destructiveHint"], destroys, "{name}");
            }
        }
    }

    #[tokio::test]
    async fn an_older_client_works_without_a_session() {
        let s = TestServer::start().await;
        let version = "MCP-Protocol-Version: 2025-06-18\r\n";
        let hello = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "old", "version": "1" },
        }});
        let reply = s.mcp(&s.local_host(), "", &hello).await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        assert!(reply.header("mcp-session-id").is_none());
        let instructions = reply.json()["result"]["instructions"].take();
        let instructions = instructions.as_str().unwrap();
        assert!(instructions.len() < 2000 && instructions.contains("search_knowledge"));

        let call = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
            "name": "create_document",
            "arguments": {
                "project": "proj", "path": "a.md", "content": "x", "change_summary": "Why",
            },
        }});
        let reply = s.mcp(&s.local_host(), version, &call).await;
        assert_eq!(reply.json()["result"]["isError"], false, "{}", reply.body);
        // It sent no name with this request, and that of `rmcp` must not appear.
        assert_eq!(s.newest_commit().await["author"], "agent");

        for method in ["GET", "DELETE"] {
            let headers = "Accept: text/event-stream\r\n";
            let reply = s
                .send_to(&s.local_host(), method, "/mcp", headers, "")
                .await;
            assert_eq!(reply.status, 405, "{method}");
        }
    }

    #[tokio::test]
    async fn only_local_programs_can_connect_until_the_setting_changes() {
        let s = TestServer::start().await;
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
        let upload = "/mcp/attachments/a/b/c.txt";
        let version = "MCP-Protocol-Version: 2025-06-18\r\n";
        let from_website = format!("{version}Origin: http://{}\r\n", s.local_host());

        assert_eq!(s.mcp(&s.local_host(), version, &body).await.status, 200);
        let refused = s.mcp("docs.example.com", version, &body).await;
        assert_eq!(refused.status, 403);
        assert_eq!(refused.error_code(), "MCP_LOCAL_ONLY");
        let refused = s.send_to("docs.example.com", "PUT", upload, "", "x").await;
        assert_eq!(refused.error_code(), "MCP_LOCAL_ONLY");

        let config = s.dir.path().join("config.yaml");
        let text = std::fs::read_to_string(&config).unwrap();
        assert!(text.contains("mcp_access: local"), "{text}");
        let text = text.replace("mcp_access: local", "mcp_access: network");
        std::fs::write(&config, text).unwrap();
        s.engine.refresh_all().await.unwrap();
        assert_eq!(s.mcp("docs.example.com", version, &body).await.status, 200);

        // In both modes.
        let host = s.local_host();
        assert_eq!(s.mcp(&host, &from_website, &body).await.status, 403);
        let refused = s.send_to(&host, "PUT", upload, &from_website, "x").await;
        assert_eq!(refused.status, 403);
        // The other addresses still need a session or a signature.
        let api = s.send_to(&host, "GET", &s.api("/documents"), "", "").await;
        assert_ne!(api.status, 200);
    }

    #[tokio::test]
    async fn an_agent_reads_and_changes_a_live_document() {
        let s = TestServer::start().await;
        let lock = s.json("POST", "/api/auth/lock", json!({})).await;
        assert!(lock.status < 300, "{}", lock.body);

        let created = s
            .tool(
                "create_document",
                json!({ "project": "proj", "path": "x/a.md", "content": "one\ntwo\n",
                        "author_name": " my\nagent ", "change_summary": "Add it" }),
            )
            .await
            .json();
        let commit = s.newest_commit().await;
        assert_eq!(commit["commit_hash"], created["commit_hash"]);
        assert_eq!(
            (&commit["edit_type"], &commit["author"], &commit["summary"]),
            (&json!("agent"), &json!("my agent"), &json!("Add it"))
        );
        assert_eq!(commit["paths"], json!(["x/a.md"]));

        let read = |args: Value| s.tool("read_document", args);
        let whole = read(json!({ "project": s.project, "document": "x/a.md" })).await;
        let meta = whole.json();
        assert_eq!(meta["hash"], created["hash"]);
        assert_eq!(meta["document_id"], created["document_id"]);
        assert!(meta.get("has_draft").is_none() && meta.get("next_offset").is_none());
        let lines = meta["total_lines"].as_u64().unwrap();
        assert!(whole.text(1).ends_with(&format!("{lines}\ttwo\n")));
        let first = read(json!({ "project": "proj", "document": "x/a.md", "limit": 1 })).await;
        assert_eq!(first.json()["next_offset"], 2);
        assert_eq!(first.text(1), "1\t---\n");
        let past = read(json!({ "project": "proj", "document": "x/a.md", "offset": 99 })).await;
        assert!(past.error().starts_with("400 INVALID_INPUT: offset 99"));

        let update = |mut args: Value| {
            args["project"] = json!("proj");
            args["document"] = json!("x/a.md");
            args["old_string"] = json!("two");
            args["new_string"] = json!("2");
            s.tool("update_document", args)
        };
        let hash = &created["hash"];
        for (args, expected) in [
            (
                json!({ "expected_hash": hash }),
                "change_summary is required",
            ),
            (
                json!({ "change_summary": "x" }),
                "expected_hash is required",
            ),
            (
                json!({ "expected_hash": hash, "change_summary": "x", "content": "all" }),
                "`content`",
            ),
            (
                json!({ "expected_hash": hash, "target": "draft" }),
                "expected_hash is not used for a draft",
            ),
        ] {
            let reply = update(args).await;
            assert!(
                reply.error().starts_with("400 INVALID_INPUT: "),
                "{expected}"
            );
            assert!(reply.error().contains(expected), "{}", reply.error());
        }
        let updated = update(json!({ "expected_hash": hash, "change_summary": "Shorter" })).await;
        assert_ne!(&updated.json()["hash"], hash);
        assert_eq!(s.newest_commit().await["author"], "test-client");
        let old = update(json!({ "expected_hash": hash, "change_summary": "Again" })).await;
        assert!(old.error().starts_with("409 STALE_VERSION: "));

        let diff = s
            .tool(
                "get_document_history",
                json!({ "project": "proj", "document": "x/a.md",
                        "commit_hash": updated.json()["commit_hash"] }),
            )
            .await;
        assert!(diff.text(1).contains("\n-two\n+2\n"), "{}", diff.text(1));
    }

    #[tokio::test]
    async fn a_batch_error_names_the_change() {
        let s = TestServer::start().await;
        let batch = |changes: Value| {
            let args = json!({ "project": "proj", "changes": changes, "change_summary": "Why" });
            s.tool("batch_update_documents", args)
        };
        let create = |path: &str| json!({ "action": "create", "path": path, "content": "x" });
        let failed = batch(json!([
            create("a.md"),
            { "action": "delete", "document": "none.md", "expected_hash": "x" },
        ]))
        .await;
        let text = failed.error();
        assert!(
            text.starts_with("404 NOT_FOUND: changes[1] 'none.md': "),
            "{text}"
        );
        let none = batch(json!([])).await;
        assert!(none.error().contains("1 to 100"), "{}", none.error());
        let many: Vec<Value> = (0..101).map(|n| create(&format!("{n}.md"))).collect();
        assert!(batch(json!(many)).await.is_error);

        let done = batch(json!([create("a.md"), create("b.md")])).await.json();
        assert_eq!(done["changes"][1]["path"], "b.md");
        assert_eq!(
            s.newest_commit().await["paths"],
            json!(["a.md", "b.md"]),
            "one commit"
        );
    }

    #[tokio::test]
    async fn pages_of_a_list_stay_correct_while_documents_are_added() {
        let s = TestServer::start().await;
        for path in ["b.md", "d.md", "f.md"] {
            s.create(path, "x").await;
        }
        let list = |cursor: Value| {
            let args = json!({ "project": "proj", "limit": 2, "cursor": cursor });
            s.tool("list_documents", args)
        };
        let first = list(Value::Null).await.json();
        assert_eq!(
            (&first["total"], &first["next_cursor"]),
            (&json!(3), &json!("d.md"))
        );
        s.create("a.md", "x").await;
        let second = list(first["next_cursor"].clone()).await.json();
        let paths = |page: &Value| -> Vec<Value> {
            let documents = page["documents"].as_array().unwrap();
            documents.iter().map(|d| d["path"].clone()).collect()
        };
        assert_eq!(paths(&first), ["b.md", "d.md"]);
        assert_eq!(paths(&second), ["f.md"]);
        assert!(second.get("next_cursor").is_none());
    }

    #[tokio::test]
    async fn an_uploaded_file_can_be_read() {
        let s = TestServer::start().await;
        let draft = s
            .tool(
                "create_document",
                json!({ "project": "proj", "path": "a.md", "content": "x", "target": "draft" }),
            )
            .await
            .json();
        let add = |filename: &str| {
            let args = json!({ "project": "proj", "draft_id": draft["draft_id"],
                               "filename": filename });
            s.tool("add_attachment", args)
        };
        let address = add("Größe '1'.txt").await.json();
        let url = address["upload_url"].as_str().unwrap();
        assert_eq!(address["command"], format!("curl -sS -T <file> '{url}'"));
        assert!(!url.contains(['\'', ' ']), "{url}");
        let prefix = format!("http://{}", s.local_host());
        let path = url.strip_prefix(&prefix).unwrap();
        let sent = s.send_to(&s.local_host(), "PUT", path, "", "l1\nl2").await;
        assert_eq!(sent.status, 201, "{}", sent.body);
        assert!(sent.json()["markdown"].as_str().unwrap().starts_with('['));

        let listed = |args: Value| s.tool("list_attachments", args);
        let live = listed(json!({ "project": "proj" })).await.json();
        assert_eq!(live["attachments"], json!([]), "it belongs to the draft");
        let own = json!({ "project": "proj", "draft_id": draft["draft_id"] });
        let own = listed(own).await.json();
        assert_eq!(own["attachments"][0]["path"], sent.json()["rel_path"]);

        let read = |path: &Value, offset: u32| {
            let args = json!({ "project": "proj", "path": path, "offset": offset });
            s.tool("read_attachment", args)
        };
        assert_eq!(read(&sent.json()["rel_path"], 2).await.text(1), "l2");
        for path in ["../config.yaml", "_assets/../config.yaml"] {
            assert!(read(&json!(path), 1).await.is_error, "{path}");
        }

        let png = add("a.png").await.json();
        let path = png["upload_url"].as_str().unwrap();
        let path = path.strip_prefix(&prefix).unwrap();
        // `send_to` sends text, and the signature of a GIF is ASCII.
        let sent = s.send_to(&s.local_host(), "PUT", path, "", "GIF89a").await;
        let image = read(&sent.json()["rel_path"], 1).await;
        assert_eq!(
            (&image.blocks[1]["type"], &image.blocks[1]["mimeType"]),
            (&json!("image"), &json!("image/gif"))
        );
    }

    #[tokio::test]
    async fn the_pages_show_what_an_agent_did() {
        let s = TestServer::start().await;
        let doc = s.create("a.md", "text").await;
        let title = "Drafts by Agents";
        assert!(!s.get(&s.page("")).await.body.contains(title));
        let edited = s
            .tool(
                "update_document",
                json!({ "project": "proj", "document": "a.md", "target": "draft",
                        "old_string": "text", "new_string": "new",
                        "author_name": "<b>x</b>" }),
            )
            .await
            .json();
        let project = s.get(&s.page("")).await.body;
        assert!(project.contains(title));
        assert!(project.contains("&lt;b&gt;x&lt;/b&gt;") && !project.contains("<b>x</b>"));
        let id = doc["id"].as_str().unwrap();
        let document = s.get(&s.page(&format!("/doc/{id}"))).await.body;
        assert!(document.contains(" by &lt;b&gt;x&lt;/b&gt;"));
        let live = json!({ "project": "proj", "document": "a.md" });
        assert_eq!(
            s.tool("read_document", live).await.json()["has_draft"],
            true
        );

        let args = json!({ "project": "proj", "draft_id": edited["draft_id"],
                           "expected_hash": edited["hash"], "author_name": "<i>y</i>",
                           "change_summary": "Save it" });
        s.tool("save_draft_to_live", args).await.json();
        assert!(!s.get(&s.page("")).await.body.contains(title));
        let history = s.get(&s.page("/history")).await.body;
        assert!(history.contains("&lt;i&gt;y&lt;/i&gt;"), "{history}");

        let settings = s.get("/settings").await.body;
        let command = format!(
            "claude mcp add --transport http cowrite http://{}/mcp",
            s.local_host()
        );
        assert!(settings.contains(&command), "{settings}");
        assert!(settings.contains("This computer only"));
    }

    const PAGE_XHTML: &str = "<p>First</p><p>Second</p>";

    /// A project with the document `page.md` from page 7 of an imitation of Confluence.
    async fn linked_server() -> (TestServer, Fake, String) {
        let s = TestServer::start().await;
        let fake = Fake::start().await;
        fake.save("7", "The Page", PAGE_XHTML);
        let token = "token-1234".to_string().into();
        s.engine
            .save_confluence_profile("work", &fake.site(), "me@example.com", token)
            .await
            .unwrap();
        let body = json!({ "url": fake.url("7"), "rel_path": "page.md" });
        let imported = s.json("POST", &s.api("/confluence/import"), body).await;
        assert!(imported.status < 300, "{}", imported.body);
        let document = s.engine.read_document("proj", "page.md").await.unwrap();
        (s, fake, document.id)
    }

    #[tokio::test]
    async fn the_views_of_a_page_are_not_cached() {
        let (s, fake, id) = linked_server().await;
        for rest in ["/confluence", "/confluence/publish", "/confluence/changes"] {
            if rest == "/confluence/changes" {
                fake.save("7", "The Page", "<p>Second and more</p>");
                s.engine
                    .check_confluence_page("proj", "page.md")
                    .await
                    .unwrap();
            }
            let reply = s.get(&s.page(&format!("/doc/{id}{rest}"))).await;
            assert_eq!(reply.status, 200, "{rest}: {}", reply.body);
            assert_eq!(reply.header("cache-control"), Some("no-store"), "{rest}");
        }
        s.engine.auth().lock();
        let locked = s.get(&s.page(&format!("/doc/{id}/confluence"))).await;
        assert!(!locked.body.contains("Second"), "{}", locked.body);
        assert_eq!(fake.count("PUT"), 0);
    }

    #[tokio::test]
    async fn a_page_is_checked_and_published_through_the_api() {
        let (s, fake, id) = linked_server().await;
        let api = |rest: &str| s.api(&format!("/documents/{id}/confluence/{rest}"));
        let checked = s.json("POST", &api("check"), json!({})).await;
        assert_eq!(checked.status, 200, "{}", checked.body);
        assert_eq!(checked.json()["status"], "in_sync");

        let read = s.engine.read_document("proj", "page.md").await.unwrap();
        let text = read.content.replace("First", "Mine");
        let update = s.engine.update_document("proj", "page.md", &text, None, "");
        let hash = update.await.unwrap().hash;
        let body = json!({ "expected_hash": "old", "base_version": 1, "status": "current" });
        let stale = s.json("POST", &api("publish"), body).await;
        assert_eq!(
            (stale.status, stale.error_code().as_str()),
            (409, "STALE_VERSION")
        );
        assert_eq!(fake.count("PUT"), 0);
        let body = json!({ "expected_hash": hash, "base_version": "1", "status": "current" });
        let published = s.json("POST", &api("publish"), body).await;
        assert!(published.status < 300, "{}", published.body);
        assert_eq!(fake.model().pages["7"].xhtml, "<p>Mine</p><p>Second</p>");
    }

    #[tokio::test]
    async fn an_agent_needs_a_token_to_see_the_text_of_a_changed_page() {
        let (s, fake, id) = linked_server().await;
        fake.save("7", "The Page", "<p>First</p><p>Remote words</p>");
        s.engine
            .check_confluence_page("proj", "page.md")
            .await
            .unwrap();

        let target = json!({ "project": "proj", "document": "page.md" });
        let status = s.tool("get_confluence_sync_status", target.clone()).await;
        assert_eq!(status.json()["status"], "drifted");
        let read = s.tool("read_document", target).await;
        let search = json!({ "query": "Second", "project": "proj" });
        let search = s.tool("search_knowledge", search).await;
        for reply in [&status, &read, &search] {
            let text = Value::Array(reply.blocks.clone()).to_string();
            assert!(!text.contains("Remote words"), "{text}");
        }
        for reply in [&read, &search] {
            let text = Value::Array(reply.blocks.clone()).to_string();
            assert!(text.contains("confluence_drift"), "{text}");
        }

        let drift =
            |token: &str| json!({ "project": "proj", "document": "page.md", "merge_token": token });
        let refused = s.tool("get_confluence_drift", drift("cwm_wrong")).await;
        assert!(refused.error().contains("MERGE_TOKEN_INVALID"));
        let path = s.api(&format!("/documents/{id}/confluence/merge-token"));
        let token = s.json("POST", &path, json!({})).await;
        assert_eq!(token.header("cache-control"), Some("no-store"));
        let token = token.json()["token"].as_str().unwrap().to_string();
        let shown = s.tool("get_confluence_drift", drift(&token)).await;
        assert!(!shown.is_error);
        let text = Value::Array(shown.blocks).to_string();
        assert!(
            text.contains("Remote words") && text.contains("merge_handle"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn grep_shows_which_documents_are_drifted() {
        let (s, fake, _) = linked_server().await;
        fake.save("7", "The Page", "<p>Other</p>");
        s.engine
            .check_confluence_page("proj", "page.md")
            .await
            .unwrap();
        let arguments = json!({ "project": "proj", "pattern": "Second" });
        let found = s.tool("grep_documents", arguments).await.json();
        assert_eq!(found["documents"][0]["confluence_drift"], true, "{found}");
    }
}
