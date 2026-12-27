//! What a changed path means.

use std::path::Path;

use crate::{
    discovery::is_project_dir_name,
    path::{PROJECT_CONFIG_FILE, PROJECT_DB_FILE},
};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Effect {
    Ignored,
    /// The root `config.yaml`, so the settings and every project may have changed.
    Everything,
    Project {
        slug: String,
        /// An event that does not count still delays the first scan of a folder that is being
        /// copied.
        counts: bool,
    },
}

/// The names that SQLite and the app give to the databases of a project.
fn is_database_file(name: &str) -> bool {
    name.starts_with(PROJECT_DB_FILE) || name.starts_with("knowledge.corrupt-")
}

pub(super) fn effect_of(data_dir: &Path, path: &Path) -> Effect {
    let Ok(rel) = path.strip_prefix(data_dir) else {
        return Effect::Ignored;
    };
    let parts: Vec<_> = rel
        .components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect();
    let Some(first) = parts.first() else {
        return Effect::Ignored;
    };
    if !is_project_dir_name(first) || first.starts_with("global.db") {
        return Effect::Ignored;
    }
    if parts.len() == 1 {
        if first == PROJECT_CONFIG_FILE {
            return Effect::Everything;
        }
        // A folder that is gone cannot be told from a file, and its scan finds nothing.
        if std::fs::symlink_metadata(path).is_ok_and(|meta| !meta.is_dir()) {
            return Effect::Ignored;
        }
    }
    let hidden = parts.iter().any(|part| part.starts_with('.'));
    let database = parts.len() == 2 && is_database_file(&parts[1]);
    Effect::Project {
        slug: first.to_string(),
        counts: !hidden && !database,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(slug: &str, counts: bool) -> Effect {
        Effect::Project {
            slug: slug.to_string(),
            counts,
        }
    }

    #[test]
    fn the_path_decides_what_is_scanned() {
        let dir = tempfile::tempdir().unwrap();
        let effect = |rel: &str| effect_of(dir.path(), &dir.path().join(rel));

        assert_eq!(effect("config.yaml"), Effect::Everything);
        for path in [
            "",
            ".trash/x/proj/a.md",
            ".tmpabc",
            "global.db",
            "global.db-wal",
        ] {
            assert_eq!(effect(path), Effect::Ignored, "{path}");
        }
        for path in [
            "proj",
            "proj/a.md",
            "proj/config.yaml",
            "proj/_index.md",
            "proj/_assets/a/b.png",
            "proj/sub/knowledge.db",
        ] {
            assert_eq!(effect(path), project("proj", true), "{path}");
        }
        // They do not start a scan, but a folder that is being copied is not quiet yet.
        for path in [
            "proj/.git/index",
            "proj/sub/.tmpabc",
            "proj/knowledge.db",
            "proj/knowledge.db-wal",
            "proj/knowledge.corrupt-20260101.db",
        ] {
            assert_eq!(effect(path), project("proj", false), "{path}");
        }
        assert_eq!(
            effect_of(dir.path(), Path::new("/elsewhere/a.md")),
            Effect::Ignored
        );
    }

    #[test]
    fn a_file_in_the_data_directory_is_no_project() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("entry");
        std::fs::write(&path, "x").unwrap();
        assert_eq!(effect_of(dir.path(), &path), Effect::Ignored);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(effect_of(dir.path(), &path), project("entry", true));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_in_the_data_directory_is_no_project() {
        let (dir, target) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(target.path(), &link).unwrap();
        assert_eq!(effect_of(dir.path(), &link), Effect::Ignored);
    }
}
