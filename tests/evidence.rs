use anyhow::Result;
use sem::evidence;
use std::fs;

#[test]
fn cited_handles_survive_reads_and_reject_reused_rows_and_changed_sources() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let source = temp.path().join("work.rs");
    let contents = "// prelude\nfn work() {}\n// surrounding detail\n// footer\n";
    fs::write(&source, contents)?;
    let path = source.to_str().unwrap();
    let db_path = temp.path().join("index.sqlite");
    let db = rusqlite::Connection::open(&db_path)?;
    db.execute_batch(
        "CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
         INSERT INTO meta VALUES('schema_version','2');
         CREATE TABLE files(path TEXT PRIMARY KEY,hash TEXT NOT NULL);
         CREATE TABLE passages(id INTEGER PRIMARY KEY,root TEXT,path TEXT,symbol TEXT,kind TEXT,
            start_line INTEGER,end_line INTEGER,text TEXT);",
    )?;
    db.execute(
        "INSERT INTO files VALUES(?1,?2)",
        rusqlite::params![path, blake3::hash(contents.as_bytes()).to_hex().to_string()],
    )?;
    db.execute(
        "INSERT INTO passages VALUES(1,'/project',?1,'work','code',2,2,'fn work() {}')",
        [path],
    )?;
    let handle = evidence::handle(1, path, 2, 2, "fn work() {}");
    let original = evidence::get(&db_path, &handle, 0)?;
    assert_eq!(original.text, "fn work() {}");
    let widened = evidence::get(&db_path, &handle, 1)?;
    assert_eq!((widened.start_line, widened.end_line), (1, 3));
    assert_eq!(
        widened.text,
        "// prelude\nfn work() {}\n// surrounding detail\n"
    );
    let full = evidence::get(&db_path, &handle, usize::MAX)?;
    assert_eq!((full.start_line, full.end_line), (1, 4));
    assert_eq!(full.text, contents);
    fs::write(&source, "// replacement\nfn different() {}\n")?;
    assert_eq!(evidence::get(&db_path, &handle, 0)?.text, original.text);
    assert!(
        evidence::get(&db_path, &handle, 1)
            .unwrap_err()
            .to_string()
            .contains("source has changed")
    );
    fs::remove_file(&source)?;
    assert_eq!(evidence::get(&db_path, &handle, 0)?.text, original.text);
    db.execute("UPDATE passages SET text='replacement' WHERE id=1", [])?;
    assert!(
        evidence::get(&db_path, &handle, 0)
            .unwrap_err()
            .to_string()
            .contains("passage has changed")
    );
    db.execute("DELETE FROM passages", [])?;
    assert!(
        evidence::get(&db_path, &handle, 0)
            .unwrap_err()
            .to_string()
            .contains("unavailable")
    );
    for invalid in ["", "1", "sem1-0-abcdef", "sem1-no-id-abcdef"] {
        assert!(evidence::get(&db_path, invalid, 0).is_err());
    }
    Ok(())
}

fn outline_fixture() -> Result<(tempfile::TempDir, std::path::PathBuf, rusqlite::Connection)> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("outline.sqlite");
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch(
        "CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
         INSERT INTO meta VALUES('schema_version','2');
         CREATE TABLE files(path TEXT PRIMARY KEY,hash TEXT NOT NULL);
         CREATE TABLE passages(id INTEGER PRIMARY KEY,root TEXT,path TEXT,symbol TEXT,kind TEXT,
             start_line INTEGER,end_line INTEGER,text TEXT,signature TEXT,declaration_line INTEGER);
         CREATE INDEX passages_path ON passages(path);
         CREATE INDEX passages_symbol ON passages(symbol,root);
         CREATE TABLE passage_calls(passage_id INTEGER,root TEXT,name TEXT);
         CREATE INDEX passage_calls_name ON passage_calls(root,name);
         INSERT INTO files VALUES('/a/src.rs','unused'),('/a/tests.rs','unused'),
             ('/b/src.rs','unused'),('/b/tests.rs','unused'),('/a/note.md','unused');
         INSERT INTO passages VALUES
             (1,'/a','/a/src.rs','','code',1,1,'// prelude','',0),
             (2,'/a','/a/src.rs','work','code',10,15,'fn work() {','fn work()',10),
             (8,'/a','/a/src.rs','work','code',16,30,'work continuation','fn work()',10),
             (6,'/a','/a/src.rs','alpha','code',3,5,'fn alpha() {}','fn alpha()',3),
             (9,'/a','/a/src.rs','clash','code',40,45,'fn clash() {}','fn clash()',40),
             (10,'/a','/a/src.rs','clash','code',50,55,'fn clash() {}','fn clash()',50),
             (11,'/a','/a/src.rs','shared','code',60,65,'fn shared() {}','fn shared()',60),
             (21,'/a','/a/tests.rs','test_work','test',1,2,'#[test] fn test_work() {','fn test_work()',1),
             (22,'/a','/a/tests.rs','test_work','test',3,4,'work(); work(); }','fn test_work()',1),
             (23,'/a','/a/tests.rs','test_clash','test',5,6,'fn test_clash() { clash(); }','fn test_clash()',5),
             (24,'/a','/a/tests.rs','shared','test',7,8,'fn shared() {}','fn shared()',7),
             (25,'/a','/a/tests.rs','test_shared','test',9,10,'fn test_shared() { shared(); }','fn test_shared()',9),
             (26,'/a','/a/tests.rs','','test',11,12,'work();','',0),
             (31,'/b','/b/src.rs','work','code',1,2,'fn work() {}','fn work()',1),
             (32,'/b','/b/tests.rs','test_work','test',1,2,'fn test_work() { work(); }','fn test_work()',1),
             (40,'/a','/a/note.md','Overview','note',1,2,'# Overview','',0);
         INSERT INTO passage_calls VALUES
             (22,'/a','work'),(21,'/a','work'),(23,'/a','clash'),(25,'/a','shared'),
             (26,'/a','work'),(32,'/b','work'),(32,'/a','work');",
    )?;
    Ok((temp, path, db))
}

