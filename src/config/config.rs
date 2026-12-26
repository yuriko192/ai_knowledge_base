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
        if self.server.host.trim().is_empty() {
            return Err(EngineError::InvalidConfig(format!(
                "{}: server.host cannot be empty",
                path.display()
            )));
        }
        if self.server.port == 0 {
            return Err(EngineError::InvalidConfig(format!(
                "{}: server.port must be in 1..=65535",
                path.display()
            )));
        }
        if !self.server.mcp_path.starts_with('/') {
            return Err(EngineError::InvalidConfig(format!(
                "{}: server.mcp_path '{}' must start with '/'",
                path.display(),
                self.server.mcp_path
            )));
        }
        if self.confluence.poll_interval_seconds == 0 {
            return Err(EngineError::InvalidConfig(format!(
                "{}: confluence.poll_interval_seconds must be >= 1",
                path.display()
            )));
        }
        for (name, profile) in &self.confluence.profiles {
            if name.trim().is_empty() {
                return Err(EngineError::InvalidConfig(format!(
                    "{}: confluence profile name cannot be empty",
                    path.display()
                )));
            }
            if profile.base_url.trim().is_empty() {
                return Err(EngineError::InvalidConfig(format!(
                    "{}: confluence.profiles.{name}.base_url cannot be empty",
                    path.display()
                )));
            }
        }
        if self.embeddings.provider.trim().is_empty()
            || self.embeddings.base_url.trim().is_empty()
            || self.embeddings.model.trim().is_empty()
        {
            return Err(EngineError::InvalidConfig(format!(
                "{}: embeddings provider, base_url, and model must be non-empty",
                path.display()
            )));
        }
        Ok(())
    }
}

pub fn load_root_config(data_dir: &Path) -> Result<RootConfig> {
    let config_path = data_dir.join(PROJECT_CONFIG_FILE);
    let raw = std::fs::read_to_string(&config_path)
        .map_err(|e| EngineError::io_path(config_path.display().to_string(), e))?;
    let cfg: RootConfig = serde_saphyr::from_str(&raw).map_err(|e| {
        EngineError::InvalidConfig(format!(
            "{}: {}",
            config_path.display(),
            yaml_error_message(&e)
        ))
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
