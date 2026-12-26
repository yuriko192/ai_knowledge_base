use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};

use rusqlite::{Connection, TransactionBehavior, params};
use uuid::Uuid;

use crate::{
    db::utc_now_rfc3339,
    document::{compute_blob_hash, parse_frontmatter, updated_at_after_outside_edit},
    error::Result,
    path::{PROJECT_INDEX_FILE, RESERVED_ASSETS_DIR, RelPath, fs_rel_to_string},
};

#[derive(Debug, Clone, Default)]
pub struct ReconcileStats {
    pub unchanged: usize,
    pub modified: usize,
    pub added: usize,
    pub renamed: usize,
    pub deleted: usize,
}

#[derive(Debug)]
struct DiskDoc {
    rel_path: RelPath,
    blob_hash: String,
    title: String,
    tags_json: String,
    file_id: Option<String>,
    created_at: Option<String>,
    updated_at: Option<String>,
}

#[derive(Debug)]
struct DbDoc {
    id: String,
    subproject_id: Option<String>,
    rel_path: String,
    blob_hash: String,
    title: String,
    tags_json: String,
    created_at: String,
    updated_at: String,
}

/// Follows an `id` that was changed in the file, unless another document already uses it, as
/// happens when a file is copied.
fn resolve_id(
    file_id: Option<&String>,
    current: Option<&str>,
    used: &mut HashSet<String>,
) -> String {
    if let Some(id) = file_id
        && (current == Some(id.as_str()) || !used.contains(id))
    {
        used.insert(id.clone());
        return id.clone();
    }
    match current {
        Some(id) => id.to_string(),
        None => Uuid::new_v4().to_string(),
    }
}

fn collect_markdown_files(
    project_root: &Path,
    dir: &Path,
    is_root: bool,
    out: &mut Vec<DiskDoc>,
) -> Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!(dir = %dir.display(), error = %e, "skipping unreadable directory during reconcile");
            return Ok(());
        }
    };

    for entry in entries.flatten() {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if is_root && name == RESERVED_ASSETS_DIR {
            continue;
        }

        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };

        // Ignore symlinks to prevent escaping project root or loops
        if file_type.is_symlink() {
            continue;
        }

        if file_type.is_dir() {
            collect_markdown_files(project_root, &path, false, out)?;
        } else if is_root && name.eq_ignore_ascii_case(PROJECT_INDEX_FILE) {
            continue;
        } else if file_type.is_file() && name.to_ascii_lowercase().ends_with(".md") {
            let Some(rel_str) = fs_rel_to_string(project_root, &path) else {
                continue;
            };
            let Ok(rel_path) = RelPath::parse(&rel_str) else {
                continue;
            };
            let Ok(content) = std::fs::read_to_string(&path) else {
                tracing::warn!(path = %path.display(), "skipping unreadable markdown file during reconcile");
                continue;
            };
            let blob_hash = compute_blob_hash(&content);
            let fm = parse_frontmatter(&content, &rel_path);
            let title = fm.title.unwrap_or_else(|| rel_path.file_stem().to_string());
            let tags_json = serde_json::to_string(&fm.tags).unwrap_or_else(|_| "[]".to_string());
            out.push(DiskDoc {
                rel_path,
                blob_hash,
                title,
                tags_json,
                file_id: fm.id,
                created_at: fm.created_at,
                updated_at: fm.updated_at,
            });
        }
    }

    Ok(())
}

