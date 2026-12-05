//! PostgreSQL ranking behind Semlar's registered Laravel Search engine.
mod diagnostic;
mod named_command;

use laravel::db::{AnyQuery, Vector, sqlx::AssertSqlSafe};
use laravel::search::{Hits, Ranking, Search};
use laravel::{Result, db};
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap, HashSet},
    future::Future,
    path::Path,
};

/// Evidence recorded by the engine that produced the result order.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RankExplanation {
    pub lexical_rank: Option<usize>,
    pub semantic_rank: Option<usize>,
    /// Query-word overlap with the hydrated symbol and signature, independent of BM25 field weights.
    pub matched_identifiers: Vec<String>,
    pub relationship_boost: f64,
    pub score: Option<f64>,
    pub rerank_boost: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostic_boost: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_promotion: Option<named_command::Promotion>,
    pub rerank_from_rank: Option<usize>,
}

impl RankExplanation {
    pub fn match_identifiers(&mut self, query: &str, symbol: &str, signature: &str) {
        let terms = content_terms(query);
        let identifiers = content_terms(&format!("{symbol} {signature}"));
        self.matched_identifiers = terms.intersection(&identifiers).cloned().collect();
        self.matched_identifiers.sort();
    }
}

impl std::fmt::Display for RankExplanation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let rank =
            |value: Option<usize>| value.map_or_else(|| "unranked".into(), |r| r.to_string());
        write!(
            formatter,
            "lexical {}, semantic {}",
            rank(self.lexical_rank),
            rank(self.semantic_rank)
        )?;
        if !self.matched_identifiers.is_empty() {
            write!(
                formatter,
                ", matched symbol/signature words [{}]",
                self.matched_identifiers.join(", ")
            )?;
        }
        if let Some(score) = self.score {
            write!(formatter, ", engine score {score:.4}")?;
        }
        if self.relationship_boost > 0.0 {
            write!(
                formatter,
                ", caller/test boost {:.4}",
                self.relationship_boost
            )?;
        }
        if let Some(boost) = self.diagnostic_boost {
            write!(formatter, ", matching guard and error {boost:.4}")?;
        }
        if let Some(promotion) = &self.command_promotion {
            write!(
                formatter,
                ", command {} matched [{}]",
                promotion.command,
                promotion.symptoms.join(", ")
            )?;
            if let Some(caller) = &promotion.called_from {
                write!(
                    formatter,
                    ", indexed call from {caller} to {}",
                    promotion.symbol
                )?;
            }
        }
        if self.rerank_boost > 0.0 {
            write!(
                formatter,
                ", file support {:.4}, previous rank {}",
                self.rerank_boost,
                rank(self.rerank_from_rank)
            )?;
        }
        Ok(())
    }
}

struct Capture {
    directory_prefix: Option<String>,
    explain: bool,
    rerank: bool,
    records: RefCell<HashMap<i64, RankExplanation>>,
}

tokio::task_local! {
    static CAPTURE: Capture;
}

/// Scope diagnostics and ranking changes to one request, including concurrent HTTP requests.
pub async fn capture<T>(
    explain: bool,
    rerank: bool,
    directory_prefix: Option<String>,
    future: impl Future<Output = T>,
) -> (T, HashMap<i64, RankExplanation>) {
    CAPTURE
        .scope(
            Capture {
                directory_prefix,
                explain,
                rerank,
                records: RefCell::new(HashMap::new()),
            },
            async {
                let result = future.await;
                let records =
                    CAPTURE.with(|state| std::mem::take(&mut *state.records.borrow_mut()));
                (result, records)
            },
        )
        .await
}

fn record(id: i64, evidence: RankExplanation) {
    let _ = CAPTURE.try_with(|state| {
        if state.explain {
            state.records.borrow_mut().insert(id, evidence);
        }
    });
}

#[derive(laravel::db::FromRow)]
struct RankedRow {
    id: Option<i64>,
    total: i64,
}

