//! Tokens with which the user lets one agent read a changed page and resolve the drift.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::merge::{Both, text_of};
use crate::{
    auth::vault::{VaultKey, random},
    confluence::store::{Owner, TOKEN_COLUMNS},
    db::utc_now_rfc3339,
    engine::{KnowledgeEngine, with_db},
    error::{EngineError, Result},
    history::blobs,
};

const LIFETIME_MINUTES: i64 = 30;
const KEY_CONTEXT: &str = "cowrite 2026-12-29 merge token";

/// Shown once.
#[derive(Debug, Clone, Serialize)]
pub struct MergeToken {
    pub token: String,
    pub expires_at: String,
    pub remote_version: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MergeTokenState {
    /// `active`, `expired`, `used` or `revoked`.
    pub status: String,
    pub expires_at: String,
    /// The name that the agent gave. It is not verified.
    pub agent: Option<String>,
}

/// The three texts of a merge, for the agent that has the token.
#[derive(Debug, Clone)]
pub struct AgentDrift {
    pub merge_handle: String,
    pub base_version: i64,
    pub remote_version: i64,
    pub changed_at: String,
    pub expires_at: String,
    pub document_hash: String,
    pub base: String,
    pub remote: String,
    pub local: String,
}

#[derive(Serialize, Deserialize)]
struct Payload {
    /// Of the page that the token is for.
    xhtml_hash: String,
    handle_mac: Option<String>,
    agent: Option<String>,
}

struct TokenRow {
    mac: String,
    version: i64,
    payload: Vec<u8>,
    status: String,
    expires_at: String,
}

fn mac(key: &VaultKey, kind: &str, secret: &str) -> blake3::Hash {
    let key = key.derive_key(KEY_CONTEXT);
    blake3::keyed_hash(&key, format!("{kind}\n{secret}").as_bytes())
}

fn aad<'a>(owner: &'a Owner, version: &'a str, expires_at: &'a str) -> [&'a str; 5] {
    [
        "cowrite:v1:merge_token",
        owner.project_id,
        owner.document_id,
        version,
        expires_at,
    ]
}

fn seal(
    key: &VaultKey,
    owner: &Owner,
    version: i64,
    expires_at: &str,
    payload: &Payload,
) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(payload).map_err(std::io::Error::other)?;
    key.encrypt_bytes(&aad(owner, &version.to_string(), expires_at), &json)
}

fn open(key: &VaultKey, owner: &Owner, row: &TokenRow) -> Option<Payload> {
    let version = row.version.to_string();
    let json = key.decrypt_bytes(&aad(owner, &version, &row.expires_at), &row.payload)?;
    serde_json::from_slice(&json).ok()
}

fn is_expired(conn: &Connection, expires_at: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT ifnull(unixepoch(?1) <= unixepoch(), 1)",
        [expires_at],
        |row| row.get(0),
    )?)
}

/// `selector` compares a column with the first parameter.
fn find(conn: &Connection, selector: &str, value: &str) -> Result<Option<TokenRow>> {
    let sql = format!(
        "SELECT token_mac, target_remote_version, payload_enc, status, expires_at
         FROM merge_tokens WHERE {selector} ORDER BY created_at DESC, rowid DESC LIMIT 1"
    );
    Ok(conn
        .query_row(&sql, [value], |row| {
            Ok(TokenRow {
                mac: row.get(0)?,
                version: row.get(1)?,
                payload: row.get(2)?,
                status: row.get(3)?,
                expires_at: row.get(4)?,
            })
        })
        .optional()?)
}

pub(super) fn revoke(conn: &Connection, document_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE merge_tokens SET status = 'revoked', updated_at = ?2
         WHERE document_id = ?1 AND status = 'active'",
        params![document_id, utc_now_rfc3339()],
    )?;
    Ok(())
}

