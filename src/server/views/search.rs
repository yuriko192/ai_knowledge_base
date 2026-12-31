use std::collections::HashMap;

use maud::{Markup, html};

use crate::{
    engine::{GrepResponse, IndexStatus, SearchBanners, SearchResponse, SemanticState},
    search::query::Fragment,
    server::views::{confluence::drift_mark, layout::WebpageContext},
};

pub struct Hit<'a> {
    pub project_id: &'a str,
    pub document_id: &'a str,
    pub project_name: Option<&'a str>,
}

/// The subproject of the page, also for a document inside one.
fn page_subproject(ctx: &WebpageContext) -> Option<&str> {
    if let Some(id) = &ctx.active_subproject_id {
        return Some(id);
    }
    let project = ctx.active_project.as_ref()?;
    let document = ctx.active_doc_id.as_ref()?;
    ctx.project_docs
        .get(project)?
        .iter()
        .find(|d| &d.id == document)?
        .subproject_id
        .as_deref()
}

pub fn render_search_dialog(ctx: &WebpageContext) -> Markup {
    let subproject = page_subproject(ctx);
    html! {
        dialog class="search-dialog" data-search-dialog aria-label="Search" {
            form
                class="search-form"
                data-search-form
                hx-get="/api/search"
                hx-target="#search-results"
                hx-trigger="input changed delay:200ms from:#search-query, change from:#search-scope, change from:#search-mode, search-again"
                hx-sync="this:replace"
            {
                input
                    id="search-query"
                    name="query"
                    type="search"
                    maxlength="500"
                    placeholder="Search"
                    autocomplete="off"
                    aria-label="Search query"
                    aria-controls="search-results";
                div class="search-options" {
                    select id="search-scope" name="scope" aria-label="Scope" {
                        @if subproject.is_some() {
                            option value="subproject" { "This subproject" }
                        }
                        @if ctx.active_project.is_some() {
                            option value="project" selected { "This project" }
                        }
                        option value="all" selected[ctx.active_project.is_none()] { "All projects" }
                    }
                    select id="search-mode" name="mode" aria-label="Mode" {
                        option value="hybrid" { "Hybrid" }
                        option value="keyword" { "Keyword" }
                        option value="semantic" { "Semantic" }
                        option value="exact" { "Exact text" }
                    }
                }
                @if let Some(project) = &ctx.active_project {
                    input type="hidden" name="project" value=(project);
                }
                @if let Some(subproject) = subproject {
                    input type="hidden" name="subproject" value=(subproject);
                }
                small class="search-help" {
                    "Filter with " code { "tag:api" } ", " code { "path:billing-service/" }
                    " and " code { "synced:yes" } " for documents with a Confluence page."
                }
            }
            div id="search-results" class="search-results" {}
        }
    }
}

fn link(hit: &Hit, heading_id: Option<&str>) -> String {
    let base = format!("/projects/{}/doc/{}", hit.project_id, hit.document_id);
    match heading_id {
        Some(heading) => format!("{base}#{heading}"),
        None => base,
    }
}

fn result_item(
    hit: &Hit,
    title: &str,
    path: &str,
    heading_path: &str,
    heading_id: Option<&str>,
    snippet: &[Fragment],
    has_drift: bool,
) -> Markup {
    html! {
        a class="search-hit" href=(link(hit, heading_id)) data-search-hit {
            span class="search-hit-title" { (title) @if has_drift { " " (drift_mark()) } }
            span class="search-hit-path" {
                @if let Some(project) = hit.project_name {
                    (project) " · "
                }
                (path)
            }
            @if !heading_path.is_empty() {
                span class="search-hit-heading" { (heading_path) }
            }
            span class="search-hit-snippet" {
                @for fragment in snippet {
                    @if fragment.highlight {
                        mark { (fragment.text) }
                    } @else {
                        (fragment.text)
                    }
                }
            }
        }
    }
}

