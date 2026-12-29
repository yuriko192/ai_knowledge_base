//! The password, the Ollama address and the Confluence profiles, all kept in the root `config.yaml`.

use std::net::IpAddr;

use reqwest::Url;
use serde::Serialize;
use zeroize::Zeroizing;

use super::{KnowledgeEngine, with_db};
use crate::{
    auth::{
        session::{CookieHash, NewSession, parse_public_key},
        vault::{self, VaultKey},
    },
    config::{
        ConfluenceProfileConfig, RootBlock, RootConfig, load_project_config, load_root_config,
        write_root_block,
    },
    confluence::store,
    document::{
        changes::{self, Change, Extra},
        parse_frontmatter, set_frontmatter_field, sync_document,
    },
    error::{EngineError, Result},
    history::CommitInfo,
    path::RelPath,
};

const MAX_PROFILE_NAME: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Credentials {
    Saved,
    Missing,
    Unreadable,
}

#[derive(Debug, Serialize)]
pub struct ProfileView {
    pub name: String,
    pub base_url: String,
    pub email: Option<String>,
    pub credentials: Credentials,
    /// Written by hand without `https://`.
    pub insecure: bool,
}

/// Includes `base_url`, so that changing it cannot send a saved token elsewhere.
fn aad<'a>(name: &'a str, base_url: &'a str, field: &'a str) -> [&'a str; 4] {
    // The former name of the app. Saved credentials cannot be decrypted with another value.
    ["ai_knowledge:v1:confluence", name, base_url, field]
}

fn decrypt(key: &VaultKey, aad: &[&str], value: &str) -> Option<Zeroizing<String>> {
    let plain = key.decrypt(aad, value).ok()?;
    String::from_utf8(plain.to_vec()).ok().map(Zeroizing::new)
}

/// The email and the token of a profile.
pub(super) fn credentials(
    key: &VaultKey,
    name: &str,
    profile: &ConfluenceProfileConfig,
) -> Option<(Zeroizing<String>, Zeroizing<String>)> {
    let read = |value: &Option<String>, field: &str| {
        decrypt(key, &aad(name, &profile.base_url, field), value.as_deref()?)
    };
    Some((
        read(&profile.email_enc, "email")?,
        read(&profile.api_token_enc, "api_token")?,
    ))
}

fn view(key: &VaultKey, name: &str, profile: &ConfluenceProfileConfig) -> ProfileView {
    let read = |value: &Option<String>, field: &str| {
        value
            .as_deref()
            .map(|value| decrypt(key, &aad(name, &profile.base_url, field), value))
    };
    let email = read(&profile.email_enc, "email");
    let token = read(&profile.api_token_enc, "api_token");
    let credentials = match (&email, &token) {
        (Some(Some(_)), Some(Some(_))) => Credentials::Saved,
        (Some(None), _) | (_, Some(None)) => Credentials::Unreadable,
        _ => Credentials::Missing,
    };
    ProfileView {
        name: name.to_string(),
        base_url: profile.base_url.clone(),
        email: email.flatten().map(|email| email.to_string()),
        credentials,
        insecure: !profile.base_url.starts_with("https://"),
    }
}

impl KnowledgeEngine {
    /// Takes over the root settings, and locks the vault if the password settings differ.
    pub(super) async fn take_root_config(&self, config: RootConfig) {
        let changed = self.auth.replace_config(config.auth.clone());
        let embeddings_changed = {
            let mut current = self.root_config.write().await;
            let differs = current.embeddings != config.embeddings;
            *current = config;
            differs
        };
        self.search.wake();
        if embeddings_changed {
            self.search.recheck();
            self.live.bump();
        }
        if changed {
            tracing::warn!("the password settings changed, so all sessions ended");
            self.warn_if_no_password();
        }
    }

    pub fn set_address(&self, address: String) {
        let _ = self.address.set(address);
    }

    pub fn warn_if_no_password(&self) {
        if !self.auth.has_password() {
            let address = self.address.get().map_or("<address>", String::as_str);
            tracing::warn!(
                "No password is set. Open http://{address}/setup and choose one. Until then, \
                 anyone who can reach this server can do it."
            );
        }
    }

