//! Content-addressed file contents. The newest version of a text is a full snapshot, and older
//! ones are stored as the difference to the next newer one.

use rusqlite::{Connection, OptionalExtension, params};

use crate::{
    db::utc_now_rfc3339,
    error::{EngineError, Result},
};

const ZSTD_LEVEL: i32 = 3;
/// A blob that this many diffs lead to stays a snapshot.
const KEYFRAME_AFTER: i64 = 20;
const MAX_CHAIN: usize = 100;

pub fn hash_bytes(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

struct Row {
    content_type: String,
    compression: String,
    storage_kind: String,
    base_hash: Option<String>,
    payload: Vec<u8>,
}

fn load(conn: &Connection, hash: &str) -> Result<Option<Row>> {
    Ok(conn
        .query_row(
            "SELECT content_type, compression, storage_kind, base_hash, payload
             FROM blobs WHERE blob_hash = ?1",
            [hash],
            |row| {
                Ok(Row {
                    content_type: row.get(0)?,
                    compression: row.get(1)?,
                    storage_kind: row.get(2)?,
                    base_hash: row.get(3)?,
                    payload: row.get(4)?,
                })
            },
        )
        .optional()?)
}

pub fn exists(conn: &Connection, hash: &str) -> Result<bool> {
    Ok(conn
        .query_row("SELECT 1 FROM blobs WHERE blob_hash = ?1", [hash], |_| {
            Ok(())
        })
        .optional()?
        .is_some())
}

/// The size of the content, without reading it.
pub fn size(conn: &Connection, hash: &str) -> Result<Option<u64>> {
    Ok(conn
        .query_row(
            "SELECT raw_size FROM blobs WHERE blob_hash = ?1",
            [hash],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .map(|size| size as u64))
}

fn damaged(hash: &str, reason: &str) -> EngineError {
    EngineError::BlobIntegrityError(format!("Stored version {hash} cannot be read: {reason}"))
}

fn unpack(hash: &str, row: &Row) -> Result<Vec<u8>> {
    match row.compression.as_str() {
        "none" => Ok(row.payload.clone()),
        "zstd" => zstd::decode_all(row.payload.as_slice())
            .map_err(|_| damaged(hash, "it cannot be decompressed")),
        _ => Err(damaged(hash, "unknown compression")),
    }
}

fn apply_diff(hash: &str, base: &[u8], diff: &[u8]) -> Result<Vec<u8>> {
    let base = std::str::from_utf8(base).map_err(|_| damaged(hash, "its base is not text"))?;
    let diff = std::str::from_utf8(diff).map_err(|_| damaged(hash, "its diff is not text"))?;
    let patch = diffy::Patch::from_str(diff).map_err(|_| damaged(hash, "its diff is invalid"))?;
    let text = diffy::apply(base, &patch).map_err(|_| damaged(hash, "its diff does not apply"))?;
    Ok(text.into_bytes())
}

/// Returns the content, and only if it has the expected hash.
pub fn read(conn: &Connection, hash: &str) -> Result<Vec<u8>> {
    let mut chain = Vec::new();
    let mut current = hash.to_string();
    let mut content = loop {
        if chain.len() > MAX_CHAIN {
            return Err(damaged(hash, "too many steps"));
        }
        let row = load(conn, &current)?.ok_or_else(|| damaged(hash, "it is missing"))?;
        if row.storage_kind == "snapshot" {
            break unpack(hash, &row)?;
        }
        current = row
            .base_hash
            .clone()
            .ok_or_else(|| damaged(hash, "its base is missing"))?;
        chain.push(row);
    };
    for row in chain.iter().rev() {
        content = apply_diff(hash, &content, &unpack(hash, row)?)?;
    }
    if hash_bytes(&content) != hash {
        return Err(damaged(hash, "its content does not match its hash"));
    }
    Ok(content)
}

pub fn read_text(conn: &Connection, hash: &str) -> Result<String> {
    String::from_utf8(read(conn, hash)?).map_err(|_| damaged(hash, "it is not text"))
}

fn insert(
    conn: &Connection,
    hash: &str,
    content_type: &str,
    compress: bool,
    bytes: &[u8],
) -> Result<()> {
    let (compression, payload) = if compress {
        ("zstd", zstd::encode_all(bytes, ZSTD_LEVEL)?)
    } else {
        ("none", bytes.to_vec())
    };
    conn.execute(
        "INSERT INTO blobs (blob_hash, content_type, compression, storage_kind, base_hash,
                            payload, raw_size, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'snapshot', NULL, ?4, ?5, ?6, ?6)",
        params![
            hash,
            content_type,
            compression,
            payload,
            bytes.len() as i64,
            utc_now_rfc3339()
        ],
    )?;
    Ok(())
}

/// The number of diffs on the longest path that leads to a blob.
fn diffs_leading_to(conn: &Connection, hash: &str) -> Result<i64> {
    Ok(conn.query_row(
        "WITH RECURSIVE chain(h, depth) AS (
             SELECT blob_hash, 1 FROM blobs WHERE base_hash = ?1
             UNION ALL
             SELECT b.blob_hash, c.depth + 1 FROM blobs b JOIN chain c ON b.base_hash = c.h
             WHERE c.depth <= ?2
         )
         SELECT COALESCE(MAX(depth), 0) FROM chain",
        params![hash, KEYFRAME_AFTER],
        |row| row.get(0),
    )?)
}

