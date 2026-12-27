//! Deleted folders wait in `<data_dir>/.trash/<timestamp>/` before they are erased.

use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
};

use jiff::{SignedDuration, Timestamp};

use crate::{
    discovery::file_timestamp,
    error::{EngineError, Result},
};

pub const TRASH_DIR: &str = ".trash";
const KEEP_FOR: SignedDuration = SignedDuration::from_hours(30 * 24);

fn io_error(path: &Path, err: std::io::Error) -> EngineError {
    EngineError::io_path(path.display().to_string(), err)
}

fn new_timestamp_dir(trash: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(trash).map_err(|e| io_error(trash, e))?;
    let gitignore = trash.join(".gitignore");
    if !gitignore.exists() {
        std::fs::write(&gitignore, "*\n").map_err(|e| io_error(&gitignore, e))?;
    }
    loop {
        let dir = trash.join(file_timestamp(Timestamp::now()));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Err(e) => return Err(io_error(&dir, e)),
        }
    }
}

/// Moves `<data_dir>/<relative>` to the trash with one rename, and returns where it is now,
/// relative to the data directory.
pub fn move_to_trash(data_dir: &Path, relative: &str) -> Result<String> {
    let dir = new_timestamp_dir(&data_dir.join(TRASH_DIR))?;
    let source = data_dir.join(relative);
    let target = dir.join(relative);
    let moved = target
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::rename(&source, &target));
    if let Err(err) = moved {
        // Only the empty folders made above are removed.
        for empty in target.ancestors().skip(1) {
            if std::fs::remove_dir(empty).is_err() || empty == dir {
                break;
            }
        }
        return Err(io_error(&source, err));
    }
    let timestamp = dir.file_name().unwrap_or_default().to_string_lossy();
    Ok(format!("{TRASH_DIR}/{timestamp}/{relative}"))
}

fn parse_timestamp_name(name: &str) -> Option<Timestamp> {
    let bytes = name.as_bytes();
    let well_formed = bytes.len() == 19
        && bytes.iter().enumerate().all(|(i, b)| match i {
            8 => *b == b'T',
            18 => *b == b'Z',
            _ => b.is_ascii_digit(),
        });
    if !well_formed {
        return None;
    }
    let (year, month, day) = (&name[..4], &name[4..6], &name[6..8]);
    let (hour, minute, second) = (&name[9..11], &name[11..13], &name[13..15]);
    let millis = &name[15..18];
    format!("{year}-{month}-{day}T{hour}:{minute}:{second}.{millis}Z")
        .parse()
        .ok()
}

