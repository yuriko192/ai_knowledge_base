//! The recent changes and open streams of each draft. Nothing here holds a project handle.

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde::Serialize;
use serde_json::Value;
use tokio::sync::mpsc;
use uuid::Uuid;

/// Changes kept for editors that reconnect.
const MAX_CHANGES: usize = 1000;
const MAX_BYTES: usize = 1024 * 1024;
/// Lines an editor can be behind before it is disconnected.
const STREAM_BUFFER: usize = 256;
const HEARTBEAT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Serialize)]
pub struct Update {
    pub client_id: String,
    pub changes: Value,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    Saved,
    Discarded,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LiveState {
    /// Empty if the live document is the one the draft started from.
    pub live_hash: String,
    pub commit_hash: String,
    pub changed_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Hello {
        session: String,
        version: i64,
        hash: String,
    },
    Changes {
        version: i64,
        hash: String,
        updates: Vec<Update>,
    },
    Reset {
        session: String,
        content: String,
        version: i64,
        hash: String,
    },
    LiveChanged(LiveState),
    Closed {
        reason: CloseReason,
        document_id: Option<String>,
    },
}

pub fn line(event: &Event) -> String {
    let mut line = serde_json::to_string(event).unwrap_or_default();
    line.push('\n');
    line
}

pub struct Session {
    pub id: String,
    /// The version and hash that the streams know.
    pub version: i64,
    pub hash: String,
    /// The version before each change, the change, and its size.
    history: VecDeque<(i64, Update, usize)>,
    bytes: usize,
    streams: Vec<mpsc::Sender<String>>,
    pub live: Option<LiveState>,
}

impl Session {
    fn new(version: i64, hash: &str) -> Self {
        Self {
            id: Uuid::new_v4().simple().to_string(),
            version,
            hash: hash.to_string(),
            history: VecDeque::new(),
            bytes: 0,
            streams: Vec::new(),
            live: None,
        }
    }

    pub fn send(&mut self, event: &Event) {
        let line = line(event);
        // A stream that is too slow or gone is dropped, and the editor reconnects.
        self.streams
            .retain(|stream| stream.try_send(line.clone()).is_ok());
    }

    /// Records accepted changes and tells every editor.
    pub fn accept(&mut self, updates: Vec<Update>, hash: &str) {
        let before = self.version;
        for update in &updates {
            let size = update.changes.to_string().len();
            self.history.push_back((self.version, update.clone(), size));
            self.bytes += size;
            self.version += 1;
        }
        while self.history.len() > MAX_CHANGES || self.bytes > MAX_BYTES {
            let Some((_, _, size)) = self.history.pop_front() else {
                break;
            };
            self.bytes -= size;
        }
        self.hash = hash.to_string();
        self.send(&Event::Changes {
            version: before,
            hash: hash.to_string(),
            updates,
        });
    }

    /// The server changed the text itself, so editors have to take it as a whole.
    pub fn reset(&mut self, content: &str, version: i64, hash: &str) {
        self.version = version;
        self.hash = hash.to_string();
        self.history.clear();
        self.bytes = 0;
        if version == 0 {
            // An editor that did not see this must not add changes to the new text.
            self.id = Uuid::new_v4().simple().to_string();
        }
        self.send(&Event::Reset {
            session: self.id.clone(),
            content: content.to_string(),
            version,
            hash: hash.to_string(),
        });
    }

    fn missing_since(&self, version: i64) -> Option<Vec<Update>> {
        if version == self.version {
            return Some(Vec::new());
        }
        let first = self.history.front()?.0;
        (version >= first && version < self.version).then(|| {
            self.history
                .iter()
                .skip_while(|(before, ..)| *before < version)
                .map(|(_, update, _)| update.clone())
                .collect()
        })
    }

