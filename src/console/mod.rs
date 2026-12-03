//! Application console workflows registered by Laravel.
mod impact;
use crate::{PassageKind, Ranking, SearchIndex, SearchOptions, services::Encoder, store};
use anyhow::{Context, Result};
use laravel::{
    console::{clap, command},
    container::Inject,
};
use std::{
    io::{self, Read, Write},
    path::PathBuf,
};

#[derive(clap::Parser)]
#[command(name = "serve", hide = true, disable_help_flag = true)]
pub(crate) struct RetiredServe;

#[command]
impl RetiredServe {
    async fn handle(self) -> laravel::Result<()> {
        crate::fail!("start the server by running semlar without a subcommand")
    }
}

#[derive(clap::Args)]
struct QueryArgs {
    /// Maximum number of returned passages.
    #[arg(long, default_value_t = 10)]
    limit: usize,
    /// Laravel ranking mode.
    #[arg(long, value_enum, default_value = "hybrid")]
    mode: Ranking,
    /// Restrict results to these source kinds. Repeat to combine.
    #[arg(long = "kind", value_enum)]
    kinds: Vec<PassageKind>,
    /// Restrict results to an indexed source root.
    #[arg(long)]
    root: Option<String>,
    /// Enable or disable passage reranking in hybrid mode.
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    rerank: Option<bool>,
    /// Print machine-readable JSON.
    #[arg(long)]
    json: bool,
}

impl QueryArgs {
    fn options(&self, explain: bool) -> SearchOptions<'_> {
        SearchOptions {
            kinds: &self.kinds,
            root: self.root.as_deref(),
            explain,
            rerank: self.rerank,
        }
    }
}

fn emit_json(value: &impl serde::Serialize) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, value)?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

fn emit(value: &(impl serde::Serialize + std::fmt::Display), json: bool) -> Result<()> {
    if json {
        emit_json(value)
    } else {
        let mut out = io::stdout().lock();
        write!(out, "{value}")?;
        Ok(())
    }
}

/// Index source directories together, or refresh all roots registered for this model.
#[command("index")]
async fn index(
    roots: Vec<PathBuf>,
    #[arg(long)] json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    let model = encoder.load_indexed().await?;
    let stats = store::refresh(&roots, &model).await?;
    if json {
        emit_json(&stats)?;
    } else {
        println!(
            "{} files, {} passages. Computed {} new embeddings.",
            stats.total_files, stats.total_passages, stats.new_embeddings
        );
    }
    Ok(())
}

/// Find source passages through Laravel Search.
#[command("search")]
async fn search(
    #[arg(required_unless_present = "stdin", conflicts_with = "stdin")] query: Option<String>,
    /// Read one query per line, returning one JSON result per query.
    #[arg(long, requires = "json")]
    stdin: bool,
    /// Show the ranking evidence for each hit.
    #[arg(long)]
    explain: bool,
    #[command(flatten)] args: QueryArgs,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    let index = SearchIndex::new(encoder.indexed_name()?)?;
    if stdin {
        loop {
            let mut line = String::new();
            if io::stdin().read_line(&mut line)? == 0 {
                break;
            }
            let query = line.trim_end_matches(['\r', '\n']);
            let result = index
                .search_with_options(query, args.limit, args.mode, args.options(explain))
                .await?;
            emit_json(&result)?;
        }
    } else {
        let result = index
            .search_with_options(
                &query.context("missing query")?,
                args.limit,
                args.mode,
                args.options(explain),
            )
            .await?;
        if args.json {
            emit_json(&result)?;
        } else {
            let mut out = io::stdout().lock();
            for hit in result.hits {
                writeln!(
                    out,
                    "{}:{}-{} [{}] {}  {}\n{}\n",
                    hit.path,
                    hit.start_line,
                    hit.end_line,
                    hit.kind,
                    hit.symbol,
                    hit.handle,
                    hit.text.trim_end()
                )?;
                if let Some(explanation) = hit.explanation {
                    writeln!(out, "  {explanation}\n")?;
                }
            }
        }
    }
    Ok(())
}

/// Assemble cited passages within a tokenizer-measured token budget.
#[command("context")]
async fn context(
    query: String,
    #[arg(long, default_value_t = 2000)] budget: usize,
    #[command(flatten)] args: QueryArgs,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    let model = encoder.load_indexed().await?;
    let result = SearchIndex::new(model.name())?
        .context_with_options(
            &query,
            budget,
            args.limit,
            args.mode,
            args.options(false),
            &model,
        )
        .await?;
    if args.json {
        emit_json(&result)?;
    } else {
        print!("{}", result.context);
    }
    Ok(())
}

