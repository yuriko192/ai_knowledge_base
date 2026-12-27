//! Logged-in browsers. They exist only in memory.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use zeroize::Zeroizing;

use crate::{
    auth::vault::random,
    error::{EngineError, Result},
};

const MAX_CLOCK_DIFFERENCE_MS: u64 = 30_000;
/// Covers the whole time window in which a timestamp is accepted.
const NONCE_LIFETIME: Duration = Duration::from_secs(60);

/// What the server keeps of a session cookie.
pub type CookieHash = [u8; 32];

pub fn cookie_hash(token: &str) -> CookieHash {
    Sha256::digest(token.as_bytes()).into()
}

/// What the browser needs to sign requests.
pub struct SessionKey {
    pub key_id: String,
    /// Decrypts the private key that the browser has stored.
    pub wrap_key: Zeroizing<[u8; 32]>,
}

pub struct NewSession {
    pub cookie: String,
    pub key: SessionKey,
}

/// The signed parts of one request.
pub struct SignedRequest<'a> {
    pub method: &'a str,
    /// Exactly as sent, neither decoded nor normalized.
    pub path_and_query: &'a str,
    pub key_id: &'a str,
    pub timestamp: &'a str,
    pub nonce: &'a str,
    pub content_hash: &'a str,
    pub signature: &'a str,
}

impl SignedRequest<'_> {
    fn text(&self) -> String {
        format!(
            "ak-v1\n{}\n{}\n{}\n{}\n{}",
            self.method, self.path_and_query, self.timestamp, self.nonce, self.content_hash
        )
    }
}

struct Session {
    key_id: String,
    public_key: VerifyingKey,
    wrap_key: Zeroizing<[u8; 32]>,
    nonces: HashMap<[u8; 16], Instant>,
    /// Never sends. Dropping it with the session ends the open streams.
    ended: watch::Sender<()>,
}

#[derive(Default)]
pub struct Sessions(HashMap<CookieHash, Session>);

pub fn parse_public_key(encoded: &str) -> Result<VerifyingKey> {
    let invalid = || EngineError::InvalidConfig("'public_key' is not a public key".to_string());
    let bytes: [u8; 32] = STANDARD
        .decode(encoded)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(invalid)?;
    VerifyingKey::from_bytes(&bytes).map_err(|_| invalid())
}

impl Sessions {
    pub fn insert(&mut self, public_key: VerifyingKey) -> Result<NewSession> {
        let cookie = URL_SAFE_NO_PAD.encode(random::<32>()?);
        let key_id = URL_SAFE_NO_PAD.encode(random::<16>()?);
        let wrap_key = Zeroizing::new(random()?);
        self.0.insert(
            cookie_hash(&cookie),
            Session {
                key_id: key_id.clone(),
                public_key,
                wrap_key: wrap_key.clone(),
                nonces: HashMap::new(),
                ended: watch::Sender::new(()),
            },
        );
        Ok(NewSession {
            cookie,
            key: SessionKey { key_id, wrap_key },
        })
    }

    pub fn contains(&self, cookie: &CookieHash) -> bool {
        self.0.contains_key(cookie)
    }

    pub fn key(&self, cookie: &CookieHash) -> Option<SessionKey> {
        self.0.get(cookie).map(|session| SessionKey {
            key_id: session.key_id.clone(),
            wrap_key: session.wrap_key.clone(),
        })
    }

    pub fn end(&mut self, cookie: &CookieHash) {
        self.0.remove(cookie);
    }

