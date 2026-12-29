use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
};

use axum::{
    extract::{Path, Query, Request, State},
    http::{HeaderMap, header},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;

use crate::{
    config::McpAccess,
    discovery::{DiscoveredProjectSummary, ProjectHealth},
    error::EngineError,
    server::{
        links::render_document_html,
        server::AppState,
        views::{
            auth::{render_login, render_setup},
            dashboard::render_dashboard,
            document::{ConfluenceLink, render_document_view, render_new_document},
            error::{render_error_page, render_missing_document_page},
            layout::{Breadcrumb, WebpageContext, render_webpage},
            project::{
                render_project_error, render_project_overview, render_project_settings,
                render_subproject_overview,
            },
            settings::{AgentAccess, render_settings},
        },
    },
};

tokio::task_local! {
    static PAGE_REVISION: String;
}

/// Keeps the revision from before a page reads its data, so that a change during the loading is
/// not missed.
pub async fn with_revision(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    PAGE_REVISION
        .scope(state.engine.revision(), next.run(request))
        .await
}

pub(super) async fn build_webpage(
    state: &AppState,
    active_project: Option<&str>,
    active_doc_id: Option<&str>,
    breadcrumbs: Vec<Breadcrumb>,
    page_title: &str,
) -> WebpageContext {
    build_webpage_with_assets(
        state,
        active_project,
        active_doc_id,
        breadcrumbs,
        page_title,
        vec![],
        vec![],
    )
    .await
}

pub(super) async fn build_webpage_with_assets(
    state: &AppState,
    active_project: Option<&str>,
    active_doc_id: Option<&str>,
    breadcrumbs: Vec<Breadcrumb>,
    page_title: &str,
    page_styles: Vec<&'static str>,
    page_scripts: Vec<&'static str>,
) -> WebpageContext {
    let revision = PAGE_REVISION
        .try_with(Clone::clone)
        .unwrap_or_else(|_| state.engine.revision());
    let projects = state.engine.list_project_summaries().await;
    let mut project_docs = BTreeMap::new();
    let mut project_drafts = BTreeMap::new();
    let mut drifted = BTreeSet::new();
    for p in &projects {
        if p.health != ProjectHealth::Error {
            // The sidebar of every page lists every project, so one failure must not break it.
            let docs = state
                .engine
                .list_documents(&p.slug, None, true)
                .await
                .unwrap_or_else(|err| {
                    tracing::warn!(project = %p.slug, error = %err, "could not list documents");
                    Vec::new()
                });
            project_docs.insert(p.id.clone(), docs);
            let drafts = state
                .engine
                .list_draft_summaries(&p.slug)
                .await
                .unwrap_or_else(|err| {
                    tracing::warn!(project = %p.slug, error = %err, "could not list drafts");
                    Vec::new()
                });
            project_drafts.insert(p.id.clone(), drafts);
            drifted.extend(
                state
                    .engine
                    .drifted_documents(&p.slug)
                    .await
                    .unwrap_or_default(),
            );
        }
    }
    let active_project_id = active_project
        .and_then(|slug| projects.iter().find(|p| p.slug == slug))
        .map(|p| p.id.clone());
    let confluence_profiles = state.engine.confluence_profile_names().await;

    WebpageContext {
        page_title: page_title.to_string(),
        page_styles,
        page_scripts,
        breadcrumbs,
        projects,
        active_project: active_project_id,
        active_subproject_id: None,
        active_doc_id: active_doc_id.map(ToString::to_string),
        project_docs,
        project_drafts,
        drifted,
        confluence_profiles,
        revision,
        notices: state.engine.notices(),
        search: state.engine.search_banners().await,
        fixed_content: false,
    }
}

pub async fn dashboard(State(state): State<AppState>) -> Response {
    let webpage = build_webpage_with_assets(
        &state,
        None,
        None,
        vec![],
        "Projects",
        vec!["/static/pages/dashboard.css"],
        vec![],
    )
    .await;
    render_dashboard(&webpage).into_response()
}

fn project_display_path(state: &AppState, slug: &str) -> String {
    let project_dir = state.engine.data_dir().join(slug);
    std::env::current_dir()
        .ok()
        .and_then(|cwd| {
            project_dir
                .strip_prefix(&cwd)
                .ok()
                .map(std::path::PathBuf::from)
        })
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| slug.to_string())
}