/// Keep original identifiers alongside split words, with a bounded query window.
fn query_terms(query: &str) -> Vec<String> {
    let query: String = query.chars().take(32_768).collect();
    let original = query
        .split(|character: char| !character.is_alphanumeric() && character != '_')
        .filter(|term| !term.is_empty())
        .take(128)
        .map(str::to_lowercase);
    let split = crate::store::identifier_words(&query);
    original
        .chain(split.split_whitespace().take(128).map(str::to_owned))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Intent {
    General,
    Tests,
    Callers,
    Notes,
}

#[rustfmt::skip]
pub(crate) const STOP_WORDS: &[&str] = &[
    "a","an","and","are","as","at","be","by","can","do","does","did","find","for","from",
    "how","i","in","into","is","it","of","on","or","our","show","that","the","their",
    "them","there","these","this","to","we","what","when","where","which","while","with",
];

fn content_terms(text: &str) -> HashSet<String> {
    crate::store::identifier_words(text)
        .split_whitespace()
        .filter(|word| !STOP_WORDS.contains(word))
        .take(512)
        .map(|word| {
            if word.len() > 4 && !word.ends_with("ss") {
                word.strip_suffix('s').unwrap_or(word).to_owned()
            } else {
                word.to_owned()
            }
        })
        .collect()
}

#[derive(laravel::db::FromRow)]
struct HybridPassage {
    id: i64,
    root: String,
    path: String,
    symbol: String,
    kind: String,
    start_line: i64,
    end_line: i64,
    declaration_line: i64,
    signature: String,
    text: String,
    lexical_rank: Option<i64>,
    semantic_rank: Option<i64>,
    relation: f64,
    heading_match: bool,
    source_candidate: bool,
}

struct SourceQuery<'a> {
    raw: &'a str,
    terms: HashSet<String>,
    intent: Intent,
}

impl<'a> SourceQuery<'a> {
    fn new(raw: &'a str) -> Self {
        let terms = content_terms(raw);
        let lowercase = raw.to_lowercase();
        let callers = terms.contains("caller")
            || [
                "who calls",
                "what calls",
                "calls to ",
                "call sites",
                "callsites",
                "which functions call",
                " invokes ",
                " called from",
                " is called",
                " usages of ",
            ]
            .iter()
            .any(|phrase| lowercase.contains(phrase));
        let intent = if ["test", "spec"].iter().any(|term| terms.contains(*term)) {
            Intent::Tests
        } else if callers {
            Intent::Callers
        } else if [
            "documentation",
            "readme",
            "note",
            "plan",
            "roadmap",
            "usage",
            "example",
            "tutorial",
        ]
        .iter()
        .any(|term| terms.contains(*term))
            || ["how do i use ", "how to use ", "how can i use "]
                .iter()
                .any(|phrase| lowercase.contains(phrase))
        {
            Intent::Notes
        } else {
            Intent::General
        };
        Self {
            raw: raw.trim(),
            terms,
            intent,
        }
    }

    fn coverage(&self, field: &str) -> f64 {
        let terms = content_terms(field);
        self.terms.intersection(&terms).count() as f64 / self.terms.len().max(1) as f64
    }

    /// Preserve 0.1 source scoring inside the Laravel engine. A common scaling
    /// of both Laravel weights scales every contribution without changing order.
    fn score(&self, passage: &HybridPassage, text_weight: f64, semantic_weight: f64) -> f64 {
        if !passage.source_candidate {
            return passage
                .lexical_rank
                .map_or(0.0, |rank| text_weight / (60.0 + rank as f64))
                + passage
                    .semantic_rank
                    .map_or(0.0, |rank| semantic_weight / (60.0 + rank as f64));
        }
        let declares = (passage.start_line..=passage.end_line).contains(&passage.declaration_line);
        let exact = !passage.symbol.is_empty() && passage.symbol == self.raw && declares;
        let rank_decay = |rank: Option<i64>| {
            rank.filter(|rank| *rank <= 20)
                .map_or(0.0, |rank| 10.0 / (9.0 + rank as f64))
        };
        let path = Path::new(&passage.path)
            .strip_prefix(&passage.root)
            .unwrap_or(Path::new(&passage.path));
        let kind = match (self.intent, passage.kind.as_str()) {
            (Intent::Tests, "test") => 0.32,
            (Intent::Notes, "note") => 0.26,
            (Intent::General | Intent::Callers, "code") => 0.04,
            _ => 0.0,
        };
        let source_weight = (text_weight + semantic_weight) / 2.0;
        0.32 * text_weight * rank_decay(passage.lexical_rank)
            + 0.42 * semantic_weight * rank_decay(passage.semantic_rank)
            + source_weight
                * (0.24 * self.coverage(&passage.symbol)
                    + 0.12 * self.coverage(&passage.signature)
                    + 0.09 * self.coverage(&path.to_string_lossy())
                    + 0.15 * self.coverage(&passage.text)
                    + if declares { 0.025 } else { 0.0 }
                    + if passage.heading_match { 0.24 } else { 0.0 }
                    + kind
                    + passage.relation
                    + if exact { 2.0 } else { 0.0 })
    }

