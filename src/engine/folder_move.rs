//! Moves a subproject folder within a project or to another project.

use std::{collections::BTreeMap, path::Path};

use rusqlite::Connection;

use super::*;
use crate::{
    document::changes::{AssetWrite, Change, Extra},
    ordering::carried_lines,
};

struct Folder {
    documents: Vec<DocumentWithContent>,
    subproject: SubprojectInfo,
}

impl KnowledgeEngine {
    /// Moves a subproject with everything inside it under `target_parent_id`, or to the root of
    /// the target project. Within a project all IDs are kept. In another project the documents
    /// and subprojects get new ones, and the source folder goes to the trash.
    pub async fn move_subproject(
        &self,
        source_slug: &str,
        subproject_id: &str,
        target_slug: &str,
        target_parent_id: Option<&str>,
    ) -> Result<SubprojectInfo> {
        let _recovery_guard = self.recovery_lock.lock().await;
        let (source, target, _guards) = if source_slug == target_slug {
            let (handle, guard) = self.lock_project(source_slug).await?;
            (Arc::clone(&handle), handle, vec![guard])
        } else if source_slug < target_slug {
            let (source, source_guard) = self.lock_project(source_slug).await?;
            let (target, target_guard) = self.lock_project(target_slug).await?;
            (source, target, vec![source_guard, target_guard])
        } else {
            let (target, target_guard) = self.lock_project(target_slug).await?;
            let (source, source_guard) = self.lock_project(source_slug).await?;
            (source, target, vec![source_guard, target_guard])
        };
        // Outside edits get their own commit first, so that the move does not claim them.
        self.rescan_project(&source).await;
        if source_slug != target_slug {
            self.rescan_project(&target).await;
        }
        let source = self.get_project_handle(source_slug).await?;
        let target = self.get_project_handle(target_slug).await?;

        let folder = with_db(&source, |conn| {
            read_folder(&source.root_dir, conn, subproject_id)
        })
        .await?;
        let old = RelPath::parse(&folder.subproject.relative_path)?;
        let parent = match target_parent_id {
            Some(id) => Some(
                with_db(&target, |conn| find_subproject(conn, id))
                    .await?
                    .relative_path,
            ),
            None => None,
        };
        let new = RelPath::parse(&match &parent {
            Some(parent) => format!("{parent}/{}", old.file_name()),
            None => old.file_name().to_string(),
        })?;

        let same_project = source_slug == target_slug;
        if same_project {
            if new == old {
                return Ok(folder.subproject);
            }
            if new.as_str().starts_with(&format!("{old}/")) {
                return Err(EngineError::InvalidPath(
                    "a folder cannot be moved into itself".to_string(),
                ));
            }
        }
        let old_dir = old.join_fs(&source.root_dir);
        let new_dir = new.join_fs(&target.root_dir);
        ensure_within_root(&source.root_dir, &old_dir)?;
        ensure_within_root(&target.root_dir, &new_dir)?;
        if !std::fs::symlink_metadata(&old_dir).is_ok_and(|meta| meta.is_dir()) {
            return Err(EngineError::SubprojectNotFound(subproject_id.to_string()));
        }
        if std::fs::symlink_metadata(&new_dir).is_ok() {
            return Err(EngineError::already_exists_in(
                &target.root_dir,
                new.as_str(),
            ));
        }

        if same_project {
            self.move_folder_within(&source, &folder, &old, &new)
                .await?;
        } else {
            self.move_folder_across(&source, &target, &folder, &old, &new)
                .await?;
        }
        self.publish(source_slug).await;
        self.publish(target_slug).await;

        self.list_subprojects(target_slug)
            .await?
            .into_iter()
            .find(|s| s.relative_path == new.as_str())
            .ok_or_else(|| EngineError::SubprojectNotFound(new.into_string()))
    }

