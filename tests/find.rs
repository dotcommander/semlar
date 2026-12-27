use anyhow::Result;
use std::{fs, path::Path, process::Command};

fn find(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_semlar"));
    command
        .current_dir(root)
        .arg("find")
        .env("DATABASE_URL", "postgres:///unavailable_find_fixture")
        .env("SEMLAR_MODEL_DIR", root.join("missing-model"));
    command
}

#[test]
fn question_selects_the_stopping_condition_with_its_context() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::write(
        root.join("a.py"),
        "def log_backoff():\n    log(\"retry\")\n",
    )?;
    fs::write(
        root.join("z.py"),
        "# task loop\nwhile pending:\n    # stop at the limit\n    if retry_count == limit:\n        break\n    send(job)\n    record(job)\n",
    )?;
    fs::write(root.join(".gitignore"), "ignored.py\n")?;
    for path in ["ignored.py", "ignored.csv", ".hidden.py"] {
        fs::write(root.join(path), "excluded_marker")?;
    }
    fs::create_dir(root.join("vendor"))?;
    fs::write(root.join("vendor/dep.py"), "excluded_marker")?;

    let plain = find(root).arg("retry").output()?;
    assert!(plain.status.success(), "{:?}", plain);
    assert!(plain.stdout.starts_with(b"a.py:1-2\n"));
    let output = find(root)
        .args(["retry|backoff", "--ask", "When do retries stop?"])
        .output()?;
    assert!(output.status.success(), "{:?}", output);
    assert_eq!(
        String::from_utf8(output.stdout)?,
        "z.py:2-6\nwhile pending:\n    # stop at the limit\n    if retry_count == limit:\n        break\n    send(job)\n"
    );

    let empty = find(root).arg("excluded_marker").output()?;
    assert!(empty.status.success(), "{:?}", empty);
    assert_eq!(empty.stdout, b"No matches.\n");
    Ok(())
}

#[test]
fn reports_invalid_regex_and_works_without_rg_even_in_an_empty_checkout() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let invalid = find(dir.path()).arg("[").output()?;
    assert!(!invalid.status.success());
    let diagnostic = [invalid.stdout, invalid.stderr].concat();
    assert!(String::from_utf8(diagnostic)?.contains("regex"));
    fs::write(
        dir.path().join("retry.rs"),
        "fn retry_with_backoff() { backoff(); }\n",
    )?;
    let output = find(dir.path())
        .arg("retry|backoff")
        .env("PATH", "")
        .output()?;
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8(output.stdout)?.contains("retry_with_backoff"));
    Ok(())
}

#[test]
fn question_only_covers_distinct_concepts_without_models_or_database() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::write(
        root.join("a.rs"),
        "fn logging() {\n    log(\"retry retry retry retry retry retry\");\n}\n",
    )?;
    fs::write(
        root.join("b.rs"),
        "fn unrelated() {\n    loop {\n        break;\n    }\n}\n",
    )?;
    fs::write(
        root.join("z.rs"),
        "fn deliver() {\n    let max_attempts = 3;\n    loop {\n        if attempts >= max_attempts {\n            break;\n        }\n        send();\n    }\n}\n",
    )?;
    fs::write(
        root.join("batch.rs"),
        "fn ordered_batch() {\n    process_batch();\n}\n\nfn refresh_cache() {\n    cache.clear();\n}\n",
    )?;

    let output = find(root)
        .args(["--ask", "When do attempts break?"])
        .output()?;
    assert!(output.status.success(), "{:?}", output);
    let text = String::from_utf8(output.stdout)?;
    assert!(text.starts_with("z.rs:1-9\n"), "{text}");
    assert!(
        text.contains("if attempts >= max_attempts {\n            break;"),
        "{text}"
    );

    for (question, expected) in [
        ("Where is RefreshCache?", "fn refresh_cache()"),
        ("Where is ordered_batch?", "fn ordered_batch()"),
    ] {
        let output = find(root).args(["--ask", question]).output()?;
        assert!(output.status.success(), "{:?}", output);
        assert!(String::from_utf8(output.stdout)?.contains(expected));
    }
    let plain = find(root).arg("ordered_batch").output()?;
    assert!(plain.status.success(), "{:?}", plain);
    assert!(String::from_utf8(plain.stdout)?.contains("fn ordered_batch()"));

    let narrowed = find(root)
        .args(["log\\(", "--ask", "When do retries stop?"])
        .output()?;
    assert!(narrowed.status.success(), "{:?}", narrowed);
    assert!(narrowed.stdout.starts_with(b"a.rs:"));
    let no_match = find(root)
        .args(["--ask", "Where is flibbertigibbet?"])
        .output()?;
    assert!(no_match.status.success(), "{:?}", no_match);
    assert_eq!(no_match.stdout, b"No matches.\n");
    for question in ["", "When do the", "?!"] {
        let output = find(root).args(["--ask", question]).output()?;
        assert!(!output.status.success(), "{:?}", output);
        assert!(
            String::from_utf8([output.stdout, output.stderr].concat())?
                .contains("semlar find --ask")
        );
    }
    Ok(())
}

