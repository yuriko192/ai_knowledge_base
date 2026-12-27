//! The editor, document history, project history and commit pages.

use std::collections::{BTreeMap, BTreeSet};

use axum::{
    extract::{Path, Query, State},
    response::{IntoResponse, Response},
};
use maud::Markup;
use serde::Deserialize;

use crate::{
    discovery::{DiscoveredProjectSummary, ProjectHealth},
    engine::DraftView,
    error::{EngineError, Result},
    history::{CommitChange, CommitFilter, diff},
    server::{
        draft_api::folder_of,
        links::render_document_html,
        pages::{
            build_webpage, build_webpage_with_assets, document_error_page, project_breadcrumbs,
        },
        server::AppState,
        views::{
            document::render_editor,
            error::render_error_page,
            history::{
                ProjectHistoryFilter, render_commit, render_history, render_project_history,
                render_revert, render_version,
            },
            layout::{Breadcrumb, WebpageContext},
            project::render_project_error,
        },
    },
};

const PAGE_SIZE: usize = 50;
/// Files of a commit that are compared right away.
const OPEN_DIFFS: usize = 50;

struct Project {
    slug: String,
    summary: DiscoveredProjectSummary,
}

async fn error_page(state: &AppState, slug: Option<&str>, err: &EngineError) -> Response {
    let webpage = build_webpage(
        state,
        slug,
        None,
        vec![Breadcrumb::current("Error")],
        "Error",
    )
    .await;
    (err.status_code(), render_error_page(&webpage, err)).into_response()
}

/// The project of a page, or the page to show instead.
async fn project(state: &AppState, project_id: &str) -> std::result::Result<Project, Response> {
    let slug = match state.engine.resolve_project_slug(project_id).await {
        Ok(slug) => slug,
        Err(err) => return Err(error_page(state, None, &err).await),
    };
    let summary = match state.engine.get_project_summary(&slug).await {
        Ok(summary) => summary,
        Err(err) => return Err(error_page(state, None, &err).await),
    };
    if summary.health == ProjectHealth::Error {
        let webpage = build_webpage(
            state,
            Some(&slug),
            None,
            vec![Breadcrumb::current(&summary.name)],
            &summary.name,
        )
        .await;
        return Err(render_project_error(&webpage, &summary).into_response());
    }
    Ok(Project { slug, summary })
}

async fn page(
    state: &AppState,
    project: &Project,
    doc_id: Option<&str>,
    breadcrumbs: Vec<Breadcrumb>,
    title: &str,
    editor: bool,
) -> WebpageContext {
    let (styles, scripts) = if editor {
        (
            vec!["/static/pages/editor.css", "/static/pages/history.css"],
            vec!["/static/pages/editor.js"],
        )
    } else {
        (
            vec!["/static/pages/document.css", "/static/pages/history.css"],
            vec![],
        )
    };
    build_webpage_with_assets(
        state,
        Some(&project.slug),
        doc_id,
        breadcrumbs,
        &format!("{title} — {}", project.summary.name),
        styles,
        scripts,
    )
    .await
}

