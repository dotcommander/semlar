//! Local passage ranking and bounded, source-attributed context.
use crate::{SearchModel, rerank::Query, store};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use serde::Serialize;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::Path,
    time::Instant,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Ranking {
    /// Fuse lexical and semantic candidates, then score source structure.
    Hybrid,
    /// Reciprocal-rank fusion without structural rescoring.
    Fusion,
    Lexical,
    Semantic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum PassageKind {
    Code,
    Test,
    Note,
}

impl PassageKind {
    fn name(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Test => "test",
            Self::Note => "note",
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SearchOptions<'a> {
    pub kinds: &'a [PassageKind],
    pub file_pass: bool,
    pub candidate_audit: bool,
}

#[derive(Debug, Serialize)]
pub struct CandidateLocation {
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub before_file_pass: bool,
}

#[derive(Debug, Serialize)]
pub struct CandidateAudit {
    pub window: usize,
    pub hits: Vec<CandidateLocation>,
}

#[derive(Debug, Serialize)]
pub struct Hit {
    pub handle: String,
    pub root: String,
    pub path: String,
    pub symbol: String,
    pub kind: String,
    pub start_line: usize,
    pub end_line: usize,
    pub text: String,
    pub signature: String,
    /// One-based declaration line; zero for passages without a declaration.
    pub declaration_line: usize,
    /// Ranking score within the selected mode.
    pub score: f64,
    pub lexical_rank: Option<usize>,
    pub semantic_rank: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct SearchResult {
    pub hits: Vec<Hit>,
    pub elapsed_us: u128,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_audit: Option<CandidateAudit>,
}

#[derive(Debug, Serialize)]
pub struct ContextSource {
    pub handle: String,
    pub root: String,
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub kind: String,
    pub symbol: String,
}

#[derive(Debug, Serialize)]
pub struct ContextResult {
    pub budget: usize,
    pub used_tokens: usize,
    /// Exact text measured against the budget, including paths and headings.
    pub context: String,
    pub sources: Vec<ContextSource>,
}

pub struct SearchIndex {
    db: Connection,
    model: SearchModel,
}

impl SearchIndex {
    pub fn open(path: &Path, model: SearchModel) -> Result<Self> {
        let db = store::open_read(path)?;
        Ok(Self { db, model })
    }

    pub fn search(&self, query: &str, limit: usize, mode: Ranking) -> Result<SearchResult> {
        self.search_with_options(query, limit, mode, SearchOptions::default())
    }

    pub fn search_with_options(
        &self,
        query: &str,
        limit: usize,
        mode: Ranking,
        options: SearchOptions<'_>,
    ) -> Result<SearchResult> {
        ensure!(
            !(options.file_pass || options.candidate_audit) || mode == Ranking::Hybrid,
            "file ranking and candidate auditing require hybrid mode"
        );
        let kinds: Vec<_> = [PassageKind::Code, PassageKind::Test, PassageKind::Note]
            .into_iter()
            .filter(|k| options.kinds.contains(k))
            .map(PassageKind::name)
            .collect();
        let scope = if kinds.is_empty() || kinds.len() == 3 {
            None
        } else {
            Some(serde_json::to_string(&kinds)?)
        };
        let start = Instant::now();
        ensure!(!query.trim().is_empty(), "provide a non-empty query");
        ensure!(
            (1..=1000).contains(&limit),
            "limit must be between 1 and 1000"
        );
        let tx = self.db.unchecked_transaction()?;
        ensure!(
            store::metadata(&tx, "model_identity")?.as_deref() == Some(self.model.identity()),
            "index and query model differ; select its model or refresh every indexed root"
        );
        ensure!(
            store::metadata(&tx, "chunk_version")?.as_deref() == Some(store::CHUNK_VERSION),
            "refresh the index for the current passage format"
        );
        // Fuse rankings over a larger candidate pool than the displayed page.
        let window = if mode == Ranking::Hybrid {
            (limit * 4).max(20)
        } else {
            (limit * 6).max(96)
        };
        let mut ranks = HashMap::<i64, Ranks>::new();
        if mode != Ranking::Semantic {
            for (offset, id) in lexical(&tx, query, window, scope.as_deref())?
                .into_iter()
                .enumerate()
            {
                ranks.entry(id).or_default().lexical = Some(offset + 1);
            }
        }
        if mode != Ranking::Lexical {
            let vector = self.model.embed(query)?;
            for (offset, id) in semantic(&tx, &vector, window, scope.as_deref())?
                .into_iter()
                .enumerate()
            {
                ranks.entry(id).or_default().semantic = Some(offset + 1);
            }
        }
        let mut statement = tx.prepare_cached(
            "SELECT root,path,symbol,kind,start_line,end_line,text,signature,declaration_line FROM passages WHERE id=?1",
        )?;
        let mut load = |id: i64, rank: &Ranks| -> Result<Hit> {
            Ok(statement.query_row([id], |r| {
                Ok(Hit {
                    handle: String::new(),
                    root: r.get(0)?,
                    path: r.get(1)?,
                    symbol: r.get(2)?,
                    kind: r.get(3)?,
                    start_line: r.get(4)?,
                    end_line: r.get(5)?,
                    text: r.get(6)?,
                    signature: r.get(7)?,
                    declaration_line: r.get(8)?,
                    lexical_rank: rank.lexical,
                    semantic_rank: rank.semantic,
                    score: rank.score(),
                })
            })?)
        };
        let raw_query = query;
        let query = Query::new(raw_query);
        let mut definitions = Vec::new();
        if mode == Ranking::Hybrid {
            definitions = query.explicit_definitions(&tx, None)?;
            let scoped_defs;
            let eligible = if scope.is_some() {
                scoped_defs = query.explicit_definitions(&tx, scope.as_deref())?;
                &scoped_defs
            } else {
                &definitions
            };
            for (id, ..) in eligible {
                ranks.entry(*id).or_default();
            }
        }
        let mut ordered: Vec<_> = ranks.into_iter().collect();
        ordered.sort_by(|(ida, a), (idb, b)| {
            b.score()
                .total_cmp(&a.score())
                .then(
                    a.lexical
                        .unwrap_or(usize::MAX)
                        .cmp(&b.lexical.unwrap_or(usize::MAX)),
                )
                .then(ida.cmp(idb))
        });
        let mut candidates = Vec::new();
        let mut file_only = HashSet::new();
        if mode == Ranking::Hybrid {
            for (id, rank) in &ordered {
                let mut hit = load(*id, rank)?;
                hit.score = query.score(&hit, 0.0);
                candidates.push((*id, hit));
            }
            sort_candidates(&mut candidates);
            let seeds: Vec<_> = candidates.iter().map(|(_, h)| h).collect();
            let mut related = query.related(&tx, &seeds, &definitions, scope.as_deref())?;
            for (id, hit) in &mut candidates {
                hit.score += related.remove(id).unwrap_or(0.0);
            }
            for (id, boost) in related {
                let mut hit = load(id, &Ranks::default())?;
                hit.score = query.score(&hit, boost);
                candidates.push((id, hit));
            }
            if options.file_pass {
                let mut file_scores: HashMap<_, _> =
                    crate::file_rank::candidates(&tx, raw_query, &kinds)?
                        .into_iter()
                        .collect();
                for (id, hit) in &mut candidates {
                    if let Some(score) = file_scores.remove(id) {
                        hit.score = hit.score.max(score);
                    }
                }
                for (id, score) in file_scores {
                    let mut hit = load(id, &Ranks::default())?;
                    hit.score = query.score(&hit, 0.0).max(score);
                    file_only.insert(id);
                    candidates.push((id, hit));
                }
            }
            sort_candidates(&mut candidates);
        } else {
            for (id, rank) in ordered.into_iter().take(limit) {
                candidates.push((id, load(id, &rank)?));
            }
        }
        let candidate_audit = options.candidate_audit.then(|| CandidateAudit {
            window,
            hits: candidates
                .iter()
                .map(|(id, h)| CandidateLocation {
                    path: h.path.clone(),
                    start_line: h.start_line,
                    end_line: h.end_line,
                    before_file_pass: !file_only.contains(id),
                })
                .collect(),
        });
        let hits = candidates
            .into_iter()
            .take(limit)
            .map(|(id, mut hit)| {
                hit.handle =
                    crate::evidence::handle(id, &hit.path, hit.start_line, hit.end_line, &hit.text);
                hit
            })
            .collect();
        drop(statement);
        tx.commit()?;
        Ok(SearchResult {
            hits,
            elapsed_us: start.elapsed().as_micros(),
            candidate_audit,
        })
    }

    pub fn context(
        &self,
        query: &str,
        budget: usize,
        limit: usize,
        mode: Ranking,
    ) -> Result<ContextResult> {
        self.context_with_options(query, budget, limit, mode, SearchOptions::default())
    }

    pub fn context_with_options(
        &self,
        query: &str,
        budget: usize,
        limit: usize,
        mode: Ranking,
        options: SearchOptions<'_>,
    ) -> Result<ContextResult> {
        ensure!(
            (1..=1000).contains(&limit),
            "limit must be between 1 and 1000"
        );
        let candidates =
            self.search_with_options(query, (limit * 6).clamp(32, 1000), mode, options)?;
        let mut result = ContextResult {
            budget,
            used_tokens: 0,
            context: String::new(),
            sources: Vec::new(),
        };
        let mut seen = HashSet::new();
        for hit in candidates.hits {
            let key = hit.text.split_whitespace().collect::<Vec<_>>().join(" ");
            if seen.contains(&key) {
                continue;
            }
            let old_len = result.context.len();
            if old_len > 0 {
                result.context.push_str("\n\n");
            }
            result.context.push_str(&format!(
                "{}:{}-{} [{}] {}\n{}",
                hit.path, hit.start_line, hit.end_line, hit.kind, hit.symbol, hit.text
            ));
            let used = self.model.tokens(&result.context)?;
            if used > budget {
                result.context.truncate(old_len);
                continue;
            }
            seen.insert(key);
            result.used_tokens = used;
            result.sources.push(ContextSource {
                handle: hit.handle,
                root: hit.root,
                path: hit.path,
                start_line: hit.start_line,
                end_line: hit.end_line,
                kind: hit.kind,
                symbol: hit.symbol,
            });
            if result.sources.len() == limit {
                break;
            }
        }
        Ok(result)
    }
}

fn sort_candidates(hits: &mut [(i64, Hit)]) {
    hits.sort_by(|(ida, a), (idb, b)| {
        b.score
            .total_cmp(&a.score)
            .then(a.path.cmp(&b.path))
            .then(a.start_line.cmp(&b.start_line))
            .then(ida.cmp(idb))
    });
}

#[derive(Default)]
struct Ranks {
    lexical: Option<usize>,
    semantic: Option<usize>,
}
impl Ranks {
    fn score(&self) -> f64 {
        [self.lexical, self.semantic]
            .into_iter()
            .flatten()
            .map(|rank| 1.0 / (60.0 + rank as f64))
            .sum()
    }
}

fn lexical(db: &Connection, query: &str, window: usize, scope: Option<&str>) -> Result<Vec<i64>> {
    // Quote individual tokens. User text never becomes an FTS query operator.
    let split = store::identifier_words(query);
    let terms: BTreeSet<_> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .take(128)
        .chain(split.split_whitespace().take(128))
        .map(str::to_lowercase)
        .collect();
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let expression = terms
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(" OR ");
    let sql = if scope.is_some() {
        "SELECT passage_fts.rowid FROM passage_fts JOIN passages p ON p.id=passage_fts.rowid WHERE passage_fts MATCH ?1 AND p.kind IN (SELECT value FROM json_each(?3)) ORDER BY bm25(passage_fts,0.3,5.0,1.0,2.5,1.25),passage_fts.rowid LIMIT ?2"
    } else {
        "SELECT rowid FROM passage_fts WHERE passage_fts MATCH ?1 AND ?3 IS NULL ORDER BY bm25(passage_fts,0.3,5.0,1.0,2.5,1.25),rowid LIMIT ?2"
    };
    let mut stmt = db.prepare_cached(sql)?;
    Ok(stmt
        .query_map(params![expression, window, scope], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn semantic(
    db: &Connection,
    query: &[f32],
    window: usize,
    scope: Option<&str>,
) -> Result<Vec<i64>> {
    if !query.iter().any(|v| *v != 0.0) {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare_cached(if scope.is_some() {
        "SELECT id,vector FROM passages WHERE kind IN (SELECT value FROM json_each(?1))"
    } else {
        "SELECT id,vector FROM passages WHERE ?1 IS NULL"
    })?;
    let mut rows = stmt.query([scope])?;
    let mut ranked = Vec::new();
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let bytes = row
            .get_ref(1)?
            .as_blob()
            .context("stored vector must be a blob")?;
        ensure!(
            bytes.len() == query.len() * 4,
            "wrong vector dimension at passage {id}"
        );
        // Both encoders store unit-normalized vectors. Dot product is cosine.
        let score: f32 = query
            .iter()
            .zip(bytes.as_chunks::<4>().0)
            .map(|(a, b)| a * f32::from_le_bytes(*b))
            .sum();
        ensure!(score.is_finite(), "invalid vector at passage {id}");
        ranked.push((id, score));
    }
    let order = |a: &(i64, f32), b: &(i64, f32)| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0));
    if ranked.len() > window {
        ranked.select_nth_unstable_by(window, order);
        ranked.truncate(window);
    }
    ranked.sort_unstable_by(order);
    Ok(ranked.into_iter().map(|(id, _)| id).collect())
}
