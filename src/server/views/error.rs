use maud::{Markup, html};

use crate::{
    error::EngineError,
    server::views::layout::{WebpageContext, render_webpage},
};

pub fn render_error_page(webpage: &WebpageContext, err: &EngineError) -> Markup {
    render_error_card(webpage, err, None)
}

pub fn render_missing_document_page(
    webpage: &WebpageContext,
    err: &EngineError,
    project_id: &str,
    doc_id: &str,
    rel_path: &str,
) -> Markup {
    let delete = html! {
        button
            type="button"
            class="btn btn-danger"
            style="margin-left: 8px;"
            hx-delete=(format!("/api/projects/{project_id}/documents/{doc_id}"))
            hx-confirm=(format!("'{rel_path}' is not on disk. Remove it from the index?"))
            hx-swap="none"
        {
            "Delete"
        }
    };
    render_error_card(webpage, err, Some(delete))
}

fn render_error_card(
    webpage: &WebpageContext,
    err: &EngineError,
    action: Option<Markup>,
) -> Markup {
    let status = err.status_code();
    let content = html! {
        div class="card empty-state" {
            span class="badge badge-error" { (status.as_u16()) " " (err.code()) }
            h2 style="margin-top: 12px;" { (status.canonical_reason().unwrap_or("Error")) }
            p { (err.to_string()) }
            a href="/" class="btn btn-primary" { "Back to Projects" }
            @if let Some(action) = action { (action) }
        }
    };

    render_webpage(webpage, content)
}
