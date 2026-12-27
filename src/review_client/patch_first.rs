//! Patch evidence remains available when optional indexed enrichment fails.
use super::workflow::{self, HunkCoverage, PatchEvidence, ReviewSource};
use crate::evidence;
use anyhow::{Context, Result};
use serde::Serialize;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Serialize)]
pub struct ChangeCoverage {
    pub hunk: usize,
    pub path: String,
    pub shown: bool,
    pub patch_handle: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct IndexEvidence {
    pub status: String,
    pub reason: Option<String>,
    pub hunks: Vec<HunkCoverage>,
    pub omitted_sources: Option<usize>,
    pub omitted_sources_is_lower_bound: bool,
    pub optional_rows_inspected: usize,
}

#[derive(Debug, Serialize)]
pub struct ReviewResult {
    pub context: String,
    pub change_coverage: &'static str,
    pub hunks: Vec<ChangeCoverage>,
    pub patch_sources: Vec<PatchEvidence>,
    pub index_evidence: IndexEvidence,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) refreshed: Option<crate::console::freshness::Refreshed>,
    pub sources: Vec<ReviewSource>,
    pub used_bytes: usize,
    pub used_tokens: Option<usize>,
    pub budget: usize,
    pub budget_unit: &'static str,
    pub tokenizer: Option<String>,
}

/// Local tokenizer accounting needs tokenizer.json and no embedding weights.
pub(crate) fn tokenizer(name: &str, directory: Option<&Path>) -> Result<tokenizers::Tokenizer> {
    let directory = directory
        .map(PathBuf::from)
        .map(Ok)
        .unwrap_or_else(|| crate::search_model::embedding_model_dir(name))?;
    let path = directory.join("tokenizer.json");
    let bytes = fs::read(&path).with_context(|| format!(
        "--budget requires the local tokenizer at {}. Run semlar model install --model {name} or set SEMLAR_MODEL_DIR", path.display()
    ))?;
    let bytes = if name == crate::MODEL {
        crate::search_model::base_tokenizer_bytes(&bytes)?
    } else {
        bytes
    };
    let mut tokenizer = tokenizers::Tokenizer::from_bytes(bytes)
        .map_err(|error| anyhow::anyhow!("loading {}: {error}", path.display()))?;
    tokenizer
        .with_truncation(None)
        .map_err(|error| anyhow::anyhow!("disabling tokenizer truncation: {error}"))?;
    tokenizer.with_padding(None);
    Ok(tokenizer)
}

/// Render whole supplied hunks first, then optionally enrich from a single root.
pub async fn review(
    patch: &str,
    root: Option<&Path>,
    budget: usize,
    model_name: &str,
    tokenizer: Option<&tokenizers::Tokenizer>,
) -> laravel::Result<ReviewResult> {
    review_with_question(patch, root, None, budget, model_name, tokenizer, None).await
}

