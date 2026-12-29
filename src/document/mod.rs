pub mod changes;
pub(crate) mod document;
pub mod edit;
mod frontmatter;

pub use document::{
    DocumentRecord, DocumentWithContent, DocumentWriteResult, create_document, delete_document,
    get_document_record, list_documents, move_document, read_document, relocation, rename_document,
    resolve_document_row, sync_document, update_document,
};
pub use frontmatter::{
    ParsedFrontmatter, compute_blob_hash, frontmatter_text, has_frontmatter_field,
    normalize_newlines, parse_frontmatter, remove_frontmatter_fields, set_frontmatter_field,
    split_frontmatter,
};
