//! Rows, file types, ownership and cleanup of attachments.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use uuid::Uuid;

use crate::{
    attachment::links::linked_assets,
    db::utc_now_rfc3339,
    error::{EngineError, Result},
    history::blobs,
    path::RESERVED_ASSETS_DIR,
};

pub const MAX_ATTACHMENT_BYTES: u64 = 50 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct Attachment {
    pub id: String,
    pub document_id: Option<String>,
    pub draft_id: Option<String>,
    pub rel_path: String,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub blob_hash: String,
}

const COLUMNS: &str =
    "id, document_id, draft_id, rel_path, filename, mime_type, size_bytes, blob_hash";

fn row_to_attachment(row: &Row<'_>) -> rusqlite::Result<Attachment> {
    Ok(Attachment {
        id: row.get(0)?,
        document_id: row.get(1)?,
        draft_id: row.get(2)?,
        rel_path: row.get(3)?,
        filename: row.get(4)?,
        mime_type: row.get(5)?,
        size_bytes: row.get(6)?,
        blob_hash: row.get(7)?,
    })
}

pub fn list(conn: &Connection) -> Result<Vec<Attachment>> {
    let rows = conn
        .prepare(&format!(
            "SELECT {COLUMNS} FROM attachments ORDER BY rel_path"
        ))?
        .query_map([], row_to_attachment)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

pub fn find(conn: &Connection, rel_path: &str) -> Result<Option<Attachment>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM attachments WHERE rel_path = ?1"),
            [rel_path],
            row_to_attachment,
        )
        .optional()?)
}

pub fn insert(conn: &Connection, attachment: &Attachment) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO attachments (id, document_id, draft_id, rel_path, filename,
             mime_type, size_bytes, blob_hash, created_at, updated_at,
             confluence_attachment_id, confluence_version, confluence_blob_hash)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9,
             (SELECT confluence_attachment_id FROM attachments WHERE id = ?1),
             (SELECT confluence_version FROM attachments WHERE id = ?1),
             (SELECT confluence_blob_hash FROM attachments WHERE id = ?1))",
        params![
            attachment.id,
            attachment.document_id,
            attachment.draft_id,
            attachment.rel_path,
            attachment.filename,
            attachment.mime_type,
            attachment.size_bytes,
            attachment.blob_hash,
            utc_now_rfc3339()
        ],
    )?;
    Ok(())
}

/// Remembers that the page of a document has this file with its current bytes.
pub fn set_confluence_file(
    conn: &Connection,
    rel_path: &str,
    attachment_id: &str,
    version: i64,
) -> Result<()> {
    conn.execute(
        "UPDATE attachments SET confluence_attachment_id = ?2, confluence_version = ?3,
             confluence_blob_hash = blob_hash
         WHERE rel_path = ?1",
        params![rel_path, attachment_id, version],
    )?;
    Ok(())
}

pub fn delete_row(conn: &Connection, id: &str) -> Result<()> {
    conn.execute("DELETE FROM attachments WHERE id = ?1", [id])?;
    Ok(())
}

/// The file of an attachment path. Rejects anything outside `_assets/`, hidden parts and symlinks.
pub fn asset_path(project_root: &Path, rel_path: &str) -> Result<PathBuf> {
    let invalid = || EngineError::InvalidPath(format!("'{rel_path}' is not a path in _assets"));
    let mut segments = rel_path.split('/');
    if segments.next() != Some(RESERVED_ASSETS_DIR) || !rel_path.contains('/') {
        return Err(invalid());
    }
    let mut path = project_root.join(RESERVED_ASSETS_DIR);
    let is_link =
        |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    if is_link(&path) {
        return Err(invalid());
    }
    for segment in segments {
        if segment.is_empty() || segment.starts_with('.') || segment.contains(['\\', '\0']) {
            return Err(invalid());
        }
        path.push(segment);
        if is_link(&path) {
            return Err(invalid());
        }
    }
    Ok(path)
}

/// The bytes of a file in `_assets/`, or `None` if it cannot be read.
pub fn read_asset(project_root: &Path, rel_path: &str) -> Option<Vec<u8>> {
    let path = asset_path(project_root, rel_path).ok()?;
    if !std::fs::symlink_metadata(&path)
        .is_ok_and(|m| m.is_file() && m.len() <= MAX_ATTACHMENT_BYTES)
    {
        return None;
    }
    std::fs::read(path).ok()
}

