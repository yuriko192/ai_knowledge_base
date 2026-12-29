use maud::{Markup, html};

use crate::{
    discovery::{DiscoveredProjectSummary, ProjectHealth},
    document::DocumentWithContent,
    draft::Draft,
    engine::{SyncState, SyncStatus},
    markdown::{RenderedMarkdown, TocEntry},
    server::views::{
        components::{inline_rename_name_heading, render_preview_fragment},
        confluence::{confluence_menu, mode_switch, status_badge, sync_notes},
        icons,
        layout::{WebpageContext, render_webpage, render_webpage_with_dialogs},
    },
};

/// What the page of a document shows about Confluence.
pub struct ConfluenceLink<'a> {
    pub sync: Option<&'a SyncState>,
    /// The titles of cards are loaded after the page is shown.
    pub has_cards: bool,
}

pub fn render_document_view(
    webpage: &WebpageContext,
    project: &DiscoveredProjectSummary,
    doc: &DocumentWithContent,
    rendered: &RenderedMarkdown,
    draft: Option<&Draft>,
    confluence: &ConfluenceLink,
) -> Markup {
    let project_id = &project.id;
    let doc_id = &doc.id;
    let rel_path = &doc.rel_path;
    let locked = draft.map(|_| "This document has a draft. Save or discard it first.");
    let delete_text = if draft.is_some() {
        format!(
            "Delete '{rel_path}'? It can be restored from the history page. Its draft is deleted too and cannot be restored."
        )
    } else {
        format!("Delete '{rel_path}'? It can be restored from the history page.")
    };
    let current_filename = doc.rel_path.rsplit('/').next().unwrap_or(&doc.rel_path);
    let current_subproject = doc.subproject_id.as_deref().unwrap_or("");
    let target_projects: Vec<&DiscoveredProjectSummary> = webpage
        .projects
        .iter()
        .filter(|p| p.health != ProjectHealth::Error)
        .collect();

    let content = html! {
        div class="page-header" {
            div {
                (inline_rename_name_heading(
                    &doc.title,
                    "changing title and filename from",
                    "Rename document",
                    &format!("/api/projects/{project_id}/documents/{doc_id}/rename"),
                    &[("expected_hash", doc.hash.as_str())],
                    locked,
                ))
                p class="page-subtitle" {
                    code class="mono" { (current_filename) }
                    @if let Some(sync) = confluence.sync { " " (status_badge(sync.status)) }
                }
                @if !doc.tags.is_empty() {
                    div class="tag-list" style="margin-top: 8px;" {
                        @for tag in &doc.tags {
                            span class="badge badge-neutral" { (tag) }
                        }
                    }
                }
            }
            div class="doc-header-side" {
                div class="page-actions" {
                    a href=(format!("/projects/{project_id}/doc/{doc_id}/edit")) class="btn btn-primary" { "Edit" }
                    a href=(format!("/projects/{project_id}/doc/{doc_id}/history")) class="btn" { "History" }
                    (confluence_menu(project_id, doc_id, &doc.hash, confluence.sync))
                    button
                        type="button"
                        class="btn"
                        data-open-move-modal
                        aria-haspopup="dialog"
                        aria-controls="move-doc-modal"
                        disabled[locked.is_some()]
                        title=[locked]
                    {
                        "Move"
                    }
                    button
                        type="button"
                        class="btn btn-danger"
                        hx-delete=(format!("/api/projects/{project_id}/documents/{doc_id}?expected_hash={}", doc.hash))
                        hx-confirm=(delete_text)
                        hx-swap="none"
                    {
                        "Delete"
                    }
                }
                div class="doc-updated-meta" {
                    "Updated "
                    time
                        data-relative-time
                        datetime=(doc.updated_at)
                        title=(doc.updated_at)
                    {
                        (doc.updated_at)
                    }
                }
            }
        }

        @if confluence.sync.is_some_and(|sync| sync.status != SyncStatus::NeedsBaseline) {
            div class="source-bar" {
                (mode_switch(project_id, doc_id, false))
            }
        }

        @if let Some(sync) = confluence.sync { (sync_notes(project_id, doc_id, &doc.hash, sync)) }
        @if confluence.has_cards {
            div
                hidden
                hx-post=(format!("/api/projects/{project_id}/documents/{doc_id}/confluence/cards"))
                hx-trigger="load"
                hx-swap="none"
            {}
        }
        @if let Some(draft) = draft {
            div class="draft-banner" {
                span {
                    strong { "Draft available" }
                    ", last change "
                    time data-relative-time datetime=(draft.updated_at) { (draft.updated_at) }
                    @if draft.updated_by_type == "agent" {
                        " by " (draft.updated_by_name)
                    }
                }
            }
        }

        article class="doc-surface" {
            div class="page-resizer is-left" data-page-resizer="left" aria-hidden="true" {}
            div
                class="page-resizer is-right"
                data-page-resizer="right"
                role="separator"
                aria-orientation="vertical"
                aria-label="Page width"
                tabindex="0"
                title="Drag to change the page width. Double-click to reset."
            {}
            (render_preview_fragment(rendered))
        }
    };

    let dialogs = html! {
        div
            id="move-doc-modal"
            class="modal-backdrop"
            data-move-modal
            role="dialog"
            aria-modal="true"
            aria-labelledby="move-doc-modal-title"
            hidden
        {
            div class="modal-dialog move-doc-dialog" {
                div class="modal-header" {
                    div class="modal-header-title" {
                        h2 id="move-doc-modal-title" { "Move File" }
                        code class="mono modal-subtitle" { (current_filename) }
                    }
                    button
                        type="button"
                        class="modal-close-btn"
                        data-close-move-modal
                        aria-label="Close"
                    {
                        (icons::close())
                    }
                }

                form
                    class="move-doc-form"
                    data-doc-move-form
                    data-current-project-id=(project.id)
                    data-current-subproject=(current_subproject)
                    data-current-filename=(current_filename)
                    hx-post=(format!("/api/projects/{project_id}/documents/{doc_id}/move"))
                    hx-swap="none"
                {
                    input type="hidden" name="subproject_id" value=(current_subproject) data-move-subproject-input;
                    input type="hidden" name="filename" value=(current_filename);
                    input type="hidden" name="expected_hash" value=(doc.hash);

                    div class="modal-body" {
                        div class="form-error" data-form-error hidden {}

                        div class="form-field" {
                            label for="move-doc-project" { "Project" }
                            select id="move-doc-project" name="target_project_id" {
                                @for p in &target_projects {
                                    @let subs_json = serde_json::to_string(
                                        &p.subprojects
                                            .iter()
                                            .map(|s| serde_json::json!({
                                                "id": s.id,
                                                "parent_id": s.parent_id,
                                                "name": s.name,
                                                "relative_path": s.relative_path,
                                            }))
                                            .collect::<Vec<_>>()
                                    ).unwrap_or_else(|_| "[]".to_string());
                                    option
                                        value=(p.id)
                                        selected[p.id == project.id]
                                        data-slug=(p.slug)
                                        data-name=(p.name)
                                        data-subprojects=(subs_json)
                                    {
                                        (p.name)
                                    }
                                }
                            }
                        }

                        div class="folder-picker" {
                            div class="folder-picker-breadcrumbs" data-folder-breadcrumbs {}
                            div
                                class="folder-picker-list"
                                role="listbox"
                                aria-label="Directories"
                                data-folder-list
                            {}
                        }

                        div class="move-doc-meta" {
                            span class="move-doc-preview" {
                                "Destination: "
                                code class="mono" data-move-preview {
                                    (project.slug) "/" (doc.rel_path)
                                }
                            }
                            small class="move-doc-note" data-move-note {
                                "Preserves document ID when moving within this project."
                            }
                        }
                    }

                    div class="modal-footer" {
                        button type="button" class="btn" data-close-move-modal { "Cancel" }
                        button type="submit" class="btn btn-primary" data-move-submit disabled { "Move File" }
                    }
                }
            }
        }
    };

    render_webpage_with_dialogs(webpage, content, render_toc(&rendered.toc), dialogs)
}

