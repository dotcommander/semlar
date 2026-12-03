//! Explicit, model-free proposals for retired citations. Never rebind a handle.
use crate::{evidence, store};
use laravel::Result;
use serde::Serialize;
use std::{cmp::Ordering, collections::BinaryHeap, fmt};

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

// Best candidates compare first; the heap therefore exposes the worst retained
// candidate, allowing a bounded top-k without losing total or tie information.
fn candidate_order(a: &RelocateCandidate, b: &RelocateCandidate) -> Ordering {
    b.score
        .cmp(&a.score)
        .then(a.path.cmp(&b.path))
        .then(a.start_line.cmp(&b.start_line))
        .then(a.handle.cmp(&b.handle))
}

struct RankedCandidate(RelocateCandidate);

impl PartialEq for RankedCandidate {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for RankedCandidate {}
impl PartialOrd for RankedCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for RankedCandidate {
    fn cmp(&self, other: &Self) -> Ordering {
        candidate_order(&self.0, &other.0)
    }
}

pub async fn relocate(model: &str, cited_handle: &str, limit: usize) -> Result<RelocateResult> {
    crate::require!(limit > 0, "relocation limit must be greater than zero");
    evidence::parse_handle(cited_handle)?;
    let mut tx = evidence::snapshot().await?;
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
    match evidence::validated(&mut tx, model, cited_handle).await {
        Ok((current, _)) => {
            result.status = RelocateStatus::Current;
            result.current = Some(current);
            result.message = "The exact citation is still current in the index.".into();
            tx.commit().await?;
            return Ok(result);
        }
        Err(err) if err.is::<evidence::CitationUnavailable>() => {}
        Err(err) => return Err(err),
    }
    let previous = evidence::rows(&mut tx, model,
        "SELECT root,path,symbol,kind,start_line,end_line,declaration_line,signature_hash,content_hash,normalized_hash FROM passage_history WHERE handle=$1 AND model=$2",
        &[cited_handle.into(), model.into()]).await?.into_iter().next();
    let Some(row) = previous else {
        tx.commit().await?;
        return Ok(result);
    };
    let previous = HistoricalCitation {
        root: row.try_get(0)?,
        path: row.try_get(1)?,
        symbol: row.try_get(2)?,
        kind: row.try_get(3)?,
        start_line: evidence::number(&row, 4)?,
        end_line: evidence::number(&row, 5)?,
        declaration_line: evidence::number(&row, 6)?,
        signature_hash: row.try_get(7)?,
        content_hash: row.try_get(8)?,
        normalized_hash: row.try_get(9)?,
    };
    let mut candidates = BinaryHeap::<RankedCandidate>::new();
    let mut strongest_score = 0;
    let mut strongest_count = 0;
    {
        let mut batches = evidence::RowBatches::open(&mut tx, model,
            "SELECT id,path,symbol,kind,signature,start_line,end_line,text FROM {passages} WHERE root=$1 ORDER BY path,start_line,id",
            &[previous.root.as_str().into()]).await?;
        loop {
            let rows = batches.next(&mut tx).await?;
            if rows.is_empty() {
                break;
            }
            for row in rows {
                let id: i64 = row.try_get(0)?;
                let path: String = row.try_get(1)?;
                let symbol: String = row.try_get(2)?;
                let kind: String = row.try_get(3)?;
                let signature: String = row.try_get(4)?;
                let start_line = evidence::number(&row, 5)?;
                let end_line = evidence::number(&row, 6)?;
                let text: String = row.try_get(7)?;
                let mut reasons = Vec::new();
                let same_content =
                    blake3::hash(text.as_bytes()).to_hex().as_str() == previous.content_hash;
                let same_signature = !previous.signature_hash.is_empty()
                    && store::signature_fingerprint(&signature) == previous.signature_hash;
                let same_kind = kind == previous.kind;
                let same_normalized = same_kind
                    && !previous.normalized_hash.is_empty()
                    && store::normalized_fingerprint(&text, &symbol, &kind)
                        == previous.normalized_hash;
                let same_symbol =
                    same_kind && !previous.symbol.is_empty() && symbol == previous.symbol;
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
                result.total_candidates += 1;
                if score > strongest_score {
                    strongest_score = score;
                    strongest_count = 1;
                } else if score == strongest_score {
                    strongest_count += 1;
                }
                let candidate = RankedCandidate(RelocateCandidate {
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
                if candidates.len() < limit {
                    candidates.push(candidate);
                } else if candidates.peek().is_some_and(|worst| candidate < *worst) {
                    candidates.pop();
                    candidates.push(candidate);
                }
            }
        }
    }
    result.candidates = candidates
        .into_iter()
        .map(|candidate| candidate.0)
        .collect();
    result.candidates.sort_by(candidate_order);
    result.ambiguous = strongest_count > 1;
    result.status = if result.candidates.is_empty() {
        RelocateStatus::NoCandidates
    } else {
        RelocateStatus::Suggestions
    };
    result.message = if result.candidates.is_empty() {
        "History retained, but no supported candidate remains in this root. Search again.".into()
    } else {
        "Proposals only; inspect a candidate with semlar get before using its new handle. No replacement was selected.".into()
    };
    result.previous = Some(previous);
    tx.commit().await?;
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
