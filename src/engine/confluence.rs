//! Importing pages, linking documents to them, and noticing changes in Confluence. Requests are
//! made without any lock of the project, which is only taken to store the result.

mod cards;
mod merge;
mod publish;
#[cfg(test)]
mod tests;
mod tokens;

pub use crate::confluence::store::SyncStatus;
pub use merge::{ChangeReview, FileView, LinkReview, PageView, Settled};
pub use publish::{NewPage, PublishPreview, PublishRequest};
pub use tokens::{AgentDrift, MergeToken, MergeTokenState};

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    sync::{Arc, Mutex, OnceLock, PoisonError},
};

use rusqlite::{Connection, params};
use serde::Serialize;
use tokio::{sync::Semaphore, task::JoinSet};
use uuid::Uuid;

use super::{KnowledgeEngine, check_expected, settings::credentials, with_db};
use crate::{
    attachment::{
        self,
        links::{link_to, linked_assets},
    },
    auth::vault::VaultKey,
    confluence::{
        client::{Access, ConfluenceClient, PARALLEL_REQUESTS, Page, RemoteFile, http_client},
        import::{Context, Report, page_key, references, to_cfm},
        links::{Names, file_url, page_url, remote_names},
        storage,
        store::{self, Event, Kind, Owner, PageRow, Snapshot, local_hash},
        url::{self, PageUrl},
    },
    db::utc_now_rfc3339,
    discovery::ProjectHandle,
    document::{
        DocumentWriteResult,
        changes::{self, AssetWrite, Change, Extra},
        document::file_stem_from_title,
        parse_frontmatter, remove_frontmatter_fields, resolve_document_row, set_frontmatter_field,
        split_frontmatter, sync_document,
    },
    error::{EngineError, Result},
    history::{CommitInfo, blobs},
    path::RelPath,
};

/// What connects a document to its page. Unlinking removes these fields.
pub const LINK_FIELDS: [&str; 5] = [
    "confluence_url",
    "confluence_page_id",
    "confluence_profile",
    "space_key",
    "confluence_width",
];

#[derive(Default)]
pub(super) struct ConfluenceState {
    http: OnceLock<reqwest::Client>,
    slots: Mutex<HashMap<String, Arc<Semaphore>>>,
    /// Profiles that Confluence rejected. Repeated failed logins can block an account, so they
    /// wait for a change or a test by the user.
    rejected: Mutex<BTreeSet<String>>,
    /// Only one check of all pages runs at a time.
    pub(super) checking: tokio::sync::Mutex<()>,
}

impl ConfluenceState {
    /// Lets a profile be used again.
    pub(super) fn forget(&self, profile: &str) {
        self.rejected
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(profile);
    }

    fn is_rejected(&self, profile: &str) -> bool {
        self.rejected
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(profile)
    }

    fn slots(&self, profile: &str) -> Arc<Semaphore> {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        let new = || Arc::new(Semaphore::new(PARALLEL_REQUESTS));
        Arc::clone(slots.entry(profile.to_string()).or_insert_with(new))
    }
}

/// Who connects a document. An agent can only keep the text of the document.
#[derive(Clone, Copy)]
enum Linker<'a> {
    User(LinkMode),
    Agent(&'a str),
}

/// A page as it is now, converted.
pub(super) struct Loaded {
    pub page: Page,
    pub space_key: String,
    pub is_full_width: bool,
    pub snapshot: Snapshot,
    pub report: Report,
}

/// What the import dialog shows before anything is written.
#[derive(Debug, Clone, Serialize)]
pub struct PagePreview {
    pub profile: String,
    pub page_id: String,
    pub title: String,
    pub space_key: String,
    pub version: i64,
    pub changed_at: String,
    pub filename: String,
    /// How often each macro or element stays XML.
    pub kept: BTreeMap<String, usize>,
    /// The start of each block that is kept as XML because its text would change.
    pub failed: Vec<String>,
    /// Files that are too large, or that the page names but does not have.
    pub skipped: Vec<String>,
    /// The path of the document that already belongs to this page.
    pub linked_to: Option<String>,
}

/// What linking does with the text of the document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkMode {
    ReplaceWithPage,
    KeepDocument,
}

/// The link of a document, as its page and the tools show it.
#[derive(Debug, Clone, Serialize)]
pub struct SyncState {
    pub document_id: String,
    pub title: String,
    pub rel_path: String,
    pub status: SyncStatus,
    pub profile: String,
    pub page_id: String,
    pub page_url: String,
    pub page_status: String,
    pub base_version: Option<i64>,
    /// Only set while the page differs from the baseline.
    pub remote_version: Option<i64>,
    pub has_remote_draft: bool,
    pub last_checked_at: Option<String>,
    pub last_synced_at: Option<String>,
    pub last_error: Option<String>,
    /// Another document that the page belongs to.
    pub linked_to: Option<String>,
}

/// The bytes of the files of a page by ID. `None` for a file that stays in Confluence.
pub(super) type Files = BTreeMap<String, Option<Vec<u8>>>;

/// The names of the files that a page uses.
pub(super) fn used_files(xhtml: &str) -> Result<BTreeSet<String>> {
    let nodes = storage::parse(xhtml)?;
    Ok(storage::descendants(&nodes)
        .into_iter()
        .filter(|element| element.name == "ri:attachment" && element.elements().next().is_none())
        .filter_map(|element| element.attribute("ri:filename").map(str::to_string))
        .collect())
}

/// The document that a page belongs to. A file that does not name the page any more, for example
/// after restoring an old version, does not keep it.
fn owner_of_page(
    root: &Path,
    conn: &Connection,
    page_id: &str,
) -> Result<Option<(String, String)>> {
    let owner = store::linked_document(conn, page_id)?;
    Ok(owner.filter(|(_, rel_path)| names_page(root, rel_path, page_id)))
}

/// An unreadable file counts as linked, so that its baseline is not lost.
fn names_page(root: &Path, rel_path: &str, page_id: &str) -> bool {
    let (Ok(content), Ok(rel)) = (
        std::fs::read_to_string(root.join(rel_path)),
        RelPath::parse(rel_path),
    ) else {
        return true;
    };
    parse_frontmatter(&content, &rel)
        .confluence_page_id
        .as_deref()
        == Some(page_id)
}

