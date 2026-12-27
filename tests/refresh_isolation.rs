mod common;

use anyhow::{Result, ensure};
use common::*;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[test]
#[ignore = "requires PostgreSQL and the pinned base model"]
fn invalid_sources_are_skipped_and_retired_in_both_admission_modes() -> Result<()> {
    for notes_only in [false, true] {
        let fixture = Fixture::new()?;
        let root = fixture.root("invalid-sources")?;
        let extension = if notes_only { "md" } else { "rs" };
        let valid = if notes_only {
            "# Valid neighbor\nNeighbor evidence remains searchable.\n"
        } else {
            "fn valid_neighbor() { helper(); }\n"
        };
        let retired = root.join(format!("retired.{extension}"));
        fs::write(root.join(format!("neighbor.{extension}")), valid)?;
        fs::write(&retired, valid.replace("neighbor", "retiring"))?;
        let mut args = vec!["index", root.to_str().unwrap(), "--json"];
        if notes_only {
            args.push("--notes-only");
        }
        fs::write(root.join(format!("invalid.{extension}")), [0xff, 0xfe])?;
        fs::write(root.join(format!("binary.{extension}")), [0, b'a'])?;
        let first = fixture.json(BASE, &args)?;
        assert_eq!(first["skipped_files"], 2);
        assert_eq!(first["changed_files"], 2);
        let old =
            fixture.json(BASE, &["search", "retiring", "--mode", "lexical", "--json"])?["hits"][0]
                .clone();
        assert_eq!(old["path"].as_str(), retired.to_str());
        fs::write(&retired, [b'a', 0, b'b'])?;
        let refreshed = fixture.index(BASE, &[])?;
        assert_eq!(refreshed["skipped_files"], 3);
        assert_eq!(refreshed["deleted_files"], 1);
        assert_eq!(refreshed["total_files"], 1);
        let hits = fixture.json(BASE, &["search", "neighbor", "--mode", "lexical", "--json"])?;
        assert!(!array(&hits, "hits").is_empty());
        assert_eq!(fixture.sql("SELECT count(*) FROM files")?, "1");
        assert_eq!(
            fixture.sql(&format!(
                "SELECT count(*) FROM passage_history WHERE handle='{}'",
                handle(&old)
            ))?,
            "1"
        );
        assert!(
            !fixture
                .output(BASE, &["get", handle(&old), "--json"], "")?
                .status
                .success()
        );
        let text = fixture.success(BASE, &["index"], "")?;
        assert!(text.contains("Skipped 3 files"), "{text}");
    }
    Ok(())
}

fn three_roots(fixture: &Fixture) -> Result<Vec<PathBuf>> {
    let mut roots = Vec::new();
    for name in ["a-first", "b-middle", "c-last"] {
        let root = fixture.root(name)?;
        fs::write(
            root.join("work.rs"),
            format!("fn {}_old() {{ helper(); }}\n", name.replace('-', "_")),
        )?;
        roots.push(root);
    }
    fixture.index(
        BASE,
        &roots.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
    )?;
    Ok(roots)
}

fn replace_sources(roots: &[PathBuf]) -> Result<()> {
    for root in roots {
        let name = root
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .replace('-', "_");
        fs::write(
            root.join("work.rs"),
            format!("fn {name}_new() {{ replacement(); }}\n"),
        )?;
    }
    Ok(())
}

fn status(fixture: &Fixture, root: &Path) -> Result<Value> {
    fixture.json(
        BASE,
        &["status", "--root", root.to_str().unwrap(), "--json"],
    )
}

fn snapshot(fixture: &Fixture, table: &str, order: &str, filter: &str) -> Result<String> {
    fixture.sql(&format!(
        "SELECT coalesce(json_agg(t ORDER BY {order})::text,'[]') FROM {table} t {filter}"
    ))
}

