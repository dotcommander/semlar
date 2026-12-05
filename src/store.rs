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
    fs,
    path::{Path, PathBuf},
};

pub const CHUNK_VERSION: &str = "passages-v2";
pub const HISTORY_LIMIT: usize = 10_000;
const UNCHANGED_PATH_BATCH: usize = 256;

#[derive(Debug, Default, Serialize)]
pub struct RefreshStats {
    #[serde(skip)]
    pub(crate) refreshed_paths: Vec<String>,
    pub roots: usize,
    pub files: usize,
    pub unchanged_files: usize,
    pub changed_files: usize,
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

pub(crate) mod source_files;

pub(crate) fn source_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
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
                && !(!include_ignored
                    && entry.depth() > 0
                    && entry.file_type().is_some_and(|kind| kind.is_dir())
                    && matches!(
                        entry.file_name().to_str(),
                        Some(
                            "target"
                                | "vendor"
                                | "node_modules"
                                | "dist"
                                | "build"
                                | "__pycache__"
                                | "venv"
                        )
                    ))
        });
    walker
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
    let result = search::without_syncing(async || {
        db::transaction(async |_| {
            // Lock acquisition precedes all generation reads. READ COMMITTED
            // then observes the latest committed index after a competing writer.
            db::query!("SELECT pg_advisory_xact_lock(hashtextextended({name}, 7319))")
                .select()
                .await?;
            refresh_in(&requested, model, name, table, notes_only, include_ignored).await
        })
        .await
    })
    .await?;
    Ok(result)
}

