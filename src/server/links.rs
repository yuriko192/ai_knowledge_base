use crate::{
    discovery::DiscoveredProjectSummary,
    engine::KnowledgeEngine,
    markdown::{RenderContext, RenderedMarkdown, render_html_with, resolve_relative_link},
    path::RESERVED_ASSETS_DIR,
};

pub(crate) fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The URL of a file in `_assets/`, from the history if a commit is given.
pub fn asset_url(project_id: &str, rel_path: &str, commit: Option<&str>) -> Option<String> {
    let inside = rel_path
        .strip_prefix(RESERVED_ASSETS_DIR)?
        .strip_prefix('/')?;
    let query = commit.map_or_else(String::new, |c| format!("?commit={c}"));
    Some(format!(
        "/projects/{project_id}/assets/{}{query}",
        encode_path(inside)
    ))
}

pub async fn render_document_html(
    engine: &KnowledgeEngine,
    project: &DiscoveredProjectSummary,
    doc_rel_path: &str,
    content: &str,
    commit: Option<&str>,
) -> RenderedMarkdown {
    // A failed listing only costs link rewriting, so the document still renders.
    let documents = engine
        .list_documents(&project.slug, None, true)
        .await
        .unwrap_or_default();
    let project_id = &project.id;
    let asset = |href: &str| {
        let (target, _) = resolve_relative_link(doc_rel_path, href)?;
        asset_url(project_id, &target, commit)
    };

    let link = |href: &str| {
        if let Some(url) = asset(href) {
            return Some(url);
        }
        let (target, suffix) = resolve_relative_link(doc_rel_path, href)?;
        if let Some(doc) = documents.iter().find(|doc| doc.rel_path == target) {
            let doc_id = &doc.id;
            return Some(format!("/projects/{project_id}/doc/{doc_id}{suffix}"));
        }
        project
            .subprojects
            .iter()
            .find(|sub| sub.relative_path == target)
            .map(|sub| {
                let sub_id = &sub.id;
                format!("/projects/{project_id}/subprojects/{sub_id}{suffix}")
            })
    };

    // Before the context, which is not `Send` and so cannot live across an await.
    let jira_site = engine.jira_site(&project.slug).await;
    let context = RenderContext {
        rewrite_link: Some(&link),
        rewrite_image: Some(&asset),
        jira_site,
    };
    render_html_with(content, &context)
}
