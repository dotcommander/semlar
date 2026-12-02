//! Bounded file-first candidates for the optional hybrid file pass.
//!
//! Scores are floors for the caller to merge with `max`, never additive boosts.
//! The ordinary lexical/dense candidate union remains the caller's responsibility.
use crate::store;
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const TERMS: usize = 12;
const POSTINGS: usize = 192;
const LOCAL_PASSAGES: usize = 48;
const DECLARATIONS: usize = 8;
const PER_FILE: usize = 4;
const STOP: &[&str] = &[
    "a",
    "an",
    "and",
    "are",
    "as",
    "at",
    "be",
    "by",
    "can",
    "code",
    "do",
    "does",
    "find",
    "for",
    "from",
    "function",
    "how",
    "implementation",
    "in",
    "into",
    "is",
    "it",
    "method",
    "of",
    "on",
    "or",
    "show",
    "that",
    "the",
    "their",
    "this",
    "to",
    "what",
    "when",
    "where",
    "which",
    "with",
];

fn words(text: &str) -> BTreeSet<String> {
    store::identifier_words(text)
        .split_whitespace()
        .map(|s| {
            if s.len() > 4 && !s.ends_with("ss") {
                s.strip_suffix('s').unwrap_or(s).to_owned()
            } else {
                s.to_owned()
            }
        })
        .collect()
}

