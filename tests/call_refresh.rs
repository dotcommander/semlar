mod common;

use anyhow::Result;
use common::*;
use std::fs;

#[test]
#[ignore = "requires PostgreSQL and the pinned base model"]
fn incomplete_source_does_not_prevent_valid_neighbor_publication() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("incomplete")?;
    for (path, source) in [
        ("broken.rs", "fn before() { queue.run(); }\nfn broken("),
        (
            "broken.go",
            "package p\nfunc before() { queue.run() }\nfunc broken(",
        ),
        (
            "broken.ts",
            "function before() { queue.run(); }\nfunction broken(",
        ),
        (
            "broken.tsx",
            "function before() { queue.run(); return <div/>; }\nfunction broken(",
        ),
        (
            "broken.js",
            "function before() { queue.run(); }\nfunction broken(",
        ),
        (
            "broken.php",
            "<?php function before() { $queue->run(); }\nfunction broken(",
        ),
        ("broken.py", "def before():\n    queue.run()\ndef broken("),
        ("neighbor.py", "def neighbor():\n    client.deliver()\n"),
    ] {
        fs::write(root.join(path), source)?;
    }
    fixture.index(BASE, &[&root])?;
    assert_eq!(fixture.sql("SELECT count(*) FROM files")?, "8");
    assert_eq!(fixture.sql("SELECT count(*) FROM call_occurrences WHERE path LIKE '%neighbor.py' AND target='client.deliver'")?, "1");
    assert_eq!(
        fixture.sql("SELECT count(*) FROM call_occurrences WHERE start_byte >= end_byte")?,
        "0"
    );
    assert_eq!(fixture.sql("SELECT count(*) FROM file_declarations WHERE start_byte >= end_byte OR body_start_byte < start_byte OR body_end_byte > end_byte")?, "0");
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and the pinned base model"]
fn versioned_refresh_backfills_occurrences_and_preserves_existing_citations() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("backfill")?;
    fs::write(
        root.join("work.ts"),
        include_str!("../fixtures/call-sites.ts"),
    )?;
    fixture.index(BASE, &[&root])?;
    let cited = fixture.hit(BASE, "deliver")?;
    // Reproduce the populated state of a pre-occurrence index after its schema
    // migration. Existing immutable citation rows stay available throughout.
    fixture.sql(
        "DELETE FROM call_occurrences; DELETE FROM file_declarations;
         UPDATE roots SET chunker_version='passages-v2';
         UPDATE meta SET value='passages-v2' WHERE key='chunk_version'",
    )?;
    let unavailable = fixture.output(BASE, &["trace", "--call", "dispatchJob", "--json"], "")?;
    assert!(!unavailable.status.success());
    assert!(String::from_utf8_lossy(&unavailable.stderr).contains("needs refreshing"));
    assert_eq!(
        fixture.json(BASE, &["get", handle(&cited), "--json"])?["text"],
        cited["text"]
    );
    fixture.index(BASE, &[&root])?;
    assert_eq!(fixture.sql("SELECT count(*) FROM call_occurrences")?, "2");
    assert_eq!(fixture.hit(BASE, "deliver")?["handle"], cited["handle"]);
    assert_eq!(
        fixture.json(BASE, &["get", handle(&cited), "--json"])?["text"],
        cited["text"]
    );
    for key in ["chunk_version", "model_identity"] {
        let before = fixture.hit(BASE, "deliver")?;
        fixture.sql(&format!(
            "UPDATE meta SET value='incompatible-fixture-version' WHERE key='{key}'"
        ))?;
        fixture.index(BASE, &[&root])?;
        assert_ne!(fixture.hit(BASE, "deliver")?["handle"], before["handle"]);
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and the pinned base model"]
fn failed_occurrence_publication_rolls_back_the_whole_file_snapshot() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("rollback")?;
    let path = root.join("work.ts");
    fs::write(&path, include_str!("../fixtures/call-sites.ts"))?;
    fixture.index(BASE, &[&root])?;
    let old_calls = fixture.sql(
        "SELECT name,target,start_byte,end_byte,declaration_id FROM call_occurrences ORDER BY id",
    )?;
    let old_file = fixture.sql("SELECT hash,source_sha256 FROM files")?;
    let old_generation = fixture.sql("SELECT generation FROM roots")?;
    let old_passages =
        fixture.sql("SELECT id,text,start_byte,end_byte FROM base_passages ORDER BY id")?;
    fixture.sql(
        "CREATE FUNCTION reject_call_publication() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'forced occurrence publication failure'; END $$;
         CREATE TRIGGER reject_call_publication BEFORE INSERT ON call_occurrences
         FOR EACH ROW EXECUTE FUNCTION reject_call_publication()",
    )?;
    fs::write(
        &path,
        "// shifted café\nexport function deliver() { worker.dispatchJob(); }\n",
    )?;
    let failed = fixture.output(BASE, &["index", root.to_str().unwrap(), "--json"], "")?;
    assert!(!failed.status.success());
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("forced occurrence publication failure")
    );
    assert_eq!(fixture.sql("SELECT name,target,start_byte,end_byte,declaration_id FROM call_occurrences ORDER BY id")?, old_calls);
    assert_eq!(
        fixture.sql("SELECT hash,source_sha256 FROM files")?,
        old_file
    );
    assert_eq!(fixture.sql("SELECT generation FROM roots")?, old_generation);
    assert_eq!(
        fixture.sql("SELECT id,text,start_byte,end_byte FROM base_passages ORDER BY id")?,
        old_passages
    );
    fixture.sql("DROP TRIGGER reject_call_publication ON call_occurrences")?;
    fixture.index(BASE, &[&root])?;
    assert_eq!(
        fixture.sql("SELECT target FROM call_occurrences")?,
        "worker.dispatchJob"
    );
    fs::remove_file(&path)?;
    fixture.index(BASE, &[&root])?;
    assert_eq!(fixture.sql("SELECT count(*) FROM call_occurrences")?, "0");
    assert_eq!(fixture.sql("SELECT count(*) FROM file_declarations")?, "0");
    Ok(())
}