/// Links to the project, then to the subproject and its ancestors, outermost first.
pub(super) fn project_breadcrumbs(
    project: &DiscoveredProjectSummary,
    subproject_id: Option<&str>,
) -> Vec<Breadcrumb> {
    let project_id = &project.id;
    let find = |id: &str| project.subprojects.iter().find(|s| s.id == id);
    let mut chain: Vec<Breadcrumb> = std::iter::successors(subproject_id.and_then(find), |s| {
        s.parent_id.as_deref().and_then(find)
    })
    .map(|s| {
        let id = &s.id;
        Breadcrumb::link(&s.name, format!("/projects/{project_id}/subprojects/{id}"))
    })
    .collect();
    chain.push(Breadcrumb::link(
        &project.name,
        format!("/projects/{project_id}"),
    ));
    chain.reverse();
    chain
}

pub async fn project_overview(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
) -> Response {
    let slug = match state.engine.resolve_project_slug(&project_id).await {
        Ok(slug) => slug,
        Err(err) => {
            let title = if matches!(err, EngineError::ProjectNotFound(_)) {
                "Project Not Found"
            } else {
                "Error"
            };
            let webpage =
                build_webpage(&state, None, None, vec![Breadcrumb::current(title)], title).await;
            return (err.status_code(), render_error_page(&webpage, &err)).into_response();
        }
    };
    let summary = match state.engine.get_project_summary(&slug).await {
        Ok(s) => s,
        Err(err) => {
            let title = if matches!(err, EngineError::ProjectNotFound(_)) {
                "Project Not Found"
            } else {
                "Error"
            };
            let webpage =
                build_webpage(&state, None, None, vec![Breadcrumb::current(title)], title).await;
            return (err.status_code(), render_error_page(&webpage, &err)).into_response();
        }
    };

    let breadcrumbs = vec![Breadcrumb::current(&summary.name)];
    let webpage = build_webpage_with_assets(
        &state,
        Some(&slug),
        None,
        breadcrumbs,
        &summary.name,
        vec!["/static/pages/project.css"],
        vec![],
    )
    .await;

    if summary.health == ProjectHealth::Error {
        return render_project_error(&webpage, &summary).into_response();
    }

    let project_path = project_display_path(&state, &slug);

    let docs = match state.engine.list_documents(&slug, None, false).await {
        Ok(docs) => docs,
        Err(err) => return (err.status_code(), render_error_page(&webpage, &err)).into_response(),
    };
    render_project_overview(&webpage, &summary, &docs, &project_path).into_response()
}

