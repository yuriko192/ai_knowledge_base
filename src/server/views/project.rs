use maud::{Markup, html};

use crate::{
    config::{EmbeddingsConfig, ProjectConfig},
    discovery::{DiscoveredProjectSummary, SubprojectInfo},
    document::DocumentRecord,
    draft::DraftSummary,
    engine::IndexStatus,
    ordering::{ProjectEntry, ordered_children},
    server::views::{
        components::{
            delete_folder_button, health_issue, inline_rename_name_heading, move_hash, move_id,
            move_kind, new_drafts_in,
        },
        icons,
        layout::{WebpageContext, render_webpage, render_webpage_without_banner_for},
        search::reindex_button,
    },
};

pub fn render_project_error(
    webpage: &WebpageContext,
    summary: &DiscoveredProjectSummary,
) -> Markup {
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
                    (health_issue(summary, issue, false))
                }
            }
        }

        div class="danger-zone" {
            (delete_folder_button(
                "Delete project",
                &format!("/api/projects/{}", summary.id),
                &format!("project '{}'", summary.name),
                None,
                0,
            ))
        }
    };

    render_webpage_without_banner_for(webpage, content, &summary.id)
}

fn entry_icon(entry: ProjectEntry<'_>) -> Markup {
    match entry {
        ProjectEntry::Document(_) => icons::document(),
        ProjectEntry::Subproject(_) => icons::folder(),
    }
}

