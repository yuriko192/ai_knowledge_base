use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
};

use rusqlite::{Connection, TransactionBehavior, params};
use uuid::Uuid;

use crate::{
    db::utc_now_rfc3339,
    document::{compute_blob_hash, parse_frontmatter},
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
}

#[derive(Debug)]
struct DbDoc {
    id: String,
    subproject_id: Option<String>,
    rel_path: String,
    blob_hash: String,
    title: String,
    tags_json: String,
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
            });
        }
    }

    Ok(())
}

/// Reconciles live `.md` files on disk into the `documents` table,
/// detecting renames by matching BLAKE3 `blob_hash` (1-to-1 sorted greedy match)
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

    let mut db_map: BTreeMap<String, DbDoc> = BTreeMap::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id, subproject_id, rel_path, blob_hash, title, tags_json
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
    let mut deleted: Vec<&DbDoc> = Vec::new();

    for (rel_str, disk) in &disk_map {
        if let Some(db) = db_map.get(rel_str) {
            let expected_sp = disk.rel_path.parent().map(RelPath::into_string);
            if db.blob_hash == disk.blob_hash {
                if db.subproject_id != expected_sp
                    || db.title != disk.title
                    || db.tags_json != disk.tags_json
                {
                    tx.execute(
                        "UPDATE documents
                         SET subproject_id = ?1, title = ?2, tags_json = ?3, updated_at = ?4
                         WHERE id = ?5",
                        params![expected_sp, disk.title, disk.tags_json, now, db.id],
                    )?;
                }
                stats.unchanged += 1;
            } else {
                tx.execute(
                    "UPDATE documents
                     SET subproject_id = ?1, title = ?2, blob_hash = ?3, tags_json = ?4, updated_at = ?5
                     WHERE id = ?6",
                    params![
                        expected_sp,
                        disk.title,
                        disk.blob_hash,
                        disk.tags_json,
                        now,
                        db.id
                    ],
                )?;
                stats.modified += 1;
            }
        } else {
            added.push(disk);
        }
    }

    for (rel_str, db) in &db_map {
        if !disk_map.contains_key(rel_str) {
            deleted.push(db);
        }
    }

    // Rename detection: greedy 1-to-1 match sorted by path on identical blob_hash.
    let mut deleted_by_hash: HashMap<&str, Vec<&DbDoc>> = HashMap::new();
    for db in &deleted {
        deleted_by_hash
            .entry(db.blob_hash.as_str())
            .or_default()
            .push(*db);
    }
    // Reverse each vec so `.pop()` yields the lexicographically smallest path first.
    for list in deleted_by_hash.values_mut() {
        list.sort_by(|a, b| b.rel_path.cmp(&a.rel_path));
    }

    let mut matched_deleted_ids: HashSet<&str> = HashSet::new();
    let mut unmatched_added: Vec<&DiskDoc> = Vec::new();

    for disk in added {
        if let Some(candidates) = deleted_by_hash.get_mut(disk.blob_hash.as_str())
            && let Some(old_db) = candidates.pop()
        {
            let new_sp = disk.rel_path.parent().map(RelPath::into_string);
            tx.execute(
                "UPDATE documents
                 SET subproject_id = ?1, rel_path = ?2, title = ?3, tags_json = ?4, updated_at = ?5
                 WHERE id = ?6",
                params![
                    new_sp,
                    disk.rel_path.as_str(),
                    disk.title,
                    disk.tags_json,
                    now,
                    old_db.id
                ],
            )?;
            matched_deleted_ids.insert(old_db.id.as_str());
            stats.renamed += 1;
            continue;
        }
        unmatched_added.push(disk);
    }

    for disk in unmatched_added {
        let id = Uuid::new_v4().to_string();
        let sp = disk.rel_path.parent().map(RelPath::into_string);
        tx.execute(
            "INSERT INTO documents (id, subproject_id, rel_path, title, blob_hash, tags_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![
                id,
                sp,
                disk.rel_path.as_str(),
                disk.title,
                disk.blob_hash,
                disk.tags_json,
                now
            ],
        )?;
        stats.added += 1;
    }

    for db in deleted {
        if !matched_deleted_ids.contains(db.id.as_str()) {
            tx.execute("DELETE FROM documents WHERE id = ?1", params![db.id])?;
            stats.deleted += 1;
        }
    }

    tx.commit()?;
    Ok(stats)
}
