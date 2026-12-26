use std::{collections::BTreeMap, path::Path};

use serde::{Deserialize, Serialize};

use crate::{
    config::{
        config::EmbeddingsConfig,
        io::{write_yaml_atomic, yaml_error_message},
    },
    error::{EngineError, Result},
    path::{PROJECT_CONFIG_FILE, RelPath},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectConfig {
    pub name: String,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_confluence_profile: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embeddings: Option<EmbeddingsConfig>,

    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub subprojects: BTreeMap<String, SubprojectConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubprojectConfig {
    pub name: String,
}

impl ProjectConfig {
    pub fn validate(&self, path: &Path) -> Result<()> {
        if self.name.trim().is_empty() {
            return Err(EngineError::InvalidConfig(format!(
                "{}: project 'name' cannot be empty",
                path.display()
            )));
        }
        if let Some(profile) = &self.default_confluence_profile
            && profile.trim().is_empty()
        {
            return Err(EngineError::InvalidConfig(format!(
                "{}: 'default_confluence_profile' cannot be empty when specified",
                path.display()
            )));
        }
        if let Some(emb) = &self.embeddings
            && (emb.provider.trim().is_empty()
                || emb.base_url.trim().is_empty()
                || emb.model.trim().is_empty())
        {
            return Err(EngineError::InvalidConfig(format!(
                "{}: embeddings provider, base_url, and model must be non-empty",
                path.display()
            )));
        }
        for (rel, sub) in &self.subprojects {
            RelPath::parse(rel).map_err(|e| {
                EngineError::InvalidConfig(format!(
                    "{}: invalid subproject key '{rel}': {e}",
                    path.display()
                ))
            })?;
            if sub.name.trim().is_empty() {
                return Err(EngineError::InvalidConfig(format!(
                    "{}: subproject '{rel}' name cannot be empty",
                    path.display()
                )));
            }
        }
        Ok(())
    }
}

pub fn load_project_config(project_dir: &Path) -> Result<ProjectConfig> {
    let config_path = project_dir.join(PROJECT_CONFIG_FILE);
    let raw = std::fs::read_to_string(&config_path)
        .map_err(|e| EngineError::io_path(config_path.display().to_string(), e))?;
    let cfg: ProjectConfig = serde_saphyr::from_str(&raw).map_err(|e| {
        EngineError::InvalidConfig(format!(
            "{}: {}",
            config_path.display(),
            yaml_error_message(&e)
        ))
    })?;
    cfg.validate(&config_path)?;
    Ok(cfg)
}

pub fn save_project_config(project_dir: &Path, config: &ProjectConfig) -> Result<()> {
    let config_path = project_dir.join(PROJECT_CONFIG_FILE);
    config.validate(&config_path)?;
    write_yaml_atomic(&config_path, config)
}
