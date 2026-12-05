use crate::{DIM, Embedder, MODEL, default_model_dir};
use anyhow::{Context, Result, bail, ensure};
use model2vec_rs::model::StaticModel;
use rayon::prelude::*;
use std::{
    fs,
    path::{Path, PathBuf},
};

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
    model: StaticModel,
    kind: ModelKind,
    identity: String,
}

impl SearchModel {
    pub fn load(name: &str, dir: &Path) -> Result<Self> {
        let kind = ModelKind::parse(name)?;
        let read = |asset: &str| {
            fs::read(dir.join(asset)).with_context(|| {
                format!(
                    "reading {} (run semlar model install --model {name} or set SEMLAR_MODEL_DIR)",
                    dir.join(asset).display()
                )
            })
        };
        let tokenizer = read("tokenizer.json")?;
        let config = read("config.json")?;
        let weights = read("model.safetensors")?;
        let mut digest = blake3::Hasher::new();
        for asset in [&tokenizer, &config, &weights] {
            digest.update(&(asset.len() as u64).to_le_bytes());
            digest.update(asset);
        }
        let asset_digest = digest.finalize().to_hex();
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
            Embedder::from_assets(&tokenizer, &weights, &config)?.0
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
            kind,
            identity,
        })
    }

    pub fn name(&self) -> &'static str {
        self.kind.name()
    }

    pub fn identity(&self) -> &str {
        &self.identity
    }

    /// Content tokens before truncation or framing, using the active tokenizer.
    pub fn tokens(&self, text: &str) -> Result<usize> {
        if self.kind == ModelKind::Base {
            Ok(self
                .model
                .wordpiece_framed_ids(text, 2, 3, usize::MAX)?
                .len()
                - 2)
        } else {
            Ok(self.model.native_wordpiece_ids(text)?.len())
        }
    }

    pub(crate) fn independent_section(&self, text: &str) -> bool {
        self.model
            .independent_section(text, self.kind == ModelKind::Base)
    }

    pub fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        ordered_batch(texts, |text| self.embed(text))
    }

    pub fn embed(&self, text: &str) -> Result<Vec<f32>> {
        if text.trim_start().is_empty() {
            bail!("cannot embed empty text");
        }
        match self.kind {
            ModelKind::Base => self.model.encode_wordpiece_framed(text, 2, 3, 256),
            ModelKind::Code => self.model.encode_native_wordpiece(text, 256),
            ModelKind::Retrieval => Ok(self.model.encode_single(text)),
        }
    }
}

/// Indexed parallel iteration keeps the input order. Short requests avoid
/// scheduling overhead, and concurrent batches share Rayon's process-wide pool.
pub(crate) fn ordered_batch(
    texts: &[String],
    encode: impl Fn(&str) -> Result<Vec<f32>> + Sync,
) -> Result<Vec<Vec<f32>>> {
    if texts.len() < 8 {
        return texts.iter().map(|text| encode(text)).collect();
    }
    texts
        .par_iter()
        .with_min_len(4)
        .map(|text| encode(text))
        .collect()
}