    fn explicit_symbols(&self) -> BTreeSet<&str> {
        let mut symbols = BTreeSet::new();
        let mut previous = "";
        for word in self
            .raw
            .split(|character: char| !character.is_alphanumeric() && character != '_')
            .filter(|word| !word.is_empty())
            .take(48)
        {
            let named = matches!(
                previous,
                "call" | "calls" | "invoke" | "invokes" | "for" | "of"
            ) || word.contains('_')
                || word.chars().any(char::is_uppercase)
                || self.raw.contains(&format!("`{word}`"))
                || self.raw.contains(&format!("{word}("));
            previous = word;
            if word == self.raw || (matches!(self.intent, Intent::Tests | Intent::Callers) && named)
            {
                symbols.insert(word);
            }
        }
        symbols
    }
}

fn merge_source_passage(candidates: &mut HashMap<i64, HybridPassage>, mut source: HybridPassage) {
    if let Some(existing) = candidates.get(&source.id) {
        source.lexical_rank = existing.lexical_rank;
        source.semantic_rank = existing.semantic_rank;
        source.heading_match = existing.heading_match;
    }
    candidates.insert(source.id, source);
}

fn sort_hybrid(passages: &mut [(f64, HybridPassage)]) {
    passages.sort_by(|(score_a, a), (score_b, b)| {
        b.source_candidate
            .cmp(&a.source_candidate)
            .then_with(|| score_b.total_cmp(score_a))
            .then(a.path.cmp(&b.path))
            .then(a.start_line.cmp(&b.start_line))
            .then(a.id.cmp(&b.id))
    });
}

fn query(sql: String) -> Result<AnyQuery<'static>> {
    Ok(db::default_connection()?.query(AssertSqlSafe(sql)))
}

/// Every candidate query starts from the same eligible passages. PostgreSQL
/// can inline this relation before applying each ranking leg's window.
#[derive(Clone, Copy)]
struct PassageScope<'a> {
    table: &'a str,
    root: Option<&'a str>,
    kinds: Option<&'a str>,
    directory_prefix: Option<&'a str>,
}

impl PassageScope<'_> {
    fn query(&self, body: impl std::fmt::Display) -> Result<AnyQuery<'static>> {
        let table = self.table;
        let sql = format!(
            "WITH eligible AS NOT MATERIALIZED (
                SELECT * FROM {table}
                WHERE ($1::text IS NULL OR root=$1)
                  AND ($2::jsonb IS NULL OR kind IN (SELECT jsonb_array_elements_text($2::jsonb)))
                  AND ($3::text IS NULL OR starts_with(path,$3))
            ) {body}"
        );
        Ok(query(sql)?
            .bind(self.root)
            .bind(self.kinds)
            .bind(self.directory_prefix))
    }
}

/// Use a count relation only for callers that ask for totals. Its left join
/// preserves the total when pagination advances beyond the final match.
fn page_sql(source: &str, order: &str, limit: &str, offset: &str, count: bool) -> String {
    if count {
        format!(
            "SELECT page.id,totals.total FROM (SELECT count(*) AS total FROM {source}) totals \
             LEFT JOIN (SELECT id,score FROM {source} ORDER BY {order} LIMIT {limit} OFFSET {offset}) page ON true \
             ORDER BY page.score DESC,page.id"
        )
    } else {
        format!(
            "SELECT id,0::bigint AS total FROM {source} ORDER BY {order} LIMIT {limit} OFFSET {offset}"
        )
    }
}

/// A narrow posting scan and scoped corpus statistics, shared by lexical and
/// hybrid modes. Check heading metadata only for passages matching every query term.
fn lexical_sql(table: &str) -> String {
    format!(
        r#"
        scope AS MATERIALIZED (
            SELECT p.id,l.length AS document_length
            FROM eligible p JOIN {table}_lengths l ON l.passage_id=p.id
        ), statistics AS MATERIALIZED (
            SELECT count(*)::double precision AS documents,
                greatest(coalesce(avg(document_length),1),1)::double precision AS average_length
            FROM scope
        ), term_frequencies AS MATERIALIZED (
            SELECT t.term,t.passage_id,t.tf,p.document_length,
                count(*) OVER (PARTITION BY t.term)::double precision AS document_frequency
            FROM jsonb_array_elements_text($4::jsonb) q(term)
                CROSS JOIN LATERAL (
                    SELECT passage_id,tf,term FROM {table}_terms
                    WHERE md5(term)=md5(q.term) AND term=q.term OFFSET 0
                ) t
                JOIN scope p ON p.id=t.passage_id
        ), bm25 AS (
            SELECT t.passage_id AS id,count(*) AS matches,
                sum(greatest(0.000001,ln((s.documents-t.document_frequency+0.5)/(t.document_frequency+0.5)))
                    * (t.tf*2.2)/(t.tf+1.2*(0.25+0.75*t.document_length/s.average_length))) AS score
            FROM term_frequencies t
                CROSS JOIN statistics s
            GROUP BY t.passage_id
        ), query_words AS (
            SELECT ARRAY(SELECT jsonb_array_elements_text($4::jsonb)) AS words
        ), lexical_scores AS (
            SELECT b.id,b.score + CASE WHEN h.matched THEN 1.0 ELSE 0.0 END AS score,
                coalesce(h.matched,false) AS heading_match
            FROM bm25 b CROSS JOIN query_words q
            LEFT JOIN LATERAL (
                SELECT q.words <@ (f.parents || f.title)
                    AND q.words && f.title AND NOT q.words <@ f.title AS matched
                FROM {table} p CROSS JOIN LATERAL (
                    SELECT string_to_array(split_part(p.identifiers,chr(10),2),' ') AS parents,
                        string_to_array(split_part(p.identifiers,chr(10),3),' ') AS title
                ) f
                WHERE cardinality(q.words)>1 AND b.matches=cardinality(q.words)
                    AND p.id=b.id AND p.kind='note' AND strpos(p.identifiers,chr(10))>0
            ) h ON true
        )
    "#
    )
}

