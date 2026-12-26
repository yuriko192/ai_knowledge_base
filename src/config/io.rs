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

#[cfg(test)]
mod tests {
    use super::write_bytes_atomic;

    #[test]
    fn a_failed_write_keeps_the_target_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a.md");
        write_bytes_atomic(&target, b"one").unwrap();
        write_bytes_atomic(&target, b"two").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"two");

        let blocked = dir.path().join("folder");
        std::fs::create_dir(&blocked).unwrap();
        assert!(write_bytes_atomic(&blocked, b"x").is_err());
        assert!(blocked.is_dir());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