pub async fn subproject_overview(
    State(state): State<AppState>,
    Path((project_id, subproject_id)): Path<(String, String)>,
) -> Response {
    let slug = match state.engine.resolve_project_slug(&project_id).await {
        Ok(slug) => slug,
        Err(err) => {
            let title = if matches!(err, EngineError::ProjectNotFound(_)) {
                "Project Not Found"
            } else {
                "Error"
            };
            let webpage =
                build_webpage(&state, None, None, vec![Breadcrumb::current(title)], title).await;
            return (err.status_code(), render_error_page(&webpage, &err)).into_response();
        }
    };
    let summary = match state.engine.get_project_summary(&slug).await {
        Ok(s) => s,
        Err(err) => {
            let title = if matches!(err, EngineError::ProjectNotFound(_)) {
                "Project Not Found"
            } else {
                "Error"
            };
            let webpage =
                build_webpage(&state, None, None, vec![Breadcrumb::current(title)], title).await;
            return (err.status_code(), render_error_page(&webpage, &err)).into_response();
        }
    };
    let project_id = &summary.id;

    if summary.health == ProjectHealth::Error {
        let webpage = build_webpage(
            &state,
            Some(&slug),
            None,
            vec![Breadcrumb::current(&summary.name)],
            &summary.name,
        )
        .await;
        return render_project_error(&webpage, &summary).into_response();
    }

    let Some(subproject) = summary.subprojects.iter().find(|s| s.id == subproject_id) else {
        let err = EngineError::SubprojectNotFound(subproject_id);
        let webpage = build_webpage(
            &state,
            Some(&slug),
            None,
            vec![
                Breadcrumb::link(&summary.name, format!("/projects/{project_id}")),
                Breadcrumb::current("Not Found"),
            ],
            "Subproject Not Found",
        )
        .await;
        return (err.status_code(), render_error_page(&webpage, &err)).into_response();
    };
    let subproject_name = &subproject.name;
    let project_name = &summary.name;

    let mut breadcrumbs = project_breadcrumbs(&summary, subproject.parent_id.as_deref());
    breadcrumbs.push(Breadcrumb::current(&subproject.name));

    let mut webpage = build_webpage_with_assets(
        &state,
        Some(&slug),
        None,
        breadcrumbs,
        &format!("{subproject_name} — {project_name}"),
        vec!["/static/pages/project.css"],
        vec![],
    )
    .await;
    webpage.active_subproject_id = Some(subproject.id.clone());

    let project_path = project_display_path(&state, &slug);
    let sub_path = &subproject.relative_path;
    let display_path = format!("{project_path}/{sub_path}");
    let docs = match state
        .engine
        .list_documents(&slug, Some(&subproject.id), false)
        .await
    {
        Ok(docs) => docs,
        Err(err) => return (err.status_code(), render_error_page(&webpage, &err)).into_response(),
    };

    render_subproject_overview(&webpage, &summary, subproject, &docs, &display_path).into_response()
}

pub async fn project_settings(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
) -> Response {
    let slug = match state.engine.resolve_project_slug(&project_id).await {
        Ok(slug) => slug,
        Err(err) => {
            let webpage = build_webpage(
                &state,
                None,
                None,
                vec![Breadcrumb::current("Error")],
                "Error",
            )
            .await;
            return (err.status_code(), render_error_page(&webpage, &err)).into_response();
        }
    };
    let summary = match state.engine.get_project_summary(&slug).await {
        Ok(s) => s,
        Err(err) => {
            let webpage = build_webpage(
                &state,
                None,
                None,
                vec![Breadcrumb::current("Error")],
                "Error",
            )
            .await;
            return (err.status_code(), render_error_page(&webpage, &err)).into_response();
        }
    };
    let project_id = &summary.id;
    let project_name = &summary.name;

    let breadcrumbs = vec![
        Breadcrumb::link(&summary.name, format!("/projects/{project_id}")),
        Breadcrumb::current("Settings"),
    ];
    let webpage = build_webpage_with_assets(
        &state,
        Some(&slug),
        None,
        breadcrumbs,
        &format!("Settings — {project_name}"),
        vec!["/static/pages/settings.css"],
        vec![],
    )
    .await;

    if summary.health == ProjectHealth::Error {
        return render_project_error(&webpage, &summary).into_response();
    }

    let config = match state.engine.get_project_config(&slug).await {
        Ok(c) => c,
        Err(err) => return (err.status_code(), render_error_page(&webpage, &err)).into_response(),
    };

    let project_path = project_display_path(&state, &slug);
    let config_path = format!("{project_path}/config.yaml");
    let embeddings = match &config.embeddings {
        Some(embeddings) => embeddings.clone(),
        None => state.engine.root_config().await.embeddings,
    };
    let index = state
        .engine
        .search_status()
        .await
        .into_iter()
        .find(|status| status.project_id == *project_id);
    render_project_settings(
        &webpage,
        &summary,
        &config,
        &config_path,
        &embeddings,
        index.as_ref(),
    )
    .into_response()
}

#[derive(Deserialize)]
pub struct NewDocQuery {
    pub subproject: Option<String>,
}

