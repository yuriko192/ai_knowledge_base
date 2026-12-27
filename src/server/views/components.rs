use maud::{Markup, PreEscaped, html};

use crate::{
    discovery::{DiscoveredProjectSummary, HealthIssue, IssueSeverity, RecoveryAction},
    document::DocumentRecord,
    markdown::{RenderWarning, RenderedMarkdown},
    ordering::{ProjectEntry, ordered_children},
    server::views::icons,
};

fn recovery_button(slug: &str, project_id: &str, action: &RecoveryAction) -> Markup {
    let (label, confirm) = match action {
        RecoveryAction::InitProjectConfig => ("Create config.yaml", None),
        RecoveryAction::RebuildProjectDb => (
            "Rebuild database",
            Some(format!(
                "Rebuild the database of '{slug}' from its Markdown files? The old file is kept as knowledge.corrupt-<time>.db. IDs that can still be read are kept; links to other subprojects and documents will change."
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
) -> Markup {
    let contents = contents.map_or_else(String::new, |(documents, subprojects)| {
        let nested = if what.starts_with("subproject") {
            "nested subprojects"
        } else {
            "subprojects"
        };
        format!(" with {documents} documents and {subprojects} {nested}")
    });
    html! {
        button
            type="button"
            class="btn btn-danger"
            hx-delete=(url)
            hx-confirm=(format!("Delete the {what}{contents}? The folder is kept in .trash in the data directory for 30 days and then permanently deleted."))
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

/// Renders the entries directly inside `parent` (`None` for the project root), recursing into
/// subprojects.
pub fn sidebar_entry_tree(
    project: &DiscoveredProjectSummary,
    docs: &[DocumentRecord],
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
                li draggable="true" data-order-item=(entry.path()) {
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
                                    }
                                }
                                ProjectEntry::Subproject(sub) => {
                                    @let sub_id = &sub.id;
                                    @let sub_name = &sub.name;
                                    @let node_key = format!("sub:{project_id}:{sub_id}");
                                    @let is_active = active_doc_id.is_none() && active_subproject_id == Some(sub.id.as_str());
                                    div class="tree-folder-row" {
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
                                            (sidebar_entry_tree(project, docs, Some(&sub.id), active_subproject_id, active_doc_id))
                                        }
                                    }
                                }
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
    hidden_field: Option<(&str, &str)>,
) -> Markup {
    html! {
        div class="inline-title-row" data-inline-rename-display {
            h1 { (title) }
            button
                type="button"
                class="inline-rename-btn"
                data-inline-rename-start
                aria-label=(input_aria_label)
                title="Rename"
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
            @if let Some((name, val)) = hidden_field {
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
                button type="submit" class="btn btn-primary btn-sm" { "Save" }
                button type="button" class="btn btn-sm" data-inline-rename-cancel { "Cancel" }
            }
            div class="form-error" data-form-error hidden {}
        }
    }
}

pub fn editor_mode_toolbar(save_label: &str, cancel_href: &str) -> Markup {
    html! {
        div class="editor-toolbar" {
            div class="segmented-control" role="group" aria-label="Editor view mode" {
                button type="button" data-set-editor-mode="code" aria-pressed="false" { "Code Only" }
                button type="button" data-set-editor-mode="split" class="is-active" aria-pressed="true" { "Side by Side" }
                button type="button" data-set-editor-mode="preview" aria-pressed="false" { "Preview" }
            }
            div class="page-actions" {
                a href=(cancel_href) class="btn" { "Cancel" }
                button type="submit" class="btn btn-primary" { (save_label) }
            }
        }
    }
}
