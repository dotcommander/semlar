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
    ops::Range,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

#[derive(Debug, Serialize)]
pub struct ReviewResult {
    pub context: String,
    pub sources: Vec<ReviewSource>,
    pub status: &'static str,
    pub hunks: Vec<HunkCoverage>,
    pub patch_sources: Vec<PatchEvidence>,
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
pub struct HunkCoverage {
    pub hunk: usize,
    pub path: String,
    pub new_start: usize,
    pub new_count: usize,
    pub status: &'static str,
    pub index_handles: Vec<String>,
    pub patch_handle: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PatchEvidence {
    pub handle: String,
    pub hunk: usize,
    pub path: String,
    pub text: String,
}

impl PatchEvidence {
    pub(super) fn new(patch: &str, digest: &blake3::Hash, ordinal: usize, hunk: &Hunk) -> Self {
        Self {
            handle: format!("patch1-{digest}-{ordinal}"),
            hunk: ordinal,
            path: hunk.path.clone(),
            text: patch[hunk.bytes.clone()].to_owned(),
        }
    }
}

/// Recover an exact unified hunk from the original patch, independent of the index.
pub fn resolve_patch(patch: &str, handle: &str) -> Result<PatchEvidence> {
    let digest = blake3::hash(patch.as_bytes());
    let ordinal: usize = handle
        .strip_prefix(&format!("patch1-{digest}-"))
        .context("citation does not match the supplied patch")?
        .parse()
        .context("invalid patch hunk number")?;
    let hunks = parse(patch)?;
    let hunk = ordinal
        .checked_sub(1)
        .and_then(|i| hunks.get(i))
        .context("patch hunk does not exist")?;
    let source = PatchEvidence::new(patch, &digest, ordinal, hunk);
    ensure!(source.handle == handle, "invalid patch citation");
    Ok(source)
}

#[derive(Debug, Serialize)]
pub struct UnmatchedHunk {
    pub hunk: usize,
    pub path: String,
    pub new_start: usize,
    pub new_count: usize,
    pub reason: String,
}

#[derive(Debug)]
pub(super) struct Hunk {
    pub(super) bytes: std::ops::Range<usize>,
    pub(super) path: String,
    deleted: bool,
    start: usize,
    count: usize,
    expected: Vec<(usize, String)>,
    new_side_eof: Option<usize>,
    changed: Vec<ChangedLine>,
}

#[derive(Debug)]
struct ChangedLine {
    number: usize,
    columns: Range<usize>,
    whole_line_addition: bool,
}

struct IndexedPassage {
    evidence: Evidence,
    declaration: usize,
    bytes: Option<Range<usize>>,
}

#[derive(laravel::db::FromRow)]
struct File {
    root: String,
    path: String,
    hash: String,
}

struct FileReview {
    index: usize,
    passages: Vec<IndexedPassage>,
    verified: Option<VerifiedText>,
    outline: Option<FileOutline>,
}

struct FileOutline {
    declarations: Vec<(String, usize, i64)>,
    tests: BTreeMap<String, Vec<i64>>,
}

impl FileOutline {
    async fn load(tx: &mut AnyTransaction<'_>, model: &str, file: &File) -> laravel::Result<Self> {
        let root = file.root.as_str();
        let path = file.path.as_str();
        let mut declarations = Vec::new();
        let mut tests = BTreeMap::<_, Vec<_>>::new();
        for row in evidence::rows(
            tx,
            model,
            &include_str!("../evidence/declaration_rows.sql")
                .replace("{columns}", "symbol,declaration_line,id"),
            &[root.into(), path.into()],
        )
        .await?
        {
            declarations.push((row.try_get(0)?, evidence::number(&row, 1)?, row.try_get(2)?));
        }
        for row in evidence::rows(
            tx,
            model,
            &include_str!("../evidence/test_rows.sql").replace("{columns}", "target,id"),
            &[root.into(), path.into(), model.into()],
        )
        .await?
        {
            tests
                .entry(row.try_get(0)?)
                .or_default()
                .push(row.try_get(1)?);
        }
        Ok(Self {
            declarations,
            tests,
        })
    }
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

