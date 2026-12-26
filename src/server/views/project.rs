use maud::{Markup, html};

use crate::{
    config::ProjectConfig,
    discovery::{DiscoveredProjectSummary, IssueSeverity, SubprojectInfo},
    document::DocumentRecord,
    server::views::{
        components::inline_rename_name_heading,
        layout::{ShellContext, render_shell},
    },
};

pub fn render_project_error(shell: &ShellContext, summary: &DiscoveredProjectSummary) -> Markup {
    let content = html! {
        div class="page-header" {
            div {
                h1 { (summary.name) }
                p class="page-subtitle" {
                    code class="mono" { (summary.slug) }
                    span class="badge badge-error" { "Locked — Project Error" }
                }
            }
            div class="page-actions" {
                button
                    type="button"
                    class="btn btn-primary"
                    hx-post="/api/system/projects/refresh"
                    hx-swap="none"
                {
                    "Rescan"
                }
            }
        }

        div class="card" {
            p {
                "This project could not be loaded because of the error(s) below. Other healthy projects continue working normally."
            }
            ul class="health-issue-list" {
                @for issue in &summary.issues {
                    li class="health-issue" {
                        div class="health-issue-top" {
                            @match issue.severity {
                                IssueSeverity::Error => span class="badge badge-error" { "Error" },
                                IssueSeverity::Warning => span class="badge badge-warning" { "Warning" },
                            }
                            span class="badge badge-neutral mono" { (issue.code.as_str()) }
                            code class="health-issue-path" { (issue.target_path) }
                        }
                        div { (issue.message) }
                        div class="health-issue-hint" { "Manual fix: " (issue.manual_hint) }
                    }
                }
            }
        }
    };

    render_shell(shell, content)
}