fn root_evidence(fixture: &Fixture, root: &Path) -> Result<Vec<String>> {
    let path = root.to_str().unwrap().replace('\'', "''");
    [
        ("roots", "id", format!("WHERE path='{path}'")),
        ("files", "id", format!("WHERE root='{path}'")),
        ("base_passages", "id", format!("WHERE root='{path}'")),
        ("call_occurrences", "id", format!("WHERE root='{path}'")),
        (
            "passage_history",
            "sequence",
            format!("WHERE root='{path}'"),
        ),
    ]
    .iter()
    .map(|(table, order, filter)| snapshot(fixture, table, order, filter))
    .collect()
}

fn reject_middle_generation(fixture: &Fixture) -> Result<()> {
    fixture.sql(
        "CREATE FUNCTION reject_middle_generation() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.path LIKE '%/b-middle' THEN
                 IF NOT EXISTS (SELECT 1 FROM base_passages WHERE root=NEW.path AND symbol='b_middle_new' AND embedding IS NOT NULL)
                    OR NOT EXISTS (SELECT 1 FROM passage_history WHERE root=NEW.path)
                    OR NOT EXISTS (SELECT 1 FROM call_occurrences WHERE root=NEW.path AND name='replacement')
                 THEN RAISE EXCEPTION 'fixture did not reach completed middle-root writes'; END IF;
                 RAISE EXCEPTION 'fixture late middle-root failure';
             END IF;
             RETURN NEW;
         END $$;
         CREATE TRIGGER reject_middle_generation AFTER UPDATE OF generation ON roots
         FOR EACH ROW EXECUTE FUNCTION reject_middle_generation()",
    )?;
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and the pinned base model"]
fn ordinary_refresh_commits_healthy_roots_around_a_late_failure_and_can_retry() -> Result<()> {
    let fixture = Fixture::new()?;
    let roots = three_roots(&fixture)?;
    let before = roots
        .iter()
        .map(|root| status(&fixture, root))
        .collect::<Result<Vec<_>>>()?;
    let middle = root_evidence(&fixture, &roots[1])?;
    let old_middle = fixture.hit(BASE, "b_middle_old")?;
    replace_sources(&roots)?;
    reject_middle_generation(&fixture)?;
    let output = fixture.output(BASE, &["index", "--json"], "")?;
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("2 roots committed"), "{error}");
    assert!(error.contains(roots[1].to_str().unwrap()), "{error}");
    assert!(
        error.contains("fixture late middle-root failure"),
        "{error}"
    );
    assert_eq!(root_evidence(&fixture, &roots[1])?, middle);
    assert_eq!(status(&fixture, &roots[1])?, before[1]);
    for (i, symbol) in [(0, "a_first_new"), (2, "c_last_new")] {
        assert_ne!(
            status(&fixture, &roots[i])?["generation"],
            before[i]["generation"]
        );
        assert_eq!(fixture.hit(BASE, symbol)?["symbol"], symbol);
    }
    assert_eq!(
        fixture.hit(BASE, "b_middle_old")?["handle"],
        old_middle["handle"]
    );
    assert_eq!(
        fixture.json(BASE, &["get", handle(&old_middle), "--json"])?["text"],
        old_middle["text"]
    );
    fixture.sql(
        "DROP TRIGGER reject_middle_generation ON roots; DROP FUNCTION reject_middle_generation()",
    )?;
    let retried = fixture.index(BASE, &[])?;
    assert_eq!(retried["roots"], 3);
    assert_eq!(retried["changed_files"], 1);
    assert_eq!(retried["unchanged_files"], 2);
    assert_eq!(retried["total_files"], 3);
    assert_eq!(retried["total_passages"], 3);
    assert_eq!(fixture.hit(BASE, "b_middle_new")?["symbol"], "b_middle_new");
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and the pinned base model"]
fn failed_chunk_version_rebuild_preserves_every_generation_and_model_metadata() -> Result<()> {
    let fixture = Fixture::new()?;
    let roots = three_roots(&fixture)?;
    fixture.sql("UPDATE meta SET value='fixture-old-chunk-version' WHERE key='chunk_version'")?;
    let tables = [
        ("roots", "id"),
        ("files", "id"),
        ("base_passages", "id"),
        ("call_occurrences", "id"),
        ("passage_history", "sequence"),
        ("embeddings", "cache_key"),
        ("meta", "id"),
    ];
    let before = tables
        .iter()
        .map(|(table, order)| snapshot(&fixture, table, order, ""))
        .collect::<Result<Vec<_>>>()?;
    replace_sources(&roots)?;
    reject_middle_generation(&fixture)?;
    let output = fixture.output(BASE, &["index", "--json"], "")?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("fixture late middle-root failure"));
    let after = tables
        .iter()
        .map(|(table, order)| snapshot(&fixture, table, order, ""))
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(after, before);
    for symbol in ["a_first_old", "b_middle_old", "c_last_old"] {
        assert_eq!(fixture.hit(BASE, symbol)?["symbol"], symbol);
    }
    fixture.sql(
        "DROP TRIGGER reject_middle_generation ON roots; DROP FUNCTION reject_middle_generation()",
    )?;
    assert_eq!(fixture.index(BASE, &[])?["changed_files"], 3);
    assert_eq!(
        fixture.sql("SELECT value FROM meta WHERE key='chunk_version'")?,
        app::store::CHUNK_VERSION
    );
    Ok(())
}

