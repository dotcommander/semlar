//! Exact syntactic call targets and their covering citations in one indexed snapshot.
use crate::{evidence, registered_root, store};
use laravel::{Result, db::AnyRow};
use serde::Serialize;
use std::{fmt, path::Path};

#[derive(Debug, Serialize)]
pub struct CallSites {
    pub hits: Vec<CallSite>,
    pub truncated: bool,
    pub resolution: &'static str,
    pub match_kind: &'static str,
    pub evidence: &'static str,
}

#[derive(Debug, Serialize)]
pub struct CallSite {
    pub root: String,
    pub path: String,
    pub source_sha256: String,
    pub target: String,
    pub start_byte: i64,
    pub end_byte: i64,
    pub declaration: Option<Declaration>,
    pub passages: Vec<CoveringPassage>,
}

#[derive(Debug, Serialize)]
pub struct Declaration {
    pub name: String,
    pub kind: String,
    pub start_byte: i64,
    pub end_byte: i64,
    pub body_start_byte: Option<i64>,
    pub body_end_byte: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct CoveringPassage {
    pub handle: String,
    pub start_byte: i64,
    pub end_byte: i64,
}

impl CallSite {
    fn from_row(row: &AnyRow) -> Result<Self> {
        let declaration = match row.try_get::<Option<String>>("decl_name")? {
            Some(name) => Some(Declaration {
                name,
                kind: row.try_get("decl_kind")?,
                start_byte: row.try_get("decl_start")?,
                end_byte: row.try_get("decl_end")?,
                body_start_byte: row.try_get("body_start_byte")?,
                body_end_byte: row.try_get("body_end_byte")?,
            }),
            None => None,
        };
        Ok(Self {
            root: row.try_get("root")?,
            path: row.try_get("path")?,
            source_sha256: row.try_get("source_sha256")?,
            target: row.try_get("target")?,
            start_byte: row.try_get("start_byte")?,
            end_byte: row.try_get("end_byte")?,
            declaration,
            passages: Vec::new(),
        })
    }

    fn append_passage(&mut self, row: &AnyRow) -> Result<()> {
        let id: Option<i64> = row.try_get("passage_id")?;
        let start: Option<i64> = row.try_get("passage_start")?;
        let covered = self.passages.last().map_or(self.start_byte, |p| p.end_byte);
        let (Some(id), Some(start)) = (id, start) else {
            crate::fail!("missing call citation in {}; refresh the index", self.path);
        };
        crate::require!(
            start <= covered,
            "gap in call citation in {}; refresh the index",
            self.path
        );
        let text: String = row.try_get("text")?;
        self.passages.push(CoveringPassage {
            handle: evidence::handle(
                id,
                &self.path,
                row.try_get::<i64>("start_line")? as usize,
                row.try_get::<i64>("end_line")? as usize,
                &text,
            ),
            start_byte: start,
            end_byte: row.try_get("passage_end")?,
        });
        Ok(())
    }
}

pub async fn lookup(
    model: &str,
    name: &str,
    limit: usize,
    root: Option<&Path>,
) -> Result<CallSites> {
    crate::require!(!name.trim().is_empty(), "--call requires a nonempty target");
    let mut tx = evidence::snapshot().await?;
    let root = match root {
        Some(path) => Some(registered_root::resolve(&mut tx, model, path).await?),
        None => None,
    };
    store::ensure_exact_index(&mut tx, model, root.as_deref()).await?;
    let cap = limit.min(crate::trace::MAX_HITS) as i64;
    let rows = evidence::rows(
        &mut tx,
        model,
        include_str!("call_sites/hits.sql"),
        &[
            model.into(),
            name.into(),
            root.as_deref().into(),
            (cap + 1).into(),
            cap.into(),
        ],
    )
    .await?;
    let mut result = CallSites {
        hits: Vec::new(),
        truncated: false,
        resolution: "syntactic_name",
        match_kind: if name.chars().all(|c| c == '_' || c.is_alphanumeric()) {
            "terminal_name"
        } else {
            "qualified_target"
        },
        evidence: "Syntactic call-target matches; not type-resolved.",
    };
    let mut previous = None;
    for row in rows {
        let id: i64 = row.try_get("id")?;
        if previous != Some(id) {
            previous = Some(id);
            result.truncated = row.try_get::<i64>("matched_count")? > cap;
            result.hits.push(CallSite::from_row(&row)?);
        }
        result
            .hits
            .last_mut()
            .expect("occurrence inserted")
            .append_passage(&row)?;
    }
    for hit in &result.hits {
        crate::require!(
            hit.passages
                .last()
                .is_some_and(|p| p.end_byte >= hit.end_byte),
            "incomplete call citation in {}; refresh the index",
            hit.path
        );
    }
    tx.commit().await?;
    Ok(result)
}

impl fmt::Display for CallSites {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.hits.is_empty() {
            writeln!(f, "No matching call sites.")?;
        }
        for hit in &self.hits {
            write!(f, "{}", hit.target)?;
            if let Some(decl) = &hit.declaration {
                write!(f, " in {}", decl.name)?;
            }
            writeln!(
                f,
                "\n  {}  bytes {}..{}",
                hit.path, hit.start_byte, hit.end_byte
            )?;
            for p in &hit.passages {
                writeln!(f, "  {}", p.handle)?;
            }
        }
        if self.truncated {
            writeln!(f, "Additional call sites omitted by the limit.")?;
        }
        Ok(())
    }
}
