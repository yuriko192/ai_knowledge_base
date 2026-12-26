use std::collections::BTreeMap;

use maud::{DOCTYPE, Markup, PreEscaped, html};

use crate::{
    discovery::{DiscoveredProjectSummary, IssueSeverity, ProjectHealth},
    document::DocumentRecord,
    server::views::components::{health_banner, sidebar_entry_tree, tree_chevron_svg},
};

#[derive(Debug, Clone)]
pub struct Breadcrumb {
    pub label: String,
    pub href: Option<String>,
}

impl Breadcrumb {
    pub fn link(label: impl Into<String>, href: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            href: Some(href.into()),
        }
    }

    pub fn current(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            href: None,
        }
    }
}

pub struct ShellContext {
    pub page_title: String,
    pub page_styles: Vec<&'static str>,
    pub page_scripts: Vec<&'static str>,
    pub breadcrumbs: Vec<Breadcrumb>,
    pub projects: Vec<DiscoveredProjectSummary>,
    pub active_project: Option<String>,
    pub active_subproject_id: Option<String>,
    pub active_doc_id: Option<String>,
    pub project_docs: BTreeMap<String, Vec<DocumentRecord>>,
    pub confluence_profiles: Vec<String>,
}

pub fn render_shell(ctx: &ShellContext, content: Markup) -> Markup {
    let mut error_count = 0usize;
    let mut warning_count = 0usize;
    let mut all_issues = Vec::new();
    for p in &ctx.projects {
        for issue in &p.issues {
            match issue.severity {
                IssueSeverity::Error => error_count += 1,
                IssueSeverity::Warning => warning_count += 1,
            }
            all_issues.push((p.slug.as_str(), issue));
        }
    }

    let active_summary = ctx
        .active_project
        .as_deref()
        .and_then(|id| ctx.projects.iter().find(|p| p.id == id));

    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (ctx.page_title) " — AI Knowledge" }
                script {
                    (PreEscaped(r#"try{if(localStorage.getItem("ai_knowledge_sidebar_collapsed")==="true"){document.documentElement.classList.add("sidebar-collapsed","sidebar-initializing")}}catch(e){}try{var t=JSON.parse(localStorage.getItem("ai_knowledge_sidebar_tree_collapsed")||"[]");if(Array.isArray(t)&&t.length){document.documentElement.classList.add("tree-initializing");var c=t.map(function(k){var s=String(k).replace(/\\/g,"\\\\").replace(/"/g,'\\"');return '[data-tree-panel="'+s+'"]:not(:has(.is-active)){grid-template-rows:0fr}[data-tree-panel="'+s+'"]:not(:has(.is-active))>.tree-children-inner{opacity:0}[data-tree-panel="'+s+'"]:has(.is-active) li:not(:has(.is-active))>.tree-item-slot{grid-template-rows:0fr;opacity:0}[data-tree-toggle="'+s+'"] .tree-chevron-icon{transform:rotate(-90deg)}'}).join("");var e=document.createElement("style");e.id="tree-initial-state";e.textContent=c;document.head.appendChild(e)}}catch(e){}"#))
                }
                link rel="stylesheet" href="/static/app.css";
                @for href in &ctx.page_styles {
                    link rel="stylesheet" href=(href);
                }
                script src="/static/app.js" defer {}
                @for src in &ctx.page_scripts {
                    script src=(src) defer {}
                }
            }
            body {
                div class="app-shell" {
                    header class="topbar" {
                        div class="topbar-left" {
                            button
                                type="button"
                                class="sidebar-toggle"
                                data-sidebar-toggle
                                aria-label="Collapse sidebar"
                                aria-expanded="true"
                                aria-controls="workspace-sidebar"
                                title="Collapse sidebar"
                            {
                                svg
                                    class="sidebar-toggle-icon"
                                    width="16"
                                    height="16"
                                    viewBox="0 0 24 24"
                                    fill="none"
                                    stroke="currentColor"
                                    stroke-width="2"
                                    stroke-linecap="round"
                                    stroke-linejoin="round"
                                    aria-hidden="true"
                                {
                                    polyline points="15 18 9 12 15 6" {}
                                }
                            }
                            a href="/" class="brand" {
                                span class="brand-mark" { "ak" }
                                span { "AI Knowledge" }
                            }
                        }
                        div class="topbar-center" {
                            @if !ctx.breadcrumbs.is_empty() {
                                nav class="breadcrumbs" aria-label="Breadcrumb" {
                                    @for (idx, crumb) in ctx.breadcrumbs.iter().enumerate() {
                                        @if idx > 0 {
                                            span class="sep" { "/" }
                                        }
                                        @if let Some(href) = &crumb.href {
                                            a href=(href) { (crumb.label) }
                                        } @else {
                                            span class="current" { (crumb.label) }
                                        }
                                    }
                                }
                            }
                        }
                        div class="topbar-right" {
                            @if error_count > 0 {
                                span class="badge badge-error" { (error_count) " error(s)" }
                            }
                            @if warning_count > 0 {
                                span class="badge badge-warning" { (warning_count) " warning(s)" }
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
                    }

                    div class="workspace-body" {
                        aside id="workspace-sidebar" class="sidebar" {
                            div class="sidebar-inner" {
                                section {
                                div class="sidebar-section-header" {
                                    span { "Projects" }
                                    button
                                        type="button"
                                        class="btn btn-sm"
                                        data-toggle-target="new-project-panel"
                                    {
                                        "+ New"
                                    }
                                }

                                div id="new-project-panel" class="inline-panel" hidden {
                                    form
                                        class="form-stack"
                                        hx-post="/api/projects"
                                        hx-swap="none"
                                    {
                                        div class="form-error" data-form-error hidden {}
                                        div class="form-field" {
                                            label for="new-proj-slug" { "Directory Slug" }
                                            input id="new-proj-slug" name="slug" type="text" placeholder="my-project" required;
                                        }
                                        div class="form-field" {
                                            label for="new-proj-name" { "Display Name" }
                                            input id="new-proj-name" name="name" type="text" placeholder="My Project" required;
                                        }
                                        @if !ctx.confluence_profiles.is_empty() {
                                            div class="form-field" {
                                                label for="new-proj-profile" { "Confluence Profile" }
                                                select id="new-proj-profile" name="default_confluence_profile" {
                                                    option value="" { "None" }
                                                    @for prof in &ctx.confluence_profiles {
                                                        option value=(prof) { (prof) }
                                                    }
                                                }
                                            }
                                        }
                                        div class="form-actions" {
                                            button type="submit" class="btn btn-primary btn-sm" { "Create" }
                                            button type="button" class="btn btn-sm" data-close-target="new-project-panel" { "Cancel" }
                                        }
                                    }
                                }

                                @if ctx.projects.is_empty() {
                                    p class="page-subtitle" style="padding: 0 6px;" { "No projects yet." }
                                } @else {
                                    ul class="sidebar-list" {
                                        @for p in &ctx.projects {
                                            @let project_id = &p.id;
                                            @let project_name = &p.name;
                                            @let is_active = ctx.active_project.as_deref() == Some(p.id.as_str());
                                            @let is_project_active = is_active && ctx.active_subproject_id.is_none() && ctx.active_doc_id.is_none();
                                            @let node_key = format!("proj:{project_id}");
                                            @let p_docs = ctx.project_docs.get(&p.id).map(Vec::as_slice).unwrap_or(&[]);
                                            @let has_tree = p.health != ProjectHealth::Error && (!p.subprojects.is_empty() || !p_docs.is_empty());
                                            li class="sidebar-project-node" {
                                                div class=(if is_project_active { "sidebar-item is-active" } else { "sidebar-item" }) {
                                                    @if p.health != ProjectHealth::Error {
                                                        button
                                                            type="button"
                                                            class="tree-chevron-btn"
                                                            data-tree-toggle=(node_key)
                                                            aria-expanded="true"
                                                            aria-label=(format!("Toggle {project_name}"))
                                                        {
                                                            (tree_chevron_svg())
                                                        }
                                                    }
                                                    a
                                                        href=(format!("/projects/{project_id}"))
                                                        class="sidebar-item-link"
                                                    {
                                                        span class="tree-item-label" { (p.name) }
                                                    }
                                                    @match p.health {
                                                        ProjectHealth::Error => span class="badge badge-error" { "Err" },
                                                        ProjectHealth::Warning => span class="badge badge-warning" { "Warn" },
                                                        ProjectHealth::Healthy => {}
                                                    }
                                                    @if is_active && p.health != ProjectHealth::Error {
                                                        div class="sidebar-item-actions" {
                                                            a
                                                                href=(format!("/projects/{project_id}/settings"))
                                                                class="sidebar-icon-btn"
                                                                aria-label="Project settings"
                                                                title="Settings"
                                                            {
                                                                svg
                                                                    width="14"
                                                                    height="14"
                                                                    viewBox="0 0 24 24"
                                                                    fill="none"
                                                                    stroke="currentColor"
                                                                    stroke-width="2"
                                                                    stroke-linecap="round"
                                                                    stroke-linejoin="round"
                                                                    aria-hidden="true"
                                                                {
                                                                    circle cx="12" cy="12" r="3" {}
                                                                    path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z" {}
                                                                }
                                                            }
                                                            div class="menu-anchor" {
                                                                button
                                                                    type="button"
                                                                    class="sidebar-icon-btn"
                                                                    data-menu-toggle="active-project-add-menu"
                                                                    aria-haspopup="menu"
                                                                    aria-expanded="false"
                                                                    aria-controls="active-project-add-menu"
                                                                    aria-label="Add to project"
                                                                    title="Add..."
                                                                {
                                                                    svg
                                                                        width="14"
                                                                        height="14"
                                                                        viewBox="0 0 24 24"
                                                                        fill="none"
                                                                        stroke="currentColor"
                                                                        stroke-width="2"
                                                                        stroke-linecap="round"
                                                                        stroke-linejoin="round"
                                                                        aria-hidden="true"
                                                                    {
                                                                        line x1="12" y1="5" x2="12" y2="19" {}
                                                                        line x1="5" y1="12" x2="19" y2="12" {}
                                                                    }
                                                                }
                                                                div
                                                                    id="active-project-add-menu"
                                                                    class="dropdown-menu"
                                                                    role="menu"
                                                                    hidden
                                                                {
                                                                    a
                                                                        href=(format!("/projects/{project_id}/new"))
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
                                                }
                                                @if has_tree {
                                                    div class="tree-children" data-tree-panel=(node_key) {
                                                        div class="tree-children-inner" {
                                                            (sidebar_entry_tree(
                                                                p,
                                                                p_docs,
                                                                None,
                                                                if is_active { ctx.active_subproject_id.as_deref() } else { None },
                                                                if is_active { ctx.active_doc_id.as_deref() } else { None },
                                                            ))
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

                        main class="main-content" {
                            @if !all_issues.is_empty() {
                                (health_banner(&all_issues, error_count > 0))
                            }
                            (content)
                        }
                    }

                    @if let Some(active) = active_summary {
                        @let project_id = &active.id;
                        @if active.health != ProjectHealth::Error {
                            div
                                id="new-subproject-modal"
                                class="modal-backdrop"
                                data-modal
                                role="dialog"
                                aria-modal="true"
                                aria-labelledby="new-subproject-modal-title"
                                hidden
                            {
                                div class="modal-dialog" {
                                    div class="modal-header" {
                                        div class="modal-header-title" {
                                            h2 id="new-subproject-modal-title" { "New Subproject" }
                                            span class="modal-subtitle" { (active.name) }
                                        }
                                        button
                                            type="button"
                                            class="modal-close-btn"
                                            data-close-modal
                                            aria-label="Close"
                                        {
                                            "×"
                                        }
                                    }
                                    form
                                        hx-post=(format!("/api/projects/{project_id}/subprojects"))
                                        hx-swap="none"
                                    {
                                        div class="modal-body" {
                                            div class="form-error" data-form-error hidden {}
                                            div class="form-field" {
                                                label for="new-sub-path" { "Relative Path" }
                                                input id="new-sub-path" name="relative_path" type="text" placeholder="billing-service" required;
                                                small { "Supports nested paths like team/service." }
                                            }
                                            div class="form-field" {
                                                label for="new-sub-name" { "Display Name (optional)" }
                                                input id="new-sub-name" name="name" type="text" placeholder="Billing Service";
                                            }
                                        }
                                        div class="modal-footer" {
                                            button type="button" class="btn" data-close-modal { "Cancel" }
                                            button type="submit" class="btn btn-primary" { "Create Subproject" }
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