fn pause_first_generation(fixture: &Fixture, key: i64) -> Result<()> {
    fixture.sql(&format!(
        "CREATE FUNCTION pause_first_generation() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.path LIKE '%/a-first' THEN PERFORM pg_advisory_xact_lock({key}); END IF;
             RETURN NEW;
         END $$;
         CREATE TRIGGER pause_first_generation AFTER UPDATE OF generation ON roots
         FOR EACH ROW EXECUTE FUNCTION pause_first_generation()"
    ))?;
    Ok(())
}

fn spawn_refresh(fixture: &Fixture) -> Result<Child> {
    Ok(fixture
        .command(BASE, &["index", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?)
}

fn wait_for_lock(fixture: &Fixture, child: &mut Child, predicate: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if fixture.sql(&format!(
            "SELECT count(*) FROM pg_locks WHERE database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND locktype='advisory' AND NOT granted AND ({predicate})"
        ))?.parse::<usize>()? > 0 {
            return Ok(());
        }
        ensure!(
            child.try_wait()?.is_none(),
            "writer exited before its lock barrier"
        );
        ensure!(
            Instant::now() < deadline,
            "writer did not reach its lock barrier"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[ignore = "requires PostgreSQL and the pinned base model"]
fn forgotten_registration_between_root_transactions_is_not_recreated() -> Result<()> {
    let fixture = Fixture::new()?;
    let roots = three_roots(&fixture)?;
    replace_sources(&roots)?;
    let barrier = fixture.advisory_lock(817311)?;
    pause_first_generation(&fixture, 817311)?;
    let mut refresh = spawn_refresh(&fixture)?;
    wait_for_lock(&fixture, &mut refresh, "objid=817311")?;
    let mut forget = fixture
        .command(BASE, &["forget", roots[1].to_str().unwrap(), "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // The forget is queued on the model lock before the first root releases it.
    // PostgreSQL grants it ahead of the refresh's next model-lock acquisition.
    wait_for_lock(&fixture, &mut forget, "objid<>817311")?;
    barrier.release()?;
    let forgotten = forget.wait_with_output()?;
    assert!(
        forgotten.status.success(),
        "{}",
        String::from_utf8_lossy(&forgotten.stderr)
    );
    let refreshed = refresh.wait_with_output()?;
    assert!(
        refreshed.status.success(),
        "{}",
        String::from_utf8_lossy(&refreshed.stderr)
    );
    assert_eq!(status(&fixture, &roots[1])?["registered"], false);
    assert_eq!(
        fixture.sql("SELECT count(*) FROM files WHERE root LIKE '%/b-middle'")?,
        "0"
    );
    assert_eq!(
        fixture.sql("SELECT count(*) FROM base_passages WHERE root LIKE '%/b-middle'")?,
        "0"
    );
    assert_eq!(fixture.hit(BASE, "a_first_new")?["symbol"], "a_first_new");
    assert_eq!(fixture.hit(BASE, "c_last_new")?["symbol"], "c_last_new");
    let stats: Value = serde_json::from_slice(&refreshed.stdout)?;
    assert_eq!(stats["roots"], 2);
    assert_eq!(stats["total_files"], 2);
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and the pinned base model"]
fn metadata_change_between_roots_stops_a_stale_refresh() -> Result<()> {
    let fixture = Fixture::new()?;
    let roots = three_roots(&fixture)?;
    let middle = root_evidence(&fixture, &roots[1])?;
    let last = root_evidence(&fixture, &roots[2])?;
    replace_sources(&roots)?;
    let barrier = fixture.advisory_lock(817312)?;
    pause_first_generation(&fixture, 817312)?;
    let mut refresh = spawn_refresh(&fixture)?;
    wait_for_lock(&fixture, &mut refresh, "objid=817312")?;
    let mut metadata = Command::new("psql")
        .args([&fixture.url, "-XAt", "-v", "ON_ERROR_STOP=1", "-c",
            "BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('potion-base-32M',7319)); UPDATE meta SET value='concurrent-model-identity' WHERE key='model_identity'; COMMIT;"])
        .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    wait_for_lock(&fixture, &mut metadata, "objid<>817312")?;
    barrier.release()?;
    let changed = metadata.wait_with_output()?;
    assert!(
        changed.status.success(),
        "{}",
        String::from_utf8_lossy(&changed.stderr)
    );
    let output = refresh.wait_with_output()?;
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("model or passage version changed during refresh")
    );
    assert_eq!(root_evidence(&fixture, &roots[1])?, middle);
    assert_eq!(root_evidence(&fixture, &roots[2])?, last);
    assert_eq!(
        fixture.sql("SELECT count(*) FROM base_passages WHERE symbol='a_first_new' AND embedding IS NOT NULL")?,
        "1"
    );
    assert_eq!(
        fixture.sql("SELECT value FROM meta WHERE key='model_identity'")?,
        "concurrent-model-identity"
    );
    Ok(())
}

#[test]
#[cfg(unix)]
#[ignore = "requires PostgreSQL and the pinned base model"]
fn exchanged_root_rolls_back_instead_of_publishing_an_empty_generation() -> Result<()> {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new()?;
    let root = fixture.root("confined-root")?;
    let outside = fixture.root("outside")?;
    fs::write(root.join("work.rs"), "fn original() {}\n")?;
    fixture.index(BASE, &[&root])?;
    let before = root_evidence(&fixture, &root)?;
    fs::write(root.join("work.rs"), "fn replacement() {}\n")?;
    let barrier = fixture.advisory_lock(817313)?;
    fixture.sql(
        "CREATE FUNCTION pause_source_write() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             PERFORM pg_advisory_xact_lock(817313);
             RETURN NEW;
         END $$;
         CREATE TRIGGER pause_source_write AFTER INSERT OR UPDATE ON files
         FOR EACH ROW EXECUTE FUNCTION pause_source_write()",
    )?;
    let mut refresh = spawn_refresh(&fixture)?;
    wait_for_lock(&fixture, &mut refresh, "objid=817313")?;
    fs::rename(&root, root.with_file_name("saved-root"))?;
    symlink(&outside, &root)?;
    barrier.release()?;
    let output = refresh.wait_with_output()?;
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("checking indexed root identity"), "{error}");
    assert_eq!(root_evidence(&fixture, &root)?, before);
    Ok(())
}
