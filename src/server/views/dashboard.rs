use maud::{Markup, html};

use crate::{
    discovery::ProjectHealth,
    server::views::layout::{ShellContext, render_shell},
};

pub fn render_dashboard(shell: &ShellContext) -> Markup {
    let content = html! {
        div class="page-header" {
            div {
                h1 { "Projects" }
                p class="page-subtitle" { "Browse, organize, and edit local-first Markdown knowledge bases." }
            }
            div class="page-actions" {
                button type="button" class="btn btn-primary" data-toggle-target="new-project-panel" { "+ New Project" }
            }
        }

        @if shell.projects.is_empty() {
            div class="card empty-state dashboard-empty-state" {
                h2 { "No projects discovered yet" }
                p { "Create your first project to initialize its config.yaml and SQLite index database." }
                button type="button" class="btn btn-primary" data-toggle-target="new-project-panel" { "Create First Project" }
            }
        } @else {
            div class="card-grid" {
                @for p in &shell.projects {
                    @let project_id = &p.id;
                    a href=(format!("/projects/{project_id}")) class="card project-card" {
                        div class="project-card-header" {
                            div {
                                h2 { (p.name) }
                                div class="project-card-slug" { (p.slug) }
                            }
                            @match p.health {
                                ProjectHealth::Healthy => {}
                                ProjectHealth::Warning => span class="badge badge-warning" { "Warning" },
                                ProjectHealth::Error => span class="badge badge-error" { "Error" },
                            }
                        }
                        div class="project-card-meta" {
                            @if !p.subprojects.is_empty() {
                                span { (p.subprojects.len()) " subproject(s)" }
                            }
                            span { (p.document_count) " document(s)" }
                        }
                        @if !p.issues.is_empty() {
                            div class="project-card-meta" {
                                span class="badge badge-neutral" { (p.issues.len()) " diagnostic(s)" }
                            }
                        }
                    }
                }
            }
        }
    };

    render_shell(shell, content)
}
