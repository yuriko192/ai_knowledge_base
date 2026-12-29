//! The link of a document to its page, in the database of the project. Everything that shows the
//! content of a page is encrypted.

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{blocks::Block, client::RemoteFile, import::Context};
use crate::{
    auth::vault::VaultKey,
    db::utc_now_rfc3339,
    document::{parse_frontmatter, split_frontmatter},
    error::{EngineError, Result},
    history::blobs,
    path::RelPath,
};

const COMPRESSION_LEVEL: i32 = 3;

/// The content of a page at one time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub version: i64,
    pub title: String,
    pub changed_at: String,
    pub xhtml: String,
    /// The page as Markdown, with its files as `confluence:` links.
    pub body: String,
    pub blocks: Vec<Block>,
    pub context: Context,
    pub files: Vec<RemoteFile>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Base,
    Latest,
    Draft,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Latest => "latest",
            Self::Draft => "draft",
        }
    }
}

/// Which document an encrypted value belongs to, so that it cannot be moved to another one.
#[derive(Debug, Clone, Copy)]
pub struct Owner<'a> {
    pub project_id: &'a str,
    pub document_id: &'a str,
}

impl Owner<'_> {
    pub fn seal(&self, key: &VaultKey, kind: Kind, snapshot: &Snapshot) -> Result<Vec<u8>> {
        let json = serde_json::to_vec(snapshot).map_err(std::io::Error::other)?;
        let packed = zstd::encode_all(json.as_slice(), COMPRESSION_LEVEL)?;
        key.encrypt_bytes(&self.page_aad(kind), &packed)
    }

    /// `None` if the value is damaged, or belongs to another document or vault.
    pub fn open(&self, key: &VaultKey, kind: Kind, sealed: &[u8]) -> Option<Snapshot> {
        let packed = key.decrypt_bytes(&self.page_aad(kind), sealed)?;
        let json = zstd::decode_all(packed.as_slice()).ok()?;
        serde_json::from_slice(&json).ok()
    }

    fn page_aad(&self, kind: Kind) -> [&str; 4] {
        [
            "cowrite:v1:confluence_page",
            self.project_id,
            self.document_id,
            kind.name(),
        ]
    }

    fn file_aad<'b>(&'b self, attachment_id: &'b str, version: &'b str) -> [&'b str; 5] {
        [
            "cowrite:v1:confluence_file",
            self.project_id,
            self.document_id,
            attachment_id,
            version,
        ]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageRow {
    pub document_id: String,
    pub profile: String,
    pub page_id: String,
    pub page_url: String,
    pub space_key: String,
    /// `current`, or `draft` for a page that was never published.
    pub page_status: String,
    pub base_version: Option<i64>,
    pub base_enc: Option<Vec<u8>>,
    pub base_local_hash: Option<String>,
    /// Only set if the live page is not the baseline.
    pub latest_version: Option<i64>,
    pub latest_enc: Option<Vec<u8>>,
    pub drifted: bool,
    pub draft_enc: Option<Vec<u8>>,
    pub last_checked_at: Option<String>,
    pub last_synced_at: Option<String>,
    pub last_error: Option<String>,
}

pub const PAGE_COLUMNS: &str = "document_id, profile, page_id, page_url, space_key, page_status, \
                                base_version, base_enc, base_local_hash, latest_version, \
                                latest_enc, drifted, draft_enc, last_checked_at, last_synced_at, \
                                last_error, created_at, updated_at";
pub const FILE_COLUMNS: &str = "id, document_id, confluence_attachment_id, filename, mime_type, \
                                remote_version, payload_enc, created_at, updated_at";
pub const CARD_COLUMNS: &str = "url, payload_enc, fetched_at, created_at, updated_at";
pub const EVENT_COLUMNS: &str = "id, document_id, kind, remote_version, commit_hash, author_type, \
                                 author_name, created_at, updated_at";
pub const TOKEN_COLUMNS: &str = "token_mac, document_id, target_remote_version, payload_enc, \
                                 status, expires_at, created_at, updated_at";

fn row_to_page(row: &Row<'_>) -> rusqlite::Result<PageRow> {
    Ok(PageRow {
        document_id: row.get(0)?,
        profile: row.get(1)?,
        page_id: row.get(2)?,
        page_url: row.get(3)?,
        space_key: row.get(4)?,
        page_status: row.get(5)?,
        base_version: row.get(6)?,
        base_enc: row.get(7)?,
        base_local_hash: row.get(8)?,
        latest_version: row.get(9)?,
        latest_enc: row.get(10)?,
        drifted: row.get(11)?,
        draft_enc: row.get(12)?,
        last_checked_at: row.get(13)?,
        last_synced_at: row.get(14)?,
        last_error: row.get(15)?,
    })
}

pub fn page(conn: &Connection, document_id: &str) -> Result<Option<PageRow>> {
    let sql = format!("SELECT {PAGE_COLUMNS} FROM confluence_pages WHERE document_id = ?1");
    Ok(conn
        .query_row(&sql, [document_id], row_to_page)
        .optional()?)
}

pub fn pages(conn: &Connection) -> Result<Vec<PageRow>> {
    let sql = format!("SELECT {PAGE_COLUMNS} FROM confluence_pages ORDER BY document_id");
    let rows = conn
        .prepare(&sql)?
        .query_map([], row_to_page)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

pub fn rename_profile(conn: &Connection, previous: &str, name: &str) -> Result<()> {
    conn.execute(
        "UPDATE confluence_pages SET profile = ?2 WHERE profile = ?1",
        params![previous, name],
    )?;
    Ok(())
}

/// The path of the document that a page belongs to.
pub fn linked_document(conn: &Connection, page_id: &str) -> Result<Option<(String, String)>> {
    Ok(conn
        .query_row(
            "SELECT d.id, d.rel_path FROM confluence_pages p JOIN documents d ON d.id = p.document_id
             WHERE p.page_id = ?1",
            [page_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

pub fn save_page(conn: &Connection, page: &PageRow) -> Result<()> {
    if let Some((id, rel_path)) = linked_document(conn, &page.page_id)?
        && id != page.document_id
    {
        return Err(EngineError::AlreadyLinked(rel_path));
    }
    // A row whose document is gone would keep the page.
    conn.execute(
        "DELETE FROM confluence_pages WHERE page_id = ?1 AND document_id != ?2",
        params![page.page_id, page.document_id],
    )?;
    conn.execute(
        &format!(
            "INSERT INTO confluence_pages ({PAGE_COLUMNS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?17)
             ON CONFLICT(document_id) DO UPDATE SET
                 profile = excluded.profile, page_id = excluded.page_id,
                 page_url = excluded.page_url, space_key = excluded.space_key,
                 page_status = excluded.page_status, base_version = excluded.base_version,
                 base_enc = excluded.base_enc, base_local_hash = excluded.base_local_hash,
                 latest_version = excluded.latest_version, latest_enc = excluded.latest_enc,
                 drifted = excluded.drifted, draft_enc = excluded.draft_enc,
                 last_checked_at = excluded.last_checked_at,
                 last_synced_at = excluded.last_synced_at, last_error = excluded.last_error,
                 updated_at = excluded.updated_at"
        ),
        params![
            page.document_id,
            page.profile,
            page.page_id,
            page.page_url,
            page.space_key,
            page.page_status,
            page.base_version,
            page.base_enc,
            page.base_local_hash,
            page.latest_version,
            page.latest_enc,
            page.drifted,
            page.draft_enc,
            page.last_checked_at,
            page.last_synced_at,
            page.last_error,
            utc_now_rfc3339(),
        ],
    )?;
    Ok(())
}

/// Forgets everything about the page of a document, except what happened.
pub fn delete_page(conn: &Connection, document_id: &str) -> Result<()> {
    for table in ["confluence_pages", "confluence_attachments", "merge_tokens"] {
        conn.execute(
            &format!("DELETE FROM {table} WHERE document_id = ?1"),
            [document_id],
        )?;
    }
    Ok(())
}

pub struct Event<'a> {
    pub document_id: &'a str,
    /// `imported`, `published`, `resolved` or `unlinked`.
    pub kind: &'static str,
    pub remote_version: Option<i64>,
    pub commit_hash: Option<&'a str>,
    pub author_type: &'a str,
    pub author_name: &'a str,
}

pub fn record_event(conn: &Connection, event: &Event) -> Result<()> {
    conn.execute(
        &format!(
            "INSERT INTO confluence_events ({EVENT_COLUMNS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)"
        ),
        params![
            Uuid::new_v4().to_string(),
            event.document_id,
            event.kind,
            event.remote_version,
            event.commit_hash,
            event.author_type,
            event.author_name,
            utc_now_rfc3339(),
        ],
    )?;
    Ok(())
}

/// The bytes of a file that is not saved in the project.
pub fn cached_file(
    conn: &Connection,
    key: &VaultKey,
    owner: Owner,
    file: &RemoteFile,
) -> Result<Option<Vec<u8>>> {
    let sealed: Option<Vec<u8>> = conn
        .query_row(
            "SELECT payload_enc FROM confluence_attachments
             WHERE document_id = ?1 AND confluence_attachment_id = ?2 AND remote_version = ?3",
            params![owner.document_id, file.id, file.version],
            |row| row.get(0),
        )
        .optional()?;
    let version = file.version.to_string();
    Ok(sealed.and_then(|sealed| {
        let bytes = key.decrypt_bytes(&owner.file_aad(&file.id, &version), &sealed)?;
        Some(bytes.to_vec())
    }))
}

pub fn cache_file(
    conn: &Connection,
    key: &VaultKey,
    owner: Owner,
    file: &RemoteFile,
    bytes: &[u8],
) -> Result<()> {
    let version = file.version.to_string();
    let sealed = key.encrypt_bytes(&owner.file_aad(&file.id, &version), bytes)?;
    conn.execute(
        &format!(
            "INSERT OR REPLACE INTO confluence_attachments ({FILE_COLUMNS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)"
        ),
        params![
            Uuid::new_v4().to_string(),
            owner.document_id,
            file.id,
            file.filename,
            file.media_type,
            file.version,
            sealed,
            utc_now_rfc3339(),
        ],
    )?;
    Ok(())
}

/// Deletes the files of a document that no snapshot needs any more.
pub fn retain_files(conn: &Connection, document_id: &str, needed: &[RemoteFile]) -> Result<()> {
    let have: Vec<(String, String, i64)> = conn
        .prepare(
            "SELECT id, confluence_attachment_id, remote_version FROM confluence_attachments
             WHERE document_id = ?1",
        )?
        .query_map([document_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (id, attachment_id, version) in have {
        let is_needed = needed
            .iter()
            .any(|file| file.id == attachment_id && file.version == version);
        if !is_needed {
            conn.execute("DELETE FROM confluence_attachments WHERE id = ?1", [id])?;
        }
    }
    Ok(())
}

/// The state of a document that counts for its page. Tags and other frontmatter do not.
pub fn local_hash(raw: &str, rel_path: &str) -> Result<String> {
    let title = parse_frontmatter(raw, &RelPath::parse(rel_path)?)
        .title
        .unwrap_or_default();
    let (_, body) = split_frontmatter(raw);
    Ok(blobs::hash_bytes(
        format!("{title}\n{}", body.trim()).as_bytes(),
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncStatus {
    InSync,
    LocalAhead,
    Drifted,
    /// Both sides changed.
    Diverged,
    NeedsBaseline,
}

/// Works while the vault is locked.
pub fn status(page: Option<&PageRow>, local_hash: &str) -> SyncStatus {
    let Some(page) = page.filter(|page| page.base_enc.is_some()) else {
        return SyncStatus::NeedsBaseline;
    };
    let changed = page.base_local_hash.as_deref() != Some(local_hash);
    match (changed, page.drifted) {
        (false, false) => SyncStatus::InSync,
        (true, false) => SyncStatus::LocalAhead,
        (false, true) => SyncStatus::Drifted,
        (true, true) => SyncStatus::Diverged,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use super::*;
    use crate::db::open_project_db;

    const OWNER: Owner = Owner {
        project_id: "p",
        document_id: "d",
    };

    fn database() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let conn = open_project_db(dir.path()).unwrap();
        (dir, conn)
    }

    fn key(number: usize) -> VaultKey {
        static KEYS: OnceLock<[VaultKey; 2]> = OnceLock::new();
        let keys = KEYS.get_or_init(|| [(); 2].map(|()| VaultKey::generate().unwrap()));
        keys[number - 1].clone()
    }

    fn snapshot() -> Snapshot {
        Snapshot {
            version: 3,
            title: "T".into(),
            changed_at: "2026-12-28T00:00:00Z".into(),
            xhtml: "<p>secret text</p>".into(),
            body: "secret text".into(),
            blocks: Vec::new(),
            context: Context::default(),
            files: Vec::new(),
        }
    }

    fn row(document_id: &str, page_id: &str) -> PageRow {
        PageRow {
            document_id: document_id.into(),
            profile: "work".into(),
            page_id: page_id.into(),
            page_url: format!("https://acme.atlassian.net/wiki/spaces/E/pages/{page_id}"),
            space_key: "E".into(),
            page_status: "current".into(),
            base_version: Some(3),
            base_enc: Some(vec![1]),
            base_local_hash: Some("h".into()),
            latest_version: None,
            latest_enc: None,
            drifted: false,
            draft_enc: None,
            last_checked_at: None,
            last_synced_at: None,
            last_error: None,
        }
    }

    fn file(id: &str, version: i64) -> RemoteFile {
        RemoteFile {
            id: id.into(),
            filename: format!("{id}.png"),
            media_type: "image/png".into(),
            version,
            size: 3,
        }
    }

    #[test]
    fn a_snapshot_opens_only_for_its_document_kind_and_vault() {
        let sealed = OWNER.seal(&key(1), Kind::Base, &snapshot()).unwrap();
        assert_eq!(OWNER.open(&key(1), Kind::Base, &sealed), Some(snapshot()));
        assert!(!sealed.windows(6).any(|part| part == b"secret"));

        assert_eq!(OWNER.open(&key(2), Kind::Base, &sealed), None);
        assert_eq!(OWNER.open(&key(1), Kind::Latest, &sealed), None);
        for other in [
            Owner {
                document_id: "e",
                ..OWNER
            },
            Owner {
                project_id: "q",
                ..OWNER
            },
        ] {
            assert_eq!(other.open(&key(1), Kind::Base, &sealed), None);
        }
        let mut damaged = sealed.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert_eq!(OWNER.open(&key(1), Kind::Base, &damaged), None);
        assert_eq!(OWNER.open(&key(1), Kind::Base, &[]), None);
    }

    #[test]
    fn a_page_belongs_to_one_document() {
        let (_dir, conn) = database();
        save_page(&conn, &row("gone", "7")).unwrap();
        // `gone` has no document, so it does not keep the page.
        save_page(&conn, &row("a", "7")).unwrap();
        assert_eq!(page(&conn, "gone").unwrap(), None);
        assert_eq!(page(&conn, "a").unwrap(), Some(row("a", "7")));

        conn.execute(
            "INSERT INTO documents (id, rel_path, title, tags_json, blob_hash, created_at, updated_at)
             VALUES ('a', 'a.md', 'A', '[]', 'h', '', '')",
            [],
        )
        .unwrap();
        assert!(matches!(
            save_page(&conn, &row("b", "7")),
            Err(EngineError::AlreadyLinked(path)) if path == "a.md"
        ));
        let changed = PageRow {
            drifted: true,
            latest_version: Some(4),
            ..row("a", "7")
        };
        save_page(&conn, &changed).unwrap();
        assert_eq!(pages(&conn).unwrap(), [changed]);
    }

    #[test]
    fn deleting_a_page_keeps_what_happened() {
        let (_dir, conn) = database();
        save_page(&conn, &row("d", "7")).unwrap();
        cache_file(&conn, &key(1), OWNER, &file("f", 1), b"abc").unwrap();
        let event = Event {
            document_id: "d",
            kind: "imported",
            remote_version: Some(3),
            commit_hash: None,
            author_type: "user",
            author_name: "user",
        };
        record_event(&conn, &event).unwrap();
        delete_page(&conn, "d").unwrap();
        let count = |table: &str| -> i64 {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(count("confluence_pages"), 0);
        assert_eq!(count("confluence_attachments"), 0);
        assert_eq!(count("confluence_events"), 1);
    }

    #[test]
    fn files_are_encrypted_and_kept_while_they_are_needed() {
        let (_dir, conn) = database();
        for version in [1, 2] {
            cache_file(&conn, &key(1), OWNER, &file("f", version), b"picture").unwrap();
        }
        let raw: Vec<u8> = conn
            .query_row(
                "SELECT payload_enc FROM confluence_attachments LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!raw.windows(7).any(|part| part == b"picture"));
        let read = |version| cached_file(&conn, &key(1), OWNER, &file("f", version)).unwrap();
        assert_eq!(read(1).as_deref(), Some(&b"picture"[..]));
        retain_files(&conn, "d", &[file("f", 2)]).unwrap();
        assert_eq!(read(1), None);
        assert_eq!(read(2).as_deref(), Some(&b"picture"[..]));
        assert_eq!(
            cached_file(&conn, &key(2), OWNER, &file("f", 2)).unwrap(),
            None
        );
    }

    #[test]
    fn only_the_title_and_the_text_count_as_a_local_change() {
        let hash = |raw: &str| local_hash(raw, "a.md").unwrap();
        let first = hash("---\ntitle: T\ntags: [a]\n---\n\nbody\n");
        assert_eq!(first, hash("---\nid: 1\ntitle: T\n---\nbody"));
        assert_ne!(first, hash("---\ntitle: U\n---\nbody"));
        assert_ne!(first, hash("---\ntitle: T\n---\nother"));
    }

    #[test]
    fn the_status_comes_from_both_sides() {
        let base = row("d", "7");
        let drifted = PageRow {
            drifted: true,
            ..base.clone()
        };
        let lost = PageRow {
            base_enc: None,
            ..base.clone()
        };
        for (row, hash, expected) in [
            (Some(&base), "h", SyncStatus::InSync),
            (Some(&base), "x", SyncStatus::LocalAhead),
            (Some(&drifted), "h", SyncStatus::Drifted),
            (Some(&drifted), "x", SyncStatus::Diverged),
            (Some(&lost), "h", SyncStatus::NeedsBaseline),
            (None, "h", SyncStatus::NeedsBaseline),
        ] {
            assert_eq!(status(row, hash), expected);
        }
    }
}
