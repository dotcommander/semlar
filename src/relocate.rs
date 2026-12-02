//! Explicit, model-free proposals for retired citations. Never rebind a handle.
use crate::{evidence, store};
use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use std::{fmt, path::Path};

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RelocateStatus {
    Current,
    Suggestions,
    NoCandidates,
    HistoryUnavailable,
}

#[derive(Debug, Serialize)]
pub struct HistoricalCitation {
    pub root: String,
    pub path: String,
    pub symbol: String,
    pub kind: String,
    pub start_line: usize,
    pub end_line: usize,
    pub declaration_line: usize,
    pub signature_hash: String,
    pub content_hash: String,
    pub normalized_hash: String,
}

#[derive(Debug, Serialize)]
pub struct RelocateCandidate {
    pub handle: String,
    pub root: String,
    pub path: String,
    pub symbol: String,
    pub kind: String,
    pub signature: String,
    pub start_line: usize,
    pub end_line: usize,
    pub score: usize,
    pub evidence: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct RelocateResult {
    pub handle: String,
    pub status: RelocateStatus,
    pub current: Option<evidence::Evidence>,
    pub previous: Option<HistoricalCitation>,
    pub candidates: Vec<RelocateCandidate>,
    /// Count before the requested limit, so truncation cannot hide ambiguity.
    pub total_candidates: usize,
    /// Multiple candidates share the strongest evidence score.
    pub ambiguous: bool,
    pub message: String,
}

pub fn relocate(path: &Path, cited_handle: &str, limit: usize) -> Result<RelocateResult> {
    ensure!(limit > 0, "relocation limit must be greater than zero");
    evidence::parse_handle(cited_handle)?;
    let mut db = store::open_read(path)?;
    let tx = db.transaction()?;
    let mut result = RelocateResult {
        handle: cited_handle.to_owned(),
        status: RelocateStatus::HistoryUnavailable,
        current: None,
        previous: None,
        candidates: Vec::new(),
        total_candidates: 0,
        ambiguous: false,
        message: format!(
            "No retained history for this exact handle. It may predate history capture or have been evicted from the last {} retired citations; search again. No replacement was selected.",
            store::HISTORY_LIMIT
        ),
    };
    // Ordinary handle validation is the only path that can identify a current
    // citation. A stale row ID alone never authorizes a historical match.
    match evidence::validated(&tx, cited_handle) {
        Ok((current, _)) => {
            result.status = RelocateStatus::Current;
            result.current = Some(current);
            result.message = "The exact citation is still current in the index.".into();
            tx.commit()?;
            return Ok(result);
        }
        Err(err) if err.is::<rusqlite::Error>() => return Err(err),
        Err(_) => {} // The well-formed citation is stale or absent.
    }
    let has_history: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='passage_history')",
        [],
        |r| r.get(0),
    )?;
    if !has_history {
        tx.commit()?;
        return Ok(result);
    }
    let previous = tx
        .query_row(
            "SELECT root,path,symbol,kind,start_line,end_line,declaration_line,signature_hash,
         content_hash,normalized_hash FROM passage_history WHERE handle=?1",
            [cited_handle],
            |r| {
                Ok(HistoricalCitation {
                    root: r.get(0)?,
                    path: r.get(1)?,
                    symbol: r.get(2)?,
                    kind: r.get(3)?,
                    start_line: r.get(4)?,
                    end_line: r.get(5)?,
                    declaration_line: r.get(6)?,
                    signature_hash: r.get(7)?,
                    content_hash: r.get(8)?,
                    normalized_hash: r.get(9)?,
                })
            },
        )
        .optional()?;
    let Some(previous) = previous else {
        tx.commit()?;
        return Ok(result);
    };
    {
        let mut statement = tx.prepare(
            "SELECT p.id,p.path,p.symbol,p.kind,p.signature,p.start_line,p.end_line,p.text
             FROM passages p JOIN files f ON f.path=p.path WHERE p.root=?1 ORDER BY p.path,p.start_line,p.id",
        )?;
        let rows = statement.query_map(params![previous.root], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, usize>(5)?,
                r.get::<_, usize>(6)?,
                r.get::<_, String>(7)?,
            ))
        })?;
        for row in rows {
            let (id, path, symbol, kind, signature, start_line, end_line, text) = row?;
            let mut reasons = Vec::new();
            let same_content =
                blake3::hash(text.as_bytes()).to_hex().as_str() == previous.content_hash;
            let same_signature = !previous.signature_hash.is_empty()
                && store::signature_fingerprint(&signature) == previous.signature_hash;
            let same_kind = kind == previous.kind;
            let same_normalized = same_kind
                && !previous.normalized_hash.is_empty()
                && store::normalized_fingerprint(&text, &symbol, &kind) == previous.normalized_hash;
            let same_symbol = same_kind && !previous.symbol.is_empty() && symbol == previous.symbol;
            let score = if same_content {
                100
            } else if same_kind && same_signature {
                80
            } else if same_normalized {
                50
            } else if same_symbol {
                20
            } else {
                continue;
            };
            if same_content {
                reasons.push("exact excerpt content fingerprint".into());
            }
            if same_signature {
                reasons.push("exact declaration signature fingerprint".into());
            }
            if same_normalized {
                reasons.push("weak lexical fingerprint ignoring symbol tokens and whitespace; possible rename".into());
            }
            if same_symbol {
                reasons.push("same symbol and kind; identity unproven".into());
            }
            if path == previous.path {
                reasons.push("same indexed path".into());
            }
            reasons.push("same indexed root".into());
            result.candidates.push(RelocateCandidate {
                handle: evidence::handle(id, &path, start_line, end_line, &text),
                root: previous.root.clone(),
                path,
                symbol,
                kind,
                signature,
                start_line,
                end_line,
                score,
                evidence: reasons,
            });
        }
    }
    result.candidates.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then(a.path.cmp(&b.path))
            .then(a.start_line.cmp(&b.start_line))
            .then(a.handle.cmp(&b.handle))
    });
    result.total_candidates = result.candidates.len();
    result.ambiguous = result
        .candidates
        .get(1)
        .is_some_and(|second| second.score == result.candidates[0].score);
    result.status = if result.candidates.is_empty() {
        RelocateStatus::NoCandidates
    } else {
        RelocateStatus::Suggestions
    };
    result.message = if result.candidates.is_empty() {
        "History retained, but no supported candidate remains in this root. Search again.".into()
    } else {
        "Proposals only; inspect a candidate with sem get before using its new handle. No replacement was selected.".into()
    };
    result.candidates.truncate(limit);
    result.previous = Some(previous);
    tx.commit()?;
    Ok(result)
}

impl fmt::Display for RelocateResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{}", self.message)?;
        if let Some(current) = &self.current {
            writeln!(
                f,
                "{}:{}-{}  {}",
                current.path, current.start_line, current.end_line, current.symbol
            )?;
            writeln!(f, "  {}", current.handle)?;
        }
        if !self.candidates.is_empty() {
            writeln!(
                f,
                "{} candidates{}; showing {}",
                self.total_candidates,
                if self.ambiguous {
                    " (ambiguous strongest evidence)"
                } else {
                    ""
                },
                self.candidates.len()
            )?;
        }
        for candidate in &self.candidates {
            writeln!(
                f,
                "{}:{}-{}  {}  [score {}]",
                candidate.path,
                candidate.start_line,
                candidate.end_line,
                candidate.symbol,
                candidate.score
            )?;
            writeln!(f, "  {}", candidate.handle)?;
            writeln!(f, "  {}", candidate.evidence.join("; "))?;
        }
        Ok(())
    }
}
