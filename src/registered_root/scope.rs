//! Choose the same indexed scope for interactive, batch and JSON queries.
use laravel::Result;
use std::path::{Path, PathBuf};

#[derive(serde::Serialize)]
pub(crate) struct Scoped<T> {
    pub scope: &'static str,
    #[serde(flatten)]
    pub result: T,
}

pub(crate) enum ResolvedScope {
    Explicit(PathBuf),
    Nearest(PathBuf),
    All,
}

impl ResolvedScope {
    pub(crate) fn path(&self) -> Option<&Path> {
        match self {
            Self::Explicit(path) | Self::Nearest(path) => Some(path),
            Self::All => None,
        }
    }

    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Explicit(_) => "explicit_root",
            Self::Nearest(_) => "nearest_root",
            Self::All => "all_roots",
        }
    }
}

pub(crate) async fn resolve_scope(
    model: &str,
    root: Option<&Path>,
    all: bool,
    strict: bool,
) -> Result<ResolvedScope> {
    if let Some(path) = root {
        let mut tx = crate::evidence::snapshot().await?;
        let registered = super::resolve(&mut tx, model, path).await?;
        tx.commit().await?;
        return Ok(ResolvedScope::Explicit(registered.into()));
    }
    if all || (!strict && crate::config::user::default_scope()? == "all") {
        return Ok(ResolvedScope::All);
    }
    if let Some(path) = super::nearest_ancestor(model, &std::env::current_dir()?).await? {
        return Ok(ResolvedScope::Nearest(path));
    }
    crate::require!(
        !strict,
        "current directory is not inside a registered root; pass --root PATH or --all-roots"
    );
    Ok(ResolvedScope::All)
}
