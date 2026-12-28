//! What only agents need: batches, names and references.

use std::collections::BTreeSet;

use rusqlite::Connection;

use super::{KnowledgeEngine, check_expected, sync_order_after_moves, with_db};
use crate::{
    attachment::{self, Attachment, MAX_ATTACHMENT_BYTES},
    config::McpAccess,
    discovery::ProjectHandle,
    document::{
        DocumentRecord,
        changes::{self, Change, Extra},
        edit::{self, Edit},
        normalize_newlines, relocation, resolve_document_row, sync_document,
    },
    draft,
    error::{EngineError, Result},
    history::CommitInfo,
    path::RelPath,
};

/// The result of a change, and its commit. There is none if nothing changed.
#[derive(Debug, Clone)]
pub struct Committed<T> {
    pub value: T,
    pub commit_hash: Option<String>,
}

#[derive(Debug, Clone)]
pub enum BatchChange {
    Create {
        path: String,
        content: String,
    },
    Update {
        document: String,
        expected_hash: String,
        edits: Vec<Edit>,
    },
    Move {
        document: String,
        expected_hash: String,
        new_path: String,
        edits: Vec<Edit>,
    },
    Delete {
        document: String,
        expected_hash: String,
    },
}

impl BatchChange {
    fn document(&self) -> Option<&str> {
        match self {
            Self::Create { .. } => None,
            Self::Update { document, .. }
            | Self::Move { document, .. }
            | Self::Delete { document, .. } => Some(document),
        }
    }

    /// What names the change in an error message.
    fn name(&self) -> &str {
        match self {
            Self::Create { path, .. } => path,
            Self::Update { document, .. }
            | Self::Move { document, .. }
            | Self::Delete { document, .. } => document,
        }
    }
}

#[derive(Debug)]
pub struct BatchError {
    /// The position and the document of the change that caused it, if one did.
    pub change: Option<(usize, String)>,
    pub error: EngineError,
}

impl From<EngineError> for BatchError {
    fn from(error: EngineError) -> Self {
        Self {
            change: None,
            error,
        }
    }
}

pub struct BatchResult {
    pub commit_hash: Option<String>,
    /// One per change, in order. A deleted document is as it was.
    pub documents: Vec<DocumentRecord>,
    /// The paths of the deleted documents whose drafts went with them.
    pub deleted_drafts: Vec<String>,
}

fn at(changes: &[BatchChange], index: usize) -> impl Fn(EngineError) -> BatchError {
    let change = (index, changes[index].name().to_string());
    move |error| BatchError {
        change: Some(change.clone()),
        error,
    }
}

/// The change for the write path, or `None` if a move would change nothing.
fn prepare(
    handle: &ProjectHandle,
    conn: &mut Connection,
    change: &BatchChange,
    id: Option<&str>,
) -> Result<Option<Change>> {
    let root = &handle.root_dir;
    let Some(id) = id else {
        let BatchChange::Create { path, content } = change else {
            unreachable!("only a new document has no ID");
        };
        return Ok(Some(Change::Create {
            rel_path: RelPath::parse_doc(path)?,
            content: content.clone(),
            id: None,
        }));
    };
    match change {
        BatchChange::Create { .. } => unreachable!("a new document has no ID"),
        BatchChange::Update {
            expected_hash,
            edits,
            ..
        } => {
            check_expected(root, conn, id, Some(expected_hash))?;
            let (record, content) = sync_document(root, conn, id)?;
            Ok(Some(Change::Update {
                document_id: record.id,
                content: edit::apply_all(&normalize_newlines(&content), edits, &record.rel_path)?,
            }))
        }
        BatchChange::Move {
            expected_hash,
            new_path,
            edits,
            ..
        } => {
            check_expected(root, conn, id, Some(expected_hash))?;
            let record = resolve_document_row(conn, id)?;
            relocation(root, conn, &record, new_path, None, edits)
        }
        BatchChange::Delete { expected_hash, .. } => {
            check_expected(root, conn, id, Some(expected_hash))?;
            Ok(Some(Change::Delete {
                document_id: resolve_document_row(conn, id)?.id,
            }))
        }
    }
}

impl KnowledgeEngine {
    pub fn mcp_path(&self) -> &str {
        &self.mcp_path
    }

    pub async fn project_id(&self, slug: &str) -> String {
        self.known_id(slug)
            .await
            .unwrap_or_else(|| slug.to_string())
    }

    pub fn address(&self) -> Option<&str> {
        self.address.get().map(String::as_str)
    }

