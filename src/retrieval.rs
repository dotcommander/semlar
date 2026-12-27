//! Laravel-ranked passages and source-attributed context measured by the selected tokenizer.
use crate::{
    SearchModel,
    models::{BasePassage, CodePassage},
};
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
    pub dir: Option<&'a str>,
    pub explain: bool,
    /// Override the selected model's default hybrid passage reranking.
    pub rerank: Option<bool>,
}

impl SearchOptions<'_> {
    /// Normalize relative components without touching the indexed worktree.
    pub(crate) fn relative_directory(&self) -> Result<Option<std::path::PathBuf>> {
        use std::path::{Component, PathBuf};

        let Some(dir) = self.dir else { return Ok(None) };
        if self.root.is_none() {
            laravel::abort!(422, "dir requires a single registered root");
        }
        if dir.is_empty() || dir.contains('\0') {
            laravel::abort!(422, "dir must be a nonempty relative directory");
        }
        let mut relative = PathBuf::new();
        for component in Path::new(dir).components() {
            match component {
                Component::Normal(name) => relative.push(name),
                Component::CurDir => (),
                _ => laravel::abort!(
                    422,
                    "dir must be relative and cannot contain '..' components"
                ),
            }
        }
        Ok(Some(relative))
    }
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
    pub source_sha256: String,
    pub start_byte: Option<i64>,
    pub end_byte: Option<i64>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<crate::registered_root::Snapshot>,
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
    pub budget_unit: &'static str,
    pub used_tokens: usize,
    pub used_bytes: usize,
    pub tokenizer: Option<String>,
    /// Unique candidates excluded because the rendered context exceeded its budget.
    pub omitted_hits: usize,
    pub duplicate_hits: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<crate::registered_root::Snapshot>,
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
    start_byte: Option<i64>,
    end_byte: Option<i64>,
    signature: String,
    declaration_line: i64,
}

async fn load_hits(
    table: &'static str,
    model: &str,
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
            "start_byte",
            "end_byte",
            "signature",
            "declaration_line",
        ])
        .filter(laravel::db::col("id").is_in(keys.clone()))
        .get::<PassageHitRow>()
        .await?;
    #[derive(laravel::db::FromRow)]
    struct SourceDigest {
        path: String,
        source_sha256: String,
    }
    let paths: Vec<_> = rows.iter().map(|row| row.path.clone()).collect();
    let digests: HashMap<_, _> = laravel::db::table("files")
        .select(["path", "source_sha256"])
        .filter(laravel::db::col("model").eq(model))
        .filter(laravel::db::col("path").is_in(paths))
        .get::<SourceDigest>()
        .await?
        .into_iter()
        .map(|file| (file.path, file.source_sha256))
        .collect();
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
                source_sha256: digests.get(&passage.path).cloned().unwrap_or_default(),
                start_byte: passage.start_byte,
                end_byte: passage.end_byte,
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
                lexical_rank: explanation
                    .as_ref()
                    .and_then(|details| details.lexical_rank)
                    .or_else(|| (mode == Ranking::Lexical).then_some(rank)),
                semantic_rank: explanation
                    .as_ref()
                    .and_then(|details| details.semantic_rank)
                    .or_else(|| (mode == Ranking::Semantic).then_some(rank)),
                explanation,
            }
        })
        .collect())
}

