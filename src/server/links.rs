use crate::{
    discovery::DiscoveredProjectSummary,
    engine::KnowledgeEngine,
    markdown::{RenderedMarkdown, render_html_with_links, resolve_relative_link},
};

pub async fn render_document_html(
    engine: &KnowledgeEngine,
    project: &DiscoveredProjectSummary,
    doc_rel_path: &str,
    content: &str,
) -> RenderedMarkdown {
    // A failed listing only costs link rewriting, so the document still renders.
    let documents = engine
        .list_documents(&project.slug, None, true)
        .await
        .unwrap_or_default();

    render_html_with_links(content, |href| {
        let (target, suffix) = resolve_relative_link(doc_rel_path, href)?;
        if let Some(doc) = documents.iter().find(|doc| doc.rel_path == target) {
            return Some(format!("/projects/{}/doc/{}{suffix}", project.id, doc.id));
        }
        project
            .subprojects
            .iter()
            .any(|sub| sub.relative_path == target)
            .then(|| format!("/projects/{}/subprojects/{target}{suffix}", project.id))
    })
}
