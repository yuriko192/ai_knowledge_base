//! Looking at a page as it is in Confluence, and bringing its changes into the document.

use std::path::Path;

use diffy::{ConflictStyle, MergeOptions};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Value, json};

use super::{
    Files, Opened, Placed, SyncState, Target, finish, open_page, place, state_of, tokens,
    with_body, write_result,
};
use crate::{
    attachment,
    auth::vault::VaultKey,
    confluence::{
        client::RemoteFile,
        links::remote_names,
        store::{self, Kind, Owner, PageRow, Snapshot, local_hash},
    },
    db::utc_now_rfc3339,
    document::{
        DocumentRecord, DocumentWriteResult,
        changes::{self, Change, Extra, draft_exists_error},
        parse_frontmatter, resolve_document_row, split_frontmatter, sync_document,
    },
    draft,
    engine::{
        KnowledgeEngine, check_expected,
        drafts::{CONFLICT_END, CONFLICT_MIDDLE, CONFLICT_START},
        with_db,
    },
    error::{EngineError, Result},
    history::{CommitInfo, diff},
    path::RelPath,
};

/// What changed on both sides since the last common version.
#[derive(Debug, Clone, Serialize)]
pub struct ChangeReview {
    pub state: SyncState,
    pub document_hash: String,
    pub changed_at: String,
    pub in_confluence: Vec<Vec<diff::Row>>,
    pub in_document: Vec<Vec<diff::Row>>,
    /// Files that are new or have a new version in Confluence.
    pub files: Vec<String>,
    pub has_local_draft: bool,
}

/// What linking an existing document would do.
#[derive(Debug, Clone, Serialize)]
pub struct LinkReview {
    pub page: super::PagePreview,
    pub document_hash: String,
    /// From the document to the page.
    pub difference: Vec<Vec<diff::Row>>,
}

/// A page as it was at the last check.
#[derive(Debug, Clone, Serialize)]
pub struct PageView {
    pub title: String,
    pub version: i64,
    pub changed_at: String,
    /// With the links of the document. A file that is only in Confluence has a `confluence:` link.
    pub body: String,
    pub files: Vec<RemoteFile>,
    /// From the document to the page.
    pub difference: Vec<Vec<diff::Row>>,
}