    /// Reads the file and not the settings in memory, which can be behind it.
    async fn root_config_on_disk(&self) -> Result<RootConfig> {
        let config = load_root_config(self.data_dir())?;
        self.take_root_config(config.clone()).await;
        Ok(config)
    }

    /// Chooses the first password. Of two calls at the same time, the first one wins.
    pub async fn setup_password(
        &self,
        password: Zeroizing<String>,
        public_key: &str,
    ) -> Result<NewSession> {
        let public_key = parse_public_key(public_key)?;
        let exists = || EngineError::AlreadyExists("A password is set".to_string());
        if self.auth.has_password() {
            return Err(exists());
        }
        vault::check_new_password(&password)?;
        let (auth, key) = self
            .auth
            .hash(move || {
                let key = VaultKey::generate()?;
                Ok((vault::wrap(&password, &key)?, key))
            })
            .await?;

        let _recovery_guard = self.recovery_lock.lock().await;
        if self.root_config_on_disk().await?.auth.is_some() {
            return Err(exists());
        }
        let config = write_root_block(self.data_dir(), RootBlock::Auth(&auth))?;
        let session = self.auth.start(auth, key, public_key)?;
        *self.root_config.write().await = config;
        Ok(session)
    }

    pub async fn change_password(
        &self,
        ip: IpAddr,
        cookie: &CookieHash,
        current: Zeroizing<String>,
        new: Zeroizing<String>,
    ) -> Result<()> {
        vault::check_new_password(&new)?;
        let snapshot = self.auth.snapshot()?;
        let old = snapshot.config.clone();
        let auth = self
            .auth
            .guess(ip, move || {
                let key = vault::unwrap(&current, &old)?;
                vault::wrap(&new, &key)
            })
            .await?;

        let _recovery_guard = self.recovery_lock.lock().await;
        self.root_config_on_disk().await?;
        if !self.auth.is_current(&snapshot) {
            return Err(EngineError::LoginRequired);
        }
        let config = write_root_block(self.data_dir(), RootBlock::Auth(&auth))?;
        self.auth.change(auth, cookie);
        *self.root_config.write().await = config;
        Ok(())
    }

    pub async fn save_ollama_url(&self, base_url: &str) -> Result<()> {
        let base_url = base_url.trim().trim_end_matches('/');
        let usable = Url::parse(base_url).is_ok_and(|url| {
            url.scheme() == "http"
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        });
        if !usable || !base_url.starts_with("http://") {
            return Err(EngineError::InvalidConfig(
                "The Ollama address must look like http://host:port".to_string(),
            ));
        }

        let _recovery_guard = self.recovery_lock.lock().await;
        let mut embeddings = self.root_config_on_disk().await?.embeddings;
        embeddings.base_url = base_url.to_string();
        let config = write_root_block(self.data_dir(), RootBlock::Embeddings(&embeddings))?;
        self.take_root_config(config).await;
        Ok(())
    }

    pub async fn confluence_profiles(&self) -> Result<Vec<ProfileView>> {
        let key = self.auth.vault_key()?;
        let config = self.root_config.read().await;
        Ok(config
            .confluence
            .profiles
            .iter()
            .map(|(name, profile)| view(&key, name, profile))
            .collect())
    }

    /// An empty `api_token` keeps the saved one.
    pub async fn save_confluence_profile(
        &self,
        name: &str,
        base_url: &str,
        email: &str,
        api_token: Zeroizing<String>,
    ) -> Result<()> {
        self.store_profile(None, name, base_url, email, api_token)
            .await
    }

    /// Saves the profile `previous` as `name`, and moves everything that refers to it.
    pub async fn rename_confluence_profile(
        &self,
        previous: &str,
        name: &str,
        base_url: &str,
        email: &str,
        api_token: Zeroizing<String>,
    ) -> Result<()> {
        self.store_profile(Some(previous), name, base_url, email, api_token)
            .await
    }

