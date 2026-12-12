mod common;

use anyhow::Result;
use common::*;
use serde_json::Value;
use std::{fs, path::Path};

fn trace(fixture: &Fixture, diagnostic: &str, root: Option<&Path>) -> Result<Value> {
    let mut args = vec!["trace", "--limit", "1", "--json"];
    if let Some(root) = root {
        args.extend(["--root", root.to_str().unwrap()]);
    }
    Ok(serde_json::from_str(
        &fixture.success(BASE, &args, diagnostic)?,
    )?)
}

#[test]
#[ignore = "requires PostgreSQL and pinned base model assets"]
fn roots_scope_locations_messages_and_reference_limits_even_offline() -> Result<()> {
    let fixture = Fixture::new()?;
    let a = fixture.root("a")?;
    let b = fixture.root("b")?;
    for root in [&a, &b] {
        fs::create_dir(root.join("src"))?;
        fs::write(
            root.join("src/main.rs"),
            "fn open() {\n    panic!(\"cache generation mismatch\");\n}\n",
        )?;
    }
    // More references in the first root must not consume the second root's limit.
    fs::write(a.join("extra.rs"), "fn another() { needle(); }\n")?;
    fs::write(a.join("more.rs"), "fn more() { needle(); }\n")?;
    fs::write(b.join("reference.rs"), "fn one() { needle(); }\n")?;
    fs::write(b.join("worker.py"), "def work():\n    return 1\n")?;
    fixture.index(BASE, &[&a, &b])?;
    let python = trace(&fixture, "worker.py:2", Some(&b))?;
    let hit = &python["hits"][0];
    assert_eq!(hit["line"], 2);
    assert_citation(&fixture, BASE, hit)?;
    assert!(array(&trace(&fixture, "src/main.rs:2", None)?, "hits").is_empty());

    for root in [&a, &b] {
        for input in ["src/main.rs:2", "cache generation mismatch"] {
            let result = trace(&fixture, input, Some(root))?;
            let hits = array(&result, "hits");
            assert_eq!(hits.len(), 1, "{result}");
            assert_eq!(hits[0]["path"], root.join("src/main.rs").to_str().unwrap());
            assert_eq!(result["truncated"], false);
            assert_citation(&fixture, BASE, &hits[0])?;
        }
    }

    let references = fixture.json(
        BASE,
        &[
            "refs",
            "needle",
            "--root",
            b.to_str().unwrap(),
            "--limit",
            "1",
            "--json",
        ],
    )?;
    let code = &references["groups"]["code"];
    assert_eq!(array(code, "lines").len(), 1);
    assert_eq!(code["truncated"], false);
    assert_eq!(
        code["lines"][0]["path"],
        b.join("reference.rs").to_str().unwrap()
    );
    let limited = fixture.json(
        BASE,
        &[
            "refs",
            "needle",
            "--root",
            a.to_str().unwrap(),
            "--limit",
            "1",
            "--json",
        ],
    )?;
    assert_eq!(limited["groups"]["code"]["truncated"], true);

    fs::remove_dir_all(&b)?;
    assert_eq!(
        trace(&fixture, "src/main.rs:2", Some(&b))?["hits"][0]["path"],
        b.join("src/main.rs").to_str().unwrap()
    );
    let offline = fixture.json(
        BASE,
        &[
            "refs",
            "needle",
            "--root",
            b.to_str().unwrap(),
            "--limit",
            "1",
            "--json",
        ],
    )?;
    assert_eq!(references, offline);
    assert!(
        !fixture
            .output(
                BASE,
                &[
                    "refs",
                    "needle",
                    "--root",
                    "/missing/unregistered-root",
                    "--json"
                ],
                "",
            )?
            .status
            .success()
    );
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned base model assets"]
fn checkout_scope_is_independent_of_output_mode() -> Result<()> {
    let fixture = Fixture::new()?;
    let a = fixture.root("a")?;
    let b = fixture.root("b")?;
    for (root, checkout) in [(&a, "alpha"), (&b, "beta")] {
        fs::create_dir(root.join("src"))?;
        fs::write(
            root.join("src/search.rs"),
            format!("fn refresh() {{ refresh_marker(); {checkout}(); }}\n"),
        )?;
    }
    fixture.index(BASE, &[&a, &b])?;
    let nested = a.join("src");
    let run = |cwd: &Path, args: &[&str], scope: &str| -> Result<Value> {
        let output = fixture
            .command(BASE, args)
            .env("SEMLAR_SCOPE", scope)
            .current_dir(cwd)
            .output()?;
        anyhow::ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    for args in [
        vec!["search", "refresh", "--mode", "lexical"],
        vec![
            "context",
            "refresh",
            "--mode",
            "lexical",
            "--budget-bytes",
            "2048",
        ],
        vec!["refs", "refresh_marker"],
        vec!["trace", "--call", "refresh_marker"],
    ] {
        let mut args = args;
        args.extend(["--json", "--no-interaction"]);
        let local = run(&nested, &args, "nearest")?;
        assert_eq!(local["scope"], "nearest_root");
        assert!(!local.to_string().contains(b.to_str().unwrap()));
        if matches!(args[0], "search" | "context") {
            assert_eq!(local["snapshot"]["root"].as_str(), a.to_str());
        }
        let global = run(fixture.temp.path(), &args, "nearest")?;
        assert_eq!(global["scope"], "all_roots");
        assert!(
            global.to_string().contains(b.to_str().unwrap()),
            "{args:?}: {global}"
        );
        assert_eq!(run(&nested, &args, "all")?["scope"], "all_roots");
        let mut explicit = args.clone();
        explicit.extend(["--root", b.to_str().unwrap()]);
        assert_eq!(run(&nested, &explicit, "all")?["scope"], "explicit_root");
        args.push("--all-roots");
        assert_eq!(run(&nested, &args, "nearest")?["scope"], "all_roots");
    }
    let args = [
        "search", "refresh", "--mode", "lexical", "--dir", "src", "--json",
    ];
    assert_eq!(
        run(&nested, &args, "nearest")?["hits"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        !fixture
            .command(BASE, &args)
            .current_dir(&nested)
            .env("SEMLAR_SCOPE", "all")
            .status()?
            .success()
    );
    assert!(
        !fixture
            .command(BASE, &["refs", "refresh", "--strict-root"])
            .current_dir(fixture.temp.path())
            .env("SEMLAR_SCOPE", "nearest")
            .status()?
            .success()
    );
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned base model assets"]
fn audit_strict_root_overrides_all_default_and_preserves_explicit_root() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("strict-root")?;
    fs::write(root.join("work.rs"), "fn audit_marker() {}\n")?;
    fixture.index(BASE, &[&root])?;
    let args = [
        "search",
        "audit_marker",
        "--mode",
        "lexical",
        "--strict-root",
        "--json",
    ];
    let output = fixture
        .command(BASE, &args)
        .env("SEMLAR_SCOPE", "all")
        .current_dir(&root)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(value["scope"], "nearest_root");
    let output = fixture
        .command(BASE, &args)
        .env("SEMLAR_SCOPE", "all")
        .current_dir(fixture.temp.path())
        .output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("current directory is not inside"));
    let mut explicit = args.to_vec();
    explicit.extend(["--root", root.to_str().unwrap()]);
    let output = fixture
        .command(BASE, &explicit)
        .env("SEMLAR_SCOPE", "all")
        .current_dir(fixture.temp.path())
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(value["scope"], "explicit_root");
    Ok(())
}

#[test]
fn audit_strict_root_conflicts_with_all_roots_without_database() -> Result<()> {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_semlar"))
        .args(["search", "needle", "--strict-root", "--all-roots"])
        .output()?;
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("--strict-root") && error.contains("--all-roots"),
        "{error}"
    );
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned base model assets"]
fn agent_quick_reference_reuses_citations_and_preserves_patch_output() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("checkout")?;
    fs::write(root.join("index.rs"), "fn refresh() { index_refresh(); }\n")?;
    fixture.index(BASE, &[&root])?;
    let json = |args: &[&str]| -> Result<Value> {
        let output = fixture.command(BASE, args).current_dir(&root).output()?;
        anyhow::ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    assert_eq!(
        json(&["find", "refresh", "--root", ".", "--json"])?["hits"][0]["path"],
        "index.rs"
    );
    let found = json(&[
        "search",
        "index refresh",
        "--root",
        ".",
        "--refresh",
        "--json",
    ])?;
    let citation = handle(&found["hits"][0]);
    let context = json(&[
        "context",
        "index refresh",
        "--root",
        ".",
        "--mode",
        "lexical",
        "--budget-bytes",
        "2048",
        "--json",
    ])?;
    assert!(!array(&context, "sources").is_empty());
    assert_eq!(
        json(&["get", citation, "--context-lines", "3", "--json"])?["symbol"],
        "refresh"
    );
    assert_eq!(
        json(&["impact", citation, "--json"])?["resolution"],
        "syntactic_name"
    );

    let patch = "--- a/index.rs\n+++ b/index.rs\n@@ -1 +1 @@\n-fn refresh() { old(); }\n+fn refresh() { index_refresh(); }\n";
    let review: Value = serde_json::from_str(&fixture.success(
        BASE,
        &["review", "--root", root.to_str().unwrap(), "--json"],
        patch,
    )?)?;
    assert_eq!(review["change_coverage"], "complete");
    let review: Value = serde_json::from_str(&fixture.success(
        BASE,
        &[
            "review",
            "--root",
            root.to_str().unwrap(),
            "--refresh",
            "--json",
        ],
        patch,
    )?)?;
    assert_eq!(review["refreshed"]["root"].as_str(), root.to_str());
    assert_eq!(review["change_coverage"], "complete");

    use std::{io::Write, process::Stdio};
    let mut child = fixture
        .command(BASE, &["review", "--root", ".", "--json"])
        .current_dir(&root)
        .env("SEMLAR_DATABASE_URL", "postgresql://127.0.0.1:1/offline")
        .env("SEMLAR_MODEL_DIR", root.join("missing"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    child.stdin.take().unwrap().write_all(patch.as_bytes())?;
    let output = child.wait_with_output()?;
    assert!(output.status.success());
    let offline: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(offline["index_evidence"]["status"], "unavailable");
    assert_eq!(offline["change_coverage"], "complete");
    assert!(
        offline["hunks"][0]["patch_handle"]
            .as_str()
            .unwrap()
            .starts_with("patch1-")
    );
    Ok(())
}