    pub fn end_all_but(&mut self, cookie: &CookieHash) {
        self.0.retain(|other, _| other == cookie);
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Returns a receiver that fails once the session ends.
    pub fn verify(
        &mut self,
        cookie: &CookieHash,
        request: &SignedRequest,
        now_ms: i64,
    ) -> Result<watch::Receiver<()>> {
        let session = self.0.get_mut(cookie).ok_or(EngineError::LoginRequired)?;
        if session.key_id != request.key_id {
            return Err(EngineError::InvalidSignature);
        }
        let timestamp: i64 = request
            .timestamp
            .parse()
            .map_err(|_| EngineError::InvalidSignature)?;
        if now_ms.abs_diff(timestamp) > MAX_CLOCK_DIFFERENCE_MS {
            return Err(EngineError::ClockSkew {
                server_time: now_ms,
            });
        }
        let signature = STANDARD
            .decode(request.signature)
            .ok()
            .and_then(|bytes| Signature::from_slice(&bytes).ok())
            .ok_or(EngineError::InvalidSignature)?;
        session
            .public_key
            .verify_strict(request.text().as_bytes(), &signature)
            .map_err(|_| EngineError::InvalidSignature)?;
        let nonce: [u8; 16] = STANDARD
            .decode(request.nonce)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(EngineError::InvalidSignature)?;
        let now = Instant::now();
        session
            .nonces
            .retain(|_, used| now.duration_since(*used) < NONCE_LIFETIME);
        if session.nonces.insert(nonce, now).is_some() {
            return Err(EngineError::InvalidSignature);
        }
        Ok(session.ended.subscribe())
    }
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{Signer, SigningKey};

    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    struct Browser {
        cookie: CookieHash,
        key_id: String,
        secret: SigningKey,
    }

    /// The parts of a request, which a test can change after they were signed.
    #[derive(Clone)]
    struct Parts {
        method: &'static str,
        path: &'static str,
        key_id: String,
        timestamp: String,
        nonce: String,
        content_hash: &'static str,
        signature: String,
    }

    impl Parts {
        fn request(&self) -> SignedRequest<'_> {
            SignedRequest {
                method: self.method,
                path_and_query: self.path,
                key_id: &self.key_id,
                timestamp: &self.timestamp,
                nonce: &self.nonce,
                content_hash: self.content_hash,
                signature: &self.signature,
            }
        }
    }

    impl Browser {
        fn login(sessions: &mut Sessions, seed: u8) -> Self {
            let secret = SigningKey::from_bytes(&[seed; 32]);
            let new = sessions.insert(secret.verifying_key()).unwrap();
            Self {
                cookie: cookie_hash(&new.cookie),
                key_id: new.key.key_id,
                secret,
            }
        }

        fn sign(&self, timestamp: i64, nonce: [u8; 16]) -> Parts {
            let mut parts = Parts {
                method: "PUT",
                path: "/api/a%20b?x=1|2",
                key_id: self.key_id.clone(),
                timestamp: timestamp.to_string(),
                nonce: STANDARD.encode(nonce),
                content_hash: "00ff",
                signature: String::new(),
            };
            let text = parts.request().text();
            parts.signature = STANDARD.encode(self.secret.sign(text.as_bytes()).to_bytes());
            parts
        }
    }

    #[test]
    fn a_signed_request_is_accepted_once() {
        let mut sessions = Sessions::default();
        let browser = Browser::login(&mut sessions, 1);
        let parts = browser.sign(NOW, [1; 16]);
        assert_eq!(
            parts.request().text(),
            format!("ak-v1\nPUT\n/api/a%20b?x=1|2\n{NOW}\n{}\n00ff", parts.nonce)
        );
        assert!(
            sessions
                .verify(&browser.cookie, &parts.request(), NOW)
                .is_ok()
        );
        assert!(matches!(
            sessions.verify(&browser.cookie, &parts.request(), NOW),
            Err(EngineError::InvalidSignature)
        ));
        let next = browser.sign(NOW, [2; 16]);
        assert!(
            sessions
                .verify(&browser.cookie, &next.request(), NOW)
                .is_ok()
        );
    }

