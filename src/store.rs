//! Atomic PostgreSQL index generations. Search synchronization joins the refresh transaction.
use crate::{
    CODE_MODEL, MODEL, SearchModel,
    models::{
        BasePassage, CallRelationship, CodePassage, IndexMetadata, RetiredCitation, SourceFile,
        SourceRoot,
    },
    passages,
};
use anyhow::Context;
use ignore::WalkBuilder;
use laravel::Result;
use laravel::db::{AnyQuery, sqlx::AssertSqlSafe};
use laravel::model::row;
use laravel::{db, search};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
};

pub(crate) mod source_files;

pub const CHUNK_VERSION: &str = "passages-v6";
// Heading metadata does not change the encoder input or invalidate cached vectors.
const EMBEDDING_CACHE_VERSION: &str = "passages-v3";
pub const HISTORY_LIMIT: usize = 10_000;
const UNCHANGED_PATH_BATCH: usize = 256;
const STRUCTURE_BATCH: usize = 512;

#[derive(Clone, Copy)]
enum RefreshMode {
    Current,
    MetadataBackfill,
    Rebuild,
}

#[derive(Debug, Default, Serialize)]
pub struct RefreshStats {
    #[serde(skip)]
    pub(crate) refreshed_paths: Vec<String>,
    pub roots: usize,
    pub files: usize,
    pub unchanged_files: usize,
    pub changed_files: usize,
    pub skipped_files: usize,
    pub deleted_files: usize,
    pub passages: usize,
    pub new_embeddings: usize,
    pub reused_embeddings: usize,
    pub total_files: usize,
    pub total_passages: usize,
    pub model_identity: String,
}

#[derive(Debug, Default, Serialize)]
pub struct ForgetStats {
    pub root: String,
    pub roots: usize,
    pub files: usize,
    pub passages: usize,
}

/// Fields that must agree before a refreshed passage can retain its citation.
#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct PassageIdentity {
    content_hash: String,
    symbol: String,
    kind: String,
    signature: String,
    start_line: i64,
    end_line: i64,
    declaration_line: i64,
}

#[derive(laravel::db::FromRow)]
struct StoredPassage {
    id: i64,
    path: String,
    root: String,
    symbol: String,
    kind: String,
    start_line: i64,
    end_line: i64,
    text: String,
    content_hash: String,
    signature: String,
    declaration_line: i64,
}

impl StoredPassage {
    fn identity(&self) -> PassageIdentity {
        PassageIdentity {
            content_hash: self.content_hash.clone(),
            symbol: self.symbol.clone(),
            kind: self.kind.clone(),
            signature: self.signature.clone(),
            start_line: self.start_line,
            end_line: self.end_line,
            declaration_line: self.declaration_line,
        }
    }
}

async fn stored_passages(table: &str, path: &str) -> Result<Vec<StoredPassage>> {
    query(format!("SELECT id,path,root,symbol,kind,start_line,end_line,text,content_hash,signature,declaration_line FROM {table} WHERE path=$1 ORDER BY id"))?
        .bind(path).select_as::<StoredPassage>().await
}

pub fn passage_table(model: &str) -> Result<&'static str> {
    match model {
        MODEL => Ok("base_passages"),
        CODE_MODEL => Ok("code_passages"),
        _ => crate::fail!("unsupported search model {model:?}"),
    }
}

/// SQL may contain only framework-owned identifiers. Bind all external values.
fn query(sql: String) -> Result<AnyQuery<'static>> {
    Ok(db::default_connection()?.query(AssertSqlSafe(sql)))
}

pub async fn metadata(model: &str, key: &str) -> Result<Option<String>> {
    Ok(IndexMetadata::query()
        .filter(IndexMetadata::model.eq(model))
        .filter(IndexMetadata::key.eq(key))
        .value(IndexMetadata::value)
        .await?)
}

/// Exact structural lookups must never mistake a pre-occurrence index for an
/// index containing no calls. Root versions publish with the same transaction
/// as their file and occurrence rows.
pub async fn ensure_exact_index(
    tx: &mut laravel::db::AnyTransaction<'_>,
    model: &str,
    root: Option<&str>,
) -> Result<()> {
    let outdated = tx
        .query(
            "SELECT EXISTS(SELECT 1 FROM roots WHERE model=$1
         AND ($2::text IS NULL OR path=$2) AND chunker_version<>$3)",
        )
        .bind(model)
        .bind(root)
        .bind(CHUNK_VERSION)
        .scalar::<bool>()
        .await?
        .unwrap_or(false);
    require!(
        !outdated,
        "selected index needs refreshing for exact call lookup; run semlar index for every registered root"
    );
    Ok(())
}

pub fn identifier_words(text: &str) -> String {
    passages::identifier_words(text)
}