/// Erases folders that were deleted more than 30 days ago. Failures are only logged, and the next
/// check tries again.
pub fn erase_old(data_dir: &Path, now: Timestamp) {
    let trash = data_dir.join(TRASH_DIR);
    // A symlinked trash could point at anything.
    if !std::fs::symlink_metadata(&trash).is_ok_and(|meta| meta.is_dir()) {
        return;
    }
    let entries = match std::fs::read_dir(&trash) {
        Ok(entries) => entries,
        Err(err) => {
            tracing::warn!(error = %err, "could not read the trash");
            return;
        }
    };
    for entry in entries.flatten() {
        let Some(deleted_at) = entry.file_name().to_str().and_then(parse_timestamp_name) else {
            continue;
        };
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if !is_dir || now.duration_since(deleted_at) <= KEEP_FOR {
            continue;
        }
        let path = entry.path();
        match std::fs::remove_dir_all(&path) {
            Ok(()) => tracing::info!(path = %path.display(), "erased from the trash"),
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "could not erase from the trash");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn at(raw: &str) -> Timestamp {
        raw.parse().unwrap()
    }

    #[test]
    fn a_folder_is_moved_with_everything_inside_it() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("proj/billing/deep")).unwrap();
        fs::write(dir.path().join("proj/billing/deep/a.png"), [0, 159]).unwrap();
        fs::write(dir.path().join("proj/keep.md"), "x").unwrap();

        let moved = move_to_trash(dir.path(), "proj/billing").unwrap();
        let parts: Vec<_> = moved.split('/').collect();
        assert_eq!(
            (parts[0], &parts[2..]),
            (".trash", &["proj", "billing"][..])
        );
        assert!(parse_timestamp_name(parts[1]).is_some(), "{moved}");
        assert_eq!(
            fs::read(dir.path().join(&moved).join("deep/a.png")).unwrap(),
            [0, 159]
        );
        assert!(!dir.path().join("proj/billing").exists());
        assert!(dir.path().join("proj/keep.md").exists());
        assert_eq!(
            fs::read_to_string(dir.path().join(".trash/.gitignore")).unwrap(),
            "*\n"
        );
    }

    #[test]
    fn two_deletes_never_share_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mut moved = std::collections::BTreeSet::new();
        for _ in 0..5 {
            fs::create_dir(dir.path().join("proj")).unwrap();
            moved.insert(move_to_trash(dir.path(), "proj").unwrap());
        }
        assert_eq!(moved.len(), 5);
    }

    #[test]
    fn a_failed_move_leaves_no_empty_folders() {
        let dir = tempfile::tempdir().unwrap();
        assert!(move_to_trash(dir.path(), "proj/gone").is_err());
        let left: Vec<_> = fs::read_dir(dir.path().join(TRASH_DIR))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, [".gitignore"]);
    }

    #[test]
    fn only_old_timestamp_folders_are_erased() {
        let dir = tempfile::tempdir().unwrap();
        let trash = dir.path().join(TRASH_DIR);
        let old = "20261101T000000000Z";
        let kept_folders = [
            "20261127T120000000Z",     // Exactly 30 days
            "20270101T000000000Z",     // In the future
            "20261101T000000000Z-old", // Not exactly a timestamp
            "20261301T000000000Z",     // Not a date
            "notes",
        ];
        for name in kept_folders.iter().chain([&old]) {
            fs::create_dir_all(trash.join(name).join("proj")).unwrap();
            fs::write(trash.join(name).join("proj/a.md"), "x").unwrap();
        }
        fs::write(trash.join("20261102T000000000Z"), "a file").unwrap();

        erase_old(dir.path(), at("2026-12-27T12:00:00Z"));
        assert!(!trash.join(old).exists());
        for name in kept_folders {
            assert!(trash.join(name).join("proj/a.md").exists(), "{name}");
        }
        assert!(trash.join("20261102T000000000Z").is_file());

        erase_old(dir.path(), at("2026-12-27T12:00:00.001Z"));
        assert!(!trash.join("20261127T120000000Z").exists());
    }

    #[test]
    fn a_missing_trash_is_not_created() {
        let dir = tempfile::tempdir().unwrap();
        erase_old(dir.path(), Timestamp::now());
        assert!(!dir.path().join(TRASH_DIR).exists());
    }

    #[cfg(unix)]
    #[test]
    fn erasing_does_not_follow_symlinks() {
        use std::os::unix::fs::symlink;

        let outside = tempfile::tempdir().unwrap();
        let old = outside.path().join("20200101T000000000Z");
        fs::create_dir(&old).unwrap();
        fs::write(old.join("a.md"), "x").unwrap();

        let linked_trash = tempfile::tempdir().unwrap();
        symlink(outside.path(), linked_trash.path().join(TRASH_DIR)).unwrap();
        erase_old(linked_trash.path(), Timestamp::now());
        assert!(old.join("a.md").exists());

        let dir = tempfile::tempdir().unwrap();
        let deleted = dir.path().join(TRASH_DIR).join("20200101T000000000Z");
        fs::create_dir_all(&deleted).unwrap();
        symlink(&old, deleted.join("link")).unwrap();
        erase_old(dir.path(), Timestamp::now());
        assert!(!deleted.exists());
        assert!(old.join("a.md").exists());
    }
}