pub(crate) async fn review_with_question(
    patch: &str,
    root: Option<&Path>,
    question: Option<&str>,
    budget: usize,
    model_name: &str,
    tokenizer: Option<&tokenizers::Tokenizer>,
    refresh: Option<&crate::services::Encoder>,
) -> laravel::Result<ReviewResult> {
    let accounting = tokenizer
        .map(|tokenizer| model2vec_rs::ReviewTokenizer::new(tokenizer, model_name == crate::MODEL))
        .transpose()?;
    let count = |text: &str| match &accounting {
        Some(tokenizer) => tokenizer.tokens(text),
        None => Ok(text.len()),
    };
    let independent = |text: &str| {
        accounting
            .as_ref()
            .is_none_or(|tokenizer| tokenizer.independent_section(text))
    };
    let counter = workflow::Counter {
        count: &count,
        independent: &independent,
        bytes: tokenizer.is_none(),
        independent_context: std::sync::atomic::AtomicBool::new(true),
    };
    let parsed = workflow::parse(patch)?;
    validate_patch(patch, &parsed)?;
    let mut rendered = workflow::render_patch(patch, &parsed, question, budget, &counter)?;
    let patch_handles = rendered.handles_by_hunk(parsed.len());
    let hunks: Vec<_> = parsed
        .iter()
        .enumerate()
        .map(|(i, hunk)| {
            let patch_handle = patch_handles[i].map(str::to_owned);
            ChangeCoverage {
                hunk: i + 1,
                path: hunk.path.clone(),
                shown: patch_handle.is_some(),
                reason: patch_handle
                    .is_none()
                    .then(|| "budget omitted the whole supplied hunk".to_owned()),
                patch_handle,
            }
        })
        .collect();
    let change_coverage = if hunks.iter().all(|hunk| hunk.shown) {
        "complete"
    } else if rendered.sources.is_empty() {
        "unmatched"
    } else {
        "partial"
    };
    let mut sources = Vec::new();
    let mut refreshed = None;
    let mut index_evidence = IndexEvidence {
        status: "unmatched".into(),
        reason: Some("no changes to enrich".into()),
        hunks: Vec::new(),
        omitted_sources: None,
        omitted_sources_is_lower_bound: false,
        optional_rows_inspected: 0,
    };
    if !parsed.is_empty() {
        let selected = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            selected_root(model_name, root, refresh.is_some()),
        )
        .await
        .unwrap_or_else(|_| {
            Err(anyhow::anyhow!("database lookup timed out after 3 seconds").into())
        });
        index_evidence = match selected {
            Ok(Ok(root)) => {
                let patch_bytes = rendered.context.len();
                let indexed = async {
                    if let Some(encoder) = refresh {
                        refreshed =
                            Some(crate::console::freshness::refresh(encoder, root.to_str()).await?);
                    }
                    workflow::enrich(
                        &parsed,
                        &mut rendered,
                        Some(&root),
                        budget,
                        model_name,
                        if tokenizer.is_some() { "token" } else { "byte" },
                        &counter,
                    )
                    .await
                }
                .await;
                match indexed {
                    Ok(indexed) => {
                        sources = indexed.sources;
                        let mut coverage = indexed_coverage(indexed.hunks);
                        coverage.omitted_sources = Some(indexed.omitted_sources);
                        coverage.optional_rows_inspected = indexed.optional_rows_inspected;
                        coverage.omitted_sources_is_lower_bound =
                            indexed.omitted_sources_is_lower_bound;
                        coverage
                    }
                    Err(error) => {
                        if refresh.is_some() {
                            return Err(error);
                        }
                        rendered.context.truncate(patch_bytes);
                        IndexEvidence {
                            status: "failed".into(),
                            reason: Some(format!("indexed enrichment failed: {error}")),
                            hunks: Vec::new(),
                            omitted_sources: None,
                            omitted_sources_is_lower_bound: false,
                            optional_rows_inspected: 0,
                        }
                    }
                }
            }
            Ok(Err((status, reason))) => IndexEvidence {
                status: status.into(),
                reason: Some(reason),
                hunks: Vec::new(),
                omitted_sources: None,
                omitted_sources_is_lower_bound: false,
                optional_rows_inspected: 0,
            },
            Err(error) => IndexEvidence {
                status: if refresh.is_some() {
                    "failed"
                } else {
                    "unavailable"
                }
                .into(),
                reason: Some(format!("index database unavailable: {error}")),
                hunks: Vec::new(),
                omitted_sources: None,
                omitted_sources_is_lower_bound: false,
                optional_rows_inspected: 0,
            },
        };
    }
    if refresh.is_some() {
        crate::require!(
            index_evidence.status != "failed"
                && index_evidence.status != "unavailable"
                && index_evidence.status != "unregistered"
                && index_evidence.status != "ambiguous",
            "explicit refresh failed: {}",
            index_evidence
                .reason
                .as_deref()
                .unwrap_or("index unavailable")
        );
    }
    Ok(ReviewResult {
        used_bytes: rendered.context.len(),
        used_tokens: tokenizer.map(|_| count(&rendered.context)).transpose()?,
        context: rendered.context,
        change_coverage,
        hunks,
        patch_sources: rendered.sources,
        index_evidence,
        refreshed,
        sources,
        budget,
        tokenizer: tokenizer.map(|_| crate::search_model::tokenizer_name(model_name)),
        budget_unit: if tokenizer.is_some() {
            "tokens"
        } else {
            "bytes"
        },
    })
}

