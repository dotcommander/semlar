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

fn context(
    fixture: &common::Fixture,
    root: &std::path::Path,
    patch: &str,
    budget: usize,
) -> Result<serde_json::Value> {
    let budget_arg = budget.to_string();
    let args = [
        "--root",
        root.to_str().unwrap(),
        "--budget",
        &budget_arg,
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
    assert_eq!(client.stdout, legacy.stdout);
    let result: serde_json::Value = serde_json::from_slice(&client.stdout)
        .map_err(|e| anyhow::anyhow!("{e}: {}", String::from_utf8_lossy(&client.stderr)))?;
    for output in [legacy, client] {
        assert_eq!(output.status.success(), result["status"] == "complete");
    }
    assert!(result["used_tokens"].as_u64().unwrap() <= budget as u64);
    let rendered = result["context"].as_str().unwrap();
    let bodies: Vec<_> = patch.match_indices("@@ -").map(|(i, _)| i).collect();
    for source in common::array(&result, "patch_sources") {
        let i = source["hunk"].as_u64().unwrap() as usize - 1;
        let body = &patch[bodies[i]..bodies.get(i + 1).copied().unwrap_or(patch.len())];
        assert_eq!(source["text"], body);
        assert!(rendered.contains(body));
        assert_eq!(source["handle"], result["hunks"][i]["patch_handle"]);
        for program in [
            env!("CARGO_BIN_EXE_semlar-review"),
            env!("CARGO_BIN_EXE_semlar"),
        ] {
            let resolved = get(program, patch, common::handle(source))?;
            assert!(resolved.status.success());
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&resolved.stdout)?,
                *source
            );
        }
    }
    Ok(result)
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn both_entrypoints_prove_rendered_edits_and_abstain_on_ambiguity() -> Result<()> {
    let fixture = common::Fixture::new()?;
    let root = fixture.root("review-client")?;
    let new = "fn first() {} fn second() { let x = 7; }";
    std::fs::write(root.join("job.rs"), format!("{new}\n"))?;
    fixture.index(common::BASE, &[&root])?;
    let patch = format!(
        "--- a/job.rs\n+++ b/job.rs\n@@ -1 +1 @@\n-{}\n+{new}\n",
        new.replace("7;", "2;")
    );
    let result = context(&fixture, &root, &patch, 4000)?;
    assert_eq!(result["status"], "complete");
    assert_eq!(result["hunks"][0]["status"], "complete");
    assert_eq!(common::array(&result, "patch_sources").len(), 1);
    let sources = common::array(&result, "sources");
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0]["symbol"], "second");
    assert_eq!(result["hunks"][0]["index_handles"][0], sources[0]["handle"]);
    let rendered = result["context"].as_str().unwrap();
    assert!(rendered.starts_with("### [patch1-"));
    eprintln!("{rendered}");

    let tight = result["used_tokens"].as_u64().unwrap() as usize - 1;
    let clipped = context(&fixture, &root, &patch, tight)?;
    assert_eq!(clipped["status"], "partial");
    assert_eq!(common::array(&clipped, "patch_sources").len(), 1);
    assert!(common::array(&clipped, "sources").is_empty());
    let empty = context(&fixture, &root, &patch, 0)?;
    assert_eq!(empty["status"], "unmatched");
    assert!(
        empty["hunks"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("omitted the patch")
    );

    // A declaration can fit even when its supplied edit does not.
    let large = patch.replace("let x = 2;", &format!("let x = {}2;", "2 + ".repeat(1000)));
    let without_edit = context(&fixture, &root, &large, tight)?;
    assert_eq!(without_edit["status"], "partial");
    assert!(common::array(&without_edit, "patch_sources").is_empty());
    assert_eq!(without_edit["sources"][0]["symbol"], "second");

    let two = format!("{patch}@@ -2,0 +2 @@\n+fn third() {{}}\n");
    let all = context(&fixture, &root, &two, 4000)?;
    assert_eq!(all["status"], "partial");
    let patches = common::array(&all, "patch_sources");
    assert_eq!(patches.len(), 2);
    let output = all["context"].as_str().unwrap();
    assert!(output.find(common::handle(&patches[0])) < output.find(common::handle(&patches[1])));
    assert!(output.find(common::handle(&patches[1])) < output.find("### [sem1-"));

    for (patch, reason) in [
        (
            "--- /dev/null\n+++ b/new.rs\n@@ -0,0 +1 @@\n+fn unindexed() {}\n".to_owned(),
            "not indexed",
        ),
        (
            "--- a/job.rs\n+++ b/job.rs\n@@ -2 +1,0 @@\n-fn removed() {}\n".to_owned(),
            "deletion-only",
        ),
        (patch.replace("-fn first()", "-fn previous()"), "ambiguous"),
    ] {
        let partial = context(&fixture, &root, &patch, 4000)?;
        assert_eq!(partial["status"], "partial");
        assert_eq!(partial["hunks"][0]["status"], "partial");
        assert_eq!(common::array(&partial, "patch_sources").len(), 1);
        assert!(
            partial["hunks"][0]["reason"]
                .as_str()
                .unwrap()
                .contains(reason)
        );
    }
    // Rows indexed before byte offsets were recorded cannot settle shared-line edits.
    fixture.sql("UPDATE base_passages SET start_byte=NULL,end_byte=NULL")?;
    let legacy = context(&fixture, &root, &patch, 4000)?;
    assert_eq!(legacy["status"], "partial");
    assert!(
        legacy["hunks"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("ambiguous")
    );
    assert_eq!(common::array(&legacy, "patch_sources").len(), 1);
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn both_clients_verify_eof_and_indented_method_additions() -> Result<()> {
    let fixture = common::Fixture::new()?;
    let root = fixture.root("project")?;
    let method = "    fn answer() -> i32 { 42 }";
    std::fs::write(
        root.join("nested.rs"),
        format!("struct A;\nimpl A {{\n{method}\n}}\n"),
    )?;
    for (name, ending) in [("terminated", "\n"), ("unterminated", "")] {
        std::fs::write(
            root.join(format!("{name}.rs")),
            format!("fn check() {{}}{ending}"),
        )?;
    }
    fixture.index(common::BASE, &[&root])?;
    for (name, marker, expected) in [
        ("terminated", true, "partial"),
        ("unterminated", true, "complete"),
        ("terminated", false, "complete"),
        ("unterminated", false, "partial"),
    ] {
        let mut patch = format!(
            "--- a/{name}.rs\n+++ b/{name}.rs\n@@ -1 +1 @@\n-fn prior() {{}}\n\\ No newline at end of file\n+fn check() {{}}\n"
        );
        if marker {
            patch.push_str("\\ No newline at end of file\n");
        }
        let output = context(&fixture, &root, &patch, 4000)?;
        assert_eq!(output["status"], expected, "{patch}: {output}");
    }
    let patch = format!("--- a/nested.rs\n+++ b/nested.rs\n@@ -2,0 +3 @@\n+{method}\n");
    for legacy in [false, true] {
        if legacy {
            fixture.sql("UPDATE base_passages SET start_byte=NULL,end_byte=NULL")?;
        }
        let output = context(&fixture, &root, &patch, 4000)?;
        assert_eq!(output["status"], "complete", "{output}");
        assert_eq!(output["sources"][0]["symbol"], "answer");
    }
    Ok(())
}
