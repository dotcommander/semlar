use anyhow::Result;
use rusqlite::{Connection, params};
use sem::{
    evidence,
    relocate::{self, RelocateStatus},
};
use std::path::PathBuf;

fn fixture() -> Result<(tempfile::TempDir, PathBuf, Connection)> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("index.sqlite");
    let db = Connection::open(&path)?;
    db.execute_batch(
        "CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
         INSERT INTO meta VALUES('schema_version','2');
         CREATE TABLE files(path TEXT PRIMARY KEY,hash TEXT NOT NULL);
         CREATE TABLE passages(id INTEGER PRIMARY KEY,root TEXT,path TEXT,symbol TEXT,kind TEXT,
            start_line INTEGER,end_line INTEGER,text TEXT,signature TEXT);
         CREATE TABLE passage_history(sequence INTEGER PRIMARY KEY,handle TEXT UNIQUE,
            root TEXT,path TEXT,symbol TEXT,kind TEXT,signature_hash TEXT,start_line INTEGER,
            end_line INTEGER,declaration_line INTEGER,content_hash TEXT,normalized_hash TEXT);
         INSERT INTO files VALUES('/a/old.rs','unused'),('/a/new.rs','unused'),('/a/duplicate.rs','unused'),('/b/copy.rs','unused');",
    )?;
    Ok((temp, path, db))
}

fn passage(
    db: &Connection,
    id: i64,
    root: &str,
    path: &str,
    symbol: &str,
    text: &str,
    signature: &str,
) -> Result<String> {
    db.execute(
        "INSERT INTO passages VALUES(?1,?2,?3,?4,'code',1,1,?5,?6)",
        params![id, root, path, symbol, text, signature],
    )?;
    Ok(evidence::handle(id, path, 1, 1, text))
}

fn retired(db: &Connection, text: &str, signature: &str) -> Result<String> {
    let handle = evidence::handle(1, "/a/old.rs", 1, 1, text);
    let signature_hash = blake3::hash(signature.as_bytes()).to_hex().to_string();
    let content_hash = blake3::hash(text.as_bytes()).to_hex().to_string();
    db.execute(
        "INSERT INTO passage_history VALUES(1,?1,'/a','/a/old.rs','work','code',?2,1,1,1,?3,'')",
        params![handle, signature_hash, content_hash],
    )?;
    Ok(handle)
}

#[test]
fn current_validation_precedes_history_and_invalid_handles_fail() -> Result<()> {
    let (_temp, path, db) = fixture()?;
    let handle = passage(
        &db,
        1,
        "/a",
        "/a/old.rs",
        "work",
        "fn work() {}",
        "fn work()",
    )?;
    let found = relocate::relocate(&path, &handle, 3)?;
    assert!(matches!(found.status, RelocateStatus::Current));
    assert_eq!(found.current.unwrap().handle, handle);
    assert!(found.candidates.is_empty());
    for invalid in ["", "sem1-0-abcdef", "sem1-1-nope", "sem2-1-abcdef"] {
        assert!(relocate::relocate(&path, invalid, 3).is_err());
    }
    assert!(relocate::relocate(&path, &handle, 0).is_err());
    Ok(())
}

#[test]
fn stale_citations_rank_exact_before_signature_keep_duplicates_and_root_boundary() -> Result<()> {
    let (_temp, path, db) = fixture()?;
    let old = retired(&db, "fn work() { old(); }", "fn work()")?;
    // Reusing the old row is insufficient; get must remain strict.
    passage(
        &db,
        1,
        "/a",
        "/a/old.rs",
        "work",
        "fn work() { changed(); }",
        "fn work()",
    )?;
    let exact = passage(
        &db,
        2,
        "/a",
        "/a/new.rs",
        "work",
        "fn work() { old(); }",
        "fn work()",
    )?;
    passage(
        &db,
        3,
        "/a",
        "/a/duplicate.rs",
        "work",
        "fn work() { old(); }",
        "fn work()",
    )?;
    passage(
        &db,
        4,
        "/b",
        "/b/copy.rs",
        "work",
        "fn work() { old(); }",
        "fn work()",
    )?;
    assert!(evidence::get(&path, &old, 0).is_err());
    let found = relocate::relocate(&path, &old, 1)?;
    assert!(matches!(found.status, RelocateStatus::Suggestions));
    assert_eq!(found.total_candidates, 3);
    assert!(found.ambiguous);
    assert_eq!(found.candidates.len(), 1);
    assert_eq!(found.candidates[0].score, 100);
    assert!(
        found.candidates[0]
            .evidence
            .iter()
            .any(|s| s.contains("exact excerpt"))
    );
    let all = relocate::relocate(&path, &old, 10)?;
    assert_eq!(all.candidates.last().unwrap().score, 80);
    assert!(all.candidates.iter().all(|c| c.root == "/a"));
    assert!(all.candidates.iter().any(|c| c.handle == exact));
    assert!(found.to_string().contains("ambiguous"));
    assert_eq!(serde_json::to_value(&found)?["status"], "suggestions");
    Ok(())
}