async fn text_hits(
    scope: PassageScope<'_>,
    request: &Search,
    limit: i64,
    offset: i64,
) -> Result<Vec<RankedRow>> {
    if request.terms.trim().is_empty() {
        let sql = format!(
            ", matches AS (SELECT id,0::double precision AS score FROM eligible) {}",
            page_sql(
                "matches",
                "score DESC,id",
                "$4::bigint",
                "$5::bigint",
                request.count
            )
        );
        return scope.query(sql)?.bind(limit).bind(offset).select_as().await;
    }
    let sql = format!(
        ", {} {}",
        lexical_sql(scope.table),
        page_sql(
            "lexical_scores",
            "score DESC,id",
            "$5::bigint",
            "$6::bigint",
            request.count
        )
    );
    scope
        .query(sql)?
        .bind(serde_json::to_string(&query_terms(&request.terms))?)
        .bind(limit)
        .bind(offset)
        .select_as()
        .await
}

async fn semantic_hits(
    scope: PassageScope<'_>,
    request: &Search,
    vector: Vector,
    minimum: f64,
    limit: i64,
    offset: i64,
) -> Result<Vec<RankedRow>> {
    // Finite cosine distances sort before NaN and null distances. The similarity
    // threshold therefore selects a prefix of this nearest-neighbor page.
    let nearest = "SELECT id,embedding <=> $4::vector AS distance FROM eligible \
         ORDER BY embedding <=> $4::vector,id \
         LIMIT $6::bigint OFFSET $7::bigint";
    let sql = if request.count {
        format!(
            "SELECT page.id,totals.total FROM \
             (SELECT count(*) AS total FROM eligible \
                 WHERE (embedding <=> $4::vector)<=1.0-$5::double precision) totals \
             LEFT JOIN (SELECT id,distance FROM ({nearest}) nearest \
                 WHERE distance<=1.0-$5::double precision) page ON true \
             ORDER BY page.distance,page.id"
        )
    } else {
        format!(
            "SELECT id,0::bigint AS total FROM ({nearest}) nearest \
             WHERE distance<=1.0-$5::double precision ORDER BY distance,id"
        )
    };
    scope
        .query(sql)?
        .bind(vector)
        .bind(minimum)
        .bind(limit)
        .bind(offset)
        .select_as()
        .await
}

