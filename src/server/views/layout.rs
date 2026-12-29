use std::collections::{BTreeMap, BTreeSet};

use maud::{DOCTYPE, Markup, PreEscaped, html};

use crate::{
    discovery::{DiscoveredProjectSummary, IssueSeverity, ProjectHealth},
    document::DocumentRecord,
    draft::DraftSummary,
    engine::SearchBanners,
    server::views::{
        auth::{lock_dialog, login_dialog},
        components::{health_banner, sidebar_entry_tree},
        icons,
        search::{render_search_banners, render_search_dialog},
    },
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

pub struct WebpageContext {
    pub page_title: String,
    pub page_styles: Vec<&'static str>,
    pub page_scripts: Vec<&'static str>,
    pub breadcrumbs: Vec<Breadcrumb>,
    pub projects: Vec<DiscoveredProjectSummary>,
    pub active_project: Option<String>,
    pub active_subproject_id: Option<String>,
    pub active_doc_id: Option<String>,
    pub project_docs: BTreeMap<String, Vec<DocumentRecord>>,
    /// The drafts that are shown, by project ID.
    pub project_drafts: BTreeMap<String, Vec<DraftSummary>>,
    /// The documents of all projects whose page changed in Confluence.
    pub drifted: BTreeSet<String>,
    pub confluence_profiles: Vec<String>,
    /// The revision from before the data of this page was read.
    pub revision: String,
    /// Messages about the server itself, shown on every page.
    pub notices: Vec<String>,
    pub search: SearchBanners,
    /// For old versions and commits, whose content never changes.
    pub fixed_content: bool,
}

/// The only script inside a page. The content security policy allows it by its hash.
pub const INLINE_SCRIPT: &str = r#"try{if(localStorage.getItem("ai_knowledge_sidebar_collapsed")==="true"){document.documentElement.classList.add("sidebar-collapsed","sidebar-initializing")}}catch(e){}try{var w=localStorage.getItem("ai_knowledge_page_width");if(w==="wide"||w==="full"){document.documentElement.dataset.pageWidth=w}}catch(e){}try{if(localStorage.getItem("ai_knowledge_toc_collapsed")==="true"){document.documentElement.classList.add("toc-collapsed")}}catch(e){}try{var t=JSON.parse(localStorage.getItem("ai_knowledge_sidebar_tree_collapsed")||"[]");if(Array.isArray(t)&&t.length){document.documentElement.classList.add("tree-initializing");var c=t.map(function(k){var s=String(k).replace(/\\/g,"\\\\").replace(/"/g,'\\"');return '[data-tree-panel="'+s+'"]:not(:has(.is-active)){grid-template-rows:0fr}[data-tree-panel="'+s+'"]:not(:has(.is-active))>.tree-children-inner{opacity:0}[data-tree-panel="'+s+'"]:has(.is-active) li:not(:has(.is-active))>.tree-item-slot{grid-template-rows:0fr;opacity:0}[data-tree-toggle="'+s+'"] .tree-chevron-icon{transform:rotate(-90deg)}'}).join("");var e=document.createElement("style");e.id="tree-initial-state";e.textContent=c;document.head.appendChild(e)}}catch(e){}"#;

/// A part that an open page replaces by itself once its hash differs.
fn live_part(name: &str, content: Markup) -> Markup {
    let hash = blake3::hash(content.0.as_bytes()).to_hex();
    html! {
        div class="live-part" data-live=(name) data-hash=(&hash.as_str()[..16]) { (content) }
    }
}

fn render_sidebar(ctx: &WebpageContext) -> Markup {
    html! {
        aside id="workspace-sidebar" class="sidebar" {
            div class="sidebar-inner" {
                (live_part("sidebar", render_sidebar_projects(ctx)))
            }
        }
    }
}

fn render_sidebar_projects(ctx: &WebpageContext) -> Markup {
    html! {
        section {
            div class="sidebar-section-header" {
                span { "Projects" }
                button
                    type="button"
                    class="btn btn-sm"
                    data-open-modal="new-project-modal"
                {
                    "+ New"
                }
            }

            @if ctx.projects.is_empty() {
                p class="page-subtitle" style="padding: 0 6px;" { "No projects yet." }
            } @else {
                ul class="sidebar-list" data-order-list data-order-project="" data-order-parent="" {
                    @for p in &ctx.projects {
                        @let project_id = &p.id;
                        @let project_name = &p.name;
                        @let is_active = ctx.active_project.as_deref() == Some(p.id.as_str());
                        @let is_project_active = is_active && ctx.active_subproject_id.is_none() && ctx.active_doc_id.is_none();
                        @let node_key = format!("proj:{project_id}");
                        @let p_docs = ctx.project_docs.get(&p.id).map(Vec::as_slice).unwrap_or(&[]);
                        @let p_drafts = ctx.project_drafts.get(&p.id).map(Vec::as_slice).unwrap_or(&[]);
                        @let has_tree = p.health != ProjectHealth::Error && (!p.subprojects.is_empty() || !p_docs.is_empty() || p_drafts.iter().any(|d| d.document_id.is_none()));
                        li class="sidebar-project-node" draggable="true" data-order-item=(p.id) {
                            div
                                class=(if is_project_active { "sidebar-item is-active" } else { "sidebar-item" })
                                data-drop-project=[(p.health != ProjectHealth::Error).then_some(project_id)]
                                data-drop-parent=""
                                data-drop-path=""
                            {
                                @if p.health != ProjectHealth::Error {
                                    button
                                        type="button"
                                        class="tree-chevron-btn"
                                        data-tree-toggle=(node_key)
                                        aria-expanded="true"
                                        aria-label=(format!("Toggle {project_name}"))
                                    {
                                        (icons::tree_chevron())
                                    }
                                }
                                a
                                    href=(format!("/projects/{project_id}"))
                                    class="sidebar-item-link"
                                    draggable="false"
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
                                            href=(format!("/projects/{project_id}/history"))
                                            class="sidebar-icon-btn"
                                            aria-label="Project history"
                                            title="History"
                                        {
                                            (icons::history())
                                        }
                                        a
                                            href=(format!("/projects/{project_id}/settings"))
                                            class="sidebar-icon-btn"
                                            aria-label="Project settings"
                                            title="Settings"
                                        {
                                            (icons::settings())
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
                                                (icons::plus())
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
                            }
                            @if has_tree {
                                div class="tree-children" data-tree-panel=(node_key) {
                                    div class="tree-children-inner" {
                                        (sidebar_entry_tree(
                                            p,
                                            p_docs,
                                            p_drafts,
                                            &ctx.drifted,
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

fn render_topbar(error_count: usize, warning_count: usize, has_toc: bool) -> Markup {
    html! {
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
                    (icons::sidebar_toggle())
                }
                a href="/" class="brand" {
                    img class="brand-mark" src="/static/logo.svg" alt="" width="24" height="24";
                    span { "Cowrite" }
                }
            }
            button type="button" class="search-field" data-search-open {
                span { "Search" }
                kbd data-search-shortcut { "Ctrl+K" }
            }
            div class="topbar-right" {
                (live_part("counters", html! {
                    @if error_count > 0 {
                        span class="badge badge-error" { (error_count) " error(s)" }
                    }
                    @if warning_count > 0 {
                        span class="badge badge-warning" { (warning_count) " warning(s)" }
                    }
                }))
                button
                    type="button"
                    class="btn btn-sm"
                    hx-post="/api/system/projects/refresh"
                    hx-swap="none"
                {
                    "Rescan"
                }
                (render_account_menu())
                @if has_toc {
                    button
                        type="button"
                        class="sidebar-toggle toc-toggle"
                        data-toc-toggle
                        aria-label="Collapse table of contents"
                        aria-expanded="true"
                        aria-controls="toc-sidebar"
                        title="Collapse table of contents"
                    {
                        (icons::toc_toggle())
                    }
                }
            }
        }
    }
}

fn render_account_menu() -> Markup {
    html! {
        div class="menu-anchor" {
            button
                type="button"
                class="btn btn-sm"
                data-menu-toggle="account-menu"
                aria-haspopup="menu"
                aria-expanded="false"
                aria-controls="account-menu"
            {
                "Menu"
            }
            div id="account-menu" class="dropdown-menu" role="menu" hidden {
                a href="/settings" class="dropdown-menu-item" role="menuitem" { "Settings" }
                button type="button" class="dropdown-menu-item" role="menuitem" data-lock-vault data-menu-close {
                    "Lock Vault"
                }
                button type="button" class="dropdown-menu-item" role="menuitem" data-logout data-menu-close {
                    "Log Out"
                }
            }
        }
    }
}

fn render_new_subproject_modal(active: &DiscoveredProjectSummary) -> Markup {
    html! {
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

fn render_new_project_modal(ctx: &WebpageContext) -> Markup {
    html! {
        div
            id="new-project-modal"
            class="modal-backdrop"
            data-modal
            role="dialog"
            aria-modal="true"
            aria-labelledby="new-project-modal-title"
            hidden
        {
            div class="modal-dialog" {
                div class="modal-header" {
                    div class="modal-header-title" {
                        h2 id="new-project-modal-title" { "New Project" }
                    }
                    button type="button" class="modal-close-btn" data-close-modal aria-label="Close" {
                        "×"
                    }
                }
                form hx-post="/api/projects" hx-swap="none" {
                    div class="modal-body" {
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
                    }
                    div class="modal-footer" {
                        button type="button" class="btn" data-close-modal { "Cancel" }
                        button type="submit" class="btn btn-primary" { "Create Project" }
                    }
                }
            }
        }
    }
}

fn render_breadcrumbs(breadcrumbs: &[Breadcrumb]) -> Markup {
    html! {
        @if !breadcrumbs.is_empty() {
            nav class="breadcrumbs" aria-label="Breadcrumb" {
                @for (idx, crumb) in breadcrumbs.iter().enumerate() {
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
}

pub fn render_webpage(ctx: &WebpageContext, content: Markup) -> Markup {
    render_document(ctx, content, None, None, None)
}

pub fn render_webpage_with_aside(
    ctx: &WebpageContext,
    content: Markup,
    aside: Option<Markup>,
) -> Markup {
    render_document(ctx, content, aside, None, None)
}

/// `dialogs` are kept apart from the content, because they list other projects too.
pub fn render_webpage_with_dialogs(
    ctx: &WebpageContext,
    content: Markup,
    aside: Markup,
    dialogs: Markup,
) -> Markup {
    render_document(ctx, content, Some(aside), Some(dialogs), None)
}

/// For a page that already lists the issues of `project_id` itself.
pub fn render_webpage_without_banner_for(
    ctx: &WebpageContext,
    content: Markup,
    project_id: &str,
) -> Markup {
    render_document(ctx, content, None, None, Some(project_id))
}

fn render_document(
    ctx: &WebpageContext,
    content: Markup,
    aside: Option<Markup>,
    dialogs: Option<Markup>,
    listed_project_id: Option<&str>,
) -> Markup {
    let mut error_count = 0usize;
    let mut warning_count = 0usize;
    let mut banner_issues = Vec::new();
    for p in &ctx.projects {
        for issue in &p.issues {
            match issue.severity {
                IssueSeverity::Error => error_count += 1,
                IssueSeverity::Warning => warning_count += 1,
            }
            if listed_project_id != Some(p.id.as_str()) {
                banner_issues.push((p, issue));
            }
        }
    }

    let active_summary = ctx
        .active_project
        .as_deref()
        .and_then(|id| ctx.projects.iter().find(|p| p.id == id));

    let main = html! {
        @for notice in &ctx.notices {
            section class="health-banner" role="status" { (notice) }
        }
        @if !banner_issues.is_empty() {
            (health_banner(&banner_issues))
        }
        (render_search_banners(&ctx.search))
        (render_breadcrumbs(&ctx.breadcrumbs))
        (content)
    };

    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (ctx.page_title) " — Cowrite" }
                script { (PreEscaped(INLINE_SCRIPT)) }
                link rel="icon" type="image/svg+xml" href="/static/logo.svg";
                link rel="stylesheet" href="/static/app.css";
                @for href in &ctx.page_styles {
                    link rel="stylesheet" href=(href);
                }
                script src="/static/app.js" defer {}
                @for src in &ctx.page_scripts {
                    script src=(src) defer {}
                }
            }
            body data-revision=(ctx.revision) data-fixed-content[ctx.fixed_content] {
                div class="app-webpage" {
                    (render_topbar(error_count, warning_count, aside.is_some()))

                    div class="workspace-body" {
                        (render_sidebar(ctx))

                        main class="main-content" {
                            div class="floating-crumbs" {
                                div class="breadcrumbs" data-floating-crumbs hidden {}
                            }
                            (live_part("main", main))
                        }

                        @if let Some(aside) = aside {
                            (live_part("toc", aside))
                        }
                    }

                    @if let Some(dialogs) = dialogs {
                        (live_part("dialogs", dialogs))
                    }

                    (render_search_dialog(ctx))
                    (render_new_project_modal(ctx))
                    (login_dialog())
                    (lock_dialog())
                    // In the page from the start, so screen readers announce new messages.
                    div class="toast-container" role="alert" data-toasts {}

                    @if let Some(active) = active_summary {
                        (render_new_subproject_modal(active))
                    }
                }
            }
        }
    }
}