async fn respond(state: &AppState, project: &Project, result: Result<Markup>) -> Response {
    match result {
        Ok(markup) => markup.into_response(),
        Err(err) => error_page(state, Some(&project.slug), &err).await,
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

async fn editor(state: &AppState, project: &Project, view: DraftView) -> Markup {
    let project_id = &project.summary.id;
    let draft = &view.draft;
    let name = file_name(&draft.rel_path).to_string();
    let mut breadcrumbs = project_breadcrumbs(&project.summary, draft.subproject_id.as_deref());
    match &draft.document_id {
        Some(id) => {
            breadcrumbs.push(Breadcrumb::link(
                &name,
                format!("/projects/{project_id}/doc/{id}"),
            ));
            breadcrumbs.push(Breadcrumb::current("Edit"));
        }
        None => breadcrumbs.push(Breadcrumb::current("New Document")),
    }
    let webpage = page(
        state,
        project,
        Some(draft.document_id.as_deref().unwrap_or(&draft.draft_id)),
        breadcrumbs,
        &format!("Edit {name}"),
        true,
    )
    .await;
    let rendered = render_document_html(
        &state.engine,
        &project.summary,
        &draft.rel_path,
        &draft.content,
        None,
    )
    .await;
    render_editor(&webpage, &project.summary, draft, &rendered)
}

pub async fn document_edit(
    State(state): State<AppState>,
    Path((project_id, id)): Path<(String, String)>,
) -> Response {
    let project = match project(&state, &project_id).await {
        Ok(project) => project,
        Err(response) => return response,
    };
    match state.engine.open_draft(&project.slug, &id).await {
        Ok((view, _)) => editor(&state, &project, view).await.into_response(),
        Err(err) => document_error_page(&state, &project.slug, &project.summary, &id, &err).await,
    }
}

pub async fn draft_edit(
    State(state): State<AppState>,
    Path((project_id, draft_id)): Path<(String, String)>,
) -> Response {
    let project = match project(&state, &project_id).await {
        Ok(project) => project,
        Err(response) => return response,
    };
    match state.engine.get_draft(&project.slug, &draft_id).await {
        Ok(view) => editor(&state, &project, view).await.into_response(),
        Err(err) => error_page(&state, Some(&project.slug), &err).await,
    }
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    /// Shows the columns that pick the two versions.
    compare: Option<String>,
    from: Option<String>,
    to: Option<String>,
    cursor: Option<String>,
}

pub async fn document_history(
    State(state): State<AppState>,
    Path((project_id, id)): Path<(String, String)>,
    Query(query): Query<HistoryQuery>,
) -> Response {
    let project = match project(&state, &project_id).await {
        Ok(project) => project,
        Err(response) => return response,
    };
    let result = history_page(&state, &project, &id, query).await;
    respond(&state, &project, result).await
}

async fn history_page(
    state: &AppState,
    project: &Project,
    id: &str,
    query: HistoryQuery,
) -> Result<Markup> {
    let slug = &project.slug;
    let live = state.engine.read_document(slug, id).await.ok();
    let filter = CommitFilter {
        document_id: Some(id.to_string()),
        ..CommitFilter::default()
    };
    let commits = state
        .engine
        .list_commits(slug, filter, PAGE_SIZE, query.cursor.as_deref())
        .await?;
    if live.is_none() && commits.commits.is_empty() {
        return Err(EngineError::DocumentNotFound(id.to_string()));
    }
    let selected = query.from.as_deref().zip(query.to.as_deref());
    let selected = selected.filter(|(from, to)| !from.is_empty() && !to.is_empty());
    let comparison = match selected {
        Some((from, to)) => Some(compare(state, slug, id, from, to).await),
        None => None,
    };
    let webpage = page(
        state,
        project,
        live.as_ref().map(|d| d.id.as_str()),
        history_breadcrumbs(project, id, live.as_ref().map(|d| d.rel_path.as_str())),
        "History",
        false,
    )
    .await;
    let mut drafts = BTreeMap::new();
    let mut current = BTreeSet::new();
    for commit in &commits.commits {
        if let Some(doc) = &live {
            let version = state.engine.version_content(slug, id, &commit.hash).await;
            if version.is_ok_and(|(version, _)| version.blob_hash == doc.hash) {
                current.insert(commit.hash.clone());
            }
        }
        // A version that cannot be restored says so when the button is used.
        let lost = state.engine.restore_preview(slug, id, &commit.hash).await;
        drafts.insert(commit.hash.clone(), lost.unwrap_or_default());
    }
    Ok(render_history(
        &webpage,
        &project.summary,
        id,
        live.as_ref(),
        &drafts,
        &current,
        &commits,
        query.compare.is_some() || selected.is_some(),
        selected,
        comparison,
    ))
}

/// The differences between two versions, or why they cannot be compared.
async fn compare(
    state: &AppState,
    slug: &str,
    id: &str,
    from: &str,
    to: &str,
) -> std::result::Result<Vec<Vec<diff::Row>>, String> {
    let message = |err: EngineError| err.to_string();
    if from == to {
        return Err("\"From\" and \"To\" are the same version.".to_string());
    }
    if !state
        .engine
        .is_older(slug, from, to)
        .await
        .map_err(message)?
    {
        return Err("\"From\" must be older than \"To\".".to_string());
    }
    let (_, old) = state
        .engine
        .version_content(slug, id, from)
        .await
        .map_err(message)?;
    let (_, new) = state
        .engine
        .version_content(slug, id, to)
        .await
        .map_err(message)?;
    Ok(diff::side_by_side(&old, &new))
}

fn history_breadcrumbs(project: &Project, id: &str, rel_path: Option<&str>) -> Vec<Breadcrumb> {
    let project_id = &project.summary.id;
    let mut breadcrumbs = project_breadcrumbs(&project.summary, None);
    if let Some(path) = rel_path {
        breadcrumbs.push(Breadcrumb::link(
            file_name(path),
            format!("/projects/{project_id}/doc/{id}"),
        ));
    }
    breadcrumbs.push(Breadcrumb::current("History"));
    breadcrumbs
}

pub async fn document_version(
    State(state): State<AppState>,
    Path((project_id, id, commit)): Path<(String, String, String)>,
) -> Response {
    let project = match project(&state, &project_id).await {
        Ok(project) => project,
        Err(response) => return response,
    };
    let result = async {
        let (version, content) = state
            .engine
            .version_content(&project.slug, &id, &commit)
            .await?;
        let live = state.engine.read_document(&project.slug, &id).await.ok();
        let mut webpage = page(
            &state,
            &project,
            None,
            history_breadcrumbs(&project, &id, live.as_ref().map(|d| d.rel_path.as_str())),
            "Old Version",
            false,
        )
        .await;
        webpage.fixed_content = true;
        // Old versions are shown with their old images.
        let rendered = render_document_html(
            &state.engine,
            &project.summary,
            &version.path,
            &content,
            Some(&commit),
        )
        .await;
        let drafts = state
            .engine
            .restore_preview(&project.slug, &id, &commit)
            .await?;
        Ok(render_version(
            &webpage,
            &project.summary,
            &id,
            &commit,
            &version.path,
            live.as_ref(),
            &rendered,
            &drafts,
            live.as_ref().is_some_and(|d| d.hash == version.blob_hash),
        ))
    }
    .await;
    respond(&state, &project, result).await
}

#[derive(Deserialize)]
pub struct ProjectHistoryQuery {
    subproject: Option<String>,
    author: Option<String>,
    cursor: Option<String>,
}

pub async fn project_history(
    State(state): State<AppState>,
    Path(project_id): Path<String>,
    Query(query): Query<ProjectHistoryQuery>,
) -> Response {
    let project = match project(&state, &project_id).await {
        Ok(project) => project,
        Err(response) => return response,
    };
    let result = async {
        let slug = &project.slug;
        let filter = ProjectHistoryFilter {
            subproject: query.subproject.clone().unwrap_or_default(),
            author: query.author.clone().unwrap_or_default(),
        };
        let commits = state
            .engine
            .list_commits(
                slug,
                CommitFilter {
                    folder: folder_of(&state, slug, query.subproject.as_deref()).await,
                    author: query.author.clone(),
                    document_id: None,
                },
                PAGE_SIZE,
                query.cursor.as_deref(),
            )
            .await?;
        let mut entries = Vec::new();
        for commit in &commits.commits {
            let detail = state
                .engine
                .commit_detail(slug, &commit.hash, None, |_, _| false)
                .await?;
            entries.push(detail);
        }
        let lost = commits.next_cursor.is_none() && state.engine.has_lost_history(slug).await?;
        let subproject = query.subproject.as_deref().filter(|s| !s.is_empty());
        let mut breadcrumbs = project_breadcrumbs(&project.summary, subproject);
        breadcrumbs.push(Breadcrumb::current("History"));
        let webpage = page(&state, &project, None, breadcrumbs, "History", false).await;
        Ok(render_project_history(
            &webpage,
            &project.summary,
            &filter,
            &entries,
            commits.next_cursor.as_deref(),
            lost,
        ))
    }
    .await;
    respond(&state, &project, result).await
}

#[derive(Deserialize)]
pub struct CommitPageQuery {
    base: Option<String>,
    /// A file to compare that is not one of the first.
    open: Option<String>,
}

pub async fn commit(
    State(state): State<AppState>,
    Path((project_id, hash)): Path<(String, String)>,
    Query(query): Query<CommitPageQuery>,
) -> Response {
    let project = match project(&state, &project_id).await {
        Ok(project) => project,
        Err(response) => return response,
    };
    let result = async {
        let slug = &project.slug;
        let base = query.base.as_deref().filter(|b| !b.is_empty());
        let meta = state
            .engine
            .commit_detail(slug, &hash, None, |_, _| false)
            .await?;
        // The first import only lists the file names.
        let first = meta.commit.parents.is_empty() && base.is_none();
        let open = query.open.clone();
        let wanted = move |index: usize, change: &CommitChange| {
            open.as_deref() == Some(change.path.as_str()) || (!first && index < OPEN_DIFFS)
        };
        let detail = state
            .engine
            .commit_detail(slug, &hash, base, wanted)
            .await?;
        let mut breadcrumbs = project_breadcrumbs(&project.summary, None);
        breadcrumbs.push(Breadcrumb::link(
            "History",
            format!("/projects/{}/history", project.summary.id),
        ));
        breadcrumbs.push(Breadcrumb::current(hash.get(..8).unwrap_or(&hash)));
        let mut webpage = page(&state, &project, None, breadcrumbs, "Commit", false).await;
        webpage.fixed_content = true;
        // Restoring a file says which version of it the page was made with.
        let hashes = state
            .engine
            .list_documents(slug, None, true)
            .await?
            .into_iter()
            .map(|doc| (doc.id, doc.hash))
            .collect();
        let mut drafts = BTreeMap::new();
        for id in detail
            .changes
            .iter()
            .filter_map(|c| c.change.document_id.as_ref())
        {
            // As in the document history.
            let lost = state.engine.restore_preview(slug, id, &hash).await;
            drafts.insert(id.clone(), lost.unwrap_or_default());
        }
        Ok(render_commit(
            &webpage,
            &project.summary,
            &detail,
            base,
            query.open.as_deref(),
            &hashes,
            &drafts,
        ))
    }
    .await;
    respond(&state, &project, result).await
}

/// Shows what a revert would change, before it is done.
pub async fn revert_preview(
    State(state): State<AppState>,
    Path((project_id, hash)): Path<(String, String)>,
    Query(query): Query<CommitPageQuery>,
) -> Response {
    let project = match project(&state, &project_id).await {
        Ok(project) => project,
        Err(response) => return response,
    };
    let result = async {
        let slug = &project.slug;
        let meta = state
            .engine
            .commit_detail(slug, &hash, None, |_, _| false)
            .await?;
        let open = query.open.clone();
        let wanted = move |index: usize, change: &CommitChange| {
            open.as_deref() == Some(change.path.as_str()) || index < OPEN_DIFFS
        };
        let detail = state
            .engine
            .commit_detail(slug, &hash, Some(&meta.head), wanted)
            .await?;
        let preview = state
            .engine
            .revert_preview(slug, &hash)
            .await
            .map_err(|err| err.to_string());
        let project_id = &project.summary.id;
        let mut breadcrumbs = project_breadcrumbs(&project.summary, None);
        breadcrumbs.push(Breadcrumb::link(
            "History",
            format!("/projects/{project_id}/history"),
        ));
        breadcrumbs.push(Breadcrumb::link(
            hash.get(..8).unwrap_or(&hash),
            format!("/projects/{project_id}/commits/{hash}"),
        ));
        breadcrumbs.push(Breadcrumb::current("Revert"));
        let webpage = page(&state, &project, None, breadcrumbs, "Revert", false).await;
        Ok(render_revert(
            &webpage,
            &project.summary,
            &detail,
            query.open.as_deref(),
            &preview,
        ))
    }
    .await;
    respond(&state, &project, result).await
}
