//! Retrieve cited passages without loading an embedding model.
use crate::store;
use anyhow::Context;
use laravel::Result;
use laravel::db::{self, AnyRow, AnyTransaction, Value, sqlx::AssertSqlSafe};
use serde::Serialize;
use std::{collections::HashMap, path::Path};

#[derive(Debug, Serialize)]
pub struct Evidence {
    pub handle: String,
    pub root: String,
    pub path: String,
    pub symbol: String,
    pub kind: String,
    pub start_line: usize,
    pub end_line: usize,
    pub text: String,
}

/// Identify an exact indexed excerpt by its immutable row ID and content fingerprint.
pub fn handle(id: i64, path: &str, start_line: usize, end_line: usize, text: &str) -> String {
    let mut fingerprint = blake3::Hasher::new();
    for value in [path, &start_line.to_string(), &end_line.to_string(), text] {
        fingerprint.update(&(value.len() as u64).to_le_bytes());
        fingerprint.update(value.as_bytes());
    }
    format!("sem1-{id}-{}", fingerprint.finalize().to_hex())
}

/// Return the committed excerpt, or widen it from a working file whose hash
/// still matches the index. The returned `handle` identifies the original hit.
pub async fn get(model: &str, cited_handle: &str, context_lines: usize) -> Result<Evidence> {
    let mut tx = snapshot().await?;
    let (mut result, file_hash) = validated(&mut tx, model, cited_handle).await?;
    tx.commit().await?;
    if context_lines > 0 {
        let root = result.root.clone();
        let path = result.path.clone();
        let source = tokio::task::spawn_blocking(move || {
            store::source_files::verified_text(Path::new(&root), Path::new(&path), &file_hash)
        })
        .await?
        .ok_or_else(|| StaleCitationError {
            handle: cited_handle.to_owned(),
            root: result.root.clone(),
            path: result.path.clone(),
        })?;
        let lines: Vec<_> = source.split_inclusive('\n').collect();
        crate::require!(
            result.start_line > 0 && result.end_line <= lines.len(),
            "indexed citation is outside its source"
        );
        let start = result.start_line.saturating_sub(context_lines).max(1);
        let end = result
            .end_line
            .saturating_add(context_lines)
            .min(lines.len());
        result.text = lines[start - 1..end].concat();
        result.start_line = start;
        result.end_line = end;
    }
    Ok(result)
}

/// A file's indexed declarations, read from the same snapshot as its citation.
#[derive(Debug, Serialize)]
pub struct Outline {
    pub handle: String,
    pub root: String,
    pub path: String,
    /// The metadata extracted for this file format in the current indexer.
    pub capability: &'static str,
    pub limitation: Option<&'static str>,
    pub resolution: &'static str,
    pub evidence: &'static str,
    pub declarations: Vec<Declaration>,
}

#[derive(Debug, Serialize)]
pub struct Declaration {
    /// Identifies the indexed excerpt containing the declaration line when available.
    pub handle: String,
    pub symbol: String,
    pub kind: String,
    pub signature: String,
    pub declaration_line: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub ambiguous_symbol: bool,
    pub ambiguous_definition_count: usize,
    /// Direct call-name evidence, omitted when the symbol is ambiguous in this root.
    pub tests: Vec<TestReference>,
}

#[derive(Debug, Serialize)]
pub struct TestReference {
    pub handle: String,
    pub root: String,
    pub path: String,
    pub symbol: String,
    pub kind: String,
    pub signature: String,
    pub declaration_line: usize,
    pub start_line: usize,
    pub end_line: usize,
}

/// Navigate committed declaration metadata without reading working files or
/// loading a model. Call-name evidence is syntactic, not resolved call-graph proof.
pub async fn outline(model: &str, cited_handle: &str) -> Result<Outline> {
    let mut tx = snapshot().await?;
    let (cited, _) = validated(&mut tx, model, cited_handle).await?;
    let result = outline_in(&mut tx, model, &cited).await?;
    tx.commit().await?;
    Ok(result)
}

