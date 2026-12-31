//! Commits, `HEAD`, and the history of the project and of one document.

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde::{Deserialize, Serialize};

use crate::{
    db::utc_now_rfc3339,
    error::{EngineError, Result},
    history::{blobs::hash_bytes, trees},
    path::RESERVED_ASSETS_DIR,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorType {
    User,
    Agent,
    Sync,
    ExternalFs,
}

impl AuthorType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Agent => "agent",
            Self::Sync => "sync",
            Self::ExternalFs => "external_fs",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CommitInfo {
    pub author_type: AuthorType,
    pub author_name: String,
    /// An empty summary is made from the changes.
    pub summary: String,
}

impl CommitInfo {
    pub fn user(summary: impl Into<String>) -> Self {
        Self {
            author_type: AuthorType::User,
            author_name: "user".to_string(),
            summary: summary.into(),
        }
    }

    pub fn agent(name: impl Into<String>, summary: impl Into<String>) -> Self {
        Self {
            author_type: AuthorType::Agent,
            author_name: name.into(),
            summary: summary.into(),
        }
    }

    pub fn sync(summary: impl Into<String>) -> Self {
        Self {
            author_type: AuthorType::Sync,
            author_name: "confluence".to_string(),
            summary: summary.into(),
        }
    }

    pub fn external() -> Self {
        Self {
            author_type: AuthorType::ExternalFs,
            author_name: "filesystem".to_string(),
            summary: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Commit {
    pub hash: String,
    pub parents: Vec<String>,
    pub root_tree: String,
    pub author_type: String,
    pub author_name: String,
    pub summary: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CommitChange {
    pub document_id: Option<String>,
    pub path: String,
    pub old_path: Option<String>,
    pub old_blob_hash: Option<String>,
    pub new_blob_hash: Option<String>,
    pub change_kind: String,
}

/// The fields of a commit that its hash is made of, in this order.
#[derive(Serialize)]
struct Hashed<'a> {
    parents: &'a [String],
    root_tree: &'a str,
    author_type: &'a str,
    author_name: &'a str,
    summary: &'a str,
    created_at: &'a str,
}

pub fn commit_hash(commit: &Commit) -> String {
    let hashed = Hashed {
        parents: &commit.parents,
        root_tree: &commit.root_tree,
        author_type: &commit.author_type,
        author_name: &commit.author_name,
        summary: &commit.summary,
        created_at: &commit.created_at,
    };
    hash_bytes(&serde_json::to_vec(&hashed).unwrap_or_default())
}

pub fn head(conn: &Connection) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT commit_hash FROM refs WHERE name = 'HEAD'",
            [],
            |row| row.get(0),
        )
        .optional()?)
}

const COLUMNS: &str = "c.commit_hash, c.parent_hashes_json, c.root_tree_hash, c.author_type,
                       c.author_name, c.summary, c.created_at";

fn row_to_commit(row: &Row<'_>) -> rusqlite::Result<Commit> {
    let parents: String = row.get(1)?;
    Ok(Commit {
        hash: row.get(0)?,
        parents: serde_json::from_str(&parents).unwrap_or_default(),
        root_tree: row.get(2)?,
        author_type: row.get(3)?,
        author_name: row.get(4)?,
        summary: row.get(5)?,
        created_at: row.get(6)?,
    })
}

pub fn find_commit(conn: &Connection, hash: &str) -> Result<Option<Commit>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM commits c WHERE c.commit_hash = ?1"),
            [hash],
            row_to_commit,
        )
        .optional()?)
}

pub fn get_commit(conn: &Connection, hash: &str) -> Result<Commit> {
    find_commit(conn, hash)?.ok_or_else(|| EngineError::CommitNotFound(hash.to_string()))
}

pub fn head_commit(conn: &Connection) -> Result<Option<Commit>> {
    match head(conn)? {
        Some(hash) => find_commit(conn, &hash),
        None => Ok(None),
    }
}

fn row_to_change(row: &Row<'_>) -> rusqlite::Result<CommitChange> {
    Ok(CommitChange {
        document_id: row.get(0)?,
        path: row.get(1)?,
        old_path: row.get(2)?,
        old_blob_hash: row.get(3)?,
        new_blob_hash: row.get(4)?,
        change_kind: row.get(5)?,
    })
}

const CHANGE_COLUMNS: &str =
    "document_id, path, old_path, old_blob_hash, new_blob_hash, change_kind";

