//! Case-sensitive literal references from the published index.
use crate::evidence;
use laravel::Result;
use serde::Serialize;
use std::{collections::BTreeMap, fmt, path::Path};

#[derive(Debug, Serialize)]
pub struct Reference {
    pub handle: String,
    pub path: String,
    pub line: usize,
    pub text: String,
}

#[derive(Debug, Default, Serialize)]
pub struct ReferenceGroup {
    pub lines: Vec<Reference>,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct References {
    pub literal: String,
    pub groups: BTreeMap<String, ReferenceGroup>,
}

impl fmt::Display for References {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.groups.is_empty() {
            return writeln!(f, "No indexed references to {:?}", self.literal);
        }
        for (kind, group) in &self.groups {
            writeln!(f, "[{kind}]")?;
            for hit in &group.lines {
                writeln!(
                    f,
                    "{}:{}  {}  {}",
                    hit.path,
                    hit.line,
                    hit.text.trim(),
                    hit.handle
                )?;
            }
            if group.truncated {
                writeln!(f, "Additional {kind} lines omitted")?;
            }
        }
        Ok(())
    }
}

fn exact(line: &str, literal: &str) -> bool {
    let identifier = |c: char| c == '_' || c.is_alphanumeric();
    let flag = literal.starts_with('-');
    let route = literal.starts_with('/');
    let connected =
        |c: char| identifier(c) || (flag && c == '-') || (route && (c == '/' || c == '-'));
    line.match_indices(literal).any(|(i, _)| {
        let left_ok = !line[..i].chars().next_back().is_some_and(connected);
        let right_ok = !line[i + literal.len()..]
            .chars()
            .next()
            .is_some_and(connected);
        left_ok && right_ok
    })
}

/// One entry per matching source line and passage kind. The limit applies to each group.
pub async fn refs(model: &str, literal: &str, limit: usize) -> Result<References> {
    refs_in_root(model, literal, limit, None).await
}

/// Apply the selected root before matching rows and per-kind truncation.
pub async fn refs_in_root(
    model: &str,
    literal: &str,
    limit: usize,
    root: Option<&Path>,
) -> Result<References> {
    crate::require!(
        !literal.trim().is_empty() && !literal.contains(['\n', '\r', '\0']),
        "provide a non-empty single-line literal"
    );
    crate::require!(
        (1..=1000).contains(&limit),
        "limit must be between 1 and 1000"
    );
    let mut tx = evidence::snapshot().await?;
    let root = match root {
        Some(root) => Some(crate::registered_root::resolve(&mut tx, model, root).await?),
        None => None,
    };
    let mut batches = evidence::RowBatches::open(
        &mut tx,
        model,
        "SELECT id,path,kind,start_line,end_line,text,
                count(*) OVER (PARTITION BY kind ORDER BY path,start_line,end_line,id
                               ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) - 1 AS remaining
         FROM {passages} WHERE strpos(text,$1)>0 AND ($2::text IS NULL OR root=$2)
         ORDER BY kind,path,start_line,end_line,id",
        &[literal.into(), root.as_deref().into()],
    )
    .await?;
    let mut groups = BTreeMap::<String, ReferenceGroup>::new();
    let mut seen = std::collections::HashSet::new();
    loop {
        let rows = batches.next(&mut tx).await?;
        if rows.is_empty() {
            break;
        }
        // Only the final kind in this batch can have unread rows in the cursor.
        let last = rows.last().expect("nonempty batch");
        let final_kind: String = last.try_get(2)?;
        let remaining: i64 = last.try_get("remaining")?;
        for row in rows {
            let kind: String = row.try_get(2)?;
            if groups.get(&kind).is_some_and(|g| g.truncated) {
                continue;
            }
            let path: String = row.try_get(1)?;
            let start = evidence::number(&row, 3)?;
            let text: String = row.try_get(5)?;
            let mut handle = None;
            for (offset, line) in text.lines().enumerate() {
                if !exact(line, literal) {
                    continue;
                }
                let number = start + offset;
                if !seen.insert((kind.clone(), path.clone(), number)) {
                    continue;
                }
                let group = groups.entry(kind.clone()).or_default();
                if group.lines.len() == limit {
                    group.truncated = true;
                    break;
                }
                if handle.is_none() {
                    handle = Some(evidence::handle(
                        row.try_get(0)?,
                        &path,
                        start,
                        evidence::number(&row, 4)?,
                        &text,
                    ));
                }
                group.lines.push(Reference {
                    handle: handle.clone().unwrap(),
                    path: path.clone(),
                    line: number,
                    text: line.to_owned(),
                });
            }
        }
        if remaining > 0 && groups.get(&final_kind).is_some_and(|group| group.truncated) {
            batches.skip(&mut tx, remaining).await?;
        }
    }
    tx.commit().await?;
    Ok(References {
        literal: literal.to_owned(),
        groups,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_keys_flags_and_routes_match_whole_literals() {
        assert!(exact("env(\"QUEUE_CONNECTION\")", "QUEUE_CONNECTION"));
        assert!(!exact("QUEUE_CONNECTION_TIMEOUT", "QUEUE_CONNECTION"));
        assert!(exact("sem search --file-pass", "--file-pass"));
        assert!(!exact("sem search --file-pass-debug", "--file-pass"));
        assert!(exact("GET /api/jobs?sort=desc", "/api/jobs"));
        assert!(!exact("GET /api/jobs/new", "/api/jobs"));
    }
}
