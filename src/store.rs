//! Transactional passage storage shared by the library and CLI.
use anyhow::{Context, Result, ensure};
use ignore::WalkBuilder;
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{SearchModel, passages};

/// Bump when passage extraction or embedding framing changes.
pub const CHUNK_VERSION: &str = "passages-v2";
const SCHEMA_VERSION: &str = "2";
/// Maximum metadata-only historical citations retained across all roots.
pub const HISTORY_LIMIT: usize = 10_000;

#[derive(Debug, Default, Serialize)]
pub struct RefreshStats {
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

/// Open an existing index without creating files or modifying its schema.
/// Callers that issue several queries should start a read transaction so all
/// rankings and metadata belong to the same committed generation.
pub fn open_read(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening index {}", path.display()))?;
    db.busy_timeout(Duration::from_secs(30))?;
    ensure!(
        metadata(&db, "schema_version")?.as_deref() == Some(SCHEMA_VERSION),
        "index needs a schema refresh; run sem index --db PATH with no roots to refresh every registered root"
    );
    Ok(db)
}

pub fn metadata(db: &Connection, key: &str) -> Result<Option<String>> {
    Ok(db
        .query_row("SELECT value FROM meta WHERE key=?1", [key], |row| {
            row.get(0)
        })
        .optional()?)
}

/// Split identifiers into searchable lowercase words.
pub fn identifier_words(text: &str) -> String {
    passages::identifier_words(text)
}

/// Canonical little-endian f32 storage, independent of host byte order.
pub fn decode_vector(bytes: &[u8]) -> Result<Vec<f32>> {
    ensure!(
        !bytes.is_empty() && bytes.len().is_multiple_of(4),
        "invalid stored vector length"
    );
    let vector: Vec<_> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    ensure!(
        vector.iter().all(|v| v.is_finite()),
        "non-finite stored vector"
    );
    Ok(vector)
}

fn encode_vector(vector: &[f32]) -> Result<Vec<u8>> {
    ensure!(
        !vector.is_empty() && vector.iter().all(|v| v.is_finite()),
        "embedding must contain finite components"
    );
    Ok(vector.iter().flat_map(|v| v.to_le_bytes()).collect())
}

/// Refresh selected roots as one atomic generation. An empty root list refreshes
/// every registered root. Any traversal, read, extraction or inference failure
/// rolls back the complete generation, including deletion and cache writes.
pub fn refresh(path: &Path, roots: &[PathBuf], model: &SearchModel) -> Result<RefreshStats> {
    let requested: BTreeSet<_> = roots
        .iter()
        .map(|root| canonical_root(root))
        .collect::<Result<_>>()?;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let mut db =
        Connection::open(path).with_context(|| format!("opening index {}", path.display()))?;
    db.busy_timeout(Duration::from_secs(30))?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.pragma_update(None, "foreign_keys", true)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    initialize(&tx)?;
    let registered: BTreeSet<String> = {
        let mut statement = tx.prepare("SELECT path FROM roots ORDER BY path")?;
        statement
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    let selected = if requested.is_empty() {
        registered.clone()
    } else {
        requested
    };
    ensure!(
        !selected.is_empty(),
        "provide at least one directory for a new index"
    );
    let changed_model = metadata(&tx, "model_identity")?.as_deref() != Some(model.identity());
    let changed_chunks = metadata(&tx, "chunk_version")?.as_deref() != Some(CHUNK_VERSION);
    ensure!(
        !(changed_model || changed_chunks) || registered.is_subset(&selected),
        "model or passage version changed; refresh every registered root together"
    );
    let all_roots: BTreeSet<_> = registered.union(&selected).cloned().collect();
    reject_overlapping_roots(&all_roots)?;
    let mut stats = RefreshStats {
        roots: selected.len(),
        model_identity: model.identity().to_owned(),
        ..RefreshStats::default()
    };
    for root in &selected {
        // Registered directories can disappear between refreshes. Treat that as
        // a failed refresh, preventing accidental removal of a temporarily
        // unavailable volume's indexed content.
        ensure!(
            Path::new(root).is_dir(),
            "indexed root is unavailable: {root}"
        );
        tx.execute("INSERT OR IGNORE INTO roots(path) VALUES(?1)", [root])?;
        refresh_root(
            &tx,
            root,
            model,
            changed_model || changed_chunks,
            &mut stats,
        )?;
    }
    for (key, value) in [
        ("model_identity", model.identity()),
        ("chunk_version", CHUNK_VERSION),
    ] {
        tx.execute("INSERT INTO meta(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value])?;
    }
    stats.total_files = tx.query_row("SELECT count(*) FROM files", [], |r| r.get(0))?;
    stats.total_passages = tx.query_row("SELECT count(*) FROM passages", [], |r| r.get(0))?;
    prune_history(&tx)?;
    tx.commit()?;
    Ok(stats)
}

fn canonical_root(root: &Path) -> Result<String> {
    let path = root
        .canonicalize()
        .with_context(|| format!("resolving root {}", root.display()))?;
    ensure!(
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
            ensure!(
                !Path::new(b).starts_with(a),
                "overlapping index roots: {a} and {b}; use their common root"
            );
        }
    }
    Ok(())
}

fn initialize(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch("CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);")?;
    if let Some(version) = metadata(tx, "schema_version")? {
        ensure!(
            version == SCHEMA_VERSION || version == "1",
            "unsupported index schema {version}"
        );
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS roots(path TEXT PRIMARY KEY);
         CREATE TABLE IF NOT EXISTS files(
            path TEXT PRIMARY KEY, root TEXT NOT NULL REFERENCES roots(path), hash TEXT NOT NULL);
         CREATE INDEX IF NOT EXISTS files_root ON files(root);
         CREATE TABLE IF NOT EXISTS embeddings(cache_key TEXT PRIMARY KEY,vector BLOB NOT NULL);
         CREATE TABLE IF NOT EXISTS passages(
            id INTEGER PRIMARY KEY, path TEXT NOT NULL REFERENCES files(path) ON DELETE CASCADE,
            root TEXT NOT NULL, symbol TEXT NOT NULL,kind TEXT NOT NULL,
            start_line INTEGER NOT NULL,end_line INTEGER NOT NULL,text TEXT NOT NULL,
            content_hash TEXT NOT NULL,vector BLOB NOT NULL,
            signature TEXT NOT NULL DEFAULT '', identifiers TEXT NOT NULL DEFAULT '',
            declaration_line INTEGER NOT NULL DEFAULT 0);
         CREATE INDEX IF NOT EXISTS passages_path ON passages(path);
         CREATE INDEX IF NOT EXISTS passages_symbol ON passages(symbol,root);",
    )?;
    let upgrading = metadata(tx, "schema_version")?.as_deref() == Some("1");
    if upgrading {
        tx.execute_batch(
            "ALTER TABLE passages ADD COLUMN signature TEXT NOT NULL DEFAULT '';
             ALTER TABLE passages ADD COLUMN identifiers TEXT NOT NULL DEFAULT '';
             ALTER TABLE passages ADD COLUMN declaration_line INTEGER NOT NULL DEFAULT 0;
             DROP TRIGGER IF EXISTS passages_insert;
             DROP TRIGGER IF EXISTS passages_delete;
             DROP TABLE passage_fts;",
        )?;
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS passage_calls(
            passage_id INTEGER NOT NULL REFERENCES passages(id) ON DELETE CASCADE,
            root TEXT NOT NULL,name TEXT NOT NULL,PRIMARY KEY(passage_id,name));
         CREATE INDEX IF NOT EXISTS passage_calls_name ON passage_calls(root,name);
         CREATE VIRTUAL TABLE IF NOT EXISTS passage_fts USING fts5(
            path,symbol,text,identifiers,signature,content='passages',content_rowid='id', tokenize='unicode61');
         CREATE TRIGGER IF NOT EXISTS passages_insert AFTER INSERT ON passages BEGIN
            INSERT INTO passage_fts(rowid,path,symbol,text,identifiers,signature)
            VALUES(new.id,new.path,new.symbol,new.text,new.identifiers,new.signature);
         END;
         CREATE TRIGGER IF NOT EXISTS passages_delete AFTER DELETE ON passages BEGIN
            INSERT INTO passage_fts(passage_fts,rowid,path,symbol,text,identifiers,signature)
            VALUES('delete',old.id,old.path,old.symbol,old.text,old.identifiers,old.signature);
         END;"
    )?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS passage_history(
            sequence INTEGER PRIMARY KEY AUTOINCREMENT, handle TEXT NOT NULL UNIQUE,
            root TEXT NOT NULL,path TEXT NOT NULL,symbol TEXT NOT NULL,kind TEXT NOT NULL,
            signature_hash TEXT NOT NULL,start_line INTEGER NOT NULL,end_line INTEGER NOT NULL,
            declaration_line INTEGER NOT NULL,content_hash TEXT NOT NULL,normalized_hash TEXT NOT NULL);"
    )?;
    if upgrading {
        tx.execute("INSERT INTO passage_fts(passage_fts) VALUES('rebuild')", [])?;
    }
    tx.execute(
        "INSERT INTO meta(key,value) VALUES('schema_version',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [SCHEMA_VERSION],
    )?;
    Ok(())
}

fn refresh_root(
    tx: &Transaction<'_>,
    root: &str,
    model: &SearchModel,
    rebuild: bool,
    stats: &mut RefreshStats,
) -> Result<()> {
    let mut seen = BTreeSet::new();
    let mut walker = WalkBuilder::new(root);
    walker
        .follow_links(false)
        .require_git(false)
        .filter_entry(|entry| {
            !entry.file_type().is_some_and(|kind| kind.is_symlink())
                && !(entry.depth() > 0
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
    for entry in walker.build() {
        let entry = entry.with_context(|| format!("walking indexed root {root}"))?;
        if !entry.file_type().is_some_and(|kind| kind.is_file())
            || !passages::supported(entry.path())
        {
            continue;
        }
        let path = entry
            .path()
            .to_str()
            .context("indexed source path must be valid UTF-8")?;
        let text = fs::read_to_string(entry.path())
            .with_context(|| format!("reading indexed source {path}"))?;
        let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
        seen.insert(path.to_owned());
        stats.files += 1;
        let previous: Option<String> = tx
            .query_row("SELECT hash FROM files WHERE path=?1", [path], |r| r.get(0))
            .optional()?;
        if !rebuild && previous.as_deref() == Some(&hash) {
            stats.unchanged_files += 1;
            let count: usize =
                tx.query_row("SELECT count(*) FROM passages WHERE path=?1", [path], |r| {
                    r.get(0)
                })?;
            stats.passages += count;
            stats.reused_embeddings += count;
            continue;
        }
        let extracted = passages::extract(entry.path(), &text, &|text| model.tokens(text))
            .with_context(|| format!("extracting passages from {path}"))?;
        tx.execute("INSERT INTO files(path,root,hash) VALUES(?1,?2,?3) ON CONFLICT(path) DO UPDATE SET root=excluded.root,hash=excluded.hash",
            params![path, root, hash])?;
        remember_passages(tx, path)?;
        tx.execute("DELETE FROM passages WHERE path=?1", [path])?;
        stats.changed_files += 1;
        for passage in extracted {
            let content_hash = blake3::hash(passage.text.as_bytes()).to_hex().to_string();
            let mut key = blake3::Hasher::new();
            for part in [model.identity(), CHUNK_VERSION, &content_hash] {
                key.update(&(part.len() as u64).to_le_bytes());
                key.update(part.as_bytes());
            }
            let cache_key = key.finalize().to_hex().to_string();
            let cached: Option<Vec<u8>> = tx
                .query_row(
                    "SELECT vector FROM embeddings WHERE cache_key=?1",
                    [&cache_key],
                    |r| r.get(0),
                )
                .optional()?;
            let vector = match cached {
                Some(vector) => {
                    stats.reused_embeddings += 1;
                    vector
                }
                None => {
                    let values = model
                        .embed(&passage.text)
                        .with_context(|| format!("embedding {path}:{}", passage.start_line))?;
                    let vector = encode_vector(&values)?;
                    tx.execute(
                        "INSERT INTO embeddings(cache_key,vector) VALUES(?1,?2)",
                        params![cache_key, vector],
                    )?;
                    stats.new_embeddings += 1;
                    vector
                }
            };
            let identifiers = identifier_words(&format!(
                "{} {} {}",
                path, passage.symbol, passage.signature
            ));
            tx.execute("INSERT INTO passages(path,root,symbol,kind,start_line,end_line,text,content_hash,vector,signature,identifiers,declaration_line)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)", params![path, root, passage.symbol, passage.kind,
                passage.start_line, passage.end_line, passage.text, content_hash, vector,
                passage.signature, identifiers, passage.declaration_line])?;
            let id = tx.last_insert_rowid();
            for name in passage.calls {
                tx.execute(
                    "INSERT OR IGNORE INTO passage_calls(passage_id,root,name) VALUES(?1,?2,?3)",
                    params![id, root, name],
                )?;
            }
            stats.passages += 1;
        }
    }
    let old_paths: Vec<String> = {
        let mut statement = tx.prepare("SELECT path FROM files WHERE root=?1")?;
        statement
            .query_map([root], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    for path in old_paths {
        if !seen.contains(&path) {
            remember_passages(tx, &path)?;
            tx.execute("DELETE FROM files WHERE path=?1", [&path])?;
            stats.deleted_files += 1;
        }
    }
    Ok(())
}

fn prune_history(tx: &Transaction<'_>) -> Result<()> {
    tx.execute(
        "DELETE FROM passage_history WHERE sequence NOT IN
         (SELECT sequence FROM passage_history ORDER BY sequence DESC LIMIT ?1)",
        [HISTORY_LIMIT],
    )?;
    Ok(())
}

/// Snapshot citation metadata before replacing passages. History shares the
/// refresh transaction and deliberately stores neither excerpts nor vectors.
fn remember_passages(tx: &Transaction<'_>, path: &str) -> Result<()> {
    let mut statement = tx.prepare(
        "SELECT id,root,path,symbol,kind,signature,start_line,end_line,declaration_line,text
         FROM passages WHERE path=?1 ORDER BY id",
    )?;
    let rows = statement.query_map([path], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, usize>(6)?,
            r.get::<_, usize>(7)?,
            r.get::<_, usize>(8)?,
            r.get::<_, String>(9)?,
        ))
    })?;
    for row in rows {
        let (id, root, path, symbol, kind, signature, start, end, declaration, text) = row?;
        let handle = crate::evidence::handle(id, &path, start, end, &text);
        let content_hash = blake3::hash(text.as_bytes()).to_hex().to_string();
        let normalized_hash = normalized_fingerprint(&text, &symbol, &kind);
        let signature_hash = signature_fingerprint(&signature);
        tx.execute(
            "INSERT OR IGNORE INTO passage_history(handle,root,path,symbol,kind,signature_hash,
             start_line,end_line,declaration_line,content_hash,normalized_hash)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![
                handle,
                root,
                path,
                symbol,
                kind,
                signature_hash,
                start,
                end,
                declaration,
                content_hash,
                normalized_hash
            ],
        )?;
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_retention_evicts_oldest_and_is_transactional() {
        let mut db = Connection::open_in_memory().unwrap();
        let tx = db.transaction().unwrap();
        initialize(&tx).unwrap();
        tx.execute(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<?1)
             INSERT INTO passage_history(handle,root,path,symbol,kind,signature_hash,
             start_line,end_line,declaration_line,content_hash,normalized_hash)
             SELECT printf('handle-%d',x),'/a','/a/file.rs','work','code','',1,1,1,'','' FROM n",
            [HISTORY_LIMIT + 1],
        )
        .unwrap();
        tx.commit().unwrap();
        {
            let tx = db.transaction().unwrap();
            prune_history(&tx).unwrap();
            assert_eq!(
                tx.query_row("SELECT count(*) FROM passage_history", [], |r| r
                    .get::<_, usize>(0))
                    .unwrap(),
                HISTORY_LIMIT
            );
            assert_eq!(
                tx.query_row("SELECT min(sequence) FROM passage_history", [], |r| r
                    .get::<_, usize>(0))
                    .unwrap(),
                2
            );
        }
        assert_eq!(
            db.query_row("SELECT count(*) FROM passage_history", [], |r| r
                .get::<_, usize>(0))
                .unwrap(),
            HISTORY_LIMIT + 1
        );
    }

    #[test]
    fn history_is_metadata_only_and_rolls_back_with_retirement() {
        let mut db = Connection::open_in_memory().unwrap();
        let tx = db.transaction().unwrap();
        initialize(&tx).unwrap();
        tx.execute("INSERT INTO roots VALUES('/project')", [])
            .unwrap();
        tx.execute(
            "INSERT INTO files VALUES('/project/work.rs','/project','old')",
            [],
        )
        .unwrap();
        let source = "fn work() { secret_body(); }";
        tx.execute("INSERT INTO passages(path,root,symbol,kind,start_line,end_line,text,content_hash,vector,signature)
            VALUES('/project/work.rs','/project','work','code',1,1,?1,'old',X'0000803f','fn work()')", [source]).unwrap();
        tx.commit().unwrap();
        {
            let tx = db.transaction().unwrap();
            remember_passages(&tx, "/project/work.rs").unwrap();
            assert_eq!(
                tx.query_row("SELECT count(*) FROM passage_history", [], |r| r
                    .get::<_, usize>(0))
                    .unwrap(),
                1
            );
            // A failed refresh must not publish tombstones either.
        }
        assert_eq!(
            db.query_row("SELECT count(*) FROM passage_history", [], |r| r
                .get::<_, usize>(0))
                .unwrap(),
            0
        );
        let tx = db.transaction().unwrap();
        remember_passages(&tx, "/project/work.rs").unwrap();
        remember_passages(&tx, "/project/work.rs").unwrap();
        let (handle, hash, normalized, signature): (String, String, String, String) = tx
            .query_row(
                "SELECT handle,content_hash,normalized_hash,signature_hash FROM passage_history",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            handle,
            crate::evidence::handle(1, "/project/work.rs", 1, 1, source)
        );
        assert_eq!(hash, blake3::hash(source.as_bytes()).to_hex().to_string());
        assert_eq!(signature, signature_fingerprint("fn work()"));
        assert_eq!(
            normalized,
            normalized_fingerprint("fn renamed() { secret_body(); }", "renamed", "code")
        );
        assert_eq!(
            tx.query_row("SELECT count(*) FROM passage_history", [], |r| r
                .get::<_, usize>(0))
                .unwrap(),
            1
        );
        tx.commit().unwrap();
    }

    #[test]
    fn failed_generation_preserves_passages_and_fts() {
        let mut db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        let tx = db.transaction().unwrap();
        initialize(&tx).unwrap();
        tx.execute("INSERT INTO roots VALUES('/project')", [])
            .unwrap();
        tx.execute(
            "INSERT INTO files VALUES('/project/work.rs','/project','old')",
            [],
        )
        .unwrap();
        tx.execute("INSERT INTO passages(path,root,symbol,kind,start_line,end_line,text,content_hash,vector)
            VALUES('/project/work.rs','/project','resume','code',1,2,'recover durable task','old',X'0000803f')", []).unwrap();
        tx.commit().unwrap();
        {
            let tx = db.transaction().unwrap();
            tx.execute("DELETE FROM files", []).unwrap();
            assert_eq!(
                tx.query_row(
                    "SELECT count(*) FROM passage_fts WHERE passage_fts MATCH 'durable'",
                    [],
                    |r| r.get::<_, usize>(0)
                )
                .unwrap(),
                0
            );
            // Dropping the transaction simulates a failure after deletions and
            // before publishing the replacement generation.
        }
        assert_eq!(
            db.query_row("SELECT text FROM passages", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "recover durable task"
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM passage_fts WHERE passage_fts MATCH 'durable'",
                [],
                |r| r.get::<_, usize>(0)
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn invalid_vectors_are_rejected_before_storage_or_ranking() {
        assert!(encode_vector(&[f32::NAN]).is_err());
        assert!(decode_vector(&[0, 1]).is_err());
        assert!(decode_vector(&f32::INFINITY.to_le_bytes()).is_err());
        assert_eq!(
            decode_vector(&encode_vector(&[0.5, -0.25]).unwrap()).unwrap(),
            vec![0.5, -0.25]
        );
    }
}