/// Empty roots refresh every root registered for this model. A model advisory
/// lock serializes refreshes before reading the committed generation.
pub async fn refresh(roots: &[PathBuf], model: &SearchModel) -> Result<RefreshStats> {
    refresh_with_options(roots, model, false).await
}

/// Notes-only registration remains attached to its root on future refreshes.
pub async fn refresh_with_options(
    roots: &[PathBuf],
    model: &SearchModel,
    notes_only: bool,
) -> Result<RefreshStats> {
    refresh_with_admission(roots, model, notes_only, None).await
}

/// Admission changes apply only to explicitly named roots. Refreshing all roots
/// reuses each registration's existing file selection and ignore policy.
pub async fn refresh_with_admission(
    roots: &[PathBuf],
    model: &SearchModel,
    notes_only: bool,
    include_ignored: Option<bool>,
) -> Result<RefreshStats> {
    require!(
        !roots.is_empty() || (!notes_only && include_ignored.is_none()),
        "admission flags require at least one explicit root directory"
    );
    // Laravel Search resolves this singleton when it embeds a sync batch.
    // Cache keys and generation metadata must describe that same encoder.
    let encoder = laravel::resolve::<crate::services::Encoder>().await?;
    let configured = encoder.load_indexed().await?;
    require!(
        configured.identity() == model.identity(),
        "refresh model differs from the configured indexing encoder"
    );
    let requested = roots
        .iter()
        .map(|root| canonical_root(root))
        .collect::<anyhow::Result<BTreeSet<_>>>()?;
    let name = model.name();
    let table = passage_table(name)?;
    search::without_syncing(async || {
        let refresh = db::transaction(async |_| {
            refresh_in(&requested, model, table, notes_only, include_ignored).await
        })
        .await?;
        match refresh {
            RefreshScope::Published(stats) => Ok(stats),
            RefreshScope::Individual(roots) => refresh_registered(roots, model, table).await,
        }
    })
    .await
}

/// Refresh a still-registered root while preserving its admission under the writer lock.
/// Return this transaction's generation before another writer can publish.
pub(crate) async fn refresh_existing_root(
    root: &str,
    model: &SearchModel,
) -> Result<(RefreshStats, String)> {
    let encoder = laravel::resolve::<crate::services::Encoder>().await?;
    let configured = encoder.load_indexed().await?;
    require!(
        configured.identity() == model.identity(),
        "refresh model differs from the configured indexing encoder"
    );
    let name = model.name();
    let table = passage_table(name)?;
    search::without_syncing(async || {
        db::transaction(async |_| {
            lock_model(name).await?;
            let admission = db::query!(
                "SELECT notes_only,include_ignored FROM roots WHERE model={name} AND path={root}"
            )
            .select_one_as::<RootAdmission>()
            .await?
            .context("root is no longer registered; run semlar index to register it again")?;
            let selected = BTreeSet::from([root.to_owned()]);
            let RefreshScope::Published(stats) = refresh_in(
                &selected,
                model,
                table,
                admission.notes_only,
                Some(admission.include_ignored),
            )
            .await?
            else {
                unreachable!("an explicit root publishes inside the current transaction")
            };
            let generation =
                db::query!("SELECT generation FROM roots WHERE model={name} AND path={root}")
                    .scalar::<String>()
                    .await?
                    .context("reading refreshed generation")?;
            Ok((stats, generation))
        })
        .await
    })
    .await
}

enum RefreshScope {
    Published(RefreshStats),
    Individual(BTreeSet<String>),
}

// Decide the publication boundary under the writer lock. On a rebuild the
// transaction that discovers the mismatch also publishes the entire corpus.
async fn refresh_in(
    requested: &BTreeSet<String>,
    model: &SearchModel,
    table: &str,
    notes_only: bool,
    include_ignored: Option<bool>,
) -> Result<RefreshScope> {
    let name = model.name();
    lock_model(name).await?;
    let registered: BTreeSet<String> = SourceRoot::query()
        .filter(SourceRoot::model.eq(name))
        .order_by(SourceRoot::path)
        .pluck(SourceRoot::path)
        .await?
        .into_iter()
        .collect();
    require!(
        !requested.is_empty() || !registered.is_empty(),
        "provide at least one directory for a new index"
    );
    reject_overlapping_roots(&registered.union(requested).cloned().collect())?;
    let mode = refresh_mode(model).await?;
    let rebuild = !matches!(mode, RefreshMode::Current);
    if requested.is_empty() && !rebuild {
        return Ok(RefreshScope::Individual(registered));
    }

    let selected = if requested.is_empty() {
        &registered
    } else {
        requested
    };
    require!(
        !rebuild || registered.is_subset(selected),
        "model or passage version changed; refresh every registered root together"
    );
    let mut stats = RefreshStats::default();
    for root in selected {
        let admission = db::query!(
            "INSERT INTO roots (model,path,notes_only,include_ignored)
             VALUES ({name},{root},{notes_only},COALESCE({include_ignored}::boolean,false))
             ON CONFLICT (model,path) DO UPDATE SET
                 notes_only = roots.notes_only OR EXCLUDED.notes_only,
                 include_ignored = COALESCE({include_ignored}::boolean,roots.include_ignored)
             RETURNING notes_only,include_ignored"
        )
        .select_one_as::<RootAdmission>()
        .await?
        .context("registering root admission")?;
        refresh_root(root, model, table, mode, admission, &mut stats).await?;
    }
    for (key, value) in [
        ("model_identity", model.identity()),
        ("chunk_version", CHUNK_VERSION),
    ] {
        IndexMetadata::upsert(
            [row!(IndexMetadata {
                model: name,
                key,
                value
            })],
            [IndexMetadata::model, IndexMetadata::key],
            [IndexMetadata::value],
        )
        .await?;
    }
    trim_history(name).await?;
    stats.finish(model, table).await?;
    Ok(RefreshScope::Published(stats))
}