    fn raw_line(&self, number: usize) -> Option<&str> {
        let start = *self.starts.get(number.checked_sub(1)?)?;
        let end = self.starts.get(number).copied().unwrap_or(self.text.len());
        (start < end).then(|| &self.text[start..end])
    }
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Priority {
    Changed,
    Declaration,
    Caller,
    Test,
    Mention,
}

struct Candidate {
    priority: Priority,
    id: i64,
    reasons: BTreeSet<Arc<str>>,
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
    let count = |text: &str| model.tokens(text);
    let hunks = parse(patch)?;
    let mut selected = render_patch(patch, &hunks, None, budget, &count)?;
    let indexed = enrich(
        &hunks,
        &mut selected,
        root,
        budget,
        model.name(),
        "token",
        &count,
    )
    .await?;
    let status = if indexed.hunks.iter().all(|h| h.status == "complete") {
        "complete"
    } else if indexed.hunks.iter().all(|h| h.status == "unmatched") {
        "unmatched"
    } else {
        "partial"
    };
    Ok(ReviewResult {
        context: selected.context,
        sources: indexed.sources,
        status,
        hunks: indexed.hunks,
        patch_sources: selected.sources,
        unmatched_hunks: indexed.unmatched_hunks,
        used_tokens: indexed.used_tokens,
        budget,
        omitted_sources: indexed.omitted_sources,
    })
}

pub(super) struct IndexedReview {
    pub(super) sources: Vec<ReviewSource>,
    pub(super) hunks: Vec<HunkCoverage>,
    unmatched_hunks: Vec<UnmatchedHunk>,
    used_tokens: usize,
    omitted_sources: usize,
}

pub(super) async fn enrich(
    hunks: &[Hunk],
    rendered_patch: &mut RenderedPatch,
    root: Option<&Path>,
    budget: usize,
    model_name: &str,
    budget_unit: &str,
    count: &(dyn Fn(&str) -> Result<usize> + Sync),
) -> laravel::Result<IndexedReview> {
    let table = store::passage_table(model_name)?;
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
    let mut tx = evidence::snapshot().await?;
    let (registered, files) = if let Some(root) = requested {
        let root = root.to_string_lossy().into_owned();
        crate::require!(
            crate::registered_root::contains(&mut tx, model_name, &root).await?,
            "review root is not registered in this index: {}",
            root
        );
        let files = tx
            .query(include_str!("scoped_files.sql"))
            .bind(model_name)
            .bind(&root)
            .select_as::<File>()
            .await?;
        (vec![root], files)
    } else {
        let roots = tx
            .query("SELECT path FROM roots WHERE model=$1 ORDER BY path")
            .bind(model_name)
            .select()
            .await?
            .into_iter()
            .map(|r| r.try_get::<String>("path"))
            .collect::<Result<Vec<_>, _>>()?;
        let files = tx
            .query("SELECT root,path,hash FROM files WHERE model=$1 ORDER BY root,path")
            .bind(model_name)
            .select_as::<File>()
            .await?;
        (roots, files)
    };
    // One filesystem probe chain per root, and indexed-path lookups rather than
    // a scan over every file for every hunk. Worktrees' .git files also qualify.
    let bases: Vec<_> = registered
        .into_iter()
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
    let mut selected = BTreeMap::<i64, usize>::new();
    let mut targets = BTreeSet::<(String, String, String, usize)>::new();
    let mut current_file: Option<FileReview> = None;
    let mut direct_handles = vec![BTreeSet::new(); hunks.len()];
    for (i, (hunk, matching)) in hunks.iter().zip(&matches).enumerate() {
        let reject = |reason: &str| UnmatchedHunk {
            hunk: i + 1,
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
            unmatched.push(reject("index/diff mismatch: new-side added or context lines differ from verified indexed content"));
            continue;
        }
        if let Some(limitation) =
            crate::passages::declaration_limitation(Path::new(&files[index].path))
        {
            unmatched.push(reject(&format!(
                "no indexed enclosing declaration. {limitation}"
            )));
            continue;
        }
        let mut gaps = BTreeSet::new();
        let mut changed_declarations = BTreeSet::new();
        for change in &hunk.changed {
            let line = change.number;
            match enclosing_passage(review, hunk, change) {
                Ok(passage) => {
                    let e = &passage.evidence;
                    let declaration = passage.declaration;
                    direct_handles[i].insert(e.handle.clone());
                    targets.insert((
                        e.root.clone(),
                        e.path.clone(),
                        e.symbol.clone(),
                        declaration,
                    ));
                    changed_declarations.insert((e.symbol.clone(), declaration));
                    add(
                        &mut candidates,
                        &mut selected,
                        evidence::parse_handle(&e.handle)?,
                        Priority::Changed,
                        format!(
                            "changed new-side line {line}; indexed enclosing declaration {}",
                            e.symbol
                        ),
                    );
                }
                Err(reason) => {
                    gaps.insert(reason);
                }
            }
        }
        if !gaps.is_empty() {
            unmatched.push(reject(&gaps.into_iter().collect::<Vec<_>>().join(". ")));
        }
        if !changed_declarations.is_empty() {
            let outline = match &mut review.outline {
                Some(outline) => outline,
                slot => slot.insert(FileOutline::load(&mut tx, model_name, &files[index]).await?),
            };
            // Preserve the outline's declaration-line order for tied priorities.
            for (symbol, line, id) in &outline.declarations {
                if !changed_declarations.contains(&(symbol.clone(), *line)) {
                    continue;
                }
                add(
                    &mut candidates,
                    &mut selected,
                    *id,
                    Priority::Declaration,
                    format!("declaration of changed symbol {symbol}"),
                );
                for test in outline.tests.get(symbol).into_iter().flatten() {
                    add(
                        &mut candidates,
                        &mut selected,
                        *test,
                        Priority::Test,
                        format!(
                            "direct call-name evidence in test for {symbol} (syntactic; not resolved call graph)"
                        ),
                    );
                }
            }
        }
    }
    drop(current_file);
    let mut sources = Vec::new();
    for (root, path, symbol, declaration) in &targets {
        if symbol.is_empty() {
            continue;
        }
        let mut matches = evidence::RowBatches::open(
            &mut tx,
            model_name,
            include_str!("related.sql"),
            &[
                root.as_str().into(),
                symbol.as_str().into(),
                model_name.into(),
                path.as_str().into(),
                (*declaration as i64).into(),
            ],
        )
        .await?;
        let caller_reason: Arc<str> =
            format!("direct call-name evidence for {symbol} (syntactic; not resolved call graph)")
                .into();
        let mention_reason: Arc<str> =
            format!("symbol mention of {symbol} (lexical; not resolved reference)").into();
        let mut accepted = None;
        loop {
            let rows = matches.next(&mut tx).await?;
            if rows.is_empty() {
                break;
            }
            for row in rows {
                let id: i64 = row.try_get("id")?;
                if accepted == Some(id)
                    || !identifier_boundary(&row.try_get::<String>("before_char")?)
                    || !identifier_boundary(&row.try_get::<String>("after_char")?)
                {
                    continue;
                }
                accepted = Some(id);
                if row.try_get::<bool>("calls_target")? {
                    add(
                        &mut candidates,
                        &mut selected,
                        id,
                        Priority::Caller,
                        caller_reason.clone(),
                    );
                }
                add(
                    &mut candidates,
                    &mut selected,
                    id,
                    Priority::Mention,
                    mention_reason.clone(),
                );
            }
        }
        matches.close(&mut tx).await?;
    }
    let total = candidates.len();
    candidates.sort_by_key(|c| c.priority);
    let mut used_tokens = count(&rendered_patch.context)?;
    for batch in candidates.chunks(evidence::ROW_BATCH_SIZE) {
        if used_tokens >= budget {
            break;
        }
        let ids: Vec<i64> = batch.iter().map(|c| c.id).collect();
        let rows = tx.query(AssertSqlSafe(format!(
            "SELECT p.id,p.root,p.path,p.symbol,p.kind,p.start_line,p.end_line,p.text,p.declaration_line
             FROM jsonb_array_elements_text($1::jsonb) WITH ORDINALITY k(id,position)
             JOIN {table} p ON p.id=k.id::bigint ORDER BY k.position"
        ))).bind(serde_json::json!(ids)).select().await?;
        crate::require!(
            rows.len() == batch.len(),
            "missing review evidence within snapshot"
        );
        for (candidate, row) in batch.iter().zip(rows) {
            if let Some(tokens) = render_index(
                candidate,
                passage_row(&row)?.0,
                &mut rendered_patch.context,
                &mut sources,
                count,
                budget,
            )? {
                used_tokens = tokens;
                if used_tokens == budget {
                    break;
                }
            }
        }
    }
    tx.commit().await?;
    let mut coverage = Vec::new();
    let rendered: BTreeSet<_> = sources.iter().map(|s| &s.handle).collect();
    let patch_handles = rendered_patch.handles_by_hunk(hunks.len());
    let mut gaps = unmatched.iter().peekable();
    for (i, (hunk, handles)) in hunks.iter().zip(&direct_handles).enumerate() {
        let mut reason = gaps
            .next_if(|gap| gap.hunk == i + 1)
            .map(|gap| gap.reason.clone());
        let index_handles: Vec<_> = handles
            .iter()
            .filter(|handle| rendered.contains(*handle))
            .cloned()
            .collect();
        if index_handles.len() < handles.len() {
            append_reason(
                &mut reason,
                &format!("{budget_unit} budget omitted indexed declaration evidence"),
            );
        }
        let patch_handle = patch_handles[i].map(str::to_owned);
        if patch_handle.is_none() {
            append_reason(
                &mut reason,
                &format!("{budget_unit} budget omitted the patch excerpt"),
            );
        }
        let status = if reason.is_none() {
            "complete"
        } else if patch_handle.is_some() || !index_handles.is_empty() {
            "partial"
        } else {
            "unmatched"
        };
        coverage.push(HunkCoverage {
            hunk: i + 1,
            path: hunk.path.clone(),
            new_start: hunk.start,
            new_count: hunk.count,
            status,
            index_handles,
            patch_handle,
            reason,
        });
    }
    let omitted_sources = total - sources.len() + (hunks.len() - rendered_patch.sources.len());
    Ok(IndexedReview {
        sources,
        hunks: coverage,
        unmatched_hunks: unmatched,
        used_tokens,
        omitted_sources,
    })
}

pub(super) struct RenderedPatch {
    pub(super) context: String,
    pub(super) sources: Vec<PatchEvidence>,
}

impl RenderedPatch {
    pub(super) fn handles_by_hunk(&self, total: usize) -> Vec<Option<&str>> {
        let mut handles = vec![None; total];
        for source in &self.sources {
            handles[source.hunk - 1] = Some(source.handle.as_str());
        }
        handles
    }
}

pub(super) fn render_patch(
    patch: &str,
    hunks: &[Hunk],
    question: Option<&str>,
    budget: usize,
    count: &(dyn Fn(&str) -> Result<usize> + Sync),
) -> Result<RenderedPatch> {
    let digest = blake3::hash(patch.as_bytes());
    let mut context = String::new();
    let mut sources = Vec::new();
    let mut order: Vec<_> = (0..hunks.len()).collect();
    if let Some(question) = question {
        let words = store::identifier_words(question);
        let terms: BTreeSet<_> = words.split_whitespace().collect();
        ensure!(
            !terms.is_empty(),
            "--question requires at least one searchable term"
        );
        // The denominator is common to all hunks. Stable sorting preserves tied ordinals.
        order.sort_by_cached_key(|&i| {
            let hunk = &hunks[i];
            let path = store::identifier_words(&hunk.path);
            let body = store::identifier_words(&patch[hunk.bytes.clone()]);
            let matched: BTreeSet<_> = path
                .split_whitespace()
                .chain(body.split_whitespace())
                .filter(|word| terms.contains(word))
                .collect();
            std::cmp::Reverse(matched.len())
        });
    }
    for i in order {
        let source = PatchEvidence::new(patch, &digest, i + 1, &hunks[i]);
        let proposed = format!(
            "{context}### [{}] {} (supplied patch, hunk {})\n{}\n\n",
            source.handle, source.path, source.hunk, source.text
        );
        if count(&proposed)? <= budget {
            context = proposed;
            sources.push(source);
        }
    }
    Ok(RenderedPatch { context, sources })
}

fn append_reason(reason: &mut Option<String>, detail: &str) {
    match reason {
        Some(reason) => {
            reason.push_str(". ");
            reason.push_str(detail);
        }
        None => *reason = Some(detail.to_owned()),
    }
}

fn render_index(
    candidate: &Candidate,
    e: Evidence,
    context: &mut String,
    sources: &mut Vec<ReviewSource>,
    count: &(dyn Fn(&str) -> Result<usize> + Sync),
    budget: usize,
) -> Result<Option<usize>> {
    let reasons: Vec<_> = candidate
        .reasons
        .iter()
        .map(|reason| reason.to_string())
        .collect();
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
    let tokens = count(&proposed)?;
    if tokens > budget {
        return Ok(None);
    }
    *context = proposed;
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
    Ok(Some(tokens))
}

fn add(
    candidates: &mut Vec<Candidate>,
    selected: &mut BTreeMap<i64, usize>,
    id: i64,
    priority: Priority,
    reason: impl Into<Arc<str>>,
) {
    if let Some(&i) = selected.get(&id) {
        candidates[i].priority = candidates[i].priority.min(priority);
        candidates[i].reasons.insert(reason.into());
    } else {
        selected.insert(id, candidates.len());
        candidates.push(Candidate {
            priority,
            id,
            reasons: BTreeSet::from([reason.into()]),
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
) -> laravel::Result<Vec<IndexedPassage>> {
    let rows = tx.query(AssertSqlSafe(format!(
        "SELECT id,root,path,symbol,kind,start_line,end_line,text,declaration_line,start_byte,end_byte FROM {table} WHERE root=$1 AND path=$2 ORDER BY start_line,start_byte,end_line,id"
    )))
        .bind(&f.root).bind(&f.path).select().await?;
    rows.iter()
        .map(|row| {
            let (evidence, declaration) = passage_row(row)?;
            let start = row.try_get::<Option<i64>>("start_byte")?;
            let end = row.try_get::<Option<i64>>("end_byte")?;
            let bytes = start.zip(end).and_then(|(start, end)| {
                Some(usize::try_from(start).ok()?..usize::try_from(end).ok()?)
            });
            Ok(IndexedPassage {
                evidence,
                declaration,
                bytes,
            })
        })
        .collect()
}

fn reconstructed_file(file: &File, passages: &[IndexedPassage]) -> Option<String> {
    // Extraction keeps source order but may omit whitespace-only spans. Try
    // only the line breaks implied by the stored line numbers; the whole-file
    // hash, never the reconstruction heuristic, establishes byte identity.
    let mut text = String::new();
    let mut next_line = 1;
    for passage in passages {
        let e = &passage.evidence;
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

fn verified_text(file: &File, passages: &[IndexedPassage]) -> Option<VerifiedText> {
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

/// Locate the edit within the excerpt that will actually be rendered. A line
/// number alone cannot distinguish neighboring declarations or trailing text.
fn enclosing_passage<'a>(
    review: &'a FileReview,
    hunk: &Hunk,
    change: &ChangedLine,
) -> Result<&'a IndexedPassage, &'static str> {
    const MISSING: &str =
        "some added new-side lines have no verified indexed enclosing declaration";
    const AMBIGUOUS: &str = "ambiguous enclosing declaration: indexed byte ranges cannot distinguish the edit on a shared line";
    let line = change.number;
    let candidates = review.passages.iter().filter(|passage| {
        let e = &passage.evidence;
        passage.declaration > 0 && e.start_line <= line && line <= e.end_line
    });
    let shared = candidates.clone().nth(1).is_some();
    let mut found = None;
    for passage in candidates {
        let e = &passage.evidence;
        let contains = if let (Some(source), Some(bytes)) = (&review.verified, &passage.bytes) {
            if source.text.get(bytes.clone()) != Some(e.text.as_str()) {
                return Err(if shared { AMBIGUOUS } else { MISSING });
            }
            let start = source.starts[line - 1];
            let mut edit = start + change.columns.start..start + change.columns.end;
            if change.whole_line_addition
                && !shared
                && edit.start < bytes.start
                && bytes.start < edit.end
                && source.text[edit.start..bytes.start]
                    .bytes()
                    .all(|c| matches!(c, b' ' | b'\t'))
            {
                edit.start = bytes.start;
            }
            if edit.is_empty() {
                bytes.start < edit.start && edit.end < bytes.end
            } else {
                bytes.start <= edit.start && edit.end <= bytes.end
            }
        } else {
            if shared {
                return Err(AMBIGUOUS);
            }
            // Older rows have nullable offsets. A unique passage containing the
            // entire verified line still proves which declaration owns the edit.
            let expected = &hunk.expected[line - hunk.start].1;
            let excerpt = e.text.lines().nth(line - e.start_line);
            excerpt == Some(expected.as_str())
                || (change.whole_line_addition
                    && excerpt.is_some_and(|part| {
                        !part.is_empty()
                            && expected.strip_suffix(part).is_some_and(|prefix| {
                                prefix.bytes().all(|c| matches!(c, b' ' | b'\t'))
                            })
                    }))
        };
        if contains && found.replace(passage).is_some() {
            return Err(AMBIGUOUS);
        }
    }
    found.ok_or(if shared { AMBIGUOUS } else { MISSING })
}

fn matches_new_side(
    verified: Option<&VerifiedText>,
    hunk: &Hunk,
    passages: &[IndexedPassage],
) -> bool {
    hunk.expected.iter().all(|(line, expected)| {
        if let Some(source) = verified {
            return source.raw_line(*line).is_some_and(|raw| {
                raw.lines().next() == Some(expected.as_str())
                    && raw.ends_with('\n') != (hunk.new_side_eof == Some(*line))
            });
        }
        if hunk.new_side_eof == Some(*line) {
            // A stored excerpt may end before the physical file does.
            return false;
        }
        passages.iter().any(|passage| {
            let e = &passage.evidence;
            // Without a verified file, extraction can omit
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

fn identifier_boundary(neighbor: &str) -> bool {
    !neighbor
        .chars()
        .any(|c| c.is_alphanumeric() || c == '_' || c == '$')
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

/// Only a single removed/added pair gives an unambiguous line pairing. In
/// larger replacement runs, require evidence for the whole new line instead.
fn finish_edit_run(hunk: &mut Hunk, first_change: usize, removed: &[&str]) {
    let changes = &mut hunk.changed[first_change..];
    if removed.is_empty() {
        for change in changes {
            change.whole_line_addition = true;
        }
        return;
    }
    let ([old], [change]) = (removed, changes) else {
        return;
    };
    let new = &hunk.expected[change.number - hunk.start].1;
    if *old == new {
        return;
    }
    let prefix = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let suffix = old
        .bytes()
        .rev()
        .zip(new.bytes().rev())
        .take_while(|(a, b)| a == b)
        .count();
    // Repeated bytes may allow several equally short edit locations. Include
    // them all so a repeated fragment cannot move the edit across a boundary.
    let shorter = old.len().min(new.len());
    change.columns = prefix.min(shorter - suffix)..new.len() - suffix.min(shorter - prefix);
}

pub(super) fn parse(patch: &str) -> Result<Vec<Hunk>> {
    let lines: Vec<_> = patch.split_terminator('\n').collect();
    let line_offsets: Vec<_> = std::iter::once(0)
        .chain(patch.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let mut hunks = Vec::new();
    let mut path: Option<String> = None;
    let mut old_path: Option<String> = None;
    let mut old_header = "";
    let mut git_header = "";
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].strip_suffix('\r').unwrap_or(lines[i]);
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
            let byte_start = line_offsets[i];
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
                bytes: byte_start..byte_start,
                path: if deleted {
                    old_path.clone().unwrap_or_else(|| file_path.clone())
                } else {
                    file_path.clone()
                },
                deleted,
                start,
                count,
                expected: Vec::new(),
                new_side_eof: None,
                changed: Vec::new(),
            };
            let (mut old, mut new) = (0usize, 0usize);
            let mut removed = Vec::new();
            let mut first_change = 0;
            i += 1;
            while old < old_count || new < count {
                let content = lines.get(i).context("truncated unified hunk")?;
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
                            let added = &hunk.expected.last().unwrap().1;
                            hunk.changed.push(ChangedLine {
                                number,
                                columns: 0..added.len(),
                                whole_line_addition: false,
                            });
                        } else {
                            finish_edit_run(&mut hunk, first_change, &removed);
                            first_change = hunk.changed.len();
                            removed.clear();
                            old += 1;
                        }
                        new += 1;
                    }
                    b'-' => {
                        removed.push(content[1..].strip_suffix('\r').unwrap_or(&content[1..]));
                        old += 1;
                    }
                    _ => bail!("invalid unified hunk line"),
                }
                ensure!(
                    old <= old_count && new <= count,
                    "unified hunk count mismatch"
                );
                i += 1;
                if lines.get(i).is_some_and(|line| {
                    line.trim_end_matches('\r') == "\\ No newline at end of file"
                }) {
                    if prefix != b'+' {
                        ensure!(old == old_count, "old-side EOF before end of hunk");
                    }
                    if prefix != b'-' {
                        ensure!(new == count, "new-side EOF before end of hunk");
                        hunk.new_side_eof = Some(hunk.expected.last().unwrap().0);
                    }
                    i += 1;
                }
            }
            finish_edit_run(&mut hunk, first_change, &removed);
            hunk.bytes.end = line_offsets.get(i).copied().unwrap_or(patch.len());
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

    fn stored_passage(start: usize, end: usize, text: &str) -> IndexedPassage {
        IndexedPassage {
            evidence: Evidence {
                handle: String::new(),
                root: String::new(),
                path: String::new(),
                symbol: String::new(),
                kind: "code".into(),
                start_line: start,
                end_line: end,
                text: text.into(),
            },
            declaration: start,
            bytes: None,
        }
    }

    fn valid_new_side(file: &File, hunk: &Hunk, passages: &[IndexedPassage]) -> bool {
        matches_new_side(verified_text(file, passages).as_ref(), hunk, passages)
    }

    #[test]
    fn patch_citation_checks_full_digest_and_preserves_exact_hunk_bytes() {
        let body = "@@ -2 +2 @@\r\n-old\r\n+new\r\n\\ No newline at end of file";
        let patch = format!("--- a/f.py\r\n+++ b/f.py\r\n@@ -1 +1 @@\r\n-a\r\n+b\r\n{body}");
        let handle = format!("patch1-{}-2", blake3::hash(patch.as_bytes()));
        let evidence = resolve_patch(&patch, &handle).unwrap();
        assert_eq!(evidence.path, "f.py");
        assert_eq!(evidence.text, body);
        assert!(resolve_patch(&patch.replace("-a", "-z"), &handle).is_err());
    }

    fn single_line_hunk(line: usize, text: &str) -> Hunk {
        Hunk {
            bytes: 0..0,
            path: "worker.rs".into(),
            deleted: false,
            start: line,
            count: 1,
            expected: vec![(line, text.into())],
            new_side_eof: None,
            changed: vec![ChangedLine {
                number: line,
                columns: 0..text.len(),
                whole_line_addition: false,
            }],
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
            let mut hunk = single_line_hunk(line, text);
            if line == 2 {
                hunk.new_side_eof = Some(2);
            }
            assert!(valid_new_side(&file, &hunk, &[]));
        }
        assert!(!valid_new_side(&file, &single_line_hunk(1, "fir"), &[]));
    }

    #[test]
    fn eof_marker_on_context_requires_a_verified_file_end() {
        let patch =
            "--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n-old\n+new\n end\n\\ No newline at end of file\n";
        let hunks = parse(patch).unwrap();
        let hunk = &hunks[0];
        assert_eq!(hunk.new_side_eof, Some(2));
        for (text, expected) in [
            ("new\nend", true),
            ("new\nend\n", false),
            ("new\nend\nmore", false),
        ] {
            assert_eq!(
                matches_new_side(Some(&VerifiedText::new(text.into())), hunk, &[]),
                expected
            );
        }
        assert!(!matches_new_side(
            None,
            hunk,
            &[stored_passage(1, 2, "new\nend")]
        ));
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
    }
}
