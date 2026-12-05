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
fn reports_invalid_regex_and_missing_rg_even_in_an_empty_checkout() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let invalid = find(dir.path()).arg("[").output()?;
    assert!(!invalid.status.success());
    assert!(String::from_utf8(invalid.stderr)?.contains("regex"));
    let missing = find(dir.path())
        .arg("retry")
        .env("PATH", dir.path())
        .output()?;
    assert!(!missing.status.success());
    // The CLI framework can render application errors on stdout.
    let diagnostic = [missing.stdout, missing.stderr].concat();
    assert!(String::from_utf8(diagnostic)?.contains("install ripgrep"));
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
        .args(["--ask", "When do retries stop?"])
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