/// Makes a page free for `document_id`, or says which document has it.
fn claim_page(
    root: &Path,
    conn: &Connection,
    page_id: &str,
    document_id: Option<&str>,
) -> Result<()> {
    let Some((owner, rel_path)) = store::linked_document(conn, page_id)? else {
        return Ok(());
    };
    if document_id == Some(owner.as_str()) {
        return Ok(());
    }
    if names_page(root, &rel_path, page_id) {
        return Err(EngineError::AlreadyLinked(rel_path));
    }
    store::delete_page(conn, &owner)
}

pub(super) fn is_readable_here(file: &RemoteFile) -> bool {
    file.size <= attachment::MAX_ATTACHMENT_BYTES
}

/// The paths of the documents that belong to pages, by the address of the page.
fn linked_pages(conn: &Connection) -> Result<BTreeMap<String, String>> {
    let rows = conn
        .prepare(
            "SELECT p.page_url, d.rel_path FROM confluence_pages p
             JOIN documents d ON d.id = p.document_id",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// The files of a page that the document already has with the bytes of Confluence.
fn saved_files(
    conn: &Connection,
    document_id: &str,
    files: &[RemoteFile],
) -> Result<BTreeMap<String, String>> {
    let mut saved = BTreeMap::new();
    let mut statement = conn.prepare(
        "SELECT rel_path FROM attachments
         WHERE document_id = ?1 AND confluence_attachment_id = ?2 AND confluence_version = ?3
             AND confluence_blob_hash = blob_hash AND draft_id IS NULL",
    )?;
    for file in files {
        let mut rows = statement.query(params![document_id, file.id, file.version])?;
        if let Some(row) = rows.next()? {
            saved.insert(file.id.clone(), row.get(0)?);
        }
    }
    Ok(saved)
}

/// How the pages, and the files that are not saved here, are called in a document.
fn names_for(
    conn: &Connection,
    page_id: &str,
    rel_path: &str,
    snapshot: &Snapshot,
) -> Result<Names> {
    let files = used_files(&snapshot.xhtml)?
        .into_iter()
        .filter(|name| {
            let mut files = snapshot.files.iter();
            !files.any(|file| file.filename == *name && is_readable_here(file))
        })
        .map(|name| {
            let url = file_url(&snapshot.context.site, page_id, &name);
            (name, url)
        })
        .collect();
    Ok(Names {
        document: rel_path.to_string(),
        files,
        pages: linked_pages(conn)?,
    })
}

/// The document that a snapshot is written into.
#[derive(Clone, Copy)]
pub(super) struct Target<'a> {
    pub owner: Owner<'a>,
    pub page_id: &'a str,
    pub rel_path: &'a str,
    /// Its text now, or an empty one for a new document.
    pub content: &'a str,
}

/// How a page is written in a document, with the files that this needs.
pub(super) struct Placed {
    pub names: Names,
    pub assets: Vec<AssetWrite>,
    /// Path, ID and version of every file that is the one in Confluence.
    pub marks: Vec<(String, String, i64)>,
}

/// A file that is not in `files` and not saved yet keeps its `confluence:` link. `wanted` are the
/// names of the files to write.
pub(super) fn place(
    conn: &Connection,
    key: &VaultKey,
    target: Target,
    snapshot: &Snapshot,
    mut files: Files,
    wanted: &[String],
) -> Result<Placed> {
    let owner = target.owner;
    let mut names = names_for(conn, target.page_id, target.rel_path, snapshot)?;
    let saved = saved_files(conn, owner.document_id, &snapshot.files)?;
    let foreign = foreign_files(conn, key, target, &snapshot.files)?;
    let folder = attachment::safe_name(RelPath::parse(target.rel_path)?.file_stem());
    let mut assets = Vec::new();
    let mut marks = Vec::new();
    for file in &snapshot.files {
        let path = match saved.get(&file.id).or_else(|| foreign.get(&file.id)) {
            Some(path) => path.clone(),
            None if !wanted.contains(&file.filename) => continue,
            None => {
                let Some(Some(bytes)) = files.remove(&file.id) else {
                    continue;
                };
                let name = attachment::safe_name(&file.filename);
                let path = attachment::new_rel_path(conn, &folder, &name)?;
                assets.push(AssetWrite {
                    rel_path: path.clone(),
                    mime_type: attachment::mime_type(&bytes, &file.filename).to_string(),
                    bytes,
                    filename: file.filename.clone(),
                    document_id: Some(owner.document_id.to_string()),
                });
                marks.push((path.clone(), file.id.clone(), file.version));
                path
            }
        };
        names
            .files
            .insert(file.filename.clone(), link_to(target.rel_path, &path));
    }
    Ok(Placed {
        names,
        assets,
        marks,
    })
}

/// Files of other documents that the document uses too. Their row belongs to another page, so
/// the copy in the encrypted store shows whether they are the ones in Confluence.
pub(super) fn foreign_files(
    conn: &Connection,
    key: &VaultKey,
    target: Target,
    files: &[RemoteFile],
) -> Result<BTreeMap<String, String>> {
    let mut hashes = BTreeMap::new();
    for path in linked_assets(target.content, target.rel_path) {
        if let Some(asset) = attachment::find(conn, &path)?
            && asset.document_id.as_deref() != Some(target.owner.document_id)
        {
            hashes.insert(asset.blob_hash, path);
        }
    }
    let mut found = BTreeMap::new();
    if hashes.is_empty() {
        return Ok(found);
    }
    for file in files {
        if let Some(bytes) = store::cached_file(conn, key, target.owner, file)?
            && let Some(path) = hashes.get(&blobs::hash_bytes(&bytes))
        {
            found.insert(file.id.clone(), path.clone());
        }
    }
    Ok(found)
}

pub(super) struct LinkInfo<'a> {
    pub profile: &'a str,
    pub page_id: &'a str,
    pub url: &'a str,
    pub space_key: &'a str,
    pub is_full_width: bool,
}

pub(super) fn with_link_fields(content: &str, link: &LinkInfo) -> String {
    let mut out = content.to_string();
    for (key, value) in [
        ("confluence_url", link.url),
        ("confluence_page_id", link.page_id),
        ("confluence_profile", link.profile),
        ("space_key", link.space_key),
    ] {
        out = set_frontmatter_field(&out, key, value);
    }
    if link.is_full_width {
        set_frontmatter_field(&out, "confluence_width", "full")
    } else {
        remove_frontmatter_fields(&out, &["confluence_width"])
    }
}

