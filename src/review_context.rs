//! Build cited review context from a unified diff without applying it.
use crate::{
    SearchModel,
    evidence::{self, Evidence},
    store,
};
use anyhow::{Context, Result, bail, ensure};
use laravel::db::{AnyRow, AnyTransaction, sqlx::AssertSqlSafe};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Serialize)]
pub struct ReviewResult {
    pub context: String,
    pub sources: Vec<ReviewSource>,
    pub unmatched_hunks: Vec<UnmatchedHunk>,
    pub used_tokens: usize,
    pub budget: usize,
    pub omitted_sources: usize,
}

#[derive(Debug, Serialize)]
pub struct ReviewSource {
    pub handle: String,
    pub root: String,
    pub path: String,
    pub symbol: String,
    pub kind: String,
    pub start_line: usize,
    pub end_line: usize,
    /// Syntactic evidence only; mentions and call names are not resolved edges.
    pub reasons: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct UnmatchedHunk {
    pub path: String,
    pub new_start: usize,
    pub new_count: usize,
    pub reason: String,
}

#[derive(Debug)]
struct Hunk {
    path: String,
    deleted: bool,
    start: usize,
    count: usize,
    expected: Vec<(usize, String)>,
    changed: Vec<usize>,
}

struct File {
    root: String,
    path: String,
    hash: String,
}

struct FileReview {
    index: usize,
    passages: Vec<(Evidence, usize)>,
    verified: Option<VerifiedText>,
    outline: Option<evidence::Outline>,
}

struct VerifiedText {
    text: String,
    // Byte offsets of the first line, and of each line after a newline.
    starts: Vec<usize>,
}

impl VerifiedText {
    fn new(text: String) -> Self {
        let starts = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        Self { text, starts }
    }