impl SearchIndex {
    pub fn new(model_name: &str) -> Result<Self> {
        crate::IndexedModel::parse(model_name)?;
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
        let directory = options.relative_directory()?;
        let kinds: Vec<String> = options
            .kinds
            .iter()
            .map(|kind| kind.name().to_owned())
            .collect();
        let prepared = if mode == Ranking::Lexical {
            None
        } else {
            let encoder = laravel::resolve::<crate::services::Encoder>().await?;
            require!(
                encoder.indexed_name()? == self.model_name,
                "index and query model differ; select the matching encoder"
            );
            let model = encoder.load_indexed().await?;
            let text = query.to_owned();
            Some(
                tokio::task::spawn_blocking(move || {
                    let vector = model
                        .encode_batch(
                            std::slice::from_ref(&text),
                            crate::search_model::Role::Query,
                        )?
                        .vectors
                        .pop()
                        .ok_or_else(|| anyhow::anyhow!("query embedding is missing"))?;
                    Ok::<_, anyhow::Error>((model, text, vector))
                })
                .await??,
            )
        };
        let identity = prepared
            .as_ref()
            .map(|(model, _, _)| model.identity().to_owned());
        let embedding = prepared.map(|(_, query, vector)| (query, vector));
        // Hybrid search obtains lexical and vector candidates before hydration.
        // All three reads must see the same generation during a refresh.
        let (hits, snapshot) = crate::services::with_prepared_query(embedding, laravel::db::transaction(async |tx| {
            tx.query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                .statement()
                .await?;
            let snapshot = if let Some(root) = options.root {
                let snapshot =
                    crate::registered_root::status_in(tx, &self.model_name, Path::new(root))
                        .await?;
                if !snapshot.registered {
                    laravel::abort!(422, format!("root is not registered: {root}"));
                }
                Some(snapshot)
            } else {
                None
            };
            let root = snapshot.as_ref().map(|snapshot| snapshot.root.as_str());
            let prefix = root.zip(directory.as_ref()).and_then(|(root, relative)| {
                // The final separator excludes similarly named siblings.
                (!relative.as_os_str().is_empty()).then(|| {
                    format!(
                        "{}{}",
                        Path::new(root).join(relative).display(),
                        std::path::MAIN_SEPARATOR
                    )
                })
            });
            if let Some(identity) = identity.as_deref() {
                let indexed = tx.query("SELECT value FROM meta WHERE model=$1 AND key='model_identity'")
                    .bind(self.model_name.as_str())
                    .scalar::<String>()
                    .await?;
                require!(
                    indexed.as_deref() == Some(identity),
                    "index and query model differ; index the source roots with the selected model"
                );
            }
            let rerank = options.rerank.unwrap_or(false);
            let (keys, explanations) =
                crate::ranked_search::capture(options.explain, rerank, prefix, async {
                    let keys = match crate::IndexedModel::parse(&self.model_name)? {
                        crate::IndexedModel::Base => ranked_keys!(BasePassage, query, limit, mode, &kinds, root),
                        crate::IndexedModel::Code => ranked_keys!(CodePassage, query, limit, mode, &kinds, root),
                    };
                    Ok::<_, laravel::Error>(keys)
                })
                .await;
            let hits = load_hits(
                crate::store::passage_table(&self.model_name)?,
                &self.model_name,
                keys?,
                mode,
                query,
                explanations,
            )
            .await?;
            Ok((hits, snapshot))
        }))
        .await?;
        Ok(SearchResult {
            hits,
            elapsed_us: start.elapsed().as_micros(),
            snapshot,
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
        self.context_with_budget(query, budget, limit, mode, options, Some(tokenizer))
            .await
    }

    /// A missing tokenizer selects exact UTF-8 byte accounting without model assets.
    pub async fn context_with_budget(
        &self,
        query: &str,
        budget: usize,
        limit: usize,
        mode: Ranking,
        options: SearchOptions<'_>,
        tokenizer: Option<&SearchModel>,
    ) -> Result<ContextResult> {
        require!(
            tokenizer.is_none_or(|model| model.name() == self.model_name),
            "index and context tokenizer differ; select the matching encoder"
        );
        require!(
            (1..=1000).contains(&limit),
            "limit must be between 1 and 1000"
        );
        let candidates = self
            .search_with_options(query, (limit * 6).clamp(32, 1000), mode, options)
            .await?;
        let tokenizer = tokenizer.cloned();
        Ok(tokio::task::spawn_blocking(move || {
            let mut result =
                assemble_context_budget(candidates.hits, budget, limit, tokenizer.as_ref())?;
            result.snapshot = candidates.snapshot;
            Ok::<_, anyhow::Error>(result)
        })
        .await??)
    }
}

#[cfg(test)]
fn assemble_context(
    hits: Vec<Hit>,
    budget: usize,
    limit: usize,
    tokenizer: &SearchModel,
) -> anyhow::Result<ContextResult> {
    assemble_context_budget(hits, budget, limit, Some(tokenizer))
}

fn assemble_context_budget(
    hits: Vec<Hit>,
    budget: usize,
    limit: usize,
    tokenizer: Option<&SearchModel>,
) -> anyhow::Result<ContextResult> {
    let mut result = ContextResult {
        budget,
        budget_unit: if tokenizer.is_some() { "token" } else { "byte" },
        used_tokens: 0,
        used_bytes: 0,
        tokenizer: tokenizer.map(|model| crate::search_model::tokenizer_name(model.name())),
        omitted_hits: 0,
        duplicate_hits: 0,
        snapshot: None,
        context: String::new(),
        sources: Vec::new(),
    };
    let mut seen = HashSet::new();
    let mut packed = HashSet::new();
    let mut independent_prefix = true;
    for hit in hits {
        let key = hit.text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !seen.insert(key.clone()) {
            result.duplicate_hits += 1;
        }
        if packed.contains(&key) {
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
        let section = &result.context[old_len..];
        let independent =
            tokenizer.is_some_and(|model| independent_prefix && model.independent_section(section));
        let used = match tokenizer {
            Some(model) if independent => result.used_tokens + model.tokens(section)?,
            Some(model) => model.tokens(&result.context)?,
            None => result.context.len(),
        };
        if used > budget {
            result.context.truncate(old_len);
            continue;
        }
        packed.insert(key);
        independent_prefix = independent;
        result.used_tokens = if tokenizer.is_some() { used } else { 0 };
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
    result.omitted_hits = seen.len() - packed.len();
    result.used_bytes = result.context.len();
    if let Some(tokenizer) = tokenizer {
        let exact = tokenizer.tokens(&result.context)?;
        anyhow::ensure!(
            exact == result.used_tokens && exact <= budget,
            "inconsistent context token count"
        );
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn byte_hit(text: &str) -> Hit {
        Hit {
            handle: text.into(),
            root: "/project".into(),
            path: "/project/δ.rs".into(),
            symbol: "café".into(),
            kind: "code".into(),
            start_line: 1,
            end_line: 1,
            text: text.into(),
            source_sha256: String::new(),
            start_byte: None,
            end_byte: None,
            signature: String::new(),
            declaration_line: 1,
            score: 0.0,
            lexical_rank: None,
            semantic_rank: None,
            explanation: None,
        }
    }

    #[test]
    fn byte_budget_counts_multibyte_headers_separators_and_unique_omissions() -> anyhow::Result<()>
    {
        let first = "/project/δ.rs:1-1 [code] café\n東京";
        let second = "/project/δ.rs:1-1 [code] café\nnext";
        let combined = format!("{first}\n\n{second}");
        for budget in 0..=combined.len() {
            let result = assemble_context_budget(
                vec![byte_hit("東京"), byte_hit("東京"), byte_hit("next")],
                budget,
                10,
                None,
            )?;
            assert_eq!(result.budget_unit, "byte");
            assert_eq!(result.tokenizer, None);
            assert_eq!(result.used_tokens, 0);
            assert_eq!(result.used_bytes, result.context.len());
            assert!(result.used_bytes <= budget);
            assert_eq!(result.duplicate_hits, 1);
            assert_eq!(result.omitted_hits + result.sources.len(), 2);
            if budget == first.len() {
                assert_eq!(result.context, first);
            }
            if budget == combined.len() {
                assert_eq!(result.context, combined);
            }
        }
        Ok(())
    }

    #[test]
    fn shorter_duplicate_citation_can_fit_after_long_header_is_omitted() -> anyhow::Result<()> {
        let mut longer = byte_hit("same");
        longer.path = "long".repeat(50);
        let result = assemble_context_budget(vec![longer, byte_hit("same")], 50, 2, None)?;
        assert_eq!(result.sources.len(), 1);
        assert_eq!(result.duplicate_hits, 1);
        assert_eq!(result.omitted_hits, 0);
        Ok(())
    }

    #[test]
    #[ignore = "requires both indexed models"]
    fn section_counts_match_whole_context_at_budget_boundaries() -> anyhow::Result<()> {
        let samples = ["Café δ", "[SEP] punctuation", "東京 [PAD]", "tail", "tail"];
        let hits = || {
            samples
                .iter()
                .enumerate()
                .map(|(i, text)| Hit {
                    source_sha256: String::new(),
                    start_byte: None,
                    end_byte: None,
                    path: "a.rs".into(),
                    start_line: i + 1,
                    end_line: i + 1,
                    kind: "code".into(),
                    symbol: "λ".into(),
                    text: text.to_string(),
                    handle: i.to_string(),
                    root: String::new(),
                    signature: String::new(),
                    declaration_line: 0,
                    score: 0.0,
                    lexical_rank: None,
                    semantic_rank: None,
                    explanation: None,
                })
                .collect::<Vec<_>>()
        };
        for name in [crate::MODEL, crate::CODE_MODEL] {
            let model = SearchModel::load(name, &crate::search_model_dir(name)?)?;
            for budget in 0..=100 {
                let mut expected = String::new();
                let mut seen = HashSet::new();
                for hit in hits() {
                    if !seen.insert(hit.text.clone()) {
                        continue;
                    }
                    let mut candidate = expected.clone();
                    if !candidate.is_empty() {
                        candidate.push_str("\n\n");
                    }
                    candidate.push_str(&format!(
                        "a.rs:{}-{} [code] λ\n{}",
                        hit.start_line, hit.end_line, hit.text
                    ));
                    if model.tokens(&candidate)? <= budget {
                        expected = candidate;
                    }
                }
                let actual = assemble_context(hits(), budget, 10, &model)?;
                assert_eq!(actual.context, expected, "{name}, budget {budget}");
                assert_eq!(actual.used_tokens, model.tokens(&expected)?);
            }
        }
        Ok(())
    }
}
