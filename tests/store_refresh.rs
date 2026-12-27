mod common;
use anyhow::Result;
use common::*;
use std::{
    fs, thread,
    time::{Duration, Instant},
};

#[tokio::test]
#[ignore = "requires the pinned base model"]
async fn refresh_rejects_different_assets_for_the_same_model_before_database_access() -> Result<()>
{
    let installed = app::search_model_dir(BASE)?;
    let variant = tempfile::tempdir()?;
    for asset in ["tokenizer.json", "model.safetensors"] {
        let source = installed.join(asset);
        let target = variant.path().join(asset);
        if fs::hard_link(&source, &target).is_err() {
            fs::copy(source, target)?;
        }
    }
    let mut config = fs::read(installed.join("config.json"))?;
    config.push(b'\n');
    fs::write(variant.path().join("config.json"), config)?;
    let supplied = app::SearchModel::load(BASE, variant.path())?;
    let mut env = laravel::config::Env::default();
    env.set(vec![
        ("SEMLAR_MODEL".into(), BASE.into()),
        ("SEMLAR_MODEL_DIR".into(), installed.display().to_string()),
        (
            "DATABASE_URL".into(),
            "postgresql://127.0.0.1:1/unused".into(),
        ),
    ]);
    let application = app::configure().replace_env(env).create();
    let error = application
        .scope(async || app::store::refresh(&[], &supplied).await)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("refresh model differs"),
        "{error}"
    );
    Ok(())
}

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
fn mixed_refresh_counts_unchanged_batches_and_retires_only_deleted_files() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("mixed")?;
    for i in 0..257 {
        fs::write(
            root.join(format!("keep{i}.rs")),
            format!("fn keep{i}() {{}}\n"),
        )?;
    }
    fs::write(root.join("empty.rs"), "")?;
    fs::write(root.join("edit.rs"), "fn before_edit() {}\n")?;
    fs::write(root.join("gone.rs"), "fn removed() {}\n")?;
    fixture.index(BASE, &[&root])?;
    let stable_ids =
        || fixture.sql("SELECT id,symbol FROM base_passages WHERE symbol LIKE 'keep%' ORDER BY id");
    let before = stable_ids()?;
    let stable = fixture.hit(BASE, "keep256")?;
    fs::write(root.join("edit.rs"), "fn after_edit() {}\n")?;
    fs::remove_file(root.join("gone.rs"))?;
    let mixed = fixture.index(BASE, &[&root])?;
    assert_eq!(mixed["unchanged_files"], 258);
    assert_eq!(mixed["changed_files"], 1);
    assert_eq!(mixed["deleted_files"], 1);
    assert_eq!(mixed["new_embeddings"], 1);
    assert_eq!(mixed["reused_embeddings"], 257);
    assert_eq!(mixed["passages"], 258);
    assert_eq!(mixed["total_passages"], 258);
    assert_eq!(mixed["total_files"], 259);
    assert_eq!(stable_ids()?, before);
    assert_citation(&fixture, BASE, &stable)?;
    assert_eq!(
        fixture.sql("SELECT symbol FROM passage_history ORDER BY symbol")?,
        "before_edit\nremoved"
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
    let calls = snapshot("call_occurrences", "id")?;
    let metadata = snapshot("meta", "id")?;
    let roots = snapshot("roots", "id")?;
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
    assert_eq!(calls, snapshot("call_occurrences", "id")?);
    assert_eq!(metadata, snapshot("meta", "id")?);
    assert_eq!(roots, snapshot("roots", "id")?);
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

#[test]
#[ignore = "requires PostgreSQL and both pinned model assets"]
fn forget_removes_offline_root_and_unblocks_rebuild_without_changing_other_evidence() -> Result<()>
{
    let fixture = Fixture::new()?;
    let removed = fixture.root("removed")?;
    let survivor = fixture.root("survivor")?;
    fs::write(removed.join("work.rs"), "fn removed() { helper(); }\n")?;
    fs::write(survivor.join("work.rs"), "fn survivor() {}\n")?;
    fixture.index(BASE, &[&removed, &survivor])?;
    fixture.index(CODE, &[&removed])?;
    let surviving_hit = fixture.hit(BASE, "survivor")?;
    let removed_hit = fixture.hit(BASE, "removed")?;
    let code_hit = fixture.hit(CODE, "removed")?;
    let cache =
        fixture.sql("SELECT model,cache_key,embedding FROM embeddings ORDER BY model,cache_key")?;
    let code = fixture.sql("SELECT id,text,embedding FROM code_passages ORDER BY id")?;
    fixture.sql(&format!(
        "INSERT INTO passage_history (model,handle,root,path,symbol,kind,signature_hash,start_line,end_line,declaration_line,content_hash,normalized_hash)
         SELECT 'potion-base-32M','old-' || n,'/old','/old/file.rs','old','code','',1,1,1,'','' FROM generate_series(1,{}) n",
        app::store::HISTORY_LIMIT
    ))?;
    fs::remove_dir_all(&removed)?;
    let blocked = fixture.output(BASE, &["index", "--json"], "")?;
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("indexed root is unavailable"));
    let forgotten = fixture.json(BASE, &["forget", removed.to_str().unwrap(), "--json"])?;
    assert_eq!(forgotten["roots"], 1);
    assert_eq!(forgotten["files"], 1);
    assert_eq!(forgotten["passages"], 1);
    assert_eq!(forgotten["root"], removed.to_str().unwrap());
    assert_eq!(
        fixture.sql("SELECT count(*) FROM roots WHERE model='potion-base-32M'")?,
        "1"
    );
    assert_eq!(
        fixture.sql("SELECT count(*) FROM files WHERE model='potion-base-32M'")?,
        "1"
    );
    assert_eq!(fixture.sql("SELECT count(*) FROM base_passages")?, "1");
    assert_eq!(
        fixture.sql("SELECT count(*) FROM call_occurrences WHERE model='potion-base-32M'")?,
        "0"
    );
    assert_eq!(
        fixture.sql("SELECT count(*) FROM passage_history WHERE model='potion-base-32M'")?,
        app::store::HISTORY_LIMIT.to_string()
    );
    assert_eq!(
        fixture.sql(&format!(
            "SELECT count(*) FROM passage_history WHERE handle='{}'",
            handle(&removed_hit)
        ))?,
        "1"
    );
    assert_eq!(
        cache,
        fixture.sql("SELECT model,cache_key,embedding FROM embeddings ORDER BY model,cache_key")?
    );
    assert_eq!(
        code,
        fixture.sql("SELECT id,text,embedding FROM code_passages ORDER BY id")?
    );
    assert_citation(&fixture, BASE, &surviving_hit)?;
    assert_eq!(
        fixture.json(CODE, &["get", handle(&code_hit), "--json"])?["text"],
        code_hit["text"]
    );
    assert!(
        !fixture
            .output(BASE, &["get", handle(&removed_hit), "--json"], "")?
            .status
            .success()
    );

    // A repeated forget neither needs source files nor local model assets.
    let mut command = fixture.command(BASE, &["forget", removed.to_str().unwrap(), "--json"]);
    let output = command
        .env(
            "SEMLAR_MODEL_DIR",
            fixture.temp.path().join("missing-model"),
        )
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let repeated: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(repeated["roots"], 0);
    assert_eq!(repeated["files"], 0);
    assert_eq!(repeated["passages"], 0);
    assert_eq!(fixture.index(BASE, &[])?["unchanged_files"], 1);
    fixture.sql("UPDATE meta SET value='fixture-old-version' WHERE model='potion-base-32M' AND key='chunk_version'")?;
    let rebuilt = fixture.index(BASE, &[&survivor])?;
    assert_eq!(rebuilt["roots"], 1);
    assert_eq!(rebuilt["changed_files"], 1);
    assert_eq!(
        fixture.hit(BASE, "survivor")?["text"],
        surviving_hit["text"]
    );
    Ok(())
}

