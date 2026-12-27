//! One `notify` watcher for the data directory. A changed project is scanned after a short wait,
//! and a watcher that fails is started again.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use notify::{
    Config, ErrorKind, Event, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher,
    event::{EventKind, ModifyKind},
};
use tokio::{
    sync::mpsc,
    time::{Instant, sleep, sleep_until},
};

use super::events::{Effect, effect_of};
use crate::engine::{KnowledgeEngine, ScanOutcome};

const SCAN_AFTER: Duration = Duration::from_secs(5);
const RETRY_AFTER: Duration = Duration::from_secs(60);
const CHECK_OPEN_DRAFTS_EVERY: Duration = Duration::from_secs(2);

type Events = mpsc::UnboundedReceiver<notify::Result<Event>>;

/// A project with a change that has not been scanned.
#[derive(Debug, Clone, Copy)]
struct Pending {
    /// The first event that counts, if there was one.
    first: Option<Instant>,
    /// The last event of any kind.
    last: Instant,
}

#[derive(Default)]
struct Queue {
    projects: HashMap<String, Pending>,
    /// Since when the root `config.yaml` or lost events ask for a scan of everything.
    everything: Option<Instant>,
}

impl Queue {
    fn add(&mut self, data_dir: &Path, path: &Path, now: Instant) {
        match effect_of(data_dir, path) {
            Effect::Ignored => {}
            Effect::Everything => {
                self.everything.get_or_insert(now);
            }
            Effect::Project { slug, counts } => {
                let pending = self.projects.entry(slug).or_insert(Pending {
                    first: None,
                    last: now,
                });
                pending.last = now;
                if counts {
                    pending.first.get_or_insert(now);
                }
            }
        }
    }

    /// Makes every project due. A folder that had a recent event still has to become quiet.
    async fn add_all(&mut self, engine: &KnowledgeEngine) {
        let now = Instant::now();
        let due = now.checked_sub(SCAN_AFTER).unwrap_or(now);
        for slug in engine.project_slugs().await {
            let pending = self.projects.entry(slug).or_insert(Pending {
                first: None,
                last: due,
            });
            pending.first = Some(due);
        }
    }

    /// When each changed project is scanned. A loaded one is scanned after its first event, and a
    /// new folder once its copy is over. While a new folder waits, a folder that is gone waits too,
    /// because it may be the old name of a renamed project.
    async fn due(&self, engine: &KnowledgeEngine) -> Vec<(Instant, String)> {
        let mut due = Vec::new();
        let mut gone = Vec::new();
        let mut new_folder_waits = false;
        for (slug, pending) in &self.projects {
            let Some(first) = pending.first else {
                continue;
            };
            let exists = engine.data_dir().join(slug).is_dir();
            let since = if engine.is_loaded(slug).await {
                first
            } else {
                new_folder_waits |= exists;
                pending.last
            };
            let list = if exists { &mut due } else { &mut gone };
            list.push((since + SCAN_AFTER, slug.clone()));
        }
        if !new_folder_waits {
            due.append(&mut gone);
        }
        due
    }
}

fn start(data_dir: &Path) -> notify::Result<(RecommendedWatcher, Events)> {
    let (sender, receiver) = mpsc::unbounded_channel();
    // Without `CORE`, opening a file is reported too, so every scan would start the next one.
    let config = Config::default()
        .with_event_kinds(EventKindMask::CORE)
        .with_follow_symlinks(false);
    let mut watcher = RecommendedWatcher::new(
        move |event| {
            let _ = sender.send(event);
        },
        config,
    )?;
    watcher.watch(data_dir, RecursiveMode::Recursive)?;
    Ok((watcher, receiver))
}

fn reason(err: &notify::Error) -> String {
    match err.kind {
        ErrorKind::MaxFilesWatch => "the system limit for watched folders is reached (raise the \
                                     setting fs.inotify.max_user_watches)"
            .to_string(),
        _ => err.to_string(),
    }
}

/// Whether nothing is watched any more. An error about one folder, such as one without permission,
/// names it, and the other folders are still watched.
fn stops_watching(err: &notify::Error, data_dir: &Path) -> bool {
    matches!(err.kind, ErrorKind::MaxFilesWatch)
        || err.paths.is_empty()
        || err.paths.iter().any(|path| path == data_dir)
}

