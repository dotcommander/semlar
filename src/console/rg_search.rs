//! Rank a closed set of validated ripgrep blocks against the current worktree.
mod find;
mod function_context;
mod lexical;
mod local;
pub(super) mod question;
pub(super) use find::find_question;

use super::{QueryArgs, emit_json};
use crate::store::source_files::FILE_BYTES;
use crate::{Ranking, passages, services::Encoder, store};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Component, Path, PathBuf},
};

const INPUT_BYTES: u64 = 8 << 20;
const SOURCE_BYTES: u64 = 64 << 20;
const MAX_RECORDS: usize = 32_768;
const MAX_BLOCKS: usize = 4096;

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum RgString {
    Text { text: String },
    Bytes { bytes: String },
}

impl RgString {
    fn into_text(self) -> Result<String> {
        match self {
            Self::Text { text } => Ok(text),
            Self::Bytes { bytes } => Ok(String::from_utf8(STANDARD.decode(bytes)?)?),
        }
    }
}

#[derive(Deserialize)]
struct Record {
    path: RgString,
    line_number: usize,
    absolute_offset: usize,
    lines: RgString,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Event {
    Begin,
    End,
    Summary,
    Match { data: Record },
    Context { data: Record },
}

struct Span {
    is_match: bool,
    line: usize,
    offset: usize,
    text: String,
}

type Supplied = BTreeMap<PathBuf, Vec<Span>>;

#[derive(Default)]
struct Events {
    supplied: Supplied,
    bytes: u64,
    records: usize,
}

fn read_events(
    reader: impl Read,
    root: &Path,
    root_argument: &Path,
    producer_directory: &Path,
    events: &mut Events,
) -> Result<()> {
    let mut input = BufReader::new(reader.take(INPUT_BYTES - events.bytes + 1));
    let mut line = String::new();
    loop {
        line.clear();
        let size = input.read_line(&mut line)?;
        if size == 0 {
            break;
        }
        events.bytes += size as u64;
        ensure!(events.bytes <= INPUT_BYTES, "ripgrep JSON exceeds 8 MiB");
        events.records += 1;
        ensure!(events.records <= MAX_RECORDS, "too many ripgrep events");
        let event = serde_json::from_str(&line)
            .with_context(|| format!("invalid ripgrep JSON at event {}", events.records))?;
        let (record, is_match) = match event {
            Event::Match { data } => (data, true),
            Event::Context { data } => (data, false),
            Event::Begin | Event::End | Event::Summary => continue,
        };
        let supplied_path = PathBuf::from(record.path.into_text()?);
        let path = if supplied_path.is_absolute() {
            supplied_path
        } else {
            std::path::absolute(producer_directory.join(supplied_path))?
        };
        let relative = path
            .strip_prefix(root_argument)
            .or_else(|_| path.strip_prefix(root))
            .with_context(|| format!("ripgrep path outside root: {}", path.display()))?;
        ensure!(
            relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
                && passages::supported(relative),
            "ineligible ripgrep path: {}",
            path.display()
        );
        let text = record.lines.into_text()?;
        ensure!(
            record.line_number > 0 && !text.is_empty(),
            "invalid ripgrep line range"
        );
        events
            .supplied
            .entry(root.join(relative))
            .or_default()
            .push(Span {
                is_match,
                line: record.line_number,
                offset: record.absolute_offset,
                text,
            });
    }
    Ok(())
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

fn load_blocks(root: &Path, mut supplied: Supplied, function_context: bool) -> Result<Vec<Block>> {
    let held = store::source_files::SourceRoot::open(root)?;
    let mut blocks = Vec::new();
    if supplied.is_empty() {
        return Ok(blocks);
    }
    // Prune unrelated directories while keeping the indexer's ignore and symlink policy.
    let selected: BTreeSet<PathBuf> = supplied.keys().cloned().collect();
    let walker = store::source_walker(root, false, move |path| {
        selected
            .range(path.to_owned()..)
            .next()
            .is_some_and(|first| first.starts_with(path))
    });
    let mut remaining = SOURCE_BYTES;
    let mut window_count = 0;
    for entry in walker.build() {
        let entry = entry?;
        let path = entry.path();
        let Some(spans) = supplied.remove(path) else {
            continue;
        };
        let relative = path.strip_prefix(root)?;
        let metadata = entry.metadata()?;
        if !passages::admitted_size(path, metadata.len()) {
            continue;
        }
        ensure!(
            metadata.is_file(),
            "expected a regular file: {}",
            path.display()
        );
        #[cfg(unix)]
        let inode = entry.ino();
        #[cfg(not(unix))]
        let inode = None;
        let limit = remaining.min(FILE_BYTES);
        ensure!(
            metadata.len() <= limit,
            "ripgrep source exceeds byte budget: {}",
            path.display()
        );
        let bytes = held
            .read_limited(relative, &metadata, inode, limit)
            .with_context(|| format!("reading {}", path.display()))?;
        if !passages::admitted_size(path, bytes.len() as u64) {
            continue;
        }
        remaining -= bytes.len() as u64;
        let source = std::str::from_utf8(&bytes).context("ripgrep source must be UTF-8")?;
        ensure!(
            !bytes.contains(&0),
            "binary ripgrep source: {}",
            path.display()
        );
        append_blocks(
            relative,
            source,
            spans,
            function_context,
            &mut window_count,
            &mut blocks,
        )?;
    }
    if let Some(path) = supplied.keys().next() {
        bail!("ripgrep source missing or excluded: {}", path.display());
    }
    held.verify_path(root)?;
    Ok(blocks)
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
    let query_vector = model.as_ref().map(|model| model.embed(query)).transpose()?;
    let context_query = (mode != Ranking::Semantic && blocks[0].matched_lines.is_some())
        .then(|| lexical::Query::new(&query_words));
    for batch in blocks.chunks_mut(128) {
        let inputs: Vec<_> = batch
            .iter()
            .map(|b| format!("{}\n{}", b.path.display(), b.text))
            .collect();
        let vectors = model
            .as_ref()
            .map(|model| model.embed_batch(&inputs))
            .transpose()?;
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

pub(super) async fn run(
    input: &Path,
    query: &str,
    args: &QueryArgs,
    function_context: bool,
    explain: bool,
) -> laravel::Result<()> {
    crate::require!(!query.trim().is_empty(), "provide a non-empty query");
    crate::require!(
        (1..=1000).contains(&args.limit),
        "limit must be between 1 and 1000"
    );
    let argument = std::path::absolute(args.root.as_deref().unwrap_or("."))?;
    let root = argument
        .canonicalize()
        .context("resolving ripgrep search root")?;
    let producer_directory = std::env::current_dir()?;
    let mut events = Events::default();
    if input == Path::new("-") {
        read_events(
            io::stdin().lock(),
            &root,
            &argument,
            &producer_directory,
            &mut events,
        )?
    } else {
        read_events(
            File::open(input).with_context(|| format!("opening {}", input.display()))?,
            &root,
            &argument,
            &producer_directory,
            &mut events,
        )?
    }
    let mut hits = load_blocks(&root, events.supplied, function_context)?;
    rank(&mut hits, query, args.mode, explain).await?;
    hits.truncate(args.limit);
    if args.json {
        emit_json(&serde_json::json!({"source": "worktree", "root": root, "hits": hits}))?;
    } else {
        let mut out = io::stdout().lock();
        for hit in hits {
            write!(
                out,
                "{}:{}-{} [worktree]",
                hit.path.display(),
                hit.start_line,
                hit.end_line
            )?;
            if let Some(lines) = hit.matched_lines {
                write!(out, "  matched ")?;
                for (index, range) in lines.iter().enumerate() {
                    if index > 0 {
                        write!(out, ", ")?;
                    }
                    write!(out, "{}", range.start_line)?;
                    if range.start_line != range.end_line {
                        write!(out, "-{}", range.end_line)?;
                    }
                }
            }
            writeln!(out, "\n{}", hit.text.trim_end())?;
            if let Some(scores) = hit.explanation {
                write!(out, "  score {:.3}", hit.score)?;
                if let Some(s) = scores.lexical {
                    write!(out, "  lexical {s:.3}")?;
                }
                if let Some(s) = scores.semantic {
                    write!(out, "  semantic {s:.3}")?;
                }
                writeln!(out)?;
            }
        }
    }
    Ok(())
}