    async fn store_profile(
        &self,
        previous: Option<&str>,
        name: &str,
        base_url: &str,
        email: &str,
        api_token: Zeroizing<String>,
    ) -> Result<()> {
        let invalid = |reason: &str| EngineError::InvalidConfig(reason.to_string());
        let name = name.trim();
        if name.is_empty()
            || name.len() > MAX_PROFILE_NAME
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_ ".contains(c))
        {
            return Err(invalid(
                "A profile name has 1 to 64 letters, digits, spaces, '-' or '_'",
            ));
        }
        let base_url = base_url.trim();
        if !base_url.starts_with("https://") || base_url.len() == "https://".len() {
            return Err(invalid("The base URL must start with https://"));
        }
        let email = email.trim();
        if email.is_empty() {
            return Err(invalid("The email is required"));
        }

        let _recovery_guard = self.recovery_lock.lock().await;
        let mut confluence = self.root_config_on_disk().await?.confluence;
        let key = self.auth.vault_key()?;
        let previous = previous.filter(|previous| *previous != name);
        if let Some(previous) = previous {
            if !confluence.profiles.contains_key(previous) {
                return Err(invalid(&format!("There is no profile '{previous}'")));
            }
            if confluence.profiles.contains_key(name) {
                return Err(invalid(&format!("There is already a profile '{name}'")));
            }
            // A project that cannot be read would keep the old name.
            for slug in self.project_slugs().await {
                let handle = self.get_project_handle(&slug).await?;
                with_db(&handle, |conn| store::pages(conn)).await?;
            }
        }
        let saved_as = previous.unwrap_or(name);
        let api_token_enc = if api_token.is_empty() {
            let (old, token) = confluence
                .profiles
                .get(saved_as)
                .filter(|old| old.base_url == base_url)
                .and_then(|old| old.api_token_enc.clone())
                .and_then(|old| {
                    let token = decrypt(&key, &aad(saved_as, base_url, "api_token"), &old)?;
                    Some((old, token))
                })
                .ok_or_else(|| invalid("Enter the API token"))?;
            match previous {
                Some(_) => key.encrypt(&aad(name, base_url, "api_token"), token.as_bytes())?,
                None => old,
            }
        } else {
            key.encrypt(&aad(name, base_url, "api_token"), api_token.as_bytes())?
        };
        confluence.profiles.insert(
            name.to_string(),
            ConfluenceProfileConfig {
                base_url: base_url.to_string(),
                email_enc: Some(key.encrypt(&aad(name, base_url, "email"), email.as_bytes())?),
                api_token_enc: Some(api_token_enc),
            },
        );
        let config = write_root_block(self.data_dir(), RootBlock::Confluence(&confluence))?;
        *self.root_config.write().await = config;
        self.confluence.forget(name);

        // Both names exist until here, so that no project ever refers to a missing profile.
        if let Some(previous) = previous {
            for slug in self.project_slugs().await {
                self.rename_profile_in(&slug, previous, name).await?;
            }
            confluence.profiles.remove(previous);
            let config = write_root_block(self.data_dir(), RootBlock::Confluence(&confluence))?;
            *self.root_config.write().await = config;
            self.confluence.forget(previous);
        }
        Ok(())
    }

    async fn rename_profile_in(&self, slug: &str, previous: &str, name: &str) -> Result<()> {
        let (handle, _write_guard) = self.lock_project(slug).await?;
        with_db(&handle, |conn| {
            let mut updates = Vec::new();
            for row in store::pages(conn)? {
                // A draft blocks the change. The page of a document decides its profile anyway.
                if row.profile != previous || changes::draft_blocks(conn, &row.document_id, None)? {
                    continue;
                }
                let (record, content) =
                    match sync_document(&handle.root_dir, conn, &row.document_id) {
                        Err(EngineError::DocumentNotFound(_)) => continue,
                        found => found?,
                    };
                let rel = RelPath::parse(&record.rel_path)?;
                let own = parse_frontmatter(&content, &rel).confluence_profile;
                if own.as_deref() == Some(previous) {
                    updates.push(Change::Update {
                        document_id: row.document_id,
                        content: set_frontmatter_field(&content, "confluence_profile", name),
                    });
                }
            }
            if !updates.is_empty() {
                let summary = format!("Rename the Confluence profile to '{name}'");
                changes::apply(
                    &handle.root_dir,
                    &handle.config,
                    conn,
                    updates,
                    &CommitInfo::user(summary),
                    Extra::default(),
                )?;
            }
            store::rename_profile(conn, previous, name)
        })
        .await?;
        let mut config = load_project_config(&handle.root_dir)?;
        if config.default_confluence_profile.as_deref() == Some(previous) {
            config.default_confluence_profile = Some(name.to_string());
            self.apply_project_config(&handle, &config).await?;
        }
        self.changed(slug).await;
        Ok(())
    }

