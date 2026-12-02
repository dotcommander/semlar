use anyhow::Result;
use rusqlite::{Connection, params};
use sem::{analog, evidence};
use std::path::{Path, PathBuf};

struct Fixture {
    _temp: tempfile::TempDir,
    path: PathBuf,
    db: Connection,
    source: String,
}

fn fixture() -> Result<Fixture> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("analog.sqlite");
    let db = Connection::open(&path)?;
    db.execute_batch(
        "CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
         INSERT INTO meta VALUES('schema_version','2');
         CREATE TABLE roots(path TEXT PRIMARY KEY);
         INSERT INTO roots VALUES('/a'),('/b'),('/c'),('/empty');
         CREATE TABLE files(path TEXT PRIMARY KEY,hash TEXT NOT NULL);
         INSERT INTO files VALUES('/a/source.rs','unused'),('/b/target.rs','unused'),
            ('/c/elsewhere.rs','unused'),('/a/tests.rs','unused'),('/b/tests.rs','unused');
         CREATE TABLE passages(id INTEGER PRIMARY KEY,root TEXT,path TEXT,symbol TEXT,kind TEXT,
            start_line INTEGER,end_line INTEGER,text TEXT,signature TEXT,declaration_line INTEGER,vector BLOB);
         CREATE INDEX passages_symbol ON passages(symbol,root);
         CREATE TABLE passage_calls(passage_id INTEGER,root TEXT,name TEXT);
         INSERT INTO passage_calls VALUES(4,'/a','load'),(5,'/b','fetch'),(5,'/a','load');",
    )?;
    let entries = [
        (
            1,
            "/a",
            "/a/source.rs",
            "load",
            "code",
            1,
            3,
            "fn load() { read_record(); }",
            "fn load()",
            1,
            vec![1.0, 0.0],
        ),
        (
            2,
            "/b",
            "/b/target.rs",
            "fetch",
            "code",
            1,
            3,
            "fn fetch() { read_record(); }",
            "fn fetch()",
            1,
            vec![0.9, 0.1],
        ),
        (
            3,
            "/c",
            "/c/elsewhere.rs",
            "load",
            "code",
            1,
            3,
            "fn load() { read_record(); }",
            "fn load()",
            1,
            vec![1.0, 0.0],
        ),
        (
            4,
            "/a",
            "/a/tests.rs",
            "test_load",
            "test",
            1,
            3,
            "fn test_load() { load(); }",
            "fn test_load()",
            1,
            vec![0.0, 1.0],
        ),
        (
            5,
            "/b",
            "/b/tests.rs",
            "test_fetch",
            "test",
            1,
            3,
            "fn test_fetch() { fetch(); }",
            "fn test_fetch()",
            1,
            vec![0.0, 1.0],
        ),
        (
            6,
            "/b",
            "/b/target.rs",
            "load",
            "code",
            10,
            12,
            "fn load() { unrelated(); }",
            "fn load()",
            10,
            vec![0.1, 0.9],
        ),
        (
            7,
            "/b",
            "/b/target.rs",
            "fetch",
            "code",
            4,
            5,
            "read_record continuation",
            "fn fetch()",
            1,
            vec![0.8, 0.2],
        ),
    ];
    for (id, root, file, symbol, kind, start, end, text, signature, declaration, vector) in entries
    {
        let bytes: Vec<u8> = vector.into_iter().flat_map(f32::to_le_bytes).collect();
        db.execute(
            "INSERT INTO passages VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![
                id,
                root,
                file,
                symbol,
                kind,
                start,
                end,
                text,
                signature,
                declaration,
                bytes
            ],
        )?;
    }
    let source = evidence::handle(1, "/a/source.rs", 1, 3, "fn load() { read_record(); }");
    Ok(Fixture {
        _temp: temp,
        path,
        db,
        source,
    })
}