async fn hybrid_hits(
    scope: PassageScope<'_>,
    request: &Search,
    vector: Vector,
    minimum: f64,
    text_weight: f64,
    semantic_weight: f64,
    limit: i64,
    offset: i64,
) -> Result<Vec<RankedRow>> {
    // Source-score a fixed twenty candidates per leg, matching 0.1's top-five
    // window. Longer pages retain the lightweight fused tail without loading or
    // tokenizing its passage bodies. The source-scored prefix stays page-independent.
    let source_query = SourceQuery::new(&request.terms);
    let rerank = CAPTURE.try_with(|state| state.rerank).unwrap_or(false);
    let eligible_kinds: Option<Vec<String>> = scope.kinds.map(serde_json::from_str).transpose()?;
    let command = if !rerank
        && eligible_kinds
            .as_ref()
            .is_none_or(|kinds| kinds.iter().any(|k| k == "code"))
    {
        named_command::Command::parse(&source_query)
    } else {
        None
    };
    // A named-command comparison needs both leg ranks even on its first page.
    let window = if command.is_some() || request.count || offset.saturating_add(limit) > 20 {
        1000
    } else {
        20
    };
    let sql = format!(
        r#"
        , {lexical}, lexical_nearest AS (
            SELECT id,score,heading_match FROM lexical_scores ORDER BY score DESC,id LIMIT {window}
        ), lexical_window AS (
            SELECT id,heading_match,row_number() OVER (ORDER BY score DESC,id) AS position
            FROM lexical_nearest
        ), semantic_nearest AS (
            SELECT id,embedding <=> $5::vector AS distance FROM eligible
            ORDER BY embedding <=> $5::vector,id LIMIT {window}
        ), semantic_window AS (
            SELECT id,row_number() OVER (ORDER BY distance,id) AS position
            FROM semantic_nearest WHERE distance<=1.0-$6::double precision
        ), candidates AS (
            SELECT coalesce(l.id,s.id) AS id,l.position AS lexical_rank,s.position AS semantic_rank,
                coalesce(l.heading_match,false) AS heading_match
            FROM lexical_window l FULL OUTER JOIN semantic_window s ON s.id=l.id
        )
        SELECT p.id,p.root,p.path,p.symbol,p.kind,p.start_line,p.end_line,p.declaration_line,
            p.signature,CASE WHEN c.lexical_rank<=20 OR c.semantic_rank<=20 THEN p.text ELSE '' END AS text,
            c.lexical_rank,c.semantic_rank,c.heading_match,0::double precision AS relation,
            coalesce(c.lexical_rank<=20 OR c.semantic_rank<=20,false) AS source_candidate
        FROM candidates c JOIN eligible p ON p.id=c.id
    "#,
        lexical = lexical_sql(scope.table)
    );
    let candidates: Vec<HybridPassage> = scope
        .query(sql)?
        .bind(serde_json::to_string(&query_terms(&request.terms))?)
        .bind(vector)
        .bind(minimum)
        .select_as()
        .await?;
    // Caller/test seeds can be code declarations even when returned evidence is
    // filtered to tests. Only eligible definitions enter the ranked results.
    let explicit_scope = if scope.directory_prefix.is_none()
        && matches!(source_query.intent, Intent::Tests | Intent::Callers)
    {
        PassageScope {
            kinds: None,
            ..scope
        }
    } else {
        scope
    };
    let explicit = explicit_definitions(explicit_scope, &source_query).await?;
    let mut candidates: HashMap<i64, HybridPassage> = candidates
        .into_iter()
        .map(|passage| (passage.id, passage))
        .collect();
    let explicit_targets: Vec<_> = explicit
        .iter()
        .map(|passage| (passage.root.clone(), passage.symbol.clone(), 1.0))
        .collect();
    for passage in explicit {
        if eligible_kinds
            .as_ref()
            .is_none_or(|kinds| kinds.contains(&passage.kind))
        {
            merge_source_passage(&mut candidates, passage);
        }
    }
    let mut scored: Vec<_> = candidates
        .into_values()
        .map(|passage| {
            (
                source_query.score(&passage, text_weight, semantic_weight),
                passage,
            )
        })
        .collect();
    sort_hybrid(&mut scored);
    if matches!(source_query.intent, Intent::Tests | Intent::Callers) {
        let targets = if explicit_targets.is_empty() {
            let mut seen = HashSet::new();
            scored
                .iter()
                .map(|(_, passage)| passage)
                .filter(|passage| {
                    passage.source_candidate && passage.kind == "code" && !passage.symbol.is_empty()
                })
                .filter(|passage| seen.insert((&passage.root, &passage.symbol)))
                .take(3)
                .enumerate()
                .map(|(position, passage)| {
                    (
                        passage.root.clone(),
                        passage.symbol.clone(),
                        0.21 / (position + 1) as f64,
                    )
                })
                .collect()
        } else {
            explicit_targets
        };
        let related =
            related_passages(scope, &targets, source_query.intent == Intent::Tests).await?;
        let mut candidates: HashMap<i64, HybridPassage> = scored
            .into_iter()
            .map(|(_, passage)| (passage.id, passage))
            .collect();
        for related in related {
            merge_source_passage(&mut candidates, related);
        }
        scored = candidates
            .into_values()
            .map(|passage| {
                (
                    source_query.score(&passage, text_weight, semantic_weight),
                    passage,
                )
            })
            .collect();
        sort_hybrid(&mut scored);
    }
    let explaining = CAPTURE.try_with(|state| state.explain).unwrap_or(false);
    let original_ranks: HashMap<_, _> = if explaining {
        scored
            .iter()
            .enumerate()
            .map(|(rank, (_, passage))| (passage.id, rank + 1))
            .collect()
    } else {
        HashMap::new()
    };
    let mut boosts = HashMap::new();
    let mut diagnostic_boosts = HashMap::new();
    let mut command_promotions = HashMap::new();
    if let Some(command) = command {
        command_promotions = command
            .promote(scope, &mut scored, text_weight, semantic_weight)
            .await?;
    }
    if rerank && source_query.intent == Intent::General {
        if diagnostic::is_diagnostic(&source_query) {
            diagnostic_boosts = diagnostic::rerank(
                &source_query,
                &mut scored,
                (text_weight + semantic_weight) / 2.0,
            );
        }
        if diagnostic_boosts.is_empty() {
            boosts = rerank_passages(
                scope,
                &source_query,
                &mut scored,
                text_weight,
                semantic_weight,
            )
            .await?;
        }
    }
    if explaining {
        for (score, passage) in scored.iter().skip(offset as usize).take(limit as usize) {
            let identifiers = content_terms(&format!("{} {}", passage.symbol, passage.signature));
            let mut matched_identifiers: Vec<_> = source_query
                .terms
                .intersection(&identifiers)
                .cloned()
                .collect();
            matched_identifiers.sort();
            record(
                passage.id,
                RankExplanation {
                    lexical_rank: passage.lexical_rank.map(|rank| rank as usize),
                    semantic_rank: passage.semantic_rank.map(|rank| rank as usize),
                    matched_identifiers,
                    relationship_boost: passage.relation * (text_weight + semantic_weight) / 2.0,
                    score: Some(*score),
                    command_promotion: command_promotions.remove(&passage.id),
                    diagnostic_boost: diagnostic_boosts.get(&passage.id).copied(),
                    rerank_boost: boosts.get(&passage.id).copied().unwrap_or(0.0),
                    rerank_from_rank: original_ranks.get(&passage.id).copied(),
                },
            );
        }
    }
    let total = scored.len() as i64;
    let rows: Vec<_> = scored
        .into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .map(|(_, passage)| RankedRow {
            id: Some(passage.id),
            total,
        })
        .collect();
    if rows.is_empty() && request.count {
        return Ok(vec![RankedRow { id: None, total }]);
    }
    Ok(rows)
}