fn quoted(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

#[derive(Default)]
struct FileEvidence {
    terms: BTreeSet<usize>,
}

struct Passage {
    id: i64,
    symbol: String,
    declaration_line: usize,
    signature: String,
    text: String,
    declares: bool,
}

fn passage(row: &rusqlite::Row<'_>) -> rusqlite::Result<Passage> {
    Ok(Passage {
        id: row.get(0)?,
        symbol: row.get(1)?,
        signature: row.get(2)?,
        text: row.get(3)?,
        declares: row.get(4)?,
        declaration_line: row.get(5)?,
    })
}

/// At most eight passage IDs from at most two independently retrieved files.
/// `kinds` is the validated code/test/note selection; empty means all kinds.
/// Every SQL selection applies it before its candidate limit.
///
/// Rarity is estimated from bounded FTS samples, not a corpus-wide count. Work
/// is capped at twelve posting probes, two local probes and sixteen declaration
/// lookups. FTS rank ordering uses SQLite's built-in rank optimization.
pub(crate) fn candidates(db: &Connection, query: &str, kinds: &[&str]) -> Result<Vec<(i64, f64)>> {
    let terms: Vec<_> = words(query)
        .into_iter()
        .filter(|s| s.len() > 2 && !STOP.contains(&s.as_str()))
        .take(TERMS)
        .collect();
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let kinds = serde_json::to_string(kinds)?;
    let mut files = BTreeMap::<String, FileEvidence>::new();
    let mut weights = Vec::new();
    let mut probe = db.prepare_cached(
        "SELECT p.path FROM passage_fts JOIN passages p ON p.id=passage_fts.rowid
         WHERE passage_fts MATCH ?1
           AND (?2='[]' OR p.kind IN (SELECT value FROM json_each(?2)))
         ORDER BY rank LIMIT ?3",
    )?;
    for (i, term) in terms.iter().enumerate() {
        // Prefix matching also admits the ordinary plural retained by FTS's
        // unicode tokenizer; it never turns user text into an FTS operator.
        let matched: BTreeSet<String> = probe
            .query_map(
                params![format!("{}*", quoted(term)), kinds, POSTINGS],
                |r| r.get(0),
            )?
            .collect::<rusqlite::Result<_>>()?;
        weights.push((1.0 + POSTINGS as f64 / matched.len().max(1) as f64).ln());
        for path in matched {
            files.entry(path).or_default().terms.insert(i);
        }
    }
    let total: f64 = weights.iter().sum();
    let coverage = |field: &str| {
        let field = words(field);
        terms
            .iter()
            .zip(&weights)
            .filter(|(term, _)| field.iter().any(|w| w.starts_with(term.as_str())))
            .map(|(_, weight)| weight)
            .sum::<f64>()
            / total
    };
    let mut ranked: Vec<_> = files
        .into_iter()
        .map(|(path, evidence)| {
            let union = evidence.terms.iter().map(|i| weights[*i]).sum::<f64>() / total;
            let filename = Path::new(&path)
                .file_stem()
                .and_then(|s| s.to_str())
                .map_or(0.0, &coverage);
            let quality = 0.82 * union + 0.18 * filename;
            (path, quality, union)
        })
        // A file with only a small fraction of the question cannot acquire a
        // high score merely because a rare word appears in a sibling.
        .filter(|(_, _, union)| *union >= 0.4)
        .collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    let expression = terms
        .iter()
        .map(|s| format!("{}*", quoted(s)))
        .collect::<Vec<_>>()
        .join(" OR ");
    let mut local = db.prepare_cached(
        "SELECT p.id,p.symbol,p.signature,p.text,
                p.declaration_line BETWEEN p.start_line AND p.end_line, p.declaration_line
         FROM passage_fts JOIN passages p ON p.id=passage_fts.rowid
         WHERE passage_fts MATCH ?1 AND p.path=?2
           AND (?3='[]' OR p.kind IN (SELECT value FROM json_each(?3)))
         ORDER BY rank LIMIT ?4",
    )?;
    let mut declaration = db.prepare_cached(
        "SELECT id,symbol,signature,text,1,declaration_line FROM passages
         WHERE path=?1 AND symbol=?2 AND declaration_line=?4 AND declaration_line BETWEEN start_line AND end_line
           AND (?3='[]' OR kind IN (SELECT value FROM json_each(?3)))
         ORDER BY start_line,id LIMIT 1",
    )?;
    let query_words = words(query);
    let operation = operation(&query_words);
    let mut result = Vec::new();
    for (path, file_quality, _) in ranked.into_iter().take(2) {
        let mut passages: Vec<_> = local
            .query_map(params![expression, path, kinds, LOCAL_PASSAGES], passage)?
            .collect::<rusqlite::Result<_>>()?;
        let mut symbols = BTreeSet::new();
        let mut declarations = Vec::new();
        for p in &passages {
            if !p.declares
                && p.declaration_line > 0
                && !p.symbol.is_empty()
                && symbols.insert((&p.symbol, p.declaration_line))
            {
                if let Some(p) = declaration
                    .query_row(params![path, p.symbol, kinds, p.declaration_line], passage)
                    .optional()?
                {
                    declarations.push(p);
                }
                if symbols.len() == DECLARATIONS {
                    break;
                }
            }
        }
        passages.extend(declarations);
        let mut seen = BTreeSet::new();
        let mut selected = Vec::new();
        for p in passages {
            if !seen.insert(p.id) {
                continue;
            }
            let named = format!("{} {}", p.symbol, p.signature);
            let local = 0.65 * coverage(&p.text) + 0.35 * coverage(&named);
            if local == 0.0 {
                continue;
            }
            let mut score = 0.16 + 0.48 * file_quality + 0.40 * local;
            if p.declares {
                score += 0.03;
            }
            // Reading and writing often share nouns and a file. Only explicit,
            // opposing operation clues in the declaration reduce inheritance.
            let named_operation = operation_from_text(&named);
            if operation != 0 && named_operation != 0 && operation != named_operation {
                score *= 0.65;
            }
            selected.push((p.id, score));
        }
        selected.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        result.extend(selected.into_iter().take(PER_FILE));
    }
    result.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    Ok(result)
}

fn operation_from_text(text: &str) -> i8 {
    operation(&words(text))
}

fn operation(terms: &BTreeSet<String>) -> i8 {
    let read = [
        "read", "reading", "load", "loading", "fetch", "retrieve", "get", "decode",
    ]
    .iter()
    .any(|s| terms.contains(*s));
    let write = [
        "write", "writing", "save", "saving", "persist", "insert", "put", "set", "store", "encode",
    ]
    .iter()
    .any(|s| terms.contains(*s));
    match (read, write) {
        (true, false) => -1,
        (false, true) => 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE passages(id INTEGER PRIMARY KEY,path TEXT,symbol TEXT,signature TEXT,
                text TEXT,kind TEXT,start_line INTEGER,end_line INTEGER,declaration_line INTEGER);
             CREATE VIRTUAL TABLE passage_fts USING fts5(path,symbol,text,identifiers,signature);
             CREATE INDEX passages_path ON passages(path);",
        )
        .unwrap();
        db
    }

    fn add(
        db: &Connection,
        path: &str,
        symbol: &str,
        text: &str,
        kind: &str,
        declares: bool,
    ) -> i64 {
        db.execute(
            "INSERT INTO passages(path,symbol,signature,text,kind,start_line,end_line,declaration_line)
             VALUES(?1,?2,?2,?3,?4,?5,?6,1)",
            params![path, symbol, text, kind, if declares { 1 } else { 20 }, 30],
        )
        .unwrap();
        let id = db.last_insert_rowid();
        db.execute(
            "INSERT INTO passage_fts(rowid,path,symbol,text,identifiers,signature)
             VALUES(?1,?2,?3,?4,?5,?3)",
            params![
                id,
                path,
                symbol,
                text,
                store::identifier_words(&format!("{path} {symbol}"))
            ],
        )
        .unwrap();
        id
    }

    #[test]
    fn combines_file_evidence_and_recovers_actual_declaration() {
        let db = fixture();
        let declaration = add(
            &db,
            "/project/session.rs",
            "rotate_token",
            "session token",
            "code",
            true,
        );
        add(
            &db,
            "/project/session.rs",
            "rotate_token",
            "rotation expiry",
            "code",
            false,
        );
        for i in 0..24 {
            add(
                &db,
                &format!("/project/other{i}.rs"),
                "session",
                "session",
                "code",
                true,
            );
        }
        let hits = candidates(&db, "session token rotation expiry", &[]).unwrap();
        assert!(hits.iter().any(|(id, _)| *id == declaration));
        assert!(hits.iter().all(|(_, score)| *score > 0.0 && *score <= 1.07));
        assert_eq!(
            hits,
            candidates(&db, "session token rotation expiry", &[]).unwrap()
        );
    }

    #[test]
    fn filters_kinds_before_selecting_two_files() {
        let db = fixture();
        for i in 0..4 {
            add(
                &db,
                &format!("/project/rotation{i}.rs"),
                "rotate_token",
                "token rotation expiry",
                "code",
                true,
            );
        }
        let test = add(
            &db,
            "/project/verify.rs",
            "check",
            "token rotation expiry",
            "test",
            true,
        );
        let hits = candidates(&db, "token rotation expiry", &["test"]).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, test);
    }

    #[test]
    fn opposing_operations_do_not_inherit_the_same_file_score() {
        let db = fixture();
        let read = add(
            &db,
            "/project/cache.rs",
            "read_cache",
            "retrieve cache entry",
            "code",
            true,
        );
        let write = add(
            &db,
            "/project/cache.rs",
            "save_cache",
            "read cache entry before writing",
            "code",
            true,
        );
        let hits = candidates(&db, "read cache entry", &[]).unwrap();
        let score = |id| {
            hits.iter()
                .find(|(candidate, _)| *candidate == id)
                .unwrap()
                .1
        };
        assert!(score(read) > score(write));
        // Conflicting or absent query clues cannot impose an operation guess.
        assert_eq!(operation_from_text("read and save cache"), 0);
        assert_eq!(operation_from_text("cache entry"), 0);
    }

    #[test]
    fn caps_passages_and_ignores_empty_questions() {
        let db = fixture();
        for f in 0..4 {
            for _ in 0..20 {
                add(
                    &db,
                    &format!("/project/token{f}.rs"),
                    "token",
                    "token rotation",
                    "code",
                    true,
                );
            }
        }
        assert!(candidates(&db, "token rotation", &[]).unwrap().len() <= 8);
        assert!(candidates(&db, "where is the", &[]).unwrap().is_empty());
    }
}
