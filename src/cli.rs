#[path = "http.rs"]
mod http;

use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand};
use sem::{
    Embedder, MODEL, PassageKind, Ranking, SearchIndex, SearchModel, SearchOptions,
    default_index_path, default_model_dir, search_model_dir, store,
};
use std::{
    io::{self, BufRead, Read, Write},
    path::PathBuf,
};
use tokio::net::TcpListener;

#[derive(Parser)]
#[command(version, about = "Search local code and notes with source citations")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Index project directories together, or refresh all registered roots.
    Index {
        roots: Vec<PathBuf>,
        #[command(flatten)]
        index: IndexArgs,
        #[arg(long)]
        json: bool,
    },
    /// Find exact source passages across indexed projects.
    Search {
        #[arg(required_unless_present = "stdin", conflicts_with = "stdin")]
        query: Option<String>,
        /// Read one query per line and reuse the loaded model.
        #[arg(long, requires = "json")]
        stdin: bool,
        /// Include the hybrid candidate locations before the display limit.
        #[arg(long, requires = "json")]
        candidate_audit: bool,
        #[command(flatten)]
        args: QueryArgs,
    },
    /// Assemble deduplicated, source-attributed passages within a token budget.
    Context {
        query: String,
        #[arg(long, default_value_t = 2000)]
        budget: usize,
        #[command(flatten)]
        args: QueryArgs,
    },
    /// Retrieve a cited passage, optionally including verified surrounding lines.
    Get {
        handle: String,
        #[arg(long)]
        db: Option<PathBuf>,
        /// Select the default database without loading the model.
        #[arg(long, default_value = MODEL)]
        model: String,
        #[arg(long, default_value_t = 0)]
        context_lines: usize,
        #[arg(long)]
        json: bool,
    },
    /// List declarations in a cited file and directly calling tests from the same root.
    Outline {
        handle: String,
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long, default_value = MODEL)]
        model: String,
        #[arg(long)]
        json: bool,
    },
    /// Locate a failure using a diagnostic argument or piped tool output.
    Trace {
        diagnostic: Option<String>,
        #[arg(long, short = 'n', default_value_t = 3)]
        limit: usize,
        #[command(flatten)]
        output: LocalOutput,
    },
    /// Compare a cited passage with counterparts in another indexed checkout.
    Analog {
        handle: String,
        #[arg(long)]
        root: PathBuf,
        #[arg(long, short = 'n', default_value_t = 3)]
        limit: usize,
        #[command(flatten)]
        output: LocalOutput,
    },
    /// Assemble cited review context for a unified Git diff read from stdin.
    ReviewContext {
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long, default_value_t = 2000)]
        budget: usize,
        #[command(flatten)]
        index: IndexArgs,
        #[arg(long)]
        json: bool,
    },
    /// Find exact literal references grouped by code, test and note.
    Refs {
        literal: String,
        /// Maximum matching lines per kind.
        #[arg(long, short = 'n', default_value_t = 25)]
        limit: usize,
        #[command(flatten)]
        output: LocalOutput,
    },
    /// Suggest current citations for a retired handle using indexed history.
    Relocate {
        handle: String,
        #[arg(long, short = 'n', default_value_t = 5)]
        limit: usize,
        #[command(flatten)]
        output: LocalOutput,
    },
    /// Serve the local embedding model over HTTP.
    Serve {
        #[arg(long, default_value = "127.0.0.1:8787", value_name = "HOST:PORT")]
        addr: String,
        #[arg(long, default_value = MODEL, value_name = "NAME")]
        model: String,
        /// Directory containing the prepared model assets.
        #[arg(long, value_name = "PATH")]
        model_dir: Option<PathBuf>,
    },
}

#[derive(Args)]
struct LocalOutput {
    #[arg(long)]
    db: Option<PathBuf>,
    /// Select the default database without loading model assets.
    #[arg(long, default_value = MODEL)]
    model: String,
    #[arg(long)]
    json: bool,
}

impl LocalOutput {
    fn path(&self) -> Result<PathBuf> {
        self.db
            .clone()
            .map_or_else(|| default_index_path(&self.model), Ok)
    }