    pub async fn delete_confluence_profile(&self, name: &str) -> Result<()> {
        let _recovery_guard = self.recovery_lock.lock().await;
        let mut confluence = self.root_config_on_disk().await?.confluence;
        if confluence.profiles.remove(name).is_none() {
            return Err(EngineError::InvalidConfig(format!(
                "There is no profile '{name}'"
            )));
        }
        let users: Vec<String> = self
            .project_slugs()
            .await
            .into_iter()
            .filter(|slug| {
                load_project_config(&self.data_dir().join(slug))
                    .is_ok_and(|p| p.default_confluence_profile.as_deref() == Some(name))
            })
            .collect();
        if !users.is_empty() {
            return Err(EngineError::ProfileInUse(users));
        }
        let config = write_root_block(self.data_dir(), RootBlock::Confluence(&confluence))?;
        *self.root_config.write().await = config;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, net::Ipv4Addr};

    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use ed25519_dalek::SigningKey;

    use super::*;
    use crate::{auth::session::cookie_hash, engine::tests::Fixture};

    const IP: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    const PASSWORD: &str = "correct horse battery";
    const NEW_PASSWORD: &str = "another long password";
    const URL: &str = "https://example.atlassian.net/wiki";
    const EMAIL: &str = "me@example.com";
    const TOKEN: &str = "token-1234";

    fn secret(text: &str) -> Zeroizing<String> {
        text.to_string().into()
    }

    async fn setup(engine: &KnowledgeEngine) -> Result<CookieHash> {
        let key = SigningKey::from_bytes(&[7; 32]).verifying_key();
        let key = STANDARD.encode(key.to_bytes());
        let session = engine.setup_password(secret(PASSWORD), &key).await?;
        Ok(cookie_hash(&session.cookie))
    }

    async fn login(engine: &KnowledgeEngine, password: &str) -> Result<CookieHash> {
        let key = SigningKey::from_bytes(&[7; 32]).verifying_key();
        let session = engine.auth().login(IP, secret(password), key, None).await?;
        Ok(cookie_hash(&session.cookie))
    }

    impl Fixture {
        fn edit_config(&self, edit: impl FnOnce(String) -> String) {
            let text = edit(self.read("config.yaml"));
            fs::write(self.path("config.yaml"), text).unwrap();
        }

        async fn save_profile(&self, name: &str, base_url: &str, token: &str) -> Result<()> {
            self.engine
                .save_confluence_profile(name, base_url, EMAIL, secret(token))
                .await
        }

        async fn profile(&self, name: &str) -> ProfileView {
            let profiles = self.engine.confluence_profiles().await.unwrap();
            profiles.into_iter().find(|p| p.name == name).unwrap()
        }
    }

    #[tokio::test]
    async fn the_first_password_is_chosen_once_and_works_after_a_restart() {
        let f = Fixture::new().await;
        f.edit_config(|text| format!("# mine\n{text}ui:\n  theme: dark\n"));
        let before = f.read("config.yaml");
        assert!(!f.engine.auth().has_password());

        let (first, second) = tokio::join!(setup(&f.engine), setup(&f.engine));
        assert!(first.is_ok() != second.is_ok());
        let lost = first.and(second).unwrap_err();
        assert!(matches!(lost, EngineError::AlreadyExists(_)), "{lost}");
        let text = f.read("config.yaml");
        assert!(text.starts_with(&before), "{text}");
        assert!(!text.contains(PASSWORD));

        let (restarted, _) = KnowledgeEngine::open(f.dir.path().to_path_buf()).unwrap();
        assert!(restarted.auth().has_password());
        assert!(restarted.auth().vault_key().is_err());
        login(&restarted, PASSWORD).await.unwrap();
        assert!(restarted.auth().vault_key().is_ok());
    }

    #[tokio::test]
    async fn an_invalid_config_or_password_sets_nothing() {
        let f = Fixture::new().await;
        let key = STANDARD.encode(SigningKey::from_bytes(&[7; 32]).verifying_key().to_bytes());
        for (password, key) in [("short", key.as_str()), (PASSWORD, "no key")] {
            let result = f.engine.setup_password(secret(password), key).await;
            assert!(matches!(result, Err(EngineError::InvalidConfig(_))));
        }
        f.edit_config(|_| "server: [unclosed\n".to_string());
        assert!(setup(&f.engine).await.is_err());
        assert_eq!(f.read("config.yaml"), "server: [unclosed\n");
        assert!(!f.engine.auth().has_password());
    }

