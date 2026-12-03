//! Retrieve cited passages without loading an embedding model.
use crate::store;
use anyhow::Context;
use laravel::Result;
use laravel::db::{self, AnyRow, AnyTransaction, Value, sqlx::AssertSqlSafe};
use serde::Serialize;
use std::{collections::HashMap, fs};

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
    if context_lines > 0 {
        let bytes = fs::read(&result.path)
            .with_context(|| format!("reading cited source {}", result.path))?;
        crate::require!(
            blake3::hash(&bytes).to_hex().as_str() == file_hash,
            "cited source has changed; refresh the index before requesting surrounding lines"
        );
        let source = String::from_utf8(bytes).context("cited source must be UTF-8")?;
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
    tx.commit().await?;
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
    for row in rows(tx, model, r#"WITH ranked AS (
                SELECT id,symbol,kind,signature,declaration_line,start_line,end_line,text,row_number() OVER (
                    PARTITION BY declaration_line,symbol
                    ORDER BY (declaration_line BETWEEN start_line AND end_line) DESC,start_line,end_line,id) AS position
                FROM {passages} WHERE root=$1 AND path=$2 AND declaration_line>0
            )
            SELECT id,symbol,kind,signature,declaration_line,start_line,end_line,text
            FROM ranked WHERE position=1 ORDER BY declaration_line,start_line,id"#, &[cited.root.as_str().into(), cited.path.as_str().into()]).await? {
        let id: i64 = row.try_get(0)?;
        let start_line = number(&row, 5)?;
        let end_line = number(&row, 6)?;
        let text: String = row.try_get(7)?;
        declarations.push(Declaration {
            handle: handle(id, &cited.path, start_line, end_line, &text),
            symbol: row.try_get(1)?, kind: row.try_get(2)?, signature: row.try_get(3)?,
            declaration_line: number(&row, 4)?, start_line, end_line, tests: Vec::new(),
        });
    }
    let mut tests = HashMap::<String, Vec<TestReference>>::new();
    for row in rows(tx, model, r#"WITH target_symbols AS (
                SELECT DISTINCT symbol FROM {passages}
                WHERE root=$1 AND path=$2 AND declaration_line>0 AND symbol<>''
            ), definitions AS (
                SELECT p.symbol,p.path,p.declaration_line FROM target_symbols s
                JOIN {passages} p ON p.symbol=s.symbol AND p.root=$1
                WHERE p.declaration_line>0
                GROUP BY p.symbol,p.path,p.declaration_line
            ), unambiguous AS (
                SELECT symbol FROM definitions GROUP BY symbol HAVING count(*)=1
            ), callers AS (
                SELECT DISTINCT u.symbol AS target,p.path,p.symbol,p.declaration_line
                FROM unambiguous u
                JOIN passage_calls c ON c.name=u.symbol AND c.root=$1 AND c.model=$3
                JOIN {passages} p ON p.id=c.passage_id AND p.root=c.root
                WHERE p.kind='test' AND p.declaration_line>0
            ), ranked_tests AS (
                SELECT c.target,p.id,p.root,p.path,p.symbol,p.kind,p.signature,p.declaration_line,p.start_line,p.end_line,p.text,row_number() OVER (
                    PARTITION BY c.target,p.path,p.symbol,p.declaration_line
                    ORDER BY (p.declaration_line BETWEEN p.start_line AND p.end_line) DESC,p.start_line,p.end_line,p.id) AS position
                FROM callers c JOIN {passages} p
                ON p.root=$1 AND p.path=c.path AND p.symbol=c.symbol
                AND p.declaration_line=c.declaration_line AND p.kind='test'
            )
            SELECT target,id,root,path,symbol,kind,signature,declaration_line,
                start_line,end_line,text FROM ranked_tests WHERE position=1
            ORDER BY target,path,declaration_line,start_line,id"#, &[cited.root.as_str().into(), cited.path.as_str().into(), model.into()]).await? {
        let id: i64 = row.try_get(1)?;
        let path: String = row.try_get(3)?;
        let start_line = number(&row, 8)?;
        let end_line = number(&row, 9)?;
        let text: String = row.try_get(10)?;
        tests.entry(row.try_get(0)?).or_default().push(TestReference {
            handle: handle(id, &path, start_line, end_line, &text), root: row.try_get(2)?, path,
            symbol: row.try_get(4)?, kind: row.try_get(5)?, signature: row.try_get(6)?,
            declaration_line: number(&row, 7)?, start_line, end_line,
        });
    }
    for declaration in &mut declarations {
        declaration.tests = tests.remove(&declaration.symbol).unwrap_or_default();
    }
    Ok(Outline {
        handle: cited.handle.clone(),
        root: cited.root.clone(),
        path: cited.path.clone(),
        capability: crate::passages::structural_capability(std::path::Path::new(&cited.path)),
        limitation: crate::passages::declaration_limitation(std::path::Path::new(&cited.path)),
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
/// one cursor per snapshot; commit or rollback also closes it on every exit path.
pub(crate) struct RowBatches;

pub(crate) const ROW_BATCH_SIZE: usize = 128;

impl RowBatches {
    pub(crate) async fn open(
        tx: &mut AnyTransaction<'_>,
        model: &str,
        sql: &str,
        bindings: &[Value<'_>],
    ) -> Result<Self> {
        let table = store::passage_table(model)?;
        let sql = format!(
            "DECLARE semlar_evidence_rows NO SCROLL CURSOR FOR {}",
            sql.replace("{passages}", table)
        );
        let mut query = tx.query(AssertSqlSafe(sql));
        for binding in bindings {
            query = query.bind(binding.clone());
        }
        query.statement().await?;
        Ok(Self)
    }

    /// Advance within the ordered result without sending those rows to the client.
    pub(crate) async fn skip(&mut self, tx: &mut AnyTransaction<'_>, count: i64) -> Result<()> {
        tx.query(AssertSqlSafe(format!(
            "MOVE FORWARD {count} FROM semlar_evidence_rows"
        )))
        .statement()
        .await?;
        Ok(())
    }

    pub(crate) async fn next(&mut self, tx: &mut AnyTransaction<'_>) -> Result<Vec<AnyRow>> {
        Ok(tx
            .query(AssertSqlSafe(format!(
                "FETCH FORWARD {ROW_BATCH_SIZE} FROM semlar_evidence_rows"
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
