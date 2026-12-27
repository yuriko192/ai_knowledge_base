use std::{io::Write, path::Path};

use serde::Serialize;
use tempfile::NamedTempFile;

use crate::error::{EngineError, Result};

pub fn yaml_error_message(err: &impl std::fmt::Display) -> String {
    err.to_string().trim().to_string()
}

fn parent_of(target: &Path) -> Result<&Path> {
    let target_file = target.display();
    target.parent().ok_or_else(|| {
        EngineError::InvalidPath(format!("target '{target_file}' has no parent directory"))
    })
}

fn temp_file_with(parent: &Path, target: &Path, bytes: &[u8]) -> Result<NamedTempFile> {
    let mut tmp = NamedTempFile::new_in(parent)
        .map_err(|e| EngineError::io_path(parent.display().to_string(), e))?;
    tmp.write_all(bytes)
        .map_err(|e| EngineError::io_path(target.display().to_string(), e))?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| EngineError::io_path(target.display().to_string(), e))?;
    Ok(tmp)
}

pub fn write_bytes_atomic(target: &Path, bytes: &[u8]) -> Result<()> {
    let parent = parent_of(target)?;
    std::fs::create_dir_all(parent)
        .map_err(|e| EngineError::io_path(parent.display().to_string(), e))?;
    write_in_existing_dir(target, bytes)
}

/// Fails instead of creating the parent folder, so a repair cannot bring back a deleted project.
pub fn write_in_existing_dir(target: &Path, bytes: &[u8]) -> Result<()> {
    temp_file_with(parent_of(target)?, target, bytes)?
        .persist(target)
        .map_err(|e| EngineError::io_path(target.display().to_string(), e.error))?;
    Ok(())
}

/// Like `write_in_existing_dir`, but never replaces a file. Returns `false` if one is there.
pub fn write_new_file(target: &Path, bytes: &[u8]) -> Result<bool> {
    match temp_file_with(parent_of(target)?, target, bytes)?.persist_noclobber(target) {
        Ok(_) => Ok(true),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(EngineError::io_path(target.display().to_string(), e.error)),
    }
}

pub fn to_yaml<T: Serialize>(target: &Path, value: &T) -> Result<String> {
    let target_file = target.display();
    serde_saphyr::to_string(value).map_err(|e| {
        let reason = yaml_error_message(&e);
        EngineError::InvalidConfig(format!(
            "failed to serialize YAML for {target_file}: {reason}"
        ))
    })
}

pub fn write_yaml_atomic<T: Serialize>(target: &Path, value: &T) -> Result<()> {
    write_bytes_atomic(target, to_yaml(target, value)?.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::{write_bytes_atomic, write_in_existing_dir, write_new_file};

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

    #[test]
    fn a_new_file_never_replaces_one_or_creates_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a.yaml");
        assert!(write_new_file(&target, b"one").unwrap());
        assert!(!write_new_file(&target, b"two").unwrap());
        assert_eq!(std::fs::read(&target).unwrap(), b"one");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

        let gone = dir.path().join("gone/a.yaml");
        assert!(write_new_file(&gone, b"x").is_err());
        assert!(write_in_existing_dir(&gone, b"x").is_err());
        assert!(!dir.path().join("gone").exists());
    }
}
