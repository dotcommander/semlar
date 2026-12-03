mod common;

use anyhow::{Context, Result, ensure};
use common::{BASE, Fixture, array, assert_citation, handle};
use serde_json::Value;
use std::{fs, path::Path};

fn source_line(root: &Path, file: &str, needle: &str) -> Result<u64> {
    let source = fs::read_to_string(root.join(file))?;
    let mut matches = source
        .lines()
        .enumerate()
        .filter(|(_, s)| s.contains(needle));
    let (index, _) = matches
        .next()
        .with_context(|| format!("missing source anchor {file}: {needle}"))?;
    ensure!(
        matches.next().is_none(),
        "ambiguous source anchor {file}: {needle}"
    );
    Ok(index as u64 + 1)
}

fn covers(hit: &Value, path: &Path, line: u64) -> bool {
    hit["path"].as_str().map(Path::new) == Some(path)
        && hit["start_line"]
            .as_u64()
            .is_some_and(|start| start <= line)
        && hit["end_line"].as_u64().is_some_and(|end| line <= end)
}

// Keep the scenarios, questions and answer keys outside the searchable corpus.
include!("self_repo/navigation.inc");
include!("self_repo/stale_citation.inc");
include!("self_repo/named_command.inc");
include!("self_repo/patch_review.inc");
