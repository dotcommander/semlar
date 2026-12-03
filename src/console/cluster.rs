use crate::{PassageKind, services::Encoder};
use laravel::{console::command, container::Inject};
use std::path::PathBuf;

/// Group indexed passages by semantic similarity and show their citations.
#[command("cluster")]
async fn cluster(
    /// Registered source root to group.
    #[arg(long)]
    root: PathBuf,
    /// Include only these passage kinds. Repeat to combine.
    #[arg(long = "kind", value_enum)]
    kinds: Vec<PassageKind>,
    /// Minimum cosine similarity to the representative, from 0 to 1.
    #[arg(long, default_value_t = 0.75)]
    threshold: f64,
    /// Print machine-readable JSON.
    #[arg(long)]
    json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    let result = crate::cluster::cluster(encoder.indexed_name()?, &root, &kinds, threshold).await?;
    super::emit(&result, json)?;
    Ok(())
}
