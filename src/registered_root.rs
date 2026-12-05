//! Resolve a selected root within the same snapshot as its evidence.
mod scope;
use anyhow::Context;
use laravel::{Result, db::AnyTransaction};
pub(crate) use scope::{ResolvedScope, Scoped, resolve_scope};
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

/// Read only admission flags for watch filtering; avoid counting indexed rows
/// during excluded filesystem churn. Watch roots are already canonical.
pub(crate) async fn admission(model: &str, root: &Path) -> Result<Option<(bool, bool)>> {
    let row = laravel::db::default_connection()?
        .query("SELECT notes_only,include_ignored FROM roots WHERE model=$1 AND path=$2")
        .bind(model)
        .bind(root.to_str().context("root must be valid UTF-8")?)
        .select_one()
        .await?;
    row.map(|row| Ok((row.try_get("notes_only")?, row.try_get("include_ignored")?)))
        .transpose()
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

/// Compare committed source hashes with eligible working files without loading a model.
#[derive(Debug, serde::Serialize)]
pub struct Freshness {
    #[serde(flatten)]
    pub snapshot: Snapshot,
    pub fresh: bool,
    pub changed_files: usize,
    pub new_files: usize,
    pub deleted_files: usize,
    pub sample_paths: Vec<String>,
}

pub async fn check_freshness(model: &str, root: &Path) -> Result<Freshness> {
    check_freshness_with_walk(model, root, crate::store::disk_hashes).await
}

async fn check_freshness_with_walk(
    model: &str,
    root: &Path,
    walk: impl FnOnce(&Path, bool, bool) -> Result<std::collections::BTreeMap<String, String>>
    + Send
    + 'static,
) -> Result<Freshness> {
    let mut tx = crate::evidence::snapshot().await?;
    let snapshot = status_in(&mut tx, model, root).await?;
    let mut result = Freshness {
        snapshot,
        fresh: false,
        changed_files: 0,
        new_files: 0,
        deleted_files: 0,
        sample_paths: Vec::new(),
    };
    if !result.snapshot.registered {
        tx.commit().await?;
        return Ok(result);
    }
    let mut remaining = std::collections::BTreeMap::new();
    for row in tx
        .query("SELECT path,hash FROM files WHERE model=$1 AND root=$2")
        .bind(model)
        .bind(&result.snapshot.root)
        .select()
        .await?
    {
        remaining.insert(
            row.try_get::<String>("path")?,
            row.try_get::<String>("hash")?,
        );
    }
    // The captured settings and hashes name this generation even if a refresh
    // commits during the walk. Release the connection before touching the tree.
    tx.commit().await?;
    let root = PathBuf::from(&result.snapshot.root);
    let notes_only = result.snapshot.notes_only;
    let include_ignored = result.snapshot.include_ignored;
    let disk = tokio::task::spawn_blocking(move || walk(&root, notes_only, include_ignored))
        .await
        .context("freshness walk failed")??;
    let mut changed = std::collections::BTreeSet::new();
    for (path, hash) in disk {
        match remaining.remove(&path) {
            Some(previous) if previous == hash => continue,
            Some(_) => result.changed_files += 1,
            None => result.new_files += 1,
        }
        changed.insert(path);
    }
    result.deleted_files = remaining.len();
    changed.extend(remaining.into_keys());
    result.sample_paths = changed
        .into_iter()
        .take(25)
        .map(|path| {
            Path::new(&path)
                .strip_prefix(&result.snapshot.root)
                .unwrap_or(Path::new(&path))
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    result.fresh = result.changed_files + result.new_files + result.deleted_files == 0;
    Ok(result)
}

#[cfg(test)]
mod freshness_tests {
    use super::*;
    use laravel::{config::database::ConnectionConfig, db};
    use std::{collections::BTreeMap, time::Duration};

    /// Use a disposable migrated database; no encoder or model is loaded.
    #[tokio::test]
    #[ignore = "requires SEMLAR_TEST_FRESHNESS_URL pointing to a disposable migrated PostgreSQL database"]
    async fn paused_walk_releases_connection_and_retains_captured_generation() -> anyhow::Result<()>
    {
        let url = std::env::var("SEMLAR_TEST_FRESHNESS_URL")?;
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let path = root.join("work.md");
        std::fs::write(&path, "# Current\n")?;
        let app = crate::configure()
            .with_config(move |config, _| {
                let mut connection = ConnectionConfig::new(url);
                connection.max_connections = 1;
                config.database.default = "freshness".into();
                config.database.add_connection("freshness", connection);
            })
            .create();
        app.scope(async || -> Result<()> {
            let root_text = root.to_str().unwrap();
            let path_text = path.to_str().unwrap();
            db::default_connection()?.query("INSERT INTO roots(model,path,generation,notes_only,include_ignored) VALUES($1,$2,'captured',true,true)")
                .bind(crate::MODEL).bind(root_text).statement().await?;
            db::default_connection()?.query("INSERT INTO files(model,path,root,hash) VALUES($1,$2,$3,'old')")
                .bind(crate::MODEL).bind(path_text).bind(root_text).statement().await?;
            let (started, waiting) = tokio::sync::oneshot::channel();
            let (release, released) = std::sync::mpsc::channel();
            let walk_path = path_text.to_owned();
            let expected_root = root.clone();
            let freshness = check_freshness_with_walk(crate::MODEL, &root, move |root, notes, ignored| {
                assert_eq!(root, expected_root);
                assert!(notes && ignored, "walk must use captured admission");
                let _ = started.send(());
                released.recv_timeout(Duration::from_secs(10)).unwrap();
                Ok(BTreeMap::from([(walk_path, "current".to_owned())]))
            });
            tokio::pin!(freshness);
            tokio::select! {
                result = &mut freshness => panic!("walk ended before release: {result:?}"),
                started = waiting => started.unwrap(),
            }
            // With a one-connection pool, this cannot finish if freshness still
            // owns its snapshot connection. It also publishes a newer generation.
            let update = tokio::time::timeout(Duration::from_secs(2), async {
                let mut tx = db::begin().await?;
                tx.query("UPDATE roots SET generation='newer',notes_only=false,include_ignored=false WHERE model=$1 AND path=$2")
                    .bind(crate::MODEL).bind(root_text).statement().await?;
                tx.query("UPDATE files SET hash='current' WHERE model=$1 AND root=$2")
                    .bind(crate::MODEL).bind(root_text).statement().await?;
                tx.commit().await
            }).await;
            // Always unblock the worker, including when the connection assertion fails.
            release.send(()).unwrap();
            let result = freshness.await?;
            assert!(update.is_ok(), "paused walk retained the only database connection");
            update.unwrap()?;
            assert_eq!(result.snapshot.generation, "captured");
            assert!(result.snapshot.notes_only && result.snapshot.include_ignored);
            assert_eq!(result.changed_files, 1);
            assert!(!result.fresh);
            db::default_connection()?.query("DELETE FROM files WHERE model=$1 AND root=$2")
                .bind(crate::MODEL).bind(root_text).statement().await?;
            db::default_connection()?.query("DELETE FROM roots WHERE model=$1 AND path=$2")
                .bind(crate::MODEL).bind(root_text).statement().await?;
            Ok(())
        }).await.map_err(|error| anyhow::anyhow!("{error}"))
    }
}
