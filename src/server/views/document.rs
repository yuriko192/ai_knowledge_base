use maud::{Markup, html};

use crate::{
    discovery::DiscoveredProjectSummary,
    document::DocumentWithContent,
    markdown::RenderedMarkdown,
    server::views::{
        components::{editor_mode_toolbar, render_preview_fragment},
        layout::{ShellContext, render_shell},
    },
};

pub fn render_document_view(
    shell: &ShellContext,
    project: &DiscoveredProjectSummary,
    doc: &DocumentWithContent,
    rendered: &RenderedMarkdown,
) -> Markup {
    let (dir_prefix, file_stem) = match doc.rel_path.rsplit_once('/') {
        Some((dir, file)) => (
            format!("{dir}/"),
            file.strip_suffix(".md")
                .or_else(|| file.strip_suffix(".MD"))
                .unwrap_or(file),
        ),
        None => (
            String::new(),
            doc.rel_path
                .strip_suffix(".md")
                .or_else(|| doc.rel_path.strip_suffix(".MD"))
                .unwrap_or(&doc.rel_path),
        ),
    };

    let content = html! {
        div class="page-header" {
            div {
                div class="doc-title-row" data-inline-rename-display {
                    h1 { (doc.title) }
                    button
                        type="button"
                        class="doc-rename-btn"
                        data-inline-rename-start
                        aria-label="Rename document"
                        title="Rename"
                    {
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
                form
                    class="doc-rename-form"
                    data-inline-rename-form
                    data-dir-prefix=(dir_prefix)
                    data-original-rel-path=(doc.rel_path)
                    hx-post=(format!("/api/projects/{}/documents/{}/move", project.id, doc.id))
                    hx-swap="none"
                    hidden
                {
                    input type="hidden" name="new_rel_path" data-inline-rename-rel-path value=(doc.rel_path);
                    div class="doc-rename-hint" {
                        "changing title from "
                        strong { (doc.title) }
                    }
                    div class="doc-rename-controls" {
                        input
                            type="text"
                            class="doc-rename-input"
                            data-inline-rename-input
                            value=(file_stem)
                            aria-label="New document name"
                            required;
                        button type="submit" class="btn btn-primary btn-sm" { "Save" }
                        button type="button" class="btn btn-sm" data-inline-rename-cancel { "Cancel" }
                    }
                    div class="form-error" data-form-error hidden {}
                }
                p class="page-subtitle" {
                    code class="mono" { (doc.rel_path) }
                }
                @if !doc.tags.is_empty() {
                    div class="tag-list" style="margin-top: 8px;" {
                        @for tag in &doc.tags {
                            span class="badge badge-neutral" { (tag) }
                        }
                    }
                }
            }
            div class="doc-header-side" {
                div class="page-actions" {
                    a href=(format!("/projects/{}/doc/{}/edit", project.id, doc.id)) class="btn btn-primary" { "Edit" }
                    button
                        type="button"
                        class="btn btn-danger"
                        hx-delete=(format!("/api/projects/{}/documents/{}", project.id, doc.id))
                        hx-confirm=(format!("Delete '{}' from disk and index?", doc.rel_path))
                        hx-swap="none"
                    {
                        "Delete"
                    }
                }
                div class="doc-updated-meta" {
                    "Updated "
                    time
                        data-relative-time
                        datetime=(doc.updated_at)
                        title=(doc.updated_at)
                    {
                        (doc.updated_at)
                    }
                }
            }
        }

        article class="doc-surface" {
            (render_preview_fragment(rendered))
        }
    };

    render_shell(shell, content)
}

pub fn render_document_edit(
    shell: &ShellContext,
    project: &DiscoveredProjectSummary,
    doc: &DocumentWithContent,
    rendered: &RenderedMarkdown,
) -> Markup {
    let view_url = format!("/projects/{}/doc/{}", project.id, doc.id);
    let content = html! {
        div class="page-header" {
            div {
                h1 { "Edit: " (doc.title) }
                p class="page-subtitle" {
                    code class="mono" { (doc.rel_path) }
                    span class="badge badge-neutral" { "Direct Live Edit" }
                }
            }
        }

        form
            class="editor-workspace form-stack"
            data-editor-workspace
            data-editor-mode="split"
            data-editor-form
            hx-put=(format!("/api/projects/{}/documents/{}", project.id, doc.id))
            hx-swap="none"
        {
            div class="form-error" data-form-error hidden {}
            (editor_mode_toolbar("Save", &view_url))

            div class="editor-panes" {
                div class="editor-input-pane" {
                    div class="pane-label" { "Markdown" }
                    textarea
                        class="editor-textarea"
                        name="content"
                        data-editor-input
                        hx-post="/api/preview"
                        hx-trigger="input changed delay:300ms, refresh-preview"
                        hx-target="#preview-pane"
                        hx-swap="innerHTML"
                        spellcheck="false"
                    {
                        (doc.content)
                    }
                }
                div class="editor-preview-pane" {
                    div class="pane-label" { "Preview" }
                    div id="preview-pane" class="editor-preview-content" {
                        (render_preview_fragment(rendered))
                    }
                }
            }
        }
    };

    render_shell(shell, content)
}

pub fn render_new_document(
    shell: &ShellContext,
    project: &DiscoveredProjectSummary,
    preselected_subproject: Option<&str>,
) -> Markup {
    let cancel_url = format!("/projects/{}", project.id);
    let content = html! {
        div class="page-header" {
            div {
                h1 { "New Document" }
                p class="page-subtitle" { "Creates a live .md file directly in " code class="mono" { (project.slug) } "." }
            }
        }

        form
            class="editor-workspace form-stack"
            data-editor-workspace
            data-editor-mode="split"
            data-editor-form
            data-doc-create-form
            hx-post=(format!("/api/projects/{}/documents", project.id))
            hx-swap="none"
        {
            div class="form-error" data-form-error hidden {}
            input type="hidden" name="rel_path" value="";

            div class="card form-row" {
                div class="form-field" {
                    label for="new-doc-subproject" { "Location" }
                    select id="new-doc-subproject" name="subproject_id" {
                        option value="" selected[preselected_subproject.is_none()] { (project.slug) " (root)" }
                        @for sub in &project.subprojects {
                            option
                                value=(sub.id)
                                selected[preselected_subproject == Some(sub.id.as_str())]
                            {
                                (sub.relative_path)
                            }
                        }
                    }
                }
                div class="form-field" {
                    label for="new-doc-filename" { "Filename" }
                    input
                        id="new-doc-filename"
                        name="filename"
                        type="text"
                        placeholder="architecture.md"
                        required;
                    small { "The .md extension is appended automatically if omitted." }
                }
            }

            (editor_mode_toolbar("Create Document", &cancel_url))

            div class="editor-panes" {
                div class="editor-input-pane" {
                    div class="pane-label" { "Markdown" }
                    textarea
                        class="editor-textarea"
                        name="content"
                        data-editor-input
                        hx-post="/api/preview"
                        hx-trigger="input changed delay:300ms, refresh-preview"
                        hx-target="#preview-pane"
                        hx-swap="innerHTML"
                        placeholder="# Document Title"
                        spellcheck="false"
                    {}
                }
                div class="editor-preview-pane" {
                    div class="pane-label" { "Preview" }
                    div id="preview-pane" class="editor-preview-content" {
                        div class="gfm-body" {
                            p style="color: var(--text-muted);" { "Live preview will appear here." }
                        }
                    }
                }
            }
        }
    };

    render_shell(shell, content)
}