    #[test]
    fn a_changed_request_is_rejected_and_does_not_use_up_its_nonce() {
        let mut sessions = Sessions::default();
        let browser = Browser::login(&mut sessions, 1);
        let valid = browser.sign(NOW, [1; 16]);
        let changes: [fn(&mut Parts); 8] = [
            |p| p.method = "DELETE",
            |p| p.path = "/api/a b?x=1|2",
            |p| p.key_id = "other".to_string(),
            |p| p.timestamp = (NOW + 1).to_string(),
            |p| p.timestamp = "soon".to_string(),
            |p| p.nonce = STANDARD.encode([9; 16]),
            |p| p.content_hash = "00fe",
            |p| p.signature = String::new(),
        ];
        for (index, change) in changes.into_iter().enumerate() {
            let mut parts = valid.clone();
            change(&mut parts);
            let result = sessions.verify(&browser.cookie, &parts.request(), NOW);
            assert!(
                matches!(result, Err(EngineError::InvalidSignature)),
                "{index}"
            );
        }
        assert!(
            sessions
                .verify(&browser.cookie, &valid.request(), NOW)
                .is_ok()
        );
    }

    #[test]
    fn a_nonce_needs_16_bytes() {
        let mut sessions = Sessions::default();
        let browser = Browser::login(&mut sessions, 1);
        let mut parts = browser.sign(NOW, [1; 16]);
        parts.nonce = STANDARD.encode([1; 8]);
        let text = parts.request().text();
        parts.signature = STANDARD.encode(browser.secret.sign(text.as_bytes()).to_bytes());
        assert!(matches!(
            sessions.verify(&browser.cookie, &parts.request(), NOW),
            Err(EngineError::InvalidSignature)
        ));
    }

    #[test]
    fn the_clock_can_differ_by_30_seconds() {
        let mut sessions = Sessions::default();
        let browser = Browser::login(&mut sessions, 1);
        for (nonce, offset, accepted) in [
            (1, -30_000, true),
            (2, 30_000, true),
            (3, -30_001, false),
            (4, 30_001, false),
        ] {
            let parts = browser.sign(NOW + offset, [nonce; 16]);
            match sessions.verify(&browser.cookie, &parts.request(), NOW) {
                Ok(_) => assert!(accepted, "{offset}"),
                Err(EngineError::ClockSkew { server_time }) => {
                    assert!(!accepted, "{offset}");
                    assert_eq!(server_time, NOW);
                }
                Err(err) => panic!("{offset}: {err}"),
            }
        }
    }

    #[test]
    fn a_session_accepts_only_its_own_key() {
        let mut sessions = Sessions::default();
        let one = Browser::login(&mut sessions, 1);
        let two = Browser::login(&mut sessions, 2);
        let parts = one.sign(NOW, [1; 16]);
        assert!(matches!(
            sessions.verify(&two.cookie, &parts.request(), NOW),
            Err(EngineError::InvalidSignature)
        ));
        assert!(matches!(
            sessions.verify(&cookie_hash("unknown"), &parts.request(), NOW),
            Err(EngineError::LoginRequired)
        ));
    }

    #[test]
    fn the_end_of_a_session_reaches_its_requests() {
        let mut sessions = Sessions::default();
        let [one, two, three] = [1, 2, 3].map(|seed| Browser::login(&mut sessions, seed));
        let mut watch = |browser: &Browser| {
            let parts = browser.sign(NOW, [1; 16]);
            sessions
                .verify(&browser.cookie, &parts.request(), NOW)
                .unwrap()
        };
        let ended = [&one, &two, &three].map(&mut watch);
        let state = |ended: &[watch::Receiver<()>; 3]| {
            ended.each_ref().map(|ended| ended.has_changed().is_err())
        };
        assert_eq!(state(&ended), [false, false, false]);
        sessions.end(&one.cookie);
        assert_eq!(state(&ended), [true, false, false]);
        sessions.end_all_but(&two.cookie);
        assert_eq!(state(&ended), [true, false, true]);
        assert!(sessions.contains(&two.cookie) && sessions.key(&three.cookie).is_none());
        sessions.clear();
        assert_eq!(state(&ended), [true, true, true]);
    }

    #[test]
    fn a_public_key_is_32_bytes_in_base64() {
        let key = SigningKey::from_bytes(&[1; 32]).verifying_key();
        let parsed = parse_public_key(&STANDARD.encode(key.to_bytes())).unwrap();
        assert_eq!(parsed, key);
        for invalid in ["", "?", &STANDARD.encode([1; 31])] {
            assert!(parse_public_key(invalid).is_err(), "{invalid}");
        }
    }
}