pub(super) fn mark_used(conn: &Connection, mac: &str) -> Result<()> {
    let changed = conn.execute(
        "UPDATE merge_tokens SET status = 'used', updated_at = ?2
         WHERE token_mac = ?1 AND status = 'active'",
        params![mac, utc_now_rfc3339()],
    )?;
    if changed == 1 {
        Ok(())
    } else {
        Err(EngineError::MergeTokenInvalid)
    }
}

/// The token of a linked document, if it can be used.
fn valid(
    conn: &Connection,
    key: &VaultKey,
    owner: &Owner,
    token: &str,
) -> Result<(TokenRow, Payload)> {
    let invalid = EngineError::MergeTokenInvalid;
    let mac = mac(key, "token", token).to_hex();
    let Some(row) = find(conn, "token_mac = ?1", mac.as_str())? else {
        return Err(invalid);
    };
    if row.status != "active" || is_expired(conn, &row.expires_at)? {
        return Err(invalid);
    }
    // Fails for a token of another document, because the document is a part of the AAD.
    let payload = open(key, owner, &row).ok_or(invalid)?;
    Ok((row, payload))
}

fn has_handle(key: &VaultKey, payload: &Payload, handle: &str) -> bool {
    let known = payload
        .handle_mac
        .as_deref()
        .and_then(|hex| blake3::Hash::from_hex(hex).ok());
    // `Hash` compares in constant time.
    known.is_some_and(|known| known == mac(key, "handle", handle))
}

/// Whether the token is for the page as it was checked last.
fn check_page(both: &Both, row: &TokenRow, payload: &Payload) -> Result<()> {
    let latest = both.opened.latest.as_ref().ok_or(EngineError::NotDrifted)?;
    if latest.version == row.version
        && blobs::hash_bytes(latest.xhtml.as_bytes()) == payload.xhtml_hash
    {
        Ok(())
    } else {
        Err(EngineError::ConfluenceChanged)
    }
}

