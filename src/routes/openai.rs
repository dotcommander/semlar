use laravel::{axum::body::Bytes, container::Inject, prelude::*};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{search_model::ModelKind, services::Encoder};

#[derive(Deserialize)]
#[serde(untagged)]
enum Input {
    Text(String),
    Batch(Vec<String>),
}

#[derive(Default, Deserialize)]
#[serde(try_from = "String")]
enum Encoding {
    #[default]
    Float,
    Base64,
}

impl TryFrom<String> for Encoding {
    type Error = &'static str;

    fn try_from(value: String) -> std::result::Result<Self, Self::Error> {
        match value.as_str() {
            "float" => Ok(Self::Float),
            "base64" => Ok(Self::Base64),
            _ => Err("encoding_format must be float or base64"),
        }
    }
}

#[derive(Deserialize)]
struct EmbeddingsRequest {
    input: Input,
    #[serde(default = "default_sdk_model")]
    model: String,
    dimensions: Option<usize>,
    #[serde(default)]
    encoding_format: Encoding,
}

const SDK_MODEL_ALIAS: &str = "text-embedding-3-small";

fn default_sdk_model() -> String {
    SDK_MODEL_ALIAS.to_owned()
}

#[derive(Serialize)]
#[serde(untagged)]
enum Vector {
    Float(Vec<f32>),
    Base64(String),
}

#[derive(Serialize)]
struct Entry {
    object: &'static str,
    index: usize,
    embedding: Vector,
}

#[derive(Serialize)]
struct EmbeddingsResponse {
    object: &'static str,
    model: &'static str,
    data: Vec<Entry>,
    usage: Usage,
}

#[derive(Serialize)]
struct Usage {
    prompt_tokens: usize,
    total_tokens: usize,
}

fn invalid(message: impl std::fmt::Display, param: Option<&str>) -> Response {
    Json(json!({"error": {
        "message": message.to_string(), "type": "invalid_request_error", "param": param, "code": null
    }}))
    .with_status(400)
}

pub(super) async fn models(encoder: Inject<Encoder>) -> Json<Value> {
    let mut data = Vec::new();
    for kind in ModelKind::ALL {
        if let Ok(model) = encoder.load_kind(kind).await {
            data.push(json!({
                "id": model.name(), "object": "model", "owned_by": "semlar", "created": 0
            }));
        }
    }
    Json(json!({"object": "list", "data": data}))
}

pub(super) async fn embeddings(encoder: Inject<Encoder>, body: Bytes) -> laravel::Result<Response> {
    // Serde also accepts positional arrays for structs. This API requires an object.
    if body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Ok(invalid("expected a JSON object", None));
    }
    let request: EmbeddingsRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(error) => return Ok(invalid(error, None)),
    };
    let texts = match request.input {
        Input::Text(text) => vec![text],
        Input::Batch(texts) => texts,
    };
    if let Err(message) = super::validate_texts(&texts) {
        return Ok(invalid(message, Some("input")));
    }
    let name = request.model.as_str();
    let requested = (name != SDK_MODEL_ALIAS).then_some(name);
    let selected = match encoder.embedding_kind(requested) {
        Ok(kind) => kind,
        Err(err) => return Ok(invalid(err, Some("model"))),
    };
    if request
        .dimensions
        .is_some_and(|d| d != selected.dimensions())
    {
        return Ok(invalid(
            format!(
                "dimensions must be {} for {}",
                selected.dimensions(),
                selected.name()
            ),
            Some("dimensions"),
        ));
    }

    let model = match encoder.load_kind(selected).await {
        Ok(model) => model,
        Err(err) => {
            laravel::report(err);
            return Ok(Json(json!({"error": {
                "message": super::unavailable_model(selected), "type": "server_error",
                "param": "model", "code": "model_unavailable"
            }}))
            .with_status(503));
        }
    };
    let identity = model.identity().to_owned();
    let response = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let prompt_tokens = texts
            .iter()
            .map(|text| model.tokens(text))
            .sum::<anyhow::Result<usize>>()?;
        let data = model
            .embed_batch(&texts)?
            .into_iter()
            .enumerate()
            .map(|(index, row)| {
                let embedding = match request.encoding_format {
                    Encoding::Float => Vector::Float(row),
                    Encoding::Base64 => {
                        let bytes: Vec<_> = row.into_iter().flat_map(f32::to_le_bytes).collect();
                        Vector::Base64(base64(&bytes))
                    }
                };
                Entry {
                    object: "embedding",
                    index,
                    embedding,
                }
            })
            .collect();
        Ok(EmbeddingsResponse {
            object: "list",
            model: model.name(),
            data,
            usage: Usage {
                prompt_tokens,
                total_tokens: prompt_tokens,
            },
        })
    })
    .await??;
    Ok(Json(response)
        .into_response()
        .with_header("x-semlar-model-identity", identity))
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(4 * bytes.len().div_ceil(3));
    for chunk in bytes.chunks(3) {
        let bits = u32::from_be_bytes([
            0,
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ]);
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            let c = if i <= chunk.len() {
                ALPHABET[((bits >> shift) & 63) as usize]
            } else {
                b'='
            };
            encoded.push(char::from(c));
        }
    }
    encoded
}
