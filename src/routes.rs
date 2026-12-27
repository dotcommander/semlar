use laravel::{container::Inject, prelude::*};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    MAX_BATCH, PassageKind, Ranking, SearchIndex, SearchOptions,
    registered_root::Scoped,
    retrieval::{ContextResult, SearchResult},
    search_model::Role,
    services::Encoder,
};

mod openai;

pub fn root(route: &mut Router) {
    route.get("/health", health);
    route.get("/ready", ready);
    route.get("/v1/models", openai::models);
    route.post("/v1/embeddings", openai::embeddings);
}

pub fn api(route: &mut Router) {
    route.post("/embed", embed);
    route.post("/rank", rank);
    route.post("/chunk", chunk);
    route.post("/search", search);
    route.post("/context", context);
    route.post("/status", status);
}

#[derive(Deserialize, laravel::validation::Validate)]
struct StatusRequest {
    root: String,
}

async fn status(
    encoder: Inject<Encoder>,
    request: Request,
) -> laravel::Result<Json<crate::registered_root::Snapshot>> {
    let request: StatusRequest = request.json()?;
    Ok(Json(
        crate::registered_root::status(
            encoder.indexed_name()?,
            std::path::Path::new(&request.root),
        )
        .await?,
    ))
}

async fn health(encoder: Inject<Encoder>) -> Json<Value> {
    Json(json!({
        "status": "ok", "model": encoder.name(), "dim": encoder.dimensions().await,
        "load_state": encoder.load_state().await
    }))
}

async fn ready(encoder: Inject<Encoder>) -> laravel::Result<Response> {
    match encoder.ready().await {
        Ok(model) => Ok(Json(json!({
            "status": "ready", "model": model.name(), "dim": model.dimensions(),
            "load_state": "ready"
        }))
        .into_response()
        .with_header("x-semlar-model-identity", model.identity().to_owned())),
        Err(error) => Ok(Json(json!({
            "status": "unavailable", "model": encoder.name(),
            "load_state": encoder.load_state().await,
            "message": format!("{} {error}", unavailable_model(encoder.name()))
        }))
        .with_status(503)),
    }
}

#[derive(Deserialize, laravel::validation::Validate)]
struct EmbedRequest {
    model: Option<String>,
    texts: Vec<String>,
    kind: Option<String>,
    format: Option<String>,
}

#[derive(Serialize)]
struct Embeddings {
    model: String,
    kind: String,
    dim: usize,
    count: usize,
    embeddings: Vec<Vec<f32>>,
    truncated_indices: Vec<usize>,
}

fn validate_texts(texts: &[String]) -> std::result::Result<(), &'static str> {
    if texts.is_empty() || texts.len() > MAX_BATCH {
        return Err("texts must contain 1 to 256 strings");
    }
    if texts
        .iter()
        .any(|s| s.trim().is_empty() || crate::binary_text(s))
    {
        return Err("texts must contain nonempty, printable text");
    }
    Ok(())
}

async fn embed(encoder: Inject<Encoder>, request: Request) -> laravel::Result<Response> {
    let request: EmbedRequest = request.json()?;
    let kind = request.kind.unwrap_or_else(|| "document".into());
    if !matches!(kind.as_str(), "query" | "document") {
        laravel::abort!(422, "kind must be document or query");
    }
    let format = request.format.as_deref().unwrap_or("json");
    if !matches!(format, "json" | "f32le") {
        laravel::abort!(422, "format must be json or f32le");
    }
    if let Err(message) = validate_texts(&request.texts) {
        laravel::abort!(422, message);
    }
    let packed = format == "f32le";
    with_embedding_model(&encoder, request.model.as_deref(), move |model| {
        let role = if kind == "query" {
            Role::Query
        } else {
            Role::Document
        };
        let encoded = model.encode_batch(&request.texts, role)?;
        let embeddings = encoded.vectors;
        let dim = embeddings[0].len();
        let count = embeddings.len();
        if packed {
            let mut body = Vec::with_capacity(count * dim * size_of::<f32>());
            for row in embeddings {
                body.extend(row.into_iter().flat_map(f32::to_le_bytes));
            }
            return Ok(body
                .with_header("content-type", "application/octet-stream")
                .with_header("x-semlar-model", model.name())
                .with_header("x-semlar-kind", kind)
                .with_header("x-semlar-dim", dim.to_string())
                .with_header("x-semlar-count", count.to_string())
                .with_header(
                    "x-semlar-truncated-indices",
                    serde_json::to_string(&encoded.truncated_indices)?,
                ));
        }
        Ok(Json(Embeddings {
            model: model.name().to_owned(),
            dim,
            count,
            kind,
            embeddings,
            truncated_indices: encoded.truncated_indices,
        })
        .into_response())
    })
    .await
}

