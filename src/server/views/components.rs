use maud::{Markup, PreEscaped, html};

use crate::{
    discovery::{HealthIssue, IssueSeverity, SubprojectInfo},
    document::DocumentRecord,
    markdown::RenderedMarkdown,
};

pub fn health_banner(issues: &[(&str, &HealthIssue)], has_errors: bool) -> Markup {
    html! {
        section class=(if has_errors { "health-banner has-errors" } else { "health-banner" }) aria-label="Project Health Diagnostics" {
            div class="health-banner-header" {
                span {
                    @if has_errors {
                        "Project Health Issues Detected (affected projects are isolated until fixed on disk)"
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
                @for (slug, issue) in issues {
                    li class="health-issue" {
                        div class="health-issue-top" {
                            @match issue.severity {
                                IssueSeverity::Error => span class="badge badge-error" { "Error" },
                                IssueSeverity::Warning => span class="badge badge-warning" { "Warning" },
                            }
                            strong { (slug) }
                            span class="badge badge-neutral mono" { (issue.code.as_str()) }
                            code class="health-issue-path" { (issue.target_path) }
                        }
                        div { (issue.message) }
                        div class="health-issue-hint" { "Manual fix: " (issue.manual_hint) }
                    }
                }
            }
        }
    }
}

pub fn render_script_warnings(rendered: &RenderedMarkdown) -> Markup {
    html! {
        @if !rendered.warnings.is_empty() {
            div class="script-warning-banner" role="alert" {
                strong { "Script / Unsafe Markup Detected" }
                @for warning in &rendered.warnings {
                    span { (warning.message) }
                }
            }
        }
    }
}

pub fn render_preview_fragment(rendered: &RenderedMarkdown) -> Markup {
    html! {
        (render_script_warnings(rendered))
        div class="gfm-body" {
            (PreEscaped(&rendered.html))
        }
    }
}

pub fn tree_chevron_svg() -> Markup {
    html! {
        svg
            class="tree-chevron-icon"
            width="13"
            height="13"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            stroke-width="2.2"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
        {
            polyline points="6 9 12 15 18 9" {}
        }
    }
}

pub fn sidebar_subproject_tree(
    project_id: &str,
    subprojects: &[SubprojectInfo],
    docs: &[DocumentRecord],
    active_subproject_id: Option<&str>,
    active_doc_id: Option<&str>,
) -> Markup {
    html! {
        ul class="tree-list tree-root-list" {
            @for doc in docs.iter().filter(|d| d.subproject_id.is_none()) {
                @let active = active_doc_id == Some(doc.id.as_str());
                li {
                    div class="tree-item-slot" {
                        div class="tree-item-slot-inner" {
                            a
                                href=(format!("/projects/{project_id}/doc/{}", doc.id))
                                class=(if active { "tree-doc-link is-active" } else { "tree-doc-link" })
                                title=(doc.rel_path)
                            {
                                span class="tree-item-label" { (doc.title) }
                            }
                        }
                    }
                }
            }
            @for sub in subprojects.iter().filter(|s| s.parent_id.is_none()) {
                (render_subproject_branch(project_id, sub, subprojects, docs, active_subproject_id, active_doc_id))
            }
        }
    }
}

fn render_subproject_branch(
    project_id: &str,
    node: &SubprojectInfo,
    all_subs: &[SubprojectInfo],
    docs: &[DocumentRecord],
    active_subproject_id: Option<&str>,
    active_doc_id: Option<&str>,
) -> Markup {
    let node_key = format!("sub:{project_id}:{}", node.id);
    let is_sub_active = active_doc_id.is_none() && active_subproject_id == Some(node.id.as_str());
    html! {
        li class="tree-branch" {
            div class="tree-item-slot" {
                div class="tree-item-slot-inner" {
                    div class="tree-folder-row" {
                        button
                            type="button"
                            class="tree-chevron-btn"
                            data-tree-toggle=(node_key)
                            aria-expanded="true"
                            aria-label=(format!("Toggle {}", node.name))
                        {
                            (tree_chevron_svg())
                        }
                        a
                            href=(format!("/projects/{project_id}/subprojects/{}", node.id))
                            class=(if is_sub_active { "tree-folder-label is-active" } else { "tree-folder-label" })
                            title=(node.relative_path)
                        {
                            span class="tree-item-label" { (node.name) }
                        }
                    }
                    div class="tree-children" data-tree-panel=(node_key) {
                        div class="tree-children-inner" {
                            ul class="tree-list" {
                                @for doc in docs.iter().filter(|d| d.subproject_id.as_deref() == Some(node.id.as_str())) {
                                    @let active = active_doc_id == Some(doc.id.as_str());
                                    li {
                                        div class="tree-item-slot" {
                                            div class="tree-item-slot-inner" {
                                                a
                                                    href=(format!("/projects/{project_id}/doc/{}", doc.id))
                                                    class=(if active { "tree-doc-link is-active" } else { "tree-doc-link" })
                                                    title=(doc.rel_path)
                                                {
                                                    span class="tree-item-label" { (doc.title) }
                                                }
                                            }
                                        }
                                    }
                                }
                                @for child in all_subs.iter().filter(|s| s.parent_id.as_deref() == Some(node.id.as_str())) {
                                    (render_subproject_branch(project_id, child, all_subs, docs, active_subproject_id, active_doc_id))
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

pub fn rename_pencil_svg() -> Markup {
    html! {
        svg
            width="15"
            height="15"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
        {
            path d="M17 3a2.85 2.83 0 1 1 4 4L7.5 20.5 2 22l1.5-5.5Z" {}
            path d="m15 5 4 4" {}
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
                (rename_pencil_svg())
            }
        }
        form
            class="inline-rename-form"
            data-inline-rename-form
            data-inline-rename-mode="name"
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
