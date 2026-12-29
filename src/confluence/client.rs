//! Requests to Confluence Cloud. Errors never contain the email, the token or the text of a page.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use reqwest::{
    Client, Method, RequestBuilder, Response, StatusCode, Url, header, multipart, redirect,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use zeroize::Zeroizing;

use crate::{
    attachment::MAX_ATTACHMENT_BYTES,
    auth::Gate,
    error::{EngineError, Result},
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const PAGE_TIMEOUT: Duration = Duration::from_secs(30);
const FILE_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_PAGE_BYTES: u64 = 20 * 1024 * 1024;
const MAX_REASON_BYTES: u64 = 64 * 1024;
const MAX_WAIT: Duration = Duration::from_secs(60);
const DEFAULT_WAIT: Duration = Duration::from_secs(2);
const TRIES: u32 = 3;
pub const PARALLEL_REQUESTS: usize = 4;
const USERS_PER_REQUEST: usize = 100;
const MAX_PAGES_OF_LIST: usize = 40;

/// What a profile gives access to.
#[derive(Clone)]
pub struct Access {
    pub profile: String,
    /// For example `https://acme.atlassian.net`.
    pub site: String,
    pub email: Zeroizing<String>,
    pub token: Zeroizing<String>,
    /// Shared by all requests of the profile.
    pub slots: Arc<Semaphore>,
    /// Closed when the vault is locked, which stops the next request.
    pub gate: Gate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub id: String,
    pub title: String,
    /// `current` or `draft`.
    pub status: String,
    pub space_id: String,
    pub version: i64,
    pub changed_at: String,
    pub message: String,
    pub xhtml: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteFile {
    pub id: String,
    pub filename: String,
    pub media_type: String,
    pub version: i64,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct Space {
    pub id: String,
    pub key: String,
}

/// A page to write. Its `version` is the new one.
pub struct PageUpdate<'a> {
    pub id: &'a str,
    pub draft: bool,
    pub title: &'a str,
    pub xhtml: &'a str,
    pub version: i64,
    pub message: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardTitle {
    pub title: String,
    pub status: Option<String>,
    /// `new`, `indeterminate` or `done`, as Jira names them.
    pub category: Option<String>,
}

#[derive(Deserialize)]
struct RawVersion {
    number: i64,
    #[serde(rename = "createdAt", default)]
    created_at: String,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPage {
    id: String,
    #[serde(default)]
    title: String,
    status: String,
    #[serde(default)]
    space_id: String,
    version: RawVersion,
    #[serde(default)]
    body: Value,
}

impl From<RawPage> for Page {
    fn from(raw: RawPage) -> Self {
        let xhtml = raw.body["storage"]["value"].as_str().unwrap_or_default();
        Self {
            id: raw.id,
            title: raw.title,
            status: raw.status,
            space_id: raw.space_id,
            version: raw.version.number,
            changed_at: raw.version.created_at,
            message: raw.version.message.unwrap_or_default(),
            xhtml: xhtml.to_string(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFile {
    id: String,
    title: String,
    #[serde(default)]
    media_type: String,
    #[serde(default)]
    file_size: u64,
    version: RawVersion,
}

#[derive(Deserialize)]
struct List<T> {
    results: Vec<T>,
    #[serde(rename = "_links", default)]
    links: Value,
}

fn unavailable(reason: impl Into<String>) -> EngineError {
    EngineError::ConfluenceUnavailable(reason.into())
}

/// The kind of failure, without the address, which could contain a title.
fn transport_error(err: &reqwest::Error) -> EngineError {
    unavailable(if err.is_timeout() {
        "it did not answer in time"
    } else if err.is_connect() {
        "no connection"
    } else if err.is_decode() {
        "its answer cannot be read"
    } else {
        "the connection was lost"
    })
}

#[derive(Clone)]
pub struct ConfluenceClient {
    http: Client,
    access: Access,
}

/// Neither client follows redirects, so that the token never reaches another host.
pub fn http_client() -> Result<Client> {
    Client::builder()
        // The imitation of Confluence in the tests has no certificate.
        .https_only(!cfg!(test))
        .redirect(redirect::Policy::none())
        .referer(false)
        .connect_timeout(CONNECT_TIMEOUT)
        .user_agent("cowrite")
        .build()
        .map_err(|err| unavailable(format!("the HTTPS client cannot start: {err}")))
}

impl ConfluenceClient {
    pub fn new(http: Client, access: Access) -> Self {
        Self { http, access }
    }

    pub fn site(&self) -> &str {
        &self.access.site
    }

    fn url(&self, path: &str) -> Result<Url> {
        #[cfg(not(test))]
        let site = &self.access.site;
        #[cfg(test)]
        let site = super::fake::address(&self.access.site);
        Url::parse(&format!("{site}{path}"))
            .map_err(|_| unavailable("the address of the profile is not valid"))
    }

    fn request(&self, method: Method, url: Url) -> RequestBuilder {
        self.http
            .request(method, url)
            .timeout(PAGE_TIMEOUT)
            .basic_auth(self.access.email.as_str(), Some(self.access.token.as_str()))
            .header(header::ACCEPT, "application/json")
    }

    /// `repeat_on_503` must be false for a request that changes something, because it may already
    /// have worked.
    async fn send(
        &self,
        repeat_on_503: bool,
        build: impl Fn() -> Result<RequestBuilder>,
    ) -> Result<Response> {
        let _slot = self
            .access
            .slots
            .acquire()
            .await
            .map_err(|_| unavailable("the server is stopping"))?;
        let mut tried = 0;
        loop {
            tried += 1;
            if !self.access.gate.is_open() {
                return Err(EngineError::VaultLocked);
            }
            let response = build()?.send().await.map_err(|err| transport_error(&err))?;
            let status = response.status();
            let again = status == StatusCode::TOO_MANY_REQUESTS
                || (status == StatusCode::SERVICE_UNAVAILABLE && repeat_on_503);
            if !again || tried == TRIES {
                return Ok(response);
            }
            let wait = response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok()?.trim().parse().ok())
                .map_or(DEFAULT_WAIT * tried, Duration::from_secs);
            tokio::time::sleep(wait.min(MAX_WAIT)).await;
        }
    }

    async fn check(&self, response: Response) -> Result<Response> {
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        Err(match status {
            StatusCode::UNAUTHORIZED => EngineError::ConfluenceAuth(self.access.profile.clone()),
            StatusCode::NOT_FOUND | StatusCode::GONE => EngineError::ConfluenceNotFound,
            StatusCode::FORBIDDEN => {
                EngineError::ConfluenceRejected("this account has no permission".to_string())
            }
            StatusCode::BAD_REQUEST
            | StatusCode::CONFLICT
            | StatusCode::PAYLOAD_TOO_LARGE
            | StatusCode::UNPROCESSABLE_ENTITY => {
                let reason = read(response, MAX_REASON_BYTES).await.unwrap_or_default();
                EngineError::ConfluenceRejected(reason_of(&reason, status))
            }
            StatusCode::TOO_MANY_REQUESTS => unavailable("too many requests, try again later"),
            status if status.is_redirection() => {
                unavailable("it answered with another address. Check the base URL of the profile")
            }
            status => unavailable(format!("it answered with status {}", status.as_u16())),
        })
    }

    async fn json<T: serde::de::DeserializeOwned>(&self, response: Response) -> Result<T> {
        let response = self.check(response).await?;
        let bytes = read(response, MAX_PAGE_BYTES).await?;
        serde_json::from_slice(&bytes).map_err(|_| unavailable("its answer cannot be read"))
    }

    async fn get<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T> {
        let mut url = self.url(path)?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let response = self
            .send(true, || Ok(self.request(Method::GET, url.clone())))
            .await?;
        self.json(response).await
    }

    async fn change<T: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: &Value,
    ) -> Result<T> {
        let url = self.url(path)?;
        let response = self
            .send(false, || {
                Ok(self.request(method.clone(), url.clone()).json(body))
            })
            .await?;
        self.json(response).await
    }

    /// Every entry of a list that continues through its `next` link.
    async fn list<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Vec<T>> {
        let mut page: List<T> = self.get(path, query).await?;
        let mut all = page.results;
        for _ in 0..MAX_PAGES_OF_LIST {
            let Some(next) = page.links["next"].as_str() else {
                break;
            };
            // A path, so that the answer cannot name another host.
            if !next.starts_with("/wiki/") {
                break;
            }
            page = self.get(next, &[]).await?;
            all.append(&mut page.results);
        }
        Ok(all)
    }

    pub async fn test(&self) -> Result<()> {
        // A wrong token is treated as an anonymous reader by some endpoints, but not by this one.
        let user: Value = self.get("/wiki/rest/api/user/current", &[]).await?;
        if user["type"].as_str() == Some("anonymous") {
            return Err(EngineError::ConfluenceAuth(self.access.profile.clone()));
        }
        let _: Value = self.get("/wiki/api/v2/spaces", &[("limit", "1")]).await?;
        Ok(())
    }

    pub async fn page(&self, id: &str) -> Result<Page> {
        let path = format!("/wiki/api/v2/pages/{id}");
        let raw: RawPage = self.get(&path, &[("body-format", "storage")]).await?;
        Ok(raw.into())
    }

    pub async fn draft(&self, id: &str) -> Result<Page> {
        let path = format!("/wiki/api/v2/pages/{id}");
        let raw: RawPage = self
            .get(&path, &[("body-format", "storage"), ("get-draft", "true")])
            .await?;
        Ok(raw.into())
    }

    pub async fn has_full_width(&self, id: &str) -> Result<bool> {
        let path = format!("/wiki/api/v2/pages/{id}/properties");
        let list: List<Value> = self
            .get(&path, &[("key", "content-appearance-published")])
            .await?;
        Ok(list
            .results
            .first()
            .and_then(|property| property["value"].as_str())
            .is_some_and(|value| matches!(value, "full-width" | "max")))
    }

    pub async fn space(&self, id: &str) -> Result<Space> {
        self.one_space(&[("ids", id)]).await
    }

    pub async fn space_by_key(&self, key: &str) -> Result<Space> {
        self.one_space(&[("keys", key)]).await
    }

    async fn one_space(&self, query: &[(&str, &str)]) -> Result<Space> {
        let list: List<Value> = self.get("/wiki/api/v2/spaces", query).await?;
        let space = list
            .results
            .first()
            .ok_or(EngineError::ConfluenceNotFound)?;
        let text = |name: &str| space[name].as_str().unwrap_or_default().to_string();
        Ok(Space {
            id: text("id"),
            key: text("key"),
        })
    }

    /// The ID of the page with this title, if there is exactly one.
    pub async fn page_by_title(&self, space_id: &str, title: &str) -> Result<Option<String>> {
        let list: List<Value> = self
            .get(
                "/wiki/api/v2/pages",
                &[("space-id", space_id), ("title", title), ("limit", "2")],
            )
            .await?;
        Ok(match list.results.as_slice() {
            [page] => page["id"].as_str().map(str::to_string),
            _ => None,
        })
    }

    /// The names of people by account ID. Unknown accounts are left out.
    pub async fn names(&self, account_ids: &[String]) -> Result<BTreeMap<String, String>> {
        let mut names = BTreeMap::new();
        for ids in account_ids.chunks(USERS_PER_REQUEST) {
            let body = json!({ "accountIds": ids });
            let url = self.url("/wiki/api/v2/users-bulk")?;
            let response = self
                .send(true, || {
                    Ok(self.request(Method::POST, url.clone()).json(&body))
                })
                .await?;
            let list: List<Value> = self.json(response).await?;
            for user in list.results {
                let text = |name: &str| user[name].as_str().filter(|text| !text.is_empty());
                if let (Some(id), Some(name)) = (
                    text("accountId"),
                    text("displayName").or(text("publicName")),
                ) {
                    names.insert(id.to_string(), name.to_string());
                }
            }
        }
        Ok(names)
    }

    pub async fn files(&self, page_id: &str) -> Result<Vec<RemoteFile>> {
        let path = format!("/wiki/api/v2/pages/{page_id}/attachments");
        let raw: Vec<RawFile> = self.list(&path, &[("limit", "250")]).await?;
        Ok(raw
            .into_iter()
            .map(|file| RemoteFile {
                id: file.id,
                filename: file.title,
                media_type: file.media_type,
                version: file.version.number,
                size: file.file_size,
            })
            .collect())
    }

    /// The media server that a download is redirected to never gets the token.
    pub async fn download(&self, page_id: &str, file: &RemoteFile) -> Result<Vec<u8>> {
        let too_large = || EngineError::AttachmentTooLarge(MAX_ATTACHMENT_BYTES / 1024 / 1024);
        if file.size > MAX_ATTACHMENT_BYTES {
            return Err(too_large());
        }
        let mut url = self.url(&format!(
            "/wiki/rest/api/content/{page_id}/child/attachment/{}/download",
            file.id
        ))?;
        url.query_pairs_mut()
            .append_pair("version", &file.version.to_string());
        let response = self
            .send(true, || {
                Ok(self
                    .request(Method::GET, url.clone())
                    .header(header::ACCEPT, "*/*")
                    .timeout(FILE_TIMEOUT))
            })
            .await?;
        let response = if response.status().is_redirection() {
            let target = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| url.join(value.to_str().ok()?).ok())
                .filter(|target| target.scheme() == "https")
                .ok_or_else(|| unavailable("the file has no usable address"))?;
            self.http
                .get(target)
                .timeout(FILE_TIMEOUT)
                .send()
                .await
                .map_err(|err| transport_error(&err))?
        } else {
            response
        };
        if !response.status().is_success() {
            self.check(response).await?;
            return Err(unavailable("the file cannot be loaded"));
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_ATTACHMENT_BYTES)
        {
            return Err(too_large());
        }
        read(response, MAX_ATTACHMENT_BYTES).await
    }

    /// Adds a file to a page, or a new version if the page has one with this name.
    pub async fn upload(
        &self,
        page_id: &str,
        draft: bool,
        filename: &str,
        mime_type: &str,
        bytes: Vec<u8>,
    ) -> Result<(String, i64)> {
        let mut url = self.url(&format!(
            "/wiki/rest/api/content/{page_id}/child/attachment"
        ))?;
        if draft {
            url.query_pairs_mut().append_pair("status", "draft");
        }
        let bytes = Arc::new(bytes);
        let response = self
            .send(false, || {
                let part = multipart::Part::bytes(bytes.as_ref().clone())
                    .file_name(filename.to_string())
                    .mime_str(mime_type)
                    .map_err(|_| unavailable("the type of the file is not valid"))?;
                let form = multipart::Form::new()
                    .part("file", part)
                    .text("minorEdit", "true");
                Ok(self
                    .request(Method::PUT, url.clone())
                    .header("X-Atlassian-Token", "nocheck")
                    .timeout(FILE_TIMEOUT)
                    .multipart(form))
            })
            .await?;
        let answer: Value = self.json(response).await?;
        // A list with one entry, or that entry alone.
        let file = answer["results"].get(0).unwrap_or(&answer);
        let id = file["id"]
            .as_str()
            .ok_or_else(|| unavailable("it did not confirm the file"))?;
        Ok((
            id.to_string(),
            file["version"]["number"].as_i64().unwrap_or(1),
        ))
    }

    pub async fn create_page(
        &self,
        space_id: &str,
        parent_id: &str,
        draft: bool,
        title: &str,
        xhtml: &str,
    ) -> Result<Page> {
        let body = json!({
            "spaceId": space_id,
            "parentId": parent_id,
            "status": if draft { "draft" } else { "current" },
            "title": title,
            "body": { "representation": "storage", "value": xhtml },
        });
        let raw: RawPage = self
            .change(Method::POST, "/wiki/api/v2/pages", &body)
            .await?;
        Ok(raw.into())
    }

    pub async fn update_page(&self, update: &PageUpdate<'_>) -> Result<Page> {
        let body = json!({
            "id": update.id,
            "status": if update.draft { "draft" } else { "current" },
            "title": update.title,
            "body": { "representation": "storage", "value": update.xhtml },
            "version": { "number": update.version, "message": update.message },
        });
        let path = format!("/wiki/api/v2/pages/{}", update.id);
        let raw: RawPage = self.change(Method::PUT, &path, &body).await?;
        Ok(raw.into())
    }

    pub async fn issue_title(&self, key: &str) -> Result<CardTitle> {
        let issue: Value = self
            .get(
                &format!("/rest/api/3/issue/{key}"),
                &[("fields", "summary,status")],
            )
            .await?;
        let fields = &issue["fields"];
        let text = |value: &Value| value.as_str().map(str::to_string);
        Ok(CardTitle {
            title: text(&fields["summary"]).ok_or(EngineError::ConfluenceNotFound)?,
            status: text(&fields["status"]["name"]),
            category: text(&fields["status"]["statusCategory"]["key"]),
        })
    }

    pub async fn page_title(&self, id: &str) -> Result<CardTitle> {
        let raw: RawPage = self.get(&format!("/wiki/api/v2/pages/{id}"), &[]).await?;
        Ok(CardTitle {
            title: raw.title,
            status: None,
            category: None,
        })
    }
}

async fn read(mut response: Response, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| transport_error(&err))?
    {
        if (bytes.len() + chunk.len()) as u64 > limit {
            return Err(unavailable("its answer is too large"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// The explanation in an error of either version of the API.
fn reason_of(body: &[u8], status: StatusCode) -> String {
    const MAX_CHARS: usize = 300;
    let value: Value = serde_json::from_slice(body).unwrap_or_default();
    let reason = value["errors"][0]["title"]
        .as_str()
        .map(|title| match value["errors"][0]["detail"].as_str() {
            Some(detail) if !detail.is_empty() => format!("{title}. {detail}"),
            _ => title.to_string(),
        })
        .or_else(|| value["message"].as_str().map(str::to_string))
        .unwrap_or_else(|| format!("status {}", status.as_u16()));
    reason.chars().take(MAX_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::confluence::fake::Fake;

    fn client(fake: &Fake) -> (ConfluenceClient, crate::auth::Auth) {
        let auth = crate::auth::Auth::new(None);
        let access = Access {
            profile: "work".into(),
            site: fake.site(),
            email: "me@example.com".to_string().into(),
            token: "secret-token".to_string().into(),
            slots: Arc::new(Semaphore::new(PARALLEL_REQUESTS)),
            gate: auth.gate(),
        };
        (ConfluenceClient::new(http_client().unwrap(), access), auth)
    }

    #[tokio::test]
    async fn answers_become_errors_without_secrets() {
        let fake = Fake::start().await;
        let (client, _auth) = client(&fake);
        for (status, code) in [
            (400, "CONFLUENCE_REJECTED"),
            (401, "CONFLUENCE_AUTH"),
            (403, "CONFLUENCE_REJECTED"),
            (404, "CONFLUENCE_NOT_FOUND"),
            (302, "CONFLUENCE_UNAVAILABLE"),
            (500, "CONFLUENCE_UNAVAILABLE"),
        ] {
            fake.fail("GET", "/pages/1", status);
            let err = client.page("1").await.unwrap_err();
            assert_eq!(err.code(), code, "{status}");
            let text = err.to_string();
            assert!(
                !text.contains("secret-token") && !text.contains("me@"),
                "{text}"
            );
        }
    }

    #[tokio::test]
    async fn a_change_is_only_repeated_if_it_was_surely_not_made() {
        let fake = Fake::start().await;
        fake.save("1", "T", "<p>x</p>");
        let (client, _auth) = client(&fake);
        let now = || vec![("retry-after", "0".to_string())];
        let update = PageUpdate {
            id: "1",
            draft: false,
            title: "T",
            xhtml: "<p>y</p>",
            version: 2,
            message: "m",
        };
        for status in [429, 503] {
            fake.fail_with("GET", "/pages/1", status, false, now());
            assert_eq!(client.page("1").await.unwrap().title, "T");
        }
        fake.fail_with("PUT", "/pages/1", 503, false, now());
        assert!(client.update_page(&update).await.is_err());
        assert_eq!(fake.count("PUT"), 1);
        fake.fail_with("PUT", "/pages/1", 429, false, now());
        assert_eq!(client.update_page(&update).await.unwrap().version, 2);
        assert_eq!(fake.count("PUT"), 3);

        let before = fake.count("GET");
        for _ in 0..TRIES {
            fake.fail_with("GET", "/pages/1", 429, false, now());
        }
        assert!(client.page("1").await.is_err());
        assert_eq!(fake.count("GET") - before, TRIES as usize);
    }

    #[tokio::test]
    async fn a_download_is_not_redirected_to_plain_http() {
        let fake = Fake::start().await;
        fake.attach("1", "a.png", b"abc");
        let (client, _auth) = client(&fake);
        let file = client.files("1").await.unwrap().remove(0);
        assert_eq!(client.download("1", &file).await.unwrap(), b"abc");

        let before = fake.count("GET");
        let target = vec![("location", "http://other.example/a.png".to_string())];
        fake.fail_with("GET", "/download", 302, false, target);
        assert!(client.download("1", &file).await.is_err());
        assert_eq!(fake.count("GET") - before, 1);

        let large = RemoteFile {
            size: MAX_ATTACHMENT_BYTES + 1,
            ..file
        };
        let err = client.download("1", &large).await.unwrap_err();
        assert!(matches!(err, EngineError::AttachmentTooLarge(_)));
    }

    #[test]
    fn the_reason_of_confluence_is_shown() {
        let reason = |body: &str| reason_of(body.as_bytes(), StatusCode::BAD_REQUEST);
        assert_eq!(
            reason(r#"{"errors":[{"title":"A page exists","detail":"Same title"}]}"#),
            "A page exists. Same title"
        );
        assert_eq!(reason(r#"{"message":"No"}"#), "No");
        assert_eq!(reason("<html>"), "status 400");
        let long = format!(r#"{{"message":"{}"}}"#, "é".repeat(500));
        assert_eq!(reason(&long).chars().count(), 300);
    }
}
