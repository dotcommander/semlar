mod common;

use anyhow::Result;
use common::*;
use std::{fs, process::Command};

#[test]
#[ignore = "requires PostgreSQL and pinned base model assets"]
fn fresh_shell_ask_uses_persisted_index_settings_and_ignores_dotenv() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("checkout")?;
    fs::write(
        root.join("worker.rs"),
        "fn retry_batch() { indexed_fixture_marker(); }\n",
    )?;
    fixture.index(BASE, &[&root])?;
    let model_dir = std::env::var_os("SEMLAR_MODEL_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or(app::search_model_dir(BASE)?);
    let config = fixture.temp.path().join("settings.toml");
    fs::write(
        &config,
        toml::to_string(&std::collections::BTreeMap::from([
            ("database_url", fixture.url.as_str()),
            ("model", BASE),
            ("model_dir", model_dir.to_str().unwrap()),
        ]))?,
    )?;
    fs::write(
        root.join(".env"),
        "DATABASE_URL=postgresql://127.0.0.1:1/wrong_database\nSEMLAR_MODEL=invalid_model\nSERVER_PORT=invalid\n",
    )?;
    // An indexed answer contains the old text. The offline fallback sees only
    // replacement(), which has no words from the question.
    fs::write(
        root.join("worker.rs"),
        "fn replacement() { unrelated_marker(); }\n",
    )?;
    let output = Command::new(env!("CARGO_BIN_EXE_semlar"))
        .current_dir(&root)
        .env_clear()
        .env("HOME", fixture.temp.path())
        .env("SEMLAR_CONFIG", &config)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .args(["ask", "Where is retry_batch?"])
        .output()?;
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout)?;
    assert!(text.contains("indexed_fixture_marker"), "{text}");
    assert!(!text.contains("replacement"), "{text}");
    Ok(())
}