fn convert_to_diff(conn: &Connection, old: &str, new: &str, new_text: &str) -> Result<()> {
    let Some(row) = load(conn, old)? else {
        return Ok(());
    };
    if row.content_type != "text"
        || row.storage_kind != "snapshot"
        || diffs_leading_to(conn, old)? >= KEYFRAME_AFTER
    {
        return Ok(());
    }
    // A damaged old snapshot is left as it is.
    let Ok(old_bytes) = unpack(old, &row) else {
        return Ok(());
    };
    let Ok(old_text) = std::str::from_utf8(&old_bytes) else {
        return Ok(());
    };
    let diff = diffy::create_patch(new_text, old_text).to_string();
    match apply_diff(old, new_text.as_bytes(), diff.as_bytes()) {
        Ok(restored) if hash_bytes(&restored) == old => {}
        _ => return Ok(()),
    }
    let packed = zstd::encode_all(diff.as_bytes(), ZSTD_LEVEL)?;
    if packed.len() >= row.payload.len() {
        return Ok(());
    }
    conn.execute(
        "UPDATE blobs SET storage_kind = 'reverse_diff', base_hash = ?1, compression = 'zstd',
                          payload = ?2, updated_at = ?3
         WHERE blob_hash = ?4",
        params![new, packed, utc_now_rfc3339(), old],
    )?;
    Ok(())
}

/// Stores a text. `replaces` is converted to a diff only if the new text was not stored before,
/// because two blobs that are diffs of each other would both be lost.
pub fn put_text(conn: &Connection, text: &str, replaces: Option<&str>) -> Result<String> {
    let hash = hash_bytes(text.as_bytes());
    if exists(conn, &hash)? {
        return Ok(hash);
    }
    insert(conn, &hash, "text", true, text.as_bytes())?;
    if let Some(old) = replaces
        && old != hash
    {
        convert_to_diff(conn, old, &hash, text)?;
    }
    Ok(hash)
}

/// Formats that are compressed already.
fn is_compressed_format(bytes: &[u8]) -> bool {
    const MAGIC: [&[u8]; 6] = [
        b"\x89PNG",
        b"\xff\xd8\xff",
        b"GIF8",
        b"PK\x03\x04",
        b"%PDF",
        b"RIFF",
    ];
    MAGIC.iter().any(|magic| bytes.starts_with(magic))
        && (!bytes.starts_with(b"RIFF") || bytes.get(8..12) == Some(b"WEBP"))
}

