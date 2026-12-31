//! The vault key, which encrypts secrets and is itself protected by the password.

use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use zeroize::Zeroizing;

use crate::{
    config::{AuthConfig, AuthKdfParams},
    error::{EngineError, Result},
};

pub const MIN_PASSWORD_CHARS: usize = 12;
pub const MAX_PASSWORD_BYTES: usize = 1024;

// The former name of the app. Existing vaults cannot be decrypted with another value.
const VAULT_KEY_AAD: &[&str] = &["ai_knowledge:v1:vault_key"];
const PREFIX: &str = "enc:v1:";
const KDF: &str = "argon2id";
const DEFAULT_PARAMS: AuthKdfParams = AuthKdfParams {
    m_cost_kib: 65_536,
    t_cost: 3,
    p_cost: 1,
};

#[derive(Clone)]
pub struct VaultKey(Zeroizing<[u8; 32]>);

impl VaultKey {
    pub fn generate() -> Result<Self> {
        Ok(Self(Zeroizing::new(random()?)))
    }

    /// `aad` names the place of the value, so that it cannot be moved to another one.
    pub fn encrypt(&self, aad: &[&str], plain: &[u8]) -> Result<String> {
        seal(&self.0, aad, plain)
    }

    pub fn decrypt(&self, aad: &[&str], text: &str) -> Result<Zeroizing<Vec<u8>>> {
        let (nonce, ciphertext) = parse(text)?;
        open(&self.0, aad, &nonce, &ciphertext)
            .ok_or_else(|| EngineError::InvalidConfig("a value cannot be decrypted".to_string()))
    }

    /// The nonce and then the ciphertext, because the text form is a third larger.
    pub fn encrypt_bytes(&self, aad: &[&str], plain: &[u8]) -> Result<Vec<u8>> {
        let (nonce, ciphertext) = seal_bytes(&self.0, aad, plain)?;
        Ok([nonce.as_slice(), &ciphertext].concat())
    }

    pub fn decrypt_bytes(&self, aad: &[&str], sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        let (nonce, ciphertext) = sealed.split_first_chunk()?;
        open(&self.0, aad, nonce, ciphertext)
    }

    /// A key for another purpose than encryption, named by `context`.
    pub fn derive_key(&self, context: &str) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(blake3::derive_key(context, self.0.as_slice()))
    }
}

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(std::io::Error::other)?;
    Ok(bytes)
}

fn seal_bytes(key: &[u8; 32], aad: &[&str], plain: &[u8]) -> Result<([u8; 24], Vec<u8>)> {
    let nonce: [u8; 24] = random()?;
    let aad = aad.join("\n");
    let ciphertext = XChaCha20Poly1305::new(&(*key).into())
        .encrypt(
            &XNonce::from(nonce),
            Payload {
                msg: plain,
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| std::io::Error::other("encryption failed"))?;
    Ok((nonce, ciphertext))
}

fn seal(key: &[u8; 32], aad: &[&str], plain: &[u8]) -> Result<String> {
    let (nonce, ciphertext) = seal_bytes(key, aad, plain)?;
    Ok(format!(
        "{PREFIX}{}:{}",
        STANDARD.encode(nonce),
        STANDARD.encode(ciphertext)
    ))
}

fn parse(text: &str) -> Result<([u8; 24], Vec<u8>)> {
    let invalid = || EngineError::InvalidConfig(format!("not an '{PREFIX}' value"));
    let (nonce, ciphertext) = text
        .strip_prefix(PREFIX)
        .and_then(|rest| rest.split_once(':'))
        .ok_or_else(invalid)?;
    let nonce = STANDARD.decode(nonce).map_err(|_| invalid())?;
    Ok((
        nonce.try_into().map_err(|_| invalid())?,
        STANDARD.decode(ciphertext).map_err(|_| invalid())?,
    ))
}

fn open(
    key: &[u8; 32],
    aad: &[&str],
    nonce: &[u8; 24],
    ciphertext: &[u8],
) -> Option<Zeroizing<Vec<u8>>> {
    let aad = aad.join("\n");
    XChaCha20Poly1305::new(&(*key).into())
        .decrypt(
            &XNonce::from(*nonce),
            Payload {
                msg: ciphertext,
                aad: aad.as_bytes(),
            },
        )
        .ok()
        .map(Zeroizing::new)
}

fn derive(password: &str, salt: &[u8], params: &AuthKdfParams) -> Result<Zeroizing<[u8; 32]>> {
    let invalid = |reason: String| EngineError::InvalidConfig(format!("auth: {reason}"));
    if !(19_456..=1_048_576).contains(&params.m_cost_kib) {
        return Err(invalid(format!(
            "kdf_params.m_cost_kib {} is outside 19456..=1048576",
            params.m_cost_kib
        )));
    }
    if !(1..=10).contains(&params.t_cost) {
        return Err(invalid(format!(
            "kdf_params.t_cost {} is outside 1..=10",
            params.t_cost
        )));
    }
    if !(1..=4).contains(&params.p_cost) {
        return Err(invalid(format!(
            "kdf_params.p_cost {} is outside 1..=4",
            params.p_cost
        )));
    }
    let argon_params = Params::new(params.m_cost_kib, params.t_cost, params.p_cost, Some(32))
        .map_err(|e| invalid(e.to_string()))?;
    let mut key = Zeroizing::new([0; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, argon_params)
        .hash_password_into(password.as_bytes(), salt, key.as_mut_slice())
        .map_err(|e| invalid(e.to_string()))?;
    Ok(key)
}

pub fn check_new_password(password: &str) -> Result<()> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        return Err(EngineError::InvalidConfig(format!(
            "The password needs at least {MIN_PASSWORD_CHARS} characters"
        )));
    }
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(EngineError::InvalidConfig(format!(
            "The password can have at most {MAX_PASSWORD_BYTES} bytes"
        )));
    }
    Ok(())
}

