use axum::{
    extract::{Path, Query, State},
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use crate::{
    discovery::ProjectHealth,
    markdown::render_html,
    server::{
        server::AppState,
        views::{
            dashboard::render_dashboard,
            document::{render_document_edit, render_document_view, render_new_document},
            error::render_error_page,
            layout::{Breadcrumb, ShellContext},
            project::{render_project_error, render_project_overview, render_project_settings},
        },
    },
};

async fn build_shell(
    state: &AppState,
    active_project: Option<&str>,
    active_doc_id: Option<&str>,
    breadcrumbs: Vec<Breadcrumb>,
    page_title: &str,
) -> ShellContext {
    build_shell_with_assets(state, active_project, active_doc_id, breadcrumbs, page_title, vec![], vec![]).await
}

async fn build_shell_with_assets(
    state: &AppState,
    active_project: Option<&str>,
    active_doc_id: Option<&str>,
    breadcrumbs: Vec<Breadcrumb>,
    page_title: &str,
    page_styles: Vec<&'static str>,
    page_scripts: Vec<&'static str>,
) -> ShellContext {
    let projects = state.engine.list_project_summaries().await;
    let active_docs = match active_project {
        Some(slug) => state
            .engine
            .list_documents(slug, None, true)
            .await
            .unwrap_or_default(),
        None => Vec::new(),
    };
    let confluence_profiles = state.engine.confluence_profile_names().await;

    ShellContext {
        page_title: page_title.to_string(),
        page_styles,
        page_scripts,
        breadcrumbs,
        projects,
        active_project: active_project.map(ToString::to_string),
        active_doc_id: active_doc_id.map(ToString::to_string),
        active_docs,
        confluence_profiles,
    }
}

pub async fn dashboard(State(state): State<AppState>) -> Response {
    let shell = build_shell_with_assets(
        &state,
        None,
        None,
        vec![],
        "Projects",
        vec!["/static/pages/dashboard.css"],
        vec![],
    )
    .await;
    render_dashboard(&shell).into_response()
}

fn project_display_path(state: &AppState, slug: &str) -> String {
    let project_dir = state.engine.data_dir().join(slug);
    std::env::current_dir()
        .ok()
        .and_then(|cwd| project_dir.strip_prefix(&cwd).ok().map(std::path::PathBuf::from))
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| slug.to_string())
}