/// Retrieve a cited passage and optional verified surrounding lines.
#[command("get")]
async fn get(
    handle: String,
    #[arg(long, default_value_t = 0)] context_lines: usize,
    #[arg(long)] json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    let result = crate::evidence::get(encoder.indexed_name()?, &handle, context_lines).await?;
    if json {
        emit_json(&result)?;
    } else {
        println!(
            "{}:{}-{} [{}] {}\n{}",
            result.path,
            result.start_line,
            result.end_line,
            result.kind,
            result.symbol,
            result.text
        );
    }
    Ok(())
}

/// List declarations in a cited file and tests that directly call them.
#[command("outline")]
async fn outline(
    handle: String,
    #[arg(long)] json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    let result = crate::evidence::outline(encoder.indexed_name()?, &handle).await?;
    if json {
        emit_json(&result)?;
    } else {
        let mut out = io::stdout().lock();
        writeln!(out, "{}", result.path)?;
        for declaration in result.declarations {
            writeln!(
                out,
                "  {} [{}] {}  {}",
                declaration.declaration_line,
                declaration.kind,
                declaration.signature,
                declaration.handle
            )?;
            for test in declaration.tests {
                writeln!(
                    out,
                    "    test {}:{} {}  {}",
                    test.path, test.declaration_line, test.symbol, test.handle
                )?;
            }
        }
    }
    Ok(())
}

/// Find exact literal references grouped by code, test and note.
#[command("refs")]
async fn refs(
    literal: String,
    #[arg(long, default_value_t = 25)] limit: usize,
    #[arg(long)] json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    emit(
        &crate::refs::refs(encoder.indexed_name()?, &literal, limit).await?,
        json,
    )?;
    Ok(())
}

/// Compare a citation with counterparts in another indexed root.
#[command("analog")]
async fn analog(
    handle: String,
    #[arg(long)] root: PathBuf,
    #[arg(long, default_value_t = 3)] limit: usize,
    #[arg(long)] json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    emit(
        &crate::analog::analog(encoder.indexed_name()?, &handle, &root, limit).await?,
        json,
    )?;
    Ok(())
}

/// Locate a failure using a diagnostic argument or piped tool output.
#[command("trace")]
async fn trace(
    diagnostic: Option<String>,
    #[arg(long, default_value_t = 3)] limit: usize,
    #[arg(long)] json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    let diagnostic = match diagnostic {
        Some(text) => text,
        None => diagnostic_tail()?,
    };
    emit(
        &crate::trace::trace(encoder.indexed_name()?, &diagnostic, limit).await?,
        json,
    )?;
    Ok(())
}

/// Assemble cited review context for a unified Git diff read from stdin.
#[command("review-context")]
async fn review_context(
    #[arg(long)] root: Option<PathBuf>,
    #[arg(long, default_value_t = 2000)] budget: usize,
    #[arg(long)] json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    const MAX_PATCH: u64 = 8 * 1024 * 1024;
    let mut patch = String::new();
    io::stdin()
        .lock()
        .take(MAX_PATCH + 1)
        .read_to_string(&mut patch)?;
    crate::require!(patch.len() as u64 <= MAX_PATCH, "diff exceeds 8 MiB");
    let model = encoder.load_indexed().await?;
    let result =
        crate::review_context::review_context(&patch, root.as_deref(), budget, &model).await?;
    if json {
        emit_json(&result)?;
    } else {
        print!("{}", result.context);
        for hunk in result.unmatched_hunks {
            eprintln!("{}:{}: {}", hunk.path, hunk.new_start, hunk.reason);
        }
    }
    Ok(())
}

/// Suggest current citations for a retired handle using index history.
#[command("relocate")]
async fn relocate(
    handle: String,
    #[arg(long, default_value_t = 5)] limit: usize,
    #[arg(long)] json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    emit(
        &crate::relocate::relocate(encoder.indexed_name()?, &handle, limit).await?,
        json,
    )?;
    Ok(())
}

// Build logs often finish with the actionable diagnostic. Keep a bounded tail.
fn diagnostic_tail() -> Result<String> {
    const MAX: usize = 64 * 1024;
    let mut tail = std::collections::VecDeque::with_capacity(MAX);
    let mut input = io::stdin().lock();
    let mut buffer = [0; 8192];
    let mut clipped = false;
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        let excess = (tail.len() + count).saturating_sub(MAX);
        if excess > 0 {
            tail.drain(..excess);
            clipped = true;
        }
        tail.extend(&buffer[..count]);
    }
    if clipped {
        eprintln!("semlar trace retained the final 64 KiB of stdin");
        while tail.front().is_some_and(|byte: &u8| byte & 0xc0 == 0x80) {
            tail.pop_front();
        }
    }
    String::from_utf8(tail.into_iter().collect()).context("diagnostic must be UTF-8")
}
