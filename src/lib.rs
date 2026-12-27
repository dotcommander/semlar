//! Source extraction, local inference and cited retrieval for Semlar.
use anyhow::{Context, Result, bail, ensure};
use std::{env, path::PathBuf};
use unicode_general_category::{GeneralCategory, get_general_category};

macro_rules! fail {
    ($($message:tt)*) => { return Err(anyhow::anyhow!($($message)*).into()) };
}
pub(crate) use fail;

macro_rules! require {
    ($condition:expr, $($message:tt)*) => {
        if !$condition { $crate::fail!($($message)*); }
    };
}
pub(crate) use require;

pub mod analog;
mod app;
pub mod call_sites;
mod cluster;
mod config;
mod console;
pub mod evidence;
pub mod impact;
mod indexed_model;
pub use indexed_model::IndexedModel;
pub mod models;
mod routes;
mod services;
pub use app::configure;
mod passages;
mod ranked_search;
pub use ranked_search::RankExplanation;
pub mod refs;
pub mod registered_root;
pub mod relocate;
mod retrieval;
pub mod review_client;
// Preserve the library path used by existing patch-review callers.
pub use review_client::workflow as review_context;
mod search_engine;
mod search_model;
pub mod store;
pub mod trace;
pub use retrieval::{
    ContextResult, ContextSource, Hit, PassageKind, Ranking, SearchIndex, SearchOptions,
    SearchResult,
};
pub use search_model::{
    CODE_MODEL, EncodedBatch, RETRIEVAL_MODEL, Role, SearchModel, search_model_dir,
};

pub const MODEL: &str = "potion-base-32M";
pub const DIM: usize = 512;
pub const MAX_BATCH: usize = 256;

pub fn default_model_dir() -> Result<PathBuf> {
    let root = env::var_os("XDG_DATA_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .context("set XDG_DATA_HOME or set SEMLAR_MODEL_DIR")?;
    Ok(root.join("sem-rs/models").join(MODEL))
}

pub(crate) fn validate_batch(texts: &[String]) -> Result<()> {
    ensure!(
        !texts.is_empty(),
        "field \"texts\" must be a non-empty array of strings"
    );
    ensure!(
        texts.len() <= MAX_BATCH,
        "embed batch exceeds maximum count: maximum {MAX_BATCH}"
    );
    for (i, text) in texts.iter().enumerate() {
        ensure!(
            !text.trim_start().is_empty(),
            "embed batch item {i}: empty input"
        );
        if binary_text(text) {
            bail!("embed batch item {i}: binary content: content appears to be binary");
        }
    }
    Ok(())
}

fn binary_text(text: &str) -> bool {
    let mut total = 0;
    let mut nonprint = 0;
    for (byte, ch) in text.char_indices() {
        if byte + ch.len_utf8() > 4096 {
            break;
        }
        if matches!(ch, ' ' | '\n' | '\r' | '\t') {
            continue;
        }
        total += 1;
        if ch.is_ascii_graphic() {
            continue;
        }
        use GeneralCategory::*;
        if matches!(
            get_general_category(ch),
            Control
                | Format
                | PrivateUse
                | Surrogate
                | Unassigned
                | SpaceSeparator
                | LineSeparator
                | ParagraphSeparator
        ) {
            nonprint += 1;
        }
    }
    nonprint > total / 10
}

#[cfg(test)]
mod tokenizer_tests;