    #[tokio::test]
    async fn a_new_password_keeps_this_session_and_the_credentials() {
        let f = Fixture::new().await;
        let this = setup(&f.engine).await.unwrap();
        let other = login(&f.engine, PASSWORD).await.unwrap();
        f.save_profile("work", URL, TOKEN).await.unwrap();

        let change = async |current: &str, new: &str| {
            f.engine
                .change_password(IP, &this, secret(current), secret(new))
                .await
        };
        let before = f.read("config.yaml");
        assert!(matches!(
            change("a wrong password", NEW_PASSWORD).await,
            Err(EngineError::WrongPassword)
        ));
        assert!(change(PASSWORD, "short").await.is_err());
        assert_eq!(f.read("config.yaml"), before);
        assert!(f.engine.auth().has_session(&other));

        change(PASSWORD, NEW_PASSWORD).await.unwrap();
        assert!(f.engine.auth().has_session(&this));
        assert!(!f.engine.auth().has_session(&other));
        // The watcher reads the same settings and must not end the session.
        f.engine.reload_root_config().await.unwrap();
        assert!(f.engine.auth().has_session(&this));

        assert!(matches!(
            login(&f.engine, PASSWORD).await,
            Err(EngineError::WrongPassword)
        ));
        login(&f.engine, NEW_PASSWORD).await.unwrap();
        assert_eq!(f.profile("work").await.credentials, Credentials::Saved);
    }

    #[tokio::test]
    async fn password_settings_changed_from_outside_end_all_sessions() {
        let f = Fixture::new().await;
        let empty = f.read("config.yaml");
        let cookie = setup(&f.engine).await.unwrap();
        let auth = f.engine.auth();

        f.edit_config(|text| format!("# a comment\n{text}"));
        f.engine.reload_root_config().await.unwrap();
        assert!(auth.has_session(&cookie));

        let valid = f.read("config.yaml");
        f.edit_config(|_| "auth: [unclosed\n".to_string());
        assert!(f.engine.reload_root_config().await.is_err());
        assert!(auth.has_session(&cookie) && auth.has_password());

        // An invalid value is never the same as no password.
        f.edit_config(|_| valid.replace("argon2id", "scrypt"));
        f.engine.reload_root_config().await.unwrap();
        assert!(!auth.has_session(&cookie) && auth.has_password());
        assert!(matches!(
            login(&f.engine, PASSWORD).await,
            Err(EngineError::InvalidConfig(_))
        ));
        assert!(matches!(
            setup(&f.engine).await,
            Err(EngineError::AlreadyExists(_))
        ));

        f.edit_config(|_| valid);
        f.engine.refresh_all().await.unwrap();
        let cookie = login(&f.engine, PASSWORD).await.unwrap();
        f.edit_config(|_| empty);
        f.engine.refresh_all().await.unwrap();
        assert!(!auth.has_session(&cookie) && !auth.has_password());
        setup(&f.engine).await.unwrap();
    }

    #[tokio::test]
    async fn an_empty_token_keeps_the_saved_one_for_the_same_address() {
        let f = Fixture::new().await;
        setup(&f.engine).await.unwrap();
        assert!(f.save_profile("work", URL, "").await.is_err());
        f.save_profile("work", URL, TOKEN).await.unwrap();
        f.save_profile("work", URL, "").await.unwrap();

        let profile = f.profile("work").await;
        assert_eq!(profile.credentials, Credentials::Saved);
        assert_eq!(profile.email.as_deref(), Some(EMAIL));
        let saved = f.engine.root_config().await.confluence.profiles["work"].clone();
        let key = f.engine.auth().vault_key().unwrap();
        let place = aad("work", URL, "api_token");
        let token = decrypt(&key, &place, saved.api_token_enc.as_deref().unwrap());
        assert_eq!(token.unwrap().as_str(), TOKEN);

        assert!(
            f.save_profile("work", "https://other.example", "")
                .await
                .is_err()
        );
        assert_eq!(f.profile("work").await.base_url, URL);
        let text = f.read("config.yaml");
        assert!(!text.contains(EMAIL) && !text.contains(TOKEN), "{text}");
    }