/// Reconciles live `.md` files on disk into the `documents` table,
/// detecting renames by matching frontmatter `id` or BLAKE3 `blob_hash` (1-to-1 sorted greedy match)
/// so `documents.id` is preserved across offline moves/renames.
pub fn reconcile_documents(project_root: &Path, conn: &mut Connection) -> Result<ReconcileStats> {
    let mut disk_docs = Vec::new();
    collect_markdown_files(project_root, project_root, true, &mut disk_docs)?;
    disk_docs.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let disk_map: BTreeMap<String, DiskDoc> = disk_docs
        .into_iter()
        .map(|d| (d.rel_path.as_str().to_string(), d))
        .collect();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let subproject_ids = tx
        .prepare("SELECT relative_path, id FROM subprojects")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<BTreeMap<String, String>>>()?;
    let subproject_id_of = |rel: &RelPath| {
        rel.parent()
            .and_then(|parent| subproject_ids.get(parent.as_str()).cloned())
    };

    let mut db_map: BTreeMap<String, DbDoc> = BTreeMap::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id, subproject_id, rel_path, blob_hash, title, tags_json, created_at, updated_at
             FROM documents
             ORDER BY rel_path ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(DbDoc {
                id: row.get(0)?,
                subproject_id: row.get(1)?,
                rel_path: row.get(2)?,
                blob_hash: row.get(3)?,
                title: row.get(4)?,
                tags_json: row.get(5)?,
                created_at: row.get(6)?,
                updated_at: row.get(7)?,
            })
        })?;
        for r in rows {
            let doc = r?;
            db_map.insert(doc.rel_path.clone(), doc);
        }
    }

    let now = utc_now_rfc3339();
    let mut stats = ReconcileStats::default();

    let mut added: Vec<&DiskDoc> = Vec::new();
    let mut deleted: BTreeMap<&str, &DbDoc> = BTreeMap::new();
    let mut existing: Vec<(&DiskDoc, &DbDoc)> = Vec::new();

    for (rel_str, disk) in &disk_map {
        match db_map.get(rel_str) {
            Some(db) => existing.push((disk, db)),
            None => added.push(disk),
        }
    }
    for (rel_str, db) in &db_map {
        if !disk_map.contains_key(rel_str) {
            deleted.insert(rel_str, db);
        }
    }

    // Rename detection: the frontmatter `id` also finds files that were edited while moving, and
    // identical content finds files without one.
    let mut renamed: Vec<(&DiskDoc, &DbDoc)> = Vec::new();
    for by_id in [true, false] {
        added.retain(|disk| {
            let matched = deleted.values().copied().find(|db| {
                if by_id {
                    disk.file_id.as_deref() == Some(db.id.as_str())
                } else {
                    disk.blob_hash == db.blob_hash
                }
            });
            if let Some(db) = matched {
                deleted.remove(db.rel_path.as_str());
                renamed.push((disk, db));
            }
            matched.is_none()
        });
    }

    for db in deleted.values() {
        tx.execute("DELETE FROM documents WHERE id = ?1", params![db.id])?;
        stats.deleted += 1;
    }

    let mut used_ids: HashSet<String> = existing
        .iter()
        .chain(&renamed)
        .map(|(_, db)| db.id.clone())
        .collect();

    let kept = existing
        .iter()
        .map(|pair| (pair, false))
        .chain(renamed.iter().map(|pair| (pair, true)));
    for ((disk, db), is_renamed) in kept {
        let id = resolve_id(disk.file_id.as_ref(), Some(&db.id), &mut used_ids);
        let subproject_id = subproject_id_of(&disk.rel_path);
        let created_at = disk.created_at.as_ref().unwrap_or(&db.created_at);
        let is_modified = db.blob_hash != disk.blob_hash;
        let updated_at = if is_modified {
            updated_at_after_outside_edit(disk.updated_at.as_deref(), &db.updated_at, &now)
        } else if is_renamed {
            now.clone()
        } else {
            db.updated_at.clone()
        };

        if is_renamed {
            stats.renamed += 1;
        } else if is_modified {
            stats.modified += 1;
        } else {
            stats.unchanged += 1;
        }

        let is_current = !is_renamed
            && !is_modified
            && db.id == id
            && db.subproject_id == subproject_id
            && db.title == disk.title
            && db.tags_json == disk.tags_json
            && &db.created_at == created_at;
        if is_current {
            continue;
        }
        tx.execute(
            "UPDATE documents
             SET id = ?1, subproject_id = ?2, rel_path = ?3, title = ?4, blob_hash = ?5,
                 tags_json = ?6, created_at = ?7, updated_at = ?8
             WHERE id = ?9",
            params![
                id,
                subproject_id,
                disk.rel_path.as_str(),
                disk.title,
                disk.blob_hash,
                disk.tags_json,
                created_at,
                updated_at,
                db.id
            ],
        )?;
    }

    for disk in added {
        let id = resolve_id(disk.file_id.as_ref(), None, &mut used_ids);
        let subproject_id = subproject_id_of(&disk.rel_path);
        tx.execute(
            "INSERT INTO documents (id, subproject_id, rel_path, title, blob_hash, tags_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                id,
                subproject_id,
                disk.rel_path.as_str(),
                disk.title,
                disk.blob_hash,
                disk.tags_json,
                disk.created_at.as_ref().unwrap_or(&now),
                disk.updated_at.as_ref().unwrap_or(&now)
            ],
        )?;
        stats.added += 1;
    }

    tx.commit()?;
    Ok(stats)
}