#[cfg(unix)]
#[test]
#[ignore = "requires PostgreSQL and pinned base model assets"]
fn audit_forget_absolute_symlink_does_not_remove_its_registered_target() -> Result<()> {
    let fixture = Fixture::new()?;
    let a = fixture.root("forget-a")?;
    let b = fixture.root("forget-b")?;
    fs::write(a.join("a.rs"), "fn audit_a() {}\n")?;
    fs::write(b.join("b.rs"), "fn audit_b() {}\n")?;
    fixture.index(BASE, &[&a, &b])?;
    fs::remove_dir_all(&a)?;
    std::os::unix::fs::symlink(&b, &a)?;
    let args = ["forget", a.to_str().unwrap(), "--json"];
    assert_eq!(fixture.json(BASE, &args)?["roots"], 1);
    let repeated = fixture.json(BASE, &args)?;
    assert_eq!(repeated["root"], a.to_str().unwrap());
    assert_eq!(repeated["roots"], 0);
    assert_eq!(repeated["files"], 0);
    assert_eq!(repeated["passages"], 0);
    assert_eq!(fixture.hit(BASE, "audit_b")?["symbol"], "audit_b");
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned base model assets"]
fn failed_forget_rolls_back_registration_passages_calls_and_retired_citations() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("rollback-forget")?;
    fs::write(root.join("work.rs"), "fn work() { helper(); }\n")?;
    fixture.index(BASE, &[&root])?;
    let original = fixture.hit(BASE, "work")?;
    let snapshot = |table: &str, order: &str| {
        fixture.sql(&format!(
            "SELECT coalesce(json_agg(t ORDER BY {order})::text,'[]') FROM {table} t"
        ))
    };
    let before = [
        snapshot("roots", "id")?,
        snapshot("files", "id")?,
        snapshot("base_passages", "id")?,
        snapshot("call_occurrences", "id")?,
        snapshot("passage_history", "sequence")?,
        snapshot("embeddings", "cache_key")?,
    ];
    fixture.sql("CREATE FUNCTION reject_forget() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'fixture rollback after retirement'; END $$; CREATE TRIGGER reject_forget BEFORE DELETE ON roots FOR EACH ROW EXECUTE FUNCTION reject_forget()")?;
    let output = fixture.output(BASE, &["forget", root.to_str().unwrap(), "--json"], "")?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("fixture rollback after retirement"));
    assert_eq!(
        before,
        [
            snapshot("roots", "id")?,
            snapshot("files", "id")?,
            snapshot("base_passages", "id")?,
            snapshot("call_occurrences", "id")?,
            snapshot("passage_history", "sequence")?,
            snapshot("embeddings", "cache_key")?,
        ]
    );
    assert_citation(&fixture, BASE, &original)?;
    fixture.sql("DROP TRIGGER reject_forget ON roots; DROP FUNCTION reject_forget()")?;
    assert_eq!(
        fixture.json(BASE, &["forget", root.to_str().unwrap(), "--json"])?["roots"],
        1
    );
    Ok(())
}
