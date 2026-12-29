use std::collections::BTreeSet;

use maud::{Markup, PreEscaped, html};

use crate::{
    discovery::{DiscoveredProjectSummary, HealthIssue, IssueSeverity, RecoveryAction},
    document::DocumentRecord,
    draft::DraftSummary,
    markdown::{RenderWarning, RenderedMarkdown},
    ordering::{ProjectEntry, ordered_children},
    server::views::{confluence::drift_mark, icons},
};

fn recovery_button(slug: &str, project_id: &str, action: &RecoveryAction) -> Markup {
    let (label, confirm) = match action {
        RecoveryAction::InitProjectConfig => ("Create config.yaml", None),
        RecoveryAction::RebuildProjectDb => (
            "Rebuild database",
            Some(format!(
                "Rebuild the database of '{slug}'? The old file is kept as knowledge.corrupt-<time>.db. Documents are not changed. History, drafts and IDs that can still be read are kept, everything else in the database is lost."
            )),
        ),
        RecoveryAction::RestoreSubproject { .. } => ("Create folder", None),
        RecoveryAction::RemoveSubproject { relative_path } => (
            "Remove from config",
            Some(format!(
                "Remove '{relative_path}' from config.yaml? No files are deleted."
            )),
        ),
    };
    html! {
        button
            type="button"
            class="btn btn-sm"
            hx-post=(format!("/api/projects/{project_id}/recover"))
            hx-vals=(serde_json::to_string(action).unwrap_or_default())
            hx-confirm=[confirm]
            hx-swap="none"
            hx-disabled-elt="this"
        {
            (label)
        }
    }
}

/// One issue with its repair buttons. The health banner names the project, its own page does not.
pub fn health_issue(
    project: &DiscoveredProjectSummary,
    issue: &HealthIssue,
    show_slug: bool,
) -> Markup {
    html! {
        li class="health-issue" {
            div class="health-issue-top" {
                @match issue.severity {
                    IssueSeverity::Error => span class="badge badge-error" { "Error" },
                    IssueSeverity::Warning => span class="badge badge-warning" { "Warning" },
                }
                @if show_slug {
                    strong { (project.slug) }
                }
                span class="badge badge-neutral mono" { (issue.code.as_str()) }
                code class="health-issue-path" { (issue.target_path) }
            }
            div { (issue.message) }
            @if let Some(hint) = &issue.hint {
                div class="health-issue-hint" { (hint) }
            }
            @if !issue.actions.is_empty() {
                div class="health-issue-actions" {
                    @for action in &issue.actions {
                        (recovery_button(&project.slug, &project.id, action))
                    }
                }
            }
        }
    }
}

pub fn health_banner(issues: &[(&DiscoveredProjectSummary, &HealthIssue)]) -> Markup {
    let has_errors = issues
        .iter()
        .any(|(_, issue)| issue.severity == IssueSeverity::Error);
    html! {
        section class=(if has_errors { "health-banner has-errors" } else { "health-banner" }) aria-label="Project Health Diagnostics" {
            div class="health-banner-header" {
                span {
                    @if has_errors {
                        "Project Health Issues Detected (affected projects are isolated until fixed)"
                    } @else {
                        "Project Health Warnings"
                    }
                }
                button
                    type="button"
                    class="btn btn-sm"
                    hx-post="/api/system/projects/refresh"
                    hx-swap="none"
                {
                    "Rescan"
                }
            }
            ul class="health-issue-list" {
                @for (project, issue) in issues {
                    (health_issue(project, issue, true))
                }
            }
        }
    }
}

