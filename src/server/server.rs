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
        // Server-rendered HTML pages (Maud)
        .route("/", get(pages::dashboard))
        .route("/projects/{project_id}", get(pages::project_overview))
        .route(
            "/projects/{project_id}/settings",
            get(pages::project_settings),
        )
        .route("/projects/{project_id}/new", get(pages::new_document_page))
        .route(
            "/projects/{project_id}/subprojects/{*subproject_path}",
            get(pages::subproject_overview),
        )
        .route("/projects/{project_id}/doc/{id}", get(pages::document_view))
        .route(
            "/projects/{project_id}/doc/{id}/edit",
            get(pages::document_edit),
        )
        .merge(api_router())
        .with_state(state)
}

// API & HTMX endpoints (Phase 5 wraps /api/* with Cookie + Ed25519 signing)
fn api_router() -> Router<AppState> {
    Router::new()
        .route("/api/system/projects", get(api::list_projects))
        .route("/api/system/projects/refresh", post(api::refresh_projects))
        .route("/api/preview", post(api::preview_markdown))
        .route("/api/projects", post(api::create_project))
        .route(
            "/api/projects/{project_id}/config",
            put(api::update_project_config),
        )
        .route(
            "/api/projects/{project_id}/rename",
            post(api::rename_project),
        )
        .route(
            "/api/projects/{project_id}/subprojects",
            post(api::create_subproject),
        )
        .route(
            "/api/projects/{project_id}/subprojects/rename",
            post(api::rename_subproject),
        )
        .route(
            "/api/projects/{project_id}/order",
            put(api::reorder_entries),
        )
        .route(
            "/api/projects/{project_id}/documents",
            get(api::list_documents).post(api::create_document),
        )
        .route(
            "/api/projects/{project_id}/documents/{id}",
            get(api::read_document)
                .put(api::update_document)
                .delete(api::delete_document),
        )
        .route(
            "/api/projects/{project_id}/documents/{id}/move",
            post(api::move_document),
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