/// Runs for as long as the server does.
pub async fn watch_data_dir(engine: Arc<KnowledgeEngine>) {
    let data_dir = engine.data_dir().to_path_buf();
    loop {
        let dir: PathBuf = data_dir.clone();
        // Adding the watches reads every folder.
        let started = tokio::task::spawn_blocking(move || start(&dir)).await;
        let problem = match started {
            Ok(Ok((watcher, events))) => {
                engine.set_watch_problem(None);
                let problem = run(&engine, &data_dir, events).await;
                drop(watcher);
                problem
            }
            Ok(Err(err)) => reason(&err),
            Err(err) => err.to_string(),
        };
        tracing::warn!(reason = %problem, "the file watcher stopped");
        engine.set_watch_problem(Some(problem));

        // Until it works again, open editors are still told about outside edits.
        let retry = Instant::now() + RETRY_AFTER;
        while Instant::now() < retry {
            sleep(CHECK_OPEN_DRAFTS_EVERY).await;
            engine.check_open_drafts().await;
        }
    }
}

/// Scans what the events say until the watcher fails, and returns why.
async fn run(engine: &KnowledgeEngine, data_dir: &Path, mut events: Events) -> String {
    let mut queue = Queue::default();
    // The watcher runs now, so this scan finds everything that changed before.
    queue.add_all(engine).await;

    loop {
        while let Ok(event) = events.try_recv() {
            if let Err(problem) = take(&mut queue, data_dir, event) {
                return problem;
            }
        }

        let now = Instant::now();
        if queue.everything.is_some_and(|at| at + SCAN_AFTER <= now) {
            queue.everything = None;
            if let Err(err) = engine.reload_root_config().await {
                tracing::warn!(error = %err, "keeping the last valid settings");
            }
            queue.add_all(engine).await;
            continue;
        }

        let due = queue.due(engine).await;
        let ready = due
            .iter()
            .filter(|(at, _)| *at <= now)
            .min_by_key(|(at, _)| *at);
        if let Some((_, slug)) = ready {
            queue.projects.remove(slug);
            // Events that arrive during the scan start another one afterwards.
            if engine.scan_outside_changes(slug).await == ScanOutcome::Busy {
                let now = Instant::now();
                queue.projects.entry(slug.clone()).or_insert(Pending {
                    first: Some(now),
                    last: now,
                });
            }
            continue;
        }

        let next = due
            .iter()
            .map(|(at, _)| *at)
            .chain(queue.everything.map(|at| at + SCAN_AFTER))
            .min();
        let event = match next {
            Some(at) => tokio::select! {
                event = events.recv() => event,
                () = sleep_until(at) => continue,
            },
            None => events.recv().await,
        };
        let Some(event) = event else {
            return "the watcher ended".to_string();
        };
        if let Err(problem) = take(&mut queue, data_dir, event) {
            return problem;
        }
    }
}

