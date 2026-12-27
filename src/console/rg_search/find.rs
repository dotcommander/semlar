//! Find candidates in the current worktree and print the best lexical excerpt.
use super::{question, rank};
use crate::Ranking;
use anyhow::{Context, Result};
use laravel::console::command;
use regex::bytes::RegexBuilder;
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
};

/// Find a source excerpt in this checkout using a question or regular expression.
#[command("find")]
async fn find(
    /// Regular expression used to select matching lines.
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

fn candidates(
    root: &Path,
    pattern: Option<&str>,
    question: Option<&question::Query>,
    directory: Option<&Path>,
) -> Result<Vec<super::Block>> {
    if let Some(pattern) = pattern {
        let matcher = RegexBuilder::new(pattern)
            .build()
            .context("invalid regular expression")?;
        return super::local::blocks(root, &matcher, 4096, directory);
    }
    let query = question.context("provide a pattern or question")?;
    let literals: Vec<_> = query.candidates().map(regex::escape).collect();
    let matcher = RegexBuilder::new(&literals.join("|"))
        .case_insensitive(true)
        .build()?;
    // Unicode simple case folding can match up to four bytes per character.
    let overlap = query
        .candidates()
        .map(|term| term.chars().count() * 4)
        .max()
        .unwrap_or(0);
    super::local::blocks(root, &matcher, overlap, directory)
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
