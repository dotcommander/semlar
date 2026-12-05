//! Conservative, model-free diagnostic navigation over a committed index snapshot.
use crate::{evidence, store};
use laravel::Result;
use laravel::db::{AnyRow, AnyTransaction, sqlx::AssertSqlSafe};
use serde::Serialize;
use std::{collections::HashSet, fmt, path::Path};

const MAX_INPUT: usize = 64 * 1024;
const MAX_LOCATIONS: usize = 32;
pub(crate) const MAX_HITS: usize = 20;
const MAX_CANDIDATES: usize = 256;
const MAX_TEXT: usize = 64 * 1024;

#[derive(Debug, Serialize)]
pub struct TraceResult {
    pub hits: Vec<TraceHit>,
    /// A requested limit or a bounded candidate/input stage omitted evidence.
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct TraceHit {
    pub path: String,
    pub line: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub handle: String,
    pub reason: String,
    pub text: String,
    pub matched_fragment: String,
}

impl fmt::Display for TraceResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.hits.is_empty() {
            writeln!(f, "No supported source match.")?;
        }
        for hit in &self.hits {
            writeln!(f, "{}:{}  {}", hit.path, hit.line, hit.reason)?;
            writeln!(f, "  Matched {:?}", hit.matched_fragment)?;
            writeln!(f, "  {}", hit.handle)?;
            writeln!(f, "{}", hit.text)?;
        }
        if self.truncated {
            writeln!(f, "Results limited; additional evidence may be omitted.")?;
        }
        Ok(())
    }
}

/// Read only indexed excerpts; never load models or consult mutable source files.
/// Input is limited to 64 KiB; at most 1,024 colon positions, 32 locations,
/// 8 KiB of message text, 16 FTS terms, 256 message candidates, 128 literals
/// per candidate and 20 excerpts (each at most 64 KiB) are considered.
pub async fn trace(model: &str, diagnostic: &str, limit: usize) -> Result<TraceResult> {
    trace_in_root(model, diagnostic, limit, None).await
}

/// Restrict every location and message candidate to one registered root.
pub async fn trace_in_root(
    model: &str,
    diagnostic: &str,
    limit: usize,
    root: Option<&Path>,
) -> Result<TraceResult> {
    crate::require!(
        diagnostic.len() <= MAX_INPUT,
        "diagnostic exceeds 64 KiB limit"
    );
    let table = store::passage_table(model)?;
    let mut tx = evidence::snapshot().await?;
    let root = match root {
        Some(root) => Some(crate::registered_root::resolve(&mut tx, model, root).await?),
        None => None,
    };
    let cap = limit.min(MAX_HITS);
    let mut result = TraceResult {
        hits: Vec::new(),
        truncated: false,
    };
    if cap == 0 {
        tx.commit().await?;
        return Ok(result);
    }
    let locations = locations(diagnostic);
    result.truncated = locations.len() > MAX_LOCATIONS || diagnostic.matches(':').count() > 1024;
    let mut seen = HashSet::new();
    for location in locations.iter().take(MAX_LOCATIONS) {
        let paths = matching_paths(&mut tx, model, &location.path, root.as_deref()).await?;
        // A basename or relative suffix shared by roots is not resolved by row order.
        if paths.len() != 1 {
            continue;
        }
        let hit = tx
            .query(AssertSqlSafe(format!(
                "SELECT id,path,start_line,end_line,text FROM {table}
                 WHERE path=$1 AND $2 BETWEEN start_line AND end_line AND octet_length(text)<=$3
                 AND ($4::text IS NULL OR root=$4)
                 ORDER BY end_line-start_line,start_line,id LIMIT 1"
            )))
            .bind(&paths[0])
            .bind(location.line as i64)
            .bind(MAX_TEXT as i64)
            .bind(root.as_deref())
            .select_one()
            .await?
            .map(|row| passage(&row, location.line, "observed location", &location.fragment))
            .transpose()?;
        if let Some(hit) = hit
            && seen.insert((hit.path.clone(), hit.line))
        {
            result.hits.push(hit);
        }
    }
    if result.hits.is_empty() {
        message_hits(&mut tx, table, diagnostic, root.as_deref(), &mut result).await?;
    }
    if result.hits.len() > cap {
        result.truncated = true;
        result.hits.truncate(cap);
    }
    tx.commit().await?;
    Ok(result)
}