pub async fn new_document_page(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    Query(query): Query<NewDocQuery>,
) -> Response {
    let slug = match state.engine.resolve_project_slug(&project_id).await {
        Ok(slug) => slug,
        Err(err) => {
            let webpage = build_webpage(
                &state,
                None,
                None,
                vec![Breadcrumb::current("Error")],
                "Error",
            )
            .await;
            return (err.status_code(), render_error_page(&webpage, &err)).into_response();
        }
    };
    let summary = match state.engine.get_project_summary(&slug).await {
        Ok(s) => s,
        Err(err) => {
            let webpage = build_webpage(
                &state,
                None,
                None,
                vec![Breadcrumb::current("Error")],
                "Error",
            )
            .await;
            return (err.status_code(), render_error_page(&webpage, &err)).into_response();
        }
    };
    let project_name = &summary.name;

    let mut breadcrumbs = project_breadcrumbs(&summary, query.subproject.as_deref());
    breadcrumbs.push(Breadcrumb::current("New Document"));
    let webpage = build_webpage_with_assets(
        &state,
        Some(&slug),
        None,
        breadcrumbs,
        &format!("New Document — {project_name}"),
        vec!["/static/pages/editor.css"],
        vec![],
    )
    .await;

    if summary.health == ProjectHealth::Error {
        return render_project_error(&webpage, &summary).into_response();
    }

    render_new_document(&webpage, &summary, query.subproject.as_deref()).into_response()
}

/// The error of a document page. A document that is only missing on disk can be deleted there.
pub(super) async fn document_error_page(
    state: &AppState,
    slug: &str,
    summary: &DiscoveredProjectSummary,
    id: &str,
    err: &EngineError,
) -> Response {
    let project_id = &summary.id;
    let title = if matches!(err, EngineError::DocumentNotFound(_)) {
        "Document Not Found"
    } else {
        "Error"
    };
    let webpage = build_webpage(
        state,
        Some(slug),
        None,
        vec![
            Breadcrumb::link(&summary.name, format!("/projects/{project_id}")),
            Breadcrumb::current(title),
        ],
        title,
    )
    .await;
    // The not-found error carries the path only when the index still has the row.
    let page = match err {
        EngineError::DocumentNotFound(rel_path) if rel_path != id => {
            render_missing_document_page(&webpage, err, project_id, id, rel_path)
        }
        _ => render_error_page(&webpage, err),
    };
    (err.status_code(), page).into_response()
}

pub async fn document_view(
    State(state): State<AppState>,
    Path((project_id, id)): Path<(String, String)>,
) -> Response {
    let slug = match state.engine.resolve_project_slug(&project_id).await {
        Ok(slug) => slug,
        Err(err) => {
            let webpage = build_webpage(
                &state,
                None,
                None,
                vec![Breadcrumb::current("Error")],
                "Error",
            )
            .await;
            return (err.status_code(), render_error_page(&webpage, &err)).into_response();
        }
    };
    let summary = match state.engine.get_project_summary(&slug).await {
        Ok(s) => s,
        Err(err) => {
            let webpage = build_webpage(
                &state,
                None,
                None,
                vec![Breadcrumb::current("Error")],
                "Error",
            )
            .await;
            return (err.status_code(), render_error_page(&webpage, &err)).into_response();
        }
    };
    let project_name = &summary.name;

    if summary.health == ProjectHealth::Error {
        let webpage = build_webpage(
            &state,
            Some(&slug),
            None,
            vec![Breadcrumb::current(&summary.name)],
            &summary.name,
        )
        .await;
        return render_project_error(&webpage, &summary).into_response();
    }

    let doc = match state.engine.read_document(&slug, &id).await {
        Ok(d) => d,
        Err(err) => return document_error_page(&state, &slug, &summary, &id, &err).await,
    };
    let doc_title = &doc.title;

    let mut breadcrumbs = project_breadcrumbs(&summary, doc.subproject_id.as_deref());
    let file_name = doc.rel_path.rsplit('/').next().unwrap_or(&doc.rel_path);
    breadcrumbs.push(Breadcrumb::current(file_name));

    let webpage = build_webpage_with_assets(
        &state,
        Some(&slug),
        Some(&doc.id),
        breadcrumbs,
        &format!("{doc_title} — {project_name}"),
        vec!["/static/pages/document.css"],
        vec!["/static/pages/document.js"],
    )
    .await;

    let rendered =
        render_document_html(&state.engine, &summary, &doc.rel_path, &doc.content, None).await;
    let draft = match state.engine.draft_of_document(&slug, &doc.id).await {
        Ok(draft) => draft,
        Err(err) => return (err.status_code(), render_error_page(&webpage, &err)).into_response(),
    };
    let sync = match state.engine.sync_state(&slug, &doc.id).await {
        Ok(sync) => sync,
        Err(err) => return (err.status_code(), render_error_page(&webpage, &err)).into_response(),
    };
    let has_cards = state
        .engine
        .has_cards(&slug, &doc.rel_path, &doc.content)
        .await;
    let link = ConfluenceLink {
        sync: sync.as_ref(),
        has_cards,
    };
    render_document_view(&webpage, &summary, &doc, &rendered, draft.as_ref(), &link).into_response()
}

