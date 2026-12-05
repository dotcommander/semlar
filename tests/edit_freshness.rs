mod common;
use anyhow::{Result, ensure};
use common::*;
use serde_json::Value;
use std::{fs, process::Stdio};

#[test]
#[ignore = "requires PostgreSQL and pinned base model"]
fn freshness_and_citation_recovery_remain_model_free() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("freshness")?;
    let file = root.join("work.rs");
    fs::write(&file, "fn work() {}\n")?;
    fs::write(root.join("deleted.rs"), "fn deleted() {}\n")?;
    fixture.index(BASE, &[&root])?;
    let cited = fixture.hit(BASE, "work")?;
    fs::write(&file, "fn work() { changed(); }\n")?;
    fs::remove_file(root.join("deleted.rs"))?;
    fs::write(root.join("new.rs"), "fn added() {}\n")?;
    fs::write(root.join("binary.rs"), [0, 1])?;
    let output = fixture
        .command(
            BASE,
            &[
                "status",
                "--root",
                root.to_str().unwrap(),
                "--check-freshness",
                "--json",
            ],
        )
        .env(
            "SEMLAR_MODEL_DIR",
            fixture.temp.path().join("missing-model"),
        )
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let state: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(state["fresh"], false);
    assert_eq!(state["changed_files"], 1);
    assert_eq!(state["new_files"], 1);
    assert_eq!(state["deleted_files"], 1);
    assert_eq!(
        state["sample_paths"],
        serde_json::json!(["deleted.rs", "new.rs", "work.rs"])
    );
    let stale = fixture.output(
        BASE,
        &["get", handle(&cited), "--context-lines", "1", "--json"],
        "",
    )?;
    assert!(!stale.status.success());
    let error: Value = serde_json::from_slice(&stale.stdout)?;
    assert_eq!(error["error"], "stale_source");
    assert_eq!(error["root"].as_str(), root.to_str());
    assert_eq!(error["suggested_commands"].as_array().unwrap().len(), 2);
    fixture.index(BASE, &[&root])?;
    let retired = fixture.output(
        BASE,
        &["get", handle(&cited), "--context-lines", "1", "--json"],
        "",
    )?;
    assert!(!retired.status.success());
    let error: Value = serde_json::from_slice(&retired.stdout)?;
    assert_eq!(error["error"], "citation_unavailable");
    assert_eq!(error["path"].as_str(), file.to_str());
    for (command, query) in [("refs", "new_reference"), ("trace", "new_call")] {
        fs::write(&file, format!("fn work() {{ {query}(); }}\n"))?;
        let mut args = vec![command];
        if command == "trace" {
            args.push("--call");
        }
        args.extend([
            query,
            "--root",
            root.to_str().unwrap(),
            "--refresh",
            "--json",
        ]);
        let found = fixture.json(BASE, &args)?;
        assert_eq!(found["refreshed"]["changed_files"], 1);
        assert!(found.to_string().contains(file.to_str().unwrap()));
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned base model"]
fn concurrent_manual_and_query_refresh_preserve_admission_and_reuse_embeddings() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("refresh")?;
    fs::write(root.join("note.md"), "# Stable\nStable note text.\n")?;
    fs::write(root.join("code.rs"), "fn excluded() {}\n")?;
    fixture.json(
        BASE,
        &[
            "index",
            root.to_str().unwrap(),
            "--notes-only",
            "--include-ignored",
            "--json",
        ],
    )?;
    fs::write(root.join("another.md"), "# Added\nAdded note text.\n")?;
    let manual = fixture
        .command(BASE, &["index", root.to_str().unwrap(), "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let result = fixture.json(
        BASE,
        &[
            "search",
            "Stable",
            "--root",
            root.to_str().unwrap(),
            "--mode",
            "lexical",
            "--refresh",
            "--json",
        ],
    )?;
    let manual = manual.wait_with_output()?;
    ensure!(
        manual.status.success(),
        "{}",
        String::from_utf8_lossy(&manual.stderr)
    );
    assert!(result["refreshed"]["reused_embeddings"].as_u64().unwrap() >= 1);
    assert!(result["refreshed"]["generation"].as_str().is_some());
    fs::write(root.join(".gitignore"), "ignored/\n")?;
    fs::create_dir(root.join("ignored"))?;
    fs::write(
        root.join("ignored/hidden.md"),
        "# Hidden\nHidden admission marker.\n",
    )?;
    let updated = fixture.json(
        BASE,
        &[
            "context",
            "Hidden admission marker",
            "--root",
            root.to_str().unwrap(),
            "--mode",
            "lexical",
            "--budget-bytes",
            "2048",
            "--refresh",
            "--json",
        ],
    )?;
    assert!(
        updated["context"]
            .as_str()
            .unwrap()
            .contains("Hidden admission marker")
    );
    let state = fixture.json(
        BASE,
        &[
            "status",
            "--root",
            root.to_str().unwrap(),
            "--check-freshness",
            "--json",
        ],
    )?;
    assert_eq!(state["notes_only"], true);
    assert_eq!(state["include_ignored"], true);
    assert_eq!(state["files"], 3);
    assert_eq!(state["fresh"], true);
    Ok(())
}

#[cfg(unix)]
#[test]
#[ignore = "requires PostgreSQL and pinned base model"]
fn watch_coalesces_atomic_saves_and_exits_on_termination() -> Result<()> {
    use std::{
        io::{BufRead, BufReader},
        sync::mpsc,
        thread,
        time::Duration,
    };
    let fixture = Fixture::new()?;
    let root = fixture.root("watch")?;
    let file = root.join("work.rs");
    fs::write(&file, "fn before() {}\n")?;
    fixture.index(BASE, &[&root])?;
    let mut child = fixture
        .command(
            BASE,
            &[
                "watch",
                root.to_str().unwrap(),
                "--debounce-ms",
                "300",
                "--json",
            ],
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let _ = send.send(line);
        }
    });
    let event = || -> Result<Value> {
        Ok(serde_json::from_str(
            &receive.recv_timeout(Duration::from_secs(30))??,
        )?)
    };
    while event()?["event"] != "ready" {}
    for text in ["fn interim() {}\n", "fn final_edit() {}\n"] {
        fs::write(root.join("work.tmp"), text)?;
        fs::rename(root.join("work.tmp"), &file)?;
        thread::sleep(Duration::from_millis(25));
    }
    let refreshed = event()?;
    assert_eq!(refreshed["event"], "refreshed");
    assert_eq!(refreshed["changed_files"], 1);
    thread::sleep(Duration::from_millis(400));
    assert!(receive.try_recv().is_err());
    // Block the next refresh inside its transaction, then signal shutdown.
    let key: i64 = fixture
        .sql(&format!("SELECT hashtextextended('{BASE}',7319)"))?
        .parse()?;
    let held = fixture.advisory_lock(key)?;
    fs::write(&file, "fn final_edit() { finished(); }\n")?;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if fixture.sql("SELECT count(*) FROM pg_locks WHERE locktype='advisory' AND database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND NOT granted")?
            != "0"
        {
            break;
        }
        ensure!(
            std::time::Instant::now() < deadline,
            "watch did not enter refresh transaction"
        );
        thread::sleep(Duration::from_millis(25));
    }
    let stop = std::process::Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()?;
    ensure!(stop.success(), "could not signal watcher");
    thread::sleep(Duration::from_millis(50));
    assert!(child.try_wait()?.is_none());
    drop(held);
    ensure!(child.wait()?.success(), "watcher failed on termination");
    let result = fixture.json(
        BASE,
        &[
            "search",
            "final_edit",
            "--root",
            root.to_str().unwrap(),
            "--mode",
            "lexical",
            "--json",
        ],
    )?;
    assert!(
        result["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|hit| hit["symbol"] == "final_edit"
                && hit["text"].as_str().unwrap().contains("finished"))
    );
    Ok(())
}