pub async fn project_overview(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> Response {
    let summary = match state.engine.get_project_summary(&slug).await {
        Ok(s) => s,
        Err(err) => {
            let shell = build_shell(
                &state,
                None,
                None,
                vec![Breadcrumb::current("Not Found")],
                "Project Not Found",
            )
            .await;
            return (err.status_code(), render_error_page(&shell, &err)).into_response();
        }
    };

    let breadcrumbs = vec![Breadcrumb::current(&summary.name)];
    let shell = build_shell_with_assets(
        &state,
        Some(&slug),
        None,
        breadcrumbs,
        &summary.name,
        vec!["/static/pages/project.css"],
        vec!["/static/pages/project.js"],
    )
    .await;

    if summary.health == ProjectHealth::Error {
        return render_project_error(&shell, &summary).into_response();
    }

    let project_path = project_display_path(&state, &slug);

    let docs = state
        .engine
        .list_documents(&slug, None, true)
        .await
        .unwrap_or_default();
    render_project_overview(&shell, &summary, &docs, &project_path).into_response()
}

pub async fn project_settings(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> Response {
    let summary = match state.engine.get_project_summary(&slug).await {
        Ok(s) => s,
        Err(err) => {
            let shell = build_shell(
                &state,
                None,
                None,
                vec![Breadcrumb::current("Error")],
                "Error",
            )
            .await;
            return (err.status_code(), render_error_page(&shell, &err)).into_response();
        }
    };

    let breadcrumbs = vec![
        Breadcrumb::link(&summary.name, format!("/projects/{slug}")),
        Breadcrumb::current("Settings"),
    ];
    let shell = build_shell_with_assets(
        &state,
        Some(&slug),
        None,
        breadcrumbs,
        &format!("Settings — {}", summary.name),
        vec!["/static/pages/settings.css"],
        vec![],
    )
    .await;

    if summary.health == ProjectHealth::Error {
        return render_project_error(&shell, &summary).into_response();
    }

    let config = match state.engine.get_project_config(&slug).await {
        Ok(c) => c,
        Err(err) => return (err.status_code(), render_error_page(&shell, &err)).into_response(),
    };

    let config_path = format!("{}/config.yaml", project_display_path(&state, &slug));
    render_project_settings(&shell, &summary, &config, &config_path).into_response()
}

#[derive(Deserialize)]
pub struct NewDocQuery {
    pub subproject: Option<String>,
}

pub async fn new_document_page(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(query): Query<NewDocQuery>,
) -> Response {
    let summary = match state.engine.get_project_summary(&slug).await {
        Ok(s) => s,
        Err(err) => {
            let shell = build_shell(
                &state,
                None,
                None,
                vec![Breadcrumb::current("Error")],
                "Error",
            )
            .await;
            return (err.status_code(), render_error_page(&shell, &err)).into_response();
        }
    };

    let breadcrumbs = vec![
        Breadcrumb::link(&summary.name, format!("/projects/{slug}")),
        Breadcrumb::current("New Document"),
    ];
    let shell = build_shell_with_assets(
        &state,
        Some(&slug),
        None,
        breadcrumbs,
        &format!("New Document — {}", summary.name),
        vec!["/static/pages/editor.css"],
        vec!["/static/pages/editor.js", "/static/pages/new-document.js"],
    )
    .await;

    if summary.health == ProjectHealth::Error {
        return render_project_error(&shell, &summary).into_response();
    }

    render_new_document(&shell, &summary, query.subproject.as_deref()).into_response()
}

pub async fn document_view(
    State(state): State<AppState>,
    Path((slug, id)): Path<(String, String)>,
) -> Response {
    let summary = match state.engine.get_project_summary(&slug).await {
        Ok(s) => s,
        Err(err) => {
            let shell = build_shell(
                &state,
                None,
                None,
                vec![Breadcrumb::current("Error")],
                "Error",
            )
            .await;
            return (err.status_code(), render_error_page(&shell, &err)).into_response();
        }
    };

    if summary.health == ProjectHealth::Error {
        let shell = build_shell(
            &state,
            Some(&slug),
            None,
            vec![Breadcrumb::current(&summary.name)],
            &summary.name,
        )
        .await;
        return render_project_error(&shell, &summary).into_response();
    }

    let doc = match state.engine.read_document(&slug, &id).await {
        Ok(d) => d,
        Err(err) => {
            let shell = build_shell(
                &state,
                Some(&slug),
                None,
                vec![
                    Breadcrumb::link(&summary.name, format!("/projects/{slug}")),
                    Breadcrumb::current("Document Not Found"),
                ],
                "Document Not Found",
            )
            .await;
            return (err.status_code(), render_error_page(&shell, &err)).into_response();
        }
    };

    let mut breadcrumbs = vec![Breadcrumb::link(&summary.name, format!("/projects/{slug}"))];
    if let Some(sp) = &doc.subproject_id {
        for part in sp.split('/') {
            breadcrumbs.push(Breadcrumb::current(part));
        }
    }
    let file_name = doc.rel_path.rsplit('/').next().unwrap_or(&doc.rel_path);
    breadcrumbs.push(Breadcrumb::current(file_name));

    let shell = build_shell_with_assets(
        &state,
        Some(&slug),
        Some(&doc.id),
        breadcrumbs,
        &format!("{} — {}", doc.title, summary.name),
        vec!["/static/pages/document.css"],
        vec![],
    )
    .await;

    let rendered = render_html(&doc.content);
    render_document_view(&shell, &summary, &doc, &rendered).into_response()
}

pub async fn document_edit(
    State(state): State<AppState>,
    Path((slug, id)): Path<(String, String)>,
) -> Response {
    let summary = match state.engine.get_project_summary(&slug).await {
        Ok(s) => s,
        Err(err) => {
            let shell = build_shell(
                &state,
                None,
                None,
                vec![Breadcrumb::current("Error")],
                "Error",
            )
            .await;
            return (err.status_code(), render_error_page(&shell, &err)).into_response();
        }
    };

    if summary.health == ProjectHealth::Error {
        let shell = build_shell(
            &state,
            Some(&slug),
            None,
            vec![Breadcrumb::current(&summary.name)],
            &summary.name,
        )
        .await;
        return render_project_error(&shell, &summary).into_response();
    }

    let doc = match state.engine.read_document(&slug, &id).await {
        Ok(d) => d,
        Err(err) => {
            let shell = build_shell(
                &state,
                Some(&slug),
                None,
                vec![
                    Breadcrumb::link(&summary.name, format!("/projects/{slug}")),
                    Breadcrumb::current("Document Not Found"),
                ],
                "Document Not Found",
            )
            .await;
            return (err.status_code(), render_error_page(&shell, &err)).into_response();
        }
    };

    let file_name = doc.rel_path.rsplit('/').next().unwrap_or(&doc.rel_path);
    let breadcrumbs = vec![
        Breadcrumb::link(&summary.name, format!("/projects/{slug}")),
        Breadcrumb::link(file_name, format!("/projects/{slug}/doc/{}", doc.id)),
        Breadcrumb::current("Edit"),
    ];

    let shell = build_shell_with_assets(
        &state,
        Some(&slug),
        Some(&doc.id),
        breadcrumbs,
        &format!("Edit {} — {}", doc.title, summary.name),
        vec!["/static/pages/editor.css"],
        vec!["/static/pages/editor.js"],
    )
    .await;

    let rendered = render_html(&doc.content);
    render_document_edit(&shell, &summary, &doc, &rendered).into_response()
}
