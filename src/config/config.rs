use std::{collections::BTreeMap, path::Path};

use serde::{Deserialize, Serialize};

use crate::{
    config::io::{write_yaml_atomic, yaml_error_message},
    error::{EngineError, Result},
    path::PROJECT_CONFIG_FILE,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RootConfig {
    #[serde(default)]
    pub server: ServerConfig,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<AuthConfig>,

    #[serde(default)]
    pub embeddings: EmbeddingsConfig,

    #[serde(default)]
    pub confluence: ConfluenceConfig,
}

impl Default for RootConfig {
    fn default() -> Self {
        Self {
            server: ServerConfig::default(),
            auth: None,
            embeddings: EmbeddingsConfig::default(),
            confluence: ConfluenceConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "default_host")]
    pub host: String,

    #[serde(default = "default_port")]
    pub port: u16,

    #[serde(default = "default_mcp_path")]
    pub mcp_path: String,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
            mcp_path: default_mcp_path(),
        }
    }
}

fn default_host() -> String {
    "0.0.0.0".to_string()
}

fn default_port() -> u16 {
    6900
}

fn default_mcp_path() -> String {
    "/mcp".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthConfig {
    pub kdf: String,
    pub kdf_salt_b64: String,
    pub kdf_params: AuthKdfParams,
    pub vault_key_enc: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthKdfParams {
    pub m_cost_kib: u32,
    pub t_cost: u32,
    pub p_cost: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EmbeddingsConfig {
    #[serde(default = "default_embeddings_provider")]
    pub provider: String,

    #[serde(default = "default_embeddings_base_url")]
    pub base_url: String,

    #[serde(default = "default_embeddings_model")]
    pub model: String,
}

impl Default for EmbeddingsConfig {
    fn default() -> Self {
        Self {
            provider: default_embeddings_provider(),
            base_url: default_embeddings_base_url(),
            model: default_embeddings_model(),
        }
    }
}

fn default_embeddings_provider() -> String {
    "ollama".to_string()
}

fn default_embeddings_base_url() -> String {
    "http://127.0.0.1:11434".to_string()
}

fn default_embeddings_model() -> String {
    "embeddinggemma:300m".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfluenceConfig {
    #[serde(default = "default_poll_interval_seconds")]
    pub poll_interval_seconds: u64,

    #[serde(default)]
    pub profiles: BTreeMap<String, ConfluenceProfileConfig>,
}

impl Default for ConfluenceConfig {
    fn default() -> Self {
        Self {
            poll_interval_seconds: default_poll_interval_seconds(),
            profiles: BTreeMap::new(),
        }
    }
}

fn default_poll_interval_seconds() -> u64 {
    1800
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfluenceProfileConfig {
    pub base_url: String,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email_enc: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_token_enc: Option<String>,
}

impl RootConfig {
    pub fn validate(&self, path: &Path) -> Result<()> {
        let file = path.display();
        let mcp_path = &self.server.mcp_path;
        if self.server.host.trim().is_empty() {
            return Err(EngineError::InvalidConfig(format!(
                "{file}: server.host cannot be empty"
            )));
        }
        if self.server.port == 0 {
            return Err(EngineError::InvalidConfig(format!(
                "{file}: server.port must be in 1..=65535"
            )));
        }
        if !self.server.mcp_path.starts_with('/') {
            return Err(EngineError::InvalidConfig(format!(
                "{file}: server.mcp_path '{mcp_path}' must start with '/'"
            )));
        }
        if self.confluence.poll_interval_seconds == 0 {
            return Err(EngineError::InvalidConfig(format!(
                "{file}: confluence.poll_interval_seconds must be >= 1"
            )));
        }
        for (name, profile) in &self.confluence.profiles {
            if name.trim().is_empty() {
                return Err(EngineError::InvalidConfig(format!(
                    "{file}: confluence profile name cannot be empty"
                )));
            }
            if profile.base_url.trim().is_empty() {
                return Err(EngineError::InvalidConfig(format!(
                    "{file}: confluence.profiles.{name}.base_url cannot be empty"
                )));
            }
        }
        if self.embeddings.provider.trim().is_empty()
            || self.embeddings.base_url.trim().is_empty()
            || self.embeddings.model.trim().is_empty()
        {
            return Err(EngineError::InvalidConfig(format!(
                "{file}: embeddings provider, base_url, and model must be non-empty"
            )));
        }
        Ok(())
    }
}

pub fn load_root_config(data_dir: &Path) -> Result<RootConfig> {
    let config_path = data_dir.join(PROJECT_CONFIG_FILE);
    let config_file = config_path.display();
    let raw = std::fs::read_to_string(&config_path)
        .map_err(|e| EngineError::io_path(config_path.display().to_string(), e))?;
    let cfg: RootConfig = serde_saphyr::from_str(&raw).map_err(|e| {
        let reason = yaml_error_message(&e);
        EngineError::InvalidConfig(format!("{config_file}: {reason}"))
    })?;
    cfg.validate(&config_path)?;
    Ok(cfg)
}

pub fn save_root_config(data_dir: &Path, config: &RootConfig) -> Result<()> {
    let config_path = data_dir.join(PROJECT_CONFIG_FILE);
    config.validate(&config_path)?;
    write_yaml_atomic(&config_path, config)
}

pub fn load_or_create_root_config(data_dir: &Path) -> Result<(RootConfig, bool)> {
    std::fs::create_dir_all(data_dir)
        .map_err(|e| EngineError::io_path(data_dir.display().to_string(), e))?;

    let config_path = data_dir.join(PROJECT_CONFIG_FILE);
    if !config_path.exists() {
        let cfg = RootConfig::default();
        write_yaml_atomic(&config_path, &cfg)?;
        return Ok((cfg, true));
    }

    let cfg = load_root_config(data_dir)?;
    Ok((cfg, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(yaml: &str) -> Result<RootConfig> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(PROJECT_CONFIG_FILE), yaml).unwrap();
        load_root_config(dir.path())
    }

    #[test]
    fn missing_fields_use_the_documented_defaults() {
        let cfg = load("server: {}\nauth: null\n").unwrap();
        assert_eq!(cfg.server.host, "0.0.0.0");
        assert_eq!(cfg.server.port, 6900);
        assert_eq!(cfg.server.mcp_path, "/mcp");
        assert!(cfg.auth.is_none());
        assert_eq!(cfg.embeddings.provider, "ollama");
        assert_eq!(cfg.embeddings.base_url, "http://127.0.0.1:11434");
        assert_eq!(cfg.embeddings.model, "embeddinggemma:300m");
        assert_eq!(cfg.confluence.poll_interval_seconds, 1800);
        assert!(cfg.confluence.profiles.is_empty());
    }

    #[test]
    fn first_run_creates_the_config_and_later_runs_leave_it_alone() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("new/data");
        let file = data_dir.join(PROJECT_CONFIG_FILE);

        assert!(load_or_create_root_config(&data_dir).unwrap().1);
        let created = std::fs::read_to_string(&file).unwrap();
        assert!(!created.contains("auth"), "{created}");

        let custom = "# mine\nserver:\n  port: 7000\n";
        std::fs::write(&file, custom).unwrap();
        let (cfg, is_new) = load_or_create_root_config(&data_dir).unwrap();
        assert!(!is_new);
        assert_eq!(cfg.server.port, 7000);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), custom);
    }

    #[test]
    fn blocks_for_later_phases_survive_a_round_trip() {
        let cfg = load(
            r#"
auth:
  kdf: argon2id
  kdf_salt_b64: "c2FsdA=="
  kdf_params: { m_cost_kib: 65536, t_cost: 3, p_cost: 1 }
  vault_key_enc: "enc:v1:n:c"
embeddings:
  provider: other
  base_url: http://embed.local
  model: big
confluence:
  poll_interval_seconds: 60
  profiles:
    work:
      base_url: https://example.atlassian.net/wiki
      email_enc: "enc:v1:a:b"
      api_token_enc: "enc:v1:c:d"
    bare:
      base_url: https://bare.example
"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        save_root_config(dir.path(), &cfg).unwrap();
        let reloaded = load_root_config(dir.path()).unwrap();

        assert_eq!(
            serde_json::to_value(&reloaded).unwrap(),
            serde_json::to_value(&cfg).unwrap()
        );
        assert_eq!(reloaded.auth.unwrap().kdf_params.m_cost_kib, 65536);
        assert_eq!(
            reloaded.confluence.profiles["work"]
                .api_token_enc
                .as_deref(),
            Some("enc:v1:c:d")
        );
    }

    #[test]
    fn invalid_config_is_rejected_with_the_file_and_the_reason() {
        for (yaml, reason) in [
            ("server:\n  port: 0\n", "port"),
            ("server:\n  port: 65536\n", "line 2"),
            ("server:\n  mcp_path: mcp\n", "mcp_path"),
            (
                "confluence:\n  poll_interval_seconds: 0\n",
                "poll_interval_seconds",
            ),
            ("server: [unclosed\n", ""),
        ] {
            let err = load(yaml).unwrap_err();
            assert!(matches!(err, EngineError::InvalidConfig(_)), "{yaml}");
            let message = err.to_string();
            assert!(message.contains("/config.yaml: "), "{message}");
            assert!(message.contains(reason), "{message}");
        }
    }
}