#[test]
fn structured_find_is_scoped_and_preserves_exact_ranges() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::create_dir(root.join("src"))?;
    fs::write(
        root.join("src/a.rs"),
        "fn ordered_batch() {\n    println!(\"ordered_batch\");\n}\n",
    )?;
    fs::write(root.join("outside.rs"), "fn ordered_batch() {}\n")?;
    let output = find(root)
        .args([
            "ordered_batch",
            "--json",
            "--limit",
            "3",
            "--dir",
            "src",
            "--explain",
        ])
        .output()?;
    assert!(output.status.success(), "{output:?}");
    let value: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(value["source"], "worktree");
    let hits = value["hits"].as_array().unwrap();
    assert!(!hits.is_empty() && hits.len() <= 3);
    for hit in hits {
        let path = hit["path"].as_str().unwrap();
        assert!(path.starts_with("src/"), "{path}");
        let bytes = fs::read(root.join(path))?;
        let start = hit["start_byte"].as_u64().unwrap() as usize;
        let end = hit["end_byte"].as_u64().unwrap() as usize;
        assert_eq!(&bytes[start..end], hit["text"].as_str().unwrap().as_bytes());
        assert!(hit["explanation"]["lexical"].is_number());
    }
    let output = find(root).args(["absent_symbol", "--json"]).output()?;
    assert!(output.status.success(), "{output:?}");
    let value: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(value["hits"], serde_json::json!([]));
    for dir in ["../", "/tmp", ""] {
        let output = find(root).args(["ordered_batch", "--dir", dir]).output()?;
        assert!(!output.status.success(), "{output:?}");
    }
    Ok(())
}

#[test]
fn question_search_and_ask_work_without_ripgrep() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::write(
        root.join("worker.rs"),
        "fn retry_batch() {\n    if attempts >= max_attempts {\n        break;\n    }\n}\n",
    )?;
    for args in [
        vec!["find", "--ask", "When do retries stop?", "--json"],
        vec!["ask", "When do retries stop?"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_semlar"))
            .current_dir(root)
            .env_clear()
            .env("HOME", root)
            .env("PATH", root.join("missing-bin"))
            .env("SEMLAR_CONFIG", root.join("missing.toml"))
            .args(args)
            .output()?;
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8(output.stdout)?.contains("max_attempts"));
    }
    Ok(())
}

#[test]
fn local_questions_preserve_source_bytes_and_only_charge_matching_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let unrelated = vec![b'x'; 8 << 20];
    fs::write(root.join("unrelated.txt"), &unrelated)?;
    for n in 1..9 {
        fs::hard_link(
            root.join("unrelated.txt"),
            root.join(format!("unrelated{n}.txt")),
        )?;
    }
    let source = b"outside\r\none\r\ntwo\r\nNeEdLe\r\nfour\r\nNEEDLE\r\nsix\r\nseven";
    fs::write(root.join("z.txt"), source)?;
    fs::write(root.join(".gitignore"), "ignored.txt\n")?;
    fs::write(root.join("ignored.txt"), b"needle")?;
    fs::write(root.join(".hidden.txt"), b"needle")?;
    let output = find(root)
        .args(["--ask", "needle"])
        .env("PATH", dir.path())
        .output()?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        [b"z.txt:2-8\n".as_slice(), &source[9..]].concat()
    );
    Ok(())
}

#[test]
fn explicit_root_resolves_paths_in_the_ripgrep_process_directory() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("project");
    let unrelated = fixture.path().join("elsewhere");
    fs::create_dir_all(root.join("child"))?;
    fs::create_dir(&unrelated)?;
    fs::write(root.join("same.rs"), "fn needle() { target_excerpt(); }\n")?;
    fs::write(
        unrelated.join("same.rs"),
        "fn needle() { wrong_excerpt(); }\n",
    )?;
    for cwd in [&root, &root.join("child"), &unrelated] {
        let output = find(cwd)
            .arg("needle")
            .arg("--root")
            .arg(&root)
            .arg("--json")
            .output()?;
        assert!(output.status.success(), "{output:?}");
        let value: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(value["hits"][0]["path"], "same.rs");
        assert_eq!(
            value["hits"][0]["text"],
            "fn needle() { target_excerpt(); }\n"
        );
    }
    Ok(())
}

#[test]
fn local_find_and_ask_tolerate_unknown_environment_and_saved_models() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path();
    fs::write(
        root.join("worker.rs"),
        "fn retry_batch() { stop_retry(); }\n",
    )?;
    let config = root.join("settings.toml");
    fs::write(&config, "model = 'removed-registration'\n")?;
    for args in [
        vec!["find", "retry", "--json"],
        vec!["find", "--ask", "retry", "--json"],
        vec!["ask", "retry"],
    ] {
        for environment_model in [None, Some("unregistered-model")] {
            let mut command = Command::new(env!("CARGO_BIN_EXE_semlar"));
            command
                .current_dir(root)
                .args(&args)
                .env("SEMLAR_CONFIG", &config)
                .env(
                    "SEMLAR_DATABASE_URL",
                    "postgresql://127.0.0.1:1/unavailable_model_fixture",
                )
                .env_remove("SEMLAR_MODEL");
            if let Some(model) = environment_model {
                command.env("SEMLAR_MODEL", model);
            }
            let output = command.output()?;
            assert!(output.status.success(), "{args:?}: {output:?}");
            assert!(String::from_utf8(output.stdout)?.contains("stop_retry"));
        }
    }
    Ok(())
}
