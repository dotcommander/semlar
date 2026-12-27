//! Patch-review client commands over Semlar's cited retrieval library.
pub mod patch_first;
pub mod workflow;
use crate::{console::emit_json, services::Encoder};
use anyhow::{Context, Result};
use std::{
    io::{self, Read},
    path::Path,
};

fn read_patch(input: impl Read) -> Result<String> {
    const MAX_PATCH: u64 = 8 * 1024 * 1024;
    let mut patch = String::new();
    input.take(MAX_PATCH + 1).read_to_string(&mut patch)?;
    anyhow::ensure!(patch.len() as u64 <= MAX_PATCH, "diff exceeds 8 MiB");
    Ok(patch)
}

pub(crate) fn get_patch(
    handle: &str,
    path: Option<&Path>,
    context_lines: usize,
    json: bool,
) -> laravel::Result<()> {
    let path = path.context("patch citation requires --patch FILE (or --patch -)")?;
    crate::require!(
        context_lines == 0,
        "surrounding file lines are unavailable for a patch citation"
    );
    let patch = if path == Path::new("-") {
        read_patch(io::stdin().lock())?
    } else {
        read_patch(std::fs::File::open(path)?)?
    };
    let source = workflow::resolve_patch(&patch, handle)?;
    if json {
        emit_json(&source)?;
    } else {
        print!("{}", source.text);
    }
    Ok(())
}

/// Review patch evidence with optional or required indexed enrichment.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn review(
    root: Option<&Path>,
    question: Option<&str>,
    budget_bytes: Option<usize>,
    budget_tokens: Option<usize>,
    json: bool,
    refresh: bool,
    require_index: bool,
    encoder: &Encoder,
) -> laravel::Result<()> {
    let patch = read_patch(io::stdin().lock())?;
    let budget_tokens =
        budget_tokens.or_else(|| (require_index && budget_bytes.is_none()).then_some(2000));
    let tokenizer = if budget_tokens.is_some() {
        let name = encoder.name().to_owned();
        let directory = encoder.directory().map(Path::to_owned);
        Some(
            tokio::task::spawn_blocking(move || {
                patch_first::tokenizer(&name, directory.as_deref())
            })
            .await??,
        )
    } else {
        None
    };
    let result = patch_first::review_with_question(
        &patch,
        root,
        question,
        budget_tokens.or(budget_bytes).unwrap_or(64 * 1024),
        encoder.name(),
        tokenizer.as_ref(),
        refresh.then_some(encoder),
    )
    .await?;
    if json {
        emit_json(&result)?;
    } else {
        print!("{}", result.context);
        println!(
            "Change coverage {} ({} changes)",
            result.change_coverage,
            result.hunks.len()
        );
        println!("Index evidence {}", result.index_evidence.status);
        if result.index_evidence.omitted_sources_is_lower_bound {
            println!(
                "Optional evidence lookup reached its limit. More evidence may exist. Omitted sources at least {}.",
                result.index_evidence.omitted_sources.unwrap_or(0)
            );
        }
        if let Some(reason) = &result.index_evidence.reason {
            println!("  {reason}");
        }
        for hunk in result.hunks.iter().filter(|hunk| !hunk.shown) {
            println!(
                "  {} hunk {} — {}",
                hunk.path,
                hunk.hunk,
                hunk.reason.as_deref().unwrap_or("omitted")
            );
        }
    }
    crate::require!(
        result.change_coverage == "complete",
        "incomplete change coverage ({})",
        result.change_coverage
    );
    if require_index {
        crate::require!(
            result.index_evidence.status == "complete",
            "incomplete index evidence ({}): {}",
            result.index_evidence.status,
            result
                .index_evidence
                .reason
                .as_deref()
                .unwrap_or("index coverage is not complete")
        );
    }
    Ok(())
}
