use anyhow::{Context, Result};
use std::{
    fs,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

fn ask(root: &Path, question: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_semlar"));
    command
        .current_dir(root)
        .args(["ask", question])
        .env(
            "DATABASE_URL",
            "postgresql://127.0.0.1:1/unavailable_ask_fixture",
        )
        .env("SEMLAR_MODEL_DIR", root.join("missing-model"));
    command
}

#[test]
fn offline_question_prints_an_openable_exact_guard_excerpt() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::write(
        root.join("a.rs"),
        "fn log_retry() {\n    log(\"retry retry retry\");\n}\n",
    )?;
    let source = "fn deliver() {\n    let max_attempts = 3;\n    loop {\n        if attempts >= max_attempts {\n            break;\n        }\n        send();\n    }\n}\n";
    fs::write(root.join("z.rs"), source)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::write(root.join("rg"), "#!/bin/sh\nexit 77\n")?;
        fs::set_permissions(root.join("rg"), fs::Permissions::from_mode(0o755))?;
    }
    let started = Instant::now();
    let output = ask(root, "When do retries stop?")
        .env("PATH", root)
        .output()?;
    assert!(output.status.success(), "{output:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
    let stdout = String::from_utf8(output.stdout)?;
    let (citation, excerpt) = stdout.split_once('\n').context("citation line")?;
    let (path, range) = citation.rsplit_once(':').context("citation path")?;
    let (start, end) = range.split_once('-').context("citation range")?;
    let start = start.parse::<usize>()?;
    let end = end.parse::<usize>()?;
    let cited = fs::read_to_string(root.join(path))?;
    let expected: String = cited
        .split_inclusive('\n')
        .skip(start - 1)
        .take(end - start + 1)
        .collect();
    assert_eq!(excerpt, expected);
    assert!(excerpt.contains("max_attempts"));
    assert!(excerpt.contains("break;"));
    assert!(String::from_utf8(output.stderr)?.contains("using local search"));
    let empty = ask(root, "flibbertigibbet").output()?;
    assert!(empty.status.success(), "{empty:?}");
    assert_eq!(empty.stdout, b"No matches.\n");
    Ok(())
}

#[test]
fn invalid_questions_supply_the_ask_example() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for question in [None, Some(""), Some("When do the"), Some("?!")] {
        let output = Command::new(env!("CARGO_BIN_EXE_semlar"))
            .current_dir(dir.path())
            .arg("ask")
            .args(question)
            .output()?;
        assert!(!output.status.success(), "{output:?}");
        assert!(
            String::from_utf8([output.stdout, output.stderr].concat())?
                .contains("semlar ask 'When do retries stop?'")
        );
    }
    Ok(())
}
