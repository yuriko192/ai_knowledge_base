//! Project history, commits, versions of a document and the side-by-side view.

use std::collections::{BTreeMap, BTreeSet};

use maud::{Markup, html};

use crate::{
    discovery::DiscoveredProjectSummary,
    document::DocumentWithContent,
    engine::{CommitDetail, FileChange, RevertFile, RevertPreview},
    history::{Commit, CommitPage, diff},
    markdown::RenderedMarkdown,
    server::{
        links::asset_url,
        views::{
            components::render_preview_fragment,
            icons,
            layout::{WebpageContext, render_webpage, render_webpage_with_aside},
        },
    },
};

pub struct ProjectHistoryFilter {
    pub subproject: String,
    pub author: String,
}

fn short(hash: &str) -> &str {
    hash.get(..8).unwrap_or(hash)
}

/// Who made a commit: in the UI, by an agent, or outside the app.
fn edit_type(commit: &Commit) -> Markup {
    let (class, label) = match commit.author_type.as_str() {
        "user" => ("badge badge-ui", "UI"),
        "agent" => ("badge badge-agent", "Agent"),
        "external_fs" => ("badge badge-external", "External"),
        "sync" => ("badge badge-neutral", "Confluence"),
        other => ("badge badge-neutral", other),
    };
    html! {
        span class=(class) { (label) }
        @if commit.author_type == "agent" {
            " " span class="author-name" { (commit.author_name) }
        }
    }
}

/// The tooltip of a button that is disabled because it would bring back what is there already.
const CURRENT_VERSION: &str = "This is the current version";

fn time(value: &str) -> Markup {
    html! { time data-relative-time datetime=(value) title=(value) { (value) } }
}

/// A diff with more rows than this is only shown when it is asked for.
const MAX_DIFF_ROWS: usize = 500;