/// Protects `key` with `password` and a new salt. Slow on purpose.
pub fn wrap(password: &str, key: &VaultKey) -> Result<AuthConfig> {
    let salt: [u8; 16] = random()?;
    let kek = derive(password, &salt, &DEFAULT_PARAMS)?;
    Ok(AuthConfig {
        kdf: KDF.to_string(),
        kdf_salt_b64: STANDARD.encode(salt),
        kdf_params: DEFAULT_PARAMS,
        vault_key_enc: seal(&kek, VAULT_KEY_AAD, key.0.as_slice())?,
    })
}

/// The password is correct if it decrypts the vault key. Slow on purpose.
pub fn unwrap(password: &str, auth: &AuthConfig) -> Result<VaultKey> {
    let invalid = |reason: String| EngineError::InvalidConfig(format!("auth: {reason}"));
    if auth.kdf != KDF {
        return Err(invalid(format!("unknown kdf '{}'", auth.kdf)));
    }
    let salt = STANDARD
        .decode(&auth.kdf_salt_b64)
        .map_err(|_| invalid("kdf_salt_b64 is not Base64".to_string()))?;
    let (nonce, ciphertext) =
        parse(&auth.vault_key_enc).map_err(|_| invalid("vault_key_enc is damaged".to_string()))?;
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(EngineError::WrongPassword);
    }
    let kek = derive(password, &salt, &auth.kdf_params)?;
    let plain = open(&kek, VAULT_KEY_AAD, &nonce, &ciphertext).ok_or(EngineError::WrongPassword)?;
    let mut key = Zeroizing::new([0; 32]);
    if plain.len() != key.len() {
        return Err(invalid("vault_key_enc has the wrong length".to_string()));
    }
    key.copy_from_slice(&plain);
    Ok(VaultKey(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWORD: &str = "correct horse battery";

    #[test]
    fn a_value_decrypts_only_with_its_key_and_at_its_place() {
        let key = VaultKey::generate().unwrap();
        let aad = ["place", "name"];
        let text = key.encrypt(&aad, b"secret").unwrap();
        assert!(text.starts_with("enc:v1:"), "{text}");
        assert_eq!(key.decrypt(&aad, &text).unwrap().as_slice(), b"secret");
        assert_ne!(text, key.encrypt(&aad, b"secret").unwrap());

        assert!(key.decrypt(&["place", "other"], &text).is_err());
        let other = VaultKey::generate().unwrap();
        assert!(other.decrypt(&aad, &text).is_err());
        for damaged in ["", "secret", "enc:v1:", "enc:v1:AAAA:AAAA", "enc:v2:a:b"] {
            assert!(key.decrypt(&aad, damaged).is_err(), "{damaged}");
        }
    }

    #[test]
    fn a_new_password_protects_the_same_key() {
        let key = VaultKey::generate().unwrap();
        let old = wrap(PASSWORD, &key).unwrap();
        assert_eq!(old.kdf, "argon2id");
        assert_eq!(STANDARD.decode(&old.kdf_salt_b64).unwrap().len(), 16);

        let unwrapped = unwrap(PASSWORD, &old).unwrap();
        assert_eq!(*unwrapped.0, *key.0);
        let new = wrap("another long password", &unwrapped).unwrap();
        assert_ne!(new.kdf_salt_b64, old.kdf_salt_b64);
        assert_eq!(*unwrap("another long password", &new).unwrap().0, *key.0);
        assert!(matches!(
            unwrap(PASSWORD, &new),
            Err(EngineError::WrongPassword)
        ));
    }

    #[test]
    fn an_invalid_auth_block_names_the_reason_and_is_no_wrong_password() {
        let valid = wrap(PASSWORD, &VaultKey::generate().unwrap()).unwrap();
        let with = |change: fn(&mut AuthConfig)| {
            let mut auth = valid.clone();
            change(&mut auth);
            auth
        };
        for (auth, reason) in [
            (with(|a| a.kdf = "scrypt".to_string()), "unknown kdf"),
            (with(|a| a.kdf_salt_b64 = "?".to_string()), "kdf_salt_b64"),
            (with(|a| a.vault_key_enc = "x".to_string()), "vault_key_enc"),
            (with(|a| a.kdf_params.m_cost_kib = 19_455), "m_cost_kib"),
            (with(|a| a.kdf_params.m_cost_kib = 1_048_577), "m_cost_kib"),
            (with(|a| a.kdf_params.t_cost = 0), "t_cost"),
            (with(|a| a.kdf_params.t_cost = 11), "t_cost"),
            (with(|a| a.kdf_params.p_cost = 0), "p_cost"),
            (with(|a| a.kdf_params.p_cost = 5), "p_cost"),
        ] {
            match unwrap(PASSWORD, &auth) {
                Err(EngineError::InvalidConfig(message)) => {
                    assert!(message.contains(reason), "{message}");
                }
                other => panic!("{reason}: {:?}", other.err()),
            }
        }
    }

    #[test]
    fn a_new_password_has_a_minimum_in_characters_and_a_maximum_in_bytes() {
        assert!(check_new_password(&"a".repeat(11)).is_err());
        assert!(check_new_password(&"ü".repeat(11)).is_err());
        assert!(check_new_password(&"ü".repeat(12)).is_ok());
        assert!(check_new_password(&"a".repeat(1024)).is_ok());
        assert!(check_new_password(&"a".repeat(1025)).is_err());
    }

    #[test]
    fn sealed_bytes_open_only_with_their_key_and_at_their_place() {
        let key = VaultKey::generate().unwrap();
        let sealed = key.encrypt_bytes(&["place", "a"], b"secret").unwrap();
        assert_ne!(
            sealed,
            key.encrypt_bytes(&["place", "a"], b"secret").unwrap()
        );
        let opened = key.decrypt_bytes(&["place", "a"], &sealed).unwrap();
        assert_eq!(opened.as_slice(), b"secret");
        assert!(key.decrypt_bytes(&["place", "b"], &sealed).is_none());
        assert!(key.decrypt_bytes(&["plac", "ea"], &sealed).is_none());
        let other = VaultKey::generate().unwrap();
        assert!(other.decrypt_bytes(&["place", "a"], &sealed).is_none());
        for length in [0, 10, 24, sealed.len() - 1] {
            assert!(
                key.decrypt_bytes(&["place", "a"], &sealed[..length])
                    .is_none()
            );
        }
    }

    #[test]
    fn a_derived_key_depends_on_its_purpose_and_the_vault() {
        let key = VaultKey::generate().unwrap();
        assert_eq!(*key.derive_key("a"), *key.derive_key("a"));
        assert_ne!(*key.derive_key("a"), *key.derive_key("b"));
        let other = VaultKey::generate().unwrap();
        assert_ne!(*key.derive_key("a"), *other.derive_key("a"));
    }
}