    fn line(&self, number: usize) -> Option<&str> {
        let start = *self.starts.get(number.checked_sub(1)?)?;
        let end = self.starts.get(number).copied().unwrap_or(self.text.len());
        self.text[start..end].lines().next()
    }
}

struct Candidate {
    evidence: Evidence,
    reasons: BTreeSet<String>,
}

/// Resolve only one indexed root, validate new-side content, then select enclosing
/// declarations, direct-calling tests and lexical mentions. No patch, model
/// download, working-file mutation or index refresh occurs.
pub async fn review_context(
    patch: &str,
    root: Option<&Path>,
    budget: usize,
    model: &SearchModel,
) -> laravel::Result<ReviewResult> {
    let hunks = parse(patch)?;
    let model_name = model.name();
    let table = store::passage_table(model_name)?;
    let mut tx = evidence::snapshot().await?;
    let files = tx
        .query("SELECT root,path,hash FROM files WHERE model=$1 ORDER BY root,path")
        .bind(model_name)
        .select()
        .await?
        .into_iter()
        .map(|r| {
            Ok(File {
                root: r.try_get("root")?,
                path: r.try_get("path")?,
                hash: r.try_get("hash")?,
            })
        })
        .collect::<laravel::Result<Vec<_>>>()?;
    let registered = tx
        .query("SELECT path FROM roots WHERE model=$1 ORDER BY path")
        .bind(model_name)
        .select()
        .await?
        .into_iter()
        .map(|r| Ok(r.try_get::<String>("path")?))
        .collect::<laravel::Result<BTreeSet<_>>>()?;
    let requested = root
        .map(|p| {
            fs::canonicalize(p).or_else(|_| {
                if p.is_absolute() {
                    Ok(p.to_owned())
                } else {
                    std::env::current_dir().map(|cwd| cwd.join(p))
                }
            })
        })
        .transpose()
        .context("resolving review root")?;
    if let Some(root) = &requested {
        crate::require!(
            registered.contains(&root.to_string_lossy().to_string()),
            "review root is not registered in this index: {}",
            root.display()
        );
    }
    // One filesystem probe chain per root, and indexed-path lookups rather than
    // a scan over every file for every hunk. Worktrees' .git files also qualify.
    let bases: Vec<_> = registered
        .iter()
        .filter(|r| {
            requested
                .as_ref()
                .is_none_or(|p| Path::new(r.as_str()) == p)
        })
        .map(|r| {
            let root = PathBuf::from(r);
            let repo = root
                .ancestors()
                .find(|p| p.join(".git").exists())
                .map(Path::to_owned);
            (root, repo)
        })
        .collect();
    let paths: BTreeMap<_, _> = files
        .iter()
        .enumerate()
        .map(|(i, f)| (PathBuf::from(&f.path), i))
        .collect();
    let matches: Vec<Vec<usize>> = hunks
        .iter()
        .map(|h| {
            let relative = Path::new(&h.path);
            if h.path.is_empty()
                || relative
                    .components()
                    .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
            {
                return Vec::new();
            }
            let mut matches = BTreeSet::new();
            for (root, repo) in &bases {
                for base in std::iter::once(root).chain(repo.iter()) {
                    if let Some(&i) = paths.get(&base.join(relative))
                        && Path::new(&files[i].root) == root
                        && Path::new(&files[i].path).starts_with(root)
                    {
                        matches.insert(i);
                    }
                }
            }
            matches.into_iter().collect()
        })
        .collect();
    let mut roots: Option<BTreeSet<&str>> = None;
    for (hunk, candidates) in hunks.iter().zip(&matches) {
        if hunk.deleted || hunk.changed.is_empty() || candidates.is_empty() {
            continue;
        }
        let these: BTreeSet<_> = candidates.iter().map(|&i| files[i].root.as_str()).collect();
        roots = Some(match roots {
            None => these,
            Some(previous) => previous.intersection(&these).copied().collect(),
        });
    }
    let selected_root = roots
        .as_ref()
        .filter(|r| r.len() == 1)
        .and_then(|r| r.first())
        .copied();
    let mut unmatched = Vec::new();
    let mut candidates = Vec::<Candidate>::new();
    let mut selected = BTreeMap::<String, usize>::new();
    let mut targets = BTreeSet::<(String, String, String, usize)>::new();
    let mut current_file: Option<FileReview> = None;
    for (hunk, matching) in hunks.iter().zip(&matches) {
        let reject = |reason: &str| UnmatchedHunk {
            path: hunk.path.clone(),
            new_start: hunk.start,
            new_count: hunk.count,
            reason: reason.into(),
        };
        if hunk.deleted {
            unmatched.push(reject("deleted file has no new-side declaration"));
            continue;
        }
        if hunk.count == 0 || hunk.changed.is_empty() {
            unmatched.push(reject(
                "deletion-only or zero-count hunk has no added new-side lines",
            ));
            continue;
        }
        let Some(root) = selected_root else {
            unmatched.push(reject(if matching.is_empty() {
                "new-side file is not indexed in the requested root"
            } else {
                "ambiguous or conflicting indexed roots; specify --root"
            }));
            continue;
        };
        let found: Vec<_> = matching
            .iter()
            .copied()
            .filter(|&i| files[i].root == root)
            .collect();
        if found.len() != 1 {
            unmatched.push(reject(if found.is_empty() {
                "new-side file is not indexed in the selected root"
            } else {
                "ambiguous new-side path in the selected root"
            }));
            continue;
        }
        let index = found[0];
        let review = match &mut current_file {
            Some(review) if review.index == index => review,
            slot => {
                let file = &files[index];
                let passages = file_passages(&mut tx, table, file).await?;
                slot.insert(FileReview {
                    index,
                    verified: verified_text(file, &passages),
                    passages,
                    outline: None,
                })
            }
        };
        let passages = &review.passages;
        if !matches_new_side(review.verified.as_ref(), hunk, passages) {
            unmatched.push(reject("index/diff mismatch: new-side added or context lines do not match verified indexed content; refresh the index for this diff"));
            continue;
        }
        let mut missing = false;
        let mut changed_declarations = BTreeSet::new();
        for line in &hunk.changed {
            // The smallest enclosing indexed chunk wins when declarations nest.
            let passage = passages
                .iter()
                .filter(|(e, declaration)| {
                    *declaration > 0 && e.start_line <= *line && *line <= e.end_line
                })
                .min_by_key(|(e, _)| (e.end_line - e.start_line, e.start_line, &e.handle));
            if let Some((e, declaration)) = passage {
                targets.insert((
                    e.root.clone(),
                    e.path.clone(),
                    e.symbol.clone(),
                    *declaration,
                ));
                changed_declarations.insert((e.symbol.clone(), *declaration));
                add(
                    &mut candidates,
                    &mut selected,
                    copy_evidence(e),
                    format!(
                        "changed new-side line {line}; indexed enclosing declaration {}",
                        e.symbol
                    ),
                );
            } else {
                missing = true;
            }
        }
        if missing {
            unmatched.push(reject(
                "some added new-side lines have no indexed enclosing declaration",
            ));
        }
        if let Some((first, _)) = passages.first() {
            let outline = match &mut review.outline {
                Some(outline) => outline,
                slot => slot.insert(evidence::outline_in(&mut tx, model_name, first).await?),
            };
            for declaration in &outline.declarations {
                if !changed_declarations
                    .contains(&(declaration.symbol.clone(), declaration.declaration_line))
                {
                    continue;
                }
                if let Some(e) = by_handle(&mut tx, table, &declaration.handle).await? {
                    add(
                        &mut candidates,
                        &mut selected,
                        e,
                        format!("declaration of changed symbol {}", declaration.symbol),
                    );
                }
                for test in &declaration.tests {
                    if let Some(e) = by_handle(&mut tx, table, &test.handle).await? {
                        add(
                            &mut candidates,
                            &mut selected,
                            e,
                            format!(
                                "direct call-name evidence in test for {} (syntactic; not resolved call graph)",
                                declaration.symbol
                            ),
                        );
                    }
                }
            }
        }
    }
    // Exact identifier boundaries avoid substring matches; every query is root scoped.
    for (root, path, symbol, declaration) in &targets {
        if symbol.is_empty() {
            continue;
        }
        let rows = tx.query(AssertSqlSafe(format!(
            "SELECT id,root,path,symbol,kind,start_line,end_line,text,declaration_line FROM {table} WHERE root=$1 AND strpos(text,$2)>0 ORDER BY path,start_line,end_line,id"
        )))
            .bind(root).bind(symbol).select().await?;
        let mentions = rows
            .iter()
            .map(passage_row)
            .collect::<laravel::Result<Vec<_>>>()?;
        for (e, line) in mentions {
            if e.path == *path && e.symbol == *symbol && line == *declaration {
                continue;
            }
            if identifier_mention(&e.text, symbol) {
                add(
                    &mut candidates,
                    &mut selected,
                    e,
                    format!("symbol mention of {symbol} (lexical; not resolved reference)"),
                );
            }
        }
    }
    let total = candidates.len();
    let mut context = String::new();
    let mut sources = Vec::new();
    for Candidate {
        evidence: e,
        reasons,
    } in candidates
    {
        let reasons: Vec<_> = reasons.into_iter().collect();
        let block = format!(
            "### [{}] {}:{}-{} [{}] {}\nReason: {}\n{}\n\n",
            e.handle,
            e.path,
            e.start_line,
            e.end_line,
            e.kind,
            e.symbol,
            reasons.join("; "),
            e.text
        );
        let proposed = format!("{context}{block}");
        if model.tokens(&proposed)? > budget {
            continue;
        }
        context = proposed;
        sources.push(ReviewSource {
            handle: e.handle,
            root: e.root,
            path: e.path,
            symbol: e.symbol,
            kind: e.kind,
            start_line: e.start_line,
            end_line: e.end_line,
            reasons,
        });
    }
    let used_tokens = model.tokens(&context)?;
    let omitted_sources = total - sources.len();
    tx.commit().await?;
    Ok(ReviewResult {
        context,
        sources,
        unmatched_hunks: unmatched,
        used_tokens,
        budget,
        omitted_sources,
    })
}

fn copy_evidence(e: &Evidence) -> Evidence {
    Evidence {
        handle: e.handle.clone(),
        root: e.root.clone(),
        path: e.path.clone(),
        symbol: e.symbol.clone(),
        kind: e.kind.clone(),
        start_line: e.start_line,
        end_line: e.end_line,
        text: e.text.clone(),
    }
}

fn add(
    candidates: &mut Vec<Candidate>,
    selected: &mut BTreeMap<String, usize>,
    evidence: Evidence,
    reason: String,
) {
    if let Some(&i) = selected.get(&evidence.handle) {
        candidates[i].reasons.insert(reason);
    } else {
        selected.insert(evidence.handle.clone(), candidates.len());
        candidates.push(Candidate {
            evidence,
            reasons: BTreeSet::from([reason]),
        });
    }
}

fn passage_row(r: &AnyRow) -> laravel::Result<(Evidence, usize)> {
    let id = r.try_get("id")?;
    let path: String = r.try_get("path")?;
    let start_line = r.try_get::<i64>("start_line")? as usize;
    let end_line = r.try_get::<i64>("end_line")? as usize;
    let text: String = r.try_get("text")?;
    Ok((
        Evidence {
            handle: evidence::handle(id, &path, start_line, end_line, &text),
            root: r.try_get("root")?,
            path,
            symbol: r.try_get("symbol")?,
            kind: r.try_get("kind")?,
            start_line,
            end_line,
            text,
        },
        r.try_get::<i64>("declaration_line")? as usize,
    ))
}

async fn file_passages(
    tx: &mut AnyTransaction<'_>,
    table: &str,
    f: &File,
) -> laravel::Result<Vec<(Evidence, usize)>> {
    let rows = tx.query(AssertSqlSafe(format!(
        "SELECT id,root,path,symbol,kind,start_line,end_line,text,declaration_line FROM {table} WHERE root=$1 AND path=$2 ORDER BY start_line,end_line,id"
    )))
        .bind(&f.root).bind(&f.path).select().await?;
    rows.iter().map(passage_row).collect()
}

async fn by_handle(
    tx: &mut AnyTransaction<'_>,
    table: &str,
    handle: &str,
) -> laravel::Result<Option<Evidence>> {
    let Some(id) = handle
        .split('-')
        .nth(1)
        .and_then(|id| id.parse::<i64>().ok())
    else {
        return Ok(None);
    };
    let row = tx.query(AssertSqlSafe(format!(
        "SELECT id,root,path,symbol,kind,start_line,end_line,text,declaration_line FROM {table} WHERE id=$1"
    )))
        .bind(id).select_one().await?;
    if let Some(row) = row {
        let (e, _) = passage_row(&row)?;
        crate::require!(
            e.handle == handle,
            "review citation changed within snapshot"
        );
        Ok(Some(e))
    } else {
        Ok(None)
    }
}

fn reconstructed_file(file: &File, passages: &[(Evidence, usize)]) -> Option<String> {
    // Extraction keeps source order but may omit whitespace-only spans. Try
    // only the line breaks implied by the stored line numbers; the whole-file
    // hash, never the reconstruction heuristic, establishes byte identity.
    let mut text = String::new();
    let mut next_line = 1;
    for (e, _) in passages {
        if e.start_line < next_line {
            return None;
        }
        for _ in next_line..e.start_line {
            text.push('\n');
        }
        text.push_str(&e.text);
        next_line = e.start_line + e.text.bytes().filter(|&b| b == b'\n').count();
    }
    if blake3::hash(text.as_bytes()).to_hex().as_str() == file.hash {
        return Some(text);
    }
    // AST selections commonly exclude the final newline.
    text.push('\n');
    (blake3::hash(text.as_bytes()).to_hex().as_str() == file.hash).then_some(text)
}

fn verified_text(file: &File, passages: &[(Evidence, usize)]) -> Option<VerifiedText> {
    // Reading is optional: committed passages remain usable if a working file
    // was removed or changed. A matching whole-file hash permits validating lines
    // outside indexed chunks (e.g. blank lines between declarations).
    fs::read(&file.path)
        .ok()
        .filter(|bytes| blake3::hash(bytes).to_hex().as_str() == file.hash)
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .or_else(|| reconstructed_file(file, passages))
        .map(VerifiedText::new)
}

fn matches_new_side(
    verified: Option<&VerifiedText>,
    hunk: &Hunk,
    passages: &[(Evidence, usize)],
) -> bool {
    hunk.expected.iter().all(|(line, expected)| {
        if let Some(source) = verified {
            return source.line(*line) == Some(expected.as_str());
        }
        passages.iter().any(|(e, _)| {
            // Persisted passages have no byte offsets, and extraction can omit
            // whitespace-only spans. Even matching line counts cannot prove
            // that a passage's first/last text is a complete physical line.
            // Require both boundaries inside the excerpt instead.
            let chunk: Vec<_> = e.text.lines().collect();
            e.start_line > 0
                && *line > e.start_line
                && *line <= e.end_line
                && chunk.len() == e.end_line - e.start_line + 1
                && (*line < e.end_line || e.text.ends_with('\n'))
                && chunk
                    .get(line - e.start_line)
                    .is_some_and(|actual| *actual == expected)
        })
    })
}

fn identifier_mention(text: &str, symbol: &str) -> bool {
    fn ident(c: char) -> bool {
        c.is_alphanumeric() || c == '_' || c == '$'
    }
    text.match_indices(symbol).any(|(i, _)| {
        text[..i].chars().next_back().is_none_or(|c| !ident(c))
            && text[i + symbol.len()..]
                .chars()
                .next()
                .is_none_or(|c| !ident(c))
    })
}

fn range(token: &str, prefix: char) -> Result<(usize, usize)> {
    let token = token
        .strip_prefix(prefix)
        .context("invalid unified hunk range")?;
    let (start, count) = token.split_once(',').unwrap_or((token, "1"));
    Ok((
        start.parse().context("invalid unified hunk start")?,
        count.parse().context("invalid unified hunk count")?,
    ))
}

/// Decode Git's C-quoted paths, including octal UTF-8 byte escapes. Unquoted
/// header paths retain spaces; a tab starts an optional timestamp.
fn header_path(header: &str) -> Result<String> {
    let path = if header.starts_with('"') {
        let mut output = Vec::new();
        let mut chars = header.as_bytes().iter().copied().skip(1).peekable();
        let mut closed = false;
        while let Some(c) = chars.next() {
            if c == b'"' {
                closed = true;
                break;
            }
            if c != b'\\' {
                output.push(c);
                continue;
            }
            let c = chars.next().context("unterminated quoted diff path")?;
            output.push(match c {
                b't' => b'\t',
                b'n' => b'\n',
                b'r' => b'\r',
                b'b' => 8,
                b'f' => 12,
                b'v' => 11,
                b'a' => 7,
                b'\\' => b'\\',
                b'"' => b'"',
                b'0'..=b'7' => {
                    let mut n = (c - b'0') as u16;
                    for _ in 0..2 {
                        if let Some(d @ b'0'..=b'7') = chars.peek().copied() {
                            chars.next();
                            n = n * 8 + (d - b'0') as u16;
                        } else {
                            break;
                        }
                    }
                    ensure!(n <= 255, "invalid octal diff path escape");
                    n as u8
                }
                _ => bail!("unsupported diff path escape"),
            });
        }
        ensure!(closed, "unterminated quoted diff path");
        String::from_utf8(output).context("diff path is not UTF-8")?
    } else {
        header.split('\t').next().unwrap_or("").to_owned()
    };
    Ok(path)
}

/// Git can label either side by its role (commit, index, working tree, etc.).
/// Check the pair so an ordinary top-level directory survives --no-prefix.
fn display_path<'a>(old: &str, new: &'a str, repeated_header: bool) -> &'a str {
    if repeated_header {
        return new;
    }
    let Some((new_side, relative)) = new.split_once('/') else {
        return new;
    };
    let old_side = old.split_once('/').map(|(side, _)| side);
    let mnemonic = |side: &str| matches!(side, "c" | "i" | "w" | "o" | "1" | "2");
    let recognized = match old_side {
        Some("a") if new_side == "b" => true,
        Some(side) if side != new_side && mnemonic(side) && mnemonic(new_side) => true,
        _ if old == "/dev/null" => matches!(new_side, "a" | "b") || mnemonic(new_side),
        _ => false,
    };
    if recognized { relative } else { new }
}