fn render_contents_section(
    summary: &DiscoveredProjectSummary,
    parent: Option<&str>,
    docs: &[DocumentRecord],
    drafts: &[DraftSummary],
    new_doc_href: &str,
) -> Markup {
    let project_id = &summary.id;
    let entries = ordered_children(parent, &summary.subprojects, docs, &summary.order);
    let new_drafts = new_drafts_in(summary, drafts, parent);
    html! {
        section class="card" {
            @if entries.is_empty() && new_drafts.is_empty() {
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
                            @let folder = match entry {
                                ProjectEntry::Subproject(sub) => Some(sub),
                                ProjectEntry::Document(_) => None,
                            };
                            tr
                                class="clickable-row"
                                data-href=(href)
                                data-order-item=(entry.path())
                                data-move-kind=(move_kind(entry))
                                data-move-id=(move_id(entry))
                                data-move-hash=[move_hash(entry)]
                                data-drop-project=[folder.map(|_| project_id)]
                                data-drop-parent=[folder.map(|sub| &sub.id)]
                                data-drop-path=[folder.map(|sub| &sub.relative_path)]
                            {
                                td {
                                    div class="entry-cell" {
                                        span
                                            class="entry-drag-handle"
                                            draggable="true"
                                            data-order-handle
                                            title="Drag to reorder or move"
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
                        @for draft in &new_drafts {
                            @let href = format!("/projects/{project_id}/drafts/{}/edit", draft.draft_id);
                            tr class="clickable-row is-draft" data-href=(href) {
                                td {
                                    div class="entry-cell" {
                                        span class="entry-drag-handle is-placeholder" aria-hidden="true" { "⠿" }
                                        (icons::document())
                                        div class="doc-title-cell" {
                                            span {
                                                a href=(href) { strong { (draft.file_name()) } }
                                                " "
                                                span class="badge badge-neutral" { "Draft" }
                                            }
                                            span class="doc-path mono" { (draft.rel_path) }
                                        }
                                    }
                                }
                                td {}
                                td {
                                    time
                                        class="doc-updated"
                                        data-relative-time
                                        datetime=(draft.updated_at)
                                        title=(draft.updated_at)
                                    {
                                        (draft.updated_at)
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

fn drafts_of<'a>(webpage: &'a WebpageContext, project_id: &str) -> &'a [DraftSummary] {
    webpage
        .project_drafts
        .get(project_id)
        .map_or(&[], Vec::as_slice)
}

pub fn render_project_overview(
    webpage: &WebpageContext,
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
                    &[],
                    None,
                ))
                p class="page-subtitle" {
                    code class="mono" { (project_path) }
                }
            }
            div class="page-actions" {
                a href=(format!("/projects/{project_id}/history")) class="btn" { "History" }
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
                        a
                            href=(format!("/projects/{project_id}/import"))
                            class="dropdown-menu-item"
                            role="menuitem"
                        {
                            "Import from Confluence"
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

        (render_contents_section(summary, None, docs, drafts_of(webpage, project_id), &new_doc_href))
        (render_agent_drafts(project_id, drafts_of(webpage, project_id)))
    };

    render_webpage(webpage, content)
}

/// The list of documents shows only drafts of new documents, so the others would be hard to find.
fn render_agent_drafts(project_id: &str, drafts: &[DraftSummary]) -> Markup {
    let by_agents: Vec<&DraftSummary> = drafts
        .iter()
        .filter(|d| d.updated_by_type == "agent")
        .collect();
    html! {
        @if !by_agents.is_empty() {
            section class="card" {
                h2 { "Drafts by Agents" }
                table class="data-table" {
                    thead {
                        tr { th { "Path" } th { "Agent" } th { "Last Update" } }
                    }
                    tbody {
                        @for draft in by_agents {
                            @let href = format!("/projects/{project_id}/drafts/{}/edit", draft.draft_id);
                            tr class="clickable-row" data-href=(href) {
                                td { a class="mono" href=(href) { (draft.rel_path) } }
                                td { (draft.updated_by_name) }
                                td {
                                    time
                                        data-relative-time
                                        datetime=(draft.updated_at)
                                        title=(draft.updated_at)
                                    {
                                        (draft.updated_at)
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

/// The documents and subprojects inside a folder, at any depth.
fn nested_counts(
    webpage: &WebpageContext,
    summary: &DiscoveredProjectSummary,
    folder: &str,
) -> (usize, usize) {
    let prefix = format!("{folder}/");
    let documents = webpage.project_docs.get(&summary.id).map_or(0, |docs| {
        docs.iter()
            .filter(|d| d.rel_path.starts_with(&prefix))
            .count()
    });
    let subprojects = summary
        .subprojects
        .iter()
        .filter(|s| s.relative_path.starts_with(&prefix))
        .count();
    (documents, subprojects)
}

pub fn render_subproject_overview(
    webpage: &WebpageContext,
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
                    &[("subproject_id", subproject.id.as_str())],
                    None,
                ))
                p class="page-subtitle" {
                    code class="mono" { (subproject_path) }
                }
            }
            div class="page-actions" {
                a href=(new_doc_href) class="btn btn-primary" { "+ New Document" }
                a href=(format!("/projects/{project_id}/import?subproject={subproject_id}")) class="btn" { "Import from Confluence" }
                a href=(format!("/projects/{project_id}/history?subproject={subproject_id}")) class="btn" { "History" }
                (delete_folder_button(
                    "Delete subproject",
                    &format!("/api/projects/{project_id}/subprojects/{subproject_id}"),
                    &format!("subproject '{}'", subproject.name),
                    Some(nested_counts(webpage, summary, &subproject.relative_path)),
                    drafts_of(webpage, project_id)
                        .iter()
                        .filter(|d| d.rel_path.starts_with(&format!("{}/", subproject.relative_path)))
                        .count(),
                ))
            }
        }

        (render_contents_section(summary, Some(&subproject.id), docs, drafts_of(webpage, project_id), &new_doc_href))
    };

    render_webpage(webpage, content)
}

fn render_embeddings_section(
    embeddings: &EmbeddingsConfig,
    overridden: bool,
    index: Option<&IndexStatus>,
) -> Markup {
    html! {
        section class="card settings-card" {
            h2 { "Embeddings" }
            table class="data-table" {
                tbody {
                    tr { th { "Model" } td { code class="mono" { (embeddings.model) } } }
                    tr { th { "Provider" } td { (embeddings.provider) } }
                    tr { th { "Address" } td { code class="mono" { (embeddings.base_url) } } }
                    tr {
                        th { "Set in" }
                        td {
                            @if overridden {
                                "This project's config.yaml"
                            } @else {
                                "Global settings"
                            }
                        }
                    }
                    @if let Some(index) = index {
                        tr {
                            th { "Embedded sections" }
                            td { (index.embedded) " of " (index.sections) }
                        }
                        @if index.failed > 0 {
                            tr { th { "Failed sections" } td { (index.failed) } }
                        }
                        @if index.needs_reindex {
                            tr {
                                th { "Problem" }
                                td { "The model changed. " (reindex_button(&index.project_id)) }
                            }
                        } @else if let Some(problem) = &index.problem {
                            tr { th { "Problem" } td { (problem) } }
                        }
                    }
                }
            }
        }
    }
}

pub fn render_project_settings(
    webpage: &WebpageContext,
    summary: &DiscoveredProjectSummary,
    config: &ProjectConfig,
    config_path: &str,
    embeddings: &EmbeddingsConfig,
    index: Option<&IndexStatus>,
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
                        @for prof in &webpage.confluence_profiles {
                            option
                                value=(prof)
                                selected[config.default_confluence_profile.as_deref() == Some(prof.as_str())]
                            {
                                (prof)
                            }
                        }
                        @if let Some(current) = &config.default_confluence_profile {
                            @if !webpage.confluence_profiles.contains(current) {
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

            div class="form-actions" {
                button type="submit" class="btn btn-primary" { "Save Config" }
                a href=(format!("/projects/{project_id}")) class="btn" { "Cancel" }
            }
        }

        (render_embeddings_section(embeddings, config.embeddings.is_some(), index))

        div class="danger-zone" {
            (delete_folder_button(
                "Delete project",
                &format!("/api/projects/{project_id}"),
                &format!("project '{}'", summary.name),
                Some((summary.document_count, summary.subprojects.len())),
                drafts_of(webpage, project_id).len(),
            ))
        }
    };

    render_webpage(webpage, content)
}