fn passage(row: &AnyRow, line: usize, reason: &str, fragment: &str) -> Result<TraceHit> {
    let id = row.try_get("id")?;
    let path: String = row.try_get("path")?;
    let start_line = row.try_get::<i64>("start_line")? as usize;
    let end_line = row.try_get::<i64>("end_line")? as usize;
    let text: String = row.try_get("text")?;
    Ok(TraceHit {
        handle: evidence::handle(id, &path, start_line, end_line, &text),
        path,
        line,
        start_line,
        end_line,
        text,
        reason: reason.to_owned(),
        matched_fragment: fragment.to_owned(),
    })
}

struct Location {
    path: String,
    line: usize,
    fragment: String,
}

fn locations(input: &str) -> Vec<Location> {
    let mut found = Vec::new();
    for (colon, _) in input.match_indices(':').take(1024) {
        let tail = &input[colon + 1..];
        let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            continue;
        }
        let Ok(line) = tail[..digits].parse::<usize>() else {
            continue;
        };
        if line == 0 {
            continue;
        }
        let before = &input[..colon];
        let start = before
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace() || matches!(c, '(' | '[' | '"' | '\'' | '`' | '='))
            .map_or(0, |(i, c)| i + c.len_utf8());
        let path = &before[start..];
        if !crate::passages::supported(Path::new(path)) {
            continue;
        }
        if path.contains(':') || path.split('/').any(|part| part == "..") {
            continue;
        }
        let mut end = colon + 1 + digits;
        if input.as_bytes().get(end) == Some(&b':') {
            let cols = input[end + 1..]
                .bytes()
                .take_while(u8::is_ascii_digit)
                .count();
            if cols > 0 {
                end += 1 + cols;
            }
        }
        found.push(Location {
            path: path.trim_start_matches("./").to_owned(),
            line,
            fragment: input[start..end].to_owned(),
        });
        if found.len() > MAX_LOCATIONS {
            break;
        }
    }
    found
}

async fn matching_paths(
    tx: &mut AnyTransaction<'_>,
    model: &str,
    path: &str,
    root: Option<&str>,
) -> Result<Vec<String>> {
    let rows = tx.query("SELECT path FROM files WHERE model=$1 AND (path=$2 OR ($3 AND right(path,length($4))=$4)) AND ($5::text IS NULL OR root=$5) ORDER BY path LIMIT 2")
        .bind(model)
        .bind(path)
        .bind(!path.starts_with('/'))
        .bind(format!("/{path}"))
        .bind(root)
        .select().await?;
    rows.into_iter()
        .map(|row| Ok(row.try_get("path")?))
        .collect()
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty())
}

fn distinctive(text: &str) -> bool {
    let normalized = text.trim().to_ascii_lowercase();
    let useful = words(&normalized)
        .filter(|w| {
            w.len() >= 3
                && !matches!(
                    *w,
                    "error"
                        | "failed"
                        | "failure"
                        | "panic"
                        | "runtime"
                        | "goroutine"
                        | "thread"
                        | "stack"
                        | "trace"
                        | "the"
                        | "and"
                        | "for"
                        | "with"
                        | "from"
                        | "not"
                        | "found"
                        | "permission"
                        | "denied"
                        | "unknown"
                        | "invalid"
                        | "unexpected"
                        | "nil"
                        | "pointer"
                )
        })
        .count();
    normalized.len() >= 12 && useful >= 2
}