#[test]
fn absent_or_evicted_history_abstains_without_rebinding() -> Result<()> {
    let (_temp, path, db) = fixture()?;
    let old = evidence::handle(1, "/a/old.rs", 1, 1, "old");
    passage(&db, 1, "/a", "/a/new.rs", "work", "new", "fn work()")?;
    for drop_history in [false, true] {
        if drop_history {
            db.execute("DROP TABLE passage_history", [])?;
        }
        let found = relocate::relocate(&path, &old, 5)?;
        assert!(matches!(found.status, RelocateStatus::HistoryUnavailable));
        assert!(found.candidates.is_empty());
        assert!(found.current.is_none());
        assert!(found.message.contains("predate"));
        assert!(found.message.contains("evicted"));
    }
    Ok(())
}

#[test]
fn retained_deletion_without_supported_candidates_is_explicit() -> Result<()> {
    let (_temp, path, db) = fixture()?;
    let old = retired(&db, "fn work() {}", "fn work()")?;
    let found = relocate::relocate(&path, &old, 5)?;
    assert!(matches!(found.status, RelocateStatus::NoCandidates));
    assert!(found.previous.is_some());
    assert_eq!(found.total_candidates, 0);
    Ok(())
}

#[test]
fn refresh_records_moves_renames_deletions_and_rolls_back_failed_history() -> Result<()> {
    use sem::{MODEL, SearchModel, default_model_dir, store};
    use std::fs;
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("root");
    fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    let original = root.join("old.rs");
    fs::write(&original, "fn work() { println!(\"hello\"); }\n")?;
    let db_path = temp.path().join("index.sqlite");
    let model = SearchModel::load(MODEL, &default_model_dir()?)?;
    store::refresh(&db_path, std::slice::from_ref(&root), &model)?;
    let citation = |path: &std::path::Path| -> Result<String> {
        let db = store::open_read(&db_path)?;
        Ok(db.query_row(
            "SELECT id,start_line,end_line,text FROM passages WHERE path=?1 ORDER BY id LIMIT 1",
            [path.to_str().unwrap()],
            |r| {
                Ok(evidence::handle(
                    r.get(0)?,
                    path.to_str().unwrap(),
                    r.get(1)?,
                    r.get(2)?,
                    &r.get::<_, String>(3)?,
                ))
            },
        )?)
    };
    let old = citation(&original)?;
    let moved = root.join("moved.rs");
    fs::rename(&original, &moved)?;
    let stats = store::refresh(&db_path, std::slice::from_ref(&root), &model)?;
    assert_eq!(stats.new_embeddings, 0);
    let found = relocate::relocate(&db_path, &old, 5)?;
    assert_eq!(found.candidates[0].score, 100);
    assert_eq!(found.candidates[0].path, moved.to_str().unwrap());
    assert!(evidence::get(&db_path, &old, 0).is_err());
    let before_rename = citation(&moved)?;
    fs::write(&moved, "fn renamed() { println!(\"hello\"); }\n")?;
    store::refresh(&db_path, std::slice::from_ref(&root), &model)?;
    let found = relocate::relocate(&db_path, &before_rename, 5)?;
    assert_eq!(found.candidates[0].score, 50);
    assert_eq!(found.candidates[0].symbol, "renamed");
    let before_delete = citation(&moved)?;
    fs::remove_file(&moved)?;
    let broken = root.join("broken.rs");
    fs::write(&broken, [0xff])?;
    assert!(store::refresh(&db_path, std::slice::from_ref(&root), &model).is_err());
    assert!(matches!(
        relocate::relocate(&db_path, &before_delete, 5)?.status,
        RelocateStatus::Current
    ));
    fs::remove_file(&broken)?;
    store::refresh(&db_path, std::slice::from_ref(&root), &model)?;
    let found = relocate::relocate(&db_path, &before_delete, 5)?;
    assert!(matches!(found.status, RelocateStatus::NoCandidates));
    assert!(found.previous.is_some());
    Ok(())
}
