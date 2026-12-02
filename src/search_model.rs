use crate::{DIM, Embedder, MODEL, default_model_dir};
use anyhow::{Context, Result, bail, ensure};
use model2vec_rs::model::StaticModel;
use std::{
    env, fs,
    path::{Path, PathBuf},
};

pub const CODE_MODEL: &str = "potion-code-16M-v2";

pub fn search_model_dir(name: &str) -> Result<PathBuf> {
    check_name(name)?;
    Ok(default_model_dir()?.with_file_name(name))
}

pub fn default_index_path(name: &str) -> Result<PathBuf> {
    check_name(name)?;
    let root = env::var_os("XDG_CACHE_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .context("set XDG_CACHE_HOME or specify --db")?;
    Ok(root.join("sem-rs").join(format!("{name}.sqlite3")))
}

fn check_name(name: &str) -> Result<()> {
    ensure!(
        matches!(name, MODEL | CODE_MODEL),
        "unsupported search model {name:?}"
    );
    Ok(())
}

/// One immutable encoder shared by indexing and retrieval. Identity includes the
/// exact asset bytes and the encoding conventions used to make vectors.
pub struct SearchModel {
    model: StaticModel,
    base: bool,
    identity: String,
}

impl SearchModel {
    pub fn load(name: &str, dir: &Path) -> Result<Self> {
        check_name(name)?;
        let read = |asset: &str| {
            fs::read(dir.join(asset)).with_context(|| {
                format!(
                    "reading {} (run scripts/setup-model --model {name} or supply --model-dir)",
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
        let base = name == MODEL;
        let model = if base {
            Embedder::from_assets(&tokenizer, &weights, &config)?.0
        } else {
            StaticModel::from_bytes(tokenizer, weights, config, Some(true))?
        };
        let expected = if base { DIM } else { 256 };
        ensure!(
            model.dim() == expected,
            "expected {expected} dimensions for {name}"
        );
        let identity = format!("{name}/encoding-v1/{}", digest.finalize().to_hex());
        Ok(Self {
            model,
            base,
            identity,
        })
    }

    pub fn identity(&self) -> &str {
        &self.identity
    }

    /// Content tokens before truncation or framing, using the active tokenizer.
    pub fn tokens(&self, text: &str) -> Result<usize> {
        if self.base {
            Ok(self
                .model
                .wordpiece_framed_ids(text, 2, 3, usize::MAX)?
                .len()
                - 2)
        } else {
            Ok(self.model.native_wordpiece_ids(text)?.len())
        }
    }

    pub fn embed(&self, text: &str) -> Result<Vec<f32>> {
        if text.trim_start().is_empty() {
            bail!("cannot embed empty text");
        }
        if self.base {
            self.model.encode_wordpiece_framed(text, 2, 3, 256)
        } else {
            self.model.encode_native_wordpiece(text, 256)
        }
    }
}