async fn lock_model(name: &str) -> Result<()> {
    db::query!("SELECT pg_advisory_xact_lock(hashtextextended({name}, 7319))")
        .select()
        .await?;
    Ok(())
}

async fn versions_match(model: &SearchModel) -> Result<bool> {
    Ok(matches!(refresh_mode(model).await?, RefreshMode::Current))
}

async fn refresh_mode(model: &SearchModel) -> Result<RefreshMode> {
    if metadata(model.name(), "model_identity").await?.as_deref() != Some(model.identity()) {
        return Ok(RefreshMode::Rebuild);
    }
    Ok(
        match metadata(model.name(), "chunk_version").await?.as_deref() {
            Some(CHUNK_VERSION) => RefreshMode::Current,
            // Occurrence and heading metadata can be backfilled on matching passages.
            Some("passages-v2" | "passages-v3") => RefreshMode::MetadataBackfill,
            _ => RefreshMode::Rebuild,
        },
    )
}

enum RootOutcome {
    Published(RefreshStats),
    Forgotten,
    VersionChanged,
}

async fn refresh_registered(
    roots: BTreeSet<String>,
    model: &SearchModel,
    table: &str,
) -> Result<RefreshStats> {
    let name = model.name();
    let mut stats = RefreshStats::default();
    let mut failures = Vec::new();
    for root in roots {
        let result = db::transaction(async |_| {
            lock_model(name).await?;
            if !versions_match(model).await? {
                return Ok(RootOutcome::VersionChanged);
            }
            // Refresh the registration as it exists now, including any admission
            // changes made since the initial scan. Only named roots may register.
            let admission = db::query!(
                "SELECT notes_only,include_ignored FROM roots WHERE model={name} AND path={root}"
            )
            .select_one_as::<RootAdmission>()
            .await?;
            let Some(admission) = admission else {
                return Ok(RootOutcome::Forgotten);
            };
            let mut committed = RefreshStats::default();
            refresh_root(
                &root,
                model,
                table,
                RefreshMode::Current,
                admission,
                &mut committed,
            )
            .await?;
            trim_history(name).await?;
            Ok(RootOutcome::Published(committed))
        })
        .await;
        match result {
            Ok(RootOutcome::Published(root_stats)) => stats.add_committed(root_stats),
            Ok(RootOutcome::Forgotten) => continue,
            Ok(RootOutcome::VersionChanged) => {
                failures.push(format!("{root}: model or passage version changed during refresh; run semlar index again"));
                break;
            }
            Err(err) => failures.push(format!("{root}: {err:#}")),
        }
    }
    require!(
        failures.is_empty(),
        "{} {} committed before refresh finished with errors:\n{}",
        stats.roots,
        if stats.roots == 1 { "root" } else { "roots" },
        failures.join("\n")
    );
    stats.finish(model, table).await?;
    Ok(stats)
}

impl RefreshStats {
    fn add_committed(&mut self, root: Self) {
        self.refreshed_paths.extend(root.refreshed_paths);
        self.roots += root.roots;
        self.files += root.files;
        self.unchanged_files += root.unchanged_files;
        self.changed_files += root.changed_files;
        self.deleted_files += root.deleted_files;
        self.skipped_files += root.skipped_files;
        self.passages += root.passages;
        self.new_embeddings += root.new_embeddings;
        self.reused_embeddings += root.reused_embeddings;
    }

