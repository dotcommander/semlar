use laravel::{container::Inject, prelude::*};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    MAX_BATCH, PassageKind, Ranking, SearchIndex, SearchOptions,
    retrieval::{ContextResult, SearchResult},
    services::Encoder,
};

mod openai;

pub fn root(route: &mut Router) {
    route.get("/health", health);
    route.post("/v1/embeddings", openai::embeddings);
}

pub fn api(route: &mut Router) {
    route.post("/embed", embed);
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
    Json(json!({ "status": "ok", "model": encoder.name(), "dim": encoder.dimensions() }))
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
    let selected = match encoder.embedding_kind(request.model.as_deref()) {
        Ok(kind) => kind,
        Err(err) => laravel::abort!(422, err.to_string()),
    };
    let model = match encoder.load_kind(selected).await {
        Ok(model) => model,
        Err(err) => {
            laravel::report(err);
            return Ok(Json(json!({"message": unavailable_model(selected)})).with_status(503));
        }
    };
    let identity = model.identity().to_owned();
    let texts = request.texts;
    let embeddings = tokio::task::spawn_blocking(move || model.embed_batch(&texts)).await??;
    if format == "f32le" {
        let dim = embeddings[0].len();
        let count = embeddings.len();
        let mut body = Vec::with_capacity(count * dim * size_of::<f32>());
        for row in embeddings {
            body.extend(row.into_iter().flat_map(f32::to_le_bytes));
        }
        return Ok(body
            .with_header("content-type", "application/octet-stream")
            .with_header("x-semlar-model", selected.name())
            .with_header("x-semlar-model-identity", identity)
            .with_header("x-semlar-kind", kind)
            .with_header("x-semlar-dim", dim.to_string())
            .with_header("x-semlar-count", count.to_string()));
    }
    Ok(Json(Embeddings {
        model: selected.name().to_owned(),
        dim: embeddings[0].len(),
        count: embeddings.len(),
        kind,
        embeddings,
    })
    .into_response()
    .with_header("x-semlar-model-identity", identity))
}

fn unavailable_model(kind: crate::search_model::ModelKind) -> String {
    format!(
        "Cannot load {}. Verify its assets with scripts/setup-model --model {} and retry.",
        kind.name(),
        kind.name()
    )
}

#[derive(Deserialize)]
struct ChunkRequest {
    text: String,
    path: Option<std::path::PathBuf>,
    max_tokens: Option<usize>,
}

#[derive(Serialize)]
struct ChunkResponse {
    model: &'static str,
    chunks: Vec<crate::passages::Passage>,
}

async fn chunk(encoder: Inject<Encoder>, request: Request) -> laravel::Result<Json<ChunkResponse>> {
    // Preserve the original document bytes for offsets, including outer whitespace.
    let input: ChunkRequest = serde_json::from_slice(request.content().or_abort(400)?)
        .map_err(|error| laravel::Error::new(if error.is_data() { 422 } else { 400 }, error))?;
    let max_tokens = input.max_tokens.unwrap_or(250);
    if max_tokens == 0 {
        laravel::abort!(422, "max_tokens must be positive");
    }
    let envelope_bytes = serde_json::to_vec(&ChunkResponse {
        model: encoder.name(),
        chunks: Vec::new(),
    })?
    .len();
    let model = encoder.load().await?;
    let chunks = tokio::task::spawn_blocking(move || {
        let path = input
            .path
            .as_deref()
            .unwrap_or(std::path::Path::new("document.txt"));
        crate::passages::extract_for_response(path, &input.text, max_tokens, envelope_bytes, &|s| {
            model.tokens(s)
        })
    })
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
    Ok(Json(ChunkResponse {
        model: encoder.name(),
        chunks,
    }))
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
    #[serde(default)]
    rerank: Option<bool>,
    #[serde(default)]
    explain: bool,
    #[serde(default = "default_budget")]
    budget: usize,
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

    fn options(&self, explain: bool) -> SearchOptions<'_> {
        SearchOptions {
            kinds: &self.kinds,
            root: self.root.as_deref(),
            explain,
            rerank: self.rerank,
        }
    }
}

async fn search(encoder: Inject<Encoder>, request: Request) -> laravel::Result<Json<SearchResult>> {
    let query = QueryRequest::from_request(&request)?;
    let result = SearchIndex::new(encoder.indexed_name()?)?
        .search_with_options(
            &query.query,
            query.limit,
            query.mode,
            query.options(query.explain),
        )
        .await?;
    Ok(Json(result))
}

async fn context(
    encoder: Inject<Encoder>,
    request: Request,
) -> laravel::Result<Json<ContextResult>> {
    let query = QueryRequest::from_request(&request)?;
    let model = encoder.load_indexed().await?;
    let result = SearchIndex::new(model.name())?
        .context_with_options(
            &query.query,
            query.budget,
            query.limit,
            query.mode,
            query.options(false),
            &model,
        )
        .await?;
    Ok(Json(result))
}
