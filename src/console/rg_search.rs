//! Rank validated worktree blocks against the current checkout.
mod find;
mod function_context;
mod lexical;
mod local;
pub(super) mod question;
pub(super) use find::find_question;

use crate::store::source_files::FILE_BYTES;
use crate::{Ranking, services::Encoder, store};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Path, PathBuf},
};

const INPUT_BYTES: u64 = 8 << 20;
const SOURCE_BYTES: u64 = 64 << 20;
const MAX_RECORDS: usize = 32_768;
const MAX_BLOCKS: usize = 4096;

struct Span {
    is_match: bool,
    line: usize,
    offset: usize,
    text: String,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize)]
struct LineRange {
    start_line: usize,
    end_line: usize,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct SourceRange {
    start_byte: usize,
    end_byte: usize,
    lines: LineRange,
}

#[derive(Serialize)]
struct Block {
    path: PathBuf,
    source_sha256: String,
    start_line: usize,
    end_line: usize,
    start_byte: usize,
    end_byte: usize,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    matched_lines: Option<BTreeSet<LineRange>>,
    #[serde(skip)]
    symbol: Option<String>,
    #[serde(skip)]
    declaration_hit: bool,
    score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    explanation: Option<Scores>,
}

#[derive(Serialize)]
struct Scores {
    lexical: Option<f64>,
    semantic: Option<f64>,
}

fn append_blocks(
    path: &Path,
    source: &str,
    mut spans: Vec<Span>,
    function_context: bool,
    window_count: &mut usize,
    blocks: &mut Vec<Block>,
) -> Result<()> {
    // Ripgrep offsets refer to original bytes, including CRLF. Count lines
    // in one forward pass, even if two supplied multiline events overlap.
    spans.sort_unstable_by_key(|span| span.offset);
    let mut previous = 0;
    let mut line = 1;
    let mut windows: Vec<SourceRange> = Vec::new();
    let mut matches = Vec::new();
    for span in spans {
        let bytes = source.as_bytes();
        let start = span.offset;
        let end = start
            .checked_add(span.text.len())
            .context("invalid ripgrep byte range")?;
        ensure!(
            source.get(start..end) == Some(span.text.as_str())
                && (start == 0 || bytes[start - 1] == b'\n')
                && (end == bytes.len() || bytes[end - 1] == b'\n'),
            "stale ripgrep input at {}:{}; rerun ripgrep",
            path.display(),
            span.line
        );
        line += bytes[previous..start]
            .iter()
            .filter(|&&b| b == b'\n')
            .count();
        previous = start;
        ensure!(
            line == span.line,
            "stale ripgrep line at {}:{}; rerun ripgrep",
            path.display(),
            span.line
        );
        let last = line + span.text.split_inclusive('\n').count() - 1;
        let lines = LineRange {
            start_line: line,
            end_line: last,
        };
        if let Some(window) = windows.last_mut()
            && start <= window.end_byte
        {
            window.end_byte = window.end_byte.max(end);
            window.lines.end_line = window.lines.end_line.max(last);
        } else {
            windows.push(SourceRange {
                start_byte: start,
                end_byte: end,
                lines,
            });
        }
        if function_context && span.is_match {
            matches.push((lines, windows.len() - 1));
        }
    }
    *window_count += windows.len();
    ensure!(*window_count <= MAX_BLOCKS, "too many ripgrep blocks");
    let ranges: Vec<_> = if function_context {
        let mut selected = BTreeMap::new();
        let owners = function_context::owners(path, source, &matches)?;
        for ((lines, window), owner) in matches.into_iter().zip(owners) {
            let range = owner.map_or(windows[window], |owner| owner.range);
            let (matched, symbol, declaration_hit) = selected
                .entry(range)
                .or_insert_with(|| (BTreeSet::new(), None, false));
            matched.insert(lines);
            if let Some(owner) = owner {
                *symbol = Some(owner.name);
                *declaration_hit |= owner.declaration_hit;
            }
        }
        selected
            .into_iter()
            .map(|(range, (lines, name, decl))| (range, Some(lines), name, decl))
            .collect()
    } else {
        windows
            .into_iter()
            .map(|range| (range, None, None, false))
            .collect()
    };
    ensure!(
        blocks.len() + ranges.len() <= MAX_BLOCKS,
        "too many ripgrep blocks"
    );
    let digest = store::source_sha256(source.as_bytes());
    for (range, matched_lines, symbol, declaration_hit) in ranges {
        let SourceRange {
            start_byte,
            end_byte,
            lines,
        } = range;
        blocks.push(Block {
            path: path.into(),
            source_sha256: digest.clone(),
            start_line: lines.start_line,
            end_line: lines.end_line,
            start_byte,
            end_byte,
            matched_lines,
            symbol: symbol.map(str::to_owned),
            declaration_hit,
            text: source[start_byte..end_byte].to_owned(),
            score: 0.0,
            explanation: None,
        });
    }
    Ok(())
}

async fn rank(
    blocks: &mut [Block],
    query: &str,
    mode: Ranking,
    explain: bool,
) -> laravel::Result<()> {
    if blocks.is_empty() {
        return Ok(());
    }
    let query_words = store::identifier_words(query);
    let words: HashSet<_> = query_words.split_whitespace().collect();
    let model = if mode == Ranking::Lexical {
        None
    } else {
        Some(laravel::resolve::<Encoder>().await?.load().await?)
    };
    let query_vector = if let Some(model) = model.clone() {
        let input = [query.to_owned()];
        let encoded =
            tokio::task::spawn_blocking(move || model.encode_batch(&input, crate::Role::Query))
                .await??;
        Some(
            encoded
                .vectors
                .into_iter()
                .next()
                .context("missing query vector")?,
        )
    } else {
        None
    };
    let context_query = (mode != Ranking::Semantic && blocks[0].matched_lines.is_some())
        .then(|| lexical::Query::new(&query_words));
    for batch in blocks.chunks_mut(128) {
        let inputs: Vec<_> = batch
            .iter()
            .map(|b| format!("{}\n{}", b.path.display(), b.text))
            .collect();
        let (inputs, vectors) = if let Some(model) = model.clone() {
            tokio::task::spawn_blocking(move || {
                let vectors = model.embed_batch(&inputs)?;
                Ok::<_, anyhow::Error>((inputs, Some(vectors)))
            })
            .await??
        } else {
            (inputs, None)
        };
        for (i, (block, input)) in batch.iter_mut().zip(inputs).enumerate() {
            let lexical = (mode != Ranking::Semantic).then(|| {
                if let Some(query) = &context_query {
                    return query.score(block, &input);
                }
                let terms = store::identifier_words(&input);
                let present: HashSet<_> = terms.split_whitespace().collect();
                words.intersection(&present).count() as f64 / words.len().max(1) as f64
            });
            let semantic = vectors
                .as_ref()
                .zip(query_vector.as_ref())
                .map(|(rows, query)| {
                    rows[i]
                        .iter()
                        .zip(query)
                        .map(|(&a, &b)| f64::from(a) * f64::from(b))
                        .sum::<f64>()
                });
            block.score = match (lexical, semantic) {
                (Some(l), Some(s)) => (l + s) / 2.0,
                (l, s) => l.or(s).unwrap_or_default(),
            };
            block.explanation = explain.then_some(Scores { lexical, semantic });
        }
    }
    blocks.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.start_byte.cmp(&b.start_byte))
    });
    Ok(())
}
