use anyhow::Result;
use serde_json::Value;
use std::process::Command;

fn list(args: &[&str]) -> Result<std::process::Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_semlar"))
        .arg("list")
        .args(args)
        .env("DATABASE_URL", "postgres:///unavailable_catalog_fixture")
        .env("SEMLAR_MODEL_DIR", "/nonexistent")
        .env("NO_COLOR", "1")
        .output()?)
}

#[test]
fn default_catalog_groups_semlar_commands_without_framework_noise() -> Result<()> {
    let output = list(&[])?;
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout)?;
    assert!(text.starts_with("Semlar "), "{text}");
    for expected in [
        "find",
        "search",
        "context",
        "review",
        "Worktree",
        "Citations & Navigation",
    ] {
        assert!(text.contains(expected), "missing {expected} in {text}");
    }
    for excluded in ["Laravel for Rust", "queue:work", "schedule:run", "db:seed"] {
        assert!(!text.contains(excluded), "unexpected {excluded} in {text}");
    }
    Ok(())
}

#[test]
fn json_catalog_describes_offline_and_indexed_capabilities() -> Result<()> {
    let output = list(&["--json"])?;
    assert!(output.status.success(), "{output:?}");
    let descriptors: Vec<Value> = serde_json::from_slice(&output.stdout)?;
    for descriptor in &descriptors {
        assert!(descriptor["name"].is_string());
        assert!(descriptor["group"].is_string());
        assert!(descriptor["summary"].is_string());
        for key in ["requires_database", "requires_model", "supports_json"] {
            assert!(descriptor[key].is_boolean(), "{descriptor}");
        }
    }
    let find = descriptors
        .iter()
        .find(|entry| entry["name"] == "find")
        .unwrap();
    assert_eq!(find["requires_database"], false);
    assert_eq!(find["requires_model"], false);
    assert_eq!(find["supports_json"], true);
    let review = descriptors
        .iter()
        .find(|entry| entry["name"] == "review")
        .unwrap();
    assert_eq!(review["requires_database"], false);
    assert_eq!(review["requires_model"], false);
    assert_eq!(
        descriptors
            .iter()
            .filter(|entry| entry["name"] == "find")
            .count(),
        1
    );
    Ok(())
}

#[test]
fn all_retains_framework_administration_commands() -> Result<()> {
    let output = list(&["--all"])?;
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout)?;
    for command in ["queue:work", "schedule:run", "db:seed"] {
        assert!(text.contains(command), "missing {command} in {text}");
    }
    Ok(())
}