    async fn finish(&mut self, model: &SearchModel, table: &str) -> Result<()> {
        #[derive(laravel::db::FromRow)]
        struct Totals {
            files: i64,
            passages: i64,
        }
        let totals = query(format!(
            "SELECT (SELECT count(*) FROM files WHERE model=$1) AS files, (SELECT count(*) FROM {table}) AS passages"
        ))?
        .bind(model.name())
        .select_one_as::<Totals>()
        .await?
        .context("reading index totals")?;
        self.total_files = totals.files as usize;
        self.total_passages = totals.passages as usize;
        self.model_identity = model.identity().to_owned();
        Ok(())
    }
}

fn forget_path(root: &Path) -> anyhow::Result<String> {
    // An absolute argument names a registration, not the current filesystem
    // object at that path. Retrying after a move must not follow a new alias.
    let path = if root.is_absolute() {
        root.to_owned()
    } else {
        root.canonicalize()
            .or_else(|_| std::env::current_dir().map(|cwd| cwd.join(root)))?
    };
    Ok(path
        .to_str()
        .context("index roots must be valid UTF-8 paths")?
        .to_owned())
}

#[cfg(all(test, unix))]
#[test]
fn audit_absolute_forget_identity_survives_replacement() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("original");
    std::fs::create_dir(&root)?;
    let original = forget_path(&root)?;
    let moved = tmp.path().join("moved");
    std::fs::rename(&root, &moved)?;
    std::os::unix::fs::symlink(&moved, &root)?;
    assert_eq!(forget_path(&root)?, original);
    assert_ne!(forget_path(&root)?, forget_path(&moved)?);
    Ok(())
}

/// Retire one registered root without consulting source files or loading a model.
/// The model's refresh lock protects both registration and passage retirement.
/// A repeated removal returns zero counts.
pub async fn forget(name: &str, root: &Path) -> Result<ForgetStats> {
    let table = passage_table(name)?;
    let resolved = forget_path(root)?;
    search::without_syncing(async || {
        db::transaction(async |tx| {
            lock_model(name).await?;
            let mut stats = ForgetStats {
                root: resolved.clone(),
                ..Default::default()
            };
            if !crate::registered_root::contains(tx, name, &resolved).await? {
                return Ok(stats);
            }
            let mut after = 0_i64;
            loop {
                let passages = query(format!(
                    "SELECT id,path,root,symbol,kind,start_line,end_line,text,content_hash,signature,declaration_line FROM {table} WHERE root=$1 AND id>$2 ORDER BY id LIMIT 256"
                ))?
                .bind(&resolved)
                .bind(after)
                .select_as::<StoredPassage>()
                .await?;
                if passages.is_empty() {
                    break;
                }
                for passage in passages {
                    after = passage.id;
                    retire(name, table, &passage).await?;
                    stats.passages += 1;
                }
            }
            // Also clear any stale edge rows for this root before unregistering it.
            CallRelationship::query()
                .filter(CallRelationship::model.eq(name))
                .filter(CallRelationship::root.eq(&resolved))
                .delete()
                .await?;
            stats.files = SourceFile::query()
                .filter(SourceFile::model.eq(name))
                .filter(SourceFile::root.eq(&resolved))
                .delete()
                .await? as usize;
            stats.roots = SourceRoot::query()
                .filter(SourceRoot::model.eq(name))
                .filter(SourceRoot::path.eq(&resolved))
                .delete()
                .await? as usize;
            trim_history(name).await?;
            Ok(stats)
        })
        .await
    })
    .await
}

#[derive(laravel::db::FromRow)]
struct RootAdmission {
    notes_only: bool,
    include_ignored: bool,
}

async fn trim_history(name: &str) -> Result<()> {
    let limit = HISTORY_LIMIT as i64;
    db::query!("DELETE FROM passage_history WHERE model={name} AND sequence NOT IN (SELECT sequence FROM passage_history WHERE model={name} ORDER BY sequence DESC LIMIT {limit})").delete().await?;
    Ok(())
}

fn canonical_root(root: &Path) -> anyhow::Result<String> {
    let path = root
        .canonicalize()
        .with_context(|| format!("resolving root {}", root.display()))?;
    anyhow::ensure!(
        path.is_dir(),
        "root must be a directory: {}",
        path.display()
    );
    path.to_str()
        .map(str::to_owned)
        .context("index roots must be valid UTF-8 paths")
}

fn reject_overlapping_roots(roots: &BTreeSet<String>) -> Result<()> {
    let ordered: Vec<_> = roots.iter().collect();
    for (i, a) in ordered.iter().enumerate() {
        for b in &ordered[i + 1..] {
            require!(
                !Path::new(b).starts_with(a),
                "overlapping index roots: {a} and {b}; use their common root"
            );
        }
    }
    Ok(())
}

pub(crate) fn source_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Directory names pruned by indexing, including paths that no longer exist.
pub(crate) fn excluded_source_directory(name: &std::ffi::OsStr, include_ignored: bool) -> bool {
    !include_ignored
        && name.to_str().is_some_and(|name| {
            matches!(
                name,
                "target" | "vendor" | "node_modules" | "dist" | "build" | "__pycache__" | "venv"
            )
        })
}

