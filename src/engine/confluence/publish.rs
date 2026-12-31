//! Writing a document to its page. The page is loaded again right before, so that a change that
//! nobody saw is never overwritten.

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::{
    Compared, LinkInfo, Loaded, SyncState, Target, finish, foreign_files, names_for, new_row,
    open_page, snapshot_of, with_link_fields, write_result,
};
use crate::{
    attachment::{self, links::linked_assets},
    auth::vault::VaultKey,
    confluence::{
        client::{ConfluenceClient, PageUpdate, RemoteFile},
        import::Context,
        links::{page_url, remote_names},
        publish::{Notes, Old, Published, diagram_of, to_storage},
        store::{self, Event, Kind, Owner, PageRow, Snapshot, SyncStatus, local_hash},
    },
    db::utc_now_rfc3339,
    discovery::ProjectHandle,
    document::{
        DocumentRecord,
        changes::{self, Change, Extra, draft_exists_error},
        parse_frontmatter, split_frontmatter, sync_document,
    },
    draft,
    engine::{KnowledgeEngine, check_expected, with_db},
    error::{EngineError, Result},
    history::{self, CommitFilter, CommitInfo, diff},
    path::RelPath,
};

/// The limit of Confluence for a new page.
const MAX_NEW_PAGE_BYTES: usize = 5 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct PublishPreview {
    /// `None` for a document without a page.
    pub state: Option<SyncState>,
    pub document_hash: String,
    /// From the page to the document.
    pub text: Vec<Vec<diff::Row>>,
    pub xhtml: Vec<Vec<diff::Row>>,
    pub files: Vec<String>,
    pub notes: Notes,
    /// Files that are only in Confluence and not on the page any more.
    pub unknown_files: Vec<String>,
    /// Someone has not finished an edit of the page.
    pub has_remote_draft: bool,
    pub has_local_draft: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PublishRequest {
    pub expected_hash: String,
    pub base_version: i64,
    /// Only for a page that was never published.
    #[serde(default)]
    pub draft: bool,
    /// The user knows that an unfinished edit in Confluence can be lost.
    #[serde(default)]
    pub replace_draft: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct NewPage {
    pub expected_hash: String,
    pub parent_url: String,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub draft: bool,
}

/// The path of each file, and its name in Confluence.
type FileNames = Vec<(String, String)>;

struct Upload {
    rel_path: String,
    name: String,
    mime_type: String,
    blob_hash: String,
    /// The file belongs to another document, whose page has its own copy.
    is_foreign: bool,
}

/// What would be sent.
struct Ready {
    title: String,
    /// The text with the links of the page.
    body: String,
    published: Published,
    uploads: Vec<Upload>,
    commit: String,
}

struct Source<'a> {
    handle: &'a ProjectHandle,
    key: &'a VaultKey,
    owner: Owner<'a>,
    record: &'a DocumentRecord,
    content: &'a str,
}

impl Source<'_> {
    fn target<'t>(&'t self, page_id: &'t str) -> Target<'t> {
        Target {
            owner: self.owner,
            page_id,
            rel_path: &self.record.rel_path,
            content: self.content,
        }
    }

    /// `remote` are the files that the page has.
    fn uploads(
        &self,
        conn: &Connection,
        page_id: &str,
        remote: &[RemoteFile],
    ) -> Result<(Vec<Upload>, FileNames)> {
        let id = self.owner.document_id;
        let foreign = foreign_files(conn, self.key, self.target(page_id), remote)?;
        let mut uploads = Vec::new();
        let mut names = FileNames::new();
        let mut unnamed = Vec::new();
        for path in linked_assets(self.content, &self.record.rel_path) {
            let Some(asset) = attachment::find(conn, &path)? else {
                continue;
            };
            let is_foreign = asset.document_id.as_deref() != Some(id);
            let (known, version, is_same): (Option<String>, Option<i64>, bool) = conn.query_row(
                "SELECT confluence_attachment_id, confluence_version,
                     ifnull(confluence_blob_hash = blob_hash, 0)
                 FROM attachments WHERE rel_path = ?1",
                [&path],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            let file = remote.iter().find(|file| {
                if is_foreign {
                    foreign.get(&file.id) == Some(&path)
                } else {
                    Some(&file.id) == known.as_ref()
                }
            });
            let upload = |name: String| Upload {
                rel_path: path.clone(),
                name,
                mime_type: asset.mime_type.clone(),
                blob_hash: asset.blob_hash.clone(),
                is_foreign,
            };
            match file {
                Some(file) => {
                    names.push((path.clone(), file.filename.clone()));
                    if !is_foreign && !(is_same && version == Some(file.version)) {
                        uploads.push(upload(file.filename.clone()));
                    }
                }
                None => unnamed.push((path.clone(), upload(asset.filename.clone()))),
            }
        }
        for (path, mut upload) in unnamed {
            if names.iter().any(|(_, name)| *name == upload.name) {
                // Starts with the short ID, so it is unique.
                upload.name = path.rsplit('/').next().unwrap_or(&path).to_string();
            }
            names.push((path, upload.name.clone()));
            uploads.push(upload);
        }
        Ok((uploads, names))
    }

    fn ready(
        &self,
        conn: &Connection,
        page_id: &str,
        old: Option<&Snapshot>,
        context: &Context,
        remote: &[RemoteFile],
    ) -> Result<Ready> {
        let (uploads, assets) = self.uploads(conn, page_id, remote)?;
        let empty = Snapshot {
            version: 0,
            title: String::new(),
            changed_at: String::new(),
            xhtml: String::new(),
            body: String::new(),
            blocks: Vec::new(),
            context: context.clone(),
            files: Vec::new(),
        };
        let old = old.unwrap_or(&empty);
        let names = names_for(conn, page_id, &self.record.rel_path, old)?;
        let text = split_frontmatter(self.content).1;
        let body = names.remotize(text, &assets.into_iter().collect());
        let diagram = if body.contains("```mermaid") && diagram_of(&old.xhtml).is_none() {
            self.diagram_of_other_page(conn, &context.site)?
        } else {
            None
        };
        let published = to_storage(
            &body,
            Old {
                xhtml: &old.xhtml,
                blocks: &old.blocks,
            },
            context,
            diagram.as_deref(),
        )?;
        let title = parse_frontmatter(self.content, &RelPath::parse(&self.record.rel_path)?).title;
        Ok(Ready {
            title: title.unwrap_or_else(|| self.record.title.clone()),
            body,
            published,
            uploads,
            commit: last_commit(conn, self.owner.document_id)?,
        })
    }

    fn diagram_of_other_page(&self, conn: &Connection, site: &str) -> Result<Option<String>> {
        for row in store::pages(conn)? {
            let owner = Owner {
                project_id: self.owner.project_id,
                document_id: &row.document_id,
            };
            let diagram = row
                .base_enc
                .and_then(|sealed| owner.open(self.key, Kind::Base, &sealed))
                .filter(|page| page.context.site == site)
                .and_then(|page| diagram_of(&page.xhtml));
            if diagram.is_some() {
                return Ok(diagram);
            }
        }
        Ok(None)
    }

    fn bytes(&self, upload: &Upload) -> Result<Vec<u8>> {
        attachment::read_asset(&self.handle.root_dir, &upload.rel_path)
            .ok_or_else(|| EngineError::AttachmentNotFound(upload.rel_path.clone()))
    }
}

/// An upload changes the page at once, also if the publish then fails. It must not count as a
/// change of someone else.
fn add_to_baseline(
    conn: &Connection,
    key: &VaultKey,
    owner: Owner,
    page_id: &str,
    file: &RemoteFile,
) -> Result<()> {
    let Some(mut row) = store::page(conn, owner.document_id)?.filter(|row| row.page_id == page_id)
    else {
        return Ok(());
    };
    let base = row.base_enc.as_ref();
    let Some(mut base) = base.and_then(|sealed| owner.open(key, Kind::Base, sealed)) else {
        return Ok(());
    };
    if !super::used_files(&base.xhtml)?.contains(&file.filename) {
        return Ok(());
    }
    base.files.retain(|known| known.id != file.id);
    base.files.push(file.clone());
    base.files.sort_by(|a, b| a.id.cmp(&b.id));
    row.base_enc = Some(owner.seal(key, Kind::Base, &base)?);
    store::save_page(conn, &row)
}

fn last_commit(conn: &Connection, document_id: &str) -> Result<String> {
    let filter = CommitFilter {
        document_id: Some(document_id.to_string()),
        ..CommitFilter::default()
    };
    let commits = history::list_commits(conn, &filter, 1, None)?.commits;
    let hash = commits.first().map_or("", |commit| commit.hash.as_str());
    Ok(hash.chars().take(8).collect())
}

/// Storage XHTML has no line breaks, so a difference would be one line.
fn lines(xhtml: &str) -> String {
    let mut out = String::with_capacity(xhtml.len() + xhtml.len() / 20);
    let mut rest = xhtml;
    while let Some(at) = rest.find("><") {
        out.push_str(&rest[..=at]);
        let after = &rest[at + 1..];
        let name = after.trim_start_matches(['<', '/']);
        let is_inline = [
            "strong", "em", "del", "u>", "code", "span", "a ", "a>", "sub", "sup",
        ]
        .iter()
        .any(|inline| name.starts_with(inline));
        if !is_inline {
            out.push('\n');
        }
        rest = after;
    }
    out.push_str(rest);
    out.push('\n');
    out
}

fn blocked_by_files(names: &[String]) -> EngineError {
    EngineError::InvalidConfig(format!(
        "These files are not on the page any more. Remove their links first: {}",
        names.join(", ")
    ))
}

impl KnowledgeEngine {
    pub async fn preview_publish(&self, slug: &str, document: &str) -> Result<PublishPreview> {
        let key = self.auth.vault_key()?;
        let project_id = self.owner_project(slug).await?;
        let state = self.sync_state(slug, document).await?;
        if let Some(state) = &state
            && state.status == SyncStatus::NeedsBaseline
        {
            return Err(EngineError::NeedsBaseline);
        }
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let (record, content) = sync_document(&handle.root_dir, conn, document)?;
            let source = Source {
                handle: &handle,
                key: &key,
                owner: Owner {
                    project_id: &project_id,
                    document_id: &record.id,
                },
                record: &record,
                content: &content,
            };
            let opened = match &state {
                Some(_) => Some(open_page(conn, &key, source.owner)?),
                None => None,
            };
            let base = opened.as_ref().map(|opened| &opened.base);
            let (context, files) = base.map_or_else(
                || (Context::default(), &[][..]),
                |base| (base.context.clone(), base.files.as_slice()),
            );
            let page_id = opened
                .as_ref()
                .map_or("", |opened| opened.row.page_id.as_str());
            let ready = source.ready(conn, page_id, base, &context, files)?;
            let (old_text, old_xhtml) = base.map_or_else(Default::default, |base| {
                let text = super::merge::text_of(&base.title, &base.body);
                (text, lines(&base.xhtml))
            });
            let new_text = super::merge::text_of(&ready.title, &ready.body);
            Ok(PublishPreview {
                document_hash: record.hash.clone(),
                text: diff::side_by_side(&old_text, &new_text),
                xhtml: diff::side_by_side(&old_xhtml, &lines(&ready.published.xhtml)),
                files: ready.uploads.into_iter().map(|file| file.name).collect(),
                notes: ready.published.notes,
                unknown_files: remote_names(&content),
                has_remote_draft: opened.is_some_and(|opened| opened.draft.is_some()),
                has_local_draft: draft::of_document(conn, &record.id)?
                    .is_some_and(|draft| draft.is_visible()),
                state,
            })
        })
        .await
    }

    pub async fn publish_document(
        &self,
        slug: &str,
        document: &str,
        request: &PublishRequest,
    ) -> Result<SyncState> {
        let state = self
            .sync_state(slug, document)
            .await?
            .ok_or(EngineError::NeedsBaseline)?;
        // Two publishes at the same time would send the same version. Editing is not blocked.
        let _publishing = self.lock_files(slug, &[&format!("publish {}", state.document_id)])?;
        let result = self.send(slug, &state.document_id, request).await;
        if let Err(EngineError::ConfluenceChanged) = &result {
            // Stores the change, so that the user can review it.
            self.check_confluence_page(slug, &state.document_id).await?;
        }
        self.publish(slug).await;
        result?;
        self.sync_state(slug, document)
            .await?
            .ok_or(EngineError::NeedsBaseline)
    }

    async fn send(&self, slug: &str, id: &str, request: &PublishRequest) -> Result<()> {
        let key = self.auth.vault_key()?;
        let project_id = self.owner_project(slug).await?;
        let handle = self.get_project_handle(slug).await?;
        let owner = Owner {
            project_id: &project_id,
            document_id: id,
        };
        let (opened, record, content) = with_db(&handle, |conn| {
            check_expected(
                &handle.root_dir,
                conn,
                id,
                Some(request.expected_hash.as_str()),
            )?;
            let (record, content) = sync_document(&handle.root_dir, conn, id)?;
            Ok((open_page(conn, &key, owner)?, record, content))
        })
        .await?;
        let row = opened.row;
        if row.drifted || row.base_version != Some(request.base_version) {
            return Err(EngineError::ConfluenceChanged);
        }
        let unknown = remote_names(&content);
        if !unknown.is_empty() {
            return Err(blocked_by_files(&unknown));
        }
        if opened.draft.is_some() && !request.replace_draft {
            return Err(EngineError::InvalidConfig(
                "The page has an unfinished edit in Confluence. Confirm that it can be lost."
                    .to_string(),
            ));
        }

        let client = self.confluence_client(&row.profile).await?;
        let (page, was_draft) = self.editable_page(&client, &row).await?;
        if request.draft && !was_draft {
            return Err(EngineError::InvalidConfig(
                "Only a page that was never published can be saved as a draft".to_string(),
            ));
        }
        let row = PageRow {
            page_status: if was_draft { "draft" } else { "current" }.to_string(),
            ..row
        };
        let mut all_files = client.files(&row.page_id).await?;
        let used = super::used_files(&page.xhtml)?;
        let mut files = all_files.clone();
        files.retain(|file| used.contains(&file.filename));
        files.sort_by(|a, b| a.id.cmp(&b.id));
        let version = page.version;
        let base = match self.compare(&client, &opened.base, page, files).await? {
            Compared::Same => opened.base,
            // Such as a new comment, whose marker is published again.
            Compared::OnlyMarkup(snapshot) => *snapshot,
            Compared::Changed(_) => return Err(EngineError::ConfluenceChanged),
        };

        let source = Source {
            handle: &handle,
            key: &key,
            owner,
            record: &record,
            content: &content,
        };
        let ready = with_db(&handle, |conn| {
            source.ready(conn, &row.page_id, Some(&base), &base.context, &all_files)
        })
        .await?;
        let synced_hash = local_hash(&content, &record.rel_path)?;
        let is_same = ready.published.xhtml == base.xhtml && ready.title == base.title;
        if is_same && ready.uploads.is_empty() && was_draft == request.draft {
            return with_db(&handle, |conn| {
                self.store_published(conn, &key, owner, &row, &base, &synced_hash, None)
            })
            .await;
        }
        self.upload_files(
            &client,
            &source,
            &row,
            &ready.uploads,
            was_draft,
            &mut all_files,
        )
        .await?;

        // A draft always has version 1, and keeps it when it is published.
        let new_version = if was_draft { 1 } else { version + 1 };
        let message = format!("Published from Cowrite {}", ready.commit);
        let sent = client
            .update_page(&PageUpdate {
                id: &row.page_id,
                draft: request.draft,
                title: &ready.title,
                xhtml: &ready.published.xhtml,
                version: new_version,
                message: message.trim(),
            })
            .await;
        let status = if request.draft { "draft" } else { "current" };
        let load = || async {
            if request.draft {
                client.draft(&row.page_id).await
            } else {
                client.page(&row.page_id).await
            }
        };
        let (mut sent, page) = match self.noted(sent) {
            Ok(sent) => (sent, load().await),
            Err(EngineError::ConfluenceUnavailable(reason)) => {
                let Ok(page) = load().await else {
                    return Err(EngineError::ConfluenceUnavailable(format!(
                        "{reason}. It is not known whether the page was published. Check it before you try again."
                    )));
                };
                // An answer can be lost after the page was saved.
                if page.version != new_version
                    || page.message != message.trim()
                    || page.status != status
                {
                    return Err(EngineError::ConfluenceUnavailable(format!(
                        "{reason}. Nothing was published."
                    )));
                }
                (page.clone(), Ok(page))
            }
            Err(err) => return Err(err),
        };
        // Someone may have saved the page in the meantime. The baseline is then what was sent,
        // so that the next check finds the other change.
        let page = match page {
            Ok(page) if page.version == sent.version => page,
            _ => {
                sent.title.clone_from(&ready.title);
                sent.xhtml.clone_from(&ready.published.xhtml);
                sent
            }
        };
        let files = match self.files_of(&client, &page).await {
            Ok(files) => files,
            // What was there before, with the uploads. Without them the next check finds drift.
            Err(_) => {
                let used = super::used_files(&page.xhtml).unwrap_or_default();
                all_files.retain(|file| used.contains(&file.filename));
                all_files.sort_by(|a, b| a.id.cmp(&b.id));
                all_files
            }
        };
        let snapshot = match self
            .load_page(&client, page.clone(), Some(files.clone()))
            .await
        {
            Ok(loaded) => loaded.snapshot,
            // The page is published, so a failed lookup must not look like a failed publish.
            Err(_) => snapshot_of(&page, base.context.clone(), files)?.0,
        };
        let row = PageRow {
            page_status: status.to_string(),
            ..row
        };
        with_db(&handle, |conn| {
            self.store_published(
                conn,
                &key,
                owner,
                &row,
                &snapshot,
                &synced_hash,
                Some(ready.commit.as_str()),
            )
        })
        .await
    }

    async fn upload_files(
        &self,
        client: &ConfluenceClient,
        source: &Source<'_>,
        row: &PageRow,
        uploads: &[Upload],
        draft: bool,
        remote: &mut Vec<RemoteFile>,
    ) -> Result<()> {
        for upload in uploads {
            let bytes = source.bytes(upload)?;
            let size = bytes.len() as u64;
            let copy = upload.is_foreign.then(|| bytes.clone());
            let sent = client
                .upload(&row.page_id, draft, &upload.name, &upload.mime_type, bytes)
                .await;
            let (id, version) = self.noted(sent)?;
            let file = RemoteFile {
                id,
                filename: upload.name.clone(),
                media_type: upload.mime_type.clone(),
                version,
                size,
            };
            remote.retain(|known| known.id != file.id);
            remote.push(file.clone());
            // Stored after each file, so that the next try does not send it again.
            with_db(source.handle, |conn| {
                match &copy {
                    None => {
                        let is_unchanged = attachment::find(conn, &upload.rel_path)?
                            .is_some_and(|asset| asset.blob_hash == upload.blob_hash);
                        if is_unchanged {
                            attachment::set_confluence_file(
                                conn,
                                &upload.rel_path,
                                &file.id,
                                file.version,
                            )?;
                        }
                    }
                    Some(bytes) => {
                        store::cache_file(conn, source.key, source.owner, &file, bytes)?;
                    }
                }
                add_to_baseline(conn, source.key, source.owner, &row.page_id, &file)
            })
            .await?;
        }
        Ok(())
    }

    /// `commit` is `None` if nothing had to be sent.
    #[allow(clippy::too_many_arguments)]
    fn store_published(
        &self,
        conn: &mut Connection,
        key: &VaultKey,
        owner: Owner,
        row: &PageRow,
        snapshot: &Snapshot,
        synced_hash: &str,
        commit: Option<&str>,
    ) -> Result<()> {
        let tx = conn.transaction()?;
        // Unlinked while it was published.
        if store::page(&tx, owner.document_id)?.is_none_or(|now| now.page_id != row.page_id) {
            return Ok(());
        }
        let now = utc_now_rfc3339();
        store::save_page(
            &tx,
            &PageRow {
                base_version: Some(snapshot.version),
                base_enc: Some(owner.seal(key, Kind::Base, snapshot)?),
                base_local_hash: Some(synced_hash.to_string()),
                latest_version: None,
                latest_enc: None,
                drifted: false,
                draft_enc: None,
                last_checked_at: Some(now.clone()),
                last_synced_at: Some(now),
                last_error: None,
                ..row.clone()
            },
        )?;
        store::retain_files(&tx, owner.document_id, &snapshot.files)?;
        if commit.is_some() {
            store::record_event(
                &tx,
                &Event {
                    document_id: owner.document_id,
                    kind: "published",
                    remote_version: Some(snapshot.version),
                    commit_hash: commit.filter(|hash| !hash.is_empty()),
                    author_type: "user",
                    author_name: "user",
                },
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Creates a page for a document that has none.
    pub async fn publish_new_page(
        &self,
        slug: &str,
        document: &str,
        request: &NewPage,
    ) -> Result<SyncState> {
        if let Some(state) = self.sync_state(slug, document).await? {
            return Err(EngineError::AlreadyLinked(state.rel_path));
        }
        let (parent, profile, client) = self
            .client_for_url(slug, &request.parent_url, request.profile.as_deref())
            .await?;
        let parent = self.noted(client.page(&parent.page_id).await)?;
        let space_key = client.space(&parent.space_id).await?.key;
        let key = self.auth.vault_key()?;
        let project_id = self.owner_project(slug).await?;
        // Held until the link is written, because a page without a link would be created again.
        let (id, file_guard) = self.lock_document(slug, document).await?;
        let handle = self.get_project_handle(slug).await?;
        let owner = Owner {
            project_id: &project_id,
            document_id: &id,
        };
        let ready = with_db(&handle, |conn| {
            check_expected(
                &handle.root_dir,
                conn,
                &id,
                Some(request.expected_hash.as_str()),
            )?;
            let (record, content) = sync_document(&handle.root_dir, conn, &id)?;
            // It would refuse the link after the page was created.
            if draft::of_document(conn, &id)?.is_some_and(|draft| draft.is_visible()) {
                return Err(draft_exists_error(&record.rel_path));
            }
            let unknown = remote_names(&content);
            if !unknown.is_empty() {
                return Err(blocked_by_files(&unknown));
            }
            let source = Source {
                handle: &handle,
                key: &key,
                owner,
                record: &record,
                content: &content,
            };
            let context = Context {
                site: client.site().to_string(),
                ..Context::default()
            };
            source.ready(conn, "", None, &context, &[])
        })
        .await?;
        let xhtml = &ready.published.xhtml;
        if xhtml.len() > MAX_NEW_PAGE_BYTES {
            return Err(EngineError::InvalidConfig(
                "A new page can have at most 5 MB".to_string(),
            ));
        }
        let created = client
            .create_page(
                &parent.space_id,
                &parent.id,
                request.draft,
                &ready.title,
                xhtml,
            )
            .await;
        let mut page = self.noted(created)?;
        let read = if request.draft {
            client.draft(&page.id).await
        } else {
            client.page(&page.id).await
        };
        match read {
            Ok(read) => page = read,
            Err(_) => {
                page.title.clone_from(&ready.title);
                page.xhtml.clone_from(xhtml);
                page.space_id.clone_from(&parent.space_id);
            }
        }
        page.status = if request.draft { "draft" } else { "current" }.to_string();
        let loaded = match self
            .load_page(&client, page.clone(), Some(Vec::new()))
            .await
        {
            Ok(loaded) => loaded,
            Err(_) => {
                let context = Context {
                    site: client.site().to_string(),
                    ..Context::default()
                };
                let (snapshot, report) = snapshot_of(&page, context, Vec::new())?;
                Loaded {
                    page,
                    space_key: space_key.clone(),
                    is_full_width: false,
                    snapshot,
                    report,
                }
            }
        };
        drop(handle);

        let (handle, write_guard) = self.lock_project(slug).await?;
        let base_version = loaded.snapshot.version;
        let has_uploads = !ready.uploads.is_empty();
        let linked = with_db(&handle, |conn| {
            let (record, content) = sync_document(&handle.root_dir, conn, &id)?;
            let url = page_url(client.site(), &space_key, &loaded.page.id);
            let content = with_link_fields(
                &content,
                &LinkInfo {
                    profile: &profile,
                    page_id: &loaded.page.id,
                    url: &url,
                    space_key: &space_key,
                    is_full_width: loaded.is_full_width,
                },
            );
            let row = PageRow {
                // The page is not complete before its files are there.
                base_local_hash: if has_uploads {
                    None
                } else {
                    Some(local_hash(&content, &record.rel_path)?)
                },
                ..new_row(&key, &project_id, &id, &profile, &url, &loaded)?
            };
            let applied = changes::apply(
                &handle.root_dir,
                &handle.config,
                conn,
                vec![Change::Update {
                    document_id: id.clone(),
                    content,
                }],
                &CommitInfo::sync("Create the page in Confluence"),
                Extra {
                    finish: Some(finish(row, Vec::new(), "published", CommitInfo::user(""))),
                    ..Extra::default()
                },
            )?;
            Ok(write_result(applied))
        })
        .await;
        drop((write_guard, file_guard, handle));
        self.changed(slug).await;
        let linked = linked?;
        if has_uploads {
            let request = PublishRequest {
                expected_hash: linked.hash,
                base_version,
                draft: request.draft,
                replace_draft: false,
            };
            return Box::pin(self.publish_document(slug, &id, &request)).await;
        }
        self.sync_state(slug, &id)
            .await?
            .ok_or(EngineError::NeedsBaseline)
    }
}