    /// Every attachment of a project, of documents and of drafts.
    pub async fn attachments(&self, slug: &str) -> Result<Vec<Attachment>> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| attachment::list(conn)).await
    }

    pub async fn draft_path(&self, slug: &str, draft_id: &str) -> Result<String> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| Ok(draft::get(conn, draft_id)?.rel_path)).await
    }

    /// The bytes of a file in `_assets/`.
    pub async fn asset(&self, slug: &str, rel_path: &str) -> Result<Vec<u8>> {
        let handle = self.get_project_handle(slug).await?;
        let path = attachment::asset_path(&handle.root_dir, rel_path)?;
        let missing = || EngineError::AttachmentNotFound(rel_path.to_string());
        let meta = std::fs::symlink_metadata(&path).map_err(|_| missing())?;
        if !meta.is_file() {
            return Err(missing());
        }
        if meta.len() > MAX_ATTACHMENT_BYTES {
            return Err(EngineError::AttachmentTooLarge(
                MAX_ATTACHMENT_BYTES / 1024 / 1024,
            ));
        }
        attachment::read_asset(&handle.root_dir, rel_path).ok_or_else(missing)
    }

    /// Read for every request, so that a change of `config.yaml` works at once.
    pub async fn mcp_access(&self) -> McpAccess {
        self.root_config.read().await.server.mcp_access
    }

    /// The folder name of a project that is named by its ID or folder name.
    pub async fn project_slug(&self, reference: &str) -> Result<String> {
        if let Ok(slug) = self.resolve_project_slug(reference).await {
            return Ok(slug);
        }
        if self.projects.read().await.contains_key(reference) {
            return Ok(reference.to_string());
        }
        Err(EngineError::ProjectNotFound(reference.to_string()))
    }

    /// All changes become one commit, or none is applied.
    pub async fn batch_change(
        &self,
        slug: &str,
        batch: &[BatchChange],
        info: &CommitInfo,
    ) -> std::result::Result<BatchResult, BatchError> {
        let handle = self.get_project_handle(slug).await?;
        let mut ids = Vec::with_capacity(batch.len());
        let mut keys = BTreeSet::new();
        {
            let conn = handle.conn.lock().await;
            let mut seen = BTreeSet::new();
            for (index, change) in batch.iter().enumerate() {
                let id = match change.document() {
                    Some(reference) => {
                        let record =
                            resolve_document_row(&conn, reference).map_err(at(batch, index))?;
                        if !seen.insert(record.id.clone()) {
                            return Err(at(batch, index)(EngineError::InvalidConfig(
                                "each document may occur only once".to_string(),
                            )));
                        }
                        keys.insert(record.id.clone());
                        Some(record.id)
                    }
                    None => None,
                };
                match change {
                    BatchChange::Create { path, .. } | BatchChange::Move { new_path: path, .. } => {
                        keys.insert(path.clone());
                    }
                    BatchChange::Update { .. } | BatchChange::Delete { .. } => {}
                }
                ids.push(id);
            }
        }
        drop(handle);
        let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
        let _file_guards = self.lock_files(slug, &keys)?;
        let (handle, _write_guard) = self.lock_project(slug).await?;

        let result = with_db(&handle, |conn| {
            let mut changes = Vec::with_capacity(batch.len());
            // Where the document of each change is in the result of the write path.
            let mut slots = Vec::with_capacity(batch.len());
            let mut unchanged = Vec::new();
            let mut moved = Vec::new();
            let mut deleted_drafts = Vec::new();
            for (index, (change, id)) in batch.iter().zip(&ids).enumerate() {
                let old = match id {
                    Some(id) => resolve_document_row(conn, id).ok(),
                    None => None,
                };
                if let Some(old) = &old
                    && draft::has_changes(conn, &old.id)?
                {
                    match change {
                        // The write path would not say which change it was.
                        BatchChange::Update { .. } => {
                            let error = changes::draft_exists_error(&old.rel_path);
                            return Ok(Err(at(batch, index)(error)));
                        }
                        BatchChange::Delete { .. } => deleted_drafts.push(old.rel_path.clone()),
                        BatchChange::Create { .. } | BatchChange::Move { .. } => {}
                    }
                }
                match prepare(&handle, conn, change, id.as_deref()) {
                    Ok(Some(prepared)) => {
                        if matches!(prepared, Change::Move { .. } | Change::Delete { .. })
                            && let Some(old) = old
                        {
                            moved.push((old.rel_path, changes.len()));
                        }
                        slots.push(Ok(changes.len()));
                        changes.push(prepared);
                    }
                    Ok(None) => {
                        slots.push(Err(unchanged.len()));
                        unchanged.push(old.expect("an unchanged document exists"));
                    }
                    Err(error) => return Ok(Err(at(batch, index)(error))),
                }
            }
            let deleted: Vec<bool> = changes
                .iter()
                .map(|c| matches!(c, Change::Delete { .. }))
                .collect();
            let extra = Extra::default();
            let refused = extra.refused.clone();
            let applied = match changes::apply(
                &handle.root_dir,
                &handle.config,
                conn,
                changes,
                info,
                extra,
            ) {
                Ok(applied) => applied,
                Err(error) => {
                    let index = refused
                        .get()
                        .and_then(|at| slots.iter().position(|slot| *slot == Ok(*at)));
                    return match index {
                        Some(index) => Ok(Err(at(batch, index)(error))),
                        None => Err(error),
                    };
                }
            };
            let order_moves: Vec<(&str, Option<&str>)> = moved
                .iter()
                .map(|(old_path, slot)| {
                    let new_path =
                        (!deleted[*slot]).then(|| applied.documents[*slot].rel_path.as_str());
                    (old_path.as_str(), new_path)
                })
                .collect();
            sync_order_after_moves(&handle.root_dir, &order_moves);
            Ok(Ok(BatchResult {
                deleted_drafts,
                commit_hash: applied.commit.map(|commit| commit.hash),
                documents: slots
                    .into_iter()
                    .map(|slot| match slot {
                        Ok(applied_at) => applied.documents[applied_at].clone(),
                        Err(unchanged_at) => unchanged[unchanged_at].clone(),
                    })
                    .collect(),
            }))
        })
        .await;
        self.changed(slug).await;
        result?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        engine::tests::Fixture,
        error::StaleReason,
        history::{Commit, CommitFilter},
    };

    fn edit(old: &str, new: &str) -> Edit {
        Edit {
            old_string: old.to_string(),
            new_string: new.to_string(),
            replace_all: false,
        }
    }

    fn update(document: &str, hash: &str, edits: Vec<Edit>) -> BatchChange {
        BatchChange::Update {
            document: document.to_string(),
            expected_hash: hash.to_string(),
            edits,
        }
    }

    fn rename(document: &str, hash: &str, new_path: &str) -> BatchChange {
        BatchChange::Move {
            document: document.to_string(),
            expected_hash: hash.to_string(),
            new_path: new_path.to_string(),
            edits: Vec::new(),
        }
    }

    fn delete(document: &str, hash: &str) -> BatchChange {
        BatchChange::Delete {
            document: document.to_string(),
            expected_hash: hash.to_string(),
        }
    }

    fn agent() -> CommitInfo {
        CommitInfo::agent("claude", "Why")
    }

    impl Fixture {
        async fn batch(
            &self,
            changes: &[BatchChange],
        ) -> std::result::Result<BatchResult, BatchError> {
            self.engine.batch_change("proj", changes, &agent()).await
        }

        async fn newest(&self, slug: &str) -> Commit {
            let page = self
                .engine
                .list_commits(slug, CommitFilter::default(), 1, None)
                .await
                .unwrap();
            page.commits.into_iter().next().unwrap()
        }

        async fn assert_by_agent(&self, slug: &str, commit_hash: Option<String>) {
            let commit = self.newest(slug).await;
            assert_eq!(Some(commit.hash), commit_hash);
            assert_eq!(
                (
                    commit.author_type.as_str(),
                    commit.author_name.as_str(),
                    commit.summary.as_str()
                ),
                ("agent", "claude", "Why")
            );
        }

        async fn paths(&self) -> Vec<String> {
            let docs = self.all("proj").await;
            docs.into_iter().map(|d| d.rel_path).collect()
        }

        async fn order(&self) -> Vec<String> {
            self.engine.get_project_summary("proj").await.unwrap().order
        }

        async fn set_order(&self, paths: &[&str]) {
            let paths: Vec<String> = paths.iter().map(ToString::to_string).collect();
            self.engine
                .reorder_entries("proj", None, &paths)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn a_batch_is_one_commit_by_the_agent() {
        let f = Fixture::new().await;
        let a = f.create("a.md", "one two").await;
        let b = f.create("b.md", "text").await;
        let c = f.create("c.md", "text").await;
        let draft = f.open_draft(&c.id).await.draft.draft_id;
        f.type_text(&draft, "!").await;
        let commits = f.summaries().await.len();

        let done = f
            .batch(&[
                BatchChange::Create {
                    path: "x/new.md".into(),
                    content: "new".into(),
                },
                // The second edit needs the result of the first.
                update(
                    "a.md",
                    &a.hash,
                    vec![edit("one", "1"), edit("1 two", "1 2")],
                ),
                BatchChange::Move {
                    document: b.id.clone(),
                    expected_hash: b.hash.clone(),
                    new_path: "x/b.md".into(),
                    edits: vec![edit("text", "moved")],
                },
                delete("c.md", &c.hash),
            ])
            .await
            .unwrap();

        assert_eq!(f.summaries().await.len(), commits + 1);
        f.assert_by_agent("proj", done.commit_hash).await;
        assert_eq!(f.paths().await, ["a.md", "x/b.md", "x/new.md"]);
        assert!(f.read("proj/a.md").ends_with("1 2"));
        assert!(f.read("proj/x/b.md").ends_with("moved"));
        let results: Vec<&str> = done.documents.iter().map(|d| d.rel_path.as_str()).collect();
        assert_eq!(results, ["x/new.md", "a.md", "x/b.md", "c.md"]);
        assert_eq!(done.documents[2].id, b.id);
        assert_eq!(done.deleted_drafts, ["c.md"]);
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn a_batch_with_one_invalid_change_does_nothing_and_names_it() {
        let f = Fixture::new().await;
        let a = f.create("a.md", "text").await;
        let b = f.create("b.md", "text").await;
        let draft = f.create("draft.md", "text").await;
        let id = f.open_draft(&draft.id).await.draft.draft_id;
        f.type_text(&id, "!").await;
        let before = (f.summaries().await, f.read("proj/a.md"), f.paths().await);

        let valid = || update("a.md", &a.hash, vec![edit("text", "new")]);
        for (change, code) in [
            (delete("b.md", "old"), "STALE_VERSION"),
            (
                update("b.md", &b.hash, vec![edit("missing", "x")]),
                "TEXT_NOT_FOUND",
            ),
            (
                update("draft.md", &draft.hash, vec![edit("text", "x")]),
                "DRAFT_EXISTS",
            ),
            (rename("draft.md", &draft.hash, "x.md"), "DRAFT_EXISTS"),
            (delete("none.md", "x"), "NOT_FOUND"),
            (rename("b.md", &b.hash, "../b.md"), "INVALID_INPUT"),
            // The same document by its ID.
            (delete(&a.id, &a.hash), "INVALID_INPUT"),
        ] {
            let name = change.name().to_string();
            let failed = f.batch(&[valid(), change]).await.err().unwrap();
            assert_eq!(failed.error.code(), code, "{name}: {}", failed.error);
            assert_eq!(failed.change, Some((1, name)));
        }
        let taken = [valid(), rename("b.md", &b.hash, "draft.md")];
        let failed = f.batch(&taken).await.err().unwrap();
        assert_eq!(failed.error.code(), "ALREADY_EXISTS");

        let after = (f.summaries().await, f.read("proj/a.md"), f.paths().await);
        assert_eq!(after, before);
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn two_documents_can_swap_their_paths_and_places() {
        let f = Fixture::new().await;
        let a = f.create("a.md", "text a").await;
        let b = f.create("b.md", "text b").await;
        f.create("c.md", "text c").await;
        f.set_order(&["b.md", "c.md", "a.md"]).await;

        f.batch(&[
            rename("a.md", &a.hash, "b.md"),
            rename("b.md", &b.hash, "a.md"),
        ])
        .await
        .unwrap();
        assert!(f.read("proj/a.md").ends_with("text b"));
        assert!(f.read("proj/b.md").ends_with("text a"));
        assert_eq!(f.order().await, ["b.md", "c.md", "a.md"]);
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn a_document_keeps_its_place_if_it_takes_the_path_of_another() {
        let f = Fixture::new().await;
        let a = f.create("a.md", "text a").await;
        let b = f.create("b.md", "text b").await;
        f.create("z.md", "text z").await;
        f.set_order(&["b.md", "z.md", "a.md"]).await;

        f.batch(&[delete("a.md", &a.hash), rename("b.md", &b.hash, "a.md")])
            .await
            .unwrap();
        assert_eq!(f.order().await, ["a.md", "z.md"]);
    }

    #[tokio::test]
    async fn a_batch_that_changes_nothing_has_no_commit() {
        let f = Fixture::new().await;
        let a = f.create("a.md", "text").await;
        let commits = f.summaries().await;
        let done = f.batch(&[rename("a.md", &a.hash, "a.md")]).await.unwrap();
        assert_eq!(done.commit_hash, None);
        assert_eq!(done.documents[0].hash, a.hash);
        assert_eq!(f.summaries().await, commits);
    }

    #[tokio::test]
    async fn an_outdated_hash_is_reported_before_the_text_is_searched() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        // Not scanned yet.
        f.write("proj/a.md", "outside");
        let failed = f
            .engine
            .edit_document("proj", "a.md", &[edit("text", "new")], &doc.hash, &agent())
            .await
            .err()
            .unwrap();
        assert!(matches!(
            failed,
            EngineError::StaleVersion {
                reason: StaleReason::DocumentChanged,
                ..
            }
        ));
        assert_eq!(f.read("proj/a.md"), "outside");
        assert_eq!(f.summaries().await[0], "Edit a.md outside the app");
    }

    #[tokio::test]
    async fn a_document_with_crlf_can_be_edited_over_several_lines() {
        let f = Fixture::new().await;
        f.create("a.md", "x").await;
        f.write("proj/a.md", "one\r\ntwo\r\nthree\r\n");
        let doc = f.engine.read_document("proj", "a.md").await.unwrap();
        let edits = [edit("one\ntwo", "1\n2")];
        let edited = f
            .engine
            .edit_document("proj", "a.md", &edits, &doc.hash, &agent())
            .await
            .unwrap();
        assert_eq!(f.read("proj/a.md"), "1\n2\nthree\n");
        f.assert_by_agent("proj", edited.commit_hash).await;
    }

    #[tokio::test]
    async fn of_two_edits_with_the_same_hash_only_one_succeeds() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "text").await;
        let (info, one, two) = (agent(), [edit("text", "one")], [edit("text", "two")]);
        let (first, second) = tokio::join!(
            f.engine
                .edit_document("proj", "a.md", &one, &doc.hash, &info),
            f.engine
                .edit_document("proj", "a.md", &two, &doc.hash, &info),
        );
        let failed = match (first, second) {
            (Ok(_), Err(err)) | (Err(err), Ok(_)) => err,
            _ => panic!("exactly one has to succeed"),
        };
        assert!(
            ["STALE_VERSION", "WRITE_IN_PROGRESS"].contains(&failed.code()),
            "{failed}"
        );
        f.assert_consistent("proj").await;
    }

    #[tokio::test]
    async fn every_change_of_an_agent_has_its_name_and_commit() {
        let f = Fixture::new().await;
        let e = &f.engine;
        e.create_project("other", "Other", None).await.unwrap();
        let info = agent();

        let created = e.create_document_as("proj", "a.md", "x", &info).await;
        let created = created.unwrap();
        f.assert_by_agent("proj", created.commit_hash).await;
        let hash = created.value.hash;

        let moved = e
            .move_document_as("proj", "a.md", "b.md", Some(&hash), &info)
            .await
            .unwrap();
        f.assert_by_agent("proj", moved.commit_hash).await;
        let same = e
            .move_document_as("proj", "b.md", "b.md", Some(&hash), &info)
            .await
            .unwrap();
        assert_eq!(same.commit_hash, None);

        let away = e
            .move_document_across_projects_as("proj", "b.md", "other", "c.md", Some(&hash), &info)
            .await
            .unwrap();
        assert_ne!(away.value.id, created.value.id);
        f.assert_by_agent("other", away.commit_hash).await;
        assert_eq!(f.newest("proj").await.author_name, "claude");

        let draft = f
            .engine
            .edit_draft("other", "c.md", &[edit("x", "y")], &info)
            .await;
        draft.unwrap();
        let deleted = e
            .delete_document_as("other", "c.md", Some(&away.value.hash), &info)
            .await
            .unwrap();
        assert!(deleted.value.1, "the draft went with it");
        f.assert_by_agent("other", deleted.commit_hash).await;
    }

    #[tokio::test]
    async fn a_project_is_found_by_id_and_by_folder_name() {
        let f = Fixture::new().await;
        let id = f.engine.project_id("proj").await;
        assert_ne!(id, "proj");
        assert_eq!(f.engine.project_slug(&id).await.unwrap(), "proj");
        assert_eq!(f.engine.project_slug("proj").await.unwrap(), "proj");
        assert!(matches!(
            f.engine.project_slug("none").await,
            Err(EngineError::ProjectNotFound(_))
        ));
    }

    #[tokio::test]
    async fn only_files_in_assets_can_be_read() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "x").await;
        let draft = f.open_draft(&doc.id).await.draft.draft_id;
        let (added, _) = f.upload(&draft, "a b.txt", b"data").await;
        let bytes = f.engine.asset("proj", &added.rel_path).await.unwrap();
        assert_eq!(bytes, b"data");
        for path in [
            "config.yaml",
            "../config.yaml",
            "_assets/../config.yaml",
            "_assets/none/x.png",
            "_assets",
            "a.md",
            "/etc/hosts",
        ] {
            assert!(f.engine.asset("proj", path).await.is_err(), "{path}");
        }
    }
}
