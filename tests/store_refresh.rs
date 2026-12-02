//! Refresh, recovery and snapshot checks against the installed pinned model.
use sem::{
    MODEL, SearchModel, default_model_dir,
    store::{open_read, refresh},
};
use std::{fs, path::Path};

fn text(db: &rusqlite::Connection, path: &Path) -> Vec<String> {
    let mut statement = db
        .prepare("SELECT text FROM passages WHERE path=?1 ORDER BY start_line,id")
        .unwrap();
    statement
        .query_map([path.to_str().unwrap()], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn incremental_refresh_preserves_cache_and_atomic_reader_generations() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let a = base.join("a");
    let b = base.join("b");
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    let original = "pub fn resume_task() -> bool { true }\n";
    let source = a.join("worker.rs");
    let duplicate = b.join("worker.rs");
    fs::write(&source, original).unwrap();
    fs::write(&duplicate, original).unwrap();
    fs::write(
        a.join("notes.md"),
        "# Recovery\n\nResume work after a missed callback.\n",
    )
    .unwrap();
    fs::write(a.join(".gitignore"), "*.skip.rs\n").unwrap();
    fs::write(a.join("ignored.skip.rs"), "fn ignored() {}\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&source, a.join("linked.rs")).unwrap();
    let model = SearchModel::load(MODEL, &default_model_dir().unwrap()).unwrap();
    let path = temp.path().join("index.sqlite");
    let first = refresh(&path, &[a.clone(), b.clone()], &model).unwrap();
    assert_eq!(first.files, 3);
    assert_eq!(first.total_files, 3);
    assert!(first.new_embeddings > 0);
    assert!(
        first.reused_embeddings > 0,
        "same passage in a different root must reuse the content cache"
    );

    let unchanged = refresh(&path, &[], &model).unwrap();
    assert_eq!(unchanged.new_embeddings, 0);
    assert_eq!(unchanged.unchanged_files, 3);
    assert_eq!(unchanged.total_passages, first.total_passages);

    // A read transaction keeps its old generation while WAL publishes a newer
    // one, so lexical and vector searches can share a consistent snapshot.
    let snapshot = open_read(&path).unwrap();
    snapshot.execute_batch("BEGIN").unwrap();
    let before = text(&snapshot, &source);
    assert!(!before.is_empty());
    fs::write(&source, "pub fn resume_task() -> bool { false }\n").unwrap();
    let changed = refresh(&path, std::slice::from_ref(&a), &model).unwrap();
    assert_eq!(changed.changed_files, 1);
    assert_eq!(changed.unchanged_files, 1);
    assert!(changed.new_embeddings > 0);
    assert_eq!(text(&snapshot, &source), before);
    let current = open_read(&path).unwrap();
    let after = text(&current, &source);
    assert_ne!(after, before);
    snapshot.execute_batch("COMMIT").unwrap();
    assert_eq!(text(&snapshot, &source), after);

    // A renamed file keeps the same content cache entry and removes its old
    // location. Deleting it removes both FTS and vector candidates atomically.
    let moved = b.join("moved.rs");
    fs::rename(&duplicate, &moved).unwrap();
    let renamed = refresh(&path, std::slice::from_ref(&b), &model).unwrap();
    assert_eq!(renamed.new_embeddings, 0);
    assert_eq!(renamed.deleted_files, 1);
    assert!(text(&open_read(&path).unwrap(), &duplicate).is_empty());
    assert!(!text(&open_read(&path).unwrap(), &moved).is_empty());
    fs::remove_file(&moved).unwrap();
    let deleted = refresh(&path, std::slice::from_ref(&b), &model).unwrap();
    assert_eq!(deleted.deleted_files, 1);
    assert_eq!(deleted.total_files, 2);

    // A refresh containing a read failure must publish none of the other edits.
    fs::write(&source, "pub fn replacement() {}\n").unwrap();
    let broken = a.join("broken.rs");
    fs::write(&broken, [0xff, 0xfe]).unwrap();
    let error = refresh(&path, std::slice::from_ref(&a), &model).unwrap_err();
    assert!(format!("{error:#}").contains("reading indexed source"));
    assert_eq!(text(&open_read(&path).unwrap(), &source), after);
    fs::remove_file(broken).unwrap();
    let retry = refresh(&path, std::slice::from_ref(&a), &model).unwrap();
    assert_eq!(retry.changed_files, 1);
    assert_ne!(text(&open_read(&path).unwrap(), &source), after);

    // An absent registered root is a recoverable error, preserving its last
    // committed contents until the directory becomes available again.
    let parked = temp.path().join("parked");
    fs::rename(&a, &parked).unwrap();
    assert!(refresh(&path, &[], &model).is_err());
    assert_eq!(
        open_read(&path)
            .unwrap()
            .query_row("SELECT count(*) FROM files", [], |r| r.get::<_, usize>(0))
            .unwrap(),
        2
    );
    fs::rename(&parked, &a).unwrap();
    assert_eq!(refresh(&path, &[], &model).unwrap().new_embeddings, 0);
}

#[test]
fn legacy_upgrade_rolls_back_until_all_roots_refresh_successfully() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let a = base.join("a");
    let b = base.join("b");
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    fs::write(
        a.join("one.rs"),
        "// A documented resolver.\nfn getCandidatePaths() { resolve(); }\n",
    )
    .unwrap();
    fs::write(
        b.join("two.rs"),
        "fn test_resolver() { getCandidatePaths(); }\n",
    )
    .unwrap();
    let path = base.join("index.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
         INSERT INTO meta VALUES('schema_version','1'),('chunk_version','passages-v1');
         CREATE TABLE roots(path TEXT PRIMARY KEY);
         CREATE TABLE files(path TEXT PRIMARY KEY,root TEXT NOT NULL REFERENCES roots(path),hash TEXT NOT NULL);
         CREATE TABLE embeddings(cache_key TEXT PRIMARY KEY,vector BLOB NOT NULL);
         CREATE TABLE passages(id INTEGER PRIMARY KEY,path TEXT NOT NULL REFERENCES files(path) ON DELETE CASCADE,
            root TEXT NOT NULL,symbol TEXT NOT NULL,kind TEXT NOT NULL,start_line INTEGER NOT NULL,
            end_line INTEGER NOT NULL,text TEXT NOT NULL,content_hash TEXT NOT NULL,vector BLOB NOT NULL);
         CREATE VIRTUAL TABLE passage_fts USING fts5(path,symbol,text,content='passages',content_rowid='id');"
    ).unwrap();
    for root in [&a, &b] {
        db.execute(
            "INSERT INTO roots(path) VALUES(?1)",
            [root.to_str().unwrap()],
        )
        .unwrap();
    }
    let model = SearchModel::load(MODEL, &default_model_dir().unwrap()).unwrap();
    db.execute(
        "INSERT INTO meta VALUES('model_identity',?1)",
        [model.identity()],
    )
    .unwrap();
    let source = a.join("one.rs");
    db.execute(
        "INSERT INTO files VALUES(?1,?2,'old')",
        rusqlite::params![source.to_str().unwrap(), a.to_str().unwrap()],
    )
    .unwrap();
    db.execute("INSERT INTO passages VALUES(1,?1,?2,'old','code',1,1,'old legacy excerpt','old',X'0000803f')", rusqlite::params![source.to_str().unwrap(),a.to_str().unwrap()]).unwrap();
    db.execute("INSERT INTO passage_fts(passage_fts) VALUES('rebuild')", [])
        .unwrap();
    assert!(format!("{:#}", open_read(&path).unwrap_err()).contains("refresh"));
    assert!(
        format!(
            "{:#}",
            refresh(&path, std::slice::from_ref(&a), &model).unwrap_err()
        )
        .contains("refresh every registered root")
    );
    assert_eq!(
        db.query_row(
            "SELECT value FROM meta WHERE key='schema_version'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "1"
    );
    fs::write(b.join("broken.rs"), [0xff]).unwrap();
    assert!(refresh(&path, &[], &model).is_err());
    assert_eq!(
        db.query_row(
            "SELECT value FROM meta WHERE key='schema_version'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "1"
    );
    assert_eq!(
        db.query_row("SELECT text FROM passages", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "old legacy excerpt"
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM passage_fts WHERE passage_fts MATCH 'legacy'",
            [],
            |r| r.get::<_, usize>(0)
        )
        .unwrap(),
        1
    );
    fs::remove_file(b.join("broken.rs")).unwrap();
    refresh(&path, &[], &model).unwrap();
    let upgraded = open_read(&path).unwrap();
    assert_eq!(
        upgraded
            .query_row(
                "SELECT declaration_line FROM passages WHERE symbol='getCandidatePaths'",
                [],
                |r| r.get::<_, usize>(0)
            )
            .unwrap(),
        2
    );
    assert_eq!(
        upgraded
            .query_row(
                "SELECT count(*) FROM passage_fts WHERE passage_fts MATCH 'candidate'",
                [],
                |r| r.get::<_, usize>(0)
            )
            .unwrap(),
        1
    );
    assert_eq!(
        upgraded
            .query_row(
                "SELECT count(*) FROM passage_calls WHERE root=?1 AND name='getCandidatePaths'",
                [b.to_str().unwrap()],
                |r| r.get::<_, usize>(0)
            )
            .unwrap(),
        1
    );
    assert_eq!(
        upgraded
            .query_row(
                "SELECT count(*) FROM passage_calls WHERE root=?1 AND name='getCandidatePaths'",
                [a.to_str().unwrap()],
                |r| r.get::<_, usize>(0)
            )
            .unwrap(),
        0
    );
}