pub(crate) async fn outline_in(
    tx: &mut AnyTransaction<'_>,
    model: &str,
    cited: &Evidence,
) -> Result<Outline> {
    let mut declarations = Vec::new();
    for row in rows(
        tx,
        model,
        &include_str!("evidence/declaration_rows.sql").replace(
            "{columns}",
            "id,symbol,kind,signature,declaration_line,start_line,end_line,text",
        ),
        &[cited.root.as_str().into(), cited.path.as_str().into()],
    )
    .await?
    {
        let id: i64 = row.try_get(0)?;
        let start_line = number(&row, 5)?;
        let end_line = number(&row, 6)?;
        let text: String = row.try_get(7)?;
        declarations.push(Declaration {
            handle: handle(id, &cited.path, start_line, end_line, &text),
            symbol: row.try_get(1)?,
            kind: row.try_get(2)?,
            signature: row.try_get(3)?,
            declaration_line: number(&row, 4)?,
            start_line,
            end_line,
            ambiguous_symbol: false,
            ambiguous_definition_count: 0,
            tests: Vec::new(),
        });
    }
    let mut definition_counts = HashMap::<String, usize>::new();
    for row in rows(
        tx,
        model,
        include_str!("evidence/definition_counts.sql"),
        &[cited.root.as_str().into(), cited.path.as_str().into()],
    )
    .await?
    {
        definition_counts.insert(row.try_get(0)?, number(&row, 1)?);
    }
    store::ensure_exact_index(tx, model, Some(&cited.root)).await?;
    let mut tests = HashMap::<String, Vec<TestReference>>::new();
    for row in rows(
        tx,
        model,
        &include_str!("evidence/test_rows.sql").replace(
            "{columns}",
            "target,id,root,path,symbol,kind,signature,declaration_line,start_line,end_line,text",
        ),
        &[
            cited.root.as_str().into(),
            cited.path.as_str().into(),
            model.into(),
        ],
    )
    .await?
    {
        let id: i64 = row.try_get(1)?;
        let path: String = row.try_get(3)?;
        let start_line = number(&row, 8)?;
        let end_line = number(&row, 9)?;
        let text: String = row.try_get(10)?;
        tests
            .entry(row.try_get(0)?)
            .or_default()
            .push(TestReference {
                handle: handle(id, &path, start_line, end_line, &text),
                root: row.try_get(2)?,
                path,
                symbol: row.try_get(4)?,
                kind: row.try_get(5)?,
                signature: row.try_get(6)?,
                declaration_line: number(&row, 7)?,
                start_line,
                end_line,
            });
    }
    for declaration in &mut declarations {
        declaration.ambiguous_definition_count = definition_counts
            .get(&declaration.symbol)
            .copied()
            .unwrap_or_default();
        declaration.ambiguous_symbol = declaration.ambiguous_definition_count > 1;
        if !declaration.ambiguous_symbol {
            declaration.tests = tests.remove(&declaration.symbol).unwrap_or_default();
        }
    }
    Ok(Outline {
        handle: cited.handle.clone(),
        root: cited.root.clone(),
        path: cited.path.clone(),
        capability: crate::passages::structural_capability(std::path::Path::new(&cited.path)),
        limitation: crate::passages::declaration_limitation(std::path::Path::new(&cited.path)),
        resolution: "syntactic_name",
        evidence: "Syntactic declaration and direct call-name matches; not type-resolved.",
        declarations,
    })
}

pub(crate) fn parse_handle(cited_handle: &str) -> Result<i64> {
    let parts: Vec<_> = cited_handle.split('-').collect();
    crate::require!(
        parts.len() == 3
            && parts[0] == "sem1"
            && parts[2].len() == 64
            && parts[2].bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid evidence handle"
    );
    let id: i64 = parts[1].parse().context("invalid evidence row ID")?;
    crate::require!(id > 0, "invalid evidence row ID");
    Ok(id)
}

pub(crate) async fn validated(
    tx: &mut AnyTransaction<'_>,
    model: &str,
    cited_handle: &str,
) -> Result<(Evidence, String)> {
    let id = parse_handle(cited_handle)?;
    let row = rows(tx, model,
        "SELECT p.root,p.path,p.symbol,p.kind,p.start_line,p.end_line,p.text,f.hash FROM {passages} p JOIN files f ON f.path=p.path AND f.model=$2 WHERE p.id=$1",
        &[id.into(), model.into()]).await?.into_iter().next()
        .ok_or_else(|| laravel::Error::from(CitationUnavailable("cited passage is unavailable; search again after refreshing the index")))?;
    let result = Evidence {
        handle: cited_handle.to_owned(),
        root: row.try_get(0)?,
        path: row.try_get(1)?,
        symbol: row.try_get(2)?,
        kind: row.try_get(3)?,
        start_line: number(&row, 4)?,
        end_line: number(&row, 5)?,
        text: row.try_get(6)?,
    };
    if handle(
        id,
        &result.path,
        result.start_line,
        result.end_line,
        &result.text,
    ) != cited_handle
    {
        return Err(CitationUnavailable(
            "cited passage has changed; search again after refreshing the index",
        )
        .into());
    }
    Ok((result, row.try_get(7)?))
}

pub(crate) async fn snapshot() -> Result<AnyTransaction<'static>> {
    let mut tx = db::begin().await?;
    tx.query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .statement()
        .await?;
    Ok(tx)
}

