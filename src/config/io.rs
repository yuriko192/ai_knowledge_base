use std::{io::Write, path::Path};

use serde::Serialize;
use tempfile::NamedTempFile;

use crate::error::{EngineError, Result};

pub fn yaml_error_message(err: &impl std::fmt::Display) -> String {
    err.to_string().trim().to_string()
}

pub fn write_bytes_atomic(target: &Path, bytes: &[u8]) -> Result<()> {
    let target_file = target.display();
    let parent = target.parent().ok_or_else(|| {
        EngineError::InvalidPath(format!("target '{target_file}' has no parent directory"))
    })?;
    std::fs::create_dir_all(parent)
        .map_err(|e| EngineError::io_path(parent.display().to_string(), e))?;

    let mut tmp = NamedTempFile::new_in(parent)
        .map_err(|e| EngineError::io_path(parent.display().to_string(), e))?;
    tmp.write_all(bytes)
        .map_err(|e| EngineError::io_path(target.display().to_string(), e))?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| EngineError::io_path(target.display().to_string(), e))?;
    tmp.persist(target)
        .map_err(|e| EngineError::io_path(target.display().to_string(), e.error))?;
    Ok(())
}

pub fn write_yaml_atomic<T: Serialize>(target: &Path, value: &T) -> Result<()> {
    let target_file = target.display();
    let yaml = serde_saphyr::to_string(value).map_err(|e| {
        let reason = yaml_error_message(&e);
        EngineError::InvalidConfig(format!(
            "failed to serialize YAML for {target_file}: {reason}"
        ))
    })?;
    write_bytes_atomic(target, yaml.as_bytes())
}