/// Retire one registered root without consulting source files or loading a model.
/// The model's refresh lock protects both registration and passage retirement.
/// A repeated removal returns zero counts.
pub async fn forget(name: &str, root: &Path) -> Result<ForgetStats> {
    let table = passage_table(name)?;
    let requested = root
        .to_str()
        .context("index roots must be valid UTF-8 paths")?
        .to_owned();
    search::without_syncing(async || {
        db::transaction(async |_| {
            db::query!("SELECT pg_advisory_xact_lock(hashtextextended({name}, 7319))")
                .select()
                .await?;
            let registered: BTreeSet<String> = SourceRoot::query()
                .filter(SourceRoot::model.eq(name))
                .pluck(SourceRoot::path)
                .await?
                .into_iter()
                .collect();
            let resolved = if registered.contains(&requested) {
                requested
            } else {
                let path = root.canonicalize().or_else(|_| {
                    if root.is_absolute() {
                        Ok(root.to_owned())
                    } else {
                        std::env::current_dir().map(|cwd| cwd.join(root))
                    }
                })?;
                path.to_str()
                    .context("index roots must be valid UTF-8 paths")?
                    .to_owned()
            };
            let mut stats = ForgetStats {
                root: resolved.clone(),
                ..Default::default()
            };
            if !registered.contains(&resolved) {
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

async fn refresh_in(
    requested: &BTreeSet<String>,
    model: &SearchModel,
    name: &str,
    table: &str,
    notes_only: bool,
    include_ignored: Option<bool>,
) -> Result<RefreshStats> {
    let registered: BTreeSet<String> = SourceRoot::query()
        .filter(SourceRoot::model.eq(name))
        .order_by(SourceRoot::path)
        .pluck(SourceRoot::path)
        .await?
        .into_iter()
        .collect();
    let selected = if requested.is_empty() {
        registered.clone()
    } else {
        requested.clone()
    };
    require!(
        !selected.is_empty(),
        "provide at least one directory for a new index"
    );
    let rebuild = metadata(name, "model_identity").await?.as_deref() != Some(model.identity())
        || metadata(name, "chunk_version").await?.as_deref() != Some(CHUNK_VERSION);
    require!(
        !rebuild || registered.is_subset(&selected),
        "model or passage version changed; refresh every registered root together"
    );
    reject_overlapping_roots(&registered.union(&selected).cloned().collect())?;
    let mut stats = RefreshStats {
        roots: selected.len(),
        refreshed_paths: selected.iter().cloned().collect(),
        model_identity: model.identity().to_owned(),
        ..Default::default()
    };
    for root in selected {
        require!(
            Path::new(&root).is_dir(),
            "indexed root is unavailable: {root}. Restore it or run semlar forget with its registered path"
        );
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
        refresh_root(&root, model, name, table, rebuild, admission, &mut stats).await?;
        let identity = model.identity();
        db::query!("UPDATE roots SET generation=nextval('root_generations')::text,model_identity={identity},chunker_version={CHUNK_VERSION} WHERE model={name} AND path={root}").statement().await?;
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
    stats.total_files = SourceFile::query()
        .filter(SourceFile::model.eq(name))
        .count()
        .await? as usize;
    stats.total_passages = query(format!("SELECT count(*) FROM {table}"))?
        .scalar::<i64>()
        .await?
        .unwrap_or(0) as usize;
    trim_history(name).await?;
    Ok(stats)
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

async fn refresh_root(
    root: &str,
    model: &SearchModel,
    name: &str,
    table: &str,
    rebuild: bool,
    admission: RootAdmission,
    stats: &mut RefreshStats,
) -> Result<()> {
    #[derive(laravel::db::FromRow)]
    struct FileHash {
        path: String,
        hash: String,
        source_sha256: String,
    }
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
        if !entry.file_type().is_some_and(|kind| kind.is_file())
            || !passages::supported(entry.path())
            || (notes_only
                && !entry
                    .path()
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("txt")))
        {
            continue;
        }
        let path = entry
            .path()
            .to_str()
            .context("indexed source path must be valid UTF-8")?;
        let text = match fs::read_to_string(entry.path()) {
            Ok(text) if notes_only && text.as_bytes().contains(&0) => continue,
            Ok(text) => text,
            Err(err) if notes_only && err.kind() == std::io::ErrorKind::InvalidData => continue,
            Err(err) => Err(err).with_context(|| format!("reading indexed source {path}"))?,
        };
        let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
        stats.files += 1;
        if let Some((stored_path, (previous_hash, previous_sha256))) = remaining.remove_entry(path)
            && !rebuild
            && previous_hash == hash
            && !previous_sha256.is_empty()
        {
            stats.unchanged_files += 1;
            unchanged_paths.push(stored_path);
            continue;
        }
        let extracted = passages::extract(entry.path(), &text, &|text| model.tokens(text))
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
        if !rebuild {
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
            let cache_key = cache_key(model.identity(), &content_hash);
            let id = if let Some(id) = existing {
                stats.reused_embeddings += 1;
                id
            } else {
                let identifiers = identifier_words(&format!(
                    "{} {} {}",
                    path, passage.symbol, passage.signature
                ));
                let embedding = db::query!(
                    "SELECT embedding FROM embeddings WHERE model={name} AND cache_key={cache_key}"
                )
                .scalar::<laravel::db::Vector>()
                .await?;
                let id = query(format!("INSERT INTO {table}(path,root,symbol,kind,start_line,end_line,text,content_hash,signature,identifiers,declaration_line,embedding) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) RETURNING id"))?
                    .bind(path).bind(root).bind(&passage.symbol).bind(&passage.kind).bind(start).bind(end).bind(&passage.text).bind(&content_hash).bind(&passage.signature).bind(identifiers).bind(declaration).bind(embedding.clone()).insert_returning_id().await?.context("missing inserted passage ID")?;
                if embedding.is_some() {
                    stats.reused_embeddings += 1;
                } else {
                    pending.push((id, cache_key));
                }
                id
            };
            retained.insert(id);
            // Offsets belong to the exact source version, including retained
            // passages whose text and lines survived an earlier-byte edit.
            query(format!(
                "UPDATE {table} SET start_byte=$2,end_byte=$3 WHERE id=$1"
            ))?
            .bind(id)
            .bind(passage.start_byte as i64)
            .bind(passage.end_byte as i64)
            .statement()
            .await?;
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
        // Count through the passage path index. A semi-join can scan the full
        // model table for every batch just after indexing, before ANALYZE.
        let count = query(format!(
            "SELECT sum((SELECT count(*) FROM {table} p WHERE p.path=f.path))::bigint
             FROM jsonb_array_elements_text($1::jsonb) AS f(path)"
        ))?
        .bind(serde_json::to_value(paths)?)
        .scalar::<i64>()
        .await?
        .unwrap_or(0) as usize;
        stats.passages += count;
        stats.reused_embeddings += count;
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
    Ok(())
}

fn cache_key(identity: &str, content_hash: &str) -> String {
    let mut hash = blake3::Hasher::new();
    for part in [identity, CHUNK_VERSION, content_hash] {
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