/// Replaces the text and the title of a document, and keeps the rest of its frontmatter.
pub(super) fn with_body(content: &str, title: &str, body: &str) -> String {
    let (_, old) = split_frontmatter(content);
    let head = &content[..content.len() - old.len()];
    let gap = if head.is_empty() { "" } else { "\n" };
    let body = body.trim();
    set_frontmatter_field(&format!("{head}{gap}{body}\n"), "title", title)
}

impl KnowledgeEngine {
    pub(super) async fn confluence_client(&self, profile: &str) -> Result<ConfluenceClient> {
        if self.confluence.is_rejected(profile) {
            return Err(EngineError::ConfluenceAuth(profile.to_string()));
        }
        self.client_of_any_profile(profile).await
    }

    async fn client_of_any_profile(&self, name: &str) -> Result<ConfluenceClient> {
        let gate = self.auth.gate();
        let key = self.auth.vault_key()?;
        let config = self.root_config.read().await;
        let profile = config.confluence.profiles.get(name).ok_or_else(|| {
            EngineError::InvalidConfig(format!("There is no Confluence profile '{name}'"))
        })?;
        let (email, token) = credentials(&key, name, profile)
            .ok_or_else(|| EngineError::ConfluenceAuth(name.to_string()))?;
        let site = url::site(&profile.base_url).ok_or_else(|| {
            EngineError::InvalidConfig(format!(
                "The base URL of the profile '{name}' must start with https://"
            ))
        })?;
        let http = match self.confluence.http.get() {
            Some(http) => http.clone(),
            None => self
                .confluence
                .http
                .get_or_init({
                    let http = http_client()?;
                    || http
                })
                .clone(),
        };
        let access = Access {
            profile: name.to_string(),
            site,
            email,
            token,
            slots: self.confluence.slots(name),
            gate,
        };
        Ok(ConfluenceClient::new(http, access))
    }

    /// Remembers that Confluence rejected the credentials of a profile.
    pub(super) fn noted<T>(&self, result: Result<T>) -> Result<T> {
        if let Err(EngineError::ConfluenceAuth(profile)) = &result {
            self.confluence
                .rejected
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(profile.clone());
        }
        result
    }

    pub async fn test_confluence_profile(&self, name: &str) -> Result<()> {
        self.confluence.forget(name);
        let client = self.client_of_any_profile(name).await?;
        self.noted(client.test().await)
    }

    /// The profile for an address: the wanted one, the default of the project, or the only one.
    async fn profile_for(
        &self,
        slug: &str,
        page: &PageUrl,
        wanted: Option<&str>,
    ) -> Result<String> {
        let default = self
            .get_project_handle(slug)
            .await?
            .config
            .default_confluence_profile
            .clone();
        let config = self.root_config.read().await;
        let fitting: Vec<&String> = config
            .confluence
            .profiles
            .iter()
            .filter(|(_, profile)| url::host(&profile.base_url).as_ref() == Some(&page.host))
            .map(|(name, _)| name)
            .collect();
        let fits = |name: &str| fitting.iter().any(|known| *known == name);
        if let Some(wanted) = wanted.filter(|name| !name.is_empty()) {
            return fits(wanted).then(|| wanted.to_string()).ok_or_else(|| {
                EngineError::InvalidConfig(format!(
                    "The profile '{wanted}' is for another site than {}",
                    page.host
                ))
            });
        }
        if let Some(default) = default.filter(|name| fits(name)) {
            return Ok(default);
        }
        match fitting.as_slice() {
            [] => Err(EngineError::InvalidConfig(format!(
                "No Confluence profile is for {}. Add one in the settings.",
                page.host
            ))),
            [only] => Ok((*only).clone()),
            several => {
                let names: Vec<&str> = several.iter().map(|name| name.as_str()).collect();
                Err(EngineError::InvalidConfig(format!(
                    "Several profiles are for {}. Choose one: {}",
                    page.host,
                    names.join(", ")
                )))
            }
        }
    }

    /// Looks up the people and pages that a page mentions.
    async fn context_of(
        &self,
        client: &ConfluenceClient,
        page: &Page,
        space_key: &str,
    ) -> Result<Context> {
        let references = references(&page.xhtml)?;
        let people: Vec<String> = references.people.into_iter().collect();
        let names = if people.is_empty() {
            BTreeMap::new()
        } else {
            client.names(&people).await?
        };
        let mut spaces: BTreeMap<String, Option<String>> = BTreeMap::new();
        spaces.insert(space_key.to_string(), Some(page.space_id.clone()));
        let mut pages = BTreeMap::new();
        // A page that this account may not see is a search link then.
        let found = |result: Result<Option<String>>| match result {
            Err(EngineError::ConfluenceNotFound | EngineError::ConfluenceRejected(_)) => Ok(None),
            other => other,
        };
        for (space, title) in references.pages {
            let key = space.clone().unwrap_or_else(|| space_key.to_string());
            if !spaces.contains_key(&key) {
                let id = client.space_by_key(&key).await.map(|space| Some(space.id));
                spaces.insert(key.clone(), found(id)?);
            }
            let Some(Some(space_id)) = spaces.get(&key) else {
                continue;
            };
            if let Some(id) = found(client.page_by_title(space_id, &title).await)? {
                pages.insert(
                    page_key(space.as_deref(), &title),
                    page_url(client.site(), &key, &id),
                );
            }
        }
        Ok(Context {
            site: client.site().to_string(),
            names,
            pages,
        })
    }

    async fn files_of(&self, client: &ConfluenceClient, page: &Page) -> Result<Vec<RemoteFile>> {
        let used = used_files(&page.xhtml)?;
        if used.is_empty() {
            return Ok(Vec::new());
        }
        let mut files = client.files(&page.id).await?;
        files.retain(|file| used.contains(&file.filename));
        files.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(files)
    }

    pub(super) async fn load_page(
        &self,
        client: &ConfluenceClient,
        page: Page,
        files: Option<Vec<RemoteFile>>,
    ) -> Result<Loaded> {
        let space_key = client.space(&page.space_id).await?.key;
        let files = match files {
            Some(files) => files,
            None => self.files_of(client, &page).await?,
        };
        let context = self.context_of(client, &page, &space_key).await?;
        let is_full_width = client.has_full_width(&page.id).await?;
        let (snapshot, report) = snapshot_of(&page, context, files)?;
        Ok(Loaded {
            page,
            space_key,
            is_full_width,
            snapshot,
            report,
        })
    }

