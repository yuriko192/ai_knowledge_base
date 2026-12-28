//! Keyword search, semantic search, and how their results are combined.

use std::collections::{BTreeMap, HashMap};

use rusqlite::{Connection, params};
use serde::Serialize;

use crate::error::Result;

/// How many sections each search returns per project.
const CANDIDATES: usize = 100;
/// The constant of Reciprocal Rank Fusion.
const RRF_K: f64 = 60.0;
/// Marks the highlights of FTS5.
const OPEN: char = '\u{2}';
const CLOSE: char = '\u{3}';

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Fragment {
    pub text: String,
    pub highlight: bool,
}

/// The FTS5 queries for all words and for any of them. The text of the user never reaches the query
/// language of FTS5 outside of quotes.
pub fn fts_queries(input: &str) -> Option<(String, String)> {
    let input = input.replace('\0', " ");
    let mut terms: Vec<(String, bool)> = Vec::new();
    for (index, part) in input.split('"').enumerate() {
        if index % 2 == 1 {
            terms.push((part.to_string(), false));
        } else {
            terms.extend(part.split_whitespace().map(|word| (word.to_string(), true)));
        }
    }
    // The last word also matches the start of a word while the user still types it.
    let typing = !input.ends_with(|c: char| c.is_whitespace() || c == '"');
    let last = terms.len().checked_sub(1);
    let terms: Vec<String> = terms
        .into_iter()
        .enumerate()
        .filter(|(_, (term, _))| term.chars().any(char::is_alphanumeric))
        .map(|(index, (term, word))| {
            let prefix = if typing && word && Some(index) == last {
                "*"
            } else {
                ""
            };
            format!("\"{term}\"{prefix}")
        })
        .collect();
    (!terms.is_empty()).then(|| (terms.join(" "), terms.join(" OR ")))
}

#[derive(Debug, Clone)]
pub struct KeywordHit {
    pub id: i64,
    /// Lower is better.
    pub bm25: f64,
    /// Whether only some of the words are in the section.
    pub partial: bool,
}

