//! Find candidates in the current worktree and print the best lexical excerpt.
use super::{Events, load_blocks, question, rank, read_events};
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
    /// Emit worktree hits as JSON.
    #[arg(long)]
    json: bool,
    /// Maximum number of excerpts.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..=100))]
    limit: u16,
    /// Directory to search.
    #[arg(long, default_value = ".")]
    root: PathBuf,
    /// Relative subdirectory within the search root.
    #[arg(long)]
    dir: Option<String>,
    /// Include lexical score details.
    #[arg(long)]
    explain: bool,
) -> laravel::Result<()> {
    let question = if pattern.is_none() {
        Some(question::Query::new(ask.as_deref().unwrap_or_default())?)
    } else {
        ask.as_deref().and_then(|q| question::Query::new(q).ok())
    };
    let root = root.canonicalize().context("resolving find root")?;
    crate::require!(root.is_dir(), "find root must be a directory");
    let root_string = root.to_string_lossy();
    let directory = crate::SearchOptions {
        root: Some(&root_string),
        dir: dir.as_deref(),
        ..Default::default()
    }
    .relative_directory()?;
    let directory = directory.map(|directory| root.join(directory));
    let mut hits = candidates(
        &root,
        pattern.as_deref(),
        question.as_ref(),
        directory.as_deref(),
    )?;
    rank(
        &mut hits,
        ask.as_deref().or(pattern.as_deref()).unwrap_or_default(),
        Ranking::Lexical,
        explain,
    )
    .await?;
    if let Some(question) = question {
        rank_question(&mut hits, &question, pattern.is_none());
    }

    hits.truncate(usize::from(limit));
    if json {
        super::super::emit_json(
            &serde_json::json!({"source": "worktree", "root": root, "hits": hits}),
        )?;
        return Ok(());
    }
    let mut out = io::stdout().lock();
    if hits.is_empty() {
        writeln!(out, "No matches.")?;
    }
    let hit_count = hits.len();
    for (index, hit) in hits.into_iter().enumerate() {
        writeln!(
            out,
            "{}:{}-{}",
            hit.path.display(),
            hit.start_line,
            hit.end_line
        )?;
        if pattern.is_none() {
            out.write_all(hit.text.as_bytes())?;
            if !hit.text.ends_with('\n') && (hit.explanation.is_some() || index + 1 < hit_count) {
                writeln!(out)?;
            }
        } else {
            writeln!(out, "{}", hit.text.trim_end_matches(['\r', '\n']))?;
        }
        if let Some(scores) = hit.explanation {
            writeln!(
                out,
                "  score {:.3} lexical {:.3}",
                hit.score,
                scores.lexical.unwrap_or_default()
            )?;
        }
    }
    Ok(())
}

fn grep(root: &Path, pattern: &str, paths: &[PathBuf], events: &mut Events) -> Result<()> {
    let mut command = Command::new("rg");
    command
        .current_dir(root)
        .args(["--no-config", "--json", "-C", "2"]);
    command.args(["-e", pattern]);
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
    let result = read_events(output, root, root, root, events);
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

fn candidates(
    root: &Path,
    pattern: Option<&str>,
    question: Option<&question::Query>,
    directory: Option<&Path>,
) -> Result<Vec<super::Block>> {
    if pattern.is_none() {
        return super::local::blocks(
            root,
            question.context("provide a pattern or question")?,
            directory,
        );
    }
    let pattern = pattern.expect("question-only candidates returned above");
    let mut events = Events::default();
    let mut paths = Vec::new();
    let mut path_bytes = 0;
    let selected = directory.map(Path::to_owned);
    for entry in store::source_walker(root, false, move |path| {
        selected
            .as_ref()
            .is_none_or(|directory| path.starts_with(directory) || directory.starts_with(path))
    })
    .build()
    {
        let entry = entry?;
        if !entry.file_type().is_some_and(|kind| kind.is_file())
            || !passages::supported(entry.path())
            || !passages::admitted_size(entry.path(), entry.metadata()?.len())
            || directory.is_some_and(|directory| !entry.path().starts_with(directory))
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

fn rank_question(hits: &mut Vec<super::Block>, question: &question::Query, require_coverage: bool) {
    // Distinct concepts dominate the existing lexical tie breaker. Repeated
    // mentions of one concept cannot outrank coverage of the whole question.
    for hit in hits.iter_mut() {
        let coverage = question.coverage(&hit.text);
        hit.score = coverage as f64 * 2.0 + hit.score;
    }
    if require_coverage {
        hits.retain(|hit| hit.score >= 2.0);
    }
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.start_byte.cmp(&b.start_byte))
    });
}

pub(in crate::console) async fn find_question(
    query: &str,
    question: &question::Query,
) -> laravel::Result<Option<super::super::ask::Answer>> {
    let root = std::env::current_dir()?.canonicalize()?;
    let mut hits = candidates(&root, None, Some(question), None)?;
    rank(&mut hits, query, Ranking::Lexical, false).await?;
    rank_question(&mut hits, question, true);
    Ok(hits
        .into_iter()
        .next()
        .map(|hit| super::super::ask::Answer {
            path: hit.path,
            start_line: hit.start_line,
            end_line: hit.end_line,
            text: hit.text,
        }))
}