pub struct FileView {
    pub filename: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Settled {
    #[serde(flatten)]
    pub document: DocumentWriteResult,
    /// `confluence:` links to files that the page does not have. They have to be removed by hand.
    pub unknown_files: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Settle {
    TakePage,
    KeepDocument,
}

/// The title counts as text, so that a difference shows it.
pub(super) fn text_of(title: &str, body: &str) -> String {
    format!("title: {title}\n\n{}\n", body.trim())
}

/// A linked document with its page.
pub(super) struct Both {
    pub opened: Opened,
    pub record: DocumentRecord,
    pub content: String,
    pub title: String,
    pub has_local_draft: bool,
}

impl Both {
    pub(super) fn read(
        root: &Path,
        conn: &mut Connection,
        key: &VaultKey,
        project_id: &str,
        document: &str,
    ) -> Result<Self> {
        let id = resolve_document_row(conn, document)?.id;
        let (record, content) = sync_document(root, conn, &id)?;
        let owner = Owner {
            project_id,
            document_id: &id,
        };
        let title = parse_frontmatter(&content, &RelPath::parse(&record.rel_path)?)
            .title
            .unwrap_or_default();
        Ok(Self {
            opened: open_page(conn, key, owner)?,
            has_local_draft: draft::of_document(conn, &id)?.is_some_and(|d| d.is_visible()),
            record,
            content,
            title,
        })
    }

    pub(super) fn body(&self) -> &str {
        split_frontmatter(&self.content).1
    }

    pub(super) fn target<'a>(&'a self, project_id: &'a str) -> Target<'a> {
        Target {
            owner: Owner {
                project_id,
                document_id: &self.record.id,
            },
            page_id: &self.opened.row.page_id,
            rel_path: &self.record.rel_path,
            content: &self.content,
        }
    }

    /// The body of a snapshot with the links of the document.
    pub(super) fn localized(
        &self,
        conn: &Connection,
        key: &VaultKey,
        project_id: &str,
        snapshot: &Snapshot,
    ) -> Result<String> {
        let target = self.target(project_id);
        let placed = place(conn, key, target, snapshot, Files::new(), &[])?;
        Ok(placed.names.localize(&snapshot.body))
    }

    fn state(&self, root: &Path, conn: &Connection) -> Result<SyncState> {
        state_of(root, conn, &self.record.id, &self.record.rel_path)?
            .ok_or(EngineError::NeedsBaseline)
    }
}

/// The changed files in Confluence by name.
fn changed_files(base: &Snapshot, latest: &Snapshot) -> Vec<String> {
    latest
        .files
        .iter()
        .filter(|file| !base.files.contains(file))
        .map(|file| file.filename.clone())
        .collect()
}

impl KnowledgeEngine {
    pub async fn review_link(
        &self,
        slug: &str,
        document: &str,
        address: &str,
        profile: Option<&str>,
    ) -> Result<LinkReview> {
        let (preview, loaded) = self.load_preview(slug, address, profile).await?;
        let key = self.auth.vault_key()?;
        let project_id = self.owner_project(slug).await?;
        let handle = self.get_project_handle(slug).await?;
        let (document_hash, difference) = with_db(&handle, |conn| {
            let id = resolve_document_row(conn, document)?.id;
            let (record, content) = sync_document(&handle.root_dir, conn, &id)?;
            let target = Target {
                owner: Owner {
                    project_id: &project_id,
                    document_id: &id,
                },
                page_id: &preview.page_id,
                rel_path: &record.rel_path,
                content: &content,
            };
            let snapshot = &loaded.snapshot;
            let placed = place(conn, &key, target, snapshot, Files::new(), &[])?;
            let page = text_of(&snapshot.title, &placed.names.localize(&snapshot.body));
            let ours = text_of(&record.title, split_frontmatter(&content).1);
            Ok((record.hash, diff::side_by_side(&ours, &page)))
        })
        .await?;
        Ok(LinkReview {
            page: preview,
            document_hash,
            difference,
        })
    }

    /// `None` for a draft that does not exist.
    pub async fn confluence_view(
        &self,
        slug: &str,
        document: &str,
        draft: bool,
    ) -> Result<Option<PageView>> {
        let key = self.auth.vault_key()?;
        let project_id = self.owner_project(slug).await?;
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let both = Both::read(&handle.root_dir, conn, &key, &project_id, document)?;
            let opened = &both.opened;
            let snapshot = if draft {
                opened.draft.as_ref()
            } else {
                Some(opened.latest.as_ref().unwrap_or(&opened.base))
            };
            let Some(snapshot) = snapshot else {
                return Ok(None);
            };
            let body = both.localized(conn, &key, &project_id, snapshot)?;
            let ours = text_of(&both.title, both.body());
            Ok(Some(PageView {
                title: snapshot.title.clone(),
                version: snapshot.version,
                changed_at: snapshot.changed_at.clone(),
                difference: diff::side_by_side(&ours, &text_of(&snapshot.title, &body)),
                body,
                files: snapshot.files.clone(),
            }))
        })
        .await
    }

    /// A file of a page that is not saved in the project. Loaded at the first use.
    pub async fn confluence_file(
        &self,
        slug: &str,
        document: &str,
        attachment_id: &str,
        version: i64,
    ) -> Result<FileView> {
        let key = self.auth.vault_key()?;
        let project_id = self.owner_project(slug).await?;
        let handle = self.get_project_handle(slug).await?;
        let not_found = || EngineError::AttachmentNotFound(attachment_id.to_string());
        let (row, file) = with_db(&handle, |conn| {
            let id = resolve_document_row(conn, document)?.id;
            let owner = Owner {
                project_id: &project_id,
                document_id: &id,
            };
            let opened = open_page(conn, &key, owner)?;
            let file = [opened.latest, opened.draft, Some(opened.base)]
                .into_iter()
                .flatten()
                .flat_map(|snapshot| snapshot.files)
                .find(|file| file.id == attachment_id && file.version == version)
                .ok_or_else(not_found)?;
            Ok((opened.row, file))
        })
        .await?;
        let owner = Owner {
            project_id: &project_id,
            document_id: &row.document_id,
        };
        let cached = with_db(&handle, |conn| store::cached_file(conn, &key, owner, &file)).await?;
        let bytes = match cached {
            Some(bytes) => bytes,
            None => {
                let client = self.confluence_client(&row.profile).await?;
                let bytes = self.noted(client.download(&row.page_id, &file).await)?;
                with_db(&handle, |conn| {
                    store::cache_file(conn, &key, owner, &file, &bytes)
                })
                .await?;
                bytes
            }
        };
        Ok(FileView {
            filename: file.filename,
            bytes,
        })
    }