/// `allowed` is a JSON array of document IDs.
pub fn keyword(
    conn: &Connection,
    all: &str,
    any: &str,
    allowed: Option<&str>,
    wanted: usize,
) -> Result<Vec<KeywordHit>> {
    let mut statement = conn.prepare(
        "SELECT c.id, bm25(chunks_fts, 8.0, 4.0, 4.0, 2.0, 1.0) AS score
         FROM chunks_fts
         JOIN chunks c ON c.id = chunks_fts.rowid
         JOIN documents d ON d.id = c.document_id
         WHERE chunks_fts MATCH ?1
           AND (?2 IS NULL OR d.id IN (SELECT value FROM json_each(?2)))
         ORDER BY score, c.id LIMIT ?3",
    )?;
    let mut search = |query: &str, partial: bool| -> Result<Vec<KeywordHit>> {
        let hits = statement
            .query_map(params![query, allowed, CANDIDATES], |row| {
                Ok(KeywordHit {
                    id: row.get(0)?,
                    bm25: row.get(1)?,
                    partial,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(hits)
    };
    let mut hits = search(all, false)?;
    if hits.len() < wanted && all != any {
        for hit in search(any, true)? {
            if hits.len() >= CANDIDATES {
                break;
            }
            if !hits.iter().any(|known| known.id == hit.id) {
                hits.push(hit);
            }
        }
    }
    Ok(hits)
}

/// The nearest sections with their similarity.
pub fn semantic(
    conn: &Connection,
    vector: &[u8],
    allowed: Option<&str>,
    minimum: Option<f64>,
) -> Result<Vec<(i64, f64)>> {
    let hits = conn
        .prepare(
            "SELECT chunk_id, distance FROM chunks_vec
             WHERE embedding MATCH ?1 AND k = ?3 AND chunk_id IN (
                 SELECT c.id FROM chunks c JOIN documents d ON d.id = c.document_id
                 WHERE ?2 IS NULL OR d.id IN (SELECT value FROM json_each(?2)))
             ORDER BY distance",
        )?
        .query_map(params![vector, allowed, CANDIDATES], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Option<f64>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(hits
        .into_iter()
        .filter_map(|(id, distance)| Some((id, 1.0 - distance?)))
        .filter(|(_, similarity)| minimum.is_none_or(|minimum| *similarity >= minimum))
        .collect())
}

fn fragments(marked: &str) -> Vec<Fragment> {
    let mut out = Vec::new();
    let mut highlight = false;
    for piece in marked.split_inclusive([OPEN, CLOSE]) {
        let text = piece.trim_end_matches([OPEN, CLOSE]);
        if !text.is_empty() {
            out.push(Fragment {
                text: text.to_string(),
                highlight,
            });
        }
        if piece.ends_with(OPEN) {
            highlight = true;
        } else if piece.ends_with(CLOSE) {
            highlight = false;
        }
    }
    out
}

/// The snippets of the sections in `ids` that match, with their highlights.
pub fn snippets(conn: &Connection, any: &str, ids: &[i64]) -> Result<HashMap<i64, Vec<Fragment>>> {
    let ids = serde_json::to_string(ids).unwrap_or_default();
    let rows = conn
        .prepare(
            "SELECT rowid, snippet(chunks_fts, 4, char(2), char(3), '…', 32) FROM chunks_fts
             WHERE chunks_fts MATCH ?1 AND rowid IN (SELECT value FROM json_each(?2))",
        )?
        .query_map(params![any, ids], |row| {
            Ok((row.get::<_, i64>(0)?, fragments(&row.get::<_, String>(1)?)))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    Ok(rows)
}

/// The start of a section, for a result that no word led to.
pub fn opening(content: &str) -> Vec<Fragment> {
    let mut text: String = content.chars().take(200).collect();
    if text.len() < content.len() {
        text.push('…');
    }
    if text.is_empty() {
        return Vec::new();
    }
    vec![Fragment {
        text,
        highlight: false,
    }]
}

/// A section, by the position of its project and its ID.
pub type Key = (usize, i64);

#[derive(Debug, Clone, Copy)]
pub struct Ranked {
    pub key: Key,
    pub score: f64,
    pub keyword: bool,
    pub semantic: bool,
}

/// Merges the lists of all projects before ranks are assigned, because ranking each project alone
/// would put the best result of an unrelated project at the top. Each model has its own list,
/// because their similarities cannot be compared.
pub fn fuse(
    mut keyword: Vec<(Key, KeywordHit)>,
    semantic: BTreeMap<String, Vec<(Key, f64)>>,
) -> Vec<Ranked> {
    keyword.sort_by(|(a_key, a), (b_key, b)| {
        a.partial
            .cmp(&b.partial)
            .then(a.bm25.total_cmp(&b.bm25))
            .then(a_key.cmp(b_key))
    });
    let mut ranked: HashMap<Key, Ranked> = HashMap::new();
    let mut order: Vec<Key> = Vec::new();
    let mut add = |key: Key, rank: usize, by_keyword: bool| {
        let entry = ranked.entry(key).or_insert_with(|| {
            order.push(key);
            Ranked {
                key,
                score: 0.0,
                keyword: false,
                semantic: false,
            }
        });
        entry.score += 1.0 / (RRF_K + rank as f64 + 1.0);
        entry.keyword |= by_keyword;
        entry.semantic |= !by_keyword;
    };
    for (rank, (key, _)) in keyword.into_iter().enumerate() {
        add(key, rank, true);
    }
    for mut list in semantic.into_values() {
        list.sort_by(|(a_key, a), (b_key, b)| b.total_cmp(a).then(a_key.cmp(b_key)));
        for (rank, (key, _)) in list.into_iter().enumerate() {
            add(key, rank, false);
        }
    }
    let mut out: Vec<Ranked> = order.iter().filter_map(|key| ranked.remove(key)).collect();
    // Stable, so equal scores keep the order of the keyword search.
    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_reach_fts5_only_inside_quotes() {
        for (input, all, any) in [
            ("foo bar", r#""foo" "bar"*"#, r#""foo" OR "bar"*"#),
            ("foo bar ", r#""foo" "bar""#, r#""foo" OR "bar""#),
            (
                r#"say "exact words" now"#,
                r#""say" "exact words" "now"*"#,
                r#""say" OR "exact words" OR "now"*"#,
            ),
            (r#"foo "bar""#, r#""foo" "bar""#, r#""foo" OR "bar""#),
            (r#""still open"#, r#""still open""#, r#""still open""#),
            ("foo ---", r#""foo""#, r#""foo""#),
            ("NEAR(a b)", r#""NEAR(a" "b)"*"#, r#""NEAR(a" OR "b)"*"#),
            ("a\0b", r#""a" "b"*"#, r#""a" OR "b"*"#),
        ] {
            let expected = Some((all.to_string(), any.to_string()));
            assert_eq!(fts_queries(input), expected, "{input}");
        }
        for input in ["", "  ", "---", "\"", "\"\"", "*", "( )"] {
            assert_eq!(fts_queries(input), None, "{input}");
        }
    }

    #[test]
    fn marks_become_fragments() {
        let fragment = |text: &str, highlight| Fragment {
            text: text.to_string(),
            highlight,
        };
        assert_eq!(
            fragments("a \u{2}b\u{3} c\u{2}d\u{3}"),
            [
                fragment("a ", false),
                fragment("b", true),
                fragment(" c", false),
                fragment("d", true),
            ]
        );
        assert!(fragments("").is_empty());

        assert_eq!(opening("short"), [fragment("short", false)]);
        let long = opening(&"é".repeat(201));
        assert_eq!(long, [fragment(&format!("{}…", "é".repeat(200)), false)]);
        assert!(opening("").is_empty());
    }

    fn hit(id: i64, bm25: f64, partial: bool) -> KeywordHit {
        KeywordHit { id, bm25, partial }
    }

    fn keys(ranked: &[Ranked]) -> Vec<Key> {
        ranked.iter().map(|r| r.key).collect()
    }

    #[test]
    fn keyword_results_of_all_projects_are_ranked_together() {
        let keyword = vec![
            ((0, 1), hit(1, -1.0, false)),
            ((0, 2), hit(2, -9.0, true)),
            ((1, 1), hit(1, -5.0, false)),
        ];
        let ranked = fuse(keyword, BTreeMap::new());
        assert_eq!(keys(&ranked), [(1, 1), (0, 1), (0, 2)]);
        assert!((ranked[0].score - 1.0 / 61.0).abs() < 1e-12);
        assert!(ranked.iter().all(|r| r.keyword && !r.semantic));
    }

    #[test]
    fn a_section_found_both_ways_comes_first() {
        let keyword = vec![((0, 1), hit(1, -9.0, false)), ((0, 2), hit(2, -1.0, false))];
        let semantic = BTreeMap::from([("m".to_string(), vec![((0, 3), 0.5), ((0, 2), 0.9)])]);
        let ranked = fuse(keyword, semantic);
        assert_eq!(keys(&ranked), [(0, 2), (0, 1), (0, 3)]);
        assert!(ranked[0].keyword && ranked[0].semantic);
        assert!((ranked[0].score - (1.0 / 62.0 + 1.0 / 61.0)).abs() < 1e-12);
        assert!(!ranked[2].keyword && ranked[2].semantic);
    }

    #[test]
    fn similarities_of_two_models_are_not_compared() {
        let semantic = BTreeMap::from([
            ("a".to_string(), vec![((0, 1), 0.9), ((0, 2), 0.8)]),
            ("b".to_string(), vec![((1, 1), 0.1)]),
        ]);
        let ranked = fuse(Vec::new(), semantic);
        assert_eq!(keys(&ranked), [(0, 1), (1, 1), (0, 2)]);
        assert_eq!(ranked[0].score, ranked[1].score);
    }
}