impl KnowledgeEngine {
    pub async fn create_merge_token(&self, slug: &str, document: &str) -> Result<MergeToken> {
        let key = self.auth.vault_key()?;
        let project_id = self.owner_project(slug).await?;
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let both = Both::read(&handle.root_dir, conn, &key, &project_id, document)?;
            let latest = both.opened.latest.as_ref().ok_or(EngineError::NotDrifted)?;
            let owner = both.target(&project_id).owner;
            let token = format!("cwm_{}", URL_SAFE_NO_PAD.encode(random::<32>()?));
            let expires_at: String = conn.query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ?1)",
                [format!("+{LIFETIME_MINUTES} minutes")],
                |row| row.get(0),
            )?;
            let payload = Payload {
                xhtml_hash: blobs::hash_bytes(latest.xhtml.as_bytes()),
                handle_mac: None,
                agent: None,
            };
            let sealed = seal(&key, &owner, latest.version, &expires_at, &payload)?;
            let tx = conn.transaction()?;
            revoke(&tx, owner.document_id)?;
            tx.execute(
                &format!(
                    "INSERT INTO merge_tokens ({TOKEN_COLUMNS})
                     VALUES (?1, ?2, ?3, ?4, 'active', ?5, ?6, ?6)"
                ),
                params![
                    mac(&key, "token", &token).to_hex().as_str(),
                    owner.document_id,
                    latest.version,
                    sealed,
                    expires_at,
                    utc_now_rfc3339(),
                ],
            )?;
            tx.commit()?;
            Ok(MergeToken {
                token,
                expires_at,
                remote_version: latest.version,
            })
        })
        .await
    }

    pub async fn revoke_merge_token(&self, slug: &str, document: &str) -> Result<()> {
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let id = crate::document::resolve_document_row(conn, document)?.id;
            revoke(conn, &id)
        })
        .await
    }

    /// The newest token of a document.
    pub async fn merge_token_state(
        &self,
        slug: &str,
        document: &str,
    ) -> Result<Option<MergeTokenState>> {
        let key = self.auth.vault_key()?;
        let project_id = self.owner_project(slug).await?;
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let id = crate::document::resolve_document_row(conn, document)?.id;
            let owner = Owner {
                project_id: &project_id,
                document_id: &id,
            };
            let Some(row) = find(conn, "document_id = ?1", &id)? else {
                return Ok(None);
            };
            let agent = open(&key, &owner, &row).and_then(|payload| payload.agent);
            let status = if row.status == "active" && is_expired(conn, &row.expires_at)? {
                "expired".to_string()
            } else {
                row.status
            };
            Ok(Some(MergeTokenState {
                status,
                expires_at: row.expires_at,
                agent,
            }))
        })
        .await
    }

    /// The first call binds the token to one agent. Later calls need the handle from it.
    pub async fn agent_drift(
        &self,
        slug: &str,
        document: &str,
        token: &str,
        merge_handle: Option<&str>,
        agent: &str,
    ) -> Result<AgentDrift> {
        let key = self.auth.vault_key()?;
        let project_id = self.owner_project(slug).await?;
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let both = Both::read(&handle.root_dir, conn, &key, &project_id, document)?;
            let owner = both.target(&project_id).owner;
            let (row, mut payload) = valid(conn, &key, &owner, token)?;
            check_page(&both, &row, &payload)?;
            let merge_handle = match (&payload.handle_mac, merge_handle) {
                (Some(_), Some(given)) if has_handle(&key, &payload, given) => given.to_string(),
                (None, None) => {
                    let new = format!("cwh_{}", URL_SAFE_NO_PAD.encode(random::<16>()?));
                    payload.handle_mac = Some(mac(&key, "handle", &new).to_hex().to_string());
                    payload.agent = Some(agent.to_string());
                    let sealed = seal(&key, &owner, row.version, &row.expires_at, &payload)?;
                    // Another agent may have been faster.
                    let bound = conn.execute(
                        "UPDATE merge_tokens SET payload_enc = ?2, updated_at = ?3
                         WHERE token_mac = ?1 AND status = 'active' AND payload_enc = ?4",
                        params![row.mac, sealed, utc_now_rfc3339(), row.payload],
                    )?;
                    if bound != 1 {
                        return Err(EngineError::MergeTokenInvalid);
                    }
                    new
                }
                _ => return Err(EngineError::MergeTokenInvalid),
            };
            let latest = both.opened.latest.as_ref().ok_or(EngineError::NotDrifted)?;
            let base = &both.opened.base;
            let base_body = both.localized(conn, &key, &project_id, base)?;
            let remote_body = both.localized(conn, &key, &project_id, latest)?;
            Ok(AgentDrift {
                merge_handle,
                base_version: base.version,
                remote_version: latest.version,
                changed_at: latest.changed_at.clone(),
                expires_at: row.expires_at,
                document_hash: both.record.hash.clone(),
                base: text_of(&base.title, &base_body),
                remote: text_of(&latest.title, &remote_body),
                local: text_of(&both.title, both.body()),
            })
        })
        .await
    }

    /// The version of the page and the row of a token, for the agent that the token is bound to.
    pub(super) async fn token_target(
        &self,
        slug: &str,
        document: &str,
        token: &str,
        merge_handle: &str,
    ) -> Result<(i64, String)> {
        let key = self.auth.vault_key()?;
        let project_id = self.owner_project(slug).await?;
        let handle = self.get_project_handle(slug).await?;
        with_db(&handle, |conn| {
            let both = Both::read(&handle.root_dir, conn, &key, &project_id, document)?;
            let owner = both.target(&project_id).owner;
            let (row, payload) = valid(conn, &key, &owner, token)?;
            if !has_handle(&key, &payload, merge_handle) {
                return Err(EngineError::MergeTokenInvalid);
            }
            check_page(&both, &row, &payload)?;
            Ok((row.version, row.mac))
        })
        .await
    }
}
