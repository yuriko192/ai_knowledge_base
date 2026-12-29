//! A small imitation of Confluence for tests. A profile with the address of `Fake::site` reaches it.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, MutexGuard},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use reqwest::Url;
use serde_json::{Value, json};

#[derive(Clone, Default)]
pub struct FakePage {
    pub title: String,
    pub version: i64,
    pub message: String,
    pub xhtml: String,
    pub is_draft: bool,
}

#[derive(Clone)]
pub struct FakeFile {
    pub id: String,
    pub name: String,
    pub version: i64,
    pub bytes: Vec<u8>,
}

#[derive(Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub authorization: Option<String>,
}

struct Failure {
    method: &'static str,
    path: String,
    status: u16,
    /// The change is made, and only the answer is lost.
    works: bool,
    headers: Vec<(&'static str, String)>,
}

#[derive(Default)]
pub struct Model {
    pub pages: BTreeMap<String, FakePage>,
    /// Unfinished edits of published pages: title and XHTML.
    pub drafts: BTreeMap<String, (String, String)>,
    pub files: BTreeMap<String, Vec<FakeFile>>,
    pub requests: Vec<Request>,
    failures: Vec<Failure>,
    last_id: u64,
}

#[derive(Clone)]
pub struct Fake {
    model: Arc<Mutex<Model>>,
    port: u16,
}

/// Where the requests for a site go in tests.
pub fn address(site: &str) -> String {
    site.strip_prefix("https://fake-")
        .and_then(|rest| rest.strip_suffix(".example"))
        .map_or_else(
            || site.to_string(),
            |port| format!("http://127.0.0.1:{port}"),
        )
}

impl Fake {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fake = Self {
            model: Arc::default(),
            port: listener.local_addr().unwrap().port(),
        };
        let app = Router::new().fallback(answer).with_state(fake.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        fake
    }

    pub fn site(&self) -> String {
        format!("https://fake-{}.example", self.port)
    }

    pub fn url(&self, id: &str) -> String {
        format!("{}/wiki/spaces/ENG/pages/{id}", self.site())
    }

    pub fn model(&self) -> MutexGuard<'_, Model> {
        self.model.lock().unwrap()
    }

    /// Saves a page like the editor of Confluence.
    pub fn save(&self, id: &str, title: &str, xhtml: &str) {
        let mut model = self.model();
        let page = model.pages.entry(id.to_string()).or_default();
        page.title = title.to_string();
        page.xhtml = xhtml.to_string();
        page.version += 1;
        page.message = String::new();
    }

    pub fn attach(&self, page_id: &str, name: &str, bytes: &[u8]) {
        self.model().attach(page_id, name, bytes);
    }

    /// The next request that fits gets this status.
    pub fn fail(&self, method: &'static str, path: &str, status: u16) {
        self.fail_with(method, path, status, false, vec![]);
    }

    pub fn fail_with(
        &self,
        method: &'static str,
        path: &str,
        status: u16,
        works: bool,
        headers: Vec<(&'static str, String)>,
    ) {
        self.model().failures.push(Failure {
            method,
            path: path.to_string(),
            status,
            works,
            headers,
        });
    }

    pub fn count(&self, method: &str) -> usize {
        let model = self.model();
        model.requests.iter().filter(|r| r.method == method).count()
    }
}

impl Model {
    fn attach(&mut self, page_id: &str, name: &str, bytes: &[u8]) -> FakeFile {
        self.last_id += 1;
        let new_id = format!("att{}", self.last_id);
        let files = self.files.entry(page_id.to_string()).or_default();
        let known = files.iter().position(|file| file.name == name);
        let at = known.unwrap_or_else(|| {
            files.push(FakeFile {
                id: new_id,
                name: name.to_string(),
                version: 0,
                bytes: Vec::new(),
            });
            files.len() - 1
        });
        files[at].version += 1;
        files[at].bytes = bytes.to_vec();
        files[at].clone()
    }

    fn page(&self, id: &str, wants_draft: bool) -> Response {
        let Some(page) = self.pages.get(id) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if page.is_draft && !wants_draft {
            return StatusCode::NOT_FOUND.into_response();
        }
        let mut page = page.clone();
        let mut status = if page.is_draft { "draft" } else { "current" };
        if let Some((title, xhtml)) = self.drafts.get(id).filter(|_| wants_draft) {
            page.title.clone_from(title);
            page.xhtml.clone_from(xhtml);
            page.version = 1;
            status = "draft";
        }
        Json(json!({
            "id": id,
            "title": page.title,
            "status": status,
            "spaceId": "100",
            "version": {
                "number": page.version,
                "createdAt": "2026-12-28T10:00:00Z",
                "message": page.message,
            },
            "body": { "storage": { "value": page.xhtml } },
        }))
        .into_response()
    }

