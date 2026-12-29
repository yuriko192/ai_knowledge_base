//! The titles of issues and pages on cards. They are never written into a document.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{OptionalExtension, params};

use crate::{
    auth::vault::VaultKey,
    confluence::{
        client::{CardTitle, ConfluenceClient},
        store::CARD_COLUMNS,
        url,
    },
    db::utc_now_rfc3339,
    document::{parse_frontmatter, split_frontmatter},
    engine::{KnowledgeEngine, with_db},
    error::{EngineError, Result},
    markdown::cfm::{self, CfmEvent},
    path::RelPath,
};

const MAX_AGE_SECONDS: i64 = 3600;
/// A page with more cards gets the others at the next look.
const MAX_CARDS: usize = 100;

fn aad<'a>(project_id: &'a str, url: &'a str) -> [&'a str; 3] {
    ["cowrite:v1:confluence_card", project_id, url]
}

/// The addresses of the cards and issues in a text that are on `site`.
fn targets(content: &str, site: &str) -> BTreeSet<String> {
    cfm::parse(split_frontmatter(content).1)
        .events
        .into_iter()
        .filter_map(|(event, _)| match event {
            CfmEvent::Jira { key } => Some(format!("{site}/browse/{key}")),
            CfmEvent::Card { url, .. } => Some(url),
            _ => None,
        })
        .filter(|url| {
            url.strip_prefix(site)
                .is_some_and(|rest| rest.starts_with('/'))
        })
        .collect()
}

async fn load(client: &ConfluenceClient, address: &str) -> Result<CardTitle> {
    let path = address.strip_prefix(client.site()).unwrap_or_default();
    if let Some(rest) = path.strip_prefix("/browse/") {
        let key = rest.split(['?', '#', '/']).next().unwrap_or_default();
        let is_key = !key.is_empty()
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
        return if is_key {
            client.issue_title(key).await
        } else {
            Err(EngineError::ConfluenceNotFound)
        };
    }
    client
        .page_title(&url::parse_page_url(address)?.page_id)
        .await
}

fn open(key: &VaultKey, project_id: &str, url: &str, sealed: &[u8]) -> Option<CardTitle> {
    let json = key.decrypt_bytes(&aad(project_id, url), sealed)?;
    serde_json::from_slice::<Option<CardTitle>>(&json).ok()?
}

impl KnowledgeEngine {
    /// The profile of a document, or else the one of its project.
    async fn profile_of(&self, slug: &str, rel_path: &str, content: &str) -> Option<String> {
        let own = parse_frontmatter(content, &RelPath::parse(rel_path).ok()?).confluence_profile;
        let config = self.root_config.read().await;
        if let Some(own) = own.filter(|name| config.confluence.profiles.contains_key(name)) {
            return Some(own);
        }
        drop(config);
        let handle = self.get_project_handle(slug).await.ok()?;
        handle.config.default_confluence_profile.clone()
    }

    async fn site_of(&self, slug: &str, rel_path: &str, content: &str) -> Option<String> {
        let profile = self.profile_of(slug, rel_path, content).await?;
        let config = self.root_config.read().await;
        url::site(&config.confluence.profiles.get(&profile)?.base_url)
    }

    /// Where the Jira issues of a document are. Unlike a request, a link may use `http`.
    pub async fn jira_site(&self, slug: &str, rel_path: &str, content: &str) -> Option<String> {
        let profile = self.profile_of(slug, rel_path, content).await?;
        let config = self.root_config.read().await;
        let url = &config.confluence.profiles.get(&profile)?.base_url;
        let url = url.trim().trim_end_matches('/');
        let url = url.strip_suffix("/wiki").unwrap_or(url);
        (url.starts_with("http://") || url.starts_with("https://")).then(|| url.to_string())
    }

