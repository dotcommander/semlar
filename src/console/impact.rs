use crate::services::Encoder;
use laravel::{console::command, container::Inject};
use std::path::PathBuf;

/// Show indexed calls and tests that match a declaration's name.
#[command("impact")]
async fn impact(
    handle: String,
    /// Require the citation to belong to this indexed root.
    #[arg(long)]
    root: Option<PathBuf>,
    /// Maximum matching passages across all files.
    #[arg(long, default_value_t = 100)]
    limit: usize,
    #[arg(long)] json: bool,
    encoder: Inject<Encoder>,
) -> laravel::Result<()> {
    super::emit(
        &crate::impact::impact(encoder.indexed_name()?, &handle, root.as_deref(), limit).await?,
        json,
    )?;
    Ok(())
}
