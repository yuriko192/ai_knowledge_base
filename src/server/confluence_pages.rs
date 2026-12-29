//! Pages that show a document next to its page in Confluence.

use axum::{
    extract::{Path, Query, State},
    http::{HeaderValue, header},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;

use crate::{
    discovery::DiscoveredProjectSummary,
    document::DocumentWithContent,
    engine::SyncStatus,
    error::{EngineError, Result},
    server::{
        assets::file_response,
        links::render_document_html,
        pages::{build_webpage_with_assets, project_breadcrumbs},
        server::AppState,
        views::{
            confluence::{
                ConfluencePage, render_changes, render_confluence_page, render_import, render_link,
                render_publish, render_publish_new,
            },
            error::render_error_page,
            layout::{Breadcrumb, WebpageContext},
        },
    },
};

struct Loaded {
    slug: String,
    project: DiscoveredProjectSummary,
    document: DocumentWithContent,
}

async fn load(state: &AppState, project_id: &str, id: &str) -> Result<Loaded> {
    let slug = state.engine.resolve_project_slug(project_id).await?;
    Ok(Loaded {
        project: state.engine.get_project_summary(&slug).await?,
        document: state.engine.read_document(&slug, id).await?,
        slug,
    })
}

async fn webpage(state: &AppState, loaded: &Loaded, title: &str) -> WebpageContext {
    let document = &loaded.document;
    let mut breadcrumbs = project_breadcrumbs(&loaded.project, document.subproject_id.as_deref());
    let name = document.rel_path.rsplit('/').next().unwrap_or_default();
    breadcrumbs.push(Breadcrumb::link(
        name,
        format!("/projects/{}/doc/{}", loaded.project.id, document.id),
    ));
    breadcrumbs.push(Breadcrumb::current(title));
    build_webpage_with_assets(
        state,
        Some(&loaded.slug),
        Some(&document.id),
        breadcrumbs,
        &format!("{title} — {}", document.title),
        vec!["/static/pages/document.css", "/static/pages/confluence.css"],
        vec!["/static/pages/confluence.js"],
    )
    .await
}

/// The error inside the app, because these pages are opened with a link.
async fn error_page(state: &AppState, err: &EngineError) -> Response {
    let webpage = build_webpage_with_assets(
        state,
        None,
        None,
        vec![Breadcrumb::current("Error")],
        "Error",
        vec![],
        vec![],
    )
    .await;
    (err.status_code(), render_error_page(&webpage, err)).into_response()
}

/// Content of Confluence must not stay in the cache of the browser.
fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn finish(result: std::result::Result<Response, Response>) -> Response {
    no_store(result.unwrap_or_else(|error| error))
}

#[derive(Deserialize)]
pub struct ImportQuery {
    subproject: Option<String>,
}

pub async fn import_page(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    Query(query): Query<ImportQuery>,
) -> Response {
    let project = async {
        let slug = state.engine.resolve_project_slug(&project_id).await?;
        // A project that is not loaded cannot import.
        state.engine.get_project_handle(&slug).await?;
        state.engine.get_project_summary(&slug).await
    };
    let project = match project.await {
        Ok(project) => project,
        Err(err) => return error_page(&state, &err).await,
    };
    let mut breadcrumbs = project_breadcrumbs(&project, query.subproject.as_deref());
    breadcrumbs.push(Breadcrumb::current("Import from Confluence"));
    let webpage = build_webpage_with_assets(
        &state,
        Some(&project.slug),
        None,
        breadcrumbs,
        &format!("Import from Confluence — {}", project.name),
        vec!["/static/pages/confluence.css"],
        vec!["/static/pages/confluence.js"],
    )
    .await;
    render_import(&webpage, &project, query.subproject.as_deref()).into_response()
}

#[derive(Deserialize)]
pub struct StateQuery {
    #[serde(default)]
    state: String,
}

pub async fn confluence_page(
    State(state): State<AppState>,
    Path((project_id, id)): Path<(String, String)>,
    Query(query): Query<StateQuery>,
) -> Response {
    let show_draft = query.state == "draft";
    let page = async {
        let loaded = load(&state, &project_id, &id).await?;
        let sync = state.engine.sync_state(&loaded.slug, &id).await?;
        let view = match &sync {
            Some(sync) if sync.status != SyncStatus::NeedsBaseline => {
                state
                    .engine
                    .confluence_view(&loaded.slug, &id, show_draft)
                    .await?
            }
            _ => None,
        };
        Ok::<_, EngineError>((loaded, sync, view))
    };
    let (loaded, sync, view) = match page.await {
        Ok(found) => found,
        Err(EngineError::NeedsBaseline) => {
            return Redirect::to(&link_url(&project_id, &id)).into_response();
        }
        Err(err) => return error_page(&state, &err).await,
    };
    let (Some(sync), Some(view)) = (sync, view) else {
        // Such as a draft that was published in the meantime.
        let url = if show_draft {
            format!("/projects/{project_id}/doc/{id}/confluence")
        } else {
            link_url(&project_id, &id)
        };
        return Redirect::to(&url).into_response();
    };
    let document = &loaded.document;
    let rendered = render_document_html(
        &state.engine,
        &loaded.project,
        &document.rel_path,
        &view.body,
        None,
    )
    .await;
    let webpage = webpage(&state, &loaded, "Confluence").await;
    let page = ConfluencePage {
        project_id: &project_id,
        document,
        sync: &sync,
        view: &view,
        show_draft,
    };
    no_store(render_confluence_page(&webpage, &page, &rendered).into_response())
}

fn link_url(project_id: &str, id: &str) -> String {
    format!("/projects/{project_id}/doc/{id}/confluence/link")
}

pub async fn link_page(
    State(state): State<AppState>,
    Path((project_id, id)): Path<(String, String)>,
) -> Response {
    let result = async {
        let loaded = load(&state, &project_id, &id).await?;
        let sync = state.engine.sync_state(&loaded.slug, &id).await?;
        Ok::<_, EngineError>((loaded, sync))
    };
    match result.await {
        Ok((loaded, sync)) => {
            let webpage = webpage(&state, &loaded, "Link to Confluence").await;
            render_link(&webpage, &project_id, &loaded.document, sync.as_ref()).into_response()
        }
        Err(err) => error_page(&state, &err).await,
    }
}

pub async fn changes_page(
    State(state): State<AppState>,
    Path((project_id, id)): Path<(String, String)>,
) -> Response {
    let result = async {
        let loaded = load(&state, &project_id, &id).await?;
        let review = state.engine.review_changes(&loaded.slug, &id).await?;
        let token = state.engine.merge_token_state(&loaded.slug, &id).await?;
        Ok::<_, EngineError>((loaded, review, token))
    };
    finish(match result.await {
        Ok((loaded, review, token)) => {
            let webpage = webpage(&state, &loaded, "Review Changes").await;
            Ok(render_changes(
                &webpage,
                &project_id,
                &loaded.document,
                &review,
                token.as_ref(),
            )
            .into_response())
        }
        Err(EngineError::NeedsBaseline) => {
            Err(Redirect::to(&link_url(&project_id, &id)).into_response())
        }
        // Resolved in the meantime, by the user in another tab or by an agent.
        Err(EngineError::NotDrifted) => {
            let url = format!("/projects/{project_id}/doc/{id}/confluence");
            Err(Redirect::to(&url).into_response())
        }
        Err(err) => Err(error_page(&state, &err).await),
    })
}

pub async fn publish_page(
    State(state): State<AppState>,
    Path((project_id, id)): Path<(String, String)>,
) -> Response {
    let result = async {
        let loaded = load(&state, &project_id, &id).await?;
        let preview = state.engine.preview_publish(&loaded.slug, &id).await?;
        Ok::<_, EngineError>((loaded, preview))
    };
    finish(match result.await {
        Ok((loaded, preview)) => {
            let webpage = webpage(&state, &loaded, "Publish").await;
            let page = match &preview.state {
                Some(sync) => {
                    render_publish(&webpage, &project_id, &loaded.document, sync, &preview)
                }
                None => render_publish_new(&webpage, &project_id, &loaded.document, &preview),
            };
            Ok(page.into_response())
        }
        Err(EngineError::NeedsBaseline) => {
            Err(Redirect::to(&link_url(&project_id, &id)).into_response())
        }
        Err(err) => Err(error_page(&state, &err).await),
    })
}

#[derive(Deserialize)]
pub struct FileQuery {
    version: i64,
}

pub async fn confluence_file(
    State(state): State<AppState>,
    Path((project_id, id, attachment_id)): Path<(String, String, String)>,
    Query(query): Query<FileQuery>,
) -> Result<Response> {
    let slug = state.engine.resolve_project_slug(&project_id).await?;
    let file = state
        .engine
        .confluence_file(&slug, &id, &attachment_id, query.version)
        .await?;
    let mime = file.mime_type();
    let mut response = no_store(file_response(file.bytes, mime));
    if !mime.starts_with("image/") {
        let name = crate::server::links::encode_path(&file.filename).replace('/', "%2F");
        if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename*=UTF-8''{name}")) {
            response
                .headers_mut()
                .insert(header::CONTENT_DISPOSITION, value);
        }
    }
    Ok(response)
}
