mod common;

use anyhow::Result;
use common::{BASE, Fixture};
use std::{fs, process::Command};

#[test]
fn database_failure_precedes_model_download() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let missing = temp.path().join("missing-model");
    let output = Command::new(env!("CARGO_BIN_EXE_semlar"))
        .current_dir(temp.path())
        .env(
            "DATABASE_URL",
            "postgres://test:private-password@127.0.0.1:1/setup_missing",
        )
        .env_remove("DB_WRITE_URL")
        .env("SEMLAR_MODEL", BASE)
        .env("SEMLAR_MODEL_DIR", &missing)
        .args(["index", ".", "--json"])
        .output()?;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("database setup_missing"), "{error}");
    assert!(
        error.contains("createdb --host '127.0.0.1' --port 1 -- 'setup_missing'"),
        "{error}"
    );
    assert!(
        error.contains("semlar ask 'When do retries stop?'"),
        "{error}"
    );
    assert!(!error.contains("private-password"), "{error}");
    assert!(!error.contains("Install now?"), "{error}");
    assert!(!missing.exists());
    Ok(())
}

#[test]
fn redirected_index_leaves_pending_migrations_undone() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("setup")?;
    let last = fixture.sql("SELECT max(migration) FROM migrations")?;
    fixture.sql(&format!("DELETE FROM migrations WHERE migration='{last}'"))?;
    let output = fixture.output(BASE, &["index", root.to_str().unwrap(), "--json"], "yes\n")?;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("Pending migration"), "{error}");
    assert!(error.contains("semlar migrate --force"), "{error}");
    assert!(!error.contains("[y/N]"), "{error}");
    assert_eq!(
        fixture.sql(&format!(
            "SELECT count(*) FROM migrations WHERE migration='{last}'"
        ))?,
        "0"
    );
    Ok(())
}

#[test]
fn index_reports_disabled_pgvector() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("extension-setup")?;
    fixture.sql("DROP EXTENSION vector CASCADE")?;
    let output = fixture.output(BASE, &["index", root.to_str().unwrap(), "--json"], "")?;
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("pgvector") && error.contains("CREATE EXTENSION vector"),
        "{error}"
    );
    Ok(())
}

#[test]
fn redirected_index_reports_exact_custom_model_install() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("model-setup")?;
    let directory = fixture.temp.path().join("model's assets");
    let output = fixture
        .command(BASE, &["index", root.to_str().unwrap(), "--no-interaction"])
        .env("SEMLAR_MODEL_DIR", &directory)
        .output()?;
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("config.json, tokenizer.json, model.safetensors"),
        "{error}"
    );
    assert!(error.contains("model'\\''s assets'"), "{error}");
    assert!(!error.contains("[y/N]"), "{error}");
    assert!(error.contains("semlar model install --model potion-base-32M --directory "));
    assert!(!directory.exists());
    Ok(())
}

#[test]
fn successful_index_keeps_json_and_suggests_ask_and_scoped_search() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("project's notes")?;
    fs::write(
        root.join("README.md"),
        "# Retry worker\n\nThe worker stops after three retries.\n",
    )?;
    let output = fixture.success(BASE, &["index", root.to_str().unwrap()], "")?;
    assert!(output.contains("semlar ask 'When do retries stop?'"));
    assert!(output.contains("semlar search 'What does this project do?' --root '"));
    assert!(output.contains("project'\\''s notes"));
    let search = fixture.json(
        BASE,
        &[
            "search",
            "What does this project do?",
            "--root",
            root.to_str().unwrap(),
            "--mode",
            "semantic",
            "--limit",
            "1",
            "--json",
        ],
    )?;
    let cited = &search["hits"][0];
    assert!(cited["handle"].as_str().unwrap().starts_with("sem1-"));
    assert!(cited["text"].as_str().unwrap().contains("three retries"));
    let stats = fixture.index(BASE, &[&root])?;
    assert!(stats["total_passages"].as_u64().unwrap() > 0);
    assert!(stats.get("search").is_none());
    Ok(())
}