    /// The files that a document does not have yet, from the encrypted store or from Confluence.
    pub(super) async fn load_files(
        &self,
        client: &ConfluenceClient,
        handle: &ProjectHandle,
        page_id: &str,
        document: Option<Owner<'_>>,
        wanted: Vec<RemoteFile>,
    ) -> Result<Files> {
        let mut files = Files::new();
        let mut missing = Vec::new();
        let key = self.auth.vault_key()?;
        with_db(handle, |conn| {
            let saved = match document {
                Some(owner) => saved_files(conn, owner.document_id, &wanted)?,
                None => BTreeMap::new(),
            };
            for file in wanted {
                if saved.contains_key(&file.id) {
                    continue;
                }
                let cached = match document {
                    Some(owner) => store::cached_file(conn, &key, owner, &file)?,
                    None => None,
                };
                match cached {
                    Some(bytes) => {
                        files.insert(file.id, Some(bytes));
                    }
                    None if is_readable_here(&file) => missing.push(file),
                    None => {}
                }
            }
            Ok(())
        })
        .await?;
        let mut downloads = JoinSet::new();
        for file in missing {
            let (client, page_id) = (client.clone(), page_id.to_string());
            downloads.spawn(async move {
                let bytes = match client.download(&page_id, &file).await {
                    Ok(bytes) => Some(bytes),
                    Err(EngineError::AttachmentTooLarge(_)) => None,
                    Err(err) => return Err(err),
                };
                Ok((file.id, bytes))
            });
        }
        while let Some(done) = downloads.join_next().await {
            let (id, bytes) = done.map_err(std::io::Error::other)??;
            files.insert(id, bytes);
        }
        Ok(files)
    }

    async fn client_for_url(
        &self,
        slug: &str,
        address: &str,
        profile: Option<&str>,
    ) -> Result<(PageUrl, String, ConfluenceClient)> {
        let page = url::parse_page_url(address)?;
        let profile = self.profile_for(slug, &page, profile).await?;
        let client = self.confluence_client(&profile).await?;
        Ok((page, profile, client))
    }

    pub(super) async fn owner_project(&self, slug: &str) -> Result<String> {
        self.slug_to_id
            .read()
            .await
            .get(slug)
            .cloned()
            .ok_or_else(|| EngineError::ProjectNotFound(slug.to_string()))
    }

    pub async fn preview_confluence_page(
        &self,
        slug: &str,
        address: &str,
        profile: Option<&str>,
    ) -> Result<PagePreview> {
        Ok(self.load_preview(slug, address, profile).await?.0)
    }

    async fn load_preview(
        &self,
        slug: &str,
        address: &str,
        profile: Option<&str>,
    ) -> Result<(PagePreview, Loaded)> {
        let (found, profile, client) = self.client_for_url(slug, address, profile).await?;
        let page = self.noted(client.page(&found.page_id).await)?;
        let loaded = self.load_page(&client, page, None).await?;
        let handle = self.get_project_handle(slug).await?;
        let linked = with_db(&handle, |conn| {
            owner_of_page(&handle.root_dir, conn, &found.page_id)
        })
        .await?;
        let used = used_files(&loaded.snapshot.xhtml)?;
        let skipped = used
            .into_iter()
            .filter(|name| {
                !loaded
                    .snapshot
                    .files
                    .iter()
                    .any(|file| file.filename == *name && is_readable_here(file))
            })
            .collect();
        let preview = PagePreview {
            profile,
            page_id: found.page_id,
            filename: format!("{}.md", file_stem_from_title(&loaded.page.title)?),
            title: loaded.page.title.clone(),
            space_key: loaded.space_key.clone(),
            version: loaded.page.version,
            changed_at: loaded.page.changed_at.clone(),
            kept: loaded.report.kept.clone(),
            failed: loaded.report.failed.clone(),
            skipped,
            linked_to: linked.map(|(_, rel_path)| rel_path),
        };
        Ok((preview, loaded))
    }

    /// Writes a page as a new document. Without any lock until everything is loaded, and with
    /// nothing written if a step fails.
    pub async fn import_confluence_page(
        &self,
        slug: &str,
        address: &str,
        profile: Option<&str>,
        rel_path: &str,
    ) -> Result<DocumentWriteResult> {
        self.import_page(slug, address, profile, rel_path, None)
            .await
    }

    pub async fn import_confluence_page_as_agent(
        &self,
        slug: &str,
        address: &str,
        profile: Option<&str>,
        rel_path: &str,
        agent: &str,
    ) -> Result<DocumentWriteResult> {
        self.import_page(slug, address, profile, rel_path, Some(agent))
            .await
    }