fn take(queue: &mut Queue, data_dir: &Path, event: notify::Result<Event>) -> Result<(), String> {
    let event = match event {
        Ok(event) => event,
        Err(err) if stops_watching(&err, data_dir) => return Err(reason(&err)),
        Err(err) => {
            tracing::warn!(error = %err, "a folder is not watched");
            return Ok(());
        }
    };
    let now = Instant::now();
    if event.need_rescan() {
        queue.everything.get_or_insert(now);
    }
    let gone = matches!(
        event.kind,
        EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
    );
    for path in &event.paths {
        // The watch of the data directory does not follow it, and reports nothing afterwards.
        if gone && path == data_dir && !data_dir.is_dir() {
            return Err("the data directory is gone".to_string());
        }
        queue.add(data_dir, path, now);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use notify::event::{Flag, RemoveKind};

    use super::*;
    use crate::history::CommitFilter;

    const SECOND: Duration = Duration::from_secs(1);

    /// An engine with the loaded project `loaded` and the folder `new`, which has no config.
    async fn engine() -> (tempfile::TempDir, Arc<KnowledgeEngine>) {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("new")).unwrap();
        let (engine, _) = KnowledgeEngine::open(dir.path().to_path_buf()).unwrap();
        engine.create_project("loaded", "L", None).await.unwrap();
        (dir, Arc::new(engine))
    }

    async fn due(queue: &Queue, engine: &KnowledgeEngine, slug: &str) -> Option<Instant> {
        let due = queue.due(engine).await;
        due.into_iter().find(|(_, s)| s == slug).map(|(at, _)| at)
    }

    #[tokio::test]
    async fn a_loaded_project_is_due_after_its_first_event_and_a_new_one_after_its_last() {
        let (_dir, engine) = engine().await;
        let data_dir = engine.data_dir();
        let start = Instant::now();
        let mut queue = Queue::default();
        for slug in ["loaded", "new"] {
            queue.add(data_dir, &data_dir.join(slug).join("a.md"), start);
            queue.add(data_dir, &data_dir.join(slug).join("b.md"), start + SECOND);
            // Does not count, but shows that a copy is still running.
            let database = data_dir.join(slug).join("knowledge.db");
            queue.add(data_dir, &database, start + 3 * SECOND);
        }
        assert_eq!(
            due(&queue, &engine, "loaded").await,
            Some(start + SCAN_AFTER)
        );
        assert_eq!(
            due(&queue, &engine, "new").await,
            Some(start + 3 * SECOND + SCAN_AFTER)
        );
    }

    #[tokio::test]
    async fn events_that_do_not_count_start_no_scan() {
        let (_dir, engine) = engine().await;
        let data_dir = engine.data_dir();
        let mut queue = Queue::default();
        for path in ["loaded/knowledge.db-wal", "loaded/.git/index", "new/.x"] {
            queue.add(data_dir, &data_dir.join(path), Instant::now());
        }
        assert!(queue.due(&engine).await.is_empty());
        assert!(queue.everything.is_none());
    }

    #[tokio::test]
    async fn a_scan_of_everything_still_waits_for_a_folder_that_is_being_copied() {
        let (_dir, engine) = engine().await;
        let data_dir = engine.data_dir();
        let mut queue = Queue::default();
        let event = Instant::now();
        queue.add(data_dir, &data_dir.join("new/knowledge.db"), event);
        queue.add_all(&engine).await;
        assert!(due(&queue, &engine, "loaded").await.unwrap() <= Instant::now());
        assert_eq!(due(&queue, &engine, "new").await, Some(event + SCAN_AFTER));
    }

    #[test]
    fn both_paths_of_a_rename_count_and_lost_events_scan_everything() {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = Queue::default();
        let renamed = Event::new(EventKind::Modify(ModifyKind::Any))
            .add_path(dir.path().join("a/x.md"))
            .add_path(dir.path().join("b/x.md"));
        take(&mut queue, dir.path(), Ok(renamed)).unwrap();
        assert!(queue.projects.contains_key("a") && queue.projects.contains_key("b"));
        assert!(queue.everything.is_none());

        let lost = Event::new(EventKind::Other).set_flag(Flag::Rescan);
        take(&mut queue, dir.path(), Ok(lost)).unwrap();
        assert!(queue.everything.is_some());

        let mut queue = Queue::default();
        let config =
            Event::new(EventKind::Modify(ModifyKind::Any)).add_path(dir.path().join("config.yaml"));
        take(&mut queue, dir.path(), Ok(config)).unwrap();
        assert!(queue.everything.is_some());
    }

    #[test]
    fn errors_and_a_missing_data_directory_stop_the_watcher() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        fs::create_dir(&data_dir).unwrap();
        let mut queue = Queue::default();

        let limit = notify::Error::new(ErrorKind::MaxFilesWatch);
        let problem = take(&mut queue, &data_dir, Err(limit)).unwrap_err();
        assert!(problem.contains("fs.inotify.max_user_watches"), "{problem}");

        let removed =
            || Event::new(EventKind::Remove(RemoveKind::Folder)).add_path(data_dir.clone());
        take(&mut queue, &data_dir, Ok(removed())).unwrap();
        fs::remove_dir(&data_dir).unwrap();
        let problem = take(&mut queue, &data_dir, Ok(removed())).unwrap_err();
        assert_eq!(problem, "the data directory is gone");
        assert!(start(&data_dir).is_err());
    }

    #[test]
    fn an_error_about_one_folder_does_not_stop_the_watcher() {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = Queue::default();
        let denied =
            || notify::Error::io(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        let folder = dir.path().join("proj/private");
        take(
            &mut queue,
            dir.path(),
            Err(denied().add_path(folder.clone())),
        )
        .unwrap();

        let limit = notify::Error::new(ErrorKind::MaxFilesWatch).add_path(folder);
        for fatal in [denied(), denied().add_path(dir.path().to_path_buf()), limit] {
            assert!(take(&mut queue, dir.path(), Err(fatal)).is_err());
        }
    }

    #[tokio::test]
    async fn an_outside_change_is_recorded_once_without_a_click() {
        let (dir, engine) = engine().await;
        let commits = async || {
            engine
                .list_commits("loaded", CommitFilter::default(), 50, None)
                .await
                .unwrap()
                .commits
        };
        let watcher = tokio::spawn(watch_data_dir(Arc::clone(&engine)));
        // The first scan of everything ends before the change.
        sleep(SECOND).await;
        let before = commits().await.len();
        // Only the folders are reported, not the file.
        fs::create_dir_all(dir.path().join("loaded/a/b/c")).unwrap();
        fs::write(dir.path().join("loaded/a/b/c/x.md"), "x").unwrap();

        let deadline = Instant::now() + 3 * SCAN_AFTER;
        while commits().await.len() == before && Instant::now() < deadline {
            sleep(Duration::from_millis(100)).await;
        }
        let recorded = commits().await;
        assert_eq!(recorded.len(), before + 1);
        assert_eq!(recorded[0].author_type, "external_fs");

        // The scan itself reads every file, and must not start the next one.
        let revision = engine.revision();
        sleep(SCAN_AFTER + SECOND).await;
        assert_eq!(engine.revision(), revision);
        assert_eq!(commits().await.len(), before + 1);
        watcher.abort();
    }

    #[tokio::test]
    async fn reading_files_is_not_reported() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.md");
        fs::write(&file, "a").unwrap();
        let (_watcher, mut events) = start(dir.path()).unwrap();
        fs::read(&file).unwrap();
        fs::read_dir(dir.path()).unwrap().count();
        let read = tokio::time::timeout(SECOND / 2, events.recv()).await;
        assert!(read.is_err(), "{read:?}");

        fs::write(&file, "b").unwrap();
        let written = tokio::time::timeout(5 * SECOND, events.recv()).await;
        assert_eq!(written.unwrap().unwrap().unwrap().paths, [file]);
    }

    #[tokio::test]
    async fn a_folder_that_is_gone_waits_for_a_new_one() {
        let (dir, engine) = engine().await;
        let data_dir = engine.data_dir();
        fs::rename(dir.path().join("loaded"), dir.path().join("moved")).unwrap();
        let start = Instant::now();
        let mut queue = Queue::default();
        queue.add(data_dir, &data_dir.join("loaded"), start);
        queue.add(data_dir, &data_dir.join("moved"), start + SECOND);
        assert_eq!(due(&queue, &engine, "loaded").await, None);
        assert_eq!(
            due(&queue, &engine, "moved").await,
            Some(start + SECOND + SCAN_AFTER)
        );

        engine.scan_outside_changes("moved").await;
        queue.projects.remove("moved");
        assert_eq!(
            due(&queue, &engine, "loaded").await,
            Some(start + SCAN_AFTER)
        );
    }

    #[tokio::test]
    async fn a_changed_root_config_is_taken_over_and_an_ended_watcher_is_reported() {
        let (dir, engine) = engine().await;
        let data_dir = engine.data_dir().to_path_buf();
        let config = dir.path().join("config.yaml");
        let text = fs::read_to_string(&config).unwrap();
        fs::write(&config, text.replace("6900", "6901")).unwrap();

        let (sender, events) = mpsc::unbounded_channel();
        let changed =
            Event::new(EventKind::Modify(ModifyKind::Any)).add_path(data_dir.join("config.yaml"));
        sender.send(Ok(changed)).unwrap();
        let running = tokio::spawn({
            let engine = Arc::clone(&engine);
            async move { run(&engine, &data_dir, events).await }
        });
        let deadline = Instant::now() + 2 * SCAN_AFTER;
        while engine.root_config().await.server.port != 6901 && Instant::now() < deadline {
            sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(engine.root_config().await.server.port, 6901);

        drop(sender);
        let problem = tokio::time::timeout(SCAN_AFTER, running).await;
        assert_eq!(problem.unwrap().unwrap(), "the watcher ended");
    }

    #[tokio::test]
    async fn a_busy_database_is_scanned_again_without_another_event() {
        let (dir, engine) = engine().await;
        let data_dir = engine.data_dir().to_path_buf();
        fs::write(dir.path().join("loaded/a.md"), "x").unwrap();
        let other = rusqlite::Connection::open(dir.path().join("loaded/knowledge.db")).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();

        let (_sender, events) = mpsc::unbounded_channel();
        let running = tokio::spawn({
            let engine = Arc::clone(&engine);
            async move { run(&engine, &data_dir, events).await }
        });
        let documents = async || {
            let listed = engine.list_documents("loaded", None, true).await;
            listed.unwrap().len()
        };
        // Longer than SQLite waits for the lock, so the first scan has failed.
        sleep(6 * SECOND).await;
        assert!(engine.is_loaded("loaded").await);
        assert_eq!(documents().await, 0);

        other.execute_batch("ROLLBACK").unwrap();
        let deadline = Instant::now() + 3 * SCAN_AFTER;
        while documents().await == 0 && Instant::now() < deadline {
            sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(documents().await, 1);
        running.abort();
    }
}
