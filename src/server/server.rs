use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Router,
    extract::DefaultBodyLimit,
    middleware,
    routing::{delete, get, post, put},
};
use jiff::Timestamp;
use tokio::net::TcpListener;

use crate::{
    attachment::MAX_ATTACHMENT_BYTES,
    engine::KnowledgeEngine,
    error::{EngineError, Result},
    server::{api, assets, draft_api, history_pages, pages},
    trash,
    watcher::watch_data_dir,
};

/// A request can carry the whole text of a document, so it gets the same limit as a file.
const MAX_BODY_BYTES: usize = MAX_ATTACHMENT_BYTES as usize;

#[derive(Clone)]
pub struct AppState {
    pub engine: Arc<KnowledgeEngine>,
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        // Public & static routes
        .route("/health", get(api::health))
        .route("/static/{*path}", get(assets::serve_static))
        .merge(page_router(state.clone()))
        .merge(api_router())
        .with_state(state)
}

// Server-rendered HTML pages (Maud)
fn page_router(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/", get(pages::dashboard))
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
                .route("/doc/{id}", get(pages::document_view))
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
                )
                .route("/assets/{*path}", get(assets::serve_attachment)),
        )
        .route_layer(middleware::from_fn_with_state(state, pages::with_revision))
}

// API & HTMX endpoints (Phase 5 wraps /api/* with Cookie + Ed25519 signing)
fn api_router() -> Router<AppState> {
    Router::new().nest(
        "/api",
        Router::new()
            .route("/system/projects", get(api::list_projects))
            .route("/system/projects/refresh", post(api::refresh_projects))
            .route("/events", get(api::events))
            .route("/preview", post(api::preview_markdown))
            .route("/projects", post(api::create_project))
            .merge(project_router())
            .layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
    )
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

pub async fn run_server(engine: Arc<KnowledgeEngine>, host: &str, port: u16) -> Result<()> {
    let addr_str = format!("{host}:{port}");
    let addr: SocketAddr = addr_str.parse().map_err(|e| {
        EngineError::InvalidConfig(format!("invalid bind address '{addr_str}': {e}"))
    })?;

    tokio::spawn(erase_old_trash_daily(engine.data_dir().to_path_buf()));
    tokio::spawn(watch_data_dir(Arc::clone(&engine)));
    let streams = Arc::clone(&engine);
    let app = build_router(AppState { engine });
    let listener = TcpListener::bind(addr).await?;
    let local_addr = listener.local_addr()?;

    tracing::info!(url = %format!("http://{local_addr}"), "ai_knowledge server listening");
    println!("ai_knowledge listening on http://{local_addr}");

    axum::serve(listener, app)
        // An open stream would keep the server from shutting down.
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            streams.stop_streams();
        })
        .await?;

    tracing::info!("ai_knowledge server shut down cleanly");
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

    use serde_json::{Value, json};

    use super::*;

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
            let app = build_router(AppState {
                engine: Arc::clone(&engine),
            });
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, app).await });
            Self {
                dir,
                engine,
                addr,
                project,
            }
        }

        async fn send(&self, method: &str, path: &str, headers: &str, body: &str) -> Reply {
            let addr = self.addr;
            let length = body.len();
            let request = format!(
                "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: {length}\r\n{headers}\r\n{body}"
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
    async fn health_reports_the_version_and_data_dir() {
        let s = TestServer::start().await;
        let reply = s.get("/health").await;
        assert_eq!(reply.status, 200);
        let data_dir = s.dir.path().canonicalize().unwrap();
        assert_eq!(
            reply.json(),
            json!({ "status": "ok", "version": env!("CARGO_PKG_VERSION"), "data_dir": data_dir })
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
        assert!(s.get(&s.page("")).await.body.contains("Unpublished Drafts"));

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
            let request = format!(
                "GET /api/events?revision={revision} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
            );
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
}