/// Apply the same traversal policy to indexing and explicitly supplied worktree paths.
pub(crate) fn source_walker(
    root: &Path,
    include_ignored: bool,
    select: impl Fn(&Path) -> bool + Send + Sync + 'static,
) -> WalkBuilder {
    let mut walker = WalkBuilder::new(root);
    if include_ignored {
        // The root owner explicitly admits files excluded by ignore rules.
        walker
            .ignore(false)
            .git_ignore(false)
            .git_global(false)
            .git_exclude(false)
            .parents(false);
    }
    walker
        .follow_links(false)
        .require_git(false)
        .filter_entry(move |entry| {
            select(entry.path())
                && !entry.file_type().is_some_and(|kind| kind.is_symlink())
                && !(entry.depth() > 0
                    && entry.file_type().is_some_and(|kind| kind.is_dir())
                    && excluded_source_directory(entry.file_name(), include_ignored))
        });
    walker
}

fn admitted_source(entry: &ignore::DirEntry, notes_only: bool) -> bool {
    entry.file_type().is_some_and(|kind| kind.is_file())
        && passages::supported(entry.path())
        && (!notes_only
            || entry
                .path()
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("txt")))
}

/// Read one admitted index source. Both callers use the same bytes for
/// validation and hashing, while deciding separately how to handle read errors.
fn read_index_source(
    source_root: &source_files::SourceRoot,
    relative: &Path,
    entry: &ignore::DirEntry,
    metadata: &std::fs::Metadata,
) -> std::io::Result<Option<(String, String)>> {
    if !passages::admitted_size(entry.path(), metadata.len()) {
        return Ok(None);
    }
    #[cfg(unix)]
    let inode = entry.ino();
    #[cfg(not(unix))]
    let inode = None;
    let bytes = source_root.read(relative, metadata, inode)?;
    if !passages::admitted_size(entry.path(), bytes.len() as u64) || bytes.contains(&0) {
        return Ok(None);
    }
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(None);
    };
    let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
    Ok(Some((text, hash)))
}