pub async fn setup_page(State(state): State<AppState>) -> Response {
    if state.engine.auth().has_password() {
        return Redirect::to("/login").into_response();
    }
    render_setup().into_response()
}

#[derive(Deserialize)]
pub struct LoginQuery {
    next: Option<String>,
}

/// Only an address inside the app, so that a link cannot lead to another website.
fn local_next(next: Option<&str>) -> &str {
    next.filter(|next| {
        next.starts_with('/')
            && !next[1..].starts_with(['/', '\\'])
            // A browser drops tabs and line breaks, which would bring two slashes together.
            && !next.contains(char::is_control)
    })
    .unwrap_or("/")
}

pub async fn login_page(
    State(state): State<AppState>,
    Query(query): Query<LoginQuery>,
) -> Response {
    if !state.engine.auth().has_password() {
        return Redirect::to("/setup").into_response();
    }
    render_login(local_next(query.next.as_deref())).into_response()
}

/// The address for the command that connects an agent. From the network, the browser already
/// knows a name that works.
async fn agent_access(state: &AppState, headers: &HeaderMap) -> AgentAccess {
    let access = state.engine.mcp_access().await;
    let listening = state
        .engine
        .address()
        .and_then(|address| address.parse::<SocketAddr>().ok())
        .filter(|address| !address.ip().is_unspecified());
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .filter(|_| access == McpAccess::Network)
        .map(str::to_string)
        .or_else(|| listening.map(|address| address.to_string()))
        .unwrap_or_else(|| format!("127.0.0.1:{}", state.port));
    AgentAccess {
        url: format!("http://{host}{}", state.engine.mcp_path()),
        access,
    }
}

pub async fn settings_page(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, EngineError> {
    // Locked between the check of the session and here.
    let profiles = state.engine.confluence_profiles().await?;
    let webpage = build_webpage_with_assets(
        &state,
        None,
        None,
        vec![
            Breadcrumb::link("Projects", "/"),
            Breadcrumb::current("Settings"),
        ],
        "Settings",
        vec!["/static/pages/settings.css"],
        vec!["/static/pages/settings.js"],
    )
    .await;
    let search = state.engine.search_status().await;
    let embeddings = state.engine.root_config().await.embeddings;
    let agents = agent_access(&state, &headers).await;
    let page = render_settings(&profiles, &embeddings.base_url, &search, &agents);
    Ok(render_webpage(&webpage, page).into_response())
}

#[cfg(test)]
mod tests {
    use super::local_next;

    #[test]
    fn the_login_leads_only_to_a_page_of_the_app() {
        for local in ["/", "/projects/a/doc/b?x=1", "/a//b"] {
            assert_eq!(local_next(Some(local)), local);
        }
        for foreign in [
            "",
            "//example.com",
            "/\\example.com",
            "/\t/example.com",
            "/\n/example.com",
            "https://example.com",
            "javascript:alert(1)",
        ] {
            assert_eq!(local_next(Some(foreign)), "/", "{foreign:?}");
        }
        assert_eq!(local_next(None), "/");
    }
}