    async fn move_folder_within(
        &self,
        handle: &ProjectHandle,
        folder: &Folder,
        old: &RelPath,
        new: &RelPath,
    ) -> Result<()> {
        let info = CommitInfo::user(format!("Move folder '{old}' to '{new}'"));
        let mut moves = Vec::new();
        for doc in &folder.documents {
            let new_rel_path = RelPath::parse_doc(&moved_path(&doc.rel_path, old, new))?;
            let content = links::rewrite(
                &doc.content,
                &doc.rel_path,
                new_rel_path.as_str(),
                &BTreeMap::new(),
            );
            moves.push(Change::Move {
                document_id: doc.id.clone(),
                new_rel_path,
                content,
            });
        }
        with_db(handle, |conn| {
            changes::apply(
                &handle.root_dir,
                &handle.config,
                conn,
                moves,
                &info,
                Extra {
                    moved_folder: Some((old.clone(), new.clone())),
                    ..Extra::default()
                },
            )
        })
        .await?;
        // Documents have moved already. Images, other files and empty folders follow.
        if let Err(err) = merge_folder(
            &old.join_fs(&handle.root_dir),
            &new.join_fs(&handle.root_dir),
        ) {
            tracing::warn!(error = %err, folder = %old, "could not move every file of a folder");
        }
        carry_settings(&handle.root_dir, &handle.root_dir, old, new);
        self.rescan_as(handle, &info).await;
        Ok(())
    }

    async fn move_folder_across(
        &self,
        source: &ProjectHandle,
        target: &ProjectHandle,
        folder: &Folder,
        old: &RelPath,
        new: &RelPath,
    ) -> Result<()> {
        let info = CommitInfo::user(format!(
            "Move folder '{old}' from '{}' to '{}'",
            source.slug, target.slug
        ));
        let mut released = BTreeSet::new();
        let mut files = BTreeMap::new();
        with_db(source, |conn| {
            for doc in &folder.documents {
                for rel_path in linked_assets(&doc.content, &doc.rel_path) {
                    released.insert(rel_path.clone());
                    if let Some(row) = attachment::find(conn, &rel_path)?
                        && let Some(bytes) = attachment::read_asset(&source.root_dir, &rel_path)
                    {
                        files.insert(rel_path, (row, bytes, moved_path(&doc.rel_path, old, new)));
                    }
                }
            }
            Ok(())
        })
        .await?;

        let new_dir = new.join_fs(&target.root_dir);
        std::fs::create_dir_all(&new_dir)
            .map_err(|e| EngineError::io_path(new_dir.display().to_string(), e))?;
        let copied = async {
            with_db(target, |conn| {
                let mut renamed = BTreeMap::new();
                let mut assets = Vec::new();
                for (old_asset, (row, bytes, owner)) in files {
                    let rel_path = if attachment::asset_path(&target.root_dir, &old_asset)?.exists()
                    {
                        let stem = RelPath::parse(&owner)?;
                        let new_path = attachment::new_rel_path(
                            conn,
                            &attachment::safe_name(stem.file_stem()),
                            &attachment::safe_name(&row.filename),
                        )?;
                        renamed.insert(old_asset, new_path.clone());
                        new_path
                    } else {
                        old_asset
                    };
                    assets.push(AssetWrite {
                        rel_path,
                        bytes,
                        filename: row.filename,
                        mime_type: row.mime_type,
                        document_id: None,
                    });
                }
                let mut creates = Vec::new();
                for doc in &folder.documents {
                    let rel_path = RelPath::parse_doc(&moved_path(&doc.rel_path, old, new))?;
                    let content =
                        links::rewrite(&doc.content, &doc.rel_path, rel_path.as_str(), &renamed);
                    creates.push(Change::Create {
                        rel_path,
                        content,
                        id: None,
                    });
                }
                changes::apply(
                    &target.root_dir,
                    &target.config,
                    conn,
                    creates,
                    &info,
                    Extra {
                        assets,
                        ..Extra::default()
                    },
                )
            })
            .await?;
            copy_folder(&old.join_fs(&source.root_dir), &new_dir)?;
            move_to_trash(&self.data_dir, &format!("{}/{old}", source.slug))
        }
        .await;

        if let Err(err) = copied {
            if let Err(cleanup) = move_to_trash(&self.data_dir, &format!("{}/{new}", target.slug)) {
                tracing::warn!(error = %cleanup, folder = %new, "could not undo a folder move");
            }
            self.rescan_project(target).await;
            return Err(err);
        }

        carry_settings(&source.root_dir, &target.root_dir, old, new);
        let prefix = format!("{old}/");
        if let Err(err) = with_db(source, |conn| {
            discard_new_drafts(&source.root_dir, conn, &prefix)
        })
        .await
        {
            tracing::warn!(error = %err, "could not delete the drafts of a moved folder");
        }
        self.rescan_as(source, &info).await;
        match with_db(source, |conn| {
            attachment::release(&source.root_dir, conn, &released)
        })
        .await
        {
            Ok(unused) => attachment::remove_files(&source.root_dir, &unused),
            Err(err) => tracing::warn!(error = %err, "keeping unused attachments"),
        }
        self.rescan_as(target, &info).await;
        Ok(())
    }
}