#[derive(Deserialize, laravel::validation::Validate)]
struct RankRequest {
    query: String,
    texts: Vec<String>,
    model: Option<String>,
}

#[derive(Serialize)]
struct RankedPassage {
    index: usize,
    score: f64,
}

async fn rank(encoder: Inject<Encoder>, request: Request) -> laravel::Result<Response> {
    let request: RankRequest = request.json()?;
    if request.query.trim().is_empty() || crate::binary_text(&request.query) {
        laravel::abort!(422, "query must contain nonempty, printable text");
    }
    if let Err(message) = validate_texts(&request.texts) {
        laravel::abort!(422, message);
    }
    with_embedding_model(&encoder, request.model.as_deref(), move |model| {
        let query_batch = model.encode_batch(&[request.query], Role::Query)?;
        let query = &query_batch.vectors[0];
        let passages = model.encode_batch(&request.texts, Role::Document)?;
        let mut results = Vec::with_capacity(passages.vectors.len());
        for (index, passage) in passages.vectors.into_iter().enumerate() {
            let score: f64 = query
                .iter()
                .zip(passage)
                .map(|(&q, p)| f64::from(q) * f64::from(p))
                .sum();
            anyhow::ensure!(score.is_finite(), "nonfinite passage score");
            results.push(RankedPassage { index, score });
        }
        results.sort_unstable_by(|a, b| b.score.total_cmp(&a.score).then(a.index.cmp(&b.index)));
        let mut response = json!({"model": model.name(), "results": results});
        if !query_batch.truncated_indices.is_empty() {
            response["query_truncated"] = json!(true);
        }
        if !passages.truncated_indices.is_empty() {
            response["truncated_indices"] = json!(passages.truncated_indices);
        }
        Ok(Json(response).into_response())
    })
    .await
}

async fn with_embedding_model(
    encoder: &Encoder,
    requested: Option<&str>,
    run: impl FnOnce(&crate::SearchModel) -> anyhow::Result<Response> + Send + 'static,
) -> laravel::Result<Response> {
    let selected = match encoder.embedding_name(requested).await {
        Ok(kind) => kind,
        Err(err) => laravel::abort!(422, err.to_string()),
    };
    let model = match encoder.load_named(&selected).await {
        Ok(model) => model,
        Err(err) => {
            laravel::report(err);
            return Ok(Json(json!({"message": unavailable_model(&selected)})).with_status(503));
        }
    };
    let identity = model.identity().to_owned();
    let response = tokio::task::spawn_blocking(move || run(&model))
        .await?
        .map_err(|error| {
            if error.is::<crate::passages::ChunkResponseTooLarge>() {
                laravel::Error::new(413, error)
            } else if error.is::<crate::passages::TokenBudgetTooSmall>() {
                laravel::Error::new(422, error)
            } else {
                error.into()
            }
        })?;
    Ok(response.with_header("x-semlar-model-identity", identity))
}

fn unavailable_model(name: &str) -> String {
    if crate::search_model::ModelKind::parse(name).is_ok() {
        format!(
            "Cannot load {name}. Run semlar model install --model {name} and retry. For a custom default model directory, set SEMLAR_MODEL_DIR."
        )
    } else {
        format!(
            "Cannot load {name}. Repair its assets or run semlar model register {name} --source DIR with valid Model2Vec assets and retry."
        )
    }
}

#[derive(Deserialize)]
struct ChunkRequest {
    text: String,
    model: Option<String>,
    path: Option<std::path::PathBuf>,
    max_tokens: Option<usize>,
}

#[derive(Serialize)]
struct ChunkResponse {
    model: String,
    chunks: Vec<crate::passages::Passage>,
}

async fn chunk(encoder: Inject<Encoder>, request: Request) -> laravel::Result<Response> {
    // Preserve the original document bytes for offsets, including outer whitespace.
    let input: ChunkRequest = serde_json::from_slice(request.content().or_abort(400)?)
        .map_err(|error| laravel::Error::new(if error.is_data() { 422 } else { 400 }, error))?;
    let max_tokens = input.max_tokens.unwrap_or(250);
    if max_tokens == 0 {
        laravel::abort!(422, "max_tokens must be positive");
    }
    let requested = input.model.clone();
    with_embedding_model(&encoder, requested.as_deref(), move |model| {
        let name = model.name().to_owned();
        let envelope_bytes = serde_json::to_vec(&ChunkResponse {
            model: name.clone(),
            chunks: Vec::new(),
        })?
        .len();
        let path = input
            .path
            .as_deref()
            .unwrap_or(std::path::Path::new("document.txt"));
        let chunks = crate::passages::extract_for_response(
            path,
            &input.text,
            max_tokens,
            envelope_bytes,
            &|text| model.tokens(text),
        )?;
        Ok(Json(ChunkResponse {
            model: name,
            chunks,
        })
        .into_response())
    })
    .await
}

