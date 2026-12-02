mod common;
use anyhow::Result;
use common::*;
use serde_json::Value;
use std::fs;

fn setup() -> Result<Fixture> {
    let fixture = Fixture::new()?;
    let a = fixture.root("a")?;
    let b = fixture.root("b")?;
    fs::create_dir(a.join("src"))?;
    fs::create_dir(b.join("src"))?;
    fs::create_dir(a.join("internal"))?;
    fs::write(
        a.join("src/cache.rs"),
        "fn open() {\n    panic!(\"cache generation mismatch for {}\", id);\n}\n",
    )?;
    fs::write(
        a.join("internal/writer.go"),
        "package writer\nfunc save() {\n    fmt.Errorf(\"cannot persist journal %s: %w\", path, err)\n}\n",
    )?;
    fs::write(
        b.join("src/cache.rs"),
        "fn other() {\n    panic!(\"permission denied\");\n}\n",
    )?;
    fs::write(
        a.join("other.rs"),
        "/*\n\"radical database polarity inversion\"\n*/\n// cache generation mismatch for xx\nfn cache_generation_mismatch() {}\n",
    )?;
    fixture.index(BASE, &[&a, &b])?;
    Ok(fixture)
}

fn trace(fixture: &Fixture, diagnostic: &str, limit: usize) -> Result<Value> {
    Ok(serde_json::from_str(&fixture.success(
        BASE,
        &["trace", "--limit", &limit.to_string(), "--json"],
        diagnostic,
    )?)?)
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn observed_locations_precede_message_matches_and_preserve_frame_order() -> Result<()> {
    let fixture = setup()?;
    let path = fs::canonicalize(fixture.temp.path().join("a/src/cache.rs"))?;
    let result = trace(
        &fixture,
        &format!(
            "panic: cannot persist journal /tmp/x: denied\n  {}:2:7",
            path.display()
        ),
        10,
    )?;
    assert_eq!(array(&result, "hits").len(), 1);
    assert_eq!(result["hits"][0]["reason"], "observed location");
    assert_eq!(result["hits"][0]["line"], 2);
    let result = trace(
        &fixture,
        &format!(
            "internal/writer.go:3 +0x20\n{}:2\ninternal/writer.go:3",
            path.display()
        ),
        10,
    )?;
    assert_eq!(array(&result, "hits").len(), 2);
    assert!(
        result["hits"][0]["path"]
            .as_str()
            .unwrap()
            .ends_with("writer.go")
    );
    assert!(
        result["hits"][1]["path"]
            .as_str()
            .unwrap()
            .ends_with("cache.rs")
    );
    for hit in array(&result, "hits") {
        assert_citation(&fixture, BASE, hit)?;
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn ambiguous_external_out_of_range_and_generic_diagnostics_abstain() -> Result<()> {
    let fixture = setup()?;
    for diagnostic in [
        "src/cache.rs:2",
        "cache.rs:2",
        "/external/src/cache.rs:2",
        "ternal/writer.go:3",
        "internal/writer.go:500",
        "../internal/writer.go:3",
        "src/cache.rs:0",
        "permission denied",
        "panic",
        "unknown cosmic error",
        "radical database polarity inversion",
    ] {
        assert!(
            array(&trace(&fixture, diagnostic, 10)?, "hits").is_empty(),
            "{diagnostic}"
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn formatted_literals_match_without_emitter_for_absent_diagnostics_and_limits_are_explicit()
-> Result<()> {
    let fixture = setup()?;
    for diagnostic in [
        "cache generation mismatch for task-123",
        "cannot persist journal /tmp/log: disk full",
    ] {
        let result = trace(&fixture, diagnostic, 10)?;
        assert_eq!(array(&result, "hits").len(), 1, "{diagnostic}");
        assert_citation(&fixture, BASE, &result["hits"][0])?;
    }
    assert!(
        array(
            &trace(&fixture, "a wholly absent diagnostic emitter", 10)?,
            "hits"
        )
        .is_empty()
    );
    assert!(
        array(
            &trace(&fixture, "cache generation mismatch for task-123", 0)?,
            "hits"
        )
        .is_empty()
    );
    let pipe = format!("{}\ninternal/writer.go:3\n", "x".repeat(70_000));
    let clipped = fixture.output(BASE, &["trace", "--json"], &pipe)?;
    assert!(
        clipped.status.success(),
        "{}",
        String::from_utf8_lossy(&clipped.stderr)
    );
    assert!(
        String::from_utf8_lossy(&clipped.stderr).contains("retained the final 64 KiB of stdin")
    );
    let result: Value = serde_json::from_slice(&clipped.stdout)?;
    assert_eq!(array(&result, "hits").len(), 1);
    assert!(
        result["hits"][0]["path"]
            .as_str()
            .unwrap()
            .ends_with("internal/writer.go")
    );
    let oversized = "x".repeat(65537);
    assert!(
        !fixture
            .output(BASE, &["trace", &oversized, "--json"], "")?
            .status
            .success()
    );
    let result = trace(&fixture, "internal/writer.go:3\ninternal/writer.go:2", 1)?;
    assert_eq!(array(&result, "hits").len(), 1);
    assert_eq!(result["truncated"], true);
    Ok(())
}
