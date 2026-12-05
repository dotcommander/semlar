//! Application console workflows registered by Laravel.
mod ask;
mod cluster;
mod impact;
mod index_setup;
pub(crate) mod model;
mod rg_search;
use crate::{PassageKind, Ranking, SearchIndex, SearchOptions, services::Encoder, store};
use anyhow::{Context, Result};
use laravel::{
    console::{Console, clap, command},
    container::Inject,
};
use std::{
    io::{self, IsTerminal, Read, Write},
    path::PathBuf,
};

/// List Semlar commands.
#[command("list")]
async fn list() -> laravel::Result<()> {
    let catalog = laravel::console::commands();
    let mut commands: Vec<_> = catalog
        .get_subcommands()
        .filter(|cmd| !cmd.is_hide_set() && !cmd.get_name().contains(':'))
        .collect();
    commands.sort_by_key(|cmd| cmd.get_name());
    let mut out = io::stdout().lock();
    writeln!(out, "Semlar {} commands\n", env!("CARGO_PKG_VERSION"))?;
    for cmd in commands {
        let about = cmd.get_about().cloned().unwrap_or_default();
        writeln!(out, "  {:15} {about}", cmd.get_name())?;
    }
    Ok(())
}

#[derive(clap::Args)]
struct QueryArgs {
    /// Maximum results to return.
    #[arg(long, default_value_t = 10)]
    limit: usize,
    /// Rank by keyword matches (lexical), embeddings (semantic), or both (hybrid).
    #[arg(long, value_enum, default_value = "hybrid")]
    mode: Ranking,
    /// Restrict results to these source kinds. Repeat to combine.
    #[arg(long = "kind", value_name = "KIND", value_enum)]
    kinds: Vec<PassageKind>,
    /// Restrict the search to this project directory.
    #[arg(long)]
    root: Option<String>,
    /// Search a subdirectory of --root in the index.
    #[arg(long, value_name = "DIR", requires = "root")]
    dir: Option<String>,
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
            dir: self.dir.as_deref(),
            explain,
            rerank: self.rerank,
        }
    }
}

