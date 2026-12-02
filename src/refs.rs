//! Case-sensitive literal references from the published index.
use crate::{evidence, store};
use anyhow::{Result, ensure};
use rusqlite::params;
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
pub fn refs(db: &Path, literal: &str, limit: usize) -> Result<References> {
    ensure!(
        !literal.trim().is_empty() && !literal.contains(['\n', '\r', '\0']),
        "provide a non-empty single-line literal"
    );
    ensure!(
        (1..=1000).contains(&limit),
        "limit must be between 1 and 1000"
    );
    let db = store::open_read(db)?;
    let mut stmt = db.prepare(
        "SELECT id,path,kind,start_line,end_line,text FROM passages
         WHERE instr(text,?1)>0 ORDER BY kind,path,start_line,end_line,id",
    )?;
    let mut rows = stmt.query(params![literal])?;
    let mut groups = BTreeMap::<String, ReferenceGroup>::new();
    let mut seen = std::collections::HashSet::new();
    while let Some(row) = rows.next()? {
        let kind: String = row.get(2)?;
        if groups.get(&kind).is_some_and(|g| g.truncated) {
            continue;
        }
        let path: String = row.get(1)?;
        let start: usize = row.get(3)?;
        let text: String = row.get(5)?;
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
                    row.get(0)?,
                    &path,
                    start,
                    row.get(4)?,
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

    #[test]
    fn returns_unique_cited_lines_and_reports_group_limits() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("index.db");
        let conn = rusqlite::Connection::open(&path)?;
        conn.execute_batch(
            "CREATE TABLE meta(key PRIMARY KEY,value);
          INSERT INTO meta VALUES('schema_version','2');
          CREATE TABLE passages(id INTEGER PRIMARY KEY,path,kind,start_line,end_line,text);
          INSERT INTO passages VALUES(1,'a','code',5,6,'\nMY_KEY');
          INSERT INTO passages VALUES(2,'a','code',6,6,'MY_KEY');
          INSERT INTO passages VALUES(3,'b','code',11,11,'MY_KEY');
          INSERT INTO passages VALUES(4,'b.md','note',3,3,'MY_KEY_SUFFIX');",
        )?;
        let found = refs(&path, "MY_KEY", 1)?;
        let group = &found.groups["code"];
        assert!(group.truncated);
        assert_eq!(group.lines[0].line, 6);
        assert!(group.lines[0].handle.starts_with("sem1-1-"));
        assert!(!found.groups.contains_key("note"));
        Ok(())
    }
}
