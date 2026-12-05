mod common;
use anyhow::Result;
use common::*;
use std::{
    fs, thread,
    time::{Duration, Instant},
};

#[test]
#[ignore = "requires PostgreSQL and the pinned base model"]
fn committed_root_status_and_scoped_results_bind_the_same_source_generation() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("notes")?;
    let root_arg = root.to_str().unwrap();
    let status = || fixture.json(BASE, &["status", "--root", root_arg, "--json"]);
    assert_eq!(status()?["registered"], false);
    fixture.json(
        BASE,
        &[
            "index",
            "--notes-only",
            "--include-ignored",
            root_arg,
            "--json",
        ],
    )?;
    let empty = status()?;
    assert_eq!(empty["registered"], true);
    assert_eq!(empty["files"], 0);
    assert_eq!(empty["passages"], 0);
    assert!(!empty["generation"].as_str().unwrap().is_empty());
    assert!(!empty["model_identity"].as_str().unwrap().is_empty());
    assert_eq!(empty["dimensions"], 512);
    assert_eq!(empty["chunker_version"], app::store::CHUNK_VERSION);
    assert_eq!(empty["notes_only"], true);
    assert_eq!(empty["include_ignored"], true);

    let text = "# José Vale\r\nThe household includes the child born before 1850.\r\n";
    fs::create_dir(root.join("build"))?;
    fs::write(root.join(".gitignore"), "build/\n")?;
    fs::write(root.join("build/household.MD"), text)?;
    fs::write(root.join("binary.txt"), [0xfe, 0xff])?;
    fs::write(root.join("nul.md"), [b'a', 0, b'b'])?;
    fs::write(root.join(".private.txt"), text)?;
    fs::write(root.join("excluded.rs"), "fn household() {}\n")?;
    fixture.json(BASE, &["index", "--notes-only", root_arg, "--json"])?;
    let committed = status()?;
    assert_ne!(committed["generation"], empty["generation"]);
    assert_eq!(committed["files"], 1);
    let result = fixture.json(
        BASE,
        &[
            "search",
            "household",
            "--root",
            root_arg,
            "--mode",
            "lexical",
            "--json",
        ],
    )?;
    assert_eq!(result["snapshot"], committed);
    let hit = &result["hits"][0];
    assert_eq!(
        hit["source_sha256"],
        "fbbbe037c9939505a799e2077412136c14b2f299404a1442111abfb4ef03a687"
    );
    let start = hit["start_byte"].as_u64().unwrap() as usize;
    let end = hit["end_byte"].as_u64().unwrap() as usize;
    assert_eq!(&text[start..end], hit["text"].as_str().unwrap());
    assert!(hit["text"].as_str().unwrap().contains("\r\n"));
    let unchanged = fixture.index(BASE, &[&root])?;
    assert_eq!(unchanged["new_embeddings"], 0);
    assert_eq!(status()?["files"], 1);
    let clusters = fixture.json(
        BASE,
        &["cluster", "--root", root_arg, "--kind", "note", "--json"],
    )?;
    assert_eq!(clusters["snapshot"], status()?);
    assert_eq!(
        clusters["unassigned"][0]["source_sha256"],
        hit["source_sha256"]
    );
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and the pinned base model"]
fn note_selection_respects_ignores_until_explicit_opt_in_and_can_restore_them() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("admission")?;
    let other = fixture.root("other-admission")?;
    let root_arg = root.to_str().unwrap();
    let other_arg = other.to_str().unwrap();
    for path in [&root, &other] {
        fs::create_dir(path.join("build"))?;
        fs::write(path.join(".gitignore"), "ignored.txt\n")?;
        fs::write(path.join(".ignore"), "build/\n")?;
        fs::write(path.join("visible.md"), "# Visible\nA visible note.\n")?;
        fs::write(path.join("ignored.txt"), "A deliberately excluded note.\n")?;
        fs::write(path.join("build/generated.md"), "A generated note.\n")?;
        fs::write(path.join("excluded.rs"), "fn excluded() {}\n")?;
        fs::write(path.join(".hidden.md"), "A hidden note.\n")?;
    }
    fixture.json(
        BASE,
        &["index", "--notes-only", root_arg, other_arg, "--json"],
    )?;
    let status = |path| fixture.json(BASE, &["status", "--root", path, "--json"]);
    for path in [root_arg, other_arg] {
        let current = status(path)?;
        assert_eq!(current["files"], 1);
        assert_eq!(current["notes_only"], true);
        assert_eq!(current["include_ignored"], false);
    }

    fixture.json(BASE, &["index", "--include-ignored", root_arg, "--json"])?;
    assert_eq!(status(root_arg)?["files"], 3);
    assert_eq!(status(root_arg)?["include_ignored"], true);
    // A plain all-root refresh retains each root's distinct admission policy.
    fixture.index(BASE, &[])?;
    assert_eq!(status(root_arg)?["files"], 3);
    assert_eq!(status(other_arg)?["files"], 1);
    assert_eq!(status(other_arg)?["include_ignored"], false);

    fixture.json(BASE, &["index", "--respect-ignores", root_arg, "--json"])?;
    let restored = status(root_arg)?;
    assert_eq!(restored["files"], 1);
    assert_eq!(restored["include_ignored"], false);
    fixture.json(BASE, &["index", "--notes-only", root_arg, "--json"])?;
    assert_eq!(status(root_arg)?["files"], 1);

    for flag in ["--notes-only", "--include-ignored", "--respect-ignores"] {
        let output = fixture.output(BASE, &["index", flag], "")?;
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("explicit root directory"));
    }
    let before_conflict = status(root_arg)?;
    let output = fixture.output(
        BASE,
        &["index", "--include-ignored", "--respect-ignores", root_arg],
        "",
    )?;
    assert!(!output.status.success());
    assert_eq!(status(root_arg)?, before_conflict);
    assert_eq!(status(other_arg)?["include_ignored"], false);
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and the pinned base model"]
fn terminated_refresh_keeps_the_previous_committed_snapshot_and_hits_readable() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("interrupted-notes")?;
    let root_arg = root.to_str().unwrap();
    let source = root.join("household.md");
    fs::write(
        &source,
        "# Household\nThe original generation names the child.\n",
    )?;
    fixture.json(BASE, &["index", "--notes-only", root_arg, "--json"])?;
    let status = || fixture.json(BASE, &["status", "--root", root_arg, "--json"]);
    let search = || {
        fixture.json(
            BASE,
            &[
                "search",
                "household",
                "--root",
                root_arg,
                "--mode",
                "lexical",
                "--json",
            ],
        )
    };
    let before = status()?;
    let original = search()?;
    assert!(!original["hits"].as_array().unwrap().is_empty());

    let lock = fixture.advisory_lock(817303)?;
    fixture.sql(&format!(
        "CREATE FUNCTION pause_generation_before_commit() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF NOT EXISTS (SELECT 1 FROM base_passages WHERE text LIKE '%replacement generation%' AND embedding IS NOT NULL AND start_byte IS NOT NULL AND end_byte IS NOT NULL)
                OR NOT EXISTS (SELECT 1 FROM roots WHERE generation <> '{}')
                OR NOT EXISTS (SELECT 1 FROM files WHERE source_sha256 <> '{}')
                OR NOT EXISTS (SELECT 1 FROM passage_history)
             THEN RAISE EXCEPTION 'fixture did not reach complete generation writes'; END IF;
             PERFORM pg_advisory_xact_lock(817303);
             RETURN NEW;
         END $$;
         CREATE TRIGGER pause_generation_before_commit BEFORE INSERT OR UPDATE ON meta
         FOR EACH ROW EXECUTE FUNCTION pause_generation_before_commit()",
        before["generation"].as_str().unwrap(),
        original["hits"][0]["source_sha256"].as_str().unwrap(),
    ))?;
    fs::write(
        &source,
        "# Household\nThe replacement generation changes the household evidence.\n",
    )?;
    let mut refresh = fixture.spawn_index(BASE, &root)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let backend = loop {
        let pid = fixture.sql("SELECT pid FROM pg_locks WHERE database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND locktype='advisory' AND objid=817303 AND NOT granted")?;
        if !pid.is_empty() {
            break pid.parse::<i32>()?;
        }
        anyhow::ensure!(
            refresh.try_wait()?.is_none(),
            "refresh exited before its completed-write barrier"
        );
        anyhow::ensure!(
            Instant::now() < deadline,
            "refresh did not reach its completed-write barrier"
        );
        thread::sleep(Duration::from_millis(20));
    };

    assert_eq!(status()?, before);
    let during = search()?;
    assert_eq!(during["snapshot"], original["snapshot"]);
    assert_eq!(during["hits"], original["hits"]);
    let context = fixture.json(
        BASE,
        &[
            "context",
            "household",
            "--root",
            root_arg,
            "--budget",
            "2000",
            "--json",
        ],
    )?;
    assert_eq!(context["snapshot"], original["snapshot"]);
    assert!(
        context["context"]
            .as_str()
            .unwrap()
            .contains("original generation")
    );
    let citation = handle(&original["hits"][0]);
    assert_eq!(
        fixture.json(BASE, &["get", citation, "--json"])?["text"],
        original["hits"][0]["text"]
    );
    let widened = fixture.output(BASE, &["get", citation, "--context-lines", "1"], "")?;
    assert!(
        !widened.status.success(),
        "changed working file supplied context"
    );
    assert_eq!(
        fixture.sql(&format!("SELECT pg_terminate_backend({backend})"))?,
        "t"
    );
    lock.release()?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while refresh.try_wait()?.is_none() {
        anyhow::ensure!(
            Instant::now() < deadline,
            "refresh did not exit after backend termination"
        );
        thread::sleep(Duration::from_millis(20));
    }
    let interrupted = refresh.wait_with_output()?;
    assert!(
        !interrupted.status.success(),
        "terminated refresh unexpectedly succeeded"
    );
    assert_eq!(status()?, before);
    let after = search()?;
    assert_eq!(after["snapshot"], original["snapshot"]);
    assert_eq!(after["hits"], original["hits"]);
    assert_eq!(
        fixture.json(BASE, &["get", handle(&original["hits"][0]), "--json"])?["text"],
        original["hits"][0]["text"]
    );

    fixture.sql("DROP TRIGGER pause_generation_before_commit ON meta; DROP FUNCTION pause_generation_before_commit()")?;
    fixture.index(BASE, &[&root])?;
    assert_ne!(status()?["generation"], before["generation"]);
    assert!(
        search()?["hits"][0]["text"]
            .as_str()
            .unwrap()
            .contains("replacement generation")
    );
    Ok(())
}
