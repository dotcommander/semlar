//! Laravel-ranked passages and source-attributed context measured by the selected tokenizer.
use crate::{
    CODE_MODEL, MODEL, SearchModel,
    models::{BasePassage, CodePassage},
};
use anyhow::Context;
use laravel::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    time::Instant,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ranking {
    Hybrid,
    Lexical,
    Semantic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PassageKind {
    Code,
    Test,
    Note,
}

impl PassageKind {
    pub fn name(self) -> &'static str {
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
    pub root: Option<&'a str>,
    pub explain: bool,
    /// Override the selected model's default hybrid passage reranking.
    pub rerank: Option<bool>,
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
    /// Reciprocal result position. Laravel exposes ordering without engine scores.
    pub score: f64,
    pub lexical_rank: Option<usize>,
    pub semantic_rank: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explanation: Option<crate::ranked_search::RankExplanation>,
}

#[derive(Debug, Serialize)]
pub struct SearchResult {
    pub hits: Vec<Hit>,
    pub elapsed_us: u128,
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

/// Selects the model's searchable table without loading local model assets.
/// Laravel resolves its database and registered embedder from application scope.
pub struct SearchIndex {
    model_name: String,
}

// The searchable tables have identical passage fields and distinct vector widths.
// Both models share the same Laravel filters and ranking options.
macro_rules! ranked_keys {
    ($model:ident, $query:expr, $limit:expr, $mode:expr, $kinds:expr, $root:expr) => {{
        let mut search = $model::search($query);
        if !$kinds.is_empty() {
            search = search.filter($model::kind.is_in($kinds));
        }
        if let Some(root) = $root {
            search = search.filter($model::root.eq(root));
        }
        search = match $mode {
            Ranking::Lexical => search,
            Ranking::Semantic => search.semantic().min_similarity(0.0),
            Ranking::Hybrid => search.hybrid().min_similarity(0.0),
        };
        search.limit($limit as u64).keys().await?
    }};
}

#[derive(laravel::db::FromRow)]
struct PassageHitRow {
    id: i64,
    root: String,
    path: String,
    symbol: String,
    kind: String,
    start_line: i64,
    end_line: i64,
    text: String,
    signature: String,
    declaration_line: i64,
}

async fn load_hits(
    table: &'static str,
    keys: Vec<i64>,
    mode: Ranking,
    query: &str,
    mut explanations: HashMap<i64, crate::ranked_search::RankExplanation>,
) -> Result<Vec<Hit>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let rows = laravel::db::table(table)
        .select([
            "id",
            "root",
            "path",
            "symbol",
            "kind",
            "start_line",
            "end_line",
            "text",
            "signature",
            "declaration_line",
        ])
        .filter(laravel::db::col("id").is_in(keys.clone()))
        .get::<PassageHitRow>()
        .await?;
    // SQL membership does not preserve Laravel Search's key order.
    let mut passages: HashMap<_, _> = rows.into_iter().map(|row| (row.id, row)).collect();
    Ok(keys
        .into_iter()
        .filter_map(|id| passages.remove(&id))
        .enumerate()
        .map(|(offset, passage)| {
            let rank = offset + 1;
            let start_line = passage.start_line as usize;
            let end_line = passage.end_line as usize;
            let mut explanation = explanations.remove(&passage.id);
            if mode == Ranking::Lexical
                && let Some(details) = &mut explanation
            {
                details.match_identifiers(query, &passage.symbol, &passage.signature);
            }
            Hit {
                handle: crate::evidence::handle(
                    passage.id,
                    &passage.path,
                    start_line,
                    end_line,
                    &passage.text,
                ),
                root: passage.root,
                path: passage.path,
                symbol: passage.symbol,
                kind: passage.kind,
                start_line,
                end_line,
                text: passage.text,
                signature: passage.signature,
                declaration_line: passage.declaration_line as usize,
                score: 1.0 / rank as f64,
                explanation,
                lexical_rank: (mode == Ranking::Lexical).then_some(rank),
                semantic_rank: (mode == Ranking::Semantic).then_some(rank),
            }
        })
        .collect())
}

impl SearchIndex {
    pub fn new(model_name: &str) -> Result<Self> {
        require!(
            matches!(model_name, MODEL | CODE_MODEL),
            "unsupported search model {model_name:?}"
        );
        Ok(Self {
            model_name: model_name.to_owned(),
        })
    }

    pub async fn search(&self, query: &str, limit: usize, mode: Ranking) -> Result<SearchResult> {
        self.search_with_options(query, limit, mode, SearchOptions::default())
            .await
    }

    pub async fn search_with_options(
        &self,
        query: &str,
        limit: usize,
        mode: Ranking,
        options: SearchOptions<'_>,
    ) -> Result<SearchResult> {
        let start = Instant::now();
        require!(!query.trim().is_empty(), "provide a non-empty query");
        require!(
            (1..=1000).contains(&limit),
            "limit must be between 1 and 1000"
        );
        let kinds: Vec<String> = options
            .kinds
            .iter()
            .map(|kind| kind.name().to_owned())
            .collect();
        let root = options
            .root
            .map(|root| {
                Path::new(root)
                    .canonicalize()
                    .with_context(|| format!("resolving source root {root}"))
                    .map(|path| path.to_string_lossy().into_owned())
            })
            .transpose()?;
        // Hybrid search obtains lexical and vector candidates before hydration.
        // All three reads must see the same generation during a refresh.
        let hits = laravel::db::transaction(async |tx| {
            tx.query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                .statement()
                .await?;
            if mode != Ranking::Lexical {
                let encoder = laravel::resolve::<crate::services::Encoder>().await?;
                let model = encoder.load_indexed().await?;
                let indexed = crate::store::metadata(&self.model_name, "model_identity").await?;
                require!(
                    indexed.as_deref() == Some(model.identity()),
                    "index and query model differ; index the source roots with the selected model"
                );
            }
            let rerank = options.rerank.unwrap_or(false);
            let (keys, explanations) =
                crate::ranked_search::capture(options.explain, rerank, async {
                    let keys = if self.model_name == MODEL {
                        ranked_keys!(BasePassage, query, limit, mode, &kinds, root.as_deref())
                    } else {
                        ranked_keys!(CodePassage, query, limit, mode, &kinds, root.as_deref())
                    };
                    Ok::<_, laravel::Error>(keys)
                })
                .await;
            load_hits(
                crate::store::passage_table(&self.model_name)?,
                keys?,
                mode,
                query,
                explanations,
            )
            .await
        })
        .await?;
        Ok(SearchResult {
            hits,
            elapsed_us: start.elapsed().as_micros(),
        })
    }

    pub async fn context(
        &self,
        query: &str,
        budget: usize,
        limit: usize,
        mode: Ranking,
        tokenizer: &SearchModel,
    ) -> Result<ContextResult> {
        self.context_with_options(
            query,
            budget,
            limit,
            mode,
            SearchOptions::default(),
            tokenizer,
        )
        .await
    }

    pub async fn context_with_options(
        &self,
        query: &str,
        budget: usize,
        limit: usize,
        mode: Ranking,
        options: SearchOptions<'_>,
        tokenizer: &SearchModel,
    ) -> Result<ContextResult> {
        require!(
            (1..=1000).contains(&limit),
            "limit must be between 1 and 1000"
        );
        let candidates = self
            .search_with_options(query, (limit * 6).clamp(32, 1000), mode, options)
            .await?;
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
            let used = tokenizer.tokens(&result.context)?;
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
