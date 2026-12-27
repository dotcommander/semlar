use crate::{DIM, MODEL, default_model_dir};
use anyhow::{Context, Result, bail, ensure};
use model2vec_rs::model::StaticModel;
use rayon::prelude::*;
use std::{
    fs,
    path::{Path, PathBuf},
};

mod registry;
pub use registry::{
    embedding_model_dir, register_model, registered_model, registered_models, validate_embedding_id,
};
pub(crate) use registry::{read_assets, remove_bundle};

/// Keep the pinned base tokenizer compatible with sugarme v0.3.0.
pub(crate) fn base_tokenizer_bytes(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut tokenizer: serde_json::Value = serde_json::from_slice(bytes)?;
    tokenizer["normalizer"]["strip_accents"] = false.into();
    Ok(serde_json::to_vec(&tokenizer)?)
}

#[derive(Clone, Copy, Debug)]
pub enum Role {
    Query,
    Document,
}

pub struct EncodedBatch {
    pub vectors: Vec<Vec<f32>>,
    pub token_counts: Vec<usize>,
    pub truncated_indices: Vec<usize>,
}

pub(crate) fn tokenizer_name(name: &str) -> String {
    format!("{name}/wordpiece")
}

pub const CODE_MODEL: &str = "potion-code-16M-v2";
pub const RETRIEVAL_MODEL: &str = "potion-retrieval-32M";

// Length-prefixed BLAKE3 of the three installer-pinned retrieval assets in load order.
// Base and retrieval have identical tokenizer/config files and the same vector width.
const RETRIEVAL_ASSET_DIGEST: &str =
    "ba4a1c1f666e3055325d15ae2636509f45067d0e99595364477a0171bc258898";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModelKind {
    Base,
    Code,
    Retrieval,
}

impl ModelKind {
    pub(crate) const ALL: [Self; 3] = [Self::Base, Self::Code, Self::Retrieval];

    pub fn parse(name: &str) -> Result<Self> {
        match name {
            MODEL => Ok(Self::Base),
            CODE_MODEL => Ok(Self::Code),
            RETRIEVAL_MODEL => Ok(Self::Retrieval),
            _ => bail!("unsupported embedding model {name:?}"),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Base => MODEL,
            Self::Code => CODE_MODEL,
            Self::Retrieval => RETRIEVAL_MODEL,
        }
    }

    pub fn dimensions(self) -> usize {
        match self {
            Self::Base | Self::Retrieval => DIM,
            Self::Code => 256,
        }
    }
}

pub fn search_model_dir(name: &str) -> Result<PathBuf> {
    ModelKind::parse(name)?;
    Ok(default_model_dir()?.with_file_name(name))
}

/// One immutable encoder shared by indexing and retrieval. Identity includes the
/// exact asset bytes and the encoding conventions used to make vectors.
#[derive(Clone)]
pub struct SearchModel {
    encoder: NativeEncoder,
}

impl SearchModel {
    pub fn load(name: &str, dir: &Path) -> Result<Self> {
        Ok(Self {
            encoder: NativeEncoder::load(name, dir)?,
        })
    }

    pub fn load_embedding(name: &str, dir: &Path) -> Result<Self> {
        Ok(Self {
            encoder: NativeEncoder::load_embedding(name, dir)?,
        })
    }

    pub fn name(&self) -> &str {
        self.encoder.name()
    }

    pub fn identity(&self) -> &str {
        self.encoder.identity()
    }

    pub fn dimensions(&self) -> usize {
        self.encoder.dimensions()
    }

    pub fn token_limit(&self) -> Option<usize> {
        self.encoder.token_limit()
    }

    pub fn tokens(&self, text: &str) -> Result<usize> {
        self.encoder.tokens(text)
    }

    pub(crate) fn independent_section(&self, text: &str) -> bool {
        self.encoder.independent_section(text)
    }

    pub fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        Ok(self.encode_batch(texts, Role::Document)?.vectors)
    }

    pub fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let mut vectors = self.embed_batch(&[text.to_owned()])?;
        Ok(vectors.remove(0))
    }

    pub fn encode_batch(&self, texts: &[String], role: Role) -> Result<EncodedBatch> {
        self.encoder.encode_batch(texts, role)
    }

    pub(crate) fn passage_tokens(&self, text: &str) -> Result<usize> {
        self.tokens(text)
    }

    #[cfg(test)]
    pub(crate) fn wordpiece_framed_ids(
        &self,
        text: &str,
        cls: u32,
        sep: u32,
        max_length: usize,
    ) -> Result<Vec<u32>> {
        self.encoder
            .model
            .wordpiece_framed_ids(text, cls, sep, max_length)
    }
}

#[derive(Clone)]
struct NativeEncoder {
    model: StaticModel,
    kind: Option<ModelKind>,
    name: String,
    identity: String,
    query_prefix: String,
    document_prefix: String,
}