    #[tokio::test]
    async fn a_profile_needs_a_plain_name_https_and_an_email() {
        let f = Fixture::new().await;
        setup(&f.engine).await.unwrap();
        let long = "a".repeat(65);
        for name in ["", "  ", "a/b", "ü", "a\nb", &long] {
            assert!(f.save_profile(name, URL, TOKEN).await.is_err(), "{name:?}");
        }
        for url in ["", "https://", "http://example.com"] {
            assert!(f.save_profile("work", url, TOKEN).await.is_err(), "{url:?}");
        }
        let no_email = f
            .engine
            .save_confluence_profile("work", URL, " ", secret(TOKEN));
        assert!(no_email.await.is_err());
        assert!(f.engine.confluence_profiles().await.unwrap().is_empty());
        f.save_profile(&"a".repeat(64), URL, TOKEN).await.unwrap();
    }

    #[tokio::test]
    async fn credentials_moved_to_another_place_are_unreadable() {
        let f = Fixture::new().await;
        setup(&f.engine).await.unwrap();
        f.save_profile("work", URL, TOKEN).await.unwrap();
        f.save_profile("other", URL, "token-5678").await.unwrap();
        let profiles = f.engine.root_config().await.confluence.profiles;
        let token = |name: &str| profiles[name].api_token_enc.clone().unwrap();

        let saved = f.read("config.yaml");
        f.edit_config(|text| text.replace(&token("other"), &token("work")));
        f.engine.reload_root_config().await.unwrap();
        assert_eq!(f.profile("work").await.credentials, Credentials::Saved);
        let other = f.profile("other").await.credentials;
        assert_eq!(other, Credentials::Unreadable);

        f.edit_config(|_| saved.replace(URL, "http://evil.example"));
        f.engine.reload_root_config().await.unwrap();
        let moved = f.profile("work").await;
        assert_eq!(moved.credentials, Credentials::Unreadable);
        assert!(moved.insecure && moved.email.is_none());

        let by_hand = "confluence:\n  profiles:\n    bare:\n      base_url: https://bare.example\n";
        f.edit_config(|text| {
            let start = text.find("confluence:").unwrap();
            let auth = text.find("auth:").unwrap();
            assert!(start < auth, "{text}");
            format!("{}{by_hand}{}", &text[..start], &text[auth..])
        });
        f.engine.reload_root_config().await.unwrap();
        assert_eq!(f.profile("bare").await.credentials, Credentials::Missing);
    }

    #[tokio::test]
    async fn a_profile_in_use_is_not_deleted() {
        let f = Fixture::new().await;
        setup(&f.engine).await.unwrap();
        f.save_profile("work", URL, TOKEN).await.unwrap();
        let mut config = load_project_config(&f.path("proj")).unwrap();
        config.default_confluence_profile = Some("work".to_string());
        f.engine
            .update_project_config("proj", config.clone())
            .await
            .unwrap();
        match f.engine.delete_confluence_profile("work").await {
            Err(EngineError::ProfileInUse(projects)) => assert_eq!(projects, ["proj"]),
            other => panic!("{other:?}"),
        }
        assert_eq!(f.profile("work").await.credentials, Credentials::Saved);

        config.default_confluence_profile = None;
        f.engine
            .update_project_config("proj", config)
            .await
            .unwrap();
        f.engine.delete_confluence_profile("work").await.unwrap();
        assert!(f.engine.confluence_profiles().await.unwrap().is_empty());
        assert!(f.engine.delete_confluence_profile("work").await.is_err());
    }

    #[tokio::test]
    async fn a_locked_vault_neither_shows_nor_changes_profiles() {
        let f = Fixture::new().await;
        setup(&f.engine).await.unwrap();
        f.save_profile("work", URL, TOKEN).await.unwrap();
        f.engine.auth().lock();
        assert!(matches!(
            f.engine.confluence_profiles().await,
            Err(EngineError::VaultLocked)
        ));
        assert!(matches!(
            f.save_profile("work", URL, TOKEN).await,
            Err(EngineError::VaultLocked)
        ));
        // Documents need no vault.
        f.create("a.md", "x").await;
    }
}
