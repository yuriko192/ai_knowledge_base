use maud::{Markup, html};

use crate::{
    config::ProjectConfig,
    discovery::{DiscoveredProjectSummary, IssueSeverity, SubprojectInfo},
    document::DocumentRecord,
    ordering::{ProjectEntry, ordered_children},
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

fn entry_icon(entry: ProjectEntry<'_>) -> Markup {
    let (label, path) = match entry {
        ProjectEntry::Document(_) => (
            "Document",
            "M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8zM14 2v6h6",
        ),
        ProjectEntry::Subproject(_) => (
            "Subproject",
            "M4 20h16a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-8l-2-3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2z",
        ),
    };
    html! {
        svg
            class="entry-icon"
            width="16"
            height="16"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
            stroke-linecap="round"
            stroke-linejoin="round"
            role="img"
            aria-label=(label)
        {
            path d=(path) {}
        }
    }
}

fn render_contents_section(
    summary: &DiscoveredProjectSummary,
    parent: Option<&str>,
    docs: &[DocumentRecord],
    new_doc_href: &str,
) -> Markup {
    let project_id = &summary.id;
    let entries = ordered_children(parent, &summary.subprojects, docs, &summary.order);
    html! {
        section class="card" {
            @if entries.is_empty() {
                div class="empty-state" {
                    h2 { "Nothing here yet" }
                    p { "Create a live Markdown document to get started." }
                    a href=(new_doc_href) class="btn btn-primary" { "+ New Document" }
                }
            } @else {
                table class="data-table" {
                    thead {
                        tr {
                            th { "Name" }
                            th { "Tags" }
                            th { "Last Update" }
                        }
                    }
                    tbody
                        data-order-list
                        data-order-project=(project_id)
                        data-order-parent=(parent.unwrap_or_default())
                    {
                        @for entry in entries {
                            @let (href, name, tags, updated_at) = match entry {
                                ProjectEntry::Document(doc) => {
                                    let doc_id = &doc.id;
                                    (
                                    format!("/projects/{project_id}/doc/{doc_id}"),
                                    &doc.title,
                                    doc.tags.as_slice(),
                                    &doc.updated_at,
                                    )
                                }
                                ProjectEntry::Subproject(sub) => {
                                    let sub_id = &sub.id;
                                    (
                                    format!("/projects/{project_id}/subprojects/{sub_id}"),
                                    &sub.name,
                                    &[][..],
                                    &sub.updated_at,
                                    )
                                }
                            };
                            tr class="clickable-row" data-href=(href) data-order-item=(entry.path()) {
                                td {
                                    div class="entry-cell" {
                                        span
                                            class="entry-drag-handle"
                                            draggable="true"
                                            data-order-handle
                                            title="Drag to reorder"
                                            aria-hidden="true"
                                        {
                                            "⠿"
                                        }
                                        (entry_icon(entry))
                                        div class="doc-title-cell" {
                                            a href=(href) { strong { (name) } }
                                            span class="doc-path mono" { (entry.file_name()) }
                                        }
                                    }
                                }
                                td {
                                    @if !tags.is_empty() {
                                        div class="tag-list" {
                                            @for tag in tags {
                                                span class="badge badge-neutral" { (tag) }
                                            }
                                        }
                                    }
                                }
                                td {
                                    time
                                        class="doc-updated"
                                        data-relative-time
                                        datetime=(updated_at)
                                        title=(updated_at)
                                    {
                                        (updated_at)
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
    let project_id = &summary.id;
    let new_doc_href = format!("/projects/{project_id}/new");

    let content = html! {
        div class="page-header" {
            div {
                (inline_rename_name_heading(
                    &summary.name,
                    "changing name from",
                    "Rename project",
                    &format!("/api/projects/{project_id}/rename"),
                    None,
                ))
                p class="page-subtitle" {
                    code class="mono" { (project_path) }
                }
            }
            div class="page-actions" {
                a href=(format!("/projects/{project_id}/settings")) class="btn" { "Settings" }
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

        (render_contents_section(summary, None, docs, &new_doc_href))
    };

    render_shell(shell, content)
}

pub fn render_subproject_overview(
    shell: &ShellContext,
    summary: &DiscoveredProjectSummary,
    subproject: &SubprojectInfo,
    docs: &[DocumentRecord],
    subproject_path: &str,
) -> Markup {
    let project_id = &summary.id;
    let subproject_id = &subproject.id;
    let new_doc_href = format!("/projects/{project_id}/new?subproject={subproject_id}");
    let content = html! {
        div class="page-header" {
            div {
                (inline_rename_name_heading(
                    &subproject.name,
                    "changing name from",
                    "Rename subproject",
                    &format!("/api/projects/{project_id}/subprojects/rename"),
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

        (render_contents_section(summary, Some(&subproject.id), docs, &new_doc_href))
    };

    render_shell(shell, content)
}

pub fn render_project_settings(
    shell: &ShellContext,
    summary: &DiscoveredProjectSummary,
    config: &ProjectConfig,
    config_path: &str,
) -> Markup {
    let project_id = &summary.id;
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
        subproject_keys
            .entry(k.clone())
            .or_insert_with(|| v.name.clone());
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
                a href=(format!("/projects/{project_id}")) class="btn" { "Back to Project" }
            }
        }

        form
            class="card form-stack"
            hx-put=(format!("/api/projects/{project_id}/config"))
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
                a href=(format!("/projects/{project_id}")) class="btn" { "Cancel" }
            }
        }
    };

    render_shell(shell, content)
}
