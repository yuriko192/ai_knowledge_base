//! The password, the vault it unlocks and the sessions that exist while it is unlocked.

pub mod limiter;
pub mod session;
pub mod vault;

use std::{
    net::IpAddr,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use ed25519_dalek::VerifyingKey;
use tokio::sync::{Semaphore, watch};
use zeroize::Zeroizing;

use crate::{
    auth::{
        limiter::Limiter,
        session::{CookieHash, NewSession, SessionKey, Sessions, SignedRequest},
        vault::VaultKey,
    },
    config::AuthConfig,
    error::{EngineError, Result},
};

struct State {
    config: Option<AuthConfig>,
    /// `None` while the vault is locked. Sessions exist only while it is set.
    key: Option<VaultKey>,
    sessions: Sessions,
    /// Counts the changes that make a running password check outdated.
    epoch: u64,
    /// Counts how often the vault was locked, for work that runs in the background.
    locks: Arc<AtomicU64>,
}

/// Tells work that started with an open vault whether it may go on.
#[derive(Clone)]
pub struct Gate {
    locks: Arc<AtomicU64>,
    at_start: u64,
}

impl Gate {
    pub fn is_open(&self) -> bool {
        self.locks.load(Ordering::SeqCst) == self.at_start
    }
}

impl State {
    fn lock_vault(&mut self) {
        self.locks.fetch_add(1, Ordering::SeqCst);
        self.key = None;
        self.sessions.clear();
        self.epoch += 1;
    }
}

/// The password settings as they were when a change of them started.
pub(crate) struct Snapshot {
    pub config: AuthConfig,
    epoch: u64,
}

pub struct Auth {
    state: Mutex<State>,
    limiter: Limiter,
    /// Argon2id needs much memory, so only one runs at a time.
    hashing: Arc<Semaphore>,
}

impl Auth {
    pub(crate) fn new(config: Option<AuthConfig>) -> Self {
        Self {
            state: Mutex::new(State {
                config,
                key: None,
                sessions: Sessions::default(),
                epoch: 0,
                locks: Arc::default(),
            }),
            limiter: Limiter::default(),
            hashing: Arc::new(Semaphore::new(1)),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn has_password(&self) -> bool {
        self.state().config.is_some()
    }

    pub(crate) fn snapshot(&self) -> Result<Snapshot> {
        let state = self.state();
        Ok(Snapshot {
            config: state.config.clone().ok_or(EngineError::SetupRequired)?,
            epoch: state.epoch,
        })
    }

    /// Runs a slow password function outside the threads that serve requests.
    pub(crate) async fn hash<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = Arc::clone(&self.hashing)
            .acquire_owned()
            .await
            .map_err(std::io::Error::other)?;
        // The permit moves along, so a client that disconnects does not free it too early.
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            work()
        })
        .await
        .map_err(std::io::Error::other)?
    }

    /// Runs `work`, and counts it against the address if the password was wrong.
    pub(crate) async fn guess<T: Send + 'static>(
        &self,
        ip: IpAddr,
        work: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let attempt = self.limiter.begin(ip)?;
        self.hash(move || {
            let result = work();
            match &result {
                Ok(_) => attempt.succeeded(),
                Err(EngineError::WrongPassword) => attempt.failed(),
                Err(_) => {}
            }
            result
        })
        .await
    }

    /// Unlocks the vault and starts a session, which replaces the one in `old_cookie`.
    pub async fn login(
        &self,
        ip: IpAddr,
        password: Zeroizing<String>,
        public_key: VerifyingKey,
        old_cookie: Option<CookieHash>,
    ) -> Result<NewSession> {
        let Snapshot { config, epoch } = self.snapshot()?;
        let key = self
            .guess(ip, move || vault::unwrap(&password, &config))
            .await?;
        let mut state = self.state();
        if state.epoch != epoch {
            return Err(EngineError::LoginRequired);
        }
        state.key = Some(key);
        if let Some(old) = old_cookie {
            state.sessions.end(&old);
        }
        state.sessions.insert(public_key)
    }

    /// The first session, right after the password was chosen.
    pub(crate) fn start(
        &self,
        config: AuthConfig,
        key: VaultKey,
        public_key: VerifyingKey,
    ) -> Result<NewSession> {
        let mut state = self.state();
        state.lock_vault();
        state.config = Some(config);
        state.key = Some(key);
        state.sessions.insert(public_key)
    }

    /// Takes over the settings of a new password, which only the session of `cookie` survives.
    pub(crate) fn change(&self, config: AuthConfig, cookie: &CookieHash) {
        let mut state = self.state();
        state.config = Some(config);
        state.sessions.end_all_but(cookie);
        state.epoch += 1;
    }

    pub(crate) fn is_current(&self, snapshot: &Snapshot) -> bool {
        self.state().epoch == snapshot.epoch
    }

    /// Locks the vault if the settings were changed outside the app. Returns whether they were.
    pub(crate) fn replace_config(&self, config: Option<AuthConfig>) -> bool {
        let mut state = self.state();
        if state.config == config {
            return false;
        }
        state.lock_vault();
        state.config = config;
        true
    }

    pub fn lock(&self) {
        self.state().lock_vault();
    }

    pub fn logout(&self, cookie: &CookieHash) {
        self.state().sessions.end(cookie);
    }

    pub fn has_session(&self, cookie: &CookieHash) -> bool {
        self.state().sessions.contains(cookie)
    }

    pub fn session_key(&self, cookie: &CookieHash) -> Result<SessionKey> {
        self.state()
            .sessions
            .key(cookie)
            .ok_or(EngineError::LoginRequired)
    }

    pub fn verify(
        &self,
        cookie: &CookieHash,
        request: &SignedRequest,
        now_ms: i64,
    ) -> Result<watch::Receiver<()>> {
        self.state().sessions.verify(cookie, request, now_ms)
    }

    /// Taken before the key, so that a lock in between closes it.
    pub fn gate(&self) -> Gate {
        let locks = Arc::clone(&self.state().locks);
        Gate {
            at_start: locks.load(Ordering::SeqCst),
            locks,
        }
    }

    pub fn vault_key(&self) -> Result<VaultKey> {
        self.state().key.clone().ok_or(EngineError::VaultLocked)
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use ed25519_dalek::SigningKey;

    use super::*;
    use crate::auth::session::cookie_hash;

    const IP: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    const PASSWORD: &str = "correct horse battery";

    fn public_key() -> VerifyingKey {
        SigningKey::from_bytes(&[7; 32]).verifying_key()
    }

    fn auth() -> Arc<Auth> {
        let config = vault::wrap(PASSWORD, &VaultKey::generate().unwrap()).unwrap();
        Arc::new(Auth::new(Some(config)))
    }

    async fn login(auth: &Auth, old: Option<CookieHash>) -> Result<CookieHash> {
        let password = PASSWORD.to_string().into();
        let session = auth.login(IP, password, public_key(), old).await?;
        Ok(cookie_hash(&session.cookie))
    }

    #[tokio::test]
    async fn logout_ends_one_session_and_lock_ends_all_with_the_vault() {
        let auth = auth();
        assert!(matches!(auth.vault_key(), Err(EngineError::VaultLocked)));
        let first = login(&auth, None).await.unwrap();
        let second = login(&auth, None).await.unwrap();
        assert!(auth.has_session(&first) && auth.vault_key().is_ok());

        let third = login(&auth, Some(first)).await.unwrap();
        assert!(!auth.has_session(&first));

        auth.logout(&third);
        assert!(!auth.has_session(&third) && auth.has_session(&second));
        assert!(auth.vault_key().is_ok());

        auth.lock();
        assert!(!auth.has_session(&second));
        assert!(matches!(auth.vault_key(), Err(EngineError::VaultLocked)));
        assert!(auth.has_password());
    }

    #[tokio::test]
    async fn a_login_that_was_overtaken_by_a_lock_does_not_unlock() {
        let auth = auth();
        let busy = Arc::clone(&auth.hashing).acquire_owned().await.unwrap();
        let running = tokio::spawn({
            let auth = Arc::clone(&auth);
            async move { login(&auth, None).await }
        });
        while auth.limiter.begin(IP).is_ok() {
            tokio::task::yield_now().await;
        }
        auth.lock();
        drop(busy);
        assert!(matches!(
            running.await.unwrap(),
            Err(EngineError::LoginRequired)
        ));
        assert!(matches!(auth.vault_key(), Err(EngineError::VaultLocked)));
    }

    #[tokio::test]
    async fn a_wrong_password_counts_even_if_the_client_disconnects() {
        let auth = auth();
        for _ in 0..5 {
            let (started, has_started) = tokio::sync::oneshot::channel();
            let (finish, may_finish) = std::sync::mpsc::channel::<()>();
            let request = tokio::spawn({
                let auth = Arc::clone(&auth);
                async move {
                    let work = move || {
                        started.send(()).unwrap();
                        may_finish.recv().unwrap();
                        Err::<(), _>(EngineError::WrongPassword)
                    };
                    auth.guess(IP, work).await
                }
            });
            has_started.await.unwrap();
            request.abort();
            assert!(request.await.unwrap_err().is_cancelled());
            finish.send(()).unwrap();
            // The permit is free again once the work has ended.
            drop(auth.hashing.acquire().await.unwrap());
        }
        assert!(matches!(
            login(&auth, None).await,
            Err(EngineError::TooManyAttempts { .. })
        ));
    }

    #[tokio::test]
    async fn only_different_settings_from_outside_end_the_sessions() {
        let auth = auth();
        let cookie = login(&auth, None).await.unwrap();
        let same = auth.snapshot().unwrap().config;
        assert!(!auth.replace_config(Some(same)));
        assert!(auth.has_session(&cookie));

        assert!(auth.replace_config(None));
        assert!(!auth.has_session(&cookie) && !auth.has_password());
        assert!(matches!(
            login(&auth, None).await,
            Err(EngineError::SetupRequired)
        ));
    }

    #[test]
    fn a_gate_stays_closed_after_the_vault_was_locked() {
        let auth = Auth::new(None);
        let gate = auth.gate();
        assert!(gate.is_open());
        auth.lock();
        assert!(!gate.is_open());
        assert!(auth.gate().is_open());
        assert!(!gate.is_open());
    }
}