#[test]
fn finds_differently_named_counterpart_only_in_chosen_root_without_models() -> Result<()> {
    let fixture = fixture()?;
    let result = analog::analog(&fixture.path, &fixture.source, Path::new("/b"), 10)?;
    assert_eq!(result.target_root, "/b");
    assert_eq!(result.source.signature, "fn load()");
    assert_eq!(result.matches.len(), 2); // Continuations deduplicate by declaration.
    let first = &result.matches[0];
    assert_eq!(first.target.evidence.symbol, "fetch");
    assert_eq!(first.target.signature, "fn fetch()");
    assert!(first.similarity > result.matches[1].similarity);
    assert!(
        result
            .matches
            .iter()
            .all(|candidate| candidate.target.evidence.root == "/b")
    );
    assert_eq!(
        evidence::get(&fixture.path, &first.target.evidence.handle, 0)?.text,
        "fn fetch() { read_record(); }"
    );
    assert!(
        first
            .reasons
            .iter()
            .any(|reason| reason.contains("vector cosine"))
    );
    assert!(
        !first
            .reasons
            .iter()
            .any(|reason| reason.contains("same indexed symbol"))
    );
    assert_eq!(result.source.tests.len(), 1);
    assert_eq!(result.source.tests[0].path, "/a/tests.rs");
    assert_eq!(first.target.tests.len(), 1);
    assert_eq!(first.target.tests[0].path, "/b/tests.rs");
    let rendered = result.to_string();
    for expected in [
        "fn load()",
        "fn fetch()",
        "read_record();",
        "call-name evidence",
        "not proof",
    ] {
        assert!(rendered.contains(expected), "missing {expected}");
    }
    assert_eq!(
        analog::analog(&fixture.path, &fixture.source, Path::new("/b"), 1)?
            .matches
            .len(),
        1
    );
    Ok(())
}

#[test]
fn rejects_bad_handles_scope_and_limits() -> Result<()> {
    let fixture = fixture()?;
    for handle in ["", "1", "sem1-no-id-abcdef"] {
        assert!(analog::analog(&fixture.path, handle, Path::new("/b"), 5).is_err());
    }
    assert!(
        analog::analog(&fixture.path, &fixture.source, Path::new("/a"), 5)
            .unwrap_err()
            .to_string()
            .contains("differ")
    );
    assert!(
        analog::analog(
            &fixture.path,
            &fixture.source,
            Path::new("/unregistered-target"),
            5
        )
        .unwrap_err()
        .to_string()
        .contains("not registered")
    );
    for limit in [0, 101, usize::MAX] {
        assert!(analog::analog(&fixture.path, &fixture.source, Path::new("/b"), limit).is_err());
    }
    fixture
        .db
        .execute("UPDATE passages SET text='changed' WHERE id=1", [])?;
    assert!(
        analog::analog(&fixture.path, &fixture.source, Path::new("/b"), 5)
            .unwrap_err()
            .to_string()
            .contains("passage has changed")
    );
    Ok(())
}

#[test]
fn empty_roots_and_nonpositive_similarity_return_honest_empty_results() -> Result<()> {
    let fixture = fixture()?;
    let result = analog::analog(&fixture.path, &fixture.source, Path::new("/empty"), 5)?;
    assert!(result.matches.is_empty());
    assert!(result.to_string().contains("No positively similar"));
    let negative: Vec<u8> = [-1.0_f32, 0.0]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
    fixture
        .db
        .execute("UPDATE passages SET vector=?1 WHERE root='/b'", [negative])?;
    assert!(
        analog::analog(&fixture.path, &fixture.source, Path::new("/b"), 5)?
            .matches
            .is_empty()
    );
    Ok(())
}

#[test]
fn ambiguous_declarations_do_not_claim_direct_tests() -> Result<()> {
    let fixture = fixture()?;
    fixture.db.execute("INSERT INTO passages SELECT 8,root,path,symbol,kind,20,21,text,signature,20,vector FROM passages WHERE id=2",[])?;
    let result = analog::analog(&fixture.path, &fixture.source, Path::new("/b"), 5)?;
    assert!(
        result
            .matches
            .iter()
            .filter(|m| m.target.evidence.symbol == "fetch")
            .all(|m| m.target.tests.is_empty())
    );
    Ok(())
}

#[test]
fn malformed_or_zero_vectors_fail_without_model_fallback() -> Result<()> {
    let fixture = fixture()?;
    fixture
        .db
        .execute("UPDATE passages SET vector=x'0000' WHERE id=2", [])?;
    assert!(analog::analog(&fixture.path, &fixture.source, Path::new("/b"), 5).is_err());
    let wrong_dimension = 1.0_f32.to_le_bytes().to_vec();
    fixture.db.execute(
        "UPDATE passages SET vector=?1 WHERE id=2",
        [wrong_dimension],
    )?;
    assert!(
        analog::analog(&fixture.path, &fixture.source, Path::new("/b"), 5)
            .unwrap_err()
            .to_string()
            .contains("wrong vector dimension")
    );
    let zero = vec![0_u8; 8];
    fixture
        .db
        .execute("UPDATE passages SET vector=?1 WHERE id=1", [zero])?;
    assert!(
        analog::analog(&fixture.path, &fixture.source, Path::new("/b"), 5)
            .unwrap_err()
            .to_string()
            .contains("zero vector")
    );
    Ok(())
}
