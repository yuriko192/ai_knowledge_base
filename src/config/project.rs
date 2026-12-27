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
    pub fn subproject_name<'a>(&'a self, rel: &'a RelPath) -> &'a str {
        self.subprojects
            .get(rel.as_str())
            .map_or(rel.file_name(), |sub| sub.name.as_str())
    }

    pub fn validate(&self, path: &Path) -> Result<()> {
        let file = path.display();
        if self.name.trim().is_empty() {
            return Err(EngineError::InvalidConfig(format!(
                "{file}: project 'name' cannot be empty"
            )));
        }
        if let Some(profile) = &self.default_confluence_profile
            && profile.trim().is_empty()
        {
            return Err(EngineError::InvalidConfig(format!(
                "{file}: 'default_confluence_profile' cannot be empty when specified"
            )));
        }
        if let Some(emb) = &self.embeddings
            && (emb.provider.trim().is_empty()
                || emb.base_url.trim().is_empty()
                || emb.model.trim().is_empty())
        {
            return Err(EngineError::InvalidConfig(format!(
                "{file}: embeddings provider, base_url, and model must be non-empty"
            )));
        }
        for (rel, sub) in &self.subprojects {
            RelPath::parse(rel).map_err(|e| {
                EngineError::InvalidConfig(format!("{file}: invalid subproject key '{rel}': {e}"))
            })?;
            if sub.name.trim().is_empty() {
                return Err(EngineError::InvalidConfig(format!(
                    "{file}: subproject '{rel}' name cannot be empty"
                )));
            }
        }
        Ok(())
    }
}

pub fn load_project_config(project_dir: &Path) -> Result<ProjectConfig> {
    let config_path = project_dir.join(PROJECT_CONFIG_FILE);
    let config_file = config_path.display();
    let raw = std::fs::read_to_string(&config_path)
        .map_err(|e| EngineError::io_path(config_path.display().to_string(), e))?;
    let cfg: ProjectConfig = serde_saphyr::from_str(&raw).map_err(|e| {
        let reason = yaml_error_message(&e);
        EngineError::InvalidConfig(format!("{config_file}: {reason}"))
    })?;
    cfg.validate(&config_path)?;
    Ok(cfg)
}

pub fn save_project_config(project_dir: &Path, config: &ProjectConfig) -> Result<()> {
    let config_path = project_dir.join(PROJECT_CONFIG_FILE);
    config.validate(&config_path)?;
    write_yaml_atomic(&config_path, config)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(yaml: &str) -> Result<ProjectConfig> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(PROJECT_CONFIG_FILE), yaml).unwrap();
        load_project_config(dir.path())
    }

    #[test]
    fn only_the_name_is_required() {
        let cfg = load("name: Big Project\n").unwrap();
        assert_eq!(cfg.name, "Big Project");
        assert!(cfg.default_confluence_profile.is_none());
        assert!(cfg.embeddings.is_none());
        assert!(cfg.subprojects.is_empty());
    }

    #[test]
    fn optional_blocks_survive_a_round_trip() {
        let cfg = load(
            "name: Big\ndefault_confluence_profile: work\nembeddings:\n  model: custom\nsubprojects:\n  billing/payments:\n    name: Payments\n",
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        save_project_config(dir.path(), &cfg).unwrap();
        let reloaded = load_project_config(dir.path()).unwrap();
        assert_eq!(
            serde_json::to_value(&reloaded).unwrap(),
            serde_json::to_value(&cfg).unwrap()
        );
        assert_eq!(reloaded.embeddings.unwrap().model, "custom");
    }

    #[test]
    fn invalid_names_and_subproject_keys_are_rejected() {
        for yaml in [
            "subprojects: {}\n",
            "name: '  '\n",
            "name: P\nsubprojects:\n  a:\n    name: ' '\n",
            "name: P\nsubprojects:\n  .git:\n    name: A\n",
            "name: P\nsubprojects:\n  _assets:\n    name: A\n",
            "name: P\nsubprojects:\n  ../up:\n    name: A\n",
        ] {
            let err = load(yaml).unwrap_err();
            assert!(matches!(err, EngineError::InvalidConfig(_)), "{yaml}");
        }
    }
}
