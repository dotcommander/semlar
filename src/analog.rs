//! Find likely counterparts using committed vectors, without loading a model.
use crate::{
    evidence::{self, Evidence, TestReference},
    store,
};
use anyhow::Context;
use laravel::Result;
use laravel::db::AnyTransaction;
use serde::Serialize;
use std::{collections::BTreeSet, fmt, path::Path};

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

/// Retrieve positive stored-vector similarities in one committed database snapshot.
pub async fn analog(
    model: &str,
    handle: &str,
    target_root: &Path,
    limit: usize,
) -> Result<AnalogResult> {
    crate::require!(
        (1..=100).contains(&limit),
        "analog limit must be between 1 and 100"
    );
    let mut tx = evidence::snapshot().await?;
    let (source, _) = evidence::validated(&mut tx, model, handle).await?;
    let requested = target_root
        .to_str()
        .context("target root must be valid UTF-8")?;
    let target_root = if registered(&mut tx, model, requested).await? {
        requested.to_owned()
    } else {
        let canonical = target_root
            .canonicalize()
            .with_context(|| format!("target root is not registered: {requested}"))?;
        let canonical = canonical
            .to_str()
            .context("target root must be valid UTF-8")?;
        crate::require!(
            registered(&mut tx, model, canonical).await?,
            "target root is not registered: {requested}"
        );
        canonical.to_owned()
    };
    crate::require!(
        source.root != target_root,
        "target root must differ from the source root"
    );
    crate::require!(
        registered(&mut tx, model, &source.root).await?,
        "source root is no longer registered"
    );
    let id = evidence::parse_handle(handle)?;
    let source_vector = evidence::rows(
        &mut tx,
        model,
        "SELECT embedding IS NOT NULL AND vector_norm(embedding)>0 FROM {passages} WHERE id=$1",
        &[id.into()],
    )
    .await?;
    let valid: bool = source_vector
        .first()
        .context("source passage is unavailable")?
        .try_get(0)?;
    crate::require!(
        valid,
        "source passage has a zero or absent vector; no semantic analogue can be ranked"
    );
    let source = enrich(&mut tx, model, source).await?;
    // PostgreSQL computes vector distance. Windowing selects one passage per declaration.
    let ranked = evidence::rows(&mut tx, model,
        "WITH candidates AS (
            SELECT p.*,1.0-(p.embedding <=> s.embedding) AS similarity,
                row_number() OVER (PARTITION BY p.path,p.symbol,CASE WHEN p.declaration_line>0 THEN p.declaration_line ELSE p.start_line END
                    ORDER BY p.embedding <=> s.embedding,p.start_line,p.id) AS position
            FROM {passages} p CROSS JOIN {passages} s
            WHERE s.id=$1 AND p.root=$2 AND p.embedding IS NOT NULL
                AND vector_norm(p.embedding)>0 AND (p.embedding <=> s.embedding)<1.0
        ) SELECT id,root,path,symbol,kind,start_line,end_line,text,similarity
            FROM candidates WHERE position=1 ORDER BY similarity DESC,path,start_line,id LIMIT $3",
        &[id.into(),target_root.as_str().into(),(limit as i64).into()]).await?;
    let source_words = words(&source.evidence.text);
    let mut matches = Vec::new();
    for row in ranked {
        let id: i64 = row.try_get(0)?;
        let path: String = row.try_get(2)?;
        let start_line = evidence::number(&row, 5)?;
        let end_line = evidence::number(&row, 6)?;
        let text: String = row.try_get(7)?;
        let similarity: f64 = row.try_get(8)?;
        let similarity = similarity as f32;
        let target = enrich(
            &mut tx,
            model,
            Evidence {
                handle: evidence::handle(id, &path, start_line, end_line, &text),
                root: row.try_get(1)?,
                path,
                symbol: row.try_get(3)?,
                kind: row.try_get(4)?,
                start_line,
                end_line,
                text,
            },
        )
        .await?;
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
    tx.commit().await?;
    Ok(AnalogResult {
        source,
        target_root,
        matches,
    })
}

async fn registered(tx: &mut AnyTransaction<'_>, model: &str, path: &str) -> Result<bool> {
    Ok(!evidence::rows(
        tx,
        model,
        "SELECT path FROM roots WHERE model=$1 AND path=$2",
        &[model.into(), path.into()],
    )
    .await?
    .is_empty())
}

fn words(text: &str) -> BTreeSet<String> {
    store::identifier_words(text)
        .split_whitespace()
        .filter(|word| word.len() > 2)
        .map(str::to_owned)
        .collect()
}

async fn enrich(
    tx: &mut AnyTransaction<'_>,
    model: &str,
    evidence: Evidence,
) -> Result<AnalogEvidence> {
    let id = evidence::parse_handle(&evidence.handle)?;
    let row = evidence::rows(
        tx,
        model,
        "SELECT signature,declaration_line FROM {passages} WHERE id=$1",
        &[id.into()],
    )
    .await?
    .into_iter()
    .next()
    .context("cited passage is unavailable")?;
    let signature: String = row.try_get(0)?;
    let line = evidence::number(&row, 1)?;
    let outline = evidence::outline_in(tx, model, &evidence).await?;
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
