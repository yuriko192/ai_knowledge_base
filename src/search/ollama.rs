//! Embeddings from an Ollama server.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use reqwest::{Client, StatusCode, Url, redirect};
use serde::Deserialize;
use serde_json::json;
use tokio::{sync::watch, time::Instant};

use crate::config::EmbeddingsConfig;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a search waits for the embedding of its query.
const QUERY_WAIT: Duration = Duration::from_millis(1500);
pub const RETRY_AFTER: Duration = Duration::from_secs(30);
const CACHED_QUERIES: usize = 100;

fn is_gemma(model: &str) -> bool {
    model.starts_with("embeddinggemma")
}

pub fn section_text(model: &str, title: &str, heading_path: &str, content: &str) -> String {
    let name = if heading_path.is_empty() {
        title.to_string()
    } else {
        format!("{title} > {heading_path}")
    };
    if is_gemma(model) {
        format!("title: {name} | text: {content}")
    } else {
        format!("{name}\n{content}")
    }
}

fn query_text(model: &str, query: &str) -> String {
    if is_gemma(model) {
        format!("task: search result | query: {query}")
    } else {
        query.to_string()
    }
}

/// The similarities of other models differ too much for a common minimum.
pub fn min_similarity(model: &str) -> Option<f64> {
    is_gemma(model).then_some(0.25)
}

/// Why these settings cannot be used at all.
pub fn settings_problem(config: &EmbeddingsConfig) -> Option<String> {
    if config.provider != "ollama" {
        return Some(format!(
            "the provider '{}' is not supported",
            config.provider
        ));
    }
    if !config.base_url.starts_with("http://") {
        return Some(format!(
            "only http:// addresses are supported, not {}",
            config.base_url
        ));
    }
    None
}

