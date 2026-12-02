use anyhow::Result;
use rusqlite::{Connection, params};
use sem::{evidence, trace};
use std::path::PathBuf;

fn fixture() -> Result<(tempfile::TempDir, PathBuf, Connection)> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("trace.sqlite");
    let db = Connection::open(&path)?;
    db.execute_batch(
        "CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
         INSERT INTO meta VALUES('schema_version','2');
         CREATE TABLE files(path TEXT PRIMARY KEY,hash TEXT NOT NULL);
         CREATE TABLE passages(id INTEGER PRIMARY KEY,root TEXT,path TEXT,symbol TEXT,kind TEXT,
             start_line INTEGER,end_line INTEGER,text TEXT);
         CREATE INDEX passages_path ON passages(path);
         CREATE VIRTUAL TABLE passage_fts USING fts5(path,symbol,text,identifiers,signature);",
    )?;
    add(
        &db,
        1,
        "/a/src/cache.rs",
        10,
        12,
        "fn open() {\n    panic!(\"cache generation mismatch for {}\", id);\n}",
    )?;
    add(
        &db,
        2,
        "/a/internal/writer.go",
        20,
        22,
        "func save() {\n    fmt.Errorf(\"cannot persist journal %s: %w\", path, err)\n}",
    )?;
    add(
        &db,
        3,
        "/b/src/cache.rs",
        10,
        12,
        "fn other() {\n    panic!(\"permission denied\");\n}",
    )?;
    add(
        &db,
        4,
        "/a/other.rs",
        1,
        3,
        "// cache generation mismatch for xx\nfn cache_generation_mismatch() {}\n// \"cannot persist journal anything\"",
    )?;
    Ok((temp, path, db))
}

fn add(db: &Connection, id: i64, path: &str, start: usize, end: usize, text: &str) -> Result<()> {
    db.execute("INSERT OR IGNORE INTO files VALUES(?1,'unused')", [path])?;
    db.execute(
        "INSERT INTO passages VALUES(?1,'/a',?2,'work','code',?3,?4,?5)",
        params![id, path, start, end, text],
    )?;
    db.execute("INSERT INTO passage_fts(rowid,path,symbol,text,identifiers,signature) VALUES(?1,?2,'work',?3,'','')", params![id,path,text])?;
    Ok(())
}

#[test]
fn observed_locations_precede_messages_and_carry_valid_handles() -> Result<()> {
    let (_temp, path, _db) = fixture()?;
    let result = trace::trace(
        &path,
        "panic: cannot persist journal /tmp/x: denied\n  /a/src/cache.rs:11:7",
        10,
    )?;
    assert_eq!(result.hits.len(), 1);
    let hit = &result.hits[0];
    assert_eq!(
        (&*hit.path, hit.line, hit.start_line, hit.end_line),
        ("/a/src/cache.rs", 11, 10, 12)
    );
    assert_eq!(hit.reason, "observed location");
    assert_eq!(hit.matched_fragment, "/a/src/cache.rs:11:7");
    assert_eq!(evidence::get(&path, &hit.handle, 0)?.text, hit.text);
    assert!(result.to_string().contains("/a/src/cache.rs:11"));
    Ok(())
}

#[test]
fn relative_locations_use_components_and_preserve_multiple_frame_order() -> Result<()> {
    let (_temp, path, _db) = fixture()?;
    let result = trace::trace(
        &path,
        "internal/writer.go:21 +0x20\n/a/src/cache.rs:12\ninternal/writer.go:21",
        10,
    )?;
    assert_eq!(
        result
            .hits
            .iter()
            .map(|hit| (&*hit.path, hit.line))
            .collect::<Vec<_>>(),
        [("/a/internal/writer.go", 21), ("/a/src/cache.rs", 12)]
    );
    for diagnostic in [
        "writer.go:21",
        "./internal/writer.go:21",
        "(internal/writer.go:21:4)",
    ] {
        assert_eq!(
            trace::trace(&path, diagnostic, 10)?.hits.len(),
            1,
            "{diagnostic}"
        );
    }
    Ok(())
}

#[test]
fn rejects_ambiguous_external_non_component_and_out_of_range_locations() -> Result<()> {
    let (_temp, path, _db) = fixture()?;
    for diagnostic in [
        "src/cache.rs:11",
        "cache.rs:11",
        "/external/src/cache.rs:11",
        "ternal/writer.go:21",
        "internal/writer.go:500",
        "../internal/writer.go:21",
        "/a/src/cache.rs:0",
    ] {
        assert!(
            trace::trace(&path, diagnostic, 10)?.hits.is_empty(),
            "{diagnostic}"
        );
    }
    Ok(())
}

#[test]
fn formatted_literals_match_message_evidence_without_models_or_working_files() -> Result<()> {
    let (_temp, path, _db) = fixture()?;
    for (diagnostic, expected_path, line) in [
        (
            "thread 'main' panicked: cache generation mismatch for 987",
            "/a/src/cache.rs",
            11,
        ),
        (
            "error: cannot persist journal /tmp/log: disk full",
            "/a/internal/writer.go",
            21,
        ),
    ] {
        let result = trace::trace(&path, diagnostic, 10)?;
        assert_eq!(result.hits.len(), 1, "{diagnostic}");
        assert_eq!(
            (&*result.hits[0].path, result.hits[0].line),
            (expected_path, line)
        );
        assert_eq!(result.hits[0].reason, "literal message");
        assert!(!result.hits[0].matched_fragment.is_empty());
    }
    Ok(())
}

#[test]
fn abstains_for_generic_unknown_and_stack_metadata() -> Result<()> {
    let (_temp, path, _db) = fixture()?;
    for diagnostic in [
        "permission denied",
        "error: not found",
        "panic: runtime error: invalid memory address or nil pointer dereference",
        "goroutine cache generation mismatch for 123",
        "at cache generation mismatch for 123",
        "cache_generation_mismatch",
        "unknown kitten could not frobnicate",
        "",
    ] {
        assert!(
            trace::trace(&path, diagnostic, 10)?.hits.is_empty(),
            "{diagnostic}"
        );
    }
    Ok(())
}

#[test]
fn bounded_output_and_oversized_input_are_explicit() -> Result<()> {
    let (_temp, path, _db) = fixture()?;
    let result = trace::trace(&path, "/a/src/cache.rs:11\ninternal/writer.go:21", 1)?;
    assert_eq!(result.hits.len(), 1);
    assert!(result.truncated);
    assert!(result.to_string().contains("Results limited"));
    assert!(
        trace::trace(&path, "/a/src/cache.rs:11", 0)?
            .hits
            .is_empty()
    );
    assert!(trace::trace(&path, &"x".repeat(65537), 10).is_err());
    assert!(
        trace::trace(&path, "unmatched diagnostic", usize::MAX)?
            .to_string()
            .contains("No supported source match")
    );
    Ok(())
}

#[test]
fn block_comments_do_not_supply_message_evidence_and_unicode_separators_are_safe() -> Result<()> {
    let (_temp, path, db) = fixture()?;
    add(
        &db,
        90,
        "/a/comment.rs",
        1,
        4,
        "/*\n\"radical database polarity inversion\"\n*/\nfn work() {}",
    )?;
    assert!(
        trace::trace(&path, "radical database polarity inversion", 10)?
            .hits
            .is_empty()
    );
    let result = trace::trace(&path, "位置\u{2003}internal/writer.go:21", 10)?;
    assert_eq!(result.hits.len(), 1);
    Ok(())
}