    fn handle(&mut self, method: &Method, url: &Url, body: &[u8]) -> Response {
        let query: HashMap<String, String> = url.query_pairs().into_owned().collect();
        let list = |results: Value| Json(json!({ "results": results })).into_response();
        let parts: Vec<&str> = url.path().trim_matches('/').split('/').collect();
        match (method.as_str(), parts.as_slice()) {
            ("GET", ["wiki", "rest", "api", "user", "current"]) => {
                Json(json!({ "type": "known" })).into_response()
            }
            ("GET", ["wiki", "api", "v2", "spaces"]) => {
                list(json!([{ "id": "100", "key": "ENG" }]))
            }
            ("POST", ["wiki", "api", "v2", "users-bulk"]) => {
                list(json!([{ "accountId": "abc-1", "displayName": "Ada" }]))
            }
            ("GET", ["wiki", "api", "v2", "pages"]) => {
                let found = self.pages.iter().filter(|(_, p)| p.title == query["title"]);
                list(found.map(|(id, _)| json!({ "id": id })).collect())
            }
            ("GET", ["wiki", "api", "v2", "pages", id]) => {
                self.page(id, query.contains_key("get-draft"))
            }
            ("GET", ["wiki", "api", "v2", "pages", _, "properties"]) => list(json!([])),
            ("GET", ["wiki", "api", "v2", "pages", id, "attachments"]) => {
                let files = self.files.get(*id).cloned().unwrap_or_default();
                let entry = |file: &FakeFile| {
                    json!({
                        "id": file.id,
                        "title": file.name,
                        "mediaType": "image/png",
                        "fileSize": file.bytes.len(),
                        "version": { "number": file.version },
                    })
                };
                list(files.iter().map(entry).collect())
            }
            (
                "GET",
                [
                    "wiki",
                    "rest",
                    "api",
                    "content",
                    id,
                    "child",
                    "attachment",
                    file,
                    "download",
                ],
            ) => {
                let files = self.files.get(*id).cloned().unwrap_or_default();
                match files.into_iter().find(|known| known.id == *file) {
                    Some(file) => file.bytes.into_response(),
                    None => StatusCode::NOT_FOUND.into_response(),
                }
            }
            ("PUT", ["wiki", "rest", "api", "content", id, "child", "attachment"]) => {
                let text = String::from_utf8_lossy(body);
                let name = text
                    .split_once("filename=\"")
                    .and_then(|(_, rest)| rest.split_once('"'))
                    .unwrap()
                    .0
                    .to_string();
                let start = body
                    .windows(4)
                    .position(|part| part == b"\r\n\r\n")
                    .unwrap()
                    + 4;
                let length = body[start..]
                    .windows(4)
                    .position(|part| part == b"\r\n--")
                    .unwrap();
                let file = self.attach(id, &name, &body[start..start + length]);
                list(json!([{ "id": file.id, "version": { "number": file.version } }]))
            }
            ("POST", ["wiki", "api", "v2", "pages"]) => {
                let sent: Value = serde_json::from_slice(body).unwrap();
                self.last_id += 1;
                let id = format!("9{}", self.last_id);
                let page = FakePage {
                    title: sent["title"].as_str().unwrap().to_string(),
                    xhtml: sent["body"]["value"].as_str().unwrap().to_string(),
                    version: 1,
                    message: String::new(),
                    is_draft: sent["status"] == "draft",
                };
                self.pages.insert(id.clone(), page);
                self.page(&id, true)
            }
            ("PUT", ["wiki", "api", "v2", "pages", id]) => {
                let sent: Value = serde_json::from_slice(body).unwrap();
                let Some(page) = self.pages.get_mut(*id) else {
                    return StatusCode::NOT_FOUND.into_response();
                };
                let version = sent["version"]["number"].as_i64().unwrap();
                let expected = if page.is_draft { 1 } else { page.version + 1 };
                if version != expected {
                    let error = json!({ "errors": [{ "title": "Version must be incremented" }] });
                    return (StatusCode::CONFLICT, Json(error)).into_response();
                }
                page.version = version;
                page.is_draft = sent["status"] == "draft";
                page.title = sent["title"].as_str().unwrap().to_string();
                page.xhtml = sent["body"]["value"].as_str().unwrap().to_string();
                page.message = sent["version"]["message"].as_str().unwrap().to_string();
                self.drafts.remove(*id);
                self.page(id, true)
            }
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    }
}

async fn answer(
    State(fake): State<Fake>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut model = fake.model();
    let authorization = headers.get(header::AUTHORIZATION);
    model.requests.push(Request {
        method: method.to_string(),
        path: uri.to_string(),
        authorization: authorization.map(|value| value.to_str().unwrap().to_string()),
    });
    let url = Url::parse(&format!("http://fake{uri}")).unwrap();
    let failure = model
        .failures
        .iter()
        .position(|f| f.method == method.as_str() && url.path().ends_with(&f.path));
    let Some(at) = failure else {
        return model.handle(&method, &url, &body);
    };
    let failure = model.failures.remove(at);
    if failure.works {
        model.handle(&method, &url, &body);
    }
    let mut response = StatusCode::from_u16(failure.status)
        .unwrap()
        .into_response();
    for (name, value) in failure.headers {
        response.headers_mut().insert(name, value.parse().unwrap());
    }
    response
}
