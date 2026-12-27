use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Router,
    routing::{delete, get, post, put},
};
use jiff::Timestamp;
use tokio::net::TcpListener;

use crate::{
    engine::KnowledgeEngine,
    error::{EngineError, Result},
    server::{api, assets, pages},
    trash,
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
            .route("/documents/{id}/move", post(api::move_document)),
    )
}

pub async fn run_server(engine: Arc<KnowledgeEngine>, host: &str, port: u16) -> Result<()> {
    let addr_str = format!("{host}:{port}");
    let addr: SocketAddr = addr_str.parse().map_err(|e| {
        EngineError::InvalidConfig(format!("invalid bind address '{addr_str}': {e}"))
    })?;

    tokio::spawn(erase_old_trash_daily(engine.data_dir().to_path_buf()));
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
}