/// Model-free disk state using the refresh walk, confined reads and source admission.
pub(crate) fn disk_hashes(
    root: &Path,
    notes_only: bool,
    include_ignored: bool,
) -> Result<BTreeMap<String, String>> {
    let source_root = source_files::SourceRoot::open(root)
        .with_context(|| format!("opening indexed root {}", root.display()))?;
    let mut hashes = BTreeMap::new();
    for entry in source_walker(root, include_ignored, |_| true).build() {
        let entry = entry.with_context(|| format!("walking indexed root {}", root.display()))?;
        if !admitted_source(&entry, notes_only) {
            continue;
        }
        let metadata = entry.metadata()?;
        let relative = entry.path().strip_prefix(root)?;
        let hash = match read_index_source(&source_root, relative, &entry, &metadata) {
            Ok(Some((_, hash))) => hash,
            Ok(None) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        let path = entry
            .path()
            .to_str()
            .context("indexed source path must be valid UTF-8")?;
        hashes.insert(path.to_owned(), hash);
    }
    source_root.verify_path(root)?;
    Ok(hashes)
}

async fn refresh_root(
    root: &str,
    model: &SearchModel,
    table: &str,
    mode: RefreshMode,
    admission: RootAdmission,
    stats: &mut RefreshStats,
) -> Result<()> {
    #[derive(laravel::db::FromRow)]
    struct FileHash {
        path: String,
        hash: String,
        source_sha256: String,
    }
    let name = model.name();
    require!(
        Path::new(root).is_dir(),
        "indexed root is unavailable: {root}. Restore it or run semlar forget with its registered path"
    );
    let source_root = source_files::SourceRoot::open(Path::new(root))
        .with_context(|| format!("opening indexed root {root}"))?;
    let mut remaining: BTreeMap<_, _> =
        db::query!("SELECT path,hash,source_sha256 FROM files WHERE model={name} AND root={root}")
            .select_as::<FileHash>()
            .await?
            .into_iter()
            .map(|file| (file.path, (file.hash, file.source_sha256)))
            .collect();
    let RootAdmission {
        notes_only,
        include_ignored,
    } = admission;
    let mut unchanged_paths = Vec::new();
    let walker = source_walker(Path::new(root), include_ignored, |_| true);
    for entry in walker.build() {
        let entry = entry.with_context(|| format!("walking indexed root {root}"))?;
        if !admitted_source(&entry, notes_only) {
            continue;
        }
        let path = entry
            .path()
            .to_str()
            .context("indexed source path must be valid UTF-8")?;
        let admitted = entry
            .metadata()
            .with_context(|| format!("checking indexed source {path}"))?;
        let relative = entry
            .path()
            .strip_prefix(root)
            .with_context(|| format!("indexed source escaped root: {path}"))?;
        let Some((text, hash)) = read_index_source(&source_root, relative, &entry, &admitted)
            .with_context(|| format!("reading indexed source {path}"))?
        else {
            // An earlier index entry stays in remaining so it is retired.
            stats.skipped_files += 1;
            continue;
        };
        stats.files += 1;
        if let Some((stored_path, (previous_hash, previous_sha256))) = remaining.remove_entry(path)
            && matches!(mode, RefreshMode::Current)
            && previous_hash == hash
            && !previous_sha256.is_empty()
        {
            stats.unchanged_files += 1;
            unchanged_paths.push(stored_path);
            continue;
        }
        let (extracted, structure) =
            passages::extract_for_index(entry.path(), &text, &|text| model.tokens(text))
                .with_context(|| format!("extracting passages from {path}"))?;
        let source_sha256 = source_sha256(text.as_bytes());
        SourceFile::upsert(
            [row!(SourceFile {
                model: name,
                path,
                root,
                hash,
                source_sha256
            })],
            [SourceFile::model, SourceFile::path],
            [
                SourceFile::root,
                SourceFile::hash,
                SourceFile::source_sha256,
            ],
        )
        .await?;
        let old = stored_passages(table, path).await?;
        let mut available: BTreeMap<PassageIdentity, VecDeque<i64>> = BTreeMap::new();
        if !matches!(mode, RefreshMode::Rebuild) {
            for stored in &old {
                available
                    .entry(stored.identity())
                    .or_default()
                    .push_back(stored.id);
            }
        }
        // Re-extraction can change call ownership even when a declaration's
        // excerpt stays identical. Replace edges for every passage in the file.
        let old_ids: Vec<_> = old.iter().map(|stored| stored.id).collect();
        if !old_ids.is_empty() {
            CallRelationship::query()
                .filter(CallRelationship::model.eq(name))
                .filter(CallRelationship::passage_id.is_in(old_ids))
                .delete()
                .await?;
        }
        let mut retained = BTreeSet::new();
        let mut pending = Vec::new();
        stats.changed_files += 1;
        for passage in extracted {
            let content_hash = blake3::hash(passage.text.as_bytes()).to_hex().to_string();
            let start = passage.start_line as i64;
            let end = passage.end_line as i64;
            let declaration = passage.declaration_line as i64;
            let identity = PassageIdentity {
                content_hash: content_hash.clone(),
                symbol: passage.symbol.clone(),
                kind: passage.kind.clone(),
                signature: passage.signature.clone(),
                start_line: start,
                end_line: end,
                declaration_line: declaration,
            };
            let existing = available.get_mut(&identity).and_then(VecDeque::pop_front);
            // Newlines separate normalized fields for heading-path matches. The
            // BM25 tokenizer treats them like spaces, keeping one set of postings.
            let identifiers = if passage.parent_headings.is_empty() {
                identifier_words(&format!(
                    "{} {} {}",
                    path, passage.symbol, passage.signature
                ))
            } else {
                format!(
                    "{}\n{}\n{}",
                    identifier_words(path),
                    identifier_words(&passage.parent_headings.join(" ")),
                    identifier_words(&passage.symbol)
                )
            };
            let searchable = !passage.text.trim().is_empty();
            let id = if let Some(id) = existing {
                // Both byte offsets and inherited terms can change while the
                // excerpt, citation identity and embedding stay the same.
                query(format!(
                    "UPDATE {table} SET start_byte=$2,end_byte=$3,identifiers=$4 WHERE id=$1"
                ))?
                .bind(id)
                .bind(passage.start_byte as i64)
                .bind(passage.end_byte as i64)
                .bind(identifiers)
                .statement()
                .await?;
                stats.reused_embeddings += usize::from(searchable);
                id
            } else {
                let cache_key = cache_key(model.identity(), &content_hash);
                // A multiline target can cross a whitespace-only chunk. Keep
                // that chunk citable while embedding only meaningful input.
                let embedding = if searchable {
                    db::query!(
                        "SELECT embedding FROM embeddings WHERE model={name} AND cache_key={cache_key}"
                    )
                    .scalar::<laravel::db::Vector>()
                    .await?
                } else {
                    None
                };
                let id = query(format!("INSERT INTO {table}(path,root,symbol,kind,start_line,end_line,text,content_hash,signature,identifiers,declaration_line,embedding,start_byte,end_byte) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14) RETURNING id"))?
                    .bind(path).bind(root).bind(&passage.symbol).bind(&passage.kind).bind(start).bind(end).bind(&passage.text).bind(&content_hash).bind(&passage.signature).bind(identifiers).bind(declaration).bind(embedding.clone()).bind(passage.start_byte as i64).bind(passage.end_byte as i64).insert_returning_id().await?.context("missing inserted passage ID")?;
                if embedding.is_some() {
                    stats.reused_embeddings += 1;
                } else if searchable {
                    pending.push((id, cache_key));
                }
                id
            };
            retained.insert(id);
            for call in passage.calls {
                CallRelationship::upsert(
                    [row!(CallRelationship {
                        model: name,
                        passage_id: id,
                        root,
                        name: call
                    })],
                    (
                        CallRelationship::model,
                        CallRelationship::passage_id,
                        CallRelationship::name,
                    ),
                    [CallRelationship::root],
                )
                .await?;
            }
            stats.passages += 1;
        }
        for row in old {
            if !retained.contains(&row.id) {
                retire(name, table, &row).await?;
            }
        }
        // Replace occurrence rows even when all passage IDs were retained.
        // Byte offsets and enclosing declarations belong to this exact file
        // snapshot and publish atomically with its passages and SHA-256.
        publish_structure(name, root, path, structure).await?;
        // Explicit sync stays inside both without_syncing and the transaction.
        // Search's database engine stores every generated vector before commit.
        for batch in pending.chunks(100) {
            let ids: Vec<_> = batch.iter().map(|(id, _)| *id).collect();
            if name == MODEL {
                search::sync(BasePassage::query().filter(BasePassage::id.is_in(ids))).await?;
            } else {
                search::sync(CodePassage::query().filter(CodePassage::id.is_in(ids))).await?;
            }
            // Preserve first-writer order for duplicate cache keys. Copy the
            // vectors inside PostgreSQL, in the transaction that synchronized them.
            query(format!(
                "INSERT INTO embeddings(model,cache_key,embedding)
                 SELECT $1, batch.item->>1, p.embedding
                 FROM jsonb_array_elements($2::jsonb) WITH ORDINALITY AS batch(item,position)
                 JOIN {table} p ON p.id=(batch.item->>0)::bigint
                 ORDER BY batch.position
                 ON CONFLICT (model,cache_key) DO NOTHING"
            ))?
            .bind(name)
            .bind(serde_json::to_value(batch)?)
            .insert()
            .await?;
            stats.new_embeddings += batch.len();
        }
    }
    for paths in unchanged_paths.chunks(UNCHANGED_PATH_BATCH) {
        #[derive(laravel::db::FromRow)]
        struct UnchangedCounts {
            passages: i64,
            embeddings: i64,
        }
        // Count through the passage path index. A semi-join can scan the full
        // model table for every batch just after indexing, before ANALYZE.
        let counts = query(format!(
            "SELECT coalesce(sum(counts.passages),0)::bigint AS passages,
                    coalesce(sum(counts.embeddings),0)::bigint AS embeddings
             FROM jsonb_array_elements_text($1::jsonb) AS f(path)
             CROSS JOIN LATERAL (SELECT count(*) AS passages,count(embedding) AS embeddings
                 FROM {table} p WHERE p.path=f.path) counts"
        ))?
        .bind(serde_json::to_value(paths)?)
        .select_one_as::<UnchangedCounts>()
        .await?
        .context("counting unchanged passages")?;
        stats.passages += counts.passages as usize;
        stats.reused_embeddings += counts.embeddings as usize;
    }
    for path in remaining.into_keys() {
        for row in stored_passages(table, &path).await? {
            retire(name, table, &row).await?;
        }
        SourceFile::query()
            .filter(SourceFile::model.eq(name))
            .filter(SourceFile::path.eq(path))
            .delete()
            .await?;
        stats.deleted_files += 1;
    }
    source_root
        .verify_path(Path::new(root))
        .with_context(|| format!("checking indexed root identity {root}"))?;
    let identity = model.identity();
    db::query!("UPDATE roots SET generation=nextval('root_generations')::text,model_identity={identity},chunker_version={CHUNK_VERSION} WHERE model={name} AND path={root}").statement().await?;
    stats.refreshed_paths.push(root.to_owned());
    stats.roots += 1;
    Ok(())
}

async fn publish_structure(
    model: &str,
    root: &str,
    path: &str,
    structure: passages::Structure,
) -> Result<()> {
    db::query!("DELETE FROM call_occurrences WHERE model={model} AND path={path}")
        .delete()
        .await?;
    db::query!("DELETE FROM file_declarations WHERE model={model} AND path={path}")
        .delete()
        .await?;
    for (batch_number, batch) in structure.declarations.chunks(STRUCTURE_BATCH).enumerate() {
        let rows: Vec<_> = batch
            .iter()
            .enumerate()
            .map(|(offset, declaration)| {
                serde_json::json!({
                    "ordinal": batch_number * STRUCTURE_BATCH + offset,
                    "name": declaration.name,
                    "kind": declaration.kind,
                    "start_byte": declaration.start_byte,
                    "end_byte": declaration.end_byte,
                    "body_start_byte": declaration.body_start_byte,
                    "body_end_byte": declaration.body_end_byte,
                })
            })
            .collect();
        let rows = serde_json::to_value(rows)?;
        db::query!(
            "INSERT INTO file_declarations(model,path,root,ordinal,name,kind,start_byte,end_byte,body_start_byte,body_end_byte)
             SELECT {model},{path},{root},entry.ordinal,entry.name,entry.kind,entry.start_byte,entry.end_byte,entry.body_start_byte,entry.body_end_byte
             FROM jsonb_to_recordset({rows}::jsonb) AS entry(
                 ordinal integer,name text,kind text,start_byte bigint,end_byte bigint,body_start_byte bigint,body_end_byte bigint)"
        ).insert().await?;
    }
    for batch in structure.calls.chunks(STRUCTURE_BATCH) {
        let rows: Vec<_> = batch
            .iter()
            .map(|call| {
                serde_json::json!({
                    "name": call.name,
                    "target": call.target,
                    "start_byte": call.start_byte,
                    "end_byte": call.end_byte,
                    "declaration": call.declaration,
                })
            })
            .collect();
        let rows = serde_json::to_value(rows)?;
        db::query!(
            "INSERT INTO call_occurrences(model,path,root,name,target,start_byte,end_byte,declaration_id)
             SELECT {model},{path},{root},entry.name,entry.target,entry.start_byte,entry.end_byte,declaration.id
             FROM jsonb_to_recordset({rows}::jsonb) AS entry(
                 name text,target text,start_byte bigint,end_byte bigint,declaration integer)
             LEFT JOIN file_declarations declaration ON declaration.model={model}
                 AND declaration.path={path} AND declaration.ordinal=entry.declaration"
        )
        .insert()
        .await?;
    }
    Ok(())
}

fn cache_key(identity: &str, content_hash: &str) -> String {
    let mut hash = blake3::Hasher::new();
    for part in [identity, EMBEDDING_CACHE_VERSION, content_hash] {
        hash.update(&(part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    hash.finalize().to_hex().to_string()
}

async fn retire(model: &str, table: &str, stored: &StoredPassage) -> Result<()> {
    let id = stored.id;
    let path = &stored.path;
    let root = &stored.root;
    let symbol = &stored.symbol;
    let kind = &stored.kind;
    let signature = signature_fingerprint(&stored.signature);
    let content = &stored.content_hash;
    let normalized = normalized_fingerprint(&stored.text, symbol, kind);
    let start = stored.start_line;
    let end = stored.end_line;
    let declaration = stored.declaration_line;
    let handle = crate::evidence::handle(id, path, start as usize, end as usize, &stored.text);
    RetiredCitation::upsert(
        [row!(RetiredCitation {
            model,
            handle,
            root,
            path,
            symbol,
            kind,
            signature_hash: signature,
            start_line: start,
            end_line: end,
            declaration_line: declaration,
            content_hash: content,
            normalized_hash: normalized
        })],
        [RetiredCitation::model, RetiredCitation::handle],
        [RetiredCitation::handle],
    )
    .await?;
    CallRelationship::query()
        .filter(CallRelationship::model.eq(model))
        .filter(CallRelationship::passage_id.eq(id))
        .delete()
        .await?;
    query(format!("DELETE FROM {table} WHERE id=$1"))?
        .bind(id)
        .delete()
        .await?;
    Ok(())
}
pub(crate) fn signature_fingerprint(signature: &str) -> String {
    if signature.is_empty() {
        String::new()
    } else {
        blake3::hash(signature.as_bytes()).to_hex().to_string()
    }
}

/// A weak rename clue only: ignore whitespace and occurrences of the symbol
/// token. This is lexical similarity, never semantic or identity proof.
pub(crate) fn normalized_fingerprint(text: &str, symbol: &str, kind: &str) -> String {
    if symbol.is_empty() || !matches!(kind, "code" | "test") {
        return String::new();
    }
    let mut normalized = String::new();
    let mut token = String::new();
    let flush = |token: &mut String, normalized: &mut String| {
        if token == symbol {
            normalized.push_str("$symbol");
        } else {
            normalized.push_str(token);
        }
        // Keep token boundaries so whitespace removal cannot fuse identifiers.
        normalized.push(' ');
        token.clear();
    };
    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            token.push(ch);
        } else {
            if !token.is_empty() {
                flush(&mut token, &mut normalized);
            }
            if !ch.is_whitespace() {
                normalized.push(ch);
            }
        }
    }
    if !token.is_empty() {
        flush(&mut token, &mut normalized);
    }
    blake3::hash(normalized.as_bytes()).to_hex().to_string()
}