    pub async fn review_changes(&self, slug: &str, document: &str) -> Result<ChangeReview> {
        let key = self.auth.vault_key()?;
        let project_id = self.owner_project(slug).await?;
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let both = Both::read(&handle.root_dir, conn, &key, &project_id, document)?;
            let latest = both.opened.latest.as_ref().ok_or(EngineError::NotDrifted)?;
            let base = &both.opened.base;
            let text = |conn: &Connection, snapshot: &Snapshot| {
                let body = both.localized(conn, &key, &project_id, snapshot)?;
                Ok::<_, EngineError>(text_of(&snapshot.title, &body))
            };
            let old = text(conn, base)?;
            Ok(ChangeReview {
                state: both.state(&handle.root_dir, conn)?,
                document_hash: both.record.hash.clone(),
                changed_at: latest.changed_at.clone(),
                in_confluence: diff::side_by_side(&old, &text(conn, latest)?),
                in_document: diff::side_by_side(&old, &text_of(&both.title, both.body())),
                files: changed_files(base, latest),
                has_local_draft: both.has_local_draft,
            })
        })
        .await
    }

    /// Merges the page into a new draft, and returns the ID of the draft. A conflict stays in the
    /// text, and the draft cannot be saved while it is there.
    pub async fn merge_into_draft(
        &self,
        slug: &str,
        document: &str,
        expected_hash: &str,
        version: i64,
    ) -> Result<String> {
        let key = self.auth.vault_key()?;
        let project_id = self.owner_project(slug).await?;
        let (id, _file_guard) = self.lock_document(slug, document).await?;
        let (handle, _write_guard) = self.lock_project(slug).await?;
        let result = with_db(&handle, |conn| {
            check_expected(&handle.root_dir, conn, &id, Some(expected_hash))?;
            let both = Both::read(&handle.root_dir, conn, &key, &project_id, &id)?;
            if both.has_local_draft {
                return Err(draft_exists_error(&both.record.rel_path));
            }
            let latest = seen_page(&both.opened, version)?;
            let base = &both.opened.base;
            let old = both.localized(conn, &key, &project_id, base)?;
            let new = both.localized(conn, &key, &project_id, latest)?;
            let line_end = |text: &str| format!("{}\n", text.trim());
            let (old, ours, new) = (line_end(&old), line_end(both.body()), line_end(&new));
            let merged = MergeOptions::new()
                .set_conflict_style(ConflictStyle::Merge)
                .set_conflict_marker_length(MARKER_LENGTH)
                .merge(&old, &ours, &new)
                .unwrap_or_else(|conflicts| with_named_sides(&conflicts));
            // A title that both sides changed stays as it is here, because it cannot hold a
            // conflict.
            let title = if both.title == base.title {
                &latest.title
            } else {
                &both.title
            };
            let text = with_body(&both.content, title, &merged);
            let (draft, _) = draft::open_for_document(conn, &both.record, &both.content)?;
            let change = replace_all(&draft.content, &text);
            let author = CommitInfo::user("");
            self.accept_changes(
                slug,
                conn,
                &draft,
                draft.version,
                "confluence",
                vec![change],
                &author,
            )?;
            Ok(draft.draft_id)
        })
        .await;
        self.publish(slug).await;
        result
    }

    /// Replaces the document with the page.
    pub async fn take_over_page(
        &self,
        slug: &str,
        document: &str,
        expected_hash: &str,
        version: i64,
    ) -> Result<Settled> {
        self.settle(
            slug,
            document,
            expected_hash,
            version,
            Settle::TakePage,
            &CommitInfo::user(""),
            None,
        )
        .await
    }

    /// Makes the page the new baseline, after its changes were merged into the document.
    pub async fn resolve_drift(
        &self,
        slug: &str,
        document: &str,
        expected_hash: &str,
        version: i64,
    ) -> Result<Settled> {
        self.settle(
            slug,
            document,
            expected_hash,
            version,
            Settle::KeepDocument,
            &CommitInfo::user(""),
            None,
        )
        .await
    }

    /// Like `resolve_drift`, for an agent that has a token.
    pub async fn resolve_drift_as_agent(
        &self,
        slug: &str,
        document: &str,
        token: &str,
        handle: &str,
        expected_hash: &str,
        author: &CommitInfo,
    ) -> Result<Settled> {
        let (version, mac) = self.token_target(slug, document, token, handle).await?;
        self.settle(
            slug,
            document,
            expected_hash,
            version,
            Settle::KeepDocument,
            author,
            Some(mac),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn settle(
        &self,
        slug: &str,
        document: &str,
        expected_hash: &str,
        version: i64,
        how: Settle,
        author: &CommitInfo,
        token_mac: Option<String>,
    ) -> Result<Settled> {
        let key = self.auth.vault_key()?;
        let project_id = self.owner_project(slug).await?;
        let handle = self.get_project_handle(slug).await?;
        let before = with_db(&handle, |conn| {
            Both::read(&handle.root_dir, conn, &key, &project_id, document)
        })
        .await?;
        let latest = seen_page(&before.opened, version)?;
        // Checked again when the result is written.
        if before.record.hash != expected_hash {
            return Err(EngineError::stale(
                crate::error::StaleReason::DocumentChanged,
                before.record.hash,
            ));
        }
        let wanted = match how {
            Settle::TakePage => remote_names(&latest.body),
            Settle::KeepDocument => remote_names(&before.content),
        };
        let mut missing = latest.files.clone();
        missing.retain(|file| wanted.contains(&file.filename));
        let files = if missing.is_empty() {
            Files::new()
        } else {
            let client = self.confluence_client(&before.opened.row.profile).await?;
            let row = &before.opened.row;
            let owner = Owner {
                project_id: &project_id,
                document_id: &row.document_id,
            };
            let files = self.load_files(&client, &handle, &row.page_id, Some(owner), missing);
            self.noted(files.await)?
        };
        let sealed = before.opened.row.latest_enc.clone();
        let id = before.record.id.clone();
        drop(handle);

        let _file_guard = self.lock_files(slug, &[&id])?;
        let (handle, _write_guard) = self.lock_project(slug).await?;
        let result = with_db(&handle, |conn| {
            check_expected(&handle.root_dir, conn, &id, Some(expected_hash))?;
            let both = Both::read(&handle.root_dir, conn, &key, &project_id, &id)?;
            if both.opened.row.latest_enc != sealed {
                return Err(EngineError::ConfluenceChanged);
            }
            let target = both.target(&project_id);
            let Placed {
                mut names,
                assets,
                marks,
            } = place(conn, &key, target, latest, files, &wanted)?;
            let page = with_body(&both.content, &latest.title, &names.localize(&latest.body));
            let base_local_hash = Some(local_hash(&page, &both.record.rel_path)?);
            let (content, summary) = match how {
                Settle::TakePage => (page, "Take over Confluence"),
                Settle::KeepDocument => {
                    // Only the files are new. A link that the user wrote stays as it is.
                    names.pages.clear();
                    (names.localize(&both.content), "Merge Confluence")
                }
            };
            let unknown_files = remote_names(&content);
            let row = PageRow {
                base_version: Some(latest.version),
                base_enc: Some(target.owner.seal(&key, Kind::Base, latest)?),
                base_local_hash,
                latest_version: None,
                latest_enc: None,
                drifted: false,
                last_synced_at: Some(utc_now_rfc3339()),
                ..both.opened.row.clone()
            };
            let saved = finish(row, marks, "resolved", author.clone());
            let applied = changes::apply(
                &handle.root_dir,
                &handle.config,
                conn,
                vec![Change::Update {
                    document_id: id.clone(),
                    content,
                }],
                &CommitInfo::sync(format!("{summary}, version {}", latest.version)),
                Extra {
                    assets,
                    finish: Some(Box::new(move |conn, applied| {
                        if let Some(mac) = token_mac {
                            tokens::mark_used(conn, &mac)?;
                        }
                        saved(conn, applied)
                    })),
                    ..Extra::default()
                },
            )?;
            Ok(Settled {
                document: write_result(applied),
                unknown_files,
            })
        })
        .await;
        self.changed(slug).await;
        result
    }
}

/// The changed page, if it is still the version that the user looked at.
fn seen_page(opened: &Opened, version: i64) -> Result<&Snapshot> {
    let latest = opened.latest.as_ref().ok_or(EngineError::NotDrifted)?;
    if latest.version == version {
        Ok(latest)
    } else {
        Err(EngineError::ConfluenceChanged)
    }
}

/// Long markers, so that no line of a document, such as the underline of a heading, looks like
/// one.
const MARKER_LENGTH: usize = 32;

fn with_named_sides(merged: &str) -> String {
    let start = format!("{} ours", "<".repeat(MARKER_LENGTH));
    let middle = "=".repeat(MARKER_LENGTH);
    let end = format!("{} theirs", ">".repeat(MARKER_LENGTH));
    let mut out = String::with_capacity(merged.len());
    for line in merged.split_inclusive('\n') {
        let text = line.trim_end();
        let named = if text == start {
            CONFLICT_START
        } else if text == middle {
            CONFLICT_MIDDLE
        } else if text == end {
            CONFLICT_END
        } else {
            out.push_str(line);
            continue;
        };
        out.push_str(named);
        out.push('\n');
    }
    out
}

fn replace_all(old: &str, new: &str) -> Value {
    let mut section = vec![json!(old.encode_utf16().count())];
    section.extend(new.split('\n').map(Value::from));
    json!([section])
}

/// The type of a file for a browser, from its bytes like for `_assets/`.
impl FileView {
    pub fn mime_type(&self) -> &'static str {
        attachment::mime_type(&self.bytes, &self.filename)
    }
}