async fn message_hits(
    tx: &mut AnyTransaction<'_>,
    table: &str,
    input: &str,
    root: Option<&str>,
    result: &mut TraceResult,
) -> Result<()> {
    // Frame metadata is useful for locations, never for message retrieval.
    let mut message: String = input
        .lines()
        .filter(|line| {
            let line = line.trim();
            !line.is_empty()
                && !line.starts_with("goroutine ")
                && !line.starts_with("stack backtrace:")
                && !line.starts_with("at ")
                && !line.contains(" +0x")
                && locations(line).is_empty()
                && !(line.starts_with(|c: char| c.is_ascii_digit()) && line.contains(": "))
        })
        .take(32)
        .collect::<Vec<_>>()
        .join("\n");
    if message.len() > 8192 {
        let mut end = 8192;
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        message.truncate(end);
        result.truncated = true;
    }
    if !distinctive(&message) {
        return Ok(());
    }
    let mut terms = HashSet::new();
    let query = words(&message)
        .filter(|w| w.len() >= 4 && w.len() <= 64)
        .filter_map(|w| {
            let w = w.to_ascii_lowercase();
            terms.insert(w.clone()).then(|| format!("'{w}'"))
        })
        .take(16)
        .collect::<Vec<_>>()
        .join(" | ");
    if query.is_empty() {
        return Ok(());
    }
    // Candidate lookup is model-free. Only verified source literals below
    // establish a diagnostic emitter, regardless of this broad text match.
    let rows = tx
        .query(AssertSqlSafe(format!(
            "SELECT id,path,start_line,end_line,text FROM {table}
         WHERE to_tsvector('simple',text) @@ to_tsquery('simple',$1)
         AND octet_length(text)<=$2 AND ($4::text IS NULL OR root=$4)
         ORDER BY ts_rank_cd(to_tsvector('simple',text),to_tsquery('simple',$1)) DESC,id LIMIT $3"
        )))
        .bind(&query)
        .bind(MAX_TEXT as i64)
        .bind((MAX_CANDIDATES + 1) as i64)
        .bind(root)
        .select()
        .await?;
    let candidates = rows
        .iter()
        .map(|row| {
            passage(
                row,
                row.try_get::<i64>("start_line")? as usize,
                "literal message",
                "",
            )
        })
        .collect::<Result<Vec<_>>>()?;
    result.truncated |= candidates.len() > MAX_CANDIDATES;
    let mut seen = HashSet::new();
    for mut hit in candidates.into_iter().take(MAX_CANDIDATES) {
        let mut block_comment = false;
        let mut literals_seen = 0;
        for (offset, line) in hit.text.lines().enumerate() {
            let literals = string_literals(line, &mut block_comment);
            literals_seen += literals.len();
            if literals_seen > 128 {
                result.truncated = true;
                break;
            }
            if let Some(fragment) = literals
                .into_iter()
                .find(|literal| template_matches(literal, &message))
            {
                hit.line = hit.start_line + offset;
                hit.matched_fragment = fragment;
                if seen.insert((hit.path.clone(), hit.line)) {
                    result.hits.push(hit);
                }
                break;
            }
        }
        if result.hits.len() > MAX_HITS {
            break;
        }
    }
    Ok(())
}

// Only quoted source strings provide message evidence. Comments, identifiers,
// declaration names and arbitrary source prose cannot produce fallback hits.
fn string_literals(line: &str, block_comment: &mut bool) -> Vec<String> {
    let mut result = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if *block_comment {
            if c == '*' && chars.peek() == Some(&'/') {
                chars.next();
                *block_comment = false;
            }
            continue;
        }
        if c == '/' && chars.peek() == Some(&'/') {
            break;
        }
        if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            *block_comment = true;
            continue;
        }
        if !matches!(c, '"' | '`') {
            continue;
        }
        let quote = c;
        let mut value = String::new();
        let mut closed = false;
        while let Some(c) = chars.next() {
            if c == quote {
                closed = true;
                break;
            }
            if c == '\\' && quote == '"' {
                if let Some(escaped) = chars.next() {
                    value.push(match escaped {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        other => other,
                    });
                }
            } else {
                value.push(c);
            }
        }
        if closed && value.len() <= 4096 {
            result.push(value);
        }
    }
    result
}

fn template_matches(template: &str, message: &str) -> bool {
    let mut parts = Vec::new();
    let mut literal = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '{' {
            if chars.peek() == Some(&'{') {
                chars.next();
                literal.push('{');
                continue;
            }
            let mut closed = false;
            for next in chars.by_ref() {
                if next == '}' {
                    closed = true;
                    break;
                }
            }
            if !closed {
                return false;
            }
            parts.push(std::mem::take(&mut literal));
        } else if c == '%' {
            if chars.peek() == Some(&'%') {
                chars.next();
                literal.push('%');
                continue;
            }
            let mut closed = false;
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    closed = true;
                    break;
                }
                if !(next.is_ascii_digit()
                    || matches!(next, '#' | '+' | '-' | '.' | ' ' | '[' | ']' | '*'))
                {
                    return false;
                }
            }
            if !closed {
                return false;
            }
            parts.push(std::mem::take(&mut literal));
        } else if c == '}' && chars.peek() == Some(&'}') {
            chars.next();
            literal.push('}');
        } else {
            literal.push(c);
        }
    }
    parts.push(literal);
    if !distinctive(&parts.join(" ")) {
        return false;
    }
    let message = message.to_ascii_lowercase();
    let mut rest = message.as_str();
    for part in &parts {
        if part.is_empty() {
            continue;
        }
        let part = part.to_ascii_lowercase();
        let Some(pos) = rest.find(&part) else {
            return false;
        };
        rest = &rest[pos + part.len()..];
    }
    true
}