    /// Adds a stream and queues what the editor missed.
    pub fn subscribe(
        &mut self,
        version: i64,
        session: &str,
        content: &str,
    ) -> mpsc::Receiver<String> {
        let (sender, receiver) = mpsc::channel(STREAM_BUFFER);
        let mut events = vec![Event::Hello {
            session: self.id.clone(),
            version: self.version,
            hash: self.hash.clone(),
        }];
        match self.missing_since(version).filter(|_| session == self.id) {
            Some(updates) if updates.is_empty() => {}
            Some(updates) => events.push(Event::Changes {
                version,
                hash: self.hash.clone(),
                updates,
            }),
            None => events.push(Event::Reset {
                session: self.id.clone(),
                content: content.to_string(),
                version: self.version,
                hash: self.hash.clone(),
            }),
        }
        if let Some(live) = self.live.clone().filter(|l| !l.live_hash.is_empty()) {
            events.push(Event::LiveChanged(live));
        }
        for event in &events {
            let _ = sender.try_send(line(event));
        }
        heartbeat(sender.downgrade());
        self.streams.push(sender);
        receiver
    }
}

/// An empty line now and then lets both sides notice a dead connection.
fn heartbeat(stream: mpsc::WeakSender<String>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(HEARTBEAT).await;
            let Some(stream) = stream.upgrade() else {
                break;
            };
            if matches!(
                stream.try_send("\n".to_string()),
                Err(mpsc::error::TrySendError::Closed(_))
            ) {
                break;
            }
        }
    });
}

type Key = (String, String);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
pub struct Sessions {
    map: Mutex<HashMap<Key, Arc<Mutex<Session>>>>,
    stopped: AtomicBool,
}

impl Sessions {
    fn key(slug: &str, draft_id: &str) -> Key {
        (slug.to_string(), draft_id.to_string())
    }

    /// The session of a draft. Its lock orders the changes of that draft.
    pub fn open(
        &self,
        slug: &str,
        draft_id: &str,
        version: i64,
        hash: &str,
    ) -> Arc<Mutex<Session>> {
        Arc::clone(
            lock(&self.map)
                .entry(Self::key(slug, draft_id))
                .or_insert_with(|| Arc::new(Mutex::new(Session::new(version, hash)))),
        )
    }

    /// Ends the streams of a draft after telling them why.
    pub fn close(
        &self,
        slug: &str,
        draft_id: &str,
        reason: CloseReason,
        document_id: Option<String>,
    ) {
        let session = lock(&self.map).remove(&Self::key(slug, draft_id));
        if let Some(session) = session {
            let mut session = lock(&session);
            session.send(&Event::Closed {
                reason,
                document_id,
            });
            session.streams.clear();
        }
    }

    pub fn of_project(&self, slug: &str) -> Vec<(String, Arc<Mutex<Session>>)> {
        lock(&self.map)
            .iter()
            .filter(|((s, _), _)| s == slug)
            .map(|((_, id), session)| (id.clone(), Arc::clone(session)))
            .collect()
    }