    async fn import_page(
        &self,
        slug: &str,
        address: &str,
        profile: Option<&str>,
        rel_path: &str,
        agent: Option<&str>,
    ) -> Result<DocumentWriteResult> {
        let rel = RelPath::parse_doc(rel_path)?;
        let (found, profile, client) = self.client_for_url(slug, address, profile).await?;
        let page = self.noted(client.page(&found.page_id).await)?;
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            claim_page(&handle.root_dir, conn, &found.page_id, None)
        })
        .await?;
        let loaded = self.load_page(&client, page, None).await?;
        let files = self
            .load_files(
                &client,
                &handle,
                &found.page_id,
                None,
                loaded.snapshot.files.clone(),
            )
            .await?;
        drop(handle);

        let key = self.auth.vault_key()?;
        let project_id = self.owner_project(slug).await?;
        let _file_guard = self.lock_files(slug, &[rel.as_str()])?;
        let (handle, _write_guard) = self.lock_project(slug).await?;
        let result = with_db(&handle, |conn| {
            let id = Uuid::new_v4().to_string();
            let snapshot = &loaded.snapshot;
            let target = Target {
                owner: Owner {
                    project_id: &project_id,
                    document_id: &id,
                },
                page_id: &found.page_id,
                rel_path: rel.as_str(),
                content: "",
            };
            let wanted = remote_names(&snapshot.body);
            let placed = place(conn, &key, target, snapshot, files, &wanted)?;
            let body = placed.names.localize(&snapshot.body);
            let url = page_url(client.site(), &loaded.space_key, &found.page_id);
            let content = set_frontmatter_field(&format!("{}\n", body.trim()), "id", &id);
            let content = set_frontmatter_field(&content, "title", &snapshot.title);
            let content = with_link_fields(
                &content,
                &LinkInfo {
                    profile: &profile,
                    page_id: &found.page_id,
                    url: &url,
                    space_key: &loaded.space_key,
                    is_full_width: loaded.is_full_width,
                },
            );
            let row = PageRow {
                base_local_hash: Some(local_hash(&content, rel.as_str())?),
                ..new_row(&key, &project_id, &id, &profile, &url, &loaded)?
            };
            let summary = format!("Import from Confluence, version {}", snapshot.version);
            let by = |summary: String| match agent {
                Some(name) => CommitInfo::agent(name, summary),
                None => CommitInfo::sync(summary),
            };
            let applied = changes::apply(
                &handle.root_dir,
                &handle.config,
                conn,
                vec![Change::Create {
                    rel_path: rel.clone(),
                    content,
                    id: Some(id),
                }],
                &by(summary),
                Extra {
                    assets: placed.assets,
                    finish: Some(finish(row, placed.marks, "imported", by(String::new()))),
                    ..Extra::default()
                },
            )?;
            Ok(write_result(applied))
        })
        .await;
        self.publish(slug).await;
        result
    }

    /// Connects a document to a page, or gives a linked document a new baseline.
    pub async fn link_confluence_page(
        &self,
        slug: &str,
        document: &str,
        address: &str,
        profile: Option<&str>,
        mode: LinkMode,
        expected_hash: &str,
    ) -> Result<DocumentWriteResult> {
        let by = Linker::User(mode);
        self.connect_page(slug, document, address, profile, by, expected_hash)
            .await
    }

    /// Connects a document without a page, and leaves its text as it is. A new baseline of a
    /// linked document would settle drift without a merge token.
    pub async fn link_confluence_page_as_agent(
        &self,
        slug: &str,
        document: &str,
        address: &str,
        profile: Option<&str>,
        expected_hash: &str,
        agent: &str,
    ) -> Result<DocumentWriteResult> {
        let by = Linker::Agent(agent);
        self.connect_page(slug, document, address, profile, by, expected_hash)
            .await
    }

    async fn connect_page(
        &self,
        slug: &str,
        document: &str,
        address: &str,
        profile: Option<&str>,
        by: Linker<'_>,
        expected_hash: &str,
    ) -> Result<DocumentWriteResult> {
        let mode = match by {
            Linker::User(mode) => mode,
            Linker::Agent(_) => LinkMode::KeepDocument,
        };
        let (found, profile, client) = self.client_for_url(slug, address, profile).await?;
        let page = self.noted(client.page(&found.page_id).await)?;
        let loaded = self.load_page(&client, page, None).await?;
        let project_id = self.owner_project(slug).await?;
        let handle = self.get_project_handle(slug).await?;
        let id = with_db(&handle, |conn| Ok(resolve_document_row(conn, document)?.id)).await?;
        let owner = Owner {
            project_id: &project_id,
            document_id: &id,
        };
        let files = match mode {
            LinkMode::ReplaceWithPage => {
                let wanted = loaded.snapshot.files.clone();
                self.load_files(&client, &handle, &found.page_id, Some(owner), wanted)
                    .await?
            }
            LinkMode::KeepDocument => Files::new(),
        };
        drop(handle);

        let key = self.auth.vault_key()?;
        let _file_guard = self.lock_files(slug, &[&id])?;
        let (handle, _write_guard) = self.lock_project(slug).await?;
        let result = with_db(&handle, |conn| {
            check_expected(&handle.root_dir, conn, &id, Some(expected_hash))?;
            if matches!(by, Linker::Agent(_)) && store::page(conn, &id)?.is_some() {
                return Err(EngineError::InvalidConfig(format!(
                    "'{document}' already has a Confluence page. Only the user can change it, in \
                     the Web UI."
                )));
            }
            claim_page(&handle.root_dir, conn, &found.page_id, Some(&id))?;
            let (record, content) = sync_document(&handle.root_dir, conn, &id)?;
            let snapshot = &loaded.snapshot;
            let url = page_url(client.site(), &loaded.space_key, &found.page_id);
            let link = LinkInfo {
                profile: &profile,
                page_id: &found.page_id,
                url: &url,
                space_key: &loaded.space_key,
                is_full_width: loaded.is_full_width,
            };
            let target = Target {
                owner,
                page_id: &found.page_id,
                rel_path: &record.rel_path,
                content: &content,
            };
            let wanted = remote_names(&snapshot.body);
            let placed = place(conn, &key, target, snapshot, files, &wanted)?;
            let body = placed.names.localize(&snapshot.body);
            let of_page = with_body(&content, &snapshot.title, &body);
            let base_local_hash = Some(local_hash(&of_page, &record.rel_path)?);
            let (text, assets, marks, summary) = match mode {
                LinkMode::ReplaceWithPage => (
                    of_page,
                    placed.assets,
                    placed.marks,
                    format!("Replace with Confluence, version {}", snapshot.version),
                ),
                LinkMode::KeepDocument => (
                    content,
                    Vec::new(),
                    Vec::new(),
                    format!("Link to Confluence, version {}", snapshot.version),
                ),
            };
            let row = PageRow {
                base_local_hash,
                ..new_row(&key, &project_id, &id, &profile, &url, &loaded)?
            };
            let (author, event_author) = match by {
                Linker::User(_) => (CommitInfo::sync(summary), CommitInfo::user("")),
                Linker::Agent(name) => (
                    CommitInfo::agent(name, summary),
                    CommitInfo::agent(name, ""),
                ),
            };
            let applied = changes::apply(
                &handle.root_dir,
                &handle.config,
                conn,
                vec![Change::Update {
                    document_id: id.clone(),
                    content: with_link_fields(&text, &link),
                }],
                &author,
                Extra {
                    assets,
                    finish: Some(finish(row, marks, "imported", event_author)),
                    ..Extra::default()
                },
            )?;
            Ok(write_result(applied))
        })
        .await;
        self.changed(slug).await;
        result
    }

    /// Forgets the page of a document. The page in Confluence stays as it is.
    pub async fn unlink_confluence_page(
        &self,
        slug: &str,
        document: &str,
        expected_hash: &str,
    ) -> Result<DocumentWriteResult> {
        let (id, _file_guard) = self.lock_document(slug, document).await?;
        let (handle, _write_guard) = self.lock_project(slug).await?;
        let result = with_db(&handle, |conn| {
            check_expected(&handle.root_dir, conn, &id, Some(expected_hash))?;
            let (_, content) = sync_document(&handle.root_dir, conn, &id)?;
            let document_id = id.clone();
            let applied = changes::apply(
                &handle.root_dir,
                &handle.config,
                conn,
                vec![Change::Update {
                    document_id: id.clone(),
                    content: remove_frontmatter_fields(&content, &LINK_FIELDS),
                }],
                &CommitInfo::user("Unlink from Confluence"),
                Extra {
                    finish: Some(Box::new(move |conn, applied| {
                        let version = store::page(conn, &document_id)?.and_then(|p| p.base_version);
                        store::delete_page(conn, &document_id)?;
                        store::record_event(
                            conn,
                            &Event {
                                document_id: &document_id,
                                kind: "unlinked",
                                remote_version: version,
                                commit_hash: applied.commit.as_ref().map(|c| c.hash.as_str()),
                                author_type: "user",
                                author_name: "user",
                            },
                        )
                    })),
                    ..Extra::default()
                },
            )?;
            Ok(write_result(applied))
        })
        .await;
        self.changed(slug).await;
        result
    }

    /// The link of one document, or `None` if it has no page.
    pub async fn sync_state(&self, slug: &str, document: &str) -> Result<Option<SyncState>> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let record = resolve_document_row(conn, document)?;
            state_of(&handle.root_dir, conn, &record.id, &record.rel_path)
        })
        .await
    }

    /// Every linked document of a project.
    pub async fn sync_states(&self, slug: &str) -> Result<Vec<SyncState>> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let documents: Vec<(String, String)> = conn
                .prepare("SELECT id, rel_path FROM documents ORDER BY rel_path")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let mut states = Vec::new();
            for (id, rel_path) in documents {
                states.extend(state_of(&handle.root_dir, conn, &id, &rel_path)?);
            }
            Ok(states)
        })
        .await
    }

    /// The documents whose page changed. It reads only their files, because every page asks for it.
    pub async fn drifted_documents(&self, slug: &str) -> Result<BTreeSet<String>> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let rows = conn
                .prepare(
                    "SELECT d.id, d.rel_path, p.page_id
                     FROM confluence_pages p JOIN documents d ON d.id = p.document_id
                     WHERE p.drifted = 1",
                )?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<rusqlite::Result<Vec<(String, String, String)>>>()?;
            Ok(rows
                .into_iter()
                .filter(|(_, rel_path, page_id)| names_page(&handle.root_dir, rel_path, page_id))
                .map(|(id, _, _)| id)
                .collect())
        })
        .await
    }

    /// When the changed page was saved. `None` while the vault is locked.
    pub async fn page_changed_at(&self, slug: &str, document_id: &str) -> Option<String> {
        let key = self.auth.vault_key().ok()?;
        let project_id = self.owner_project(slug).await.ok()?;
        let handle = self.get_project_handle(slug).await.ok()?;
        let owner = Owner {
            project_id: &project_id,
            document_id,
        };
        let opened = with_db(&handle, |conn| open_page(conn, &key, owner)).await;
        Some(opened.ok()?.latest?.changed_at)
    }

    /// The files that `content` links and that are only in Confluence, by their name.
    pub async fn remote_files(
        &self,
        slug: &str,
        document_id: &str,
        content: &str,
    ) -> BTreeMap<String, RemoteFile> {
        let names = remote_names(content);
        if names.is_empty() {
            return BTreeMap::new();
        }
        let files = async {
            let key = self.auth.vault_key()?;
            let project_id = self.owner_project(slug).await?;
            let handle = self.get_project_handle(slug).await?;
            let owner = Owner {
                project_id: &project_id,
                document_id,
            };
            let opened = with_db(&handle, |conn| open_page(conn, &key, owner)).await?;
            // The newest page wins, because a link without a saved file comes from there.
            let pages = [opened.draft, Some(opened.base), opened.latest];
            Ok::<_, EngineError>(
                pages
                    .into_iter()
                    .flatten()
                    .flat_map(|page| page.files)
                    .filter(|file| names.contains(&file.filename))
                    .map(|file| (file.filename.clone(), file))
                    .collect(),
            )
        };
        files.await.unwrap_or_default()
    }

    /// Lets open pages look for what is new.
    pub fn show_changes(&self) {
        self.live.bump();
    }

    /// What pages show about Confluence. The time of a check is left out, because it would refresh
    /// every open page.
    pub(super) async fn confluence_marks(&self, slug: &str) -> Result<Vec<String>> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let rows = conn
                .prepare(
                    "SELECT document_id || page_id || page_status || drifted
                         || ifnull(base_version, '-') || '/' || ifnull(latest_version, '-')
                         || (draft_enc IS NOT NULL) || ifnull(last_error, '')
                     FROM confluence_pages ORDER BY document_id",
                )?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .await
    }

    /// Compares the page of a document with its baseline. Never changes the document.
    pub async fn check_confluence_page(&self, slug: &str, document: &str) -> Result<()> {
        let handle = self.get_project_handle(slug).await?;
        let row = with_db(&handle, |conn| {
            let record = resolve_document_row(conn, document)?;
            let row = store::page(conn, &record.id)?;
            Ok(row.filter(|row| names_page(&handle.root_dir, &record.rel_path, &row.page_id)))
        })
        .await?
        .ok_or(EngineError::NeedsBaseline)?;
        drop(handle);
        let result = self.look_at_page(slug, &row).await;
        if let Err(err) = &result
            && !matches!(err, EngineError::VaultLocked)
        {
            let handle = self.get_project_handle(slug).await?;
            with_db(&handle, |conn| {
                conn.execute(
                    "UPDATE confluence_pages SET last_error = ?2, last_checked_at = ?3
                     WHERE document_id = ?1",
                    params![row.document_id, err.to_string(), utc_now_rfc3339()],
                )?;
                Ok(())
            })
            .await?;
        }
        self.publish(slug).await;
        result
    }

    async fn look_at_page(&self, slug: &str, row: &PageRow) -> Result<()> {
        let key = self.auth.vault_key()?;
        let project_id = self.owner_project(slug).await?;
        let owner = Owner {
            project_id: &project_id,
            document_id: &row.document_id,
        };
        let base = row
            .base_enc
            .as_ref()
            .and_then(|sealed| owner.open(&key, Kind::Base, sealed))
            .ok_or(EngineError::NeedsBaseline)?;
        let client = self.confluence_client(&row.profile).await?;
        let (page, is_new) = self.editable_page(&client, row).await?;
        let files = self.files_of(&client, &page).await?;
        let found = self.compare(&client, &base, page.clone(), files).await?;
        // A page that was never published is its own draft.
        let draft = if is_new {
            None
        } else {
            let draft = self.noted(client.draft(&row.page_id).await)?;
            if draft.xhtml == page.xhtml && draft.title == page.title {
                None
            } else {
                Some(self.load_page(&client, draft, None).await?.snapshot)
            }
        };

        let now = utc_now_rfc3339();
        let (handle, _write_guard) = self.lock_project(slug).await?;
        with_db(&handle, |conn| {
            let Some(mut current) = store::page(conn, &row.document_id)? else {
                return Ok(());
            };
            // The baseline moved in the meantime, so the result is about an old one.
            if current.base_enc != row.base_enc || current.page_id != row.page_id {
                return Ok(());
            }
            let mut needed = base.files.clone();
            match &found {
                Compared::Same => {
                    current.latest_version = None;
                    current.latest_enc = None;
                    current.drifted = false;
                }
                Compared::OnlyMarkup(snapshot) => {
                    current.base_version = Some(snapshot.version);
                    current.base_enc = Some(owner.seal(&key, Kind::Base, snapshot)?);
                    current.latest_version = None;
                    current.latest_enc = None;
                    current.drifted = false;
                }
                Compared::Changed(snapshot) => {
                    needed.extend(snapshot.files.clone());
                    current.latest_version = Some(snapshot.version);
                    current.latest_enc = Some(owner.seal(&key, Kind::Latest, snapshot)?);
                    current.drifted = true;
                }
            }
            current.draft_enc = match &draft {
                Some(draft) => {
                    needed.extend(draft.files.clone());
                    Some(owner.seal(&key, Kind::Draft, draft)?)
                }
                None => None,
            };
            if !is_new {
                current.page_status = "current".to_string();
            }
            current.last_checked_at = Some(now);
            current.last_error = None;
            store::save_page(conn, &current)?;
            store::retain_files(conn, &row.document_id, &needed)
        })
        .await
    }

    /// The page that publishing changes, and whether it was never published. Someone can have
    /// published it in Confluence in the meantime.
    pub(super) async fn editable_page(
        &self,
        client: &ConfluenceClient,
        row: &PageRow,
    ) -> Result<(Page, bool)> {
        let is_draft = row.page_status == "draft";
        match self.noted(client.page(&row.page_id).await) {
            Ok(page) if !is_draft || page.status == "current" => return Ok((page, false)),
            Ok(_) => {}
            Err(EngineError::ConfluenceNotFound) if is_draft => {}
            Err(err) => return Err(err),
        }
        Ok((self.noted(client.draft(&row.page_id).await)?, true))
    }

    /// Decides whether a page differs from a baseline in something that a reader sees.
    pub(super) async fn compare(
        &self,
        client: &ConfluenceClient,
        base: &Snapshot,
        page: Page,
        files: Vec<RemoteFile>,
    ) -> Result<Compared> {
        // Confluence can describe the type and size of an upload in another way than the app.
        let versions = |files: &[RemoteFile]| {
            files
                .iter()
                .map(|file| (file.id.clone(), file.filename.clone(), file.version))
                .collect::<Vec<_>>()
        };
        let same_frame = page.title == base.title && versions(&files) == versions(&base.files);
        if same_frame && page.xhtml == base.xhtml {
            return Ok(Compared::Same);
        }
        let new = self.load_page(client, page, Some(files)).await?.snapshot;
        // Both with the same names, because a person who was renamed did not change the page. And
        // both now, because a new version of the app can convert the old text differently.
        let mut context = base.context.clone();
        context.names.extend(new.context.names.clone());
        context.pages.extend(new.context.pages.clone());
        let old_text = to_cfm(&base.xhtml, &context)?.body;
        let new_text = to_cfm(&new.xhtml, &context)?.body;
        Ok(if same_frame && old_text == new_text {
            // The text of the baseline stays, so that the document is not changed by a new name.
            Compared::OnlyMarkup(Box::new(new))
        } else {
            Compared::Changed(Box::new(new))
        })
    }

    /// Checks every page whose last check is older than the interval, one after the other.
    pub async fn check_due_pages(&self) {
        let _checking = self.confluence.checking.lock().await;
        let interval = self
            .root_config
            .read()
            .await
            .confluence
            .poll_interval_seconds;
        for slug in self.project_slugs().await {
            let Ok(handle) = self.get_project_handle(&slug).await else {
                continue;
            };
            let due = with_db(&handle, |conn| {
                let rows = conn
                    .prepare(
                        "SELECT document_id FROM confluence_pages
                         WHERE base_enc IS NOT NULL AND (last_checked_at IS NULL
                             OR unixepoch(last_checked_at) <= unixepoch() - ?1)
                         ORDER BY last_checked_at",
                    )?
                    .query_map([interval as i64], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?;
                Ok(rows)
            })
            .await
            .unwrap_or_default();
            drop(handle);
            for id in due {
                if self.auth.vault_key().is_err() {
                    return;
                }
                if let Err(err) = self.check_confluence_page(&slug, &id).await {
                    tracing::info!(project = %slug, document = %id, code = err.code(), "a Confluence page could not be checked");
                }
                let jitter = crate::auth::vault::random::<1>().map_or(0, |bytes| bytes[0]);
                tokio::time::sleep(std::time::Duration::from_millis(
                    200 + 3 * u64::from(jitter),
                ))
                .await;
            }
        }
    }

    /// Runs until the server stops. Often enough that a check starts soon after the login.
    pub async fn run_confluence_checks(&self) {
        const LOOK_EVERY: std::time::Duration = std::time::Duration::from_secs(15);
        let mut stopping = self.subscribe_stopping();
        loop {
            tokio::select! {
                _ = stopping.wait_for(|stopping| *stopping) => return,
                () = tokio::time::sleep(LOOK_EVERY) => {}
            }
            if self.auth.vault_key().is_err() {
                continue;
            }
            tokio::select! {
                _ = stopping.wait_for(|stopping| *stopping) => return,
                () = self.check_due_pages() => {}
            }
        }
    }
}