/// Deletes a project or subproject. The count of what goes with it is left out if it is unknown.
pub fn delete_folder_button(
    label: &str,
    url: &str,
    what: &str,
    contents: Option<(usize, usize)>,
    drafts: usize,
) -> Markup {
    let contents = contents.map_or_else(String::new, |(documents, subprojects)| {
        let nested = if what.starts_with("subproject") {
            "nested subprojects"
        } else {
            "subprojects"
        };
        format!(" with {documents} documents and {subprojects} {nested}")
    });
    let drafts = match drafts {
        0 => String::new(),
        n if what.starts_with("subproject") => {
            format!(" {n} drafts are deleted too.")
        }
        n => format!(" It has {n} drafts."),
    };
    html! {
        button
            type="button"
            class="btn btn-danger"
            hx-delete=(url)
            hx-confirm=(format!("Delete the {what}{contents}? The folder is kept in .trash in the data directory for 30 days and then permanently deleted.{drafts}"))
            hx-swap="none"
            hx-disabled-elt="this"
        {
            (label)
        }
    }
}

pub fn render_script_warnings(warnings: &[RenderWarning]) -> Markup {
    html! {
        @if !warnings.is_empty() {
            div class="script-warning-banner" role="alert" {
                strong { "Script / Unsafe Markup Detected" }
                @for warning in warnings {
                    span { (warning.message) }
                }
            }
        }
    }
}

pub fn render_preview_fragment(rendered: &RenderedMarkdown) -> Markup {
    html! {
        (render_script_warnings(&rendered.warnings))
        div class="gfm-body" {
            (PreEscaped(&rendered.html))
        }
    }
}

/// The drafts of new documents directly inside `parent`. A draft whose folder does not exist yet
/// belongs to the nearest folder that does, so it is never hidden.
pub fn new_drafts_in<'a>(
    project: &DiscoveredProjectSummary,
    drafts: &'a [DraftSummary],
    parent: Option<&str>,
) -> Vec<&'a DraftSummary> {
    drafts
        .iter()
        .filter(|d| d.document_id.is_none())
        .filter(|d| {
            let folder = project
                .subprojects
                .iter()
                .filter(|s| {
                    d.rel_path
                        .strip_prefix(&s.relative_path)
                        .is_some_and(|rest| rest.starts_with('/'))
                })
                .max_by_key(|s| s.relative_path.len());
            folder.map(|s| s.id.as_str()) == parent
        })
        .collect()
}