fn parse(patch: &str) -> Result<Vec<Hunk>> {
    let lines: Vec<_> = patch.split_terminator('\n').collect();
    let mut hunks = Vec::new();
    let mut path: Option<String> = None;
    let mut old_path: Option<String> = None;
    let mut old_header = "";
    let mut git_header = "";
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some(header) = line.strip_prefix("diff --git ") {
            git_header = header;
            path = None;
            old_path = None;
        } else if let Some(p) = line.strip_prefix("--- ") {
            old_header = p.split('\t').next().unwrap_or("");
            old_path = Some(header_path(p)?);
        } else if let Some(p) = line.strip_prefix("+++ ") {
            let new = header_path(p)?;
            let old = old_path.as_deref().unwrap_or("");
            let raw = if new == "/dev/null" {
                old_header
            } else {
                p.split('\t').next().unwrap_or("")
            };
            let repeated = git_header
                .strip_prefix(raw)
                .and_then(|rest| rest.strip_prefix(' '))
                == Some(raw);
            if new == "/dev/null" {
                old_path = Some(display_path(&new, old, repeated).to_owned());
                path = Some(new);
            } else {
                path = Some(display_path(old, &new, repeated).to_owned());
            }
        } else if line.starts_with("@@ ") {
            let fields: Vec<_> = line.split_whitespace().collect();
            ensure!(
                fields.len() >= 4 && fields[3] == "@@",
                "invalid unified hunk header"
            );
            let (_, old_count) = range(fields[1], '-')?;
            let (start, count) = range(fields[2], '+')?;
            ensure!(
                count == 0 || start > 0,
                "nonempty hunk must start at a positive new-side line"
            );
            let file_path = path
                .as_ref()
                .context("unified hunk has no new-side file header")?;
            let deleted = file_path == "/dev/null";
            let mut hunk = Hunk {
                path: if deleted {
                    old_path.clone().unwrap_or_else(|| file_path.clone())
                } else {
                    file_path.clone()
                },
                deleted,
                start,
                count,
                expected: Vec::new(),
                changed: Vec::new(),
            };
            let (mut old, mut new) = (0usize, 0usize);
            i += 1;
            while old < old_count || new < count {
                let content = lines.get(i).context("truncated unified hunk")?;
                if content.starts_with("\\ No newline at end of file") {
                    i += 1;
                    continue;
                }
                let (&prefix, _) = content
                    .as_bytes()
                    .split_first()
                    .context("hunk line requires a prefix")?;
                match prefix {
                    b' ' | b'+' => {
                        let number = start.checked_add(new).context("hunk line overflow")?;
                        hunk.expected.push((
                            number,
                            content[1..]
                                .strip_suffix('\r')
                                .unwrap_or(&content[1..])
                                .to_owned(),
                        ));
                        if prefix == b'+' {
                            hunk.changed.push(number);
                        } else {
                            old += 1;
                        }
                        new += 1;
                    }
                    b'-' => {
                        old += 1;
                    }
                    _ => bail!("invalid unified hunk line"),
                }
                ensure!(
                    old <= old_count && new <= count,
                    "unified hunk count mismatch"
                );
                i += 1;
            }
            hunks.push(hunk);
            continue;
        } else if line.starts_with("@@@") {
            bail!("combined diffs are unsupported; supply a unified git diff");
        }
        i += 1;
    }
    ensure!(
        !hunks.is_empty() || patch.trim().is_empty(),
        "no unified hunks found (binary or rename-only diffs have no new-side changed lines)"
    );
    Ok(hunks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored_passage(start: usize, end: usize, text: &str) -> (Evidence, usize) {
        (
            Evidence {
                handle: String::new(),
                root: String::new(),
                path: String::new(),
                symbol: String::new(),
                kind: "code".into(),
                start_line: start,
                end_line: end,
                text: text.into(),
            },
            start,
        )
    }

    fn valid_new_side(file: &File, hunk: &Hunk, passages: &[(Evidence, usize)]) -> bool {
        matches_new_side(verified_text(file, passages).as_ref(), hunk, passages)
    }

    fn single_line_hunk(line: usize, text: &str) -> Hunk {
        Hunk {
            path: "worker.rs".into(),
            deleted: false,
            start: line,
            count: 1,
            expected: vec![(line, text.into())],
            changed: vec![line],
        }
    }

    #[test]
    fn stale_file_rejects_mid_line_fragments_but_accepts_complete_interior_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("worker.rs");
        // Omitted trailing spaces prevent whole-file reconstruction, so this
        // exercises the conservative passage-only fallback.
        let indexed = "prefix suffix\ncomplete\nlast  \n";
        let file = File {
            root: dir.path().to_string_lossy().into_owned(),
            path: path.to_string_lossy().into_owned(),
            hash: blake3::hash(indexed.as_bytes()).to_hex().to_string(),
        };
        fs::write(&path, "stale working file\n").unwrap();
        let passages = vec![
            stored_passage(1, 1, "prefix "),
            stored_passage(1, 3, "suffix\ncomplete\nlast"),
        ];
        for (line, text) in [(1, "prefix "), (1, "suffix"), (3, "last")] {
            assert!(!valid_new_side(
                &file,
                &single_line_hunk(line, text),
                &passages
            ));
        }
        assert!(valid_new_side(
            &file,
            &single_line_hunk(2, "complete"),
            &passages
        ));
        fs::remove_file(&path).unwrap();
        assert!(valid_new_side(
            &file,
            &single_line_hunk(2, "complete"),
            &passages
        ));
    }

    #[test]
    fn reconstructed_hash_preserves_complete_lines_and_rejects_split_fragments() {
        let dir = tempfile::tempdir().unwrap();
        let indexed = "prefix suffix\ncomplete\nlast\n";
        let file = File {
            root: dir.path().to_string_lossy().into_owned(),
            path: dir.path().join("worker.rs").to_string_lossy().into_owned(),
            hash: blake3::hash(indexed.as_bytes()).to_hex().to_string(),
        };
        let passages = vec![
            stored_passage(1, 1, "prefix "),
            stored_passage(1, 3, "suffix\ncomplete\nlast"),
        ];
        assert_eq!(
            reconstructed_file(&file, &passages).as_deref(),
            Some(indexed)
        );
        for (line, text) in [(1, "prefix suffix"), (2, "complete"), (3, "last")] {
            assert!(valid_new_side(
                &file,
                &single_line_hunk(line, text),
                &passages
            ));
        }
        for text in ["prefix ", "suffix"] {
            assert!(!valid_new_side(
                &file,
                &single_line_hunk(1, text),
                &passages
            ));
        }
        // A skipped blank line can be restored without guessing whitespace.
        let passages = vec![stored_passage(3, 3, "last")];
        let blank_file = File {
            hash: blake3::hash(b"\n\nlast\n").to_hex().to_string(),
            ..file
        };
        assert_eq!(
            reconstructed_file(&blank_file, &passages).as_deref(),
            Some("\n\nlast\n")
        );
    }

    #[test]
    fn fallback_accepts_newline_terminated_last_line_but_not_unknown_first_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let file = File {
            root: dir.path().to_string_lossy().into_owned(),
            path: dir.path().join("missing.rs").to_string_lossy().into_owned(),
            hash: String::new(),
        };
        let passages = vec![stored_passage(4, 5, "possibly partial\r\ncomplete\r\n")];
        assert!(valid_new_side(
            &file,
            &single_line_hunk(5, "complete"),
            &passages
        ));
        assert!(!valid_new_side(
            &file,
            &single_line_hunk(4, "possibly partial"),
            &passages
        ));
    }

    #[test]
    fn matching_whole_file_hash_preserves_boundary_line_validation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("worker.rs");
        let indexed = "first\nlast";
        fs::write(&path, indexed).unwrap();
        let file = File {
            root: dir.path().to_string_lossy().into_owned(),
            path: path.to_string_lossy().into_owned(),
            hash: blake3::hash(indexed.as_bytes()).to_hex().to_string(),
        };
        for (line, text) in [(1, "first"), (2, "last")] {
            assert!(valid_new_side(&file, &single_line_hunk(line, text), &[]));
        }
        assert!(!valid_new_side(&file, &single_line_hunk(1, "fir"), &[]));
    }

    #[test]
    fn parses_spaces_quoted_renames_and_zero_counts() {
        let hunks = parse("diff --git a/old name.rs b/new name.rs\n--- a/old name.rs\n+++ b/new name.rs\n@@ -1 +1 @@\n-old\n+new\n--- a/gone.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\n").unwrap();
        assert_eq!(hunks[0].path, "new name.rs");
        assert_eq!(hunks[0].expected, [(1, "new".into())]);
        assert_eq!(hunks[1].path, "gone.rs");
        assert!(hunks[1].deleted);
        assert_eq!(
            header_path("\"b/na\\303\\257ve name.rs\"").unwrap(),
            "b/naïve name.rs"
        );
        let quoted = parse(
            r#"--- "a/ancien nom.rs"
+++ "b/na\303\257ve name.rs"
@@ -1 +1 @@
-old
+new
"#,
        )
        .unwrap();
        assert_eq!(quoted[0].path, "naïve name.rs");
    }
    #[test]
    fn rejects_malformed_and_combined_hunks() {
        assert!(parse("--- a/x\n+++ b/x\n@@ -1 +1 @@\n+new\n").is_err());
        assert!(parse("@@@ -1 -1 +1 @@@\n").is_err());
        assert!(!identifier_mention("some_work work_more", "work"));
        assert!(identifier_mention("work();", "work"));
    }
}