/// The subproject and its documents. A draft inside it stops the move, as it does for one
/// document.
fn read_folder(root: &Path, conn: &mut Connection, subproject_id: &str) -> Result<Folder> {
    let subproject = find_subproject(conn, subproject_id)?;
    let prefix = format!("{}/", subproject.relative_path);
    if let Some(draft) = draft::list_visible(conn)?
        .into_iter()
        .find(|d| d.rel_path.starts_with(&prefix))
    {
        return Err(changes::draft_exists_error(&draft.rel_path));
    }
    let mut documents = Vec::new();
    for doc in doc_list(conn, Some(subproject_id), true)? {
        documents.push(doc_read(root, conn, &doc.id)?);
    }
    Ok(Folder {
        documents,
        subproject,
    })
}

/// `path` is inside `old`.
fn moved_path(path: &str, old: &RelPath, new: &RelPath) -> String {
    format!("{new}{}", &path[old.as_str().len()..])
}

/// Moves what is left in `from`. A file is never replaced.
fn merge_folder(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        match std::fs::symlink_metadata(&target) {
            Err(_) => std::fs::rename(entry.path(), target)?,
            Ok(meta) if meta.is_dir() && entry.file_type()?.is_dir() => {
                merge_folder(&entry.path(), &target)?;
            }
            Ok(_) => {}
        }
    }
    // Fails on purpose while something is left inside.
    let _ = std::fs::remove_dir(from);
    Ok(())
}

/// Copies what is not in `to` yet. Symlinks stay with the source, which goes to the trash.
fn copy_folder(from: &Path, to: &Path) -> Result<()> {
    let at = |path: &Path, e| EngineError::io_path(path.display().to_string(), e);
    for entry in std::fs::read_dir(from).map_err(|e| at(from, e))? {
        let entry = entry.map_err(|e| at(from, e))?;
        let kind = entry.file_type().map_err(|e| at(&entry.path(), e))?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            std::fs::create_dir_all(&target).map_err(|e| at(&target, e))?;
            copy_folder(&entry.path(), &target)?;
        } else if kind.is_file() && !target.exists() {
            std::fs::copy(entry.path(), &target).map_err(|e| at(&target, e))?;
        }
    }
    Ok(())
}

/// Takes the display names and the manual order along. The folder has moved already, so a
/// failure is only logged.
fn carry_settings(source: &Path, target: &Path, old: &RelPath, new: &RelPath) {
    let carry = || -> Result<()> {
        let names: Vec<(String, SubprojectConfig)> = load_project_config(source)?
            .subprojects
            .into_iter()
            .filter(|(path, _)| {
                path.strip_prefix(old.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
            .map(|(path, config)| (moved_path(&path, old, new), config))
            .collect();
        let lines = carried_lines(&read_index_file(source)?, old.as_str(), new.as_str());
        forget_subproject(source, old.as_str())?;
        if !names.is_empty() {
            let mut config = load_project_config(target)?;
            config.subprojects.extend(names);
            save_existing_project_config(target, &config)?;
        }
        if !lines.is_empty() {
            let mut text = read_index_file(target)?;
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            for line in lines {
                text.push_str(&line);
                text.push('\n');
            }
            write_index_file(target, &text)?;
        }
        Ok(())
    };
    if let Err(err) = carry() {
        tracing::warn!(error = %err, folder = %old, "could not move the settings of a folder");
    }
}