    fn emit(&self, value: &(impl serde::Serialize + std::fmt::Display)) -> Result<()> {
        let mut out = io::stdout().lock();
        if self.json {
            emit_json(&mut out, value)
        } else {
            write!(out, "{value}")?;
            Ok(())
        }
    }
}

// Build logs often finish with the only actionable diagnostic. Keep the tail
// while streaming so a large pipe never requires a full copy in memory.
fn diagnostic_tail() -> Result<String> {
    const MAX: usize = 64 * 1024;
    let mut tail = std::collections::VecDeque::with_capacity(MAX);
    let mut input = io::stdin().lock();
    let mut buffer = [0; 8192];
    let mut clipped = false;
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        let excess = (tail.len() + n).saturating_sub(MAX);
        if excess > 0 {
            tail.drain(..excess);
            clipped = true;
        }
        tail.extend(&buffer[..n]);
    }
    if clipped {
        eprintln!("sem trace retained the final 64 KiB of stdin");
        // The retained window may start inside a multibyte character.
        while tail.front().is_some_and(|b: &u8| b & 0xc0 == 0x80) {
            tail.pop_front();
        }
    }
    String::from_utf8(tail.into_iter().collect()).context("diagnostic must be UTF-8")
}

#[derive(Args)]
struct IndexArgs {
    /// SQLite index; defaults to a separate cache file per model.
    #[arg(long)]
    db: Option<PathBuf>,
    #[arg(long, default_value = MODEL)]
    model: String,
    #[arg(long)]
    model_dir: Option<PathBuf>,
}

impl IndexArgs {
    fn load(self) -> Result<(PathBuf, SearchModel)> {
        let db = self
            .db
            .map_or_else(|| default_index_path(&self.model), Ok)?;
        let dir = self
            .model_dir
            .map_or_else(|| search_model_dir(&self.model), Ok)?;
        Ok((db, SearchModel::load(&self.model, &dir)?))
    }
}

#[derive(Args)]
struct QueryArgs {
    #[command(flatten)]
    index: IndexArgs,
    #[arg(long, short = 'n', default_value_t = 10)]
    limit: usize,
    #[arg(long, value_enum, default_value = "hybrid")]
    mode: Ranking,
    /// Restrict both retrieval channels to these passage kinds. Repeat to combine.
    #[arg(long = "kind", value_enum)]
    kinds: Vec<PassageKind>,
    /// Expand hybrid candidates with a bounded file-ranking pass.
    #[arg(long)]
    file_pass: bool,
    #[arg(long)]
    json: bool,
}

fn emit_json(out: &mut impl Write, value: &impl serde::Serialize) -> Result<()> {
    serde_json::to_writer(&mut *out, value)?;
    writeln!(out)?;
    Ok(())
}

