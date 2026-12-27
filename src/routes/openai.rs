use base64::{Engine, engine::general_purpose::STANDARD};
use laravel::{axum::body::Bytes, container::Inject, prelude::*};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{search_model::Role, services::Encoder};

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
    #[serde(default)]
    input_type: Option<String>,
}

fn parse_input_type(value: Option<&str>) -> std::result::Result<Role, Response> {
    match value {
        None | Some("document") => Ok(Role::Document),
        Some("query") => Ok(Role::Query),
        Some(_) => Err(invalid(
            "input_type must be query or document",
            Some("input_type"),
        )),
    }
}

#[test]
fn input_type_maps_query_and_document_roles_and_rejects_other_values() {
    assert!(matches!(parse_input_type(None), Ok(Role::Document)));
    assert!(matches!(
        parse_input_type(Some("document")),
        Ok(Role::Document)
    ));
    assert!(matches!(parse_input_type(Some("query")), Ok(Role::Query)));
    let error = parse_input_type(Some("passage")).unwrap_err();
    assert_eq!(error.into_response().status(), 400);
}

fn dimension_error(requested: Option<usize>, name: &str, expected: usize) -> Option<Response> {
    requested.filter(|&width| width != expected).map(|_| {
        invalid(
            format!("dimensions must be {expected} for {name}"),
            Some("dimensions"),
        )
    })
}

#[test]
fn audit_rejects_width_changed_since_registration() {
    let requested = Some(512);
    assert!(dimension_error(requested, "custom", 512).is_none());
    assert!(dimension_error(requested, "custom", 256).is_some());
    assert!(dimension_error(None, "custom", 256).is_none());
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
    model: String,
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
    let names = match encoder.installed_names().await {
        Ok(names) => names,
        Err(error) => {
            laravel::report(error);
            Vec::new()
        }
    };
    let data: Vec<_> = names
        .into_iter()
        .map(|name| {
            json!({
                "id": name, "object": "model", "owned_by": "semlar", "created": 0
            })
        })
        .collect();
    Json(json!({"object": "list", "data": data}))
}

pub(super) async fn embeddings(
    encoder: Inject<Encoder>,
    body: Bytes,
) -> laravel::Result<Response> {
    // Serde also accepts positional arrays for structs. This API requires an object.
    if body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Ok(invalid("expected a JSON object", None));
    }
    let request: EmbeddingsRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(error) => return Ok(invalid(error, None)),
    };
    let role = match parse_input_type(request.input_type.as_deref()) {
        Ok(role) => role,
        Err(response) => return Ok(response),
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
    let selected = match encoder.embedding_name(requested).await {
        Ok(kind) => kind,
        Err(err) => return Ok(invalid(err, Some("model"))),
    };

    // Built-in widths are fixed even when assets are unavailable. Registered
    // widths must come from the same immutable encoder that serves this request.
    if let Some(width) = crate::services::builtin_dimensions(&selected)
        && let Some(error) = dimension_error(request.dimensions, &selected, width)
    {
        return Ok(error);
    }

    let model = match encoder.load_named(&selected).await {
        Ok(model) => model,
        Err(err) => {
            laravel::report(err);
            return Ok(Json(json!({"error": {
                "message": super::unavailable_model(&selected), "type": "server_error",
                "param": "model", "code": "model_unavailable"
            }}))
            .with_status(503));
        }
    };
    if let Some(error) = dimension_error(request.dimensions, model.name(), model.dimensions()) {
        return Ok(error);
    }
    let identity = model.identity().to_owned();
    let response = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let encoded = model.encode_batch(&texts, role)?;
        let prompt_tokens = encoded.token_counts.iter().sum();
        let truncated = serde_json::to_string(&encoded.truncated_indices)?;
        let data = encoded
            .vectors
            .into_iter()
            .enumerate()
            .map(|(index, row)| {
                let embedding = match request.encoding_format {
                    Encoding::Float => Vector::Float(row),
                    Encoding::Base64 => {
                        let bytes: Vec<_> = row.into_iter().flat_map(f32::to_le_bytes).collect();
                        Vector::Base64(STANDARD.encode(bytes))
                    }
                };
                Entry {
                    object: "embedding",
                    index,
                    embedding,
                }
            })
            .collect();
        Ok((
            EmbeddingsResponse {
                object: "list",
                model: model.name().to_owned(),
                data,
                usage: Usage {
                    prompt_tokens,
                    total_tokens: prompt_tokens,
                },
            },
            truncated,
        ))
    })
    .await?;
    let response = response?;
    Ok(Json(response.0)
        .into_response()
        .with_header("x-semlar-model-identity", identity)
        .with_header("x-semlar-truncated-indices", response.1))
}