/// Recognizes common formats by their first bytes, and others by their extension.
pub fn mime_type(head: &[u8], filename: &str) -> &'static str {
    let magic: [(&[u8], &str); 6] = [
        (b"\x89PNG", "image/png"),
        (b"\xff\xd8\xff", "image/jpeg"),
        (b"GIF87a", "image/gif"),
        (b"GIF89a", "image/gif"),
        (b"%PDF", "application/pdf"),
        (b"PK\x03\x04", "application/zip"),
    ];
    if let Some((_, mime)) = magic.iter().find(|(magic, _)| head.starts_with(magic)) {
        return mime;
    }
    if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP") {
        return "image/webp";
    }
    let extension = filename
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "svg" => "image/svg+xml",
        "txt" | "log" => "text/plain; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        "json" => "application/json",
        "xml" => "application/xml",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    }
}

/// A name that needs no escaping in a link.
pub fn safe_name(name: &str) -> String {
    const MAX_BYTES: usize = 100;
    let replaced: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let name = replaced.trim_start_matches('.');
    let name = if name.len() <= MAX_BYTES {
        name.to_string()
    } else {
        let (stem, extension) = match name.rsplit_once('.') {
            Some((stem, ext)) if ext.len() < 20 => (stem, format!(".{ext}")),
            _ => (name, String::new()),
        };
        let keep = stem.floor_char_boundary(MAX_BYTES - extension.len());
        format!("{}{extension}", &stem[..keep])
    };
    if name.is_empty() {
        "file".to_string()
    } else {
        name
    }
}

/// A short ID that no attachment has used, so that a restored version never finds another file at
/// its path.
pub fn new_rel_path(conn: &Connection, folder: &str, filename: &str) -> Result<String> {
    loop {
        let short = &Uuid::new_v4().simple().to_string()[..8];
        let rel_path = format!("{RESERVED_ASSETS_DIR}/{folder}/{short}-{filename}");
        let used: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM attachments WHERE rel_path = ?1)
                 OR EXISTS (SELECT 1 FROM commit_changes WHERE path = ?1)",
            [&rel_path],
            |row| row.get(0),
        )?;
        if !used {
            return Ok(rel_path);
        }
    }
}

/// Makes every file that a live document links to live: files of drafts, and files added by hand.
/// `links` maps each path to the document that links it.
pub fn adopt(
    project_root: &Path,
    conn: &Connection,
    links: &BTreeMap<String, String>,
) -> Result<()> {
    for (rel_path, document_id) in links {
        let row = find(conn, rel_path)?;
        if row.as_ref().is_some_and(|a| a.draft_id.is_none()) {
            continue;
        }
        let Some(bytes) = read_asset(project_root, rel_path) else {
            continue;
        };
        let blob_hash = blobs::put_file(conn, &bytes)?;
        let filename = row.as_ref().map_or_else(
            || rel_path.rsplit('/').next().unwrap_or(rel_path).to_string(),
            |a| a.filename.clone(),
        );
        insert(
            conn,
            &Attachment {
                id: row.map_or_else(|| Uuid::new_v4().to_string(), |a| a.id),
                document_id: Some(document_id.clone()),
                draft_id: None,
                rel_path: rel_path.clone(),
                mime_type: mime_type(&bytes, &filename).to_string(),
                filename,
                size_bytes: bytes.len() as i64,
                blob_hash,
            },
        )?;
    }
    Ok(())
}

struct AllLinks {
    /// The attachments that live documents link to.
    live: BTreeSet<String>,
    /// The attachments that drafts link to, with the ID of the draft.
    drafts: BTreeMap<String, String>,
    /// Set if the file of a document is missing. It may have been moved outside the app, and then
    /// it still uses its live files.
    incomplete: bool,
}

fn all_links(project_root: &Path, conn: &Connection) -> Result<AllLinks> {
    let documents: Vec<String> = conn
        .prepare("SELECT rel_path FROM documents")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut live = BTreeSet::new();
    let mut incomplete = false;
    for rel_path in documents {
        let path = project_root.join(&rel_path);
        match std::fs::read_to_string(&path) {
            Ok(content) => live.extend(linked_assets(&content, &rel_path)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => incomplete = true,
            // A document that cannot be read might link to any file.
            Err(err) => return Err(EngineError::io_path(path.display().to_string(), err)),
        }
    }
    let mut drafts = BTreeMap::new();
    let mut statement = conn.prepare("SELECT draft_id, rel_path, content FROM document_drafts")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let (draft_id, rel_path, content): (String, String, String) =
            (row.get(0)?, row.get(1)?, row.get(2)?);
        for link in linked_assets(&content, &rel_path) {
            drafts.insert(link, draft_id.clone());
        }
    }
    Ok(AllLinks {
        live,
        drafts,
        incomplete,
    })
}

