//! Find candidates in the current worktree and print the best lexical excerpt.
use super::{Events, load_blocks, question, rank, read_events};
use crate::{Ranking, passages, services::Encoder, store};
use anyhow::{Context, Result, bail};
use laravel::{console::command, container::Inject};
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
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    let question = if pattern.is_none() {
        Some(question::Query::new(ask.as_deref().unwrap_or_default())?)
    } else {
        None
    };
    let root = std::env::current_dir()?.canonicalize()?;
    let mut events = Events::default();
    let mut paths = Vec::new();
    let mut path_bytes = 0;
    for entry in store::source_walker(&root, false, |_| true).build() {
        let entry = entry?;
        if !entry.file_type().is_some_and(|kind| kind.is_file())
            || !passages::supported(entry.path())
        {
            continue;
        }
        let path = entry.path().strip_prefix(&root)?;
        // Bound argv even in large checkouts. All batches share the JSON input limits.
        path_bytes += path.as_os_str().len() + 1;
        if path_bytes > 12_000 && !paths.is_empty() {
            grep(
                &root,
                pattern.as_deref(),
                question.as_ref(),
                &paths,
                &mut events,
            )?;
            paths.clear();
            path_bytes = path.as_os_str().len() + 1;
        }
        paths.push(path.to_owned());
    }
    grep(
        &root,
        pattern.as_deref(),
        question.as_ref(),
        &paths,
        &mut events,
    )?;
    let mut hits = load_blocks(&root, events.supplied, true)?;
    rank(
        &mut hits,
        ask.as_deref().or(pattern.as_deref()).unwrap_or_default(),
        Ranking::Lexical,
        false,
        &encoder,
    )
    .await?;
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

    let mut out = io::stdout().lock();
    if let Some(hit) = hits.first() {
        writeln!(
            out,
            "{}:{}-{}",
            hit.path.display(),
            hit.start_line,
            hit.end_line
        )?;
        writeln!(out, "{}", hit.text.trim_end_matches(['\r', '\n']))?;
    } else {
        writeln!(out, "No matches.")?;
    }
    Ok(())
}

fn grep(
    root: &Path,
    pattern: Option<&str>,
    question: Option<&question::Query>,
    paths: &[PathBuf],
    events: &mut Events,
) -> Result<()> {
    let mut command = Command::new("rg");
    command
        .current_dir(root)
        .args(["--no-config", "--json", "-C", "2"]);
    if let Some(pattern) = pattern {
        command.args(["-e", pattern]);
    } else if let Some(question) = question {
        command.args(["--fixed-strings", "--ignore-case"]);
        for candidate in question.candidates() {
            command.args(["-e", candidate]);
        }
    }
    command.arg("--");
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
        .context("could not start rg; install ripgrep and make sure rg is on PATH")?;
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