pub(super) enum Compared {
    Same,
    /// Such as a new inline comment.
    OnlyMarkup(Box<Snapshot>),
    Changed(Box<Snapshot>),
}

pub(super) fn snapshot_of(
    page: &Page,
    context: Context,
    files: Vec<RemoteFile>,
) -> Result<(Snapshot, Report)> {
    let imported = to_cfm(&page.xhtml, &context)?;
    let snapshot = Snapshot {
        version: page.version,
        title: page.title.clone(),
        changed_at: page.changed_at.clone(),
        xhtml: page.xhtml.clone(),
        body: imported.body,
        blocks: imported.blocks,
        context,
        files,
    };
    Ok((snapshot, imported.report))
}

fn new_row(
    key: &VaultKey,
    project_id: &str,
    document_id: &str,
    profile: &str,
    url: &str,
    loaded: &Loaded,
) -> Result<PageRow> {
    let owner = Owner {
        project_id,
        document_id,
    };
    let now = utc_now_rfc3339();
    Ok(PageRow {
        document_id: document_id.to_string(),
        profile: profile.to_string(),
        page_id: loaded.page.id.clone(),
        page_url: url.to_string(),
        space_key: loaded.space_key.clone(),
        page_status: loaded.page.status.clone(),
        base_version: Some(loaded.snapshot.version),
        base_enc: Some(owner.seal(key, Kind::Base, &loaded.snapshot)?),
        base_local_hash: None,
        latest_version: None,
        latest_enc: None,
        drifted: false,
        draft_enc: None,
        last_checked_at: Some(now.clone()),
        last_synced_at: Some(now),
        last_error: None,
    })
}

