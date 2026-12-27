//! Cited direct call-name matches from a single committed model snapshot.
use crate::evidence::{self, Evidence, TestReference};
use laravel::Result;
use serde::Serialize;
use std::{collections::BTreeMap, fmt, path::Path};

#[derive(Debug, Default, Serialize)]
pub struct ImpactFile {
    pub path: String,
    pub callers: Vec<Evidence>,
    pub tests: Vec<Evidence>,
}

#[derive(Debug, Serialize)]
pub struct Impact {
    pub target: Evidence,
    pub ambiguous: bool,
    pub definitions: Vec<TestReference>,
    pub files: Vec<ImpactFile>,
    pub truncated: bool,
    pub resolution: &'static str,
    pub evidence: &'static str,
}

impl fmt::Display for Impact {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{}  {}", self.target.symbol, self.target.handle)?;
        writeln!(f, "{}", self.evidence)?;
        if self.ambiguous {
            writeln!(
                f,
                "Ambiguous name across {} indexed declarations",
                self.definitions.len()
            )?;
            for definition in &self.definitions {
                writeln!(
                    f,
                    "  {}:{}  {}",
                    definition.path, definition.declaration_line, definition.handle
                )?;
            }
        }
        if self.files.is_empty() {
            writeln!(f, "No indexed direct call-name matches")?;
        }
        for file in &self.files {
            writeln!(f, "{}", file.path)?;
            for (label, matches) in [("caller", &file.callers), ("test", &file.tests)] {
                for hit in matches {
                    writeln!(
                        f,
                        "  [{label}] {}:{}-{}  {}  {}",
                        hit.symbol, hit.start_line, hit.end_line, hit.kind, hit.handle
                    )?;
                }
            }
        }
        if self.truncated {
            writeln!(f, "Additional matching passages omitted")?;
        }
        Ok(())
    }
}

/// Return direct syntactic call-name matches within the cited declaration's root.
/// Ambiguous names retain the evidence and identify every possible declaration.
/// The limit bounds matching passages across all files, including tests.
pub async fn impact(
    model: &str,
    cited_handle: &str,
    root: Option<&Path>,
    limit: usize,
) -> Result<Impact> {
    crate::require!(
        (1..=1000).contains(&limit),
        "limit must be between 1 and 1000"
    );
    let mut tx = evidence::snapshot().await?;
    let (target, _) = evidence::validated(&mut tx, model, cited_handle).await?;
    if let Some(root) = root {
        let root = root.canonicalize()?;
        crate::require!(
            root == Path::new(&target.root),
            "impact root must match the cited source root"
        );
    }
    if let Some(limitation) = crate::passages::declaration_limitation(Path::new(&target.path)) {
        crate::fail!("{limitation}");
    }
    let id = evidence::parse_handle(cited_handle)?;
    let metadata = evidence::rows(
        &mut tx,
        model,
        "SELECT declaration_line FROM {passages} WHERE id=$1",
        &[id.into()],
    )
    .await?;
    let metadata = metadata
        .first()
        .ok_or_else(|| laravel::Error::msg("missing cited passage"))?;
    crate::require!(
        !target.symbol.is_empty() && evidence::number(metadata, 0)? > 0,
        "impact requires a citation belonging to a declaration"
    );
    let definitions = evidence::rows(&mut tx, model, r#"
        WITH ranked AS (
            SELECT id,root,path,symbol,kind,signature,declaration_line,start_line,end_line,text,
                row_number() OVER (PARTITION BY path,declaration_line
                    ORDER BY (declaration_line BETWEEN start_line AND end_line) DESC,start_line,end_line,id) AS position
            FROM {passages} WHERE root=$1 AND symbol=$2 AND declaration_line>0
        )
        SELECT id,root,path,symbol,kind,signature,declaration_line,start_line,end_line,text
        FROM ranked WHERE position=1 ORDER BY path,declaration_line,id
    "#, &[target.root.as_str().into(), target.symbol.as_str().into()]).await?;
    let mut declarations = Vec::new();
    for row in definitions {
        let path: String = row.try_get(2)?;
        let start_line = evidence::number(&row, 7)?;
        let end_line = evidence::number(&row, 8)?;
        let text: String = row.try_get(9)?;
        declarations.push(TestReference {
            handle: evidence::handle(row.try_get(0)?, &path, start_line, end_line, &text),
            root: row.try_get(1)?,
            path,
            symbol: row.try_get(3)?,
            kind: row.try_get(4)?,
            signature: row.try_get(5)?,
            declaration_line: evidence::number(&row, 6)?,
            start_line,
            end_line,
        });
    }
    crate::store::ensure_exact_index(&mut tx, model, Some(&target.root)).await?;
    let mut matches = evidence::rows(
        &mut tx,
        model,
        r#"
        SELECT p.id,p.path,p.symbol,p.kind,p.start_line,p.end_line,p.text
        FROM {passages} p
        WHERE p.root=$1 AND EXISTS (
            SELECT 1 FROM call_occurrences c
            WHERE c.model=$2 AND c.root=p.root AND c.path=p.path AND c.name=$3
              AND p.start_byte < c.end_byte AND p.end_byte > c.start_byte
        )
        ORDER BY p.path,p.start_line,p.end_line,p.id LIMIT $4
    "#,
        &[
            target.root.as_str().into(),
            model.into(),
            target.symbol.as_str().into(),
            ((limit + 1) as i64).into(),
        ],
    )
    .await?;
    let truncated = matches.len() > limit;
    matches.truncate(limit);
    let mut files = BTreeMap::<String, ImpactFile>::new();
    for row in matches {
        let path: String = row.try_get(1)?;
        let start_line = evidence::number(&row, 4)?;
        let end_line = evidence::number(&row, 5)?;
        let text: String = row.try_get(6)?;
        let hit = Evidence {
            handle: evidence::handle(row.try_get(0)?, &path, start_line, end_line, &text),
            root: target.root.clone(),
            path: path.clone(),
            symbol: row.try_get(2)?,
            kind: row.try_get(3)?,
            start_line,
            end_line,
            text,
        };
        let file = files.entry(path.clone()).or_insert_with(|| ImpactFile {
            path,
            ..ImpactFile::default()
        });
        if hit.kind == "test" {
            file.tests.push(hit);
        } else {
            file.callers.push(hit);
        }
    }
    tx.commit().await?;
    Ok(Impact {
        target,
        ambiguous: declarations.len() > 1,
        definitions: declarations,
        files: files.into_values().collect(),
        truncated,
        resolution: "syntactic_name",
        evidence: "Syntactic call-name matches within the cited root. Alias resolution and dynamic dispatch require source inspection.",
    })
}