    /// The drafts that are open in an editor right now, as project and draft ID.
    pub fn watched(&self) -> Vec<(String, String)> {
        lock(&self.map)
            .iter()
            .filter(|(_, session)| lock(session).streams.iter().any(|s| !s.is_closed()))
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// Ends the streams of a project. Editors reconnect with a new session.
    pub fn drop_project(&self, slug: &str) {
        lock(&self.map).retain(|(s, _), session| {
            if s != slug {
                return true;
            }
            lock(session).streams.clear();
            false
        });
    }

    /// A stream would keep the server from shutting down.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        for session in lock(&self.map).values() {
            lock(session).streams.clear();
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn update(text: &str) -> Update {
        Update {
            client_id: "c".to_string(),
            changes: json!([[0, text]]),
        }
    }

    /// Everything that is queued, without waiting for more.
    fn queued(receiver: &mut mpsc::Receiver<String>) -> Vec<Value> {
        std::iter::from_fn(|| receiver.try_recv().ok())
            .map(|line| serde_json::from_str(&line).unwrap())
            .collect()
    }

    fn types(events: &[Value]) -> Vec<&str> {
        events.iter().map(|e| e["type"].as_str().unwrap()).collect()
    }

    #[tokio::test]
    async fn an_editor_gets_only_the_changes_it_missed() {
        let mut session = Session::new(3, "h3");
        session.accept(vec![update("a"), update("b")], "h5");
        session.accept(vec![update("c")], "h6");
        let id = session.id.clone();

        let events = queued(&mut session.subscribe(4, &id, "text"));
        assert_eq!(types(&events), ["hello", "changes"]);
        assert_eq!(events[0]["version"], 6);
        assert_eq!(
            (&events[1]["version"], &events[1]["hash"]),
            (&json!(4), &json!("h6"))
        );
        let missed: Vec<_> = events[1]["updates"].as_array().unwrap().to_vec();
        assert_eq!(missed.len(), 2);
        assert_eq!(missed[0]["changes"], json!([[0, "b"]]));

        assert_eq!(
            types(&queued(&mut session.subscribe(6, &id, "text"))),
            ["hello"]
        );
    }

    #[tokio::test]
    async fn an_unknown_session_or_version_gets_a_reset() {
        let mut session = Session::new(3, "h3");
        session.accept(vec![update("a")], "h4");
        let id = session.id.clone();
        for (version, session_id) in [(4, "other"), (2, id.as_str()), (9, id.as_str())] {
            let events = queued(&mut session.subscribe(version, session_id, "the text"));
            assert_eq!(types(&events), ["hello", "reset"], "{version} {session_id}");
            assert_eq!(events[1]["content"], "the text");
            assert_eq!(events[1]["version"], 4);
            assert_eq!(events[1]["session"], id);
        }
    }

    #[tokio::test]
    async fn old_changes_are_forgotten_by_count_and_by_size() {
        let mut session = Session::new(0, "h");
        for _ in 0..MAX_CHANGES + 5 {
            session.accept(vec![update("x")], "h");
        }
        assert_eq!(session.history.len(), MAX_CHANGES);
        assert!(session.missing_since(4).is_none());
        assert_eq!(session.missing_since(5).unwrap().len(), MAX_CHANGES);

        session.accept(vec![update(&"x".repeat(MAX_BYTES))], "h");
        assert_eq!((session.history.len(), session.bytes), (0, 0));
    }

    #[tokio::test]
    async fn a_reset_of_an_unchanged_draft_starts_a_new_session() {
        let mut session = Session::new(0, "h0");
        let first = session.id.clone();
        let mut stream = session.subscribe(0, &first, "old");
        queued(&mut stream);
        session.reset("new", 0, "h1");
        assert_ne!(session.id, first);
        let events = queued(&mut stream);
        assert_eq!(
            (&events[0]["session"], &events[0]["content"]),
            (&json!(session.id), &json!("new"))
        );

        // Once there are changes, the version already tells the texts apart.
        let second = session.id.clone();
        session.reset("newer", 2, "h2");
        assert_eq!(session.id, second);
    }

    #[tokio::test]
    async fn the_note_about_the_live_document_follows_the_hello() {
        let mut session = Session::new(1, "h");
        let id = session.id.clone();
        for (live_hash, expected) in [("", vec!["hello"]), ("x", vec!["hello", "live_changed"])] {
            session.live = Some(LiveState {
                live_hash: live_hash.to_string(),
                commit_hash: String::new(),
                changed_at: String::new(),
            });
            assert_eq!(types(&queued(&mut session.subscribe(1, &id, ""))), expected);
        }
    }

    #[tokio::test]
    async fn a_slow_editor_is_disconnected_and_others_are_not() {
        let mut session = Session::new(0, "h");
        let id = session.id.clone();
        let mut slow = session.subscribe(0, &id, "");
        let mut fast = session.subscribe(0, &id, "");
        for _ in 0..STREAM_BUFFER {
            session.accept(vec![update("x")], "h");
            queued(&mut fast);
        }
        assert_eq!(session.streams.len(), 1);
        assert_eq!(queued(&mut slow).len(), STREAM_BUFFER);
        assert!(matches!(
            slow.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        ));
    }

    #[tokio::test]
    async fn closing_a_draft_says_why_and_ends_its_streams() {
        let sessions = Sessions::default();
        let open = |slug: &str, id: &str| {
            let session = sessions.open(slug, id, 0, "h");
            lock(&session).subscribe(0, "", "")
        };
        let (mut closed, mut other) = (open("p", "1"), open("p", "2"));
        let mut elsewhere = open("q", "1");
        for stream in [&mut closed, &mut other, &mut elsewhere] {
            queued(stream);
        }

        sessions.close("p", "1", CloseReason::Saved, Some("doc".to_string()));
        assert_eq!(
            queued(&mut closed),
            [json!({ "type": "closed", "reason": "saved", "document_id": "doc" })]
        );
        assert!(closed.recv().await.is_none());

        sessions.drop_project("p");
        assert!(other.recv().await.is_none());
        assert!(matches!(
            elsewhere.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));

        sessions.stop();
        assert!(sessions.is_stopped());
        assert!(elsewhere.recv().await.is_none());
    }
}