/// Stores the link in the transaction of the document.
pub(super) fn finish(
    row: PageRow,
    marks: Vec<(String, String, i64)>,
    kind: &'static str,
    author: CommitInfo,
) -> changes::Finish {
    Box::new(move |conn, applied| {
        for (rel_path, id, version) in &marks {
            attachment::set_confluence_file(conn, rel_path, id, *version)?;
        }
        store::save_page(conn, &row)?;
        tokens::revoke(conn, &row.document_id)?;
        store::record_event(
            conn,
            &Event {
                document_id: &row.document_id,
                kind,
                remote_version: row.base_version,
                commit_hash: applied.commit.as_ref().map(|c| c.hash.as_str()),
                author_type: author.author_type.as_str(),
                author_name: &author.author_name,
            },
        )
    })
}

pub(super) fn write_result(applied: changes::Applied) -> DocumentWriteResult {
    let changed = applied.changed;
    let record = applied
        .documents
        .into_iter()
        .next()
        .expect("one change gives one document");
    DocumentWriteResult {
        id: record.id,
        subproject_id: record.subproject_id,
        rel_path: record.rel_path,
        title: record.title,
        tags: record.tags,
        hash: record.hash,
        changed,
        created_at: record.created_at,
        updated_at: record.updated_at,
    }
}