    /// Whether a text has cards whose titles can be loaded.
    pub async fn has_cards(&self, slug: &str, rel_path: &str, content: &str) -> bool {
        match self.site_of(slug, rel_path, content).await {
            Some(site) => !targets(content, &site).is_empty(),
            None => false,
        }
    }

    /// The titles that are known, by address.
    pub async fn card_titles(&self, slug: &str) -> BTreeMap<String, CardTitle> {
        let (Ok(key), Ok(project_id)) = (self.auth.vault_key(), self.owner_project(slug).await)
        else {
            return BTreeMap::new();
        };
        let Ok(handle) = self.get_project_handle(slug).await else {
            return BTreeMap::new();
        };
        with_db(&handle, |conn| {
            let rows: Vec<(String, Vec<u8>)> = conn
                .prepare("SELECT url, payload_enc FROM confluence_cards")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows
                .into_iter()
                .filter_map(|(url, sealed)| {
                    let title = open(&key, &project_id, &url, &sealed)?;
                    Some((url, title))
                })
                .collect())
        })
        .await
        .unwrap_or_default()
    }

    /// Loads the titles of a text that are missing or old. Returns whether one is different now.
    pub async fn refresh_cards(&self, slug: &str, rel_path: &str, content: &str) -> Result<bool> {
        let Some(profile) = self.profile_of(slug, rel_path, content).await else {
            return Ok(false);
        };
        let Some(site) = self.site_of(slug, rel_path, content).await else {
            return Ok(false);
        };
        let wanted = targets(content, &site);
        if wanted.is_empty() {
            return Ok(false);
        }
        let key = self.auth.vault_key()?;
        let project_id = self.owner_project(slug).await?;
        let handle = self.get_project_handle(slug).await?;
        let due = with_db(&handle, |conn| {
            let mut due = Vec::new();
            for url in wanted {
                let known: Option<(Vec<u8>, bool)> = conn
                    .query_row(
                        "SELECT payload_enc, unixepoch(fetched_at) > unixepoch() - ?2
                         FROM confluence_cards WHERE url = ?1",
                        params![url, MAX_AGE_SECONDS],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                match known {
                    Some((_, true)) => {}
                    Some((sealed, false)) => {
                        due.push((url.clone(), open(&key, &project_id, &url, &sealed)));
                    }
                    None => due.push((url, None)),
                }
            }
            due.truncate(MAX_CARDS);
            Ok(due)
        })
        .await?;
        if due.is_empty() {
            return Ok(false);
        }
        let client = self.confluence_client(&profile).await?;
        let mut loads = tokio::task::JoinSet::new();
        for (url, old) in due {
            let client = client.clone();
            loads.spawn(async move {
                let title = load(&client, &url).await;
                (url, old, title)
            });
        }
        let mut changed = false;
        while let Some(done) = loads.join_next().await {
            let (url, old, title) = done.map_err(std::io::Error::other)?;
            let title = match self.noted(title) {
                Ok(title) => Some(title),
                // Remembered too, so that it is not asked for at every look.
                Err(
                    EngineError::ConfluenceNotFound
                    | EngineError::ConfluenceRejected(_)
                    | EngineError::InvalidConfig(_),
                ) => None,
                Err(err) => return Err(err),
            };
            changed |= title != old;
            let json = serde_json::to_vec(&title).map_err(std::io::Error::other)?;
            let sealed = key.encrypt_bytes(&aad(&project_id, &url), &json)?;
            with_db(&handle, |conn| {
                conn.execute(
                    &format!(
                        "INSERT INTO confluence_cards ({CARD_COLUMNS})
                         VALUES (?1, ?2, ?3, ?3, ?3)
                         ON CONFLICT(url) DO UPDATE SET payload_enc = excluded.payload_enc,
                             fetched_at = excluded.fetched_at, updated_at = excluded.updated_at"
                    ),
                    params![url, sealed, utc_now_rfc3339()],
                )?;
                Ok(())
            })
            .await?;
        }
        Ok(changed)
    }
}
