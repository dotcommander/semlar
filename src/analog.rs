//! Find likely counterparts using committed vectors, without loading a model.
use crate::{
    evidence::{self, Evidence, TestReference},
    store,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::{
    collections::{BTreeSet, HashMap},
    fmt,
    path::Path,
};

/// A cited excerpt and the declaration metadata available for that excerpt.
#[derive(Debug, Serialize)]
pub struct AnalogEvidence {
    pub evidence: Evidence,
    pub signature: String,
    /// Syntactic direct call-name links, omitted for ambiguous declarations.
    pub tests: Vec<TestReference>,
}

#[derive(Debug, Serialize)]
pub struct AnalogMatch {
    pub target: AnalogEvidence,
    pub similarity: f32,
    pub reasons: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct AnalogResult {
    pub source: AnalogEvidence,
    pub target_root: String,
    pub matches: Vec<AnalogMatch>,
}

struct Candidate {
    id: i64,
    path: String,
    start_line: usize,
    similarity: f32,
}

/// Rank positive cosine similarities only within an explicitly selected,
/// registered, distinct root. Similarity suggests counterparts; it does not
/// establish behavioral equivalence. All evidence comes from one read snapshot.
pub fn analog(db: &Path, handle: &str, target_root: &Path, limit: usize) -> Result<AnalogResult> {
    ensure!(
        (1..=100).contains(&limit),
        "analog limit must be between 1 and 100"
    );
    let mut db = store::open_read(db)?;
    let tx = db.transaction()?;
    let (source, _) = evidence::validated(&tx, handle)?;
    let requested = target_root
        .to_str()
        .context("target root must be valid UTF-8")?;
    // Exact registered paths work even when the indexed working tree is offline.
    let registered = |path: &str| -> Result<bool> {
        Ok(tx
            .query_row("SELECT path FROM roots WHERE path=?1", [path], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
            .is_some())
    };
    let target_root = if registered(requested)? {
        requested.to_owned()
    } else {
        let canonical = target_root
            .canonicalize()
            .with_context(|| format!("target root is not registered: {requested}"))?;
        let canonical = canonical
            .to_str()
            .context("target root must be valid UTF-8")?;
        ensure!(
            registered(canonical)?,
            "target root is not registered: {requested}"
        );
        canonical.to_owned()
    };
    ensure!(
        source.root != target_root,
        "target root must differ from the source root"
    );
    ensure!(
        registered(&source.root)?,
        "source root is no longer registered"
    );
    let source_vector: Vec<u8> = tx.query_row(
        "SELECT vector FROM passages WHERE id=?1",
        [evidence::parse_handle(handle)?],
        |r| r.get(0),
    )?;
    let source_vector = store::decode_vector(&source_vector).context("invalid source vector")?;
    let source_norm = norm(&source_vector);
    ensure!(
        source_norm > 0.0,
        "source passage has a zero vector; no semantic analogue can be ranked"
    );
    let source = enrich(&tx, source)?;
    // Keep only the best excerpt per declaration, so long multi-chunk functions
    // cannot occupy the entire result list. Non-declaration passages remain distinct.
    let mut best = HashMap::<(String, String, usize), Candidate>::new();
    {
        let mut stmt = tx.prepare(
            "SELECT p.id,p.path,p.symbol,p.start_line,p.declaration_line,p.vector
             FROM passages p JOIN files f ON f.path=p.path
             WHERE p.root=?1 ORDER BY p.id",
        )?;
        let mut rows = stmt.query([&target_root])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let bytes: Vec<u8> = row.get(5)?;
            let vector = store::decode_vector(&bytes)
                .with_context(|| format!("invalid vector at passage {id}"))?;
            ensure!(
                vector.len() == source_vector.len(),
                "wrong vector dimension at passage {id}"
            );
            let target_norm = norm(&vector);
            if target_norm == 0.0 {
                continue;
            }
            let similarity = (source_vector
                .iter()
                .zip(&vector)
                .map(|(a, b)| f64::from(*a) * f64::from(*b))
                .sum::<f64>()
                / (source_norm * target_norm))
                .clamp(-1.0, 1.0) as f32;
            if similarity <= 0.0 {
                continue;
            }
            let path: String = row.get(1)?;
            let symbol: String = row.get(2)?;
            let start_line: usize = row.get(3)?;
            let declaration_line: usize = row.get(4)?;
            let key = (
                path.clone(),
                symbol.clone(),
                if declaration_line > 0 {
                    declaration_line
                } else {
                    start_line
                },
            );
            // Rows arrive in ID order, so equal scores retain the lower ID.
            if best
                .get(&key)
                .is_some_and(|candidate| candidate.similarity >= similarity)
            {
                continue;
            }
            best.insert(
                key,
                Candidate {
                    id,
                    path,
                    start_line,
                    similarity,
                },
            );
        }
    }
    let mut ranked: Vec<_> = best.into_values().collect();
    ranked.sort_by(|a, b| {
        b.similarity
            .total_cmp(&a.similarity)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.start_line.cmp(&b.start_line))
            .then_with(|| a.id.cmp(&b.id))
    });
    ranked.truncate(limit);
    let mut matches = Vec::with_capacity(ranked.len());
    let source_words = words(&source.evidence.text);
    for candidate in ranked {
        let similarity = candidate.similarity;
        // Only the final bounded set loads excerpts and computes evidence handles.
        let target = tx.query_row(
            "SELECT root,path,symbol,kind,start_line,end_line,text FROM passages WHERE id=?1 AND root=?2",
            params![candidate.id,target_root], |row| {
                let path: String = row.get(1)?;
                let start_line: usize = row.get(4)?;
                let end_line: usize = row.get(5)?;
                let text: String = row.get(6)?;
                Ok(Evidence {
                    handle: evidence::handle(candidate.id, &path, start_line, end_line, &text),
                    root: row.get(0)?, path, symbol: row.get(2)?, kind: row.get(3)?,
                    start_line, end_line, text,
                })
            })?;
        let target = enrich(&tx, target)?;
        let mut reasons = vec![format!(
            "stored passage vector cosine similarity {similarity:.3}"
        )];
        if !source.evidence.symbol.is_empty() && source.evidence.symbol == target.evidence.symbol {
            reasons.push("same indexed symbol name".into());
        }
        if !source.signature.is_empty() && source.signature == target.signature {
            reasons.push("same indexed declaration signature".into());
        }
        let target_words = words(&target.evidence.text);
        let shared: Vec<_> = source_words
            .intersection(&target_words)
            .take(8)
            .cloned()
            .collect();
        if !shared.is_empty() {
            reasons.push(format!("shared excerpt words: {}", shared.join(", ")));
        }
        matches.push(AnalogMatch {
            target,
            similarity,
            reasons,
        });
    }
    tx.commit()?;
    Ok(AnalogResult {
        source,
        target_root,
        matches,
    })
}

fn norm(vector: &[f32]) -> f64 {
    vector
        .iter()
        .map(|v| f64::from(*v).powi(2))
        .sum::<f64>()
        .sqrt()
}

fn words(text: &str) -> BTreeSet<String> {
    store::identifier_words(text)
        .split_whitespace()
        .filter(|word| word.len() > 2)
        .map(str::to_owned)
        .collect()
}

fn enrich(db: &Connection, evidence: Evidence) -> Result<AnalogEvidence> {
    let (signature, line): (String, usize) = db.query_row(
        "SELECT signature,declaration_line FROM passages WHERE id=?1",
        params![evidence::parse_handle(&evidence.handle)?],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let outline = evidence::outline_in(db, &evidence)?;
    let tests = outline
        .declarations
        .into_iter()
        .find(|d| d.symbol == evidence.symbol && d.declaration_line == line)
        .map(|d| d.tests)
        .unwrap_or_default();
    Ok(AnalogEvidence {
        evidence,
        signature,
        tests,
    })
}

impl fmt::Display for AnalogResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "Source")?;
        display_evidence(f, &self.source)?;
        writeln!(f, "\nLikely counterparts in {}", self.target_root)?;
        writeln!(
            f,
            "Similarity is a retrieval clue, not proof of equivalent behavior."
        )?;
        if self.matches.is_empty() {
            writeln!(f, "No positively similar indexed passages.")?;
        }
        for (index, candidate) in self.matches.iter().enumerate() {
            writeln!(f, "\n{}. cosine {:.3}", index + 1, candidate.similarity)?;
            display_evidence(f, &candidate.target)?;
            writeln!(f, "Reasons: {}", candidate.reasons.join("; "))?;
        }
        Ok(())
    }
}

fn display_evidence(f: &mut fmt::Formatter<'_>, item: &AnalogEvidence) -> fmt::Result {
    let e = &item.evidence;
    writeln!(
        f,
        "{}:{}-{} [{}]",
        e.path, e.start_line, e.end_line, e.handle
    )?;
    writeln!(
        f,
        "Signature: {}",
        if item.signature.is_empty() {
            "unavailable"
        } else {
            &item.signature
        }
    )?;
    writeln!(f, "{}", e.text)?;
    if item.tests.is_empty() {
        writeln!(f, "Direct test links: none established")?;
    }
    for test in &item.tests {
        writeln!(
            f,
            "Direct test (call-name evidence): {}:{}-{} [{}] {}",
            test.path, test.start_line, test.end_line, test.handle, test.signature
        )?;
    }
    Ok(())
}
