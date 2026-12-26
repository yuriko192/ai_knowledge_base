use std::collections::BTreeMap;

use axum::{
    extract::{Path, Query, State},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;

use crate::{
    discovery::ProjectHealth,
    server::{
        links::render_document_html,
        server::AppState,
        views::{
            dashboard::render_dashboard,
            document::{render_document_edit, render_document_view, render_new_document},
            error::render_error_page,
            layout::{Breadcrumb, ShellContext},
            project::{
                render_project_error, render_project_overview, render_project_settings,
                render_subproject_overview,
            },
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
    build_shell_with_assets(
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
    let mut project_docs = BTreeMap::new();
    for p in &projects {
        if p.health != ProjectHealth::Error {
            let docs = state
                .engine
                .list_documents(&p.slug, None, true)
                .await
                .unwrap_or_default();
            project_docs.insert(p.id.clone(), docs);
        }
    }
    let active_project_id = active_project
        .and_then(|slug| projects.iter().find(|p| p.slug == slug))
        .map(|p| p.id.clone());
    let confluence_profiles = state.engine.confluence_profile_names().await;

    ShellContext {
        page_title: page_title.to_string(),
        page_styles,
        page_scripts,
        breadcrumbs,
        projects,
        active_project: active_project_id,
        active_subproject_id: None,
        active_doc_id: active_doc_id.map(ToString::to_string),
        project_docs,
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

pub async fn project_overview(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
) -> Response {
    let (resolved_id, slug) = match state.engine.resolve_project_ref(&project_id).await {
        Ok(pair) => pair,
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
    if project_id != resolved_id {
        return Redirect::temporary(&format!("/projects/{resolved_id}")).into_response();
    }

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
        vec![],
    )
    .await;

    if summary.health == ProjectHealth::Error {
        return render_project_error(&shell, &summary).into_response();
    }

    let project_path = project_display_path(&state, &slug);

    let docs = state
        .engine
        .list_documents(&slug, None, false)
        .await
        .unwrap_or_default();
    render_project_overview(&shell, &summary, &docs, &project_path).into_response()
}

pub async fn subproject_overview(
    State(state): State<AppState>,
    Path((project_id, subproject_path)): Path<(String, String)>,
) -> Response {
    let subproject_path = subproject_path.trim_matches('/').to_string();
    let (resolved_id, slug) = match state.engine.resolve_project_ref(&project_id).await {
        Ok(pair) => pair,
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
    if project_id != resolved_id {
        return Redirect::temporary(&format!(
            "/projects/{resolved_id}/subprojects/{subproject_path}"
        ))
        .into_response();
    }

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

    let Some(subproject) = summary.subprojects.iter().find(|s| s.id == subproject_path) else {
        let err = crate::error::EngineError::SubprojectNotFound(subproject_path);
        let shell = build_shell(
            &state,
            Some(&slug),
            None,
            vec![
                Breadcrumb::link(&summary.name, format!("/projects/{}", summary.id)),
                Breadcrumb::current("Not Found"),
            ],
            "Subproject Not Found",
        )
        .await;
        return (err.status_code(), render_error_page(&shell, &err)).into_response();
    };

    let mut breadcrumbs = vec![Breadcrumb::link(
        &summary.name,
        format!("/projects/{}", summary.id),
    )];
    let parts: Vec<&str> = subproject.id.split('/').collect();
    for (idx, part) in parts.iter().enumerate() {
        if idx + 1 < parts.len() {
            let anc_id = parts[..=idx].join("/");
            breadcrumbs.push(Breadcrumb::link(
                *part,
                format!("/projects/{}/subprojects/{anc_id}", summary.id),
            ));
        } else {
            breadcrumbs.push(Breadcrumb::current(&subproject.name));
        }
    }

    let mut shell = build_shell_with_assets(
        &state,
        Some(&slug),
        None,
        breadcrumbs,
        &format!("{} — {}", subproject.name, summary.name),
        vec!["/static/pages/project.css"],
        vec![],
    )
    .await;
    shell.active_subproject_id = Some(subproject.id.clone());

    let display_path = format!(
        "{}/{}",
        project_display_path(&state, &slug),
        subproject.relative_path
    );
    let docs = state
        .engine
        .list_documents(&slug, Some(&subproject.id), false)
        .await
        .unwrap_or_default();

    render_subproject_overview(&shell, &summary, subproject, &docs, &display_path).into_response()
}

pub async fn project_settings(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
) -> Response {
    let (resolved_id, slug) = match state.engine.resolve_project_ref(&project_id).await {
        Ok(pair) => pair,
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
    if project_id != resolved_id {
        return Redirect::temporary(&format!("/projects/{resolved_id}/settings")).into_response();
    }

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
        Breadcrumb::link(&summary.name, format!("/projects/{}", summary.id)),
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
    Path(project_id): Path<String>,
    Query(query): Query<NewDocQuery>,
) -> Response {
    let (resolved_id, slug) = match state.engine.resolve_project_ref(&project_id).await {
        Ok(pair) => pair,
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
    if project_id != resolved_id {
        let target = match &query.subproject {
            Some(sp) => format!("/projects/{resolved_id}/new?subproject={sp}"),
            None => format!("/projects/{resolved_id}/new"),
        };
        return Redirect::temporary(&target).into_response();
    }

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
        Breadcrumb::link(&summary.name, format!("/projects/{}", summary.id)),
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
    Path((project_id, id)): Path<(String, String)>,
) -> Response {
    let (resolved_id, slug) = match state.engine.resolve_project_ref(&project_id).await {
        Ok(pair) => pair,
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
    if project_id != resolved_id {
        return Redirect::temporary(&format!("/projects/{resolved_id}/doc/{id}")).into_response();
    }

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
                    Breadcrumb::link(&summary.name, format!("/projects/{}", summary.id)),
                    Breadcrumb::current("Document Not Found"),
                ],
                "Document Not Found",
            )
            .await;
            return (err.status_code(), render_error_page(&shell, &err)).into_response();
        }
    };

    let mut breadcrumbs = vec![Breadcrumb::link(
        &summary.name,
        format!("/projects/{}", summary.id),
    )];
    if let Some(sp) = &doc.subproject_id {
        let parts: Vec<&str> = sp.split('/').collect();
        for (idx, part) in parts.iter().enumerate() {
            let sp_id = parts[..=idx].join("/");
            breadcrumbs.push(Breadcrumb::link(
                *part,
                format!("/projects/{}/subprojects/{sp_id}", summary.id),
            ));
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
        vec!["/static/pages/document.js"],
    )
    .await;

    let rendered = render_document_html(&state.engine, &summary, &doc.rel_path, &doc.content).await;
    render_document_view(&shell, &summary, &doc, &rendered).into_response()
}

pub async fn document_edit(
    State(state): State<AppState>,
    Path((project_id, id)): Path<(String, String)>,
) -> Response {
    let (resolved_id, slug) = match state.engine.resolve_project_ref(&project_id).await {
        Ok(pair) => pair,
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
    if project_id != resolved_id {
        return Redirect::temporary(&format!("/projects/{resolved_id}/doc/{id}/edit"))
            .into_response();
    }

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
                    Breadcrumb::link(&summary.name, format!("/projects/{}", summary.id)),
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
        Breadcrumb::link(&summary.name, format!("/projects/{}", summary.id)),
        Breadcrumb::link(
            file_name,
            format!("/projects/{}/doc/{}", summary.id, doc.id),
        ),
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

    let rendered = render_document_html(&state.engine, &summary, &doc.rel_path, &doc.content).await;
    render_document_edit(&shell, &summary, &doc, &rendered).into_response()
}