pub(crate) fn emit_json(value: &impl serde::Serialize) -> Result<()> {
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

/// Index project directories, or refresh previously registered roots.
#[command("index")]
async fn index(
    /// Directories to index. Use . for this project, or omit to refresh all registered roots.
    roots: Vec<PathBuf>,
    /// Print machine-readable JSON.
    #[arg(long)]
    json: bool,
    /// Select Markdown and plain-text files for the named roots and future refreshes.
    #[arg(long)]
    notes_only: bool,
    /// Include visible files excluded by ignore rules and built-in directory exclusions.
    #[arg(long, conflicts_with = "respect_ignores")]
    include_ignored: bool,
    /// Restore ignore rules for the named roots on this and future refreshes.
    #[arg(long)]
    respect_ignores: bool,
    encoder: Inject<Encoder>,
    migrations: Inject<laravel::db::Migrations>,
    console: &mut Console,
) -> laravel::Result<()> {
    crate::require!(
        !roots.is_empty() || !(notes_only || include_ignored || respect_ignores),
        "admission flags require at least one explicit root directory"
    );
    let ignore_policy = if include_ignored {
        Some(true)
    } else if respect_ignores {
        Some(false)
    } else {
        None
    };
    encoder.indexed_name()?;
    let interaction = !json && !console.no_interaction;
    index_setup::prepare_database(&migrations, interaction).await?;
    model::prepare_index_model(&encoder, interaction)?;
    let model = encoder.load_indexed().await?;
    let stats = store::refresh_with_admission(&roots, &model, notes_only, ignore_policy).await?;
    if json {
        emit_json(&stats)?;
    } else {
        println!(
            "{} files, {} passages. Computed {} new embeddings.",
            stats.total_files, stats.total_passages, stats.new_embeddings
        );
        if stats.skipped_files > 0 {
            println!(
                "Skipped {} {} containing invalid UTF-8 or NUL bytes.",
                stats.skipped_files,
                if stats.skipped_files == 1 {
                    "file"
                } else {
                    "files"
                }
            );
        }
        index_setup::print_searches(&stats.refreshed_paths);
    }
    Ok(())
}

/// Show whether a directory is indexed and which generation is available.
#[command("status")]
async fn status(
    #[arg(long)] root: PathBuf,
    /// Print machine-readable JSON.
    #[arg(long)]
    json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    let status = crate::registered_root::status(encoder.indexed_name()?, &root).await?;
    if json {
        emit_json(&status)?;
    } else {
        println!(
            "{}: registered={}, generation={}, notes_only={}, include_ignored={}",
            status.root,
            status.registered,
            status.generation,
            status.notes_only,
            status.include_ignored
        );
    }
    Ok(())
}

/// Forget one registered root and retire its citations for the selected model.
#[command("forget")]
async fn forget(
    root: PathBuf,
    /// Print machine-readable JSON.
    #[arg(long)]
    json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    let result = store::forget(encoder.indexed_name()?, &root).await?;
    if json {
        emit_json(&result)?;
    } else {
        println!(
            "{}: removed {} roots, {} files and {} passages",
            result.root, result.roots, result.files, result.passages
        );
    }
    Ok(())
}

/// Find cited passages in the index or rank matches from ripgrep.
#[command(
    "search",
    after_help = "Examples:
  Search an indexed project
    semlar search 'How are retries handled?' --root .

  Rank current Rust functions without an index or model
    rg --json -t rust 'retry' . |
      semlar search 'When do retries stop?' --rg-json - --function-context --mode lexical

  Run a file of questions against the index (one JSON result per line)
    semlar search --stdin --json < questions.txt"
)]
async fn search(
    /// Question or keywords. Quote a multiword query.
    #[arg(required_unless_present = "stdin", conflicts_with = "stdin")]
    query: Option<String>,
    /// Read one query per line, returning one JSON result per query.
    #[arg(long, requires = "json")]
    stdin: bool,
    /// Read matches from an rg --json file. Use - for a pipe. --root defaults to . in this mode.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["stdin", "kinds", "rerank", "dir"])]
    rg_json: Option<PathBuf>,
    /// With --rg-json, show the Rust function around a hit (up to 2,048 bytes of expansion).
    #[arg(long, requires = "rg_json")]
    function_context: bool,
    /// Show the ranking evidence for each hit.
    #[arg(long)]
    explain: bool,
    /// Search every indexed root, including when inside an indexed checkout.
    #[arg(long, conflicts_with_all = ["root", "rg_json"])]
    all_roots: bool,
    #[command(flatten)] args: QueryArgs,
    encoder: Inject<Encoder>,
    console: &mut Console,
) -> laravel::Result<()> {
    if let Some(input) = rg_json {
        rg_search::run(
            &input,
            query.as_deref().context("missing query")?,
            &args,
            function_context,
            explain,
            &encoder,
        )
        .await?;
        return Ok(());
    }
    let model = encoder.indexed_name()?;
    let mut args = args;
    let interactive = !stdin
        && !args.json
        && !console.no_interaction
        && io::stdin().is_terminal()
        && io::stdout().is_terminal();
    if interactive && args.root.is_none() && !all_roots {
        args.root = crate::registered_root::nearest_ancestor(model, &std::env::current_dir()?)
            .await?
            .map(|root| root.to_string_lossy().into_owned());
    }
    let index = SearchIndex::new(model)?;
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
            if interactive {
                match &args.root {
                    Some(root) => writeln!(
                        out,
                        "Searching {}",
                        PathBuf::from(root)
                            .canonicalize()
                            .unwrap_or_else(|_| PathBuf::from(root))
                            .display()
                    )?,
                    None => writeln!(out, "Searching all indexed roots")?,
                }
            }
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

/// Collect cited passages that fit a token budget.
#[command("context")]
async fn context(
    /// Question or keywords to search for.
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
    /// Citation handle printed by Semlar.
    handle: String,
    /// Include this many surrounding lines on each side.
    #[arg(long, default_value_t = 0)]
    context_lines: usize,
    /// Verify a patch citation against this unified diff. Use - for stdin.
    #[arg(long)]
    patch: Option<PathBuf>,
    /// Print machine-readable JSON.
    #[arg(long)]
    json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    if handle.starts_with("patch1-") {
        return crate::review_client::get_patch(&handle, patch.as_deref(), context_lines, json);
    }
    crate::require!(patch.is_none(), "--patch requires a patch1 citation");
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
    /// Citation handle printed by Semlar.
    handle: String,
    /// Print machine-readable JSON.
    #[arg(long)]
    json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    let result = crate::evidence::outline(encoder.indexed_name()?, &handle).await?;
    if json {
        emit_json(&result)?;
    } else {
        let mut out = io::stdout().lock();
        writeln!(out, "{}", result.path)?;
        if let Some(limitation) = result.limitation {
            writeln!(out, "{limitation}")?;
        }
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
    /// Exact text to look for in indexed passages.
    literal: String,
    #[arg(long)] root: Option<PathBuf>,
    #[arg(long, default_value_t = 25)] limit: usize,
    /// Print machine-readable JSON.
    #[arg(long)]
    json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    emit(
        &crate::refs::refs_in_root(encoder.indexed_name()?, &literal, limit, root.as_deref())
            .await?,
        json,
    )?;
    Ok(())
}

/// Find passages with similar vectors in another indexed root.
#[command("analog")]
async fn analog(
    /// Citation handle printed by Semlar.
    handle: String,
    #[arg(long)] root: PathBuf,
    #[arg(long, default_value_t = 3)] limit: usize,
    /// Print machine-readable JSON.
    #[arg(long)]
    json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    emit(
        &crate::analog::analog(encoder.indexed_name()?, &handle, &root, limit).await?,
        json,
    )?;
    Ok(())
}

/// Locate a diagnostic or cite exact syntactic call targets in the index.
#[command("trace")]
async fn trace(
    /// Diagnostic containing a file and line. Omit to read a build or test log from stdin.
    diagnostic: Option<String>,
    /// Match a terminal name or exact written target instead of reading a diagnostic.
    #[arg(long, conflicts_with = "diagnostic")]
    call: Option<String>,
    #[arg(long)] root: Option<PathBuf>,
    #[arg(long, default_value_t = 3)] limit: usize,
    /// Print machine-readable JSON.
    #[arg(long)]
    json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    if let Some(target) = call {
        let result =
            crate::call_sites::lookup(encoder.indexed_name()?, &target, limit, root.as_deref())
                .await?;
        emit(&result, json)?;
        return Ok(());
    }
    let diagnostic = match diagnostic {
        Some(text) => text,
        None => diagnostic_tail()?,
    };
    emit(
        &crate::trace::trace_in_root(encoder.indexed_name()?, &diagnostic, limit, root.as_deref())
            .await?,
        json,
    )?;
    Ok(())
}

/// Read a Git diff from stdin and return cited hunks. An index is optional.
#[command("review")]
async fn review(
    #[arg(long)] root: Option<PathBuf>,
    #[arg(
        long,
        value_name = "TEXT",
        help = "Rank hunks by terms in this review question"
    )]
    question: Option<String>,
    /// Maximum bytes of review context.
    #[arg(long, conflicts_with = "budget")]
    budget_bytes: Option<usize>,
    /// Measure the context budget in tokens using the local tokenizer.
    #[arg(long, conflicts_with = "budget_bytes")]
    budget: Option<usize>,
    /// Print machine-readable JSON.
    #[arg(long)]
    json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    crate::review_client::review(
        root.as_deref(),
        question.as_deref(),
        budget_bytes,
        budget,
        json,
        &encoder,
    )
    .await
}

/// Assemble cited review context for a unified Git diff read from stdin.
#[command("review-context")]
async fn review_context(
    #[arg(long)] root: Option<PathBuf>,
    #[arg(long, default_value_t = 2000)] budget: usize,
    /// Print machine-readable JSON.
    #[arg(long)]
    json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    crate::review_client::context(root.as_deref(), budget, json, &encoder).await
}

/// Suggest current citations for a retired handle using index history.
#[command("relocate")]
async fn relocate(
    /// Citation handle printed by Semlar.
    handle: String,
    #[arg(long, default_value_t = 5)] limit: usize,
    /// Print machine-readable JSON.
    #[arg(long)]
    json: bool,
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