async fn selected_root(
    model: &str,
    requested: Option<&Path>,
    refresh: bool,
) -> laravel::Result<Result<PathBuf, (&'static str, String)>> {
    let mut tx = evidence::snapshot().await?;
    let rows = tx
        .query("SELECT path FROM roots WHERE model=$1 ORDER BY path")
        .bind(model)
        .select()
        .await?;
    let roots: Vec<PathBuf> = rows
        .into_iter()
        .map(|row| row.try_get::<String>("path").map(PathBuf::from))
        .collect::<Result<_, _>>()?;
    tx.commit().await?;
    if let Some(path) = requested {
        let path = path.canonicalize().unwrap_or_else(|_| {
            if path.is_absolute() {
                path.to_owned()
            } else {
                std::env::current_dir().unwrap_or_default().join(path)
            }
        });
        return Ok(if roots.contains(&path) {
            Ok(path)
        } else {
            Err((
                "unregistered",
                format!(
                    "review root is not registered in this index: {}",
                    path.display()
                ),
            ))
        });
    }
    let cwd = std::env::current_dir()?.canonicalize()?;
    if refresh {
        return Ok(roots.into_iter().filter(|root| cwd.starts_with(root)).max_by_key(|root| root.components().count())
            .ok_or_else(|| ("unregistered", "refresh requires a registered root; run semlar index . first or pass --root PATH".to_owned())));
    }
    let checkout = cwd.ancestors().find(|path| path.join(".git").exists());
    let matching: Vec<_> = roots
        .into_iter()
        .filter(|root| {
            cwd.starts_with(root) || checkout.is_some_and(|checkout| root.starts_with(checkout))
        })
        .collect();
    Ok(match matching.len() {
        1 => Ok(matching.into_iter().next().unwrap()),
        0 => Err((
            "unregistered",
            format!(
                "current checkout has no registered root: {}",
                checkout.unwrap_or(&cwd).display()
            ),
        )),
        _ => Err((
            "ambiguous",
            "current checkout identifies multiple registered roots. Specify --root".into(),
        )),
    })
}

fn indexed_coverage(mut hunks: Vec<HunkCoverage>) -> IndexEvidence {
    for hunk in &mut hunks {
        hunk.reason = hunk.reason.take().and_then(|reason| {
            let reasons = reason
                .split(". ")
                .filter(|reason| !reason.ends_with("budget omitted the patch excerpt"))
                .collect::<Vec<_>>()
                .join(". ");
            (!reasons.is_empty()).then_some(reasons)
        });
        hunk.status = if hunk.index_handles.is_empty() {
            "unmatched"
        } else if hunk.reason.is_none() {
            "complete"
        } else {
            "partial"
        };
    }
    let status = if hunks.iter().all(|hunk| hunk.status == "complete") {
        "complete"
    } else if hunks.iter().all(|hunk| hunk.status == "unmatched") {
        "unmatched"
    } else {
        "partial"
    };
    IndexEvidence {
        status: status.into(),
        reason: None,
        hunks,
        omitted_sources: None,
        omitted_sources_is_lower_bound: false,
        optional_rows_inspected: 0,
    }
}

// The legacy parser accepts a broad diff envelope. A fresh patch review must
// reject unsupported file changes as well as extra malformed content.
fn validate_patch(patch: &str, hunks: &[workflow::Hunk]) -> Result<()> {
    let mut offset = 0;
    let mut hunk = 0;
    let mut section = false;
    let mut has_hunk = false;
    let mut git_header = false;
    let mut old_header = false;
    for raw in patch.split_inclusive('\n') {
        let start = offset;
        offset += raw.len();
        if hunk < hunks.len() && start >= hunks[hunk].bytes.end {
            hunk += 1;
        }
        if hunk < hunks.len() && hunks[hunk].bytes.contains(&start) {
            anyhow::ensure!(!old_header, "unified hunk requires a new-side file header");
            has_hunk = true;
            continue;
        }
        let line = raw.trim_end_matches(['\r', '\n']);
        if line.starts_with("diff --git ") {
            anyhow::ensure!(
                !section || has_hunk,
                "unsupported file change without unified hunks"
            );
            section = true;
            has_hunk = false;
            git_header = true;
            old_header = false;
        } else if line.starts_with("--- ") {
            if !git_header {
                anyhow::ensure!(
                    !section || has_hunk,
                    "unsupported file change without unified hunks"
                );
                has_hunk = false;
            }
            section = true;
            git_header = false;
            old_header = true;
        } else if line.starts_with("+++ ") {
            anyhow::ensure!(
                old_header,
                "new-side file header requires an old-side header"
            );
            old_header = false;
        } else {
            let metadata = [
                "index ",
                "old mode ",
                "new mode ",
                "new file mode ",
                "deleted file mode ",
                "similarity index ",
                "dissimilarity index ",
                "rename from ",
                "rename to ",
                "copy from ",
                "copy to ",
            ];
            anyhow::ensure!(
                line.is_empty()
                    || (section && metadata.iter().any(|prefix| line.starts_with(prefix))),
                "malformed or unsupported diff content: {line}"
            );
        }
    }
    anyhow::ensure!(
        !section || has_hunk,
        "unsupported file change without unified hunks"
    );
    Ok(())
}