#[tokio::main]
pub(crate) async fn run() -> Result<()> {
    match Cli::parse().command {
        Command::Trace {
            diagnostic,
            limit,
            output,
        } => {
            let text = match diagnostic {
                Some(text) => text,
                None => diagnostic_tail()?,
            };
            output.emit(&sem::trace::trace(&output.path()?, &text, limit)?)
        }
        Command::Refs {
            literal,
            limit,
            output,
        } => output.emit(&sem::refs::refs(&output.path()?, &literal, limit)?),
        Command::Analog {
            handle,
            root,
            limit,
            output,
        } => output.emit(&sem::analog::analog(
            &output.path()?,
            &handle,
            &root,
            limit,
        )?),
        Command::Relocate {
            handle,
            limit,
            output,
        } => output.emit(&sem::relocate::relocate(&output.path()?, &handle, limit)?),
        Command::ReviewContext {
            root,
            budget,
            index,
            json,
        } => {
            let mut patch = String::new();
            const MAX_PATCH: u64 = 8 * 1024 * 1024;
            io::stdin()
                .lock()
                .take(MAX_PATCH + 1)
                .read_to_string(&mut patch)?;
            ensure!(patch.len() as u64 <= MAX_PATCH, "diff exceeds 8 MiB");
            let (db, model) = index.load()?;
            let review =
                sem::review_context::review_context(&db, &patch, root.as_deref(), budget, &model)?;
            if json {
                emit_json(&mut io::stdout().lock(), &review)?;
            } else {
                print!("{}", review.context);
                for hunk in review.unmatched_hunks {
                    eprintln!("{}:{}: {}", hunk.path, hunk.new_start, hunk.reason);
                }
            }
            Ok(())
        }
        Command::Outline {
            handle,
            db,
            model,
            json,
        } => {
            let db = db.map_or_else(|| default_index_path(&model), Ok)?;
            let outline = sem::evidence::outline(&db, &handle)?;
            let mut out = io::stdout().lock();
            if json {
                emit_json(&mut out, &outline)?;
            } else {
                writeln!(out, "{}", outline.path)?;
                for declaration in outline.declarations {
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
        Command::Get {
            handle,
            db,
            model,
            context_lines,
            json,
        } => {
            let db = db.map_or_else(|| default_index_path(&model), Ok)?;
            let result = sem::evidence::get(&db, &handle, context_lines)?;
            if json {
                emit_json(&mut io::stdout().lock(), &result)?;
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
        Command::Serve {
            addr,
            model,
            model_dir,
        } => serve(addr, model, model_dir).await,
        Command::Index { roots, index, json } => {
            let (db, model) = index.load()?;
            let stats = store::refresh(&db, &roots, &model)?;
            if json {
                emit_json(&mut io::stdout().lock(), &stats)?;
            } else {
                println!(
                    "{} files, {} passages in {}. Computed {} new embeddings.",
                    stats.total_files,
                    stats.total_passages,
                    db.display(),
                    stats.new_embeddings
                );
            }
            Ok(())
        }
        Command::Search {
            query,
            stdin,
            candidate_audit,
            args,
        } => {
            let (db, model) = args.index.load()?;
            let index = SearchIndex::open(&db, model)?;
            let mut out = io::stdout().lock();
            let mut run = |q: &str| -> Result<()> {
                let result = index.search_with_options(
                    q,
                    args.limit,
                    args.mode,
                    SearchOptions {
                        kinds: &args.kinds,
                        file_pass: args.file_pass,
                        candidate_audit,
                    },
                )?;
                if args.json {
                    emit_json(&mut out, &result)?;
                } else {
                    for hit in result.hits {
                        writeln!(
                            out,
                            "{}:{}-{} [{}] {}\n{}\n",
                            hit.path,
                            hit.start_line,
                            hit.end_line,
                            hit.kind,
                            hit.symbol,
                            hit.text.trim_end()
                        )?;
                    }
                }
                out.flush()?;
                Ok(())
            };
            if stdin {
                for line in io::stdin().lock().lines() {
                    run(&line?)?;
                }
            } else {
                run(&query.context("missing query")?)?;
            }
            Ok(())
        }
        Command::Context {
            query,
            budget,
            args,
        } => {
            let (db, model) = args.index.load()?;
            let result = SearchIndex::open(&db, model)?.context_with_options(
                &query,
                budget,
                args.limit,
                args.mode,
                SearchOptions {
                    kinds: &args.kinds,
                    file_pass: args.file_pass,
                    candidate_audit: false,
                },
            )?;
            if args.json {
                emit_json(&mut io::stdout().lock(), &result)?;
            } else {
                print!("{}", result.context);
            }
            Ok(())
        }
    }
}

async fn serve(addr: String, model: String, model_dir: Option<PathBuf>) -> Result<()> {
    ensure!(
        model == MODEL,
        "unsupported model {model:?}; use --model {MODEL}"
    );
    let dir = match model_dir {
        Some(path) => path,
        None => default_model_dir()?,
    };
    let engine = Embedder::load(&dir).with_context(|| {
        format!(
            "loading {} (run scripts/setup-model or pass --model-dir PATH)",
            dir.display()
        )
    })?;
    let listener = TcpListener::bind(&addr)
        .await
        .with_context(|| format!("binding {addr}"))?;
    eprintln!("Serving {MODEL} at http://{}", listener.local_addr()?);
    axum::serve(listener, http::router(engine))
        .with_graceful_shutdown(async {
            tokio::signal::ctrl_c()
                .await
                .expect("install SIGINT handler")
        })
        .await?;
    Ok(())
}
