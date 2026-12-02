//! Retrieve cited passages without loading an embedding model.
use crate::store;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::{collections::HashMap, fs, path::Path};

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

/// Identify an exact indexed excerpt. Reused SQLite row IDs cannot redirect a
/// handle to a passage with a different path, range or content.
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
pub fn get(path: &Path, cited_handle: &str, context_lines: usize) -> Result<Evidence> {
    let mut db = store::open_read(path)?;
    let tx = db.transaction()?;
    let (mut result, file_hash) = validated(&tx, cited_handle)?;
    if context_lines > 0 {
        let bytes = fs::read(&result.path)
            .with_context(|| format!("reading cited source {}", result.path))?;
        ensure!(
            blake3::hash(&bytes).to_hex().as_str() == file_hash,
            "cited source has changed; refresh the index before requesting surrounding lines"
        );
        let source = String::from_utf8(bytes).context("cited source must be UTF-8")?;
        let lines: Vec<_> = source.split_inclusive('\n').collect();
        ensure!(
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
    tx.commit()?;
    Ok(result)
}

/// A file's indexed declarations, read from the same snapshot as its citation.
#[derive(Debug, Serialize)]
pub struct Outline {
    pub handle: String,
    pub root: String,
    pub path: String,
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
pub fn outline(path: &Path, cited_handle: &str) -> Result<Outline> {
    let mut db = store::open_read(path)?;
    let tx = db.transaction()?;
    let (cited, _) = validated(&tx, cited_handle)?;
    let result = outline_in(&tx, &cited)?;
    tx.commit()?;
    Ok(result)
}

pub(crate) fn outline_in(tx: &Connection, cited: &Evidence) -> Result<Outline> {
    let mut declarations = {
        let mut statement = tx.prepare(
            "WITH ranked AS (
                SELECT id,symbol,kind,signature,declaration_line,start_line,end_line,text,row_number() OVER (
                    PARTITION BY declaration_line,symbol
                    ORDER BY (declaration_line BETWEEN start_line AND end_line) DESC,start_line,end_line,id) AS position
                FROM passages WHERE root=?1 AND path=?2 AND declaration_line>0
            )
            SELECT id,symbol,kind,signature,declaration_line,start_line,end_line,text
            FROM ranked WHERE position=1 ORDER BY declaration_line,start_line,id",
        )?;
        statement
            .query_map(params![cited.root, cited.path], |row| {
                let id = row.get(0)?;
                let start_line = row.get(5)?;
                let end_line = row.get(6)?;
                let text: String = row.get(7)?;
                Ok(Declaration {
                    handle: handle(id, &cited.path, start_line, end_line, &text),
                    symbol: row.get(1)?,
                    kind: row.get(2)?,
                    signature: row.get(3)?,
                    declaration_line: row.get(4)?,
                    start_line,
                    end_line,
                    tests: Vec::new(),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    // Restrict definition lookup to the file's symbols using passages_symbol.
    // Count declaration identities rather than chunks, including test declarations.
    // All roots are checked at every call/passage join to prevent cross-root links.
    let mut tests = HashMap::<String, Vec<TestReference>>::new();
    {
        let mut statement = tx.prepare(
            "WITH target_symbols AS (
                SELECT DISTINCT symbol FROM passages
                WHERE root=?1 AND path=?2 AND declaration_line>0 AND symbol<>''
            ), definitions AS (
                SELECT p.symbol,p.path,p.declaration_line FROM target_symbols s
                JOIN passages p ON p.symbol=s.symbol AND p.root=?1
                WHERE p.declaration_line>0
                GROUP BY p.symbol,p.path,p.declaration_line
            ), unambiguous AS (
                SELECT symbol FROM definitions GROUP BY symbol HAVING count(*)=1
            ), callers AS (
                SELECT DISTINCT u.symbol AS target,p.path,p.symbol,p.declaration_line
                FROM unambiguous u
                JOIN passage_calls c ON c.name=u.symbol AND c.root=?1
                JOIN passages p ON p.id=c.passage_id AND p.root=c.root
                WHERE p.kind='test' AND p.declaration_line>0
            ), ranked_tests AS (
                SELECT c.target,p.id,p.root,p.path,p.symbol,p.kind,p.signature,p.declaration_line,p.start_line,p.end_line,p.text,row_number() OVER (
                    PARTITION BY c.target,p.path,p.symbol,p.declaration_line
                    ORDER BY (p.declaration_line BETWEEN p.start_line AND p.end_line) DESC,p.start_line,p.end_line,p.id) AS position
                FROM callers c JOIN passages p
                ON p.root=?1 AND p.path=c.path AND p.symbol=c.symbol
                AND p.declaration_line=c.declaration_line AND p.kind='test'
            )
            SELECT target,id,root,path,symbol,kind,signature,declaration_line,
                start_line,end_line,text FROM ranked_tests WHERE position=1
            ORDER BY target,path,declaration_line,start_line,id",
        )?;
        let rows = statement.query_map(params![cited.root, cited.path], |row| {
            let id = row.get(1)?;
            let path: String = row.get(3)?;
            let start_line = row.get(8)?;
            let end_line = row.get(9)?;
            let text: String = row.get(10)?;
            Ok((
                row.get::<_, String>(0)?,
                TestReference {
                    handle: handle(id, &path, start_line, end_line, &text),
                    root: row.get(2)?,
                    path,
                    symbol: row.get(4)?,
                    kind: row.get(5)?,
                    signature: row.get(6)?,
                    declaration_line: row.get(7)?,
                    start_line,
                    end_line,
                },
            ))
        })?;
        for row in rows {
            let (symbol, reference) = row?;
            tests.entry(symbol).or_default().push(reference);
        }
    }
    for declaration in &mut declarations {
        declaration.tests = tests.remove(&declaration.symbol).unwrap_or_default();
    }
    Ok(Outline {
        handle: cited.handle.clone(),
        root: cited.root.clone(),
        path: cited.path.clone(),
        declarations,
    })
}

pub(crate) fn parse_handle(cited_handle: &str) -> Result<i64> {
    let parts: Vec<_> = cited_handle.split('-').collect();
    ensure!(
        parts.len() == 3
            && parts[0] == "sem1"
            && parts[2].len() == 64
            && parts[2].bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid evidence handle"
    );
    let id: i64 = parts[1].parse().context("invalid evidence row ID")?;
    ensure!(id > 0, "invalid evidence row ID");
    Ok(id)
}

pub(crate) fn validated(db: &Connection, cited_handle: &str) -> Result<(Evidence, String)> {
    let id = parse_handle(cited_handle)?;
    let row = db
        .query_row(
            "SELECT p.root,p.path,p.symbol,p.kind,p.start_line,p.end_line,p.text,f.hash
         FROM passages p JOIN files f ON f.path=p.path WHERE p.id=?1",
            [id],
            |r| {
                Ok((
                    Evidence {
                        handle: cited_handle.to_owned(),
                        root: r.get(0)?,
                        path: r.get(1)?,
                        symbol: r.get(2)?,
                        kind: r.get(3)?,
                        start_line: r.get(4)?,
                        end_line: r.get(5)?,
                        text: r.get(6)?,
                    },
                    r.get::<_, String>(7)?,
                ))
            },
        )
        .optional()?
        .context("cited passage is unavailable; search again after refreshing the index")?;
    let (result, file_hash) = row;
    ensure!(
        handle(
            id,
            &result.path,
            result.start_line,
            result.end_line,
            &result.text
        ) == cited_handle,
        "cited passage has changed; search again after refreshing the index"
    );
    Ok((result, file_hash))
}