fn render_toc(toc: &[TocEntry]) -> Markup {
    let top_level = toc.iter().map(|entry| entry.level).min().unwrap_or(1);
    html! {
        aside id="toc-sidebar" class="toc-sidebar" aria-labelledby="toc-title" {
            div class="toc-inner" {
                h2 id="toc-title" class="toc-title" { "Table of Contents" }
                @if toc.is_empty() {
                    p class="toc-empty" { "No headings in this document." }
                } @else {
                    nav aria-labelledby="toc-title" {
                        ul class="toc-list" {
                            @for entry in toc {
                                li style=(format!("--toc-depth: {}", entry.level - top_level)) {
                                    a href=(format!("#{}", entry.id)) { (entry.title) }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn editor_toolbar() -> Markup {
    html! {
        div class="editor-toolbar" {
            div class="editor-view-options" {
                div class="segmented-control" role="group" aria-label="Editor view mode" {
                    button type="button" data-set-editor-mode="code" aria-pressed="false" { "Code Only" }
                    button type="button" data-set-editor-mode="split" class="is-active" aria-pressed="true" { "Side by Side" }
                    button type="button" data-set-editor-mode="preview" aria-pressed="false" { "Preview" }
                }
                button type="button" class="editor-sync-toggle" role="switch" data-editor-sync-scroll aria-checked="true" {
                    span class="switch-track" aria-hidden="true" {}
                    "Sync Scroll"
                }
            }
            div class="page-actions" {
                button type="button" class="btn btn-danger" data-editor-discard { "Discard Draft" }
                button type="button" class="btn btn-primary" data-editor-save { "Save to Live" }
            }
        }
    }
}

/// Asks for the summary of a save.
fn save_dialog() -> Markup {
    html! {
        dialog class="modal-dialog save-dialog" data-editor-save-dialog aria-labelledby="save-dialog-title" {
            form method="dialog" {
                div class="modal-header" {
                    div class="modal-header-title" {
                        h2 id="save-dialog-title" { "Save to Live" }
                    }
                }
                div class="modal-body" {
                    div class="form-field" {
                        label for="save-summary" { "Summary (optional)" }
                        input id="save-summary" type="text" data-editor-summary autofocus;
                    }
                }
                div class="modal-footer" {
                    // Enter submits with the first button, which therefore is OK.
                    button type="submit" class="btn btn-primary" value="ok" { "OK" }
                    button type="submit" class="btn" value="" { "Cancel" }
                }
            }
        }
    }
}

pub fn render_editor(
    webpage: &WebpageContext,
    project: &DiscoveredProjectSummary,
    draft: &Draft,
    rendered: &RenderedMarkdown,
) -> Markup {
    let project_id = &project.id;
    let close_url = match &draft.document_id {
        Some(id) => format!("/projects/{project_id}/doc/{id}"),
        None => format!("/projects/{project_id}"),
    };
    let (folder, file_name) = match draft.rel_path.rsplit_once('/') {
        Some((folder, name)) => (Some(folder), name),
        None => (None, draft.rel_path.as_str()),
    };
    let known_folder =
        folder.is_none_or(|f| project.subprojects.iter().any(|s| s.relative_path == f));
    let content = html! {
        div class="page-header" {
            div {
                h1 class="editor-title" {
                    a href=(close_url) class="back-link" aria-label="Back" title="Back" { (icons::arrow_left()) }
                    @if draft.document_id.is_some() { "Edit: " (file_name) } @else { "New Document" }
                }
                p class="page-subtitle" {
                    code class="mono" { (draft.rel_path) }
                    span class="badge badge-neutral" { "Draft" }
                    span class="editor-status" data-editor-status role="status" { "Loading..." }
                }
            }
        }

        div
            class="editor-workspace form-stack"
            data-editor-workspace
            data-editor-mode="split"
            data-project-id=(project_id)
            data-draft-id=(draft.draft_id)
            data-document-id=(draft.document_id.as_deref().unwrap_or_default())
        {
            div class="form-error" data-form-error hidden {}
            div class="draft-note" data-editor-notice hidden {}
            @if draft.document_id.is_none() {
                div class="card form-row" {
                    div class="form-field" {
                        label for="draft-location" { "Location" }
                        select id="draft-location" data-editor-location {
                            // A folder that does not exist yet has no ID, and stays as it is.
                            @if !known_folder {
                                option value="__keep__" selected { (folder.unwrap_or_default()) }
                            }
                            option value="" selected[folder.is_none()] { (project.slug) " (root)" }
                            @for sub in &project.subprojects {
                                option value=(sub.id) selected[folder == Some(sub.relative_path.as_str())] {
                                    (sub.relative_path)
                                }
                            }
                        }
                    }
                    div class="form-field" {
                        label for="draft-filename" { "Filename" }
                        input id="draft-filename" type="text" data-editor-filename value=(file_name) required;
                    }
                }
            }
            (editor_toolbar())
            div class="editor-diff card" data-editor-diff hidden {}
            div class="editor-panes" {
                div class="editor-input-pane" {
                    div class="pane-label" { "Markdown" }
                    div class="editor-host" data-editor-host {}
                }
                div class="editor-preview-pane" {
                    div class="pane-label" { "Preview" }
                    div class="editor-preview-content" data-editor-preview {
                        (render_preview_fragment(rendered))
                    }
                }
            }
            (save_dialog())
        }
    };

    render_webpage(webpage, content)
}

pub fn render_new_document(
    webpage: &WebpageContext,
    project: &DiscoveredProjectSummary,
    preselected_subproject: Option<&str>,
) -> Markup {
    let project_id = &project.id;
    let cancel_url = format!("/projects/{project_id}");
    let content = html! {
        div class="page-header" {
            div {
                h1 { "New Document" }
                p class="page-subtitle" { "Starts a draft. The file is written when you save it to live." }
            }
        }

        form
            class="card form-stack"
            hx-post=(format!("/api/projects/{project_id}/drafts"))
            hx-swap="none"
        {
            div class="form-error" data-form-error hidden {}
            div class="form-row" {
                div class="form-field" {
                    label for="new-doc-subproject" { "Location" }
                    select id="new-doc-subproject" name="subproject_id" {
                        option value="" selected[preselected_subproject.is_none()] { (project.slug) " (root)" }
                        @for sub in &project.subprojects {
                            option
                                value=(sub.id)
                                selected[preselected_subproject == Some(sub.id.as_str())]
                            {
                                (sub.relative_path)
                            }
                        }
                    }
                }
                div class="form-field" {
                    label for="new-doc-filename" { "Filename" }
                    input
                        id="new-doc-filename"
                        name="filename"
                        type="text"
                        placeholder="architecture.md"
                        required;
                    small { "The .md extension is appended automatically if omitted." }
                }
            }
            div class="form-actions" {
                button type="submit" class="btn btn-primary" { "Start Writing" }
                a href=(cancel_url) class="btn" { "Cancel" }
            }
        }
    };

    render_webpage(webpage, content)
}
