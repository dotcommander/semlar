mod common;
use anyhow::{Result, ensure};
use std::{
    io::Write,
    process::{Command, Stdio},
};

const PATCH: &str = "--- a/job.rs\n+++ b/job.rs\n@@ -1 +1 @@\n-old\n+new\n";

fn get(program: &str, patch: &str, handle: &str) -> Result<std::process::Output> {
    let mut child = Command::new(program)
        .args(["get", handle, "--patch", "-", "--json"])
        .env("DATABASE_URL", "postgres:///unavailable_review_client_test")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child.stdin.take().unwrap().write_all(patch.as_bytes())?;
    Ok(child.wait_with_output()?)
}

#[test]
fn patch_client_and_compatibility_command_verify_the_same_bytes_without_an_index() -> Result<()> {
    let handle = format!("patch1-{}-1", blake3::hash(PATCH.as_bytes()));
    let client = get(env!("CARGO_BIN_EXE_semlar-review"), PATCH, &handle)?;
    let compatibility = get(env!("CARGO_BIN_EXE_semlar"), PATCH, &handle)?;
    ensure!(
        client.status.success(),
        "{}",
        String::from_utf8_lossy(&client.stderr)
    );
    ensure!(
        compatibility.status.success(),
        "{}",
        String::from_utf8_lossy(&compatibility.stderr)
    );
    assert_eq!(client.stdout, compatibility.stdout);
    let result: serde_json::Value = serde_json::from_slice(&client.stdout)?;
    assert_eq!(result["text"], "@@ -1 +1 @@\n-old\n+new\n");
    let changed = get(
        env!("CARGO_BIN_EXE_semlar-review"),
        &PATCH.replace("+new", "+changed"),
        &handle,
    )?;
    assert!(!changed.status.success());
    assert!(changed.stdout.is_empty());
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn review_client_preserves_context_json_and_incomplete_exit_status() -> Result<()> {
    let fixture = common::Fixture::new()?;
    let root = fixture.root("review-client")?;
    std::fs::write(root.join("job.rs"), "pub fn publish() { let value = 2; }\n")?;
    fixture.index(common::BASE, &[&root])?;
    let patch = "--- a/job.rs\n+++ b/job.rs\n@@ -1 +1 @@\n-pub fn publish() { let value = 1; }\n+pub fn publish() { let value = 2; }\n";
    for budget in ["2000", "0"] {
        let args = [
            "--root",
            root.to_str().unwrap(),
            "--budget",
            budget,
            "--json",
        ];
        let mut legacy_args = vec!["review-context"];
        legacy_args.extend(args);
        let legacy = fixture.output(common::BASE, &legacy_args, patch)?;
        let mut child = Command::new(env!("CARGO_BIN_EXE_semlar-review"))
            .arg("context")
            .args(args)
            .env("DATABASE_URL", &fixture.url)
            .env("SEMLAR_MODEL", common::BASE)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child.stdin.take().unwrap().write_all(patch.as_bytes())?;
        let client = child.wait_with_output()?;
        assert_eq!(
            client.status.success(),
            budget == "2000",
            "{}",
            String::from_utf8_lossy(&client.stderr)
        );
        assert_eq!(client.status.success(), legacy.status.success());
        assert_eq!(client.stdout, legacy.stdout);
    }
    Ok(())
}