#[derive(Deserialize)]
struct QueryRequest {
    query: String,
    #[serde(default = "default_limit")]
    limit: usize,
    #[serde(default = "default_mode")]
    mode: Ranking,
    #[serde(default)]
    kinds: Vec<PassageKind>,
    #[serde(default)]
    root: Option<String>,
    dir: Option<String>,
    #[serde(default)]
    rerank: Option<bool>,
    #[serde(default)]
    explain: bool,
    #[serde(default)]
    budget: Option<usize>,
    #[serde(default)]
    budget_bytes: Option<usize>,
}

fn default_limit() -> usize {
    10
}

fn default_mode() -> Ranking {
    Ranking::Hybrid
}

fn default_budget() -> usize {
    2000
}

impl QueryRequest {
    fn from_request(request: &Request) -> laravel::Result<Self> {
        // API clients send typed JSON. Laravel also accepts form-style boolean
        // strings through its input projector, which would change this contract.
        let mut query: Self = serde_json::from_value(request.json::<Value>()?)
            .map_err(|error| laravel::Error::new(422, error))?;
        query.validate_input()?;
        Ok(query)
    }

    fn validate_input(&mut self) -> laravel::Result<()> {
        if self.query.trim().is_empty() || crate::binary_text(&self.query) {
            laravel::abort!(422, "query must contain nonempty, printable text");
        }
        if !(1..=1000).contains(&self.limit) {
            laravel::abort!(422, "limit must be between 1 and 1000");
        }
        // Scoped retrieval resolves registration inside its search snapshot.
        self.options(false).relative_directory()?;
        if let Some(root) = &self.root {
            let path = std::path::Path::new(root).canonicalize().map_err(|_| {
                laravel::Error::new(422, anyhow::anyhow!("root must be an existing directory"))
            })?;
            if !path.is_dir() {
                laravel::abort!(422, "root must be an existing directory");
            }
            self.root = Some(path.to_string_lossy().into_owned());
        }
        Ok(())
    }

    fn scoped<T>(&self, result: T) -> Scoped<T> {
        Scoped {
            scope: if self.root.is_some() {
                "explicit_root"
            } else {
                "all_roots"
            },
            result,
        }
    }

    fn options(&self, explain: bool) -> SearchOptions<'_> {
        SearchOptions {
            kinds: &self.kinds,
            root: self.root.as_deref(),
            dir: self.dir.as_deref(),
            explain,
            rerank: self.rerank,
        }
    }
}

#[test]
fn audit_directory_filter_never_skips_root_validation() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("missing");
    for dir in [None, Some("."), Some("child")] {
        let mut query: QueryRequest = serde_json::from_value(json!({
            "query": "worker", "root": missing, "dir": dir,
        }))
        .unwrap();
        assert!(query.validate_input().is_err());
        query.root = Some(tmp.path().to_str().unwrap().to_owned());
        query.validate_input().unwrap();
    }
}

async fn search(
    encoder: Inject<Encoder>,
    request: Request,
) -> laravel::Result<Json<Scoped<SearchResult>>> {
    let query = QueryRequest::from_request(&request)?;
    let result = SearchIndex::new(encoder.indexed_name()?)?
        .search_with_options(
            &query.query,
            query.limit,
            query.mode,
            query.options(query.explain),
        )
        .await?;
    Ok(Json(query.scoped(result)))
}

async fn context(
    encoder: Inject<Encoder>,
    request: Request,
) -> laravel::Result<Json<Scoped<ContextResult>>> {
    let query = QueryRequest::from_request(&request)?;
    if query.budget.is_some() && query.budget_bytes.is_some() {
        laravel::abort!(422, "budget and budget_bytes are mutually exclusive");
    }
    let model = if query.budget_bytes.is_some() {
        None
    } else {
        Some(encoder.load_indexed().await?)
    };
    let result = SearchIndex::new(encoder.indexed_name()?)?
        .context_with_budget(
            &query.query,
            query
                .budget_bytes
                .or(query.budget)
                .unwrap_or_else(default_budget),
            query.limit,
            query.mode,
            query.options(false),
            model.as_deref(),
        )
        .await?;
    Ok(Json(query.scoped(result)))
}
