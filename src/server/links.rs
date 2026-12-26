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
        let project_id = &project.id;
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
    })
}