#[test]
fn outline_orders_declarations_and_returns_direct_same_root_test_handles() -> Result<()> {
    let (_temp, path, _db) = outline_fixture()?;
    // No source files or model assets exist: navigation uses committed metadata.
    let cited = evidence::handle(8, "/a/src.rs", 16, 30, "work continuation");
    let outline = evidence::outline(&path, &cited)?;
    assert_eq!(
        (
            &outline.handle,
            outline.root.as_str(),
            outline.path.as_str()
        ),
        (&cited, "/a", "/a/src.rs")
    );
    assert_eq!(
        outline
            .declarations
            .iter()
            .map(|d| d.symbol.as_str())
            .collect::<Vec<_>>(),
        ["alpha", "work", "clash", "clash", "shared"]
    );
    let work = &outline.declarations[1];
    assert_eq!(work.signature, "fn work()");
    assert_eq!(work.kind, "code");
    assert_eq!(
        (work.declaration_line, work.start_line, work.end_line),
        (10, 10, 15)
    );
    assert_eq!(
        work.handle,
        evidence::handle(2, "/a/src.rs", 10, 15, "fn work() {")
    );
    assert_eq!(evidence::get(&path, &work.handle, 0)?.text, "fn work() {");
    assert_eq!(work.tests.len(), 1);
    let test = &work.tests[0];
    assert_eq!(
        (
            test.root.as_str(),
            test.path.as_str(),
            test.symbol.as_str(),
            test.kind.as_str()
        ),
        ("/a", "/a/tests.rs", "test_work", "test")
    );
    assert_eq!(test.signature, "fn test_work()");
    assert_eq!(
        (test.declaration_line, test.start_line, test.end_line),
        (1, 1, 2)
    );
    assert_eq!(
        test.handle,
        evidence::handle(21, "/a/tests.rs", 1, 2, "#[test] fn test_work() {")
    );
    assert_eq!(evidence::get(&path, &test.handle, 0)?.symbol, "test_work");
    assert!(
        outline
            .declarations
            .iter()
            .filter(|d| d.symbol != "work")
            .all(|d| d.tests.is_empty())
    );
    Ok(())
}

#[test]
fn outline_uses_continuation_calls_and_checks_root_wide_ambiguity() -> Result<()> {
    let (_temp, path, db) = outline_fixture()?;
    let cited = evidence::handle(1, "/a/src.rs", 1, 1, "// prelude");
    db.execute("DELETE FROM passage_calls WHERE passage_id=21", [])?;
    let outline = evidence::outline(&path, &cited)?;
    assert_eq!(outline.declarations[1].tests.len(), 1);
    // A same-name declaration in a second file makes the root ambiguous.
    db.execute("INSERT INTO passages VALUES(50,'/a','/a/tests.rs','work','code',20,21,'fn work() {}','fn work()',20)", [])?;
    let outline = evidence::outline(&path, &cited)?;
    assert!(outline.declarations[1].tests.is_empty());
    Ok(())
}

#[test]
fn outline_rejects_stale_or_invalid_handles_and_accepts_non_declaration_citations() -> Result<()> {
    let (_temp, path, db) = outline_fixture()?;
    let note = evidence::handle(40, "/a/note.md", 1, 2, "# Overview");
    assert!(evidence::outline(&path, &note)?.declarations.is_empty());
    for invalid in ["", "1", "sem1-0-abcdef", "sem1-no-id-abcdef"] {
        assert!(evidence::outline(&path, invalid).is_err());
    }
    db.execute("UPDATE passages SET text='replacement' WHERE id=40", [])?;
    assert!(
        evidence::outline(&path, &note)
            .unwrap_err()
            .to_string()
            .contains("passage has changed")
    );
    db.execute("DELETE FROM passages WHERE id=40", [])?;
    assert!(
        evidence::outline(&path, &note)
            .unwrap_err()
            .to_string()
            .contains("unavailable")
    );
    Ok(())
}