/// A file needs two independent places in the top five to warrant a local
/// comparison. Select passages within its existing slots to preserve file order.
async fn rerank_passages(
    scope: PassageScope<'_>,
    source: &SourceQuery<'_>,
    scored: &mut Vec<(f64, HybridPassage)>,
    text_weight: f64,
    semantic_weight: f64,
) -> Result<HashMap<i64, f64>> {
    let Some((seed_score, first)) = scored.first() else {
        return Ok(HashMap::new());
    };
    if !first.source_candidate
        || !scored
            .iter()
            .skip(1)
            .take(4)
            .any(|(_, p)| p.source_candidate && p.path == first.path)
    {
        return Ok(HashMap::new());
    }
    let path = first.path.clone();
    let seed_line = first.start_line;
    let file_score = *seed_score;
    // Usually Laravel's two ranking legs already include nearby passages.
    // Read the file again only if a top continuation has no opening passage,
    // or the candidate pool has no alternatives for this file's first five slots.
    let mut declaration_support = HashMap::new();
    let mut top_count = 0;
    for (score, p) in scored.iter().take(5).filter(|(_, p)| p.path == path) {
        top_count += 1;
        if p.declaration_line > 0 && p.declaration_line < p.start_line {
            declaration_support
                .entry(p.declaration_line)
                .or_insert(*score);
        }
    }
    let local: Vec<_> = scored
        .iter()
        .map(|(_, p)| p)
        .filter(|p| p.source_candidate && p.path == path)
        .collect();
    let missing_opening = declaration_support.keys().any(|line| {
        !local
            .iter()
            .any(|p| p.declaration_line == *line && (p.start_line..=p.end_line).contains(line))
    });
    let nearby: Vec<HybridPassage> = if local.len() <= top_count || missing_opening {
        scope
            .query(
                r#"
        SELECT id,root,path,symbol,kind,start_line,end_line,declaration_line,signature,text,
            NULL::bigint AS lexical_rank,NULL::bigint AS semantic_rank,
            0::double precision AS relation,false AS heading_match,true AS source_candidate
        FROM eligible p WHERE p.path=$4
        ORDER BY abs(p.start_line-$5),p.start_line,p.id LIMIT 16
    "#,
            )?
            .bind(&path)
            .bind(seed_line)
            .select_as()
            .await?
    } else {
        Vec::new()
    };
    let original_len = scored.len();
    let mut file_slots: std::collections::VecDeque<_> = scored
        .iter()
        .enumerate()
        .filter(|(_, (_, p))| p.path == path)
        .map(|(slot, _)| slot)
        .collect();
    let mut positions: HashMap<_, _> = scored
        .iter()
        .enumerate()
        .map(|(i, (_, p))| (p.id, i))
        .collect();
    for mut passage in nearby {
        if let Some(&i) = positions.get(&passage.id) {
            let (_, existing) = &scored[i];
            if !existing.source_candidate {
                passage.lexical_rank = existing.lexical_rank;
                passage.semantic_rank = existing.semantic_rank;
                passage.heading_match = existing.heading_match;
                scored[i] = (
                    source.score(&passage, text_weight, semantic_weight),
                    passage,
                );
            }
        } else {
            positions.insert(passage.id, scored.len());
            scored.push((
                source.score(&passage, text_weight, semantic_weight),
                passage,
            ));
        }
    }
    let mut boosts = HashMap::new();
    for (score, passage) in scored.iter_mut() {
        if passage.path == path && passage.source_candidate {
            let coverage = source.coverage(&passage.text);
            let declaration =
                if (passage.start_line..=passage.end_line).contains(&passage.declaration_line) {
                    declaration_support
                        .get(&passage.declaration_line)
                        .copied()
                        .unwrap_or_default()
                } else {
                    0.0
                };
            let boost = 0.25 * file_score * coverage + 0.14 * declaration;
            *score += boost;
            boosts.insert(passage.id, boost);
        }
    }
    sort_hybrid(scored);
    // Assign the best local passages to the places this file already earned.
    // Keep newly discovered passages reachable after the original result window.
    let mut ranked = Vec::with_capacity(scored.len());
    for (rank, (score, passage)) in scored.drain(..).enumerate() {
        let slot = if passage.path == path {
            file_slots.pop_front().unwrap_or(original_len + rank)
        } else {
            positions[&passage.id]
        };
        ranked.push((slot, score, passage));
    }
    ranked.sort_unstable_by_key(|(slot, _, _)| *slot);
    scored.extend(
        ranked
            .into_iter()
            .map(|(_, score, passage)| (score, passage)),
    );
    Ok(boosts)
}