pub fn render_results(
    response: &SearchResponse,
    names: &HashMap<String, String>,
    asked: bool,
) -> Markup {
    let mut notes = Vec::new();
    let semantic = &response.semantic;
    match semantic.state {
        SemanticState::Loading => {
            notes.push("Loading the model…".to_string());
            notes.extend(semantic.reason.clone());
        }
        SemanticState::Unavailable => notes.push(format!(
            "Semantic search is not available: {}",
            semantic.reason.as_deref().unwrap_or_default()
        )),
        SemanticState::Used => notes.extend(semantic.reason.clone()),
        SemanticState::Off => {}
    }
    if response.waiting_documents > 0 {
        notes.push(format!(
            "{} documents are not indexed yet.",
            response.waiting_documents
        ));
    }
    if response.waiting_sections > 0 && semantic.state != SemanticState::Off {
        notes.push(format!(
            "{} sections are found only by keyword until their embeddings are ready.",
            response.waiting_sections
        ));
    }
    html! {
        @for result in &response.results {
            (result_item(
                &Hit {
                    project_id: &result.project_id,
                    document_id: &result.document_id,
                    project_name: names.get(&result.project_id).map(String::as_str),
                },
                &result.title,
                &result.rel_path,
                &result.heading_path,
                result.heading_id.as_deref(),
                &result.snippet,
                result.confluence_drift,
            ))
        }
        @if asked && response.results.is_empty() && semantic.state != SemanticState::Loading {
            p class="search-empty" { "No results." }
        }
        @if !notes.is_empty() {
            p class="search-state" role="status" data-search-retry[semantic.state == SemanticState::Loading] {
                (notes.join(" "))
            }
        }
    }
}

/// Highlights the text that was searched for, without regard to case.
fn highlighted(text: &str, query: &str) -> Vec<Fragment> {
    let mut fragments = Vec::new();
    let mut push = |text: &str, highlight: bool| {
        if !text.is_empty() {
            fragments.push(Fragment {
                text: text.to_string(),
                highlight,
            });
        }
    };
    let mut last = 0;
    if let Ok(regex) = crate::search::grep::pattern(&regex::escape(query), true) {
        for found in regex.find_iter(text) {
            push(&text[last..found.start()], false);
            push(found.as_str(), true);
            last = found.end();
        }
    }
    push(&text[last..], false);
    fragments
}

pub fn render_matches(response: &GrepResponse, hits: &[Hit], query: &str) -> Markup {
    let mut notes = Vec::new();
    if response.more {
        notes.push("Only the first matching lines are shown.".to_string());
    }
    if response.skipped > 0 {
        notes.push(format!("{} files could not be read.", response.skipped));
    }
    html! {
        @for (found, hit) in response.matches.iter().zip(hits) {
            (result_item(
                hit,
                &found.title,
                &format!("{}:{}", found.rel_path, found.line),
                &found.heading_path,
                found.heading_id.as_deref(),
                &highlighted(&found.text, query),
                found.confluence_drift,
            ))
        }
        @if !query.trim().is_empty() && response.matches.is_empty() {
            p class="search-empty" { "No results." }
        }
        @if !notes.is_empty() {
            p class="search-state" role="status" { (notes.join(" ")) }
        }
    }
}

