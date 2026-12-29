//! Scans that start by themselves, and the signal that tells open pages about changes.

use std::{
    collections::{BTreeSet, HashMap},
    sync::PoisonError,
};

use tokio::sync::{Mutex, watch};
use uuid::Uuid;

use super::KnowledgeEngine;
use crate::{
    config::load_root_config,
    db::forget_project,
    discovery::{HealthIssueCode, discover_with, is_project_dir_name},
    error::{EngineError, Result},
    history::CommitInfo,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanOutcome {
    Done,
    /// Another program holds the database, so the scan has to be tried again.
    Busy,
}

pub(super) struct Live {
    /// Differs after every server start.
    start: String,
    counter: watch::Sender<u64>,
    stopping: watch::Sender<bool>,
    /// What was last published about each project. Its lock keeps two publishes in order.
    published: Mutex<HashMap<String, String>>,
    /// Why changes outside the app are not noticed.
    watch_problem: std::sync::Mutex<Option<String>>,
    /// Why the last change of the root `config.yaml` is not used.
    config_problem: std::sync::Mutex<Option<String>>,
}

impl Default for Live {
    fn default() -> Self {
        let mut start = Uuid::new_v4().simple().to_string();
        start.truncate(8);
        Self {
            start,
            counter: watch::Sender::new(0),
            stopping: watch::Sender::new(false),
            published: Mutex::default(),
            watch_problem: std::sync::Mutex::default(),
            config_problem: std::sync::Mutex::default(),
        }
    }
}

impl Live {
    pub(super) fn start(&self) -> &str {
        &self.start
    }

    pub(super) fn bump(&self) {
        self.counter.send_modify(|count| *count += 1);
    }

    pub(super) fn stop(&self) {
        self.stopping.send_replace(true);
    }

    fn set_problem(&self, slot: &std::sync::Mutex<Option<String>>, problem: Option<String>) {
        let mut current = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if *current != problem {
            *current = problem;
            self.bump();
        }
    }
}

impl KnowledgeEngine {
    /// Changes whenever something that a page shows has changed.
    pub fn revision(&self) -> String {
        format!("{}-{}", self.live.start, *self.live.counter.borrow())
    }

    /// Wakes up after every change. A slow receiver only misses numbers in between.
    pub fn subscribe_changes(&self) -> watch::Receiver<u64> {
        self.live.counter.subscribe()
    }

    /// Becomes `true` when the server stops, so that open streams end.
    pub fn subscribe_stopping(&self) -> watch::Receiver<bool> {
        self.live.stopping.subscribe()
    }

    /// Increases the revision if the project differs from what was last published.
    pub(super) async fn publish(&self, slug: &str) {
        self.search.wake();
        let mut published = self.live.published.lock().await;
        let summary = match self.get_project_summary(slug).await {
            Ok(summary) => summary,
            Err(EngineError::ProjectNotFound(_)) => {
                if published.remove(slug).is_some() {
                    self.live.bump();
                }
                return;
            }
            // The next change or scan publishes it.
            Err(err) => {
                tracing::debug!(project = %slug, error = %err, "could not publish a change");
                return;
            }
        };
        // A project that is not loaded has no history to read.
        let head = self.head(slug).await.unwrap_or_default();
        // Only what a page lists, so that typing in a draft does not refresh every page.
        let drafts: Vec<_> = self
            .list_draft_summaries(slug)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|draft| draft.document_id.is_none() || draft.updated_by_type == "agent")
            .map(|draft| {
                let by_agent = (draft.updated_by_type == "agent")
                    .then_some((draft.updated_by_name, draft.updated_at));
                (draft.draft_id, draft.rel_path, by_agent)
            })
            .collect();
        let confluence = self.confluence_marks(slug).await.unwrap_or_default();
        let shown = (
            drafts,
            confluence,
            head,
            summary.name,
            summary.health,
            summary.issues,
            summary.subprojects,
            summary.order,
        );
        let shown = serde_json::to_string(&shown).unwrap_or_default();
        if published.get(slug) != Some(&shown) {
            published.insert(slug.to_string(), shown);
            self.live.bump();
        }
    }

    /// Tells open editors and pages what happened in a project.
    pub(super) async fn changed(&self, slug: &str) {
        self.sync_sessions(slug).await;
        self.publish(slug).await;
    }

    /// Every project that is registered or has a folder.
    pub async fn project_slugs(&self) -> Vec<String> {
        let mut slugs: BTreeSet<String> = self.projects.read().await.keys().cloned().collect();
        if let Ok(entries) = std::fs::read_dir(self.data_dir()) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_dir())
                    && let Some(name) = entry.file_name().to_str()
                    && is_project_dir_name(name)
                {
                    slugs.insert(name.to_string());
                }
            }
        }
        slugs.into_iter().collect()
    }

    pub async fn is_loaded(&self, slug: &str) -> bool {
        self.get_project_handle(slug).await.is_ok()
    }

    /// The scan that the file watcher starts. Unlike a rescan by hand, it never marks a loaded
    /// project as broken because its database is busy.
    pub async fn scan_outside_changes(&self, slug: &str) -> ScanOutcome {
        // A data directory that is gone, such as on a removed drive, removes no project.
        if let Err(err) = std::fs::read_dir(self.data_dir()) {
            tracing::warn!(error = %err, "cannot read the data directory, so nothing is scanned");
            return ScanOutcome::Done;
        }
        if !is_project_dir_name(slug) {
            return ScanOutcome::Done;
        }
        let _recovery_guard = self.recovery_lock.lock().await;
        // A project that is not loaded has no write lock.
        let _write_guard = self.lock_if_loaded(slug).await.ok().flatten();

        let project_dir = self.data_dir().join(slug);
        if !std::fs::symlink_metadata(&project_dir).is_ok_and(|meta| meta.is_dir()) {
            if self.projects.read().await.contains_key(slug) {
                tracing::info!(project = %slug, "the project folder is gone");
                // Its editors reconnect and learn where their draft is now.
                self.sessions.drop_project(slug);
                self.unregister(slug).await;
                if let Err(err) = forget_project(&*self.global_db.lock().await, slug) {
                    tracing::warn!(project = %slug, error = %err, "could not forget a project");
                }
            }
            return ScanOutcome::Done;
        }

        tracing::info!(project = %slug, "scanning for outside changes");
        let loaded = self.is_loaded(slug).await;
        let known_id = self.known_id(slug).await;
        let root_cfg = self.root_config().await;
        let name = slug.to_string();
        let scan = tokio::task::spawn_blocking(move || {
            discover_with(&root_cfg, &project_dir, &name, &CommitInfo::external())
        })
        .await;
        let scan = match scan {
            Ok(scan) => scan,
            Err(err) => {
                tracing::error!(project = %slug, error = %err, "the scan failed");
                return ScanOutcome::Done;
            }
        };
        if loaded
            && scan.handle.is_none()
            && scan
                .issues
                .iter()
                .any(|i| i.code == HealthIssueCode::DatabaseUnavailable)
        {
            tracing::warn!(project = %slug, "the database is busy, so the scan is tried again");
            return ScanOutcome::Busy;
        }
        self.register_scan(scan, known_id).await;
        self.sync_sessions(slug).await;
        ScanOutcome::Done
    }

    /// Takes over a changed root `config.yaml`. An invalid one leaves the last valid settings.
    pub async fn reload_root_config(&self) -> Result<()> {
        let _recovery_guard = self.recovery_lock.lock().await;
        match load_root_config(self.data_dir()) {
            Ok(config) => {
                self.take_root_config(config).await;
                self.set_config_problem(None);
                Ok(())
            }
            Err(err) => {
                self.set_config_problem(Some(err.to_string()));
                Err(err)
            }
        }
    }

    pub fn set_watch_problem(&self, problem: Option<String>) {
        self.live.set_problem(&self.live.watch_problem, problem);
    }

    pub(super) fn set_config_problem(&self, problem: Option<String>) {
        self.live.set_problem(&self.live.config_problem, problem);
    }

    /// The notices that every page shows.
    pub fn notices(&self) -> Vec<String> {
        let read = |slot: &std::sync::Mutex<Option<String>>| {
            slot.lock().unwrap_or_else(PoisonError::into_inner).clone()
        };
        let watch = read(&self.live.watch_problem).map(|reason| {
            format!(
                "Changes made outside the app are not noticed automatically: {reason}. Click \
                 Rescan after you change files."
            )
        });
        let config = read(&self.live.config_problem)
            .map(|reason| format!("The changed config.yaml is not used: {reason}"));
        watch.into_iter().chain(config).collect()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rusqlite::Connection;

    use super::*;
    use crate::{discovery::ProjectHealth, engine::tests::Fixture};

    impl Fixture {
        fn put(&self, path: &str, text: &str) {
            let path = self.path(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        async fn scan(&self, slug: &str) {
            let outcome = self.engine.scan_outside_changes(slug).await;
            assert_eq!(outcome, ScanOutcome::Done);
        }

        /// Whether `work` changes the revision.
        async fn publishes(&self, work: impl Future<Output = ()>) -> bool {
            let before = self.engine.revision();
            work.await;
            self.engine.revision() != before
        }
    }

    #[tokio::test]
    async fn only_a_scan_that_finds_something_publishes() {
        let f = Fixture::new().await;
        f.create("a.md", "x").await;
        let commits = f.summaries().await.len();
        assert!(!f.publishes(f.scan("proj")).await);
        assert_eq!(f.summaries().await.len(), commits);

        let config = f.read("proj/config.yaml").replace("Proj", "Renamed");
        for (path, text) in [
            ("proj/b.md", "b"),
            ("proj/_index.md", "- b.md\n- a.md\n"),
            ("proj/config.yaml", config.as_str()),
        ] {
            f.put(path, text);
            assert!(f.publishes(f.scan("proj")).await, "{path}");
            assert!(!f.publishes(f.scan("proj")).await, "{path}");
        }
        fs::create_dir(f.path("proj/empty")).unwrap();
        assert!(f.publishes(f.scan("proj")).await);

        let project = f.engine.get_project_summary("proj").await.unwrap();
        assert_eq!(project.name, "Renamed");
        assert_eq!(project.order, ["b.md", "a.md"]);
        assert_eq!(project.subprojects[0].relative_path, "empty");
        // Only the document made a commit.
        assert_eq!(f.summaries().await.len(), commits + 1);
    }

    #[tokio::test]
    async fn changes_in_the_app_and_edits_seen_while_reading_publish() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "x").await;
        let e = &f.engine;
        let read = async || drop(e.read_document("proj", &doc.id).await.unwrap());
        assert!(!f.publishes(read()).await);
        f.put("proj/a.md", "outside");
        assert!(f.publishes(read()).await);

        let update = async || drop(e.update_document("proj", &doc.id, "y", None, "").await);
        assert!(f.publishes(update()).await);
        assert!(!f.publishes(update()).await);
        let order = ["a.md".to_string()];
        let reorder = async || drop(e.reorder_entries("proj", None, &order).await.unwrap());
        assert!(f.publishes(reorder()).await);
        let subproject = async || drop(e.create_subproject("proj", "sub", None).await.unwrap());
        assert!(f.publishes(subproject()).await);
        let delete = async || drop(e.delete_document("proj", &doc.id, None).await.unwrap());
        assert!(f.publishes(delete()).await);
        let project = async || drop(e.create_project("two", "Two", None).await.unwrap());
        assert!(f.publishes(project()).await);
        let gone = async || drop(e.delete_project("two").await.unwrap());
        assert!(f.publishes(gone()).await);
    }

    #[tokio::test]
    async fn a_revision_is_different_after_a_restart() {
        let f = Fixture::new().await;
        let dir = tempfile::tempdir().unwrap();
        let (other, _) = KnowledgeEngine::open(dir.path().to_path_buf()).unwrap();
        let start = |revision: String| revision.split_once('-').unwrap().0.to_string();
        assert_ne!(start(f.engine.revision()), start(other.revision()));
    }

    #[tokio::test]
    async fn new_broken_fixed_and_deleted_project_folders_are_followed() {
        let f = Fixture::new().await;
        f.scan(".hidden").await;
        f.scan("missing").await;
        assert_eq!(f.engine.project_slugs().await, ["proj"]);

        f.put("new/a.md", "x");
        assert_eq!(f.engine.project_slugs().await, ["new", "proj"]);
        f.scan("new").await;
        let project = f.engine.get_project_summary("new").await.unwrap();
        assert_eq!(
            project.issues[0].code,
            HealthIssueCode::MissingProjectConfig
        );
        assert!(!f.engine.is_loaded("new").await);

        f.put("new/config.yaml", "name: New\n");
        f.scan("new").await;
        let id = f.engine.get_project_summary("new").await.unwrap().id;
        assert!(f.engine.is_loaded("new").await);

        let config = f.read("new/config.yaml");
        f.put("new/config.yaml", "name: [\n");
        f.scan("new").await;
        let project = f.engine.get_project_summary("new").await.unwrap();
        assert_eq!(project.health, ProjectHealth::Error);
        f.put("new/config.yaml", &config);
        f.scan("new").await;
        let project = f.engine.get_project_summary("new").await.unwrap();
        assert_eq!((project.health, project.id), (ProjectHealth::Healthy, id));

        fs::remove_dir_all(f.path("new")).unwrap();
        assert!(f.publishes(f.scan("new")).await);
        assert_eq!(f.engine.project_slugs().await, ["proj"]);
    }

    #[tokio::test]
    async fn a_renamed_project_keeps_its_uuid_and_history() {
        // The watcher scans the new folder first, unless files in it are still being written.
        for order in [["moved", "proj"], ["proj", "moved"]] {
            let f = Fixture::new().await;
            f.create("a.md", "x").await;
            let id = f.engine.get_project_summary("proj").await.unwrap().id;
            let head = f.engine.head("proj").await.unwrap();
            fs::rename(f.path("proj"), f.path("moved")).unwrap();
            for slug in order {
                f.scan(slug).await;
            }
            assert_eq!(f.engine.resolve_project_slug(&id).await.unwrap(), "moved");
            assert_eq!(f.engine.head("moved").await.unwrap(), head);
            assert_eq!(f.engine.project_slugs().await, ["moved"]);
        }
    }

    #[tokio::test]
    async fn a_missing_data_directory_removes_no_project() {
        let f = Fixture::new().await;
        let away = f.dir.path().with_extension("away");
        fs::rename(f.dir.path(), &away).unwrap();
        f.scan("proj").await;
        assert!(f.engine.is_loaded("proj").await);
        fs::rename(&away, f.dir.path()).unwrap();
    }

    #[tokio::test]
    async fn a_busy_database_leaves_the_project_loaded() {
        let f = Fixture::new().await;
        f.put("proj/a.md", "x");
        let other = Connection::open(f.path("proj/knowledge.db")).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let outcome = f.engine.scan_outside_changes("proj").await;
        assert_eq!(outcome, ScanOutcome::Busy);
        let project = f.engine.get_project_summary("proj").await.unwrap();
        assert_eq!(project.health, ProjectHealth::Healthy);

        other.execute_batch("ROLLBACK").unwrap();
        f.scan("proj").await;
        assert_eq!(f.all("proj").await.len(), 1);
    }

    #[tokio::test]
    async fn a_deleted_file_deletes_its_draft_and_a_renamed_one_keeps_it() {
        let f = Fixture::new().await;
        let mut streams = Vec::new();
        for path in ["gone.md", "moved.md"] {
            let doc = f.create(path, path).await;
            let draft = f.open_draft(&doc.id).await;
            let id = draft.draft.draft_id;
            f.type_text(&id, "!").await;
            let stream = f.engine.draft_stream("proj", &id, 1, &draft.session).await;
            streams.push((id, stream.unwrap()));
        }
        fs::remove_file(f.path("proj/gone.md")).unwrap();
        fs::rename(f.path("proj/moved.md"), f.path("proj/new.md")).unwrap();
        f.scan("proj").await;

        let mut lines = Vec::new();
        for (_, stream) in &mut streams {
            lines.push(std::iter::from_fn(|| stream.try_recv().ok()).collect::<String>());
        }
        assert!(lines[0].contains(r#""reason":"deleted""#), "{}", lines[0]);
        assert!(!lines[1].contains("closed"), "{}", lines[1]);
        let draft = async |id: &str| f.engine.get_draft("proj", id).await;
        assert!(matches!(
            draft(&streams[0].0).await,
            Err(EngineError::DraftNotFound(_))
        ));
        let kept = draft(&streams[1].0).await.unwrap().draft;
        assert_eq!(kept.rel_path, "new.md");
        assert!(kept.content.ends_with('!'));
    }

    #[tokio::test]
    async fn an_outside_edit_reaches_an_open_editor() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "x").await;
        let draft = f.open_draft(&doc.id).await;
        let id = &draft.draft.draft_id;
        f.type_text(id, "!").await;
        let stream = f.engine.draft_stream("proj", id, 1, &draft.session).await;
        let mut stream = stream.unwrap();
        f.put("proj/a.md", "outside");
        f.scan("proj").await;
        let lines: String = std::iter::from_fn(|| stream.try_recv().ok()).collect();
        assert!(lines.contains("live_changed"), "{lines}");
    }

    #[tokio::test]
    async fn a_new_project_is_created_only_while_no_scan_runs() {
        let f = Fixture::new().await;
        let scan = f.engine.recovery_lock.lock().await;
        let create = f.engine.create_project("two", "Two", None);
        tokio::pin!(create);
        let wait = std::time::Duration::from_millis(100);
        assert!(tokio::time::timeout(wait, &mut create).await.is_err());
        assert!(!f.path("two").exists());
        drop(scan);
        create.await.unwrap();
        assert!(f.path("two/config.yaml").exists());
    }

    #[tokio::test]
    async fn problems_are_shown_until_they_are_solved() {
        let f = Fixture::new().await;
        let e = &f.engine;
        assert!(e.notices().is_empty());

        let config = f.read("config.yaml");
        f.put("config.yaml", "server: [");
        assert!(
            f.publishes(async { assert!(e.reload_root_config().await.is_err()) })
                .await
        );
        assert_eq!(e.root_config().await.server.port, 6900);
        e.set_watch_problem(Some("no more watches".to_string()));
        let notices = e.notices();
        assert_eq!(notices.len(), 2);
        assert_eq!(
            notices[0],
            "Changes made outside the app are not noticed automatically: no more watches. \
             Click Rescan after you change files."
        );
        assert!(notices[1].contains("config.yaml"), "{}", notices[1]);

        let same = async { e.set_watch_problem(Some("no more watches".to_string())) };
        assert!(!f.publishes(same).await);
        assert!(f.publishes(async { e.set_watch_problem(None) }).await);
        f.put("config.yaml", &config.replace("6900", "6901"));
        e.reload_root_config().await.unwrap();
        assert_eq!(e.root_config().await.server.port, 6901);
        assert!(e.notices().is_empty());
    }

    #[tokio::test]
    async fn moves_restores_reverts_and_settings_publish() {
        let f = Fixture::new().await;
        let e = &f.engine;
        e.create_project("two", "Two", None).await.unwrap();
        let doc = f.create("a.md", "x").await;
        let id = doc.id.as_str();
        let first = e.head("proj").await.unwrap();

        let rename = async || drop(e.rename_document("proj", id, "b", None).await.unwrap());
        assert!(f.publishes(rename()).await);
        let to_folder = async || {
            let moved = e.move_document("proj", id, "sub/b.md", None).await;
            moved.unwrap();
        };
        assert!(f.publishes(to_folder()).await);
        let restore = async || {
            let restored = e.restore_document("proj", id, &first, None, &[]).await;
            restored.unwrap();
        };
        f.engine
            .update_document("proj", id, "y", None, "")
            .await
            .unwrap();
        assert!(f.publishes(restore()).await);
        let head = e.head("proj").await.unwrap();
        let revert = async || drop(e.revert("proj", &first, &head, &[]).await.unwrap());
        assert!(f.publishes(revert()).await);

        let project = async || drop(e.rename_project("proj", "New").await.unwrap());
        assert!(f.publishes(project()).await);
        assert!(!f.publishes(project()).await);
        let sub = f.subproject("sub").await.id;
        let rename = async || drop(e.rename_subproject("proj", &sub, "S").await.unwrap());
        assert!(f.publishes(rename()).await);
        let delete = async || drop(e.delete_subproject("proj", &sub).await.unwrap());
        assert!(f.publishes(delete()).await);
    }

    #[tokio::test]
    async fn a_move_to_another_project_publishes_both() {
        let f = Fixture::new().await;
        let e = &f.engine;
        e.create_project("two", "Two", None).await.unwrap();
        let doc = f.create("a.md", "x").await;
        let moved = e.move_document_across_projects("proj", &doc.id, "two", "a.md", None);
        moved.await.unwrap();
        // Nothing is left to publish for either of them.
        for slug in ["proj", "two"] {
            assert!(!f.publishes(e.publish(slug)).await, "{slug}");
        }
    }

    #[tokio::test]
    async fn a_draft_publishes_only_when_it_is_saved() {
        let f = Fixture::new().await;
        let doc = f.create("a.md", "x").await;
        let draft = f.open_draft(&doc.id).await.draft.draft_id;
        let typing = async || drop(f.type_text(&draft, "!").await);
        assert!(!f.publishes(typing()).await);
        assert!(
            f.publishes(async { drop(f.save(&draft).await.unwrap()) })
                .await
        );

        let draft = f.open_draft(&doc.id).await.draft.draft_id;
        f.type_text(&draft, "?").await;
        let discard = async || drop(f.engine.discard_draft("proj", &draft).await.unwrap());
        assert!(!f.publishes(discard()).await);
    }

    #[tokio::test]
    async fn a_draft_of_a_new_document_publishes_when_it_appears_and_goes() {
        let f = Fixture::new().await;
        let create = async || {
            let view = f.engine.create_new_draft("proj", "new.md").await.unwrap();
            view.draft.draft_id
        };
        assert!(f.publishes(async { drop(create().await) }).await);
        let draft = f.engine.list_draft_summaries("proj").await.unwrap()[0]
            .draft_id
            .clone();
        assert!(
            !f.publishes(async { drop(f.type_text(&draft, "!").await) })
                .await
        );
        let discard = async || drop(f.engine.discard_draft("proj", &draft).await.unwrap());
        assert!(f.publishes(discard()).await);
    }

    #[tokio::test]
    async fn a_rescan_by_hand_publishes_and_clears_the_config_problem() {
        let f = Fixture::new().await;
        let e = &f.engine;
        e.create_project("two", "Two", None).await.unwrap();
        let rescan = async || drop(e.refresh_all().await.unwrap());
        assert!(!f.publishes(rescan()).await);
        fs::remove_dir_all(f.path("two")).unwrap();
        assert!(f.publishes(rescan()).await);

        e.set_config_problem(Some("invalid".to_string()));
        assert!(f.publishes(rescan()).await);
        assert!(e.notices().is_empty());
    }
}