async fn explicit_definitions(
    scope: PassageScope<'_>,
    source: &SourceQuery<'_>,
) -> Result<Vec<HybridPassage>> {
    let symbols = source.explicit_symbols();
    if symbols.is_empty() {
        return Ok(Vec::new());
    }
    scope.query(r#"
        SELECT id,root,path,symbol,kind,start_line,end_line,declaration_line,signature,text,
            NULL::bigint AS lexical_rank,NULL::bigint AS semantic_rank,0::double precision AS relation,false AS heading_match,
            true AS source_candidate
        FROM eligible WHERE symbol IN (SELECT jsonb_array_elements_text($4::jsonb))
            AND declaration_line BETWEEN start_line AND end_line
        ORDER BY path,start_line,id LIMIT 64
    "#)?.bind(serde_json::to_string(&symbols)?).select_as().await
}

async fn related_passages(
    scope: PassageScope<'_>,
    targets: &[(String, String, f64)],
    tests_only: bool,
) -> Result<Vec<HybridPassage>> {
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let table = scope.table;
    let model = if table == "base_passages" {
        crate::MODEL
    } else {
        crate::CODE_MODEL
    };
    scope.query(format!(r#"
        , targets AS (
            SELECT item->>0 AS root,item->>1 AS symbol,(item->>2)::double precision AS boost
            FROM jsonb_array_elements($4::jsonb) item
        ), unambiguous AS (
            SELECT t.* FROM targets t WHERE (
                SELECT count(*) FROM {table} p WHERE p.root=t.root AND p.symbol=t.symbol
                    AND ($3::text IS NULL OR starts_with(p.path,$3))
                    AND p.declaration_line BETWEEN p.start_line AND p.end_line
            )=1
        ), related AS (
            SELECT caller.id,max(t.boost) AS relation FROM unambiguous t
            CROSS JOIN LATERAL (
                SELECT DISTINCT p.id,p.path,p.start_line
                FROM passage_calls c JOIN eligible p ON p.id=c.passage_id
                WHERE c.model=$5 AND c.root=t.root AND c.name=t.symbol
                    AND (NOT $6::boolean OR p.kind='test')
                ORDER BY p.path,p.start_line,p.id LIMIT 24
            ) caller GROUP BY caller.id
        )
        SELECT p.id,p.root,p.path,p.symbol,p.kind,p.start_line,p.end_line,p.declaration_line,
            p.signature,p.text,NULL::bigint AS lexical_rank,NULL::bigint AS semantic_rank,r.relation,false AS heading_match,
            true AS source_candidate
        FROM related r JOIN eligible p ON p.id=r.id
    "#))?.bind(serde_json::to_string(targets)?).bind(model)
        .bind(tests_only).select_as().await
}

pub(crate) async fn ranked_ids(
    table: &'static str,
    request: &Search,
    root: Option<&str>,
    kinds: Option<Vec<String>>,
) -> Result<Hits> {
    crate::require!(
        matches!(table, "base_passages" | "code_passages"),
        "unsupported passage index {table:?}"
    );
    crate::require!(
        request.sort.is_empty(),
        "the Semlar search engine supports relevance ordering"
    );
    let kinds = kinds
        .map(|values| serde_json::to_string(&values))
        .transpose()?;
    let limit = i64::try_from(request.limit.unwrap_or(1000)).unwrap_or(i64::MAX);
    let offset = i64::try_from(request.offset).unwrap_or(i64::MAX);
    let prefix = CAPTURE
        .try_with(|state| state.directory_prefix.clone())
        .unwrap_or(None);
    let scope = PassageScope {
        table,
        root,
        kinds: kinds.as_deref(),
        directory_prefix: prefix.as_deref(),
    };
    let rows = match &request.ranking {
        Ranking::Text => text_hits(scope, request, limit, offset).await?,
        Ranking::Semantic {
            vector,
            min_similarity,
        } => {
            let vector = valid_vector(vector.as_ref())?;
            semantic_hits(
                scope,
                request,
                vector,
                min_similarity.unwrap_or(0.0),
                limit,
                offset,
            )
            .await?
        }
        Ranking::Hybrid {
            vector,
            min_similarity,
            text_weight,
            semantic_weight,
        } => {
            let vector = valid_vector(vector.as_ref())?;
            hybrid_hits(
                scope,
                request,
                vector,
                min_similarity.unwrap_or(0.0),
                *text_weight,
                *semantic_weight,
                limit,
                offset,
            )
            .await?
        }
        _ => crate::fail!("unsupported Laravel search ranking"),
    };
    if CAPTURE.try_with(|state| state.explain).unwrap_or(false)
        && matches!(request.ranking, Ranking::Text | Ranking::Semantic { .. })
    {
        for (position, row) in rows.iter().enumerate() {
            if let Some(id) = row.id {
                let rank = offset as usize + position + 1;
                record(
                    id,
                    RankExplanation {
                        lexical_rank: matches!(request.ranking, Ranking::Text).then_some(rank),
                        semantic_rank: matches!(request.ranking, Ranking::Semantic { .. })
                            .then_some(rank),
                        matched_identifiers: Vec::new(),
                        relationship_boost: 0.0,
                        score: None,
                        rerank_boost: 0.0,
                        diagnostic_boost: None,
                        command_promotion: None,
                        rerank_from_rank: None,
                    },
                );
            }
        }
    }
    let total = rows.first().map_or(0, |row| row.total as u64);
    let keys = rows
        .into_iter()
        .filter_map(|row| row.id.map(serde_json::Value::from))
        .collect::<Vec<_>>();
    let total = if request.count {
        total
    } else {
        keys.len() as u64
    };
    Ok(Hits::new(keys, total))
}

fn valid_vector(vector: Option<&Vector>) -> Result<Vector> {
    let vector =
        vector.ok_or_else(|| laravel::Error::msg("semantic search requires an embedding"))?;
    crate::require!(
        vector.iter().all(|value| value.is_finite()),
        "query embedding contains non-finite values"
    );
    Ok(vector.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evidence(score: f64) -> RankExplanation {
        RankExplanation {
            lexical_rank: Some(1),
            semantic_rank: None,
            matched_identifiers: Vec::new(),
            relationship_boost: 0.0,
            score: Some(score),
            rerank_boost: 0.0,
            diagnostic_boost: None,
            command_promotion: None,
            rerank_from_rank: None,
        }
    }

    #[tokio::test]
    async fn diagnostic_scopes_isolate_concurrent_requests() {
        let first = capture(true, true, None, async {
            tokio::task::yield_now().await;
            record(1, evidence(0.3));
            CAPTURE.with(|state| state.rerank)
        });
        let second = capture(true, false, None, async {
            record(1, evidence(0.7));
            tokio::task::yield_now().await;
            CAPTURE.with(|state| state.rerank)
        });
        let ((first_enabled, first_records), (second_enabled, second_records)) =
            tokio::join!(first, second);
        assert!(first_enabled);
        assert!(!second_enabled);
        assert_eq!(first_records[&1].score, Some(0.3));
        assert_eq!(second_records[&1].score, Some(0.7));
        assert!(CAPTURE.try_with(|_| ()).is_err());
    }

    #[tokio::test]
    async fn diagnostics_are_absent_unless_requested() {
        let (_, records) = capture(false, true, None, async {
            record(1, evidence(0.3));
        })
        .await;
        assert!(records.is_empty());
    }
}
