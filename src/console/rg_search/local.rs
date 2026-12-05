//! Collect question matches from the same confined source tree used for indexing.
use super::{
    Block, FILE_BYTES, INPUT_BYTES, MAX_RECORDS, SOURCE_BYTES, Span, append_blocks, question::Query,
};
use crate::{passages, store};
use anyhow::{Context, Result, ensure};
use regex::bytes::{Regex, RegexBuilder};
use std::{io::Read, path::Path};

#[derive(Default)]
struct Budget {
    source_bytes: u64,
    context_bytes: u64,
    records: usize,
    windows: usize,
}

pub(super) fn blocks(root: &Path, query: &Query, directory: Option<&Path>) -> Result<Vec<Block>> {
    let literals = query.candidates().map(regex::escape).collect::<Vec<_>>();
    let matcher = RegexBuilder::new(&literals.join("|"))
        .case_insensitive(true)
        .build()?;
    let held = store::source_files::SourceRoot::open(root)?;
    let mut budget = Budget::default();
    let mut blocks = Vec::new();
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
            || directory.is_some_and(|directory| !entry.path().starts_with(directory))
        {
            continue;
        }
        let path = entry.path().strip_prefix(root)?;
        let metadata = entry.metadata()?;
        if !passages::admitted_size(entry.path(), metadata.len()) {
            continue;
        }
        #[cfg(unix)]
        let inode = entry.ino();
        #[cfg(not(unix))]
        let inode = None;
        if metadata.len() > FILE_BYTES {
            let file = held.open_file(path, &metadata, inode)?;
            // Unicode simple case folding can match up to four bytes per character.
            let overlap = query
                .candidates()
                .map(|term| term.chars().count() * 4)
                .max()
                .unwrap_or(0);
            ensure!(
                !stream_matches(file, &matcher, overlap)?,
                "matching source exceeds byte budget: {}",
                path.display()
            );
            continue;
        }
        let bytes = held
            .read_limited(path, &metadata, inode, FILE_BYTES)
            .with_context(|| format!("reading {}", path.display()))?;
        if bytes.contains(&0) || !matcher.is_match(&bytes) {
            continue;
        }
        budget.source_bytes += bytes.len() as u64;
        ensure!(
            budget.source_bytes <= SOURCE_BYTES,
            "matching source exceeds byte budget: {}",
            path.display()
        );
        let source = std::str::from_utf8(&bytes)
            .with_context(|| format!("matching source must be UTF-8: {}", path.display()))?;
        let spans = context_spans(source, &matcher, &mut budget)?;
        append_blocks(path, source, spans, true, &mut budget.windows, &mut blocks)?;
    }
    held.verify_path(root)?;
    Ok(blocks)
}

// An oversized unrelated file is still searchable without holding it in memory.
fn stream_matches(mut reader: impl Read, matcher: &Regex, overlap: usize) -> Result<bool> {
    let mut buffer = vec![0; overlap + 64 * 1024];
    let mut retained = 0;
    loop {
        let count = reader.read(&mut buffer[retained..])?;
        if count == 0 {
            return Ok(false);
        }
        let end = retained + count;
        if buffer[..end].contains(&0) {
            return Ok(false);
        }
        if matcher.is_match(&buffer[..end]) {
            return Ok(true);
        }
        retained = end.min(overlap);
        buffer.copy_within(end - retained..end, 0);
    }
}

fn context_spans(source: &str, matcher: &Regex, budget: &mut Budget) -> Result<Vec<Span>> {
    let mut matched = Vec::new();
    for (index, line) in source.split_inclusive('\n').enumerate() {
        if matcher.is_match(line.as_bytes()) {
            matched.push(index);
            ensure!(
                budget.records + matched.len() <= MAX_RECORDS,
                "too many matching lines"
            );
        }
    }
    let mut spans = Vec::new();
    let mut offset = 0;
    let mut nearby = matched.as_slice();
    for (index, line) in source.split_inclusive('\n').enumerate() {
        while nearby.first().is_some_and(|&hit| hit + 2 < index) {
            nearby = &nearby[1..];
        }
        let Some(&first) = nearby.first() else { break };
        if first <= index + 2 {
            budget.records += 1;
            budget.context_bytes += line.len() as u64;
            ensure!(
                budget.records <= MAX_RECORDS,
                "too many matching and context lines"
            );
            ensure!(
                budget.context_bytes <= INPUT_BYTES,
                "matching context exceeds 8 MiB"
            );
            spans.push(Span {
                line: index + 1,
                offset,
                text: line.to_owned(),
                is_match: nearby
                    .iter()
                    .take_while(|&&hit| hit <= index)
                    .any(|&hit| hit == index),
            });
        }
        offset += line.len();
    }
    Ok(spans)
}