pub fn move_kind(entry: ProjectEntry<'_>) -> &'static str {
    match entry {
        ProjectEntry::Document(_) => "document",
        ProjectEntry::Subproject(_) => "subproject",
    }
}

pub fn move_id(entry: ProjectEntry<'_>) -> &str {
    match entry {
        ProjectEntry::Document(doc) => &doc.id,
        ProjectEntry::Subproject(sub) => &sub.id,
    }
}

pub fn move_hash(entry: ProjectEntry<'_>) -> Option<&str> {
    match entry {
        ProjectEntry::Document(doc) => Some(&doc.hash),
        ProjectEntry::Subproject(_) => None,
    }
}

/// Renders the entries directly inside `parent` (`None` for the project root), recursing into
/// subprojects.
pub fn sidebar_entry_tree(
    project: &DiscoveredProjectSummary,
    docs: &[DocumentRecord],
    drafts: &[DraftSummary],
    drifted: &BTreeSet<String>,
    parent: Option<&str>,
    active_subproject_id: Option<&str>,
    active_doc_id: Option<&str>,
) -> Markup {
    let project_id = &project.id;
    html! {
        ul
            class=(if parent.is_none() { "tree-list tree-root-list" } else { "tree-list" })
            data-order-list
            data-order-project=(project_id)
            data-order-parent=(parent.unwrap_or_default())
        {
            @for entry in ordered_children(parent, &project.subprojects, docs, &project.order) {
                li
                    draggable="true"
                    data-order-item=(entry.path())
                    data-move-kind=(move_kind(entry))
                    data-move-id=(move_id(entry))
                    data-move-hash=[move_hash(entry)]
                {
                    div class="tree-item-slot" {
                        div class="tree-item-slot-inner" {
                            @match entry {
                                ProjectEntry::Document(doc) => {
                                    @let doc_id = &doc.id;
                                    a
                                        href=(format!("/projects/{project_id}/doc/{doc_id}"))
                                        class=(if active_doc_id == Some(doc.id.as_str()) { "tree-doc-link is-active" } else { "tree-doc-link" })
                                        title=(doc.rel_path)
                                        draggable="false"
                                    {
                                        span class="tree-item-label" { (doc.title) }
                                        @if drifted.contains(&doc.id) { (drift_mark()) }
                                    }
                                }
                                ProjectEntry::Subproject(sub) => {
                                    @let sub_id = &sub.id;
                                    @let sub_name = &sub.name;
                                    @let node_key = format!("sub:{project_id}:{sub_id}");
                                    @let is_active = active_doc_id.is_none() && active_subproject_id == Some(sub.id.as_str());
                                    div
                                        class="tree-folder-row"
                                        data-drop-project=(project_id)
                                        data-drop-parent=(sub.id)
                                        data-drop-path=(sub.relative_path)
                                    {
                                        button
                                            type="button"
                                            class="tree-chevron-btn"
                                            data-tree-toggle=(node_key)
                                            aria-expanded="true"
                                            aria-label=(format!("Toggle {sub_name}"))
                                        {
                                            (icons::tree_chevron())
                                        }
                                        a
                                            href=(format!("/projects/{project_id}/subprojects/{sub_id}"))
                                            class=(if is_active { "tree-folder-label is-active" } else { "tree-folder-label" })
                                            title=(sub.relative_path)
                                            draggable="false"
                                        {
                                            span class="tree-item-label" { (sub.name) }
                                        }
                                    }
                                    div class="tree-children" data-tree-panel=(node_key) {
                                        div class="tree-children-inner" {
                                            (sidebar_entry_tree(project, docs, drafts, drifted, Some(&sub.id), active_subproject_id, active_doc_id))
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            @for draft in new_drafts_in(project, drafts, parent) {
                li {
                    div class="tree-item-slot" {
                        div class="tree-item-slot-inner" {
                            a
                                href=(format!("/projects/{project_id}/drafts/{}/edit", draft.draft_id))
                                class=(if active_doc_id == Some(draft.draft_id.as_str()) { "tree-doc-link is-draft is-active" } else { "tree-doc-link is-draft" })
                                title=(format!("{} (draft)", draft.rel_path))
                                draggable="false"
                            {
                                span class="tree-item-label" { (draft.file_name()) }
                            }
                        }
                    }
                }
            }
        }
    }
}

pub fn inline_rename_name_heading(
    title: &str,
    hint_label: &str,
    input_aria_label: &str,
    action_url: &str,
    hidden_fields: &[(&str, &str)],
    disabled_reason: Option<&str>,
) -> Markup {
    html! {
        div class="inline-title-row" data-inline-rename-display {
            h1 { (title) }
            button
                type="button"
                class="inline-rename-btn"
                data-inline-rename-start
                aria-label=(input_aria_label)
                title=(disabled_reason.unwrap_or("Rename"))
                disabled[disabled_reason.is_some()]
            {
                (icons::rename_pencil())
            }
        }
        form
            class="inline-rename-form"
            data-inline-rename-form
            data-original-name=(title)
            hx-post=(action_url)
            hx-swap="none"
            hidden
        {
            @for (name, val) in hidden_fields {
                input type="hidden" name=(name) value=(val);
            }
            div class="inline-rename-hint" {
                (hint_label) " "
                strong { (title) }
            }
            div class="inline-rename-controls" {
                input
                    type="text"
                    class="inline-rename-input"
                    name="name"
                    data-inline-rename-input
                    value=(title)
                    aria-label=(input_aria_label)
                    required;
                div class="inline-rename-buttons" {
                    button type="submit" class="btn btn-primary btn-sm" { "Save" }
                    button type="button" class="btn btn-sm" data-inline-rename-cancel { "Cancel" }
                }
            }
            div class="form-error" data-form-error hidden {}
        }
    }
}