/// SQL is internal and the only substituted identifier comes from the validated model selector.
pub(crate) async fn rows(
    tx: &mut AnyTransaction<'_>,
    model: &str,
    sql: &str,
    bindings: &[Value<'_>],
) -> Result<Vec<AnyRow>> {
    let table = store::passage_table(model)?;
    let sql = sql.replace("{passages}", table);
    let mut query = tx.query(AssertSqlSafe(sql));
    for binding in bindings {
        query = query.bind(binding.clone());
    }
    Ok(query.select().await?)
}

/// A transaction-local cursor bounds client-side passage storage. Callers consume
/// one cursor at a time. Ending the transaction also releases the cursor.
pub(crate) struct RowBatches {
    cursor: String,
}

pub(crate) const ROW_BATCH_SIZE: usize = 128;

impl RowBatches {
    pub(crate) async fn open(
        tx: &mut AnyTransaction<'_>,
        model: &str,
        sql: &str,
        bindings: &[Value<'_>],
    ) -> Result<Self> {
        let table = store::passage_table(model)?;
        let sql = sql.replace("{passages}", table);
        // SQLx caches the result columns of FETCH by statement text. Give
        // different query projections different cursor names on the same connection.
        let key = blake3::hash(sql.as_bytes()).to_hex();
        let cursor = format!("semlar_evidence_{}", &key[..24]);
        let mut query = tx.query(AssertSqlSafe(format!(
            "DECLARE {cursor} NO SCROLL CURSOR FOR {sql}"
        )));
        for binding in bindings {
            query = query.bind(binding.clone());
        }
        query.statement().await?;
        Ok(Self { cursor })
    }

    pub(crate) async fn close(self, tx: &mut AnyTransaction<'_>) -> Result<()> {
        tx.query(AssertSqlSafe(format!("CLOSE {}", self.cursor)))
            .statement()
            .await?;
        Ok(())
    }

    /// Advance within the ordered result without sending those rows to the client.
    pub(crate) async fn skip(&mut self, tx: &mut AnyTransaction<'_>, count: i64) -> Result<()> {
        tx.query(AssertSqlSafe(format!(
            "MOVE FORWARD {count} FROM {}",
            self.cursor
        )))
        .statement()
        .await?;
        Ok(())
    }

    pub(crate) async fn next(&mut self, tx: &mut AnyTransaction<'_>) -> Result<Vec<AnyRow>> {
        self.next_limit(tx, ROW_BATCH_SIZE).await
    }

    pub(crate) async fn next_limit(
        &mut self,
        tx: &mut AnyTransaction<'_>,
        limit: usize,
    ) -> Result<Vec<AnyRow>> {
        Ok(tx
            .query(AssertSqlSafe(format!(
                "FETCH FORWARD {} FROM {}",
                limit.min(ROW_BATCH_SIZE),
                self.cursor
            )))
            .select()
            .await?)
    }
}

pub(crate) fn number(row: &AnyRow, index: usize) -> Result<usize> {
    let value: i64 = row.try_get(index)?;
    Ok(usize::try_from(value).context("invalid indexed source line")?)
}

#[derive(Debug)]
pub(crate) struct CitationUnavailable(&'static str);

impl std::fmt::Display for CitationUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for CitationUnavailable {}

#[derive(Debug)]
pub struct StaleCitationError {
    pub handle: String,
    pub root: String,
    pub path: String,
}

impl std::fmt::Display for StaleCitationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "cited source has changed; refresh the index before requesting surrounding lines",
        )
    }
}
impl std::error::Error for StaleCitationError {}

#[derive(Debug, Serialize)]
pub struct CitationRecovery {
    pub error: &'static str,
    pub message: String,
    pub handle: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub suggested_commands: Vec<String>,
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

/// Recover only metadata supported by this handle or its retained history.
pub async fn citation_recovery(
    model: &str,
    cited_handle: &str,
    error: &laravel::Error,
) -> Result<Option<CitationRecovery>> {
    if let Some(stale) = error.downcast_ref::<StaleCitationError>() {
        return Ok(Some(CitationRecovery {
            error: "stale_source",
            message: stale.to_string(),
            handle: stale.handle.clone(),
            root: Some(stale.root.clone()),
            path: Some(stale.path.clone()),
            suggested_commands: vec![
                format!("semlar index {}", shell_quote(&stale.root)),
                format!("semlar relocate {}", stale.handle),
            ],
        }));
    }
    if error.downcast_ref::<CitationUnavailable>().is_none() {
        return Ok(None);
    }
    let mut tx = snapshot().await?;
    let previous = tx
        .query("SELECT root,path FROM passage_history WHERE model=$1 AND handle=$2")
        .bind(model)
        .bind(cited_handle)
        .select_one()
        .await?;
    let root = previous
        .as_ref()
        .map(|row| row.try_get::<String>("root"))
        .transpose()?;
    let path = previous
        .as_ref()
        .map(|row| row.try_get::<String>("path"))
        .transpose()?;
    let mut suggested_commands = Vec::new();
    if let Some(root) = &root {
        suggested_commands.push(format!("semlar index {}", shell_quote(root)));
    }
    suggested_commands.push(format!("semlar relocate {cited_handle}"));
    tx.commit().await?;
    Ok(Some(CitationRecovery {
        error: "citation_unavailable",
        message: error.to_string(),
        handle: cited_handle.to_owned(),
        root,
        path,
        suggested_commands,
    }))
}

impl std::fmt::Display for CitationRecovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "{}", self.message)?;
        for command in &self.suggested_commands {
            writeln!(f, "{command}")?;
        }
        Ok(())
    }
}
