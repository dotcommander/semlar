use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use sem::{DIM, Embedder, MAX_BATCH, MODEL};
use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, Visitor},
};
use serde_json::json;
use std::sync::Arc;
use tokio::sync::Mutex;

const BODY_LIMIT: usize = 64 << 20;
type Engine = Arc<Mutex<Embedder>>;

pub fn router(model: Embedder) -> Router {
    Router::new()
        .route(
            "/health",
            get(async || Json(json!({"status":"ok","model":MODEL,"dim":DIM})))
                .fallback(async || method_error("GET, HEAD")),
        )
        .route(
            "/embed",
            post(embed).fallback(async || method_error("POST")),
        )
        .with_state(Arc::new(Mutex::new(model)))
}

fn method_error(allow: &'static str) -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, allow)],
        "Method Not Allowed\n",
    )
        .into_response()
}

fn bad(message: impl ToString) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error":message.to_string()})),
    )
        .into_response()
}

#[derive(Default)]
struct Request {
    texts: Option<Vec<Option<String>>>,
    kind: Option<String>,
}

// encoding/json accepts case-insensitive field names and processes duplicate keys in order.
impl<'de> Deserialize<'de> for Request {
    fn deserialize<D: Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = Request;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an embedding request object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Request, A::Error> {
                let mut req = Request::default();
                while let Some(key) = map.next_key::<String>()? {
                    if key.eq_ignore_ascii_case("texts") {
                        req.texts = map.next_value()?;
                    } else if key.eq_ignore_ascii_case("kind") {
                        if let Some(kind) = map.next_value()? {
                            req.kind = Some(kind);
                        }
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(req)
            }
        }
        decoder.deserialize_map(Fields)
    }
}

async fn embed(State(engine): State<Engine>, body: Body) -> Response {
    let Ok(bytes) = to_bytes(body, BODY_LIMIT).await else {
        return bad("invalid JSON body: http: request body too large");
    };
    // Go's Decoder reads one value and its endpoint ignores the Content-Type.
    let mut decoder = serde_json::Deserializer::from_slice(&bytes);
    let request = match Option::<Request>::deserialize(&mut decoder) {
        Ok(value) => value.unwrap_or_default(),
        Err(err) => {
            let detail = if err.is_eof() {
                if bytes.iter().all(|b| b.is_ascii_whitespace()) {
                    "EOF"
                } else {
                    "unexpected EOF"
                }
            } else {
                return bad(format!("invalid JSON body: {err}"));
            };
            return bad(format!("invalid JSON body: {detail}"));
        }
    };
    let texts = request.texts.unwrap_or_default();
    if texts.len() > MAX_BATCH {
        return bad("embed batch exceeds maximum count: maximum 256");
    }
    if texts.is_empty() {
        return bad("field \"texts\" must be a non-empty array of strings");
    }
    let kind = match request.kind.as_deref().unwrap_or("") {
        "" | "document" => "document",
        "query" => "query",
        _ => return bad("field \"kind\" must be \"document\" or \"query\""),
    };
    let texts: Vec<_> = texts.into_iter().map(Option::unwrap_or_default).collect();
    let model = engine.lock_owned().await;
    match tokio::task::spawn_blocking(move || model.embed(&texts)).await {
        Ok(Ok(embeddings)) => Json(EmbeddingResponse {
            model: MODEL,
            kind,
            count: embeddings.len(),
            dim: DIM,
            embeddings,
        })
        .into_response(),
        Ok(Err(err)) => bad(err),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"inference worker failed"})),
        )
            .into_response(),
    }
}

#[derive(serde::Serialize)]
struct EmbeddingResponse {
    model: &'static str,
    kind: &'static str,
    count: usize,
    dim: usize,
    embeddings: Vec<Vec<f32>>,
}