fn grouped(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

pub(super) fn reindex_button(project_id: &str) -> Markup {
    let values = serde_json::json!({ "project": project_id }).to_string();
    html! {
        button
            type="button"
            class="btn btn-sm"
            hx-post="/api/search/reindex"
            hx-vals=(values)
            hx-swap="none"
        {
            "Reindex"
        }
    }
}

/// Refreshes itself while sections wait. The page revision would reload every open page instead.
pub fn render_status(projects: &[IndexStatus]) -> Markup {
    let waiting = projects.iter().any(|p| p.waiting > 0 && !p.needs_reindex);
    html! {
        div
            id="search-status"
            hx-get=[waiting.then_some("/api/search/status")]
            hx-trigger=[waiting.then_some("every 5s")]
            hx-swap=[waiting.then_some("outerHTML")]
        {
            @if projects.is_empty() {
                p { "No projects yet." }
            } @else {
                table class="profile-table" {
                    thead {
                        tr {
                            th { "Project" } th { "Model" } th { "Address" } th { "Documents" }
                            th { "Embedded" } th { "Failed" } th { "Problem" }
                        }
                    }
                    tbody {
                        @for p in projects {
                            tr {
                                td { (p.name) }
                                td { (p.model) }
                                td { (p.base_url) }
                                td { (grouped(p.documents)) }
                                td { (grouped(p.embedded)) " of " (grouped(p.sections)) }
                                td { (grouped(p.failed)) }
                                td {
                                    @if p.needs_reindex {
                                        "The model changed. " (reindex_button(&p.project_id))
                                    } @else {
                                        (p.problem.as_deref().unwrap_or_default())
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

pub fn render_search_banners(banners: &SearchBanners) -> Markup {
    let urls: Vec<&str> = banners
        .disconnected
        .iter()
        .map(|d| d.url.as_str())
        .collect();
    let keys: Vec<&str> = banners
        .disconnected
        .iter()
        .map(|d| d.key.as_str())
        .collect();
    html! {
        @if !urls.is_empty() {
            section class="health-banner search-banner" role="status" data-ollama-banner=(keys.join(" ")) {
                span {
                    "Ollama is not connected (" (urls.join(", "))
                    "). Search works by keyword and exact text only."
                }
                button type="button" class="modal-close-btn" data-dismiss-ollama aria-label="Close" { "×" }
            }
        }
        @for mismatch in &banners.reindex {
            section class="health-banner has-errors search-banner" role="alert" {
                span {
                    "Project " (mismatch.name) ": the embedding model changed from " (mismatch.old)
                    " to " (mismatch.new) ". Reindex to use semantic search."
                }
                (reindex_button(&mismatch.project_id))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{DisconnectedOllama, ModelMismatch, SemanticInfo};

    #[test]
    fn numbers_are_grouped() {
        for (number, text) in [
            (0, "0"),
            (999, "999"),
            (1204, "1,204"),
            (1234567, "1,234,567"),
        ] {
            assert_eq!(grouped(number), text);
        }
    }

    #[test]
    fn exact_matches_are_highlighted_without_regard_to_case() {
        let parts = |text: &str, query: &str| -> Vec<(String, bool)> {
            let fragments = highlighted(text, query);
            fragments
                .into_iter()
                .map(|f| (f.text, f.highlight))
                .collect()
        };
        let part = |text: &str, highlight| (text.to_string(), highlight);
        assert_eq!(
            parts("a.b A.B axb", "a.b"),
            [
                part("a.b", true),
                part(" ", false),
                part("A.B", true),
                part(" axb", false)
            ]
        );
        assert_eq!(parts("none", "x"), [part("none", false)]);
    }

    #[test]
    fn the_state_line_appears_only_with_something_to_say() {
        let html = |state, reason: Option<&str>, documents, sections| {
            let response = SearchResponse {
                results: Vec::new(),
                semantic: SemanticInfo {
                    state,
                    reason: reason.map(str::to_string),
                },
                waiting_documents: documents,
                waiting_sections: sections,
            };
            render_results(&response, &HashMap::new(), true).into_string()
        };
        assert!(!html(SemanticState::Used, None, 0, 0).contains("search-state"));
        assert!(!html(SemanticState::Off, None, 0, 5).contains("search-state"));
        assert!(html(SemanticState::Used, Some("why"), 0, 0).contains(">why<"));
        let waiting = html(SemanticState::Used, None, 2, 3);
        assert!(waiting.contains("2 documents are not") && waiting.contains("3 sections are"));
        let loading = html(SemanticState::Loading, None, 0, 0);
        assert!(loading.contains("data-search-retry") && !loading.contains("No results."));
        let unavailable = html(SemanticState::Unavailable, Some("why"), 0, 0);
        assert!(unavailable.contains("not available: why"));
        assert!(!unavailable.contains("data-search-retry"));
    }

    fn status(waiting: usize, needs_reindex: bool) -> String {
        let project = IndexStatus {
            project_id: "id".to_string(),
            name: "<b>".to_string(),
            model: "m".to_string(),
            base_url: "http://x".to_string(),
            documents: 1,
            sections: 1204,
            embedded: 812,
            waiting,
            failed: 0,
            needs_reindex,
            problem: None,
        };
        render_status(&[project]).into_string()
    }

    #[test]
    fn the_state_of_the_index_refreshes_only_while_sections_wait() {
        assert!(status(1, false).contains("every 5s"));
        assert!(!status(0, false).contains("every 5s"));
        assert!(!status(1, true).contains("every 5s"));
        assert!(status(0, false).contains("812 of 1,204"));
        assert!(status(0, false).contains("&lt;b&gt;"));
        assert!(status(0, true).contains("/api/search/reindex"));
        assert!(!status(0, false).contains("/api/search/reindex"));
    }

    #[test]
    fn one_banner_lists_every_lost_address_and_each_project_has_its_own() {
        assert_eq!(
            render_search_banners(&SearchBanners::default()).into_string(),
            ""
        );
        let lost = |url: &str, key: &str| DisconnectedOllama {
            url: url.to_string(),
            key: key.to_string(),
        };
        let changed = |name: &str| ModelMismatch {
            project_id: name.to_string(),
            name: name.to_string(),
            old: "m1".to_string(),
            new: "m2".to_string(),
        };
        let banners = SearchBanners {
            disconnected: vec![lost("http://a", "s-1"), lost("http://b", "s-2")],
            reindex: vec![changed("One"), changed("Two")],
        };
        let html = render_search_banners(&banners).into_string();
        assert!(html.contains("data-ollama-banner=\"s-1 s-2\""), "{html}");
        assert!(html.contains("(http://a, http://b)"), "{html}");
        assert_eq!(html.matches("data-dismiss-ollama").count(), 1);
        assert_eq!(html.matches("changed from m1 to m2").count(), 2);
        assert_eq!(html.matches("/api/search/reindex").count(), 2);
    }
}