/// Forgets the candidates that nothing links to anymore, and returns their paths. The caller
/// removes the files after the transaction.
pub fn release(
    project_root: &Path,
    conn: &Connection,
    candidates: &BTreeSet<String>,
) -> Result<Vec<String>> {
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let links = match all_links(project_root, conn) {
        Ok(links) => links,
        Err(err) => {
            tracing::warn!(error = %err, "keeping unused attachments");
            return Ok(Vec::new());
        }
    };
    let mut released = Vec::new();
    for rel_path in candidates {
        let Some(attachment) = find(conn, rel_path)? else {
            continue;
        };
        let is_live = attachment.draft_id.is_none();
        if links.live.contains(rel_path) || (is_live && links.incomplete) {
            continue;
        }
        if let Some(draft_id) = links.drafts.get(rel_path) {
            if !is_live {
                conn.execute(
                    "UPDATE attachments SET draft_id = ?1, updated_at = ?2 WHERE id = ?3",
                    params![draft_id, utc_now_rfc3339(), attachment.id],
                )?;
            }
            continue;
        }
        delete_row(conn, &attachment.id)?;
        released.push(rel_path.clone());
    }
    Ok(released)
}

/// A failure leaves nothing worse than an unused file.
pub fn remove_files(project_root: &Path, released: &[String]) {
    for rel_path in released {
        let result = asset_path(project_root, rel_path).and_then(|path| {
            std::fs::remove_file(&path)
                .map_err(|e| EngineError::io_path(path.display().to_string(), e))?;
            // Only removes the folder of the document once it is empty.
            if let Some(folder) = path.parent() {
                let _ = std::fs::remove_dir(folder);
            }
            Ok(())
        });
        if let Err(err) = result {
            tracing::warn!(path = %rel_path, error = %err, "could not remove an unused attachment");
        }
    }
}

/// The files that belong to a draft, and the ones its text links to.
pub fn files_of_draft(
    conn: &Connection,
    draft_id: &str,
    content: &str,
    rel_path: &str,
) -> Result<BTreeSet<String>> {
    let mut out: BTreeSet<String> = linked_assets(content, rel_path).into_iter().collect();
    let owned: Vec<String> = conn
        .prepare("SELECT rel_path FROM attachments WHERE draft_id = ?1")?
        .query_map([draft_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    out.extend(owned);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_need_no_escaping_in_a_link() {
        for (name, expected) in [
            ("flow.png", "flow.png"),
            ("my file (1).png", "my-file--1-.png"),
            ("../../etc/passwd", "-..-etc-passwd"),
            ("a\\b%c#d?.txt", "a-b-c-d-.txt"),
            ("..hidden", "hidden"),
            ("überblick.md", "überblick.md"),
            ("...", "file"),
            ("", "file"),
        ] {
            assert_eq!(safe_name(name), expected);
        }
        let long = safe_name(&format!("{}.jpeg", "é".repeat(200)));
        assert!(long.len() <= 100 && long.ends_with(".jpeg"), "{long}");
        assert_eq!(safe_name(&"a".repeat(300)).len(), 100);
    }

    #[test]
    fn the_first_bytes_win_over_the_extension() {
        for (head, name, expected) in [
            (b"\x89PNG\r\n".as_slice(), "a.html", "image/png"),
            (b"\xff\xd8\xff\xe0", "a", "image/jpeg"),
            (b"GIF89a", "a.txt", "image/gif"),
            (b"RIFF\x00\x00\x00\x00WEBP", "a.png", "image/webp"),
            (b"%PDF-1.7", "a.png", "application/pdf"),
            (b"PK\x03\x04", "a.docx", "application/zip"),
            (b"<svg/>", "a.SVG", "image/svg+xml"),
            (b"<html>", "a.html", "text/html; charset=utf-8"),
            (b"", "unknown", "application/octet-stream"),
            (b"MZ", "a.exe", "application/octet-stream"),
        ] {
            assert_eq!(mime_type(head, name), expected, "{name}");
        }
    }

    #[test]
    fn only_visible_paths_inside_assets_are_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(
            asset_path(root, "_assets/a/x.png").unwrap(),
            root.join("_assets/a/x.png")
        );
        for bad in [
            "a.md",
            "_assets",
            "_assets/",
            "_assets/../a.md",
            "_assets/./a",
            "_assets//a",
            "_assets/.upload-x",
            "_assets/a\\b",
            "_assetsx/a",
            "/_assets/a",
        ] {
            assert!(asset_path(root, bad).is_err(), "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_does_not_lead_out_of_assets() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("_assets")).unwrap();
        std::fs::write(root.join("secret"), "x").unwrap();
        std::os::unix::fs::symlink(root.join("secret"), root.join("_assets/link")).unwrap();
        std::os::unix::fs::symlink(root, root.join("_assets/dir")).unwrap();
        for path in ["_assets/link", "_assets/dir/secret"] {
            assert!(asset_path(root, path).is_err());
            assert!(read_asset(root, path).is_none());
        }
    }
}
