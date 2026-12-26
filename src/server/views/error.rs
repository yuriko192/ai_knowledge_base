use maud::{Markup, html};

use crate::{
    error::EngineError,
    server::views::layout::{ShellContext, render_shell},
};

pub fn render_error_page(shell: &ShellContext, err: &EngineError) -> Markup {
    let status = err.status_code();
    let content = html! {
        div class="card empty-state" {
            span class="badge badge-error" { (status.as_u16()) " " (err.code()) }
            h2 style="margin-top: 12px;" { (status.canonical_reason().unwrap_or("Error")) }
            p { (err.to_string()) }
            a href="/" class="btn btn-primary" { "Back to Projects" }
        }
    };

    render_shell(shell, content)
}