impl NativeEncoder {
    pub fn load(name: &str, dir: &Path) -> Result<Self> {
        let kind = ModelKind::parse(name)?;
        let assets = read_assets(dir).with_context(|| {
            format!(
                "loading {} (run semlar model install --model {name} or set SEMLAR_MODEL_DIR)",
                dir.display()
            )
        })?;
        let asset_digest = registry::digest_assets(&assets);
        let [tokenizer, config, weights] = assets;
        if kind == ModelKind::Retrieval {
            ensure!(
                asset_digest.as_str() == RETRIEVAL_ASSET_DIGEST,
                "expected pinned {RETRIEVAL_MODEL} assets in {}",
                dir.display()
            );
        } else {
            ensure!(
                asset_digest.as_str() != RETRIEVAL_ASSET_DIGEST,
                "{name} cannot use {RETRIEVAL_MODEL} assets in {}",
                dir.display()
            );
        }
        let model = if kind == ModelKind::Base {
            StaticModel::from_bytes(base_tokenizer_bytes(&tokenizer)?, &weights, &config, Some(true))?
                .retain_unknown_row()?
        } else {
            StaticModel::from_bytes(tokenizer, weights, config, Some(true))?
        };
        let expected = kind.dimensions();
        ensure!(
            model.dim() == expected,
            "expected {expected} dimensions for {name}"
        );
        let identity = format!("{name}/encoding-v1/{asset_digest}");
        Ok(Self {
            model,
            kind: Some(kind),
            name: name.to_owned(),
            identity,
            query_prefix: String::new(),
            document_prefix: String::new(),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn dimensions(&self) -> usize {
        self.model.dim()
    }

    pub fn token_limit(&self) -> Option<usize> {
        match self.kind {
            Some(ModelKind::Base | ModelKind::Code) => Some(256),
            _ => self.model.max_length(),
        }
    }

    pub fn load_embedding(name: &str, dir: &Path) -> Result<Self> {
        if ModelKind::parse(name).is_ok() {
            return Self::load(name, dir);
        }
        let metadata = registered_model(name)?;
        let assets = registry::read_assets(dir)?;
        let digest = registry::digest_assets(&assets);
        ensure!(
            digest == metadata.asset_digest,
            "registered model assets changed; register {name} again after repairing the source"
        );
        let identity = registry::custom_identity(
            name,
            &digest,
            &metadata.query_prefix,
            &metadata.document_prefix,
        );
        ensure!(
            identity == metadata.identity,
            "registered role settings changed; register {name} again"
        );
        let model = StaticModel::from_bytes(&assets[0], &assets[2], &assets[1], None)?;
        ensure!(
            model.dim() == metadata.dimensions && model.max_length() == metadata.token_limit,
            "registered model metadata does not match its assets"
        );
        Ok(Self {
            model,
            kind: None,
            name: name.to_owned(),
            identity,
            query_prefix: metadata.query_prefix,
            document_prefix: metadata.document_prefix,
        })
    }

    pub fn identity(&self) -> &str {
        &self.identity
    }

    /// Content tokens before truncation or framing, using the active tokenizer.
    pub fn tokens(&self, text: &str) -> Result<usize> {
        if self.kind == Some(ModelKind::Base) {
            Ok(self
                .model
                .wordpiece_framed_ids(text, 2, 3, usize::MAX)?
                .len()
                - 2)
        } else {
            Ok(self.model.token_ids(text)?.len())
        }
    }

    pub(crate) fn independent_section(&self, text: &str) -> bool {
        self.model
            .independent_section(text, self.kind == Some(ModelKind::Base))
    }

    pub fn encode_batch(&self, texts: &[String], role: Role) -> Result<EncodedBatch> {
        crate::validate_batch(texts)?;
        let rows: Vec<_> = if texts.len() < 8 {
            texts
                .iter()
                .map(|text| self.encode_input(text, role))
                .collect::<Result<_>>()?
        } else {
            texts
                .par_iter()
                .with_min_len(4)
                .map(|text| self.encode_input(text, role))
                .collect::<Result<_>>()?
        };
        let mut batch = EncodedBatch {
            vectors: Vec::with_capacity(rows.len()),
            token_counts: Vec::with_capacity(rows.len()),
            truncated_indices: Vec::new(),
        };
        for (index, (vector, count, truncated)) in rows.into_iter().enumerate() {
            batch.vectors.push(vector);
            batch.token_counts.push(count);
            if truncated {
                batch.truncated_indices.push(index);
            }
        }
        Ok(batch)
    }

    fn encode_input(&self, text: &str, role: Role) -> Result<(Vec<f32>, usize, bool)> {
        ensure!(!text.trim_start().is_empty(), "cannot embed empty text");
        let prefix = match role {
            Role::Query => &self.query_prefix,
            Role::Document => &self.document_prefix,
        };
        let prepared;
        let text = if prefix.is_empty() {
            text
        } else {
            prepared = format!("{prefix}{text}");
            &prepared
        };
        let encoded = match self.kind {
            Some(ModelKind::Base) => {
                self.model
                    .encode_counted(text, Some((2, 3)), Some(256), false)
            }
            Some(ModelKind::Code) => self.model.encode_counted(text, None, Some(256), false),
            Some(ModelKind::Retrieval) => {
                self.model
                    .encode_counted(text, None, self.model.max_length(), true)
            }
            None => self
                .model
                .encode_counted(text, None, self.model.max_length(), false),
        }?;
        ensure!(
            encoded.0.iter().all(|value| value.is_finite()),
            "model produced nonfinite values"
        );
        Ok(encoded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validation_tokenizer() -> tokenizers::Tokenizer {
        tokenizers::Tokenizer::from_bytes(br###"{"version":"1.0","truncation":null,"padding":null,"added_tokens":[],"normalizer":null,"pre_tokenizer":{"type":"Whitespace"},"post_processor":null,"decoder":null,"model":{"type":"WordPiece","unk_token":"[UNK]","continuing_subword_prefix":"##","max_input_chars_per_word":100,"vocab":{"[UNK]":0,"hello":1}}}"###).unwrap()
    }

    #[test]
    fn nonfinite_rows_and_weights_are_rejected_before_encoding() {
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let error = StaticModel::from_owned(
                validation_tokenizer(),
                vec![0.0, 0.0, 0.0, value],
                2,
                2,
                false,
                None,
                None,
            )
            .unwrap_err();
            assert!(error.to_string().contains("embeddings contain nonfinite"));
            let error = StaticModel::from_owned(
                validation_tokenizer(),
                vec![0.0; 4],
                2,
                2,
                false,
                Some(vec![1.0, value]),
                None,
            )
            .unwrap_err();
            assert!(error.to_string().contains("weights contain nonfinite"));
        }
    }

    #[test]
    fn overflowed_embedding_output_is_rejected() {
        let model = SearchModel {
            encoder: NativeEncoder {
                model: StaticModel::from_owned(
                    validation_tokenizer(),
                    vec![0.0, f32::MAX],
                    2,
                    1,
                    false,
                    None,
                    None,
                )
                .unwrap(),
                kind: None,
                name: "overflow".to_owned(),
                identity: "overflow".to_owned(),
                query_prefix: String::new(),
                document_prefix: String::new(),
            },
        };
        for role in [Role::Query, Role::Document] {
            let error = model
                .encode_batch(&["hello hello".to_owned()], role)
                .err()
                .expect("overflow must fail before serialization or ranking");
            assert!(error.to_string().contains("nonfinite"));
        }
    }

    #[test]
    #[ignore = "requires all three pinned model installations"]
    fn counted_pinned_embeddings_preserve_legacy_policy() {
        let cases = [
            "short text".to_owned(),
            "École 東京\u{000b}Word [MASK] Straße".to_owned(),
            "hello ".repeat(254),
            "hello ".repeat(255),
            "hello ".repeat(256),
            "hello ".repeat(257),
            "abcdefghij".repeat(600),
            "hello [SEP] 東京\u{000b}Word [MASK] ".repeat(200),
            format!("{}[SEP] late [MASK]", "hello ".repeat(270)),
        ];
        for kind in ModelKind::ALL {
            let model =
                SearchModel::load(kind.name(), &search_model_dir(kind.name()).unwrap()).unwrap();
            let native = &model.encoder;
            let batch = model.encode_batch(&cases, Role::Document).unwrap();
            for (index, text) in cases.iter().enumerate() {
                let legacy = match kind {
                    ModelKind::Base => native
                        .model
                        .encode_wordpiece_framed(text, 2, 3, 256)
                        .unwrap(),
                    ModelKind::Code => native.model.encode_native_wordpiece(text, 256).unwrap(),
                    ModelKind::Retrieval => native.model.encode_single(text),
                };
                assert_eq!(
                    batch.vectors[index]
                        .iter()
                        .map(|value| value.to_bits())
                        .collect::<Vec<_>>(),
                    legacy
                        .iter()
                        .map(|value| value.to_bits())
                        .collect::<Vec<_>>(),
                    "{} input {index}",
                    kind.name()
                );
                assert_eq!(
                    batch.token_counts[index],
                    model.tokens(text).unwrap(),
                    "{} input {index}",
                    kind.name()
                );
            }
            assert_eq!(
                model.encode_batch(&cases, Role::Query).unwrap().vectors,
                batch.vectors
            );
        }
    }

    #[test]
    fn custom_identity_covers_role_settings_and_assets() {
        let identity = registry::custom_identity("custom", "assets", "query: ", "document: ");
        assert_ne!(
            identity,
            registry::custom_identity("custom", "changed", "query: ", "document: ")
        );
        assert_ne!(
            identity,
            registry::custom_identity("custom", "assets", "different", "document: ")
        );
        assert_ne!(
            identity,
            registry::custom_identity("custom", "assets", "query: ", "different")
        );
    }
}
