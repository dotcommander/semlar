//! Resolve a selected root within the same snapshot as its evidence.
use anyhow::Context;
use laravel::{Result, db::AnyTransaction};
use std::path::{Path, PathBuf};

/// Select the deepest registered ancestor using canonical, whole path components.
pub(crate) async fn nearest_ancestor(model: &str, cwd: &Path) -> Result<Option<PathBuf>> {
    let cwd = cwd.canonicalize().context("resolving current checkout")?;
    let mut tx = crate::evidence::snapshot().await?;
    let roots = tx
        .query("SELECT path FROM roots WHERE model=$1")
        .bind(model)
        .select()
        .await?;
    let mut nearest = None;
    for row in roots {
        let root = PathBuf::from(row.try_get::<String>("path")?);
        if cwd.starts_with(&root)
            && nearest.as_ref().is_none_or(|previous: &PathBuf| {
                root.components().count() > previous.components().count()
            })
        {
            nearest = Some(root);
        }
    }
    tx.commit().await?;
    Ok(nearest)
}

#[derive(Debug, Clone, serde::Serialize, laravel::db::FromRow)]
pub struct Snapshot {
    pub root: String,
    pub registered: bool,
    pub generation: String,
    pub model: String,
    pub model_identity: String,
    pub dimensions: i64,
    pub chunker_version: String,
    pub notes_only: bool,
    pub include_ignored: bool,
    pub files: i64,
    pub passages: i64,
}

pub(crate) async fn status_in(
    tx: &mut AnyTransaction<'_>,
    model: &str,
    root: &Path,
) -> Result<Snapshot> {
    let requested = root.to_str().context("root must be valid UTF-8")?;
    let resolved = if contains(tx, model, requested).await? {
        requested.to_owned()
    } else {
        root.canonicalize()
            .unwrap_or_else(|_| root.to_owned())
            .to_str()
            .context("root must be valid UTF-8")?
            .to_owned()
    };
    let table = crate::store::passage_table(model)?;
    let dimensions = if model == crate::MODEL {
        512_i64
    } else {
        256_i64
    };
    let sql = format!(
        "SELECT path AS root,true AS registered,generation,model,model_identity,$3::bigint AS dimensions,chunker_version,notes_only,include_ignored,(SELECT count(*) FROM files WHERE model=$1 AND root=$2) AS files,(SELECT count(*) FROM {table} WHERE root=$2) AS passages FROM roots WHERE model=$1 AND path=$2"
    );
    let row = tx
        .query(laravel::db::sqlx::AssertSqlSafe(sql))
        .bind(model)
        .bind(&resolved)
        .bind(dimensions)
        .select_one_as::<Snapshot>()
        .await?;
    Ok(row.unwrap_or(Snapshot {
        root: resolved,
        registered: false,
        generation: String::new(),
        model: model.to_owned(),
        model_identity: String::new(),
        dimensions,
        chunker_version: String::new(),
        notes_only: false,
        include_ignored: false,
        files: 0,
        passages: 0,
    }))
}

pub async fn status(model: &str, root: &Path) -> Result<Snapshot> {
    let mut tx = crate::evidence::snapshot().await?;
    let status = status_in(&mut tx, model, root).await?;
    tx.commit().await?;
    Ok(status)
}

pub(crate) async fn contains(tx: &mut AnyTransaction<'_>, model: &str, path: &str) -> Result<bool> {
    Ok(tx
        .query("SELECT path FROM roots WHERE model=$1 AND path=$2")
        .bind(model)
        .bind(path)
        .select_one()
        .await?
        .is_some())
}

pub(crate) async fn resolve(
    tx: &mut AnyTransaction<'_>,
    model: &str,
    root: &Path,
) -> Result<String> {
    let requested = root.to_str().context("root must be valid UTF-8")?;
    if contains(tx, model, requested).await? {
        return Ok(requested.to_owned());
    }
    let canonical = root
        .canonicalize()
        .with_context(|| format!("root is not registered: {requested}"))?;
    let canonical = canonical.to_str().context("root must be valid UTF-8")?;
    crate::require!(
        contains(tx, model, canonical).await?,
        "root is not registered: {requested}"
    );
    Ok(canonical.to_owned())
}
