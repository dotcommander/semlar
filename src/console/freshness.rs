//! Explicit query refreshes complete before the caller opens its evidence snapshot.
use crate::{registered_root, services::Encoder, store};
use laravel::Result;
use serde::Serialize;
use std::{path::Path, time::Instant};

#[derive(Debug, Serialize)]
pub(crate) struct Refreshed {
    pub root: String,
    pub generation: String,
    pub changed_files: usize,
    pub deleted_files: usize,
    pub new_embeddings: usize,
    pub reused_embeddings: usize,
    pub elapsed_ms: u128,
}

pub(crate) async fn refresh(encoder: &Encoder, root: Option<&str>) -> Result<Refreshed> {
    let name = encoder.indexed_name()?;
    let root = root.ok_or_else(|| {
        anyhow::anyhow!(
            "refresh requires a registered root; run semlar index . first or pass --root PATH"
        )
    })?;
    let status = registered_root::status(name, Path::new(root)).await?;
    crate::require!(
        status.registered,
        "refresh requires a registered root; run semlar index . first or pass --root PATH"
    );
    let model = encoder.load_indexed().await?;
    refresh_root(&model, &status).await
}

pub(crate) async fn refresh_root(
    model: &crate::SearchModel,
    status: &registered_root::Snapshot,
) -> Result<Refreshed> {
    let started = Instant::now();
    crate::require!(
        status.registered,
        "root is no longer registered; run semlar index to register it again"
    );
    let (stats, generation) = store::refresh_existing_root(&status.root, model).await?;
    Ok(Refreshed {
        root: status.root.clone(),
        generation,
        changed_files: stats.changed_files,
        deleted_files: stats.deleted_files,
        new_embeddings: stats.new_embeddings,
        reused_embeddings: stats.reused_embeddings,
        elapsed_ms: started.elapsed().as_millis(),
    })
}
