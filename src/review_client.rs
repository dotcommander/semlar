//! Patch-review client commands over Semlar's cited retrieval library.
pub mod patch_first;
pub mod workflow;
use crate::{console::emit_json, services::Encoder};
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    process::ExitCode,
};

#[derive(Parser)]
#[command(
    name = "semlar-review",
    about = "Retrieve cited context for a unified diff"
)]
struct Client {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Assemble context for a unified diff read from stdin.
    Context {
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long, default_value_t = 2000)]
        budget: usize,
        #[arg(long)]
        json: bool,
    },
    /// Verify a patch citation against its original unified diff.
    Get {
        handle: String,
        /// Read the original patch from this file. Use - for stdin.
        #[arg(long)]
        patch: PathBuf,
        #[arg(long)]
        json: bool,
    },
}

/// Run the patch client. Existing Semlar commands use the same handlers.
pub fn run() -> ExitCode {
    let result = match Client::parse().command {
        Command::Get {
            handle,
            patch,
            json,
        } => get_patch(&handle, Some(&patch), 0, json),
        Command::Context { root, budget, json } => run_context(root, budget, json),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run_context(root: Option<PathBuf>, budget: usize, json: bool) -> laravel::Result<()> {
    let app = crate::configure()
        .try_create()
        .map_err(anyhow::Error::from)?;
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        app.boot().await?;
        app.scope(async || {
            let encoder = laravel::resolve::<Encoder>().await?;
            context(root.as_deref(), budget, json, &encoder).await
        })
        .await
    })
}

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

pub(crate) async fn context(
    root: Option<&Path>,
    budget: usize,
    json: bool,
    encoder: &Encoder,
) -> laravel::Result<()> {
    let patch = read_patch(io::stdin().lock())?;
    let model = encoder.load_indexed().await?;
    let result = workflow::review_context(&patch, root, budget, &model).await?;
    if json {
        emit_json(&result)?;
    } else {
        print!("{}", result.context);
        println!("Review coverage: {}", result.status);
        if result.omitted_sources_is_lower_bound {
            println!(
                "Optional evidence lookup reached its limit. More evidence may exist. Omitted sources at least {}.",
                result.omitted_sources
            );
        }
        for hunk in &result.hunks {
            println!(
                "  {}:{} {}{}",
                hunk.path,
                hunk.new_start,
                hunk.status,
                hunk.reason
                    .as_ref()
                    .map(|reason| format!(" ({reason})"))
                    .unwrap_or_default()
            );
        }
    }
    crate::require!(
        result.status == "complete",
        "incomplete review coverage ({})",
        result.status
    );
    Ok(())
}

/// Review patch evidence with optional indexed enrichment.
pub(crate) async fn review(
    root: Option<&Path>,
    question: Option<&str>,
    budget_bytes: Option<usize>,
    budget_tokens: Option<usize>,
    json: bool,
    refresh: bool,
    encoder: &Encoder,
) -> laravel::Result<()> {
    let patch = read_patch(io::stdin().lock())?;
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
    Ok(())
}
