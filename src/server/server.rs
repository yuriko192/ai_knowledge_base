use std::{net::SocketAddr, sync::Arc};

use axum::{
    Router,
    routing::{get, post, put},
};
use tokio::net::TcpListener;

use crate::{
    engine::KnowledgeEngine,
    error::{EngineError, Result},
    server::{api, assets, pages},
};

#[derive(Clone)]
pub struct AppState {
    pub engine: Arc<KnowledgeEngine>,
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        // Public & static routes
        .route("/health", get(api::health))
        .route("/static/{*path}", get(assets::serve_static))
        .merge(page_router())
        .merge(api_router())
        .with_state(state)
}

// Server-rendered HTML pages (Maud)
fn page_router() -> Router<AppState> {
    Router::new().route("/", get(pages::dashboard)).nest(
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
            .route("/doc/{id}/edit", get(pages::document_edit)),
    )
}

// API & HTMX endpoints (Phase 5 wraps /api/* with Cookie + Ed25519 signing)
fn api_router() -> Router<AppState> {
    Router::new().nest(
        "/api",
        Router::new()
            .route("/system/projects", get(api::list_projects))
            .route("/system/projects/refresh", post(api::refresh_projects))
            .route("/preview", post(api::preview_markdown))
            .route("/projects", post(api::create_project))
            .merge(project_router()),
    )
}

fn project_router() -> Router<AppState> {
    Router::new().nest(
        "/projects/{project_id}",
        Router::new()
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
            .route("/documents/{id}/move", post(api::move_document)),
    )
}

pub async fn run_server(engine: Arc<KnowledgeEngine>, host: &str, port: u16) -> Result<()> {
    let addr_str = format!("{host}:{port}");
    let addr: SocketAddr = addr_str.parse().map_err(|e| {
        EngineError::InvalidConfig(format!("invalid bind address '{addr_str}': {e}"))
    })?;

    let app = build_router(AppState { engine });
    let listener = TcpListener::bind(addr).await?;
    let local_addr = listener.local_addr()?;

    tracing::info!(url = %format!("http://{local_addr}"), "ai_knowledge server listening");
    println!("ai_knowledge listening on http://{local_addr}");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    tracing::info!("ai_knowledge server shut down cleanly");
    Ok(())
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
            let app = build_router(AppState {
                engine: Arc::new(engine),
            });
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, app).await });
            Self { dir, addr, project }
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
            .json("PUT", &doc, json!({ "content": "two" }))
            .await
            .json();
        assert_eq!(updated["changed"], true);
        let renamed = s
            .json("POST", &format!("{doc}/rename"), json!({ "name": "b" }))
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
                json!({ "subproject_id": "", "filename": "c" }),
            )
            .await
            .json();
        assert_eq!(
            (&moved["id"], &moved["rel_path"]),
            (&json!(id), &json!("c.md"))
        );

        let listed = s.get(&s.api("/documents")).await.json();
        assert_eq!(listed["documents"].as_array().unwrap().len(), 1);
        assert_eq!(s.send("DELETE", &doc, "", "").await.status, 200);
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
        let deleted = s
            .htmx("DELETE", &s.api(&format!("/documents/{id}")), "")
            .await;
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
}