/// Stores the bytes of an attachment, always as a snapshot.
pub fn put_file(conn: &Connection, bytes: &[u8]) -> Result<String> {
    let hash = hash_bytes(bytes);
    if !exists(conn, &hash)? {
        insert(conn, &hash, "binary", !is_compressed_format(bytes), bytes)?;
    }
    Ok(hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_project_db;

    fn database() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let conn = open_project_db(dir.path()).unwrap();
        (dir, conn)
    }

    /// Long enough that a diff is smaller than a snapshot.
    fn document(version: usize) -> String {
        let lines: String = (0..200)
            .map(|line| format!("Line {line} with the value {}\n", line * 7919 % 1000))
            .collect();
        format!("Version {version}\n{lines}")
    }

    fn kind(conn: &Connection, hash: &str) -> String {
        load(conn, hash).unwrap().unwrap().storage_kind
    }

    #[test]
    fn every_version_stays_readable_and_the_newest_is_a_snapshot() {
        let (_dir, conn) = database();
        let mut hashes: Vec<String> = Vec::new();
        for version in 0..50 {
            let replaced = hashes.last().map(String::as_str);
            hashes.push(put_text(&conn, &document(version), replaced).unwrap());
        }
        for (version, hash) in hashes.iter().enumerate() {
            assert_eq!(read_text(&conn, hash).unwrap(), document(version));
            assert!(diffs_leading_to(&conn, hash).unwrap() <= KEYFRAME_AFTER);
        }
        assert_eq!(kind(&conn, &hashes[49]), "snapshot");
        let snapshots = hashes
            .iter()
            .filter(|hash| kind(&conn, hash) == "snapshot")
            .count();
        assert_eq!(snapshots, 3, "the newest version and two keyframes");
    }

    #[test]
    fn going_back_to_an_old_text_never_makes_two_diffs_of_each_other() {
        let (_dir, conn) = database();
        let (a, b) = (document(1), document(2));
        let mut current = put_text(&conn, &a, None).unwrap();
        for text in [&b, &a, &b, &a] {
            current = put_text(&conn, text, Some(&current)).unwrap();
            for text in [&a, &b] {
                let hash = hash_bytes(text.as_bytes());
                if exists(&conn, &hash).unwrap() {
                    assert_eq!(&read_text(&conn, &hash).unwrap(), text);
                }
            }
        }
    }

    #[test]
    fn unusual_texts_are_restored_exactly() {
        let (_dir, conn) = database();
        let base = document(0);
        let texts = [
            base.clone(),
            base.replace('\n', "\r\n"),
            base.replacen('\n', "\r\n", 50),
            base.trim_end().to_string(),
            String::new(),
            format!("--- original\n+++ modified\n@@ -1,1 +1,1 @@\n-a\n+b\n{base}"),
            format!("{base}\\ No newline at end of file"),
            format!("😀 é\u{2028}\n{base}"),
        ];
        let mut previous: Option<String> = None;
        for text in &texts {
            previous = Some(put_text(&conn, text, previous.as_deref()).unwrap());
        }
        for text in &texts {
            assert_eq!(
                &read_text(&conn, &hash_bytes(text.as_bytes())).unwrap(),
                text
            );
        }
    }

    #[test]
    fn a_damaged_or_missing_blob_is_never_returned() {
        let (_dir, conn) = database();
        let old = put_text(&conn, &document(1), None).unwrap();
        let new = put_text(&conn, &document(2), Some(&old)).unwrap();
        assert_eq!(kind(&conn, &old), "reverse_diff");
        let other = zstd::encode_all("other".as_bytes(), ZSTD_LEVEL).unwrap();
        for payload in [other, b"garbage".to_vec()] {
            conn.execute(
                "UPDATE blobs SET payload = ?1 WHERE blob_hash = ?2",
                params![payload, new],
            )
            .unwrap();
            // The older version depends on the damaged one.
            for hash in [&new, &old] {
                assert!(matches!(
                    read(&conn, hash),
                    Err(EngineError::BlobIntegrityError(_))
                ));
            }
        }
        conn.execute("DELETE FROM blobs WHERE blob_hash = ?1", [&new])
            .unwrap();
        for hash in [new.as_str(), old.as_str(), "unknown"] {
            assert!(matches!(
                read(&conn, hash),
                Err(EngineError::BlobIntegrityError(_))
            ));
        }
    }

    #[test]
    fn a_circle_of_diffs_ends_with_an_error() {
        let (_dir, conn) = database();
        let old = put_text(&conn, &document(1), None).unwrap();
        let new = put_text(&conn, &document(2), Some(&old)).unwrap();
        conn.execute(
            "UPDATE blobs SET storage_kind = 'reverse_diff', base_hash = ?1 WHERE blob_hash = ?2",
            [&old, &new],
        )
        .unwrap();
        assert!(matches!(
            read(&conn, &new),
            Err(EngineError::BlobIntegrityError(_))
        ));
    }

    #[test]
    fn files_are_snapshots_and_compressed_formats_are_stored_as_they_are() {
        let (_dir, conn) = database();
        let webp = b"RIFF\x00\x00\x00\x00WEBPdata";
        let wav = b"RIFF\x00\x00\x00\x00WAVEdata";
        for (bytes, compression) in [
            (b"\x89PNG data".as_slice(), "none"),
            (b"\xff\xd8\xff data", "none"),
            (b"GIF89a", "none"),
            (b"PK\x03\x04", "none"),
            (b"%PDF-1.7", "none"),
            (webp, "none"),
            (wav, "zstd"),
            (b"<svg/>", "zstd"),
            (b"", "zstd"),
        ] {
            let hash = put_file(&conn, bytes).unwrap();
            let row = load(&conn, &hash).unwrap().unwrap();
            assert_eq!(
                (
                    row.content_type.as_str(),
                    row.storage_kind.as_str(),
                    row.compression.as_str()
                ),
                ("binary", "snapshot", compression)
            );
            assert_eq!(read(&conn, &hash).unwrap(), bytes);
        }
    }
}
