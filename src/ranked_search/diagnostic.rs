//! Diagnostic queries can mention a failure in the vocabulary of a test while
//! the guard that emits it lives in a different file.
use super::{HybridPassage, SourceQuery, content_terms, sort_hybrid};
use std::collections::{HashMap, HashSet};

pub(super) fn is_diagnostic(query: &SourceQuery<'_>) -> bool {
    [
        "error",
        "fail",
        "failed",
        "failing",
        "failure",
        "reject",
        "rejected",
        "invalid",
        "panic",
        "crash",
        "missing",
        "unexpected",
        "unexpectedly",
    ]
    .iter()
    .any(|term| query.terms.contains(*term))
}

fn is_guard(line: &str) -> bool {
    line.starts_with("if ") || line.starts_with("if(") || line.starts_with("} else if ")
}

fn emits_error(line: &str) -> bool {
    [
        "throw ",
        "raise ",
        "return Err(",
        "return Err (",
        "bail!(",
        "ensure!(",
        "require!(",
        "panic!(",
        "return errors.",
        "return fmt.Errorf(",
        "panic(",
    ]
    .iter()
    .any(|prefix| line.starts_with(prefix))
        || line.trim_end_matches(';') == "return err"
        || line.strip_prefix("return ").is_some_and(|values| {
            values.split_once(',').is_some_and(|(_, last)| {
                let last = last.trim_start();
                last.starts_with("fmt.Errorf(") || last.starts_with("errors.") || last == "err"
            })
        })
}

fn guard_strength(query: &SourceQuery<'_>, text: &str) -> f64 {
    let mut best = 0.0_f64;
    let mut lines = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .peekable();
    while let Some(line) = lines.next() {
        if !is_guard(line) {
            continue;
        }
        let Some(error) = lines.peek().filter(|next| emits_error(next)) else {
            continue;
        };
        let condition = content_terms(line);
        let matches = query
            .terms
            .intersection(&condition)
            .filter(|word| {
                !matches!(
                    word.as_str(),
                    "if" | "else" | "err" | "error" | "return" | "nil" | "null" | "false" | "true"
                )
            })
            .count();
        if matches > 0 {
            let coverage = query.coverage(error);
            best = best.max(0.12 * matches.min(3) as f64 + 0.30 * coverage);
        }
    }
    best
}

/// Promote one supported passage per file; the unchanged hybrid order supplies
/// the remaining results. Only already hydrated candidates enter this pass.
pub(super) fn rerank(
    query: &SourceQuery<'_>,
    scored: &mut [(f64, HybridPassage)],
    weight: f64,
) -> HashMap<i64, f64> {
    let mut candidates: Vec<_> = scored
        .iter()
        .enumerate()
        .filter_map(|(i, (score, p))| {
            if !p.source_candidate || p.kind != "code" {
                return None;
            }
            let boost = guard_strength(query, &p.text) * weight;
            (boost > 0.0).then_some((i, score + boost, boost))
        })
        .collect();
    candidates.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut files = HashSet::new();
    let mut boosts = HashMap::new();
    for (i, _, boost) in candidates {
        let passage = &scored[i].1;
        if files.insert((&passage.root, &passage.path)) {
            boosts.insert(passage.id, boost);
        }
        if files.len() == 3 {
            break;
        }
    }
    if !boosts.is_empty() {
        for (score, passage) in scored.iter_mut() {
            if let Some(boost) = boosts.get(&passage.id) {
                *score += boost;
            }
        }
        sort_hybrid(scored);
    }
    boosts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_query_evidence_at_a_rejecting_guard() {
        let query = SourceQuery::new("config rejected without job_timeout");
        assert!(
            guard_strength(
                &query,
                "if cfg.JobTimeout == 0 {\n return fmt.Errorf(\"missing job timeout\")"
            ) > 0.0
        );
        assert!(
            guard_strength(
                &query,
                "if cfg.job_timeout == 0 {\n ensure!(false, \"missing job timeout\")"
            ) > 0.0
        );
        assert!(
            guard_strength(
                &query,
                "if cfg.job_timeout == 0 {\n require!(false, \"missing job timeout\")"
            ) > 0.0
        );
        for text in [
            "// if cfg.JobTimeout == 0 {\n return err",
            "if cfg.JobTimeout == 0 {\n return nil",
            "if cfg.JobTimeout == 0 {\n return errorCount",
            "if cfg.Other == 0 {\n return errors.New(\"job_timeout\")",
        ] {
            assert_eq!(guard_strength(&query, text), 0.0);
        }
    }
}