pub fn changes_of(conn: &Connection, hash: &str) -> Result<Vec<CommitChange>> {
    let rows = conn
        .prepare(&format!(
            "SELECT {CHANGE_COLUMNS} FROM commit_changes WHERE commit_hash = ?1 ORDER BY path"
        ))?
        .query_map([hash], row_to_change)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The ID and content of the document that the newest change of `path` deleted.
pub fn deleted_at(conn: &Connection, path: &str) -> Result<Option<(String, String)>> {
    let newest = conn
        .query_row(
            "SELECT cc.document_id, cc.old_blob_hash, cc.change_kind FROM commit_changes cc
             JOIN commits c ON c.commit_hash = cc.commit_hash
             WHERE cc.path = ?1 ORDER BY c.rowid DESC LIMIT 1",
            [path],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    Ok(match newest {
        Some((Some(id), Some(hash), kind)) if kind == "deleted" => Some((id, hash)),
        _ => None,
    })
}

/// The IDs of the live documents by path.
pub fn document_ids(conn: &Connection) -> Result<BTreeMap<String, String>> {
    let ids = conn
        .prepare("SELECT rel_path, id FROM documents")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

/// The live documents and attachments as the rows describe them.
fn live_files(conn: &Connection) -> Result<trees::Files> {
    let files = conn
        .prepare(
            "SELECT rel_path, blob_hash FROM documents
             UNION ALL
             SELECT rel_path, blob_hash FROM attachments WHERE draft_id IS NULL",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(files)
}

fn is_asset(path: &str) -> bool {
    path.strip_prefix(RESERVED_ASSETS_DIR)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Turns the differences between two trees into one row per changed document or attachment.
fn changes_between(
    conn: &Connection,
    diffs: &[trees::FileDiff],
    old_ids: &BTreeMap<String, String>,
    new_ids: &BTreeMap<String, String>,
) -> Result<Vec<CommitChange>> {
    let id_of_old = |path: &str| -> Result<Option<String>> {
        if is_asset(path) {
            return Ok(None);
        }
        if let Some(id) = old_ids.get(path) {
            return Ok(Some(id.clone()));
        }
        Ok(conn
            .query_row(
                "SELECT cc.document_id FROM commit_changes cc
                 JOIN commits c ON c.commit_hash = cc.commit_hash
                 WHERE cc.path = ?1 ORDER BY c.rowid DESC LIMIT 1",
                [path],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    };

    // Documents that left a path, by ID.
    let mut gone: HashMap<String, (String, String)> = HashMap::new();
    let mut old_at: BTreeMap<&str, (Option<String>, &str)> = BTreeMap::new();
    for diff in diffs {
        if let Some(old) = &diff.old {
            let id = id_of_old(&diff.path)?;
            if let Some(id) = &id {
                gone.insert(id.clone(), (diff.path.clone(), old.clone()));
            }
            old_at.insert(&diff.path, (id, old));
        }
    }
    let mut out = Vec::new();
    let mut matched_paths = HashSet::new();
    for diff in diffs {
        let Some(new) = &diff.new else { continue };
        let id = if is_asset(&diff.path) {
            None
        } else {
            new_ids.get(&diff.path).cloned()
        };
        let before = id.as_ref().and_then(|id| gone.remove(id));
        let (old_path, old_hash, kind) = match before {
            Some((path, hash)) if path == diff.path => (None, Some(hash), "modified"),
            Some((path, hash)) => (Some(path), Some(hash), "renamed"),
            None => match old_at.get(diff.path.as_str()) {
                Some((None, hash)) => (None, Some(hash.to_string()), "modified"),
                _ => (None, None, "added"),
            },
        };
        matched_paths.insert(old_path.clone().unwrap_or_else(|| diff.path.clone()));
        out.push(CommitChange {
            document_id: id,
            path: diff.path.clone(),
            old_path,
            old_blob_hash: old_hash,
            new_blob_hash: Some(new.clone()),
            change_kind: kind.to_string(),
        });
    }
    let taken: HashSet<String> = out.iter().map(|c| c.path.clone()).collect();
    for (path, (id, hash)) in old_at {
        let still_there = match &id {
            Some(id) => gone.contains_key(id),
            None => !matched_paths.contains(path),
        };
        // A path holds one row, and the document that is there now wins.
        if still_there && !taken.contains(path) {
            out.push(CommitChange {
                document_id: id,
                path: path.to_string(),
                old_path: None,
                old_blob_hash: Some(hash.to_string()),
                new_blob_hash: None,
                change_kind: "deleted".to_string(),
            });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn summarize(info: &CommitInfo, changes: &[CommitChange]) -> String {
    if !info.summary.is_empty() {
        return info.summary.clone();
    }
    let outside = if info.author_type == AuthorType::ExternalFs {
        " outside the app"
    } else {
        ""
    };
    match changes {
        [change] => {
            let name = file_name(&change.path);
            match change.change_kind.as_str() {
                "added" => format!("Add {name}{outside}"),
                "deleted" => format!("Delete {name}{outside}"),
                "renamed" => {
                    let old = file_name(change.old_path.as_deref().unwrap_or_default());
                    if old == name {
                        format!("Move {name}{outside}")
                    } else {
                        format!("Rename {old} to {name}{outside}")
                    }
                }
                _ => format!("Edit {name}{outside}"),
            }
        }
        _ => format!("{} files changed{outside}", changes.len()),
    }
}

/// Commits the current rows if they differ from `HEAD`. `old_ids` are the document IDs by path
/// from before the change. The caller holds a transaction.
pub fn record(
    conn: &Connection,
    info: &CommitInfo,
    old_ids: &BTreeMap<String, String>,
) -> Result<Option<Commit>> {
    let parent = head_commit(conn)?;
    let root_tree = trees::write(conn, &live_files(conn)?)?;
    if parent.as_ref().is_some_and(|p| p.root_tree == root_tree) {
        return Ok(None);
    }
    // A parent tree that cannot be read must not stop new versions.
    let diffs = trees::diff(
        conn,
        parent.as_ref().map(|p| p.root_tree.as_str()),
        Some(&root_tree),
    )
    .or_else(|err| match err {
        EngineError::BlobIntegrityError(_) => trees::diff(conn, None, Some(&root_tree)),
        other => Err(other),
    })?;
    let changes = changes_between(conn, &diffs, old_ids, &document_ids(conn)?)?;

    let first = parent.is_none();
    let mut info = info.clone();
    if first && info.author_type == AuthorType::ExternalFs {
        info.summary = "Initial import".to_string();
    }
    let now = utc_now_rfc3339();
    let mut commit = Commit {
        hash: String::new(),
        parents: parent.map(|p| p.hash).into_iter().collect(),
        root_tree,
        author_type: info.author_type.as_str().to_string(),
        author_name: info.author_name.clone(),
        summary: summarize(&info, &changes),
        created_at: now,
    };
    commit.hash = commit_hash(&commit);
    conn.execute(
        "INSERT OR IGNORE INTO commits (commit_hash, parent_hashes_json, root_tree_hash,
             author_type, author_name, summary, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
        params![
            commit.hash,
            serde_json::to_string(&commit.parents).unwrap_or_else(|_| "[]".to_string()),
            commit.root_tree,
            commit.author_type,
            commit.author_name,
            commit.summary,
            commit.created_at
        ],
    )?;
    for change in &changes {
        conn.execute(
            "INSERT OR REPLACE INTO commit_changes (commit_hash, document_id, path, old_path,
                 old_blob_hash, new_blob_hash, change_kind, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            params![
                commit.hash,
                change.document_id,
                change.path,
                change.old_path,
                change.old_blob_hash,
                change.new_blob_hash,
                change.change_kind,
                commit.created_at
            ],
        )?;
    }
    conn.execute(
        "INSERT INTO refs (name, commit_hash, created_at, updated_at)
         VALUES ('HEAD', ?1, ?2, ?2)
         ON CONFLICT(name) DO UPDATE SET commit_hash = excluded.commit_hash,
                                         updated_at = excluded.updated_at",
        params![commit.hash, commit.created_at],
    )?;
    Ok(Some(commit))
}

#[derive(Debug, Clone, Default)]
pub struct CommitFilter {
    /// A folder path. Matches files inside it, including ones that were moved out.
    pub folder: Option<String>,
    pub author: Option<String>,
    pub document_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CommitPage {
    pub commits: Vec<Commit>,
    pub next_cursor: Option<String>,
}

/// Newest first. The cursor is the last commit of the previous page.
pub fn list_commits(
    conn: &Connection,
    filter: &CommitFilter,
    limit: usize,
    cursor: Option<&str>,
) -> Result<CommitPage> {
    let limit = limit.clamp(1, 200);
    let mut sql = format!("SELECT {COLUMNS} FROM commits c WHERE 1 = 1");
    let mut values: Vec<String> = Vec::new();
    if let Some(folder) = filter.folder.as_deref().filter(|f| !f.is_empty()) {
        values.push(format!("{folder}/"));
        let n = values.len();
        sql.push_str(&format!(
            " AND EXISTS (SELECT 1 FROM commit_changes cc WHERE cc.commit_hash = c.commit_hash
              AND (substr(cc.path, 1, length(?{n})) = ?{n}
                   OR substr(cc.old_path, 1, length(?{n})) = ?{n}))"
        ));
    }
    if let Some(author) = filter.author.as_deref().filter(|a| !a.is_empty()) {
        values.push(author.to_string());
        sql.push_str(&format!(" AND c.author_type = ?{}", values.len()));
    }
    if let Some(id) = &filter.document_id {
        values.push(id.clone());
        sql.push_str(&format!(
            " AND c.commit_hash IN (SELECT commit_hash FROM commit_changes
              WHERE document_id = ?{})",
            values.len()
        ));
    }
    if let Some(cursor) = cursor.filter(|c| !c.is_empty()) {
        get_commit(conn, cursor)?;
        values.push(cursor.to_string());
        sql.push_str(&format!(
            " AND c.rowid < (SELECT rowid FROM commits WHERE commit_hash = ?{})",
            values.len()
        ));
    }
    sql.push_str(&format!(" ORDER BY c.rowid DESC LIMIT {}", limit + 1));
    let mut commits = conn
        .prepare(&sql)?
        .query_map(params_from_iter(values), row_to_commit)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next_cursor = (commits.len() > limit).then(|| {
        commits.truncate(limit);
        commits.last().map(|c| c.hash.clone()).unwrap_or_default()
    });
    Ok(CommitPage {
        commits,
        next_cursor,
    })
}

/// Whether `older` was committed before `newer`. False for the same commit.
pub fn is_older(conn: &Connection, older: &str, newer: &str) -> Result<bool> {
    get_commit(conn, older)?;
    get_commit(conn, newer)?;
    Ok(conn.query_row(
        "SELECT (SELECT rowid FROM commits WHERE commit_hash = ?1)
              < (SELECT rowid FROM commits WHERE commit_hash = ?2)",
        [older, newer],
        |row| row.get(0),
    )?)
}

/// The commit and its ancestors, newest first. Stops where history was lost.
pub fn ancestors(conn: &Connection, hash: &str) -> Result<Vec<Commit>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut next = Some(hash.to_string());
    while let Some(hash) = next.take() {
        if !seen.insert(hash.clone()) {
            break;
        }
        let Some(commit) = find_commit(conn, &hash)? else {
            break;
        };
        next = commit.parents.first().cloned();
        out.push(commit);
    }
    Ok(out)
}

/// Whether a parent of some commit is missing, which only a database repair causes.
pub fn has_lost_history(conn: &Connection) -> Result<bool> {
    let Some(head) = head(conn)? else {
        return Ok(false);
    };
    Ok(ancestors(conn, &head)?
        .last()
        .is_some_and(|oldest| !oldest.parents.is_empty()))
}

/// One version of a document.
#[derive(Debug, Clone, Serialize)]
pub struct Version {
    pub path: String,
    pub blob_hash: String,
}

/// The document as it was at a commit. For a commit that deleted it, the last version before.
pub fn version_at(conn: &Connection, document_id: &str, hash: &str) -> Result<Version> {
    get_commit(conn, hash)?;
    for commit in ancestors(conn, hash)? {
        let change = changes_of(conn, &commit.hash)?
            .into_iter()
            .find(|c| c.document_id.as_deref() == Some(document_id));
        if let Some(change) = change
            && let Some(blob_hash) = change.new_blob_hash.or(change.old_blob_hash)
        {
            return Ok(Version {
                path: change.path,
                blob_hash,
            });
        }
    }
    Err(EngineError::DocumentNotFound(document_id.to_string()))
}

/// The IDs of the documents at these paths at a commit.
pub fn ids_at(conn: &Connection, hash: &str, paths: &[&str]) -> Result<BTreeMap<String, String>> {
    let mut wanted: HashSet<&str> = paths.iter().copied().collect();
    let mut out = BTreeMap::new();
    for commit in ancestors(conn, hash)? {
        if wanted.is_empty() {
            break;
        }
        for change in changes_of(conn, &commit.hash)? {
            if wanted.remove(change.path.as_str())
                && let Some(id) = change.document_id
            {
                out.insert(change.path, id);
            }
        }
    }
    Ok(out)
}