fn is_local(base_url: &str) -> bool {
    Url::parse(base_url).is_ok_and(|url| {
        url.host_str().is_some_and(|host| {
            let host = host.trim_matches(['[', ']']);
            host == "localhost"
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
    })
}

#[derive(Debug, Clone)]
pub enum Failure {
    /// Not reachable, or a timeout.
    Unreachable(String),
    ModelMissing(String),
    Other(String),
}

impl Failure {
    pub fn reason(&self) -> &str {
        match self {
            Self::Unreachable(reason) | Self::ModelMissing(reason) | Self::Other(reason) => reason,
        }
    }
}

pub enum QueryVector {
    Ready(Arc<Vec<u8>>),
    Loading,
    Unavailable(String),
}

type QueryKey = (String, String, String);
type QueryAnswer = Option<Result<Arc<Vec<u8>>, String>>;

struct Connection {
    connected: bool,
    /// The number of the last loss of the connection, so a dismissed banner can come back.
    outage: u64,
}

#[derive(Default)]
struct State {
    connections: BTreeMap<String, Connection>,
    outages: u64,
    /// By address and model, with the time of the next try.
    problems: HashMap<(String, String), (String, Instant)>,
    cache: VecDeque<(QueryKey, Arc<Vec<u8>>)>,
    running: HashMap<QueryKey, watch::Receiver<QueryAnswer>>,
}

pub struct Ollama {
    client: Client,
    state: Mutex<State>,
}

#[derive(Deserialize)]
struct EmbedResponse {
    embeddings: Vec<Vec<f32>>,
}

impl Default for Ollama {
    fn default() -> Self {
        let client = Client::builder()
            .redirect(redirect::Policy::none())
            .no_proxy()
            .connect_timeout(CHECK_TIMEOUT)
            .build()
            .expect("a client without TLS can always be built");
        Self {
            client,
            state: Mutex::default(),
        }
    }
}

impl Ollama {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn endpoint(base_url: &str, path: &str) -> String {
        format!("{}/api/{path}", base_url.trim_end_matches('/'))
    }

    /// One embedding per input, all of the same size, as little-endian `f32`.
    pub async fn embed(
        &self,
        base_url: &str,
        model: &str,
        inputs: &[String],
    ) -> Result<Vec<Vec<u8>>, Failure> {
        let unreachable = || Failure::Unreachable(format!("Ollama is not reachable at {base_url}"));
        let response = self
            .client
            .post(Self::endpoint(base_url, "embed"))
            .timeout(REQUEST_TIMEOUT)
            .json(&json!({ "model": model, "input": inputs, "truncate": true }))
            .send()
            .await
            .map_err(|err| {
                if err.is_connect() || err.is_timeout() {
                    unreachable()
                } else {
                    Failure::Other(format!("the request to Ollama failed: {err}"))
                }
            })?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Err(Failure::ModelMissing(format!(
                "the model '{model}' is missing. Run: ollama pull {model}"
            )));
        }
        if !status.is_success() {
            return Err(Failure::Other(format!("Ollama answered with {status}")));
        }
        let answer: EmbedResponse = response.json().await.map_err(|err| {
            if err.is_timeout() {
                unreachable()
            } else {
                Failure::Other(format!("Ollama sent an unexpected answer: {err}"))
            }
        })?;
        let size = answer.embeddings.first().map_or(0, Vec::len);
        if answer.embeddings.len() != inputs.len()
            || size == 0
            || answer.embeddings.iter().any(|e| e.len() != size)
        {
            return Err(Failure::Other(
                "Ollama sent a wrong number of embeddings or dimensions".to_string(),
            ));
        }
        Ok(answer
            .embeddings
            .into_iter()
            .map(|e| e.into_iter().flat_map(f32::to_le_bytes).collect())
            .collect())
    }

    /// Loads no model and sends no text.
    pub async fn is_running(&self, base_url: &str) -> bool {
        self.client
            .get(Self::endpoint(base_url, "version"))
            .timeout(CHECK_TIMEOUT)
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
    }

    /// Returns whether the connection changed.
    pub fn set_connected(&self, base_url: &str, connected: bool) -> bool {
        let mut state = self.state();
        let State {
            connections,
            outages,
            problems,
            ..
        } = &mut *state;
        let known = connections.entry(base_url.to_string()).or_insert_with(|| {
            if !is_local(base_url) {
                tracing::warn!(
                    url = %base_url,
                    "the text of documents is sent to an address that is not on this computer"
                );
            }
            Connection {
                connected: true,
                outage: 0,
            }
        });
        if known.connected == connected {
            return false;
        }
        known.connected = connected;
        if connected {
            problems.retain(|(url, _), _| url != base_url);
        } else {
            *outages += 1;
            known.outage = *outages;
        }
        true
    }

    /// Forgets addresses that no project uses any more.
    pub fn keep_only(&self, urls: &[String]) -> bool {
        let mut state = self.state();
        let mut lost = false;
        state.connections.retain(|url, connection| {
            let used = urls.contains(url);
            lost |= !used && !connection.connected;
            used
        });
        lost
    }

    /// Each address that is not connected, with the number of its outage.
    pub fn disconnected(&self) -> Vec<(String, u64)> {
        self.state()
            .connections
            .iter()
            .filter(|(_, connection)| !connection.connected)
            .map(|(url, connection)| (url.clone(), connection.outage))
            .collect()
    }

    pub fn set_problem(&self, base_url: &str, model: &str, problem: Option<&str>) {
        let key = (base_url.to_string(), model.to_string());
        let mut state = self.state();
        match problem {
            Some(problem) => {
                let next = Instant::now() + RETRY_AFTER;
                state.problems.insert(key, (problem.to_string(), next));
            }
            None => {
                state.problems.remove(&key);
            }
        }
    }

    pub fn problem(&self, base_url: &str, model: &str) -> Option<String> {
        let state = self.state();
        let key = (base_url.to_string(), model.to_string());
        if let Some((problem, _)) = state.problems.get(&key) {
            return Some(problem.clone());
        }
        state
            .connections
            .get(base_url)
            .is_some_and(|connection| !connection.connected)
            .then(|| format!("Ollama is not reachable at {base_url}"))
    }

    /// When the next try is allowed, if the last one failed.
    pub fn retry_at(&self, base_url: &str, model: &str) -> Option<Instant> {
        self.state()
            .problems
            .get(&(base_url.to_string(), model.to_string()))
            .map(|(_, next)| *next)
            .filter(|next| *next > Instant::now())
    }

    pub fn next_retry(&self) -> Option<Instant> {
        let now = Instant::now();
        self.state()
            .problems
            .values()
            .map(|(_, next)| *next)
            .filter(|next| *next > now)
            .min()
    }

    /// The embedding of a query. After `QUERY_WAIT` the request goes on in the background.
    pub async fn query(self: &Arc<Self>, base_url: &str, model: &str, query: &str) -> QueryVector {
        let text = query_text(model, query);
        let key = (base_url.to_string(), model.to_string(), text);
        let mut answer = {
            let mut state = self.state();
            if let Some((_, vector)) = state.cache.iter().find(|(known, _)| *known == key) {
                return QueryVector::Ready(Arc::clone(vector));
            }
            match state.running.get(&key) {
                Some(running) => running.clone(),
                None => {
                    let (sender, receiver) = watch::channel(None);
                    state.running.insert(key.clone(), receiver.clone());
                    let ollama = Arc::clone(self);
                    let key = key.clone();
                    tokio::spawn(async move {
                        let result = ollama.run_query(&key).await;
                        ollama.state().running.remove(&key);
                        sender.send_replace(Some(result));
                    });
                    receiver
                }
            }
        };
        match tokio::time::timeout(QUERY_WAIT, answer.wait_for(Option::is_some)).await {
            Err(_) => QueryVector::Loading,
            Ok(Ok(value)) => match value.clone() {
                Some(Ok(vector)) => QueryVector::Ready(vector),
                Some(Err(reason)) => QueryVector::Unavailable(reason),
                None => QueryVector::Loading,
            },
            Ok(Err(_)) => QueryVector::Unavailable("the request to Ollama stopped".to_string()),
        }
    }

    async fn run_query(&self, key: &QueryKey) -> Result<Arc<Vec<u8>>, String> {
        let (base_url, model, text) = key;
        let vector = self
            .embed(base_url, model, std::slice::from_ref(text))
            .await
            .map_err(|failure| failure.reason().to_string())?
            .into_iter()
            .next()
            .map(Arc::new)
            .ok_or_else(|| "Ollama sent no embedding".to_string())?;
        let mut state = self.state();
        state.cache.push_front((key.clone(), Arc::clone(&vector)));
        state.cache.truncate(CACHED_QUERIES);
        Ok(vector)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use axum::{
        Json, Router,
        extract::State as Shared,
        routing::{get, post},
    };
    use serde_json::Value;

    use super::*;

    #[derive(Clone, Default)]
    pub(crate) enum Behavior {
        #[default]
        Normal,
        ModelMissing,
        /// Fails for a request with this text.
        Rejects(&'static str),
        /// Answers with one embedding too few.
        WrongCount,
        Slow(Duration),
    }

    #[derive(Clone, Default)]
    struct Shown {
        behavior: Arc<Mutex<Behavior>>,
        requests: Arc<Mutex<Vec<Vec<String>>>>,
    }

    /// An Ollama whose embeddings say which of a few topics a text is about.
    pub(crate) struct FakeOllama {
        pub(crate) url: String,
        shown: Shown,
    }

    fn topics(text: &str) -> Vec<f32> {
        let text = text.to_lowercase();
        let about = |words: &[&str]| f32::from(words.iter().any(|w| text.contains(w)));
        vec![
            about(&["password", "sign in"]),
            about(&["invoice", "money"]),
            about(&["pizza"]),
            0.01,
        ]
    }

    async fn answer(
        Shared(shown): Shared<Shown>,
        Json(body): Json<Value>,
    ) -> Result<Json<Value>, StatusCode> {
        let inputs: Vec<String> = serde_json::from_value(body["input"].clone()).unwrap();
        assert_eq!(body["truncate"], true);
        shown.requests.lock().unwrap().push(inputs.clone());
        let behavior = shown.behavior.lock().unwrap().clone();
        let mut embeddings: Vec<_> = inputs.iter().map(|text| topics(text)).collect();
        match behavior {
            Behavior::Normal => {}
            Behavior::ModelMissing => return Err(StatusCode::NOT_FOUND),
            Behavior::Rejects(word) => {
                if inputs.iter().any(|text| text.contains(word)) {
                    return Err(StatusCode::INTERNAL_SERVER_ERROR);
                }
            }
            Behavior::WrongCount => drop(embeddings.pop()),
            Behavior::Slow(delay) => tokio::time::sleep(delay).await,
        }
        Ok(Json(json!({ "embeddings": embeddings })))
    }

    impl FakeOllama {
        pub(crate) async fn start() -> Self {
            let shown = Shown::default();
            let app = Router::new()
                .route("/api/embed", post(answer))
                .route("/api/version", get(|| async { "{}" }))
                .with_state(shown.clone());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await });
            Self { url, shown }
        }

        pub(crate) fn behave(&self, behavior: Behavior) {
            *self.shown.behavior.lock().unwrap() = behavior;
        }

        /// The texts of each request since the last call.
        pub(crate) fn requests(&self) -> Vec<Vec<String>> {
            std::mem::take(&mut *self.shown.requests.lock().unwrap())
        }
    }

    /// An address on which nothing listens.
    pub(crate) async fn closed_url() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    }

    #[test]
    fn only_embeddinggemma_gets_its_prompts() {
        let gemma = "embeddinggemma:300m";
        assert_eq!(
            section_text(gemma, "T", "A > B", "text"),
            "title: T > A > B | text: text"
        );
        assert_eq!(section_text(gemma, "T", "", "x"), "title: T | text: x");
        assert_eq!(section_text("other", "T", "A", "text"), "T > A\ntext");
        assert_eq!(query_text(gemma, "q"), "task: search result | query: q");
        assert_eq!(query_text("other", "q"), "q");
        assert_eq!(min_similarity(gemma), Some(0.25));
        assert_eq!(min_similarity("other"), None);
    }

    #[test]
    fn unsupported_settings_are_explained() {
        let problem = |provider: &str, base_url: &str| {
            settings_problem(&EmbeddingsConfig {
                provider: provider.to_string(),
                base_url: base_url.to_string(),
                model: "m".to_string(),
            })
        };
        assert_eq!(problem("ollama", "http://127.0.0.1:11434"), None);
        assert!(problem("openai", "http://x").unwrap().contains("openai"));
        assert!(
            problem("ollama", "https://x")
                .unwrap()
                .contains("https://x")
        );
    }

    #[test]
    fn only_loopback_addresses_are_local() {
        for url in ["http://localhost:1", "http://127.0.0.2", "http://[::1]:1/"] {
            assert!(is_local(url), "{url}");
        }
        for url in [
            "http://10.0.0.1",
            "http://localhost.example.com",
            "nonsense",
        ] {
            assert!(!is_local(url), "{url}");
        }
    }

    #[test]
    fn every_outage_has_its_own_number() {
        let ollama = Ollama::default();
        let url = "http://127.0.0.1:1";
        assert!(!ollama.set_connected(url, true));
        assert!(ollama.disconnected().is_empty());
        assert!(ollama.set_connected(url, false));
        assert!(!ollama.set_connected(url, false));
        assert_eq!(ollama.disconnected(), [(url.to_string(), 1)]);
        assert!(ollama.problem(url, "m").unwrap().contains(url));

        ollama.set_problem(url, "m", Some("broken"));
        assert_eq!(ollama.problem(url, "m").unwrap(), "broken");
        assert!(ollama.retry_at(url, "m").is_some() && ollama.next_retry().is_some());
        assert!(ollama.set_connected(url, true));
        assert_eq!(ollama.problem(url, "m"), None);
        assert!(ollama.retry_at(url, "m").is_none() && ollama.next_retry().is_none());

        ollama.set_connected(url, false);
        assert_eq!(ollama.disconnected(), [(url.to_string(), 2)]);
        assert!(!ollama.keep_only(&[url.to_string()]));
        assert!(ollama.keep_only(&[]));
        assert!(ollama.disconnected().is_empty());
    }

    #[tokio::test]
    async fn failures_are_told_apart() {
        let fake = FakeOllama::start().await;
        let ollama = Ollama::default();
        let inputs = ["a password".to_string(), "pizza".to_string()];
        let base = format!("{}/", fake.url);
        let vectors = ollama.embed(&base, "m", &inputs).await.unwrap();
        assert_eq!(vectors.len(), 2);
        let first: Vec<u8> = topics(&inputs[0])
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect();
        assert_eq!(vectors[0], first);
        assert!(ollama.is_running(&base).await);

        fake.behave(Behavior::ModelMissing);
        let missing = ollama.embed(&fake.url, "m", &inputs).await.unwrap_err();
        assert!(matches!(missing, Failure::ModelMissing(_)));
        assert!(missing.reason().contains("ollama pull m"));
        for behavior in [Behavior::WrongCount, Behavior::Rejects("pizza")] {
            fake.behave(behavior);
            let other = ollama.embed(&fake.url, "m", &inputs).await.unwrap_err();
            assert!(matches!(other, Failure::Other(_)), "{other:?}");
        }

        let url = closed_url().await;
        let gone = ollama.embed(&url, "m", &inputs).await.unwrap_err();
        assert!(matches!(gone, Failure::Unreachable(_)), "{gone:?}");
        assert!(!ollama.is_running(&url).await);
    }

    #[tokio::test]
    async fn a_slow_query_goes_on_in_the_background_and_is_remembered() {
        let fake = FakeOllama::start().await;
        fake.behave(Behavior::Slow(QUERY_WAIT + Duration::from_millis(500)));
        let ollama = Arc::new(Ollama::default());
        let (first, second) = tokio::join!(
            ollama.query(&fake.url, "m", "q"),
            ollama.query(&fake.url, "m", "q")
        );
        assert!(matches!(first, QueryVector::Loading));
        assert!(matches!(second, QueryVector::Loading));
        let third = ollama.query(&fake.url, "m", "q").await;
        assert!(matches!(third, QueryVector::Ready(_)));
        let fourth = ollama.query(&fake.url, "m", "q").await;
        assert!(matches!(fourth, QueryVector::Ready(_)));
        assert_eq!(fake.requests(), [["q"]]);
    }
}