fn state_of(
    root: &Path,
    conn: &Connection,
    document_id: &str,
    rel_path: &str,
) -> Result<Option<SyncState>> {
    let Ok(content) = std::fs::read_to_string(root.join(rel_path)) else {
        return Ok(None);
    };
    let fields = parse_frontmatter(&content, &RelPath::parse(rel_path)?);
    let Some(page_id) = fields.confluence_page_id else {
        return Ok(None);
    };
    let row = store::page(conn, document_id)?.filter(|row| row.page_id == page_id);
    let linked_to = owner_of_page(root, conn, &page_id)?
        .filter(|(id, _)| id != document_id)
        .map(|(_, rel_path)| rel_path);
    let status = store::status(row.as_ref(), &local_hash(&content, rel_path)?);
    let mut state = SyncState {
        document_id: document_id.to_string(),
        title: fields.title.unwrap_or_default(),
        rel_path: rel_path.to_string(),
        status,
        profile: fields.confluence_profile.unwrap_or_default(),
        page_url: frontmatter_url(&content),
        page_id,
        page_status: "current".to_string(),
        base_version: None,
        remote_version: None,
        has_remote_draft: false,
        last_checked_at: None,
        last_synced_at: None,
        last_error: None,
        linked_to,
    };
    if let Some(row) = row {
        state.profile = row.profile;
        state.page_url = row.page_url;
        state.page_status = row.page_status;
        state.base_version = row.base_version;
        state.remote_version = row.latest_version;
        state.has_remote_draft = row.draft_enc.is_some();
        state.last_checked_at = row.last_checked_at;
        state.last_synced_at = row.last_synced_at;
        state.last_error = row.last_error;
    }
    Ok(Some(state))
}

/// Anyone can write a file, and the address becomes a link that would run a `javascript:` address.
fn frontmatter_url(content: &str) -> String {
    crate::document::frontmatter_text(content, "confluence_url")
        .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
        .unwrap_or_default()
}

/// The row, the baseline and the key of a linked document.
pub(super) struct Opened {
    pub row: PageRow,
    pub base: Snapshot,
    pub latest: Option<Snapshot>,
    pub draft: Option<Snapshot>,
}

pub(super) fn open_page(conn: &Connection, key: &VaultKey, owner: Owner) -> Result<Opened> {
    let row = store::page(conn, owner.document_id)?.ok_or(EngineError::NeedsBaseline)?;
    let open = |kind, sealed: &Option<Vec<u8>>| {
        sealed
            .as_ref()
            .map(|sealed| {
                owner
                    .open(key, kind, sealed)
                    .ok_or(EngineError::NeedsBaseline)
            })
            .transpose()
    };
    Ok(Opened {
        base: open(Kind::Base, &row.base_enc)?.ok_or(EngineError::NeedsBaseline)?,
        latest: open(Kind::Latest, &row.latest_enc)?,
        draft: open(Kind::Draft, &row.draft_enc)?,
        row,
    })
}