fn render_documents_section(
    project_id: &str,
    docs: &[DocumentRecord],
    new_doc_href: &str,
) -> Markup {
    html! {
        section class="card" {
            h2 style="margin: 0 0 12px; font-size: 16px;" { "Documents" }
            @if docs.is_empty() {
                div class="empty-state" {
                    h2 { "No documents yet" }
                    p { "Create a live Markdown document to get started." }
                    a href=(new_doc_href) class="btn btn-primary" { "+ New Document" }
                }
            } @else {
                table class="data-table" {
                    thead {
                        tr {
                            th { "Title" }
                            th { "Tags" }
                            th { "Last Update" }
                        }
                    }
                    tbody {
                        @for doc in docs {
                            tr
                                class="clickable-row"
                                data-href=(format!("/projects/{project_id}/doc/{}", doc.id))
                            {
                                td {
                                    div class="doc-title-cell" {
                                        a href=(format!("/projects/{project_id}/doc/{}", doc.id)) {
                                            strong { (doc.title) }
                                        }
                                        @let display_path = doc
                                            .subproject_id
                                            .as_deref()
                                            .and_then(|sp| doc.rel_path.strip_prefix(sp))
                                            .and_then(|rest| rest.strip_prefix('/'))
                                            .unwrap_or(&doc.rel_path);
                                        span class="doc-path mono" { (display_path) }
                                    }
                                }
                                td {
                                    @if !doc.tags.is_empty() {
                                        div class="tag-list" {
                                            @for tag in &doc.tags {
                                                span class="badge badge-neutral" { (tag) }
                                            }
                                        }
                                    }
                                }
                                td {
                                    time
                                        class="doc-updated"
                                        data-relative-time
                                        datetime=(doc.updated_at)
                                        title=(doc.updated_at)
                                    {
                                        (doc.updated_at)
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

fn render_subprojects_section(project_id: &str, subprojects: &[&SubprojectInfo]) -> Markup {
    html! {
        @if !subprojects.is_empty() {
            section class="card" {
                h2 style="margin: 0 0 12px; font-size: 16px;" { "Subprojects" }
                table class="data-table" {
                    thead {
                        tr {
                            th { "Name" }
                            th { "Last Update" }
                        }
                    }
                    tbody {
                        @for sub in subprojects {
                            tr
                                class="clickable-row"
                                data-href=(format!("/projects/{project_id}/subprojects/{}", sub.id))
                            {
                                td {
                                    div class="doc-title-cell" {
                                        a href=(format!("/projects/{project_id}/subprojects/{}", sub.id)) {
                                            strong { (sub.name) }
                                        }
                                        span class="doc-path mono" { (sub.relative_path) }
                                    }
                                }
                                td {
                                    time
                                        class="doc-updated"
                                        data-relative-time
                                        datetime=(sub.updated_at)
                                        title=(sub.updated_at)
                                    {
                                        (sub.updated_at)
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

pub fn render_project_overview(
    shell: &ShellContext,
    summary: &DiscoveredProjectSummary,
    docs: &[DocumentRecord],
    project_path: &str,
) -> Markup {
    let direct_subprojects: Vec<&SubprojectInfo> = summary
        .subprojects
        .iter()
        .filter(|s| s.parent_id.is_none())
        .collect();
    let new_doc_href = format!("/projects/{}/new", summary.id);

    let content = html! {
        div class="page-header" {
            div {
                (inline_rename_name_heading(
                    &summary.name,
                    "changing name from",
                    "Rename project",
                    &format!("/api/projects/{}/rename", summary.id),
                    None,
                ))
                p class="page-subtitle" {
                    code class="mono" { (project_path) }
                }
            }
            div class="page-actions" {
                a href=(format!("/projects/{}/settings", summary.id)) class="btn" { "Settings" }
                div class="menu-anchor" {
                    button
                        type="button"
                        class="btn btn-primary"
                        data-menu-toggle="project-page-add-menu"
                        aria-haspopup="menu"
                        aria-expanded="false"
                        aria-controls="project-page-add-menu"
                    {
                        "+ New"
                    }
                    div
                        id="project-page-add-menu"
                        class="dropdown-menu"
                        role="menu"
                        hidden
                    {
                        a
                            href=(new_doc_href)
                            class="dropdown-menu-item"
                            role="menuitem"
                        {
                            "New Document"
                        }
                        button
                            type="button"
                            class="dropdown-menu-item"
                            role="menuitem"
                            data-open-modal="new-subproject-modal"
                            data-menu-close
                        {
                            "New Subproject"
                        }
                    }
                }
            }
        }

        (render_documents_section(&summary.id, docs, &new_doc_href))
        (render_subprojects_section(&summary.id, &direct_subprojects))
    };

    render_shell(shell, content)
}

pub fn render_subproject_overview(
    shell: &ShellContext,
    summary: &DiscoveredProjectSummary,
    subproject: &SubprojectInfo,
    docs: &[DocumentRecord],
    child_subprojects: &[&SubprojectInfo],
    subproject_path: &str,
) -> Markup {
    let new_doc_href = format!("/projects/{}/new?subproject={}", summary.id, subproject.id);
    let content = html! {
        div class="page-header" {
            div {
                (inline_rename_name_heading(
                    &subproject.name,
                    "changing name from",
                    "Rename subproject",
                    &format!("/api/projects/{}/subprojects/rename", summary.id),
                    Some(("subproject_id", subproject.id.as_str())),
                ))
                p class="page-subtitle" {
                    code class="mono" { (subproject_path) }
                }
            }
            div class="page-actions" {
                a href=(new_doc_href) class="btn btn-primary" { "+ New Document" }
            }
        }

        (render_documents_section(&summary.id, docs, &new_doc_href))
        (render_subprojects_section(&summary.id, child_subprojects))
    };

    render_shell(shell, content)
}

pub fn render_project_settings(
    shell: &ShellContext,
    summary: &DiscoveredProjectSummary,
    config: &ProjectConfig,
    config_path: &str,
) -> Markup {
    // Merge discovered subprojects with configured keys so user can edit all display names.
    let mut subproject_keys = std::collections::BTreeMap::<String, String>::new();
    for sp in &summary.subprojects {
        let configured_name = config
            .subprojects
            .get(&sp.relative_path)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| sp.name.clone());
        subproject_keys.insert(sp.relative_path.clone(), configured_name);
    }
    for (k, v) in &config.subprojects {
        subproject_keys.entry(k.clone()).or_insert_with(|| v.name.clone());
    }

    let content = html! {
        div class="page-header" {
            div {
                h1 { "Project Settings" }
                p class="page-subtitle settings-config-note" {
                    span { "Changes will be saved to" }
                    code class="mono" { (config_path) }
                }
            }
            div class="page-actions" {
                a href=(format!("/projects/{}", summary.id)) class="btn" { "Back to Project" }
            }
        }

        form
            class="card form-stack"
            hx-put=(format!("/api/projects/{}/config", summary.id))
            hx-swap="none"
        {
            div class="form-error" data-form-error hidden {}

            div class="form-row" {
                div class="form-field" {
                    label for="cfg-name" { "Project Name" }
                    input id="cfg-name" name="name" type="text" value=(config.name) required;
                }
                div class="form-field" {
                    label for="cfg-profile" { "Default Confluence Profile" }
                    select id="cfg-profile" name="default_confluence_profile" {
                        option value="" selected[config.default_confluence_profile.is_none()] { "None" }
                        @for prof in &shell.confluence_profiles {
                            option
                                value=(prof)
                                selected[config.default_confluence_profile.as_deref() == Some(prof.as_str())]
                            {
                                (prof)
                            }
                        }
                        @if let Some(current) = &config.default_confluence_profile {
                            @if !shell.confluence_profiles.contains(current) {
                                option value=(current) selected { (current) " (unknown)" }
                            }
                        }
                    }
                    small { "Validated against confluence.profiles in root config.yaml." }
                }
            }

            @if !subproject_keys.is_empty() {
                div class="form-stack" {
                    h2 style="margin: 8px 0 0; font-size: 15px;" { "Subproject Display Names" }
                    @for (rel_path, display_name) in &subproject_keys {
                        div class="form-field" {
                            label { code class="mono" { (rel_path) } }
                            input
                                name=(format!("subproject_name:{rel_path}"))
                                type="text"
                                value=(display_name)
                                placeholder="Display name";
                        }
                    }
                }
            }

            @if let Some(emb) = &config.embeddings {
                div class="inline-panel" {
                    div class="page-subtitle" {
                        strong { "Per-project embeddings override (preserved verbatim): " }
                        code class="mono" { (emb.provider) " / " (emb.model) " @ " (emb.base_url) }
                    }
                }
            }

            div class="form-actions" {
                button type="submit" class="btn btn-primary" { "Save Config" }
                a href=(format!("/projects/{}", summary.id)) class="btn" { "Cancel" }
            }
        }
    };

    render_shell(shell, content)
}