/// A file that was only added to or only deleted from has one column.
pub fn render_diff(hunks: &[Vec<diff::Row>]) -> Markup {
    let cell = |cell: &Option<diff::Cell>, class: &str| {
        html! {
            td class="diff-number" { @if let Some(c) = cell { (c.number) } }
            td class=(if cell.is_some() { class } else { "diff-none" }) {
                @if let Some(c) = cell { (c.text) }
            }
        }
    };
    let only_new = hunks.iter().flatten().all(|row| row.old.is_none());
    let only_old = hunks.iter().flatten().all(|row| row.new.is_none());
    html! {
        @if hunks.is_empty() {
            p class="page-subtitle" { "Contents are identical" }
        }
        @for rows in hunks {
            table class="diff-table" {
                tbody {
                    @for row in rows {
                        tr {
                            @if !only_new {
                                (cell(&row.old, if row.changed { "diff-removed" } else { "diff-same" }))
                            }
                            @if !only_old {
                                (cell(&row.new, if row.changed { "diff-added" } else { "diff-same" }))
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Stands in for a diff that is not shown.
fn render_unloaded_diff(message: &str, open: &str) -> Markup {
    html! {
        table class="diff-table" {
            tbody {
                tr {
                    td class="diff-unloaded" {
                        (message) " "
                        a href=(open) { "Load file" }
                    }
                }
            }
        }
    }
}

fn change_title(file: &FileChange) -> Markup {
    let change = &file.change;
    html! {
        span class=(format!("badge change-{}", change.change_kind)) { (change.change_kind) }
        " "
        @if let Some(old) = &change.old_path {
            code class="mono" { (old) }
            " → "
        }
        code class="mono" { (change.path) }
    }
}

/// `question`, followed by a warning about the drafts that restoring removes.
fn restore_confirmation(question: &str, drafts: &[String]) -> String {
    let mut text = question.to_string();
    if !drafts.is_empty() {
        text.push_str(
            "\n\nRestoring removes the drafts of these documents. They cannot be restored:",
        );
        for path in drafts {
            text.push_str("\n- ");
            text.push_str(path);
        }
    }
    text
}

#[allow(clippy::too_many_arguments)]
pub fn render_history(
    webpage: &WebpageContext,
    project: &DiscoveredProjectSummary,
    document_id: &str,
    live: Option<&DocumentWithContent>,
    // Per commit, the drafts that restoring it removes.
    drafts: &BTreeMap<String, Vec<String>>,
    // The commits whose version has the text that the document has now.
    current: &BTreeSet<String>,
    commits: &CommitPage,
    comparing: bool,
    selected: Option<(&str, &str)>,
    comparison: Option<Result<Vec<Vec<diff::Row>>, String>>,
) -> Markup {
    let project_id = &project.id;
    let base = format!("/projects/{project_id}/doc/{document_id}/history");
    let restore = format!("/api/projects/{project_id}/documents/{document_id}/restore");
    let (from, to) = selected.unwrap_or_default();
    let content = html! {
        div class="page-header" {
            div {
                h1 { "History" }
                p class="page-subtitle" {
                    @match live {
                        Some(doc) => code class="mono" { (doc.rel_path) },
                        None => "This document was deleted.",
                    }
                }
            }
            div class="page-actions" {
                @if comparing {
                    a class="btn" href=(base) { "Cancel" }
                    button
                        type="submit"
                        class="btn btn-primary"
                        form="compare-form"
                        disabled[commits.commits.len() < 2]
                    { "Compare" }
                } @else {
                    a class="btn" href=(format!("{base}?compare=true")) { "Compare History" }
                }
            }
        }
        @if let Some(Err(message)) = &comparison {
            p class="form-error" role="alert" { "Invalid Comparison: " (message) }
        }
        form id="compare-form" class="card" method="get" action=(base) {
            @if comparing {
                input type="hidden" name="compare" value="true";
            }
            div class="history-scroll" {
                table class="data-table" {
                    thead {
                        tr {
                            @if comparing { th { "From" } th { "To" } }
                            th { "Version" } th { "Edit type" } th { "Time" } th {}
                        }
                    }
                    tbody {
                        @for (index, commit) in commits.commits.iter().enumerate() {
                            @let hash = &commit.hash;
                            @let lost = drafts.get(hash).map(Vec::as_slice).unwrap_or_default();
                            tr {
                                @if comparing {
                                    td { input type="radio" name="from" value=(hash) aria-label="From"
                                        checked[if from.is_empty() { index == 1 } else { from == hash }]; }
                                    td { input type="radio" name="to" value=(hash) aria-label="To"
                                        checked[if to.is_empty() { index == 0 } else { to == hash }]; }
                                }
                                td {
                                    a href=(format!("{base}/{hash}")) { (commit.summary) }
                                    " "
                                    a class="mono page-subtitle" href=(format!("/projects/{project_id}/commits/{hash}")) { (short(hash)) }
                                }
                                td { (edit_type(commit)) }
                                td { (time(&commit.created_at)) }
                                td {
                                    button
                                        type="button"
                                        class="btn btn-sm"
                                        disabled[current.contains(hash)]
                                        title=[current.contains(hash).then_some(CURRENT_VERSION)]
                                        hx-post=(restore)
                                        hx-vals=(serde_json::json!({
                                            "commit_hash": hash,
                                            "expected_hash": live.map(|d| d.hash.as_str()).unwrap_or_default(),
                                            "discard_drafts": lost.join("\n"),
                                        }).to_string())
                                        hx-params="commit_hash,expected_hash,discard_drafts"
                                        hx-confirm=(restore_confirmation(&format!("Restore the version from {}? The current version stays in the history.", short(hash)), lost))
                                        data-confirm-title="Restore version"
                                        data-confirm-ok="Restore"
                                        hx-swap="none"
                                    { "Restore This Version" }
                                }
                            }
                        }
                    }
                }
            }
            div class="form-actions" {
                @if let Some(cursor) = &commits.next_cursor {
                    @let mode = if comparing { "&compare=true" } else { "" };
                    a class="btn" href=(format!("{base}?cursor={cursor}{mode}")) { "Older" }
                }
            }
        }
        @if let Some(Ok(hunks)) = &comparison {
            section class="card" {
                h2 class="section-title" { "Comparison of " (short(from)) " and " (short(to)) }
                (render_diff(hunks))
            }
        }
        (confirm_dialog())
    };
    render_webpage(webpage, content)
}

#[allow(clippy::too_many_arguments)]
pub fn render_version(
    webpage: &WebpageContext,
    project: &DiscoveredProjectSummary,
    document_id: &str,
    commit: &str,
    path: &str,
    live: Option<&DocumentWithContent>,
    rendered: &RenderedMarkdown,
    drafts: &[String],
    current: bool,
) -> Markup {
    let project_id = &project.id;
    let content = html! {
        div class="page-header" {
            div {
                h1 { "Version " (short(commit)) }
                p class="page-subtitle" { code class="mono" { (path) } }
            }
            div class="page-actions" {
                a class="btn" href=(format!("/projects/{project_id}/doc/{document_id}/history")) { "All Versions" }
                button
                    type="button"
                    class="btn btn-primary"
                    disabled[current]
                    title=[current.then_some(CURRENT_VERSION)]
                    hx-post=(format!("/api/projects/{project_id}/documents/{document_id}/restore"))
                    hx-vals=(serde_json::json!({
                        "commit_hash": commit,
                        "expected_hash": live.map(|d| d.hash.as_str()).unwrap_or_default(),
                        "discard_drafts": drafts.join("\n"),
                    }).to_string())
                    hx-confirm=(restore_confirmation("Restore this version? The current version stays in the history.", drafts))
                    data-confirm-title="Restore version"
                    data-confirm-ok="Restore"
                    hx-swap="none"
                { "Restore This Version" }
            }
        }
        article class="doc-surface" {
            (render_preview_fragment(rendered))
        }
        (confirm_dialog())
    };
    render_webpage(webpage, content)
}

pub fn render_project_history(
    webpage: &WebpageContext,
    project: &DiscoveredProjectSummary,
    filter: &ProjectHistoryFilter,
    entries: &[CommitDetail],
    next_cursor: Option<&str>,
    lost_history: bool,
) -> Markup {
    let project_id = &project.id;
    let base = format!("/projects/{project_id}/history");
    let older = next_cursor.map(|cursor| {
        format!(
            "{base}?subproject={}&author={}&cursor={cursor}",
            filter.subproject, filter.author
        )
    });
    let content = html! {
        div class="page-header" {
            div {
                h1 { "History" }
                p class="page-subtitle" { "Every change of " (project.name) }
            }
        }
        form class="card activity-filters" method="get" action=(base) {
            label {
                "Subproject "
                select name="subproject" {
                    option value="" { "All" }
                    @for sub in &project.subprojects {
                        option value=(sub.id) selected[filter.subproject == sub.id] { (sub.relative_path) }
                    }
                }
            }
            label {
                "Edit type "
                select name="author" {
                    @for (value, label) in [("", "All"), ("user", "UI"), ("agent", "Agent"), ("external_fs", "External")] {
                        option value=(value) selected[filter.author == value] { (label) }
                    }
                }
            }
            button type="submit" class="btn btn-sm" { "Filter" }
        }
        section class="card" {
            @if entries.is_empty() {
                p { "No commits match." }
            } @else {
                ul class="commit-list" {
                    @for entry in entries {
                        @let commit = &entry.commit;
                        li {
                            div class="commit-head" {
                                a href=(format!("/projects/{project_id}/commits/{}", commit.hash)) { strong { (commit.summary) } }
                                " "
                                code class="mono" { (short(&commit.hash)) }
                                " "
                                (edit_type(commit))
                            }
                            div class="page-subtitle" { (time(&commit.created_at)) }
                            ul class="commit-files" {
                                @for file in entry.changes.iter().take(10) {
                                    li { (change_title(file)) }
                                }
                                @if entry.changes.len() > 10 {
                                    li { "and " (entry.changes.len() - 10) " more" }
                                }
                            }
                        }
                    }
                }
            }
            @if let Some(older) = &older {
                a class="btn" href=(older) { "Older" }
            }
            @if lost_history {
                p class="page-subtitle" { "Older history was lost in a database repair." }
            }
        }
    };
    render_webpage(webpage, content)
}

fn is_image(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [
        ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".avif", ".bmp",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn format_size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}

/// Before and after, or the one size of a file that was added or deleted.
fn size_label(old: Option<u64>, new: Option<u64>) -> String {
    let sizes: Vec<String> = [old, new].into_iter().flatten().map(format_size).collect();
    if sizes.is_empty() {
        "Size unknown".to_string()
    } else {
        sizes.join(" → ")
    }
}

fn file_anchor(index: usize) -> String {
    format!("file-{index}")
}

/// The right sidebar that jumps to a file of the commit.
fn render_file_nav(changes: &[FileChange]) -> Markup {
    html! {
        aside id="toc-sidebar" class="toc-sidebar" aria-labelledby="toc-title" {
            div class="toc-inner" {
                h2 id="toc-title" class="toc-title" { "Files" }
                nav aria-labelledby="toc-title" {
                    ul class="toc-list" {
                        @for (index, file) in changes.iter().enumerate() {
                            li style="--toc-depth: 0" {
                                a class="file-jump" href=(format!("#{}", file_anchor(index))) data-file-jump {
                                    span title=(file.change.change_kind) {
                                        (icons::change_kind(&file.change.change_kind))
                                    }
                                    span class="file-jump-names" {
                                        @if let Some(old) = &file.change.old_path {
                                            span { (old) }
                                        }
                                        span { (file.change.path) }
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

#[allow(clippy::too_many_arguments)]
fn render_file(
    anchor: &str,
    project_id: &str,
    detail: &CommitDetail,
    file: &FileChange,
    base: Option<&str>,
    opened: Option<&str>,
    // The URL that loads a diff, up to its `open` parameter.
    page: &str,
    hashes: &BTreeMap<String, String>,
    drafts: &BTreeMap<String, Vec<String>>,
) -> Markup {
    let change = &file.change;
    let commit = &detail.commit.hash;
    let asset = change.path.starts_with("_assets/");
    let old_commit = base.or(detail.commit.parents.first().map(String::as_str));
    // A rename that left the content as it was has nothing to compare.
    let only_renamed = change.old_path.is_some() && change.old_blob_hash == change.new_blob_hash;
    let open = format!(
        "{page}open={}#{anchor}",
        change
            .path
            .replace('%', "%25")
            .replace('&', "%26")
            .replace('#', "%23")
            .replace('+', "%2B")
    );
    let head = html! {
        span class="commit-file-title" { (change_title(file)) }
        @if let Some(id) = &change.document_id {
            @let current = change.new_blob_hash.is_some() && change.new_blob_hash.as_ref() == hashes.get(id);
            @let lost = drafts.get(id).map(Vec::as_slice).unwrap_or_default();
            button
                type="button"
                class="btn btn-sm"
                disabled[current]
                title=[current.then_some(CURRENT_VERSION)]
                hx-post=(format!("/api/projects/{project_id}/documents/{id}/restore"))
                hx-vals=(serde_json::json!({
                    "commit_hash": commit,
                    "expected_hash": hashes.get(id).map(String::as_str).unwrap_or_default(),
                    "discard_drafts": lost.join("\n"),
                }).to_string())
                hx-confirm=(restore_confirmation("Restore this file to its version of this commit?", lost))
                data-confirm-title="Restore file"
                data-confirm-ok="Restore"
                hx-swap="none"
            { "Restore This File" }
        }
    };
    let body = html! {
        @if asset && is_image(&change.path) {
            div class="diff-images" {
                @if let (Some(_), Some(old)) = (&change.old_blob_hash, old_commit) {
                    img src=[asset_url(project_id, change.old_path.as_deref().unwrap_or(&change.path), Some(old))] alt="Before";
                }
                @if change.new_blob_hash.is_some() {
                    img src=[asset_url(project_id, &change.path, Some(commit))] alt="After";
                }
            }
        } @else if asset {
            p class="page-subtitle" { (size_label(file.old_size, file.new_size)) }
        } @else if let Some(message) = &file.error {
            p class="form-error" { (message) }
        } @else if let Some(hunks) = &file.diff {
            @if opened != Some(change.path.as_str())
                && hunks.iter().map(Vec::len).sum::<usize>() > MAX_DIFF_ROWS
            {
                (render_unloaded_diff("Change is too large.", &open))
            } @else {
                (render_diff(hunks))
            }
        } @else {
            (render_unloaded_diff("Change is not loaded.", &open))
        }
    };
    html! {
        section id=(anchor) class="card commit-file" {
            @if only_renamed {
                div class="commit-file-head" { (head) }
            } @else {
                details class="commit-file-details" open {
                    summary class="commit-file-head" { (head) }
                    div class="commit-file-body" { (body) }
                }
            }
        }
    }
}

/// The page that shows a file of the revert: the live file, or for one that is gone the version
/// that comes back.
fn revert_file_url(project_id: &str, commit: &str, file: &RevertFile) -> Option<String> {
    let returns = matches!(file.action, "created again" | "restored");
    match &file.document_id {
        Some(id) if returns => Some(format!("/projects/{project_id}/doc/{id}/history/{commit}")),
        Some(id) => Some(format!("/projects/{project_id}/doc/{id}")),
        None => asset_url(project_id, &file.path, returns.then_some(commit)),
    }
}

/// What the revert changes.
fn render_revert_impact(project_id: &str, commit: &str, preview: &RevertPreview) -> Markup {
    html! {
        section class="card" {
            h2 class="section-title" { "Revert impact" }
            p {
                (preview.changed) " documents are changed, " (preview.moved) " moved back, "
                (preview.created) " created again and " (preview.deleted)
                " deleted. The newer commits stay in the history."
            }
            @if !preview.files.is_empty() {
                div {
                    strong { "Files that are reverted:" }
                    ul class="confirm-list" {
                        @for file in &preview.files {
                            li {
                                a href=[revert_file_url(project_id, commit, file)] target="_blank" {
                                    (file.path)
                                }
                                " (" (file.action) ")"
                            }
                        }
                    }
                }
            }
            @if !preview.drafts.is_empty() {
                div class="confirm-warning" {
                    strong { "Reverting removes these drafts. They cannot be restored:" }
                    ul class="confirm-list" {
                        @for draft in &preview.drafts {
                            li {
                                a href=(format!("/projects/{project_id}/drafts/{}/edit", draft.draft_id)) target="_blank" {
                                    (draft.path)
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Cancel and the button that does the revert.
fn render_revert_actions(
    project_id: &str,
    commit: &str,
    head: &str,
    preview: Option<&RevertPreview>,
) -> Markup {
    html! {
        div class="page-actions" {
            a class="btn" href=(format!("/projects/{project_id}/commits/{commit}")) { "Cancel" }
            @if let Some(preview) = preview {
                button
                    type="button"
                    class="btn btn-danger"
                    hx-post=(format!("/api/projects/{project_id}/commits/{commit}/revert"))
                    hx-vals=(serde_json::json!({
                        "expected_commit_hash": head,
                        "discard_drafts": preview.drafts.iter().map(|d| d.path.as_str()).collect::<Vec<_>>().join("\n"),
                    }).to_string())
                    hx-disabled-elt="this"
                    hx-swap="none"
                { "Revert to This Commit" }
            }
        }
    }
}

/// The comparison of the current state with the one that a revert brings back.
pub fn render_revert(
    webpage: &WebpageContext,
    project: &DiscoveredProjectSummary,
    // The changes from the current state to the commit.
    detail: &CommitDetail,
    opened: Option<&str>,
    preview: &Result<RevertPreview, String>,
) -> Markup {
    let project_id = &project.id;
    let commit = &detail.commit;
    let hash = &commit.hash;
    let page = format!("/projects/{project_id}/commits/{hash}/revert?");
    let content = html! {
        div class="page-header" {
            div {
                h1 { "Revert to " (short(hash)) }
                p class="page-subtitle" {
                    (commit.summary) " " (edit_type(commit)) (time(&commit.created_at))
                }
            }
            (render_revert_actions(project_id, hash, &detail.head, preview.as_ref().ok().filter(|_| !detail.is_head)))
        }
        @if detail.is_head {
            p { "This is the current state. There is nothing to revert." }
        } @else {
            @match preview {
                Ok(preview) => (render_revert_impact(project_id, hash, preview)),
                Err(message) => p class="form-error" role="alert" { (message) },
            }
        }
        @for (index, file) in detail.changes.iter().enumerate() {
            (render_file(&file_anchor(index), project_id, detail, file, Some(&detail.head), opened, &page, &BTreeMap::new(), &BTreeMap::new()))
        }
    };
    let nav = (!detail.changes.is_empty()).then(|| render_file_nav(&detail.changes));
    render_webpage_with_aside(webpage, content, nav)
}

/// Replaces the browser's confirm popup. `app.ts` fills it from the button that asks.
fn confirm_dialog() -> Markup {
    html! {
        dialog class="modal-dialog confirm-dialog" data-confirm-dialog aria-labelledby="confirm-dialog-title" {
            div class="modal-header" {
                div class="modal-header-title" {
                    h2 id="confirm-dialog-title" data-confirm-heading {}
                }
            }
            div class="modal-body" {
                p data-confirm-message {}
                div class="form-error" role="alert" data-form-error hidden {}
            }
            form method="dialog" class="modal-footer" {
                button type="submit" class="btn" autofocus { "Cancel" }
                button type="button" class="btn" data-confirm-accept {}
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_commit(
    webpage: &WebpageContext,
    project: &DiscoveredProjectSummary,
    detail: &CommitDetail,
    base: Option<&str>,
    opened: Option<&str>,
    hashes: &BTreeMap<String, String>,
    drafts: &BTreeMap<String, Vec<String>>,
) -> Markup {
    let project_id = &project.id;
    let commit = &detail.commit;
    let hash = &commit.hash;
    let page = format!(
        "/projects/{project_id}/commits/{hash}?base={}&",
        base.unwrap_or_default()
    );
    let content = html! {
        div class="page-header" {
            div {
                h1 { (commit.summary) }
                p class="page-subtitle" {
                    code class="mono" { (short(hash)) } (edit_type(commit)) (time(&commit.created_at))
                }
            }
            div class="page-actions" {
                @if detail.is_head {
                    button type="button" class="btn btn-danger" disabled title=(CURRENT_VERSION) {
                        "Revert to This Commit"
                    }
                } @else {
                    a class="btn btn-danger" href=(format!("/projects/{project_id}/commits/{hash}/revert")) {
                        "Revert to This Commit"
                    }
                }
            }
        }
        @if !detail.is_head {
            p class="page-subtitle" {
                @if base.is_some() {
                    a href=(format!("/projects/{project_id}/commits/{hash}")) { "Show the changes of this commit" }
                } @else {
                    a href=(format!("/projects/{project_id}/commits/{}?base={hash}", detail.head)) {
                        "Compare with the current state"
                    }
                }
            }
        }
        @if detail.changes.is_empty() {
            p { "No files differ." }
        }
        @for (index, file) in detail.changes.iter().enumerate() {
            (render_file(&file_anchor(index), project_id, detail, file, base, opened, &page, hashes, drafts))
        }
        (confirm_dialog())
    };
    let nav = (!detail.changes.is_empty()).then(|| render_file_nav(&detail.changes));
    render_webpage_with_aside(webpage, content, nav)
}
