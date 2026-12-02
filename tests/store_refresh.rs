mod common;
use anyhow::Result;
use common::*;
use std::{
    fs, thread,
    time::{Duration, Instant},
};

#[test]
#[ignore = "requires PostgreSQL and both pinned model assets"]
fn refresh_reuses_unchanged_embeddings_and_preserves_other_model_generations() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("project")?;
    let source = root.join("work.rs");
    fs::write(&source, "fn stable() {}\nfn work() { old(); }\n")?;
    fixture.index(BASE, &[&root])?;
    fixture.index(CODE, &[&root])?;
    let base = fixture.hit(BASE, "work")?;
    let code = fixture.hit(CODE, "work")?;
    let stable = fixture.hit(BASE, "stable")?;
    let vectors =
        fixture.sql("SELECT id::text || ':' || embedding::text FROM code_passages ORDER BY id")?;
    let unchanged = fixture.index(BASE, &[&root])?;
    assert_eq!(unchanged["new_embeddings"], 0);
    assert_eq!(fixture.hit(BASE, "work")?["handle"], base["handle"]);
    fs::write(&source, "fn stable() {}\nfn work() { changed(); }\n")?;
    let changed = fixture.index(BASE, &[&root])?;
    assert!(changed["new_embeddings"].as_u64().unwrap() > 0);
    assert_ne!(fixture.hit(BASE, "work")?["handle"], base["handle"]);
    assert_eq!(fixture.hit(BASE, "stable")?["handle"], stable["handle"]);
    assert_eq!(fixture.hit(CODE, "work")?["handle"], code["handle"]);
    assert_eq!(
        vectors,
        fixture.sql("SELECT id::text || ':' || embedding::text FROM code_passages ORDER BY id")?
    );
    assert_eq!(
        fixture.json(CODE, &["get", handle(&code), "--json"])?["text"],
        code["text"]
    );
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn failed_refresh_rolls_back_passages_embeddings_files_and_history() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("project")?;
    fs::write(root.join("a.rs"), "fn original() {}\n")?;
    fixture.index(BASE, &[&root])?;
    let original = fixture.hit(BASE, "original")?;
    let snapshot = |table: &str, order: &str| {
        fixture.sql(&format!(
            "SELECT coalesce(json_agg(t ORDER BY {order})::text,'[]') FROM {table} t"
        ))
    };
    let before = snapshot("base_passages", "id")?;
    let files = snapshot("files", "path")?;
    let history = snapshot("passage_history", "sequence")?;
    let cache = snapshot("embeddings", "cache_key")?;
    let calls = snapshot("passage_calls", "id")?;
    let metadata = snapshot("meta", "id")?;
    // This trigger runs after refresh has retired old passages and synchronized
    // replacement vectors and the embedding cache, immediately before commit.
    fixture.sql("CREATE FUNCTION fail_completed_refresh() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NOT EXISTS (SELECT 1 FROM base_passages WHERE symbol='replacement' AND embedding IS NOT NULL) OR NOT EXISTS (SELECT 1 FROM passage_history) OR (SELECT count(*) FROM embeddings) < 2 THEN RAISE EXCEPTION 'fixture did not reach completed vector writes'; END IF; RAISE EXCEPTION 'fixture rollback after vector writes'; END $$; CREATE TRIGGER fail_completed_refresh BEFORE INSERT OR UPDATE ON meta FOR EACH ROW EXECUTE FUNCTION fail_completed_refresh()")?;
    fs::write(root.join("a.rs"), "fn replacement() { changed(); }\n")?;
    let result = fixture.output(BASE, &["index", root.to_str().unwrap(), "--json"], "")?;
    assert!(!result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("fixture rollback after vector writes"),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(before, snapshot("base_passages", "id")?);
    assert_eq!(files, snapshot("files", "path")?);
    assert_eq!(history, snapshot("passage_history", "sequence")?);
    assert_eq!(cache, snapshot("embeddings", "cache_key")?);
    assert_eq!(calls, snapshot("passage_calls", "id")?);
    assert_eq!(metadata, snapshot("meta", "id")?);
    assert_eq!(
        fixture.json(BASE, &["get", handle(&original), "--json"])?["text"],
        original["text"]
    );
    fixture.sql(
        "DROP TRIGGER fail_completed_refresh ON meta; DROP FUNCTION fail_completed_refresh()",
    )?;
    fixture.index(BASE, &[&root])?;
    assert_eq!(fixture.hit(BASE, "replacement")?["symbol"], "replacement");
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn concurrent_readers_see_complete_generations_and_same_model_refreshes_serialize() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("project")?;
    for i in 0..12 {
        fs::write(
            root.join(format!("work_{i}.rs")),
            format!("fn old_generation_{i}() {{}}\n"),
        )?;
    }
    fixture.index(BASE, &[&root])?;
    for i in 0..12 {
        fs::write(
            root.join(format!("work_{i}.rs")),
            format!("fn new_generation_{i}() {{}}\n"),
        )?;
    }
    let lock = fixture.advisory_lock(817302)?;
    fixture.sql("CREATE FUNCTION pause_completed_refresh() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF (SELECT count(*) FROM base_passages WHERE symbol LIKE 'new_generation_%' AND embedding IS NOT NULL) <> 12 THEN RAISE EXCEPTION 'fixture did not reach completed vector writes'; END IF; PERFORM pg_advisory_xact_lock(817302); RETURN NEW; END $$; CREATE TRIGGER pause_completed_refresh BEFORE INSERT OR UPDATE ON meta FOR EACH ROW EXECUTE FUNCTION pause_completed_refresh()")?;
    let mut first = fixture.spawn_index(BASE, &root)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if fixture.sql("SELECT count(*) FROM pg_locks WHERE database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND locktype='advisory' AND objid=817302 AND NOT granted")? == "1" { break; }
        anyhow::ensure!(
            first.try_wait()?.is_none(),
            "refresh exited before reaching the transaction barrier"
        );
        anyhow::ensure!(
            Instant::now() < deadline,
            "refresh did not reach the transaction barrier"
        );
        thread::sleep(Duration::from_millis(20));
    }
    // The blocked trigger has verified that all replacement vectors exist in
    // its transaction. Independent readers must still see the previous index.
    assert_eq!(fixture.sql("SELECT count(*) FILTER (WHERE symbol LIKE 'old_generation_%'), count(*) FILTER (WHERE symbol LIKE 'new_generation_%'), count(*) FILTER (WHERE embedding IS NULL) FROM base_passages")?, "12|0|0");
    let old_hit = fixture.hit(BASE, "old_generation_0")?;
    assert_eq!(
        fixture.json(BASE, &["get", handle(&old_hit), "--json"])?["text"],
        old_hit["text"]
    );
    let second = fixture.spawn_index(BASE, &root)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    while fixture.sql("SELECT count(*) FROM pg_locks WHERE database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND locktype='advisory' AND NOT granted")?.parse::<usize>()? < 2 {
        anyhow::ensure!(Instant::now() < deadline, "second refresh did not wait for the model lock");
        thread::sleep(Duration::from_millis(20));
    }
    lock.release()?;
    let first = first.wait_with_output()?;
    let second = second.wait_with_output()?;
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let first: serde_json::Value = serde_json::from_slice(&first.stdout)?;
    let second: serde_json::Value = serde_json::from_slice(&second.stdout)?;
    assert!(first["new_embeddings"] == 0 || second["new_embeddings"] == 0);
    assert_eq!(fixture.sql("SELECT count(*) FROM base_passages WHERE symbol LIKE 'new_generation_%' AND embedding IS NOT NULL")?, "12");
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn fresh_embeddings_are_cached_once_per_sync_batch() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("batches")?;
    let declarations: String = (0..205)
        .map(|i| format!("fn example_{i}() {{}}\n"))
        .collect();
    fs::write(root.join("examples.rs"), declarations)?;
    fixture.sql(
        "CREATE SEQUENCE cache_insert_count;
        CREATE FUNCTION count_cache_insert() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN PERFORM nextval('cache_insert_count'); RETURN NULL; END $$;
        CREATE TRIGGER count_cache_insert AFTER INSERT ON embeddings
        FOR EACH STATEMENT EXECUTE FUNCTION count_cache_insert()",
    )?;
    let indexed = fixture.index(BASE, &[&root])?;
    assert_eq!(indexed["new_embeddings"], 205);
    assert_eq!(
        fixture.sql("SELECT last_value FROM cache_insert_count")?,
        "3"
    );
    assert_eq!(fixture.sql("SELECT count(*) FROM embeddings")?, "205");
    let unchanged = fixture.index(BASE, &[&root])?;
    assert_eq!(unchanged["new_embeddings"], 0);
    assert_eq!(
        fixture.sql("SELECT last_value FROM cache_insert_count")?,
        "3"
    );
    Ok(())
}
