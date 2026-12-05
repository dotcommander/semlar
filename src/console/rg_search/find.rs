//! Find candidates in the current worktree and print the best lexical excerpt.
use super::{Block, Events, load_blocks, question, rank, read_events};
use crate::{Ranking, passages, store};
use anyhow::{Context, Result, bail};
use laravel::console::command;
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// Find a source excerpt in this checkout using a question or ripgrep regex.
#[command("find")]
async fn find(
    /// Ripgrep regular expression used to select matching lines.
    #[arg(required_unless_present = "ask")]
    pattern: Option<String>,
    /// Rank matching excerpts against this question.
    #[arg(long, value_name = "QUESTION")]
    ask: Option<String>,
) -> laravel::Result<()> {
    let question = if pattern.is_none() {
        Some(question::Query::new(ask.as_deref().unwrap_or_default())?)
    } else {
        None
    };
    let query = ask.as_deref().or(pattern.as_deref()).unwrap_or_default();
    let best = top_match(pattern.as_deref(), query, question.as_ref())?;
    let mut out = io::stdout().lock();
    if let Some(hit) = best {
        writeln!(
            out,
            "{}:{}-{}",
            hit.path.display(),
            hit.start_line,
            hit.end_line
        )?;
        if question.is_some() {
            out.write_all(hit.text.as_bytes())?;
        } else {
            writeln!(out, "{}", hit.text.trim_end_matches(['\r', '\n']))?;
        }
    } else {
        writeln!(out, "No matches.")?;
    }
    Ok(())
}

pub(super) fn top_match(
    pattern: Option<&str>,
    query: &str,
    question: Option<&question::Query>,
) -> Result<Option<Block>> {
    let root = std::env::current_dir()?.canonicalize()?;
    let mut hits = match (pattern, question) {
        (Some(regex), _) => regex_blocks(&root, regex)?,
        (None, Some(parsed)) => super::local::blocks(&root, parsed)?,
        _ => bail!("provide a pattern or question"),
    };
    rank(&mut hits, query, Ranking::Lexical, false, None)?;
    if let Some(question) = question {
        // Distinct concepts dominate the existing lexical tie breaker. Repeated
        // mentions of one concept cannot outrank coverage of the whole question.
        for hit in &mut hits {
            let coverage = question.coverage(&hit.text);
            hit.score = coverage as f64 * 2.0 + hit.score;
        }
        hits.retain(|hit| hit.score >= 2.0);
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.start_byte.cmp(&b.start_byte))
        });
    }

    Ok(hits.into_iter().next())
}

fn regex_blocks(root: &Path, pattern: &str) -> Result<Vec<Block>> {
    let mut events = Events::default();
    let mut paths = Vec::new();
    let mut path_bytes = 0;
    for entry in store::source_walker(root, false, |_| true).build() {
        let entry = entry?;
        if !entry.file_type().is_some_and(|kind| kind.is_file())
            || !passages::supported(entry.path())
        {
            continue;
        }
        let path = entry.path().strip_prefix(root)?;
        // Bound argv even in large checkouts. All batches share the JSON input limits.
        path_bytes += path.as_os_str().len() + 1;
        if path_bytes > 12_000 && !paths.is_empty() {
            grep(root, pattern, &paths, &mut events)?;
            paths.clear();
            path_bytes = path.as_os_str().len() + 1;
        }
        paths.push(path.to_owned());
    }
    grep(root, pattern, &paths, &mut events)?;
    load_blocks(root, events.supplied, true)
}

fn grep(root: &Path, pattern: &str, paths: &[PathBuf], events: &mut Events) -> Result<()> {
    let mut command = Command::new("rg");
    command
        .current_dir(root)
        .args(["--no-config", "--json", "-C", "2", "-e", pattern, "--"]);
    if paths.is_empty() {
        // Validate the regex against empty stdin even when no files are eligible.
        command.arg("-");
    } else {
        command.args(paths);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .with_context(|| {
            if cfg!(target_os = "macos") {
                "Regex search requires ripgrep. Run brew install ripgrep and ensure rg is on PATH."
            } else {
                "Regex search requires ripgrep. Please install ripgrep and ensure rg is on PATH."
            }
        })?;
    let output = child.stdout.take().expect("piped ripgrep stdout");
    let result = read_events(output, root, root, events);
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    match status.code() {
        Some(0 | 1) => Ok(()),
        _ => bail!("ripgrep failed ({status}); check the regex and file diagnostics above"),
    }
}
