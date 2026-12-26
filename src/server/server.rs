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
