mod common;
use anyhow::{Context, Result, ensure};
use common::*;
use serde_json::Value;
use std::{fs, path::Path, process::Command};

const PATCH: &str = "diff --git a/worker.rs b/worker.rs\n--- a/worker.rs\n+++ b/worker.rs\n@@ -1,3 +1,3 @@\n pub fn publish_job() {\n-    let new_value = 1;\n+    let new_value = 2;\n }\n";

fn setup() -> Result<(Fixture, std::path::PathBuf)> {
    let fixture = Fixture::new()?;
    let root = fixture.root("project")?;
    fs::write(
        root.join("worker.rs"),
        "pub fn publish_job() {\n    let new_value = 2;\n}\nfn dispatch() { publish_job(); }\n",
    )?;
    fs::write(
        root.join("worker_test.rs"),
        "#[test]\nfn handles_empty_queue() { publish_job(); }\n",
    )?;
    fs::write(
        root.join("guide.md"),
        "# Operations\nCall publish_job to publish a job.\n",
    )?;
    fixture.index(BASE, &[&root])?;
    Ok((fixture, root))
}

fn review(fixture: &Fixture, patch: &str, root: Option<&Path>, budget: usize) -> Result<Value> {
    let budget = budget.to_string();
    let mut args = vec!["review-context", "--json", "--budget", &budget];
    if let Some(root) = root {
        args.extend(["--root", root.to_str().unwrap()]);
    }
    let output = fixture.output(BASE, &args, patch)?;
    let result: Value = serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "review-context failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })?;
    let status = result["status"]
        .as_str()
        .context("missing review coverage status")?;
    ensure!(
        matches!(status, "complete" | "partial" | "unmatched"),
        "invalid coverage {status}"
    );
    ensure!(
        output.status.success() == (status == "complete"),
        "exit status disagrees with coverage: {result}"
    );
    Ok(result)
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn switching_files_validates_each_hunk_against_its_own_content() -> Result<()> {
    let (fixture, root) = setup()?;
    let patch = concat!(
        "--- a/worker.rs\n+++ b/worker.rs\n@@ -2 +2 @@\n-old\n+    let new_value = 2;\n",
        "--- a/worker_test.rs\n+++ b/worker_test.rs\n@@ -2 +2 @@\n-old\n+    let new_value = 2;\n",
        "--- a/worker.rs\n+++ b/worker.rs\n@@ -4 +4 @@\n-old\n+fn dispatch() { publish_job(); }\n",
    );
    let result = review(&fixture, patch, Some(&root), 4000)?;
    assert_eq!(result["status"], "partial");
    let coverage = array(&result, "hunks");
    assert_eq!(coverage.len(), 3);
    assert_eq!(coverage[0]["status"], "complete");
    assert_eq!(coverage[1]["status"], "partial");
    assert_eq!(coverage[2]["status"], "complete");
    let unmatched = array(&result, "unmatched_hunks");
    assert_eq!(unmatched.len(), 1);
    assert_eq!(unmatched[0]["path"], "worker_test.rs");
    assert!(
        unmatched[0]["reason"]
            .as_str()
            .unwrap()
            .contains("index/diff mismatch")
    );
    for symbol in ["publish_job", "dispatch"] {
        assert!(array(&result, "sources").iter().any(|source| {
            source["symbol"] == symbol
                && array(source, "reasons").iter().any(|reason| {
                    reason
                        .as_str()
                        .unwrap()
                        .starts_with("changed new-side line")
                })
        }));
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn changed_declarations_direct_tests_and_mentions_have_same_root_citations() -> Result<()> {
    let (fixture, root) = setup()?;
    let result = review(&fixture, PATCH, Some(&root), 4000)?;
    assert_eq!(result["status"], "complete");
    assert_eq!(result["hunks"][0]["status"], "complete");
    assert!(!array(&result["hunks"][0], "index_handles").is_empty());
    assert!(array(&result, "unmatched_hunks").is_empty());
    for (symbol, reason) in [
        ("publish_job", "changed new-side line 2"),
        ("handles_empty_queue", "direct call-name evidence"),
        ("dispatch", "symbol mention"),
    ] {
        assert!(
            array(&result, "sources")
                .iter()
                .filter(|s| s["symbol"] == symbol)
                .flat_map(|s| array(s, "reasons"))
                .any(|r| r.as_str().unwrap().contains(reason)),
            "missing {symbol} {reason}: {result}"
        );
    }
    let mut handles = std::collections::BTreeSet::new();
    for source in array(&result, "sources") {
        assert_eq!(source["root"], root.to_str().unwrap());
        assert!(handles.insert(handle(source)));
        assert_citation(&fixture, BASE, source)?;
        assert!(result["context"].as_str().unwrap().contains(handle(source)));
    }
    assert_eq!(result, review(&fixture, PATCH, None, 4000)?);
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn budget_covers_headers_reasons_and_snippets_and_only_rendered_sources_are_listed() -> Result<()> {
    let (fixture, root) = setup()?;
    for budget in [0, 1, 50, 200, 4000] {
        let result = review(&fixture, PATCH, Some(&root), budget)?;
        assert!(result["used_tokens"].as_u64().unwrap() <= budget as u64);
        let context = result["context"].as_str().unwrap();
        assert_eq!(
            context.matches("### [sem1-").count(),
            array(&result, "sources").len()
        );
        for source in array(&result, "sources") {
            assert!(context.contains(handle(source)));
        }
        if budget <= 1 {
            assert_ne!(result["status"], "complete");
            assert!(context.is_empty());
            assert!(array(&result, "sources").is_empty());
            assert!(array(&result, "patch_sources").is_empty());
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn mismatching_diffs_abstain_and_committed_content_survives_offline_sources() -> Result<()> {
    let (fixture, root) = setup()?;
    for wrong in [
        PATCH.replace("+    let new_value = 2;", "+    let new_value = 99;"),
        PATCH.replace(" pub fn publish_job() {", " pub fn wrong_name() {"),
    ] {
        let result = review(&fixture, &wrong, Some(&root), 4000)?;
        assert!(array(&result, "sources").is_empty());
        assert!(
            result["unmatched_hunks"][0]["reason"]
                .as_str()
                .unwrap()
                .contains("index/diff mismatch")
        );
    }
    fs::write(root.join("worker.rs"), "// changed after index\n")?;
    assert!(!array(&review(&fixture, PATCH, Some(&root), 4000)?, "sources").is_empty());
    let offline = root.with_file_name("offline");
    fs::rename(&root, &offline)?;
    assert!(!array(&review(&fixture, PATCH, Some(&root), 4000)?, "sources").is_empty());
    assert!(review(&fixture, PATCH, Some(&offline), 4000).is_err());
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn duplicate_roots_require_disambiguation_and_deleted_or_note_changes_are_unmatched() -> Result<()>
{
    let (fixture, root) = setup()?;
    let other = fixture.root("other")?;
    fs::write(other.join("worker.rs"), fs::read(root.join("worker.rs"))?)?;
    fs::write(
        other.join("foreign_test.rs"),
        "#[test]\nfn foreign_test() { publish_job(); }\n",
    )?;
    fixture.index(BASE, &[&other])?;
    let result = review(&fixture, PATCH, None, 4000)?;
    assert!(array(&result, "sources").is_empty());
    assert!(
        result["unmatched_hunks"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("ambiguous")
    );
    let result = review(&fixture, PATCH, Some(&root), 4000)?;
    assert!(
        array(&result, "sources")
            .iter()
            .all(|s| s["root"] == root.to_str().unwrap())
    );
    let deleted = "--- a/worker.rs\n+++ /dev/null\n@@ -1,3 +0,0 @@\n-pub fn publish_job() {\n-    let new_value = 2;\n-}\n--- a/worker.rs\n+++ b/worker.rs\n@@ -2 +1,0 @@\n-    let new_value = 2;\n";
    let result = review(&fixture, deleted, Some(&root), 4000)?;
    assert!(array(&result, "sources").is_empty());
    assert_eq!(array(&result, "unmatched_hunks").len(), 2);
    assert!(
        result["unmatched_hunks"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("deleted file")
    );
    assert!(
        result["unmatched_hunks"][1]["reason"]
            .as_str()
            .unwrap()
            .contains("zero-count")
    );
    let result = review(
        &fixture,
        "--- a/guide.md\n+++ b/guide.md\n@@ -1 +1 @@\n-# Old\n+# Operations\n",
        Some(&root),
        4000,
    )?;
    assert!(array(&result, "sources").is_empty());
    assert!(
        result["unmatched_hunks"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("no indexed enclosing declaration")
    );
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn renamed_and_quoted_paths_are_supported_traversal_and_malformed_hunks_are_rejected() -> Result<()>
{
    let (fixture, root) = setup()?;
    fs::write(root.join("new name.rs"), "fn renamed() {}\n")?;
    fixture.index(BASE, &[&root])?;
    for header in ["b/new name.rs", "\"b/new name.rs\""] {
        let patch = format!(
            "diff --git a/old name.rs b/new name.rs\nsimilarity index 90%\nrename from old name.rs\nrename to new name.rs\n--- a/old name.rs\n+++ {header}\n@@ -1 +1 @@\n-fn old() {{}}\n+fn renamed() {{}}\n"
        );
        let result = review(&fixture, &patch, Some(&root), 4000)?;
        assert!(array(&result, "unmatched_hunks").is_empty());
        assert_eq!(result["sources"][0]["symbol"], "renamed");
    }
    let result = review(
        &fixture,
        &PATCH.replace("+++ b/worker.rs", "+++ b/../project/worker.rs"),
        Some(&root),
        4000,
    )?;
    assert!(array(&result, "sources").is_empty());
    assert!(
        review(
            &fixture,
            "--- a/x\n+++ b/x\n@@ -1 +1 @@\n+value\n",
            Some(&root),
            100
        )
        .is_err()
    );
    let result = review(&fixture, "", None, 0)?;
    assert_eq!(result["context"], "");
    assert!(array(&result, "sources").is_empty());
    assert!(array(&result, "unmatched_hunks").is_empty());
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn repository_relative_subdirectory_and_mnemonic_git_paths_resolve() -> Result<()> {
    let fixture = Fixture::new()?;
    let repo = fixture.root("repo")?;
    fs::create_dir(repo.join(".git"))?;
    let root = repo.join("src");
    fs::create_dir(&root)?;
    fs::write(root.join("work.rs"), "fn work() {}\n")?;
    fixture.index(BASE, &[&root])?;
    let patch =
        "--- a/src/work.rs\n+++ b/src/work.rs\n@@ -1 +1 @@\n-fn previous() {}\n+fn work() {}\n";
    let result = review(&fixture, patch, None, 2000)?;
    assert!(array(&result, "unmatched_hunks").is_empty());
    assert_eq!(result["sources"][0]["symbol"], "work");
    let (fixture, root) = setup()?;
    fs::create_dir(root.join("w"))?;
    fs::copy(root.join("worker.rs"), root.join("w/worker.rs"))?;
    fixture.index(BASE, &[&root])?;
    for (old, new, expected) in [
        ("i/", "w/", "worker.rs"),
        ("c/", "i/", "worker.rs"),
        ("w/", "w/", "w/worker.rs"),
    ] {
        let patch = PATCH
            .replace("a/worker.rs", &format!("{old}worker.rs"))
            .replace("b/worker.rs", &format!("{new}worker.rs"));
        let result = review(&fixture, &patch, Some(&root), 4000)?;
        assert!(array(&result, "unmatched_hunks").is_empty());
        assert_eq!(
            result["sources"][0]["path"],
            root.join(expected).to_str().unwrap()
        );
    }
    Ok(())
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Semlar fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Semlar fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()?;
    ensure!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn git_fixture() -> Result<(Fixture, std::path::PathBuf)> {
    let fixture = Fixture::new()?;
    let root = fixture.root("repo")?;
    git(&root, &["init", "--quiet"])?;
    fs::write(
        root.join("worker.rs"),
        "fn publish_job() {\n    let value = 1;\n}\n",
    )?;
    git(&root, &["add", "worker.rs"])?;
    git(
        &root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "initial",
        ],
    )?;
    fixture.index(BASE, &[&root])?;
    Ok((fixture, root))
}

fn assert_patch_citation(fixture: &Fixture, result: &Value, patch: &str) -> Result<String> {
    let sources = array(result, "patch_sources");
    assert_eq!(sources.len(), 1, "{result}");
    let source = &sources[0];
    let handle = handle(source).to_owned();
    assert!(!handle.starts_with("sem1-"));
    assert_eq!(result["hunks"][0]["patch_handle"], handle);
    assert!(result["context"].as_str().unwrap().contains(&handle));
    let output = fixture.output(BASE, &["get", &handle, "--patch", "-", "--json"], patch)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let got: Value = serde_json::from_slice(&output.stdout)?;
    let hunk = &patch[patch.find("@@ ").context("missing unified hunk")?..];
    assert_eq!(got["text"], hunk);
    assert_eq!(got["path"], source["path"]);
    assert_eq!(got["handle"], handle);
    Ok(handle)
}

#[test]
#[ignore = "requires PostgreSQL, git and pinned base model assets"]
fn staged_diff_with_unstaged_content_returns_verifiable_patch_evidence() -> Result<()> {
    let (fixture, root) = git_fixture()?;
    let file = root.join("worker.rs");
    fs::write(&file, "fn publish_job() {\n    let value = 2;\n}\n")?;
    git(&root, &["add", "worker.rs"])?;
    let patch = git(&root, &["diff", "--cached", "--no-ext-diff", "--no-color"])?;
    fs::write(&file, "fn publish_job() {\n    let value = 3;\n}\n")?;
    fixture.index(BASE, &[&root])?;
    let result = review(&fixture, &patch, Some(&root), 4000)?;
    assert_eq!(result["status"], "partial");
    assert_eq!(result["hunks"][0]["status"], "partial");
    assert!(array(&result["hunks"][0], "index_handles").is_empty());
    assert!(array(&result, "sources").is_empty());
    assert!(
        result["hunks"][0]["reason"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    let handle = assert_patch_citation(&fixture, &result, &patch)?;
    let wrong = patch.replace("+    let value = 2;", "+    let value = 8;");
    let output = fixture.output(BASE, &["get", &handle, "--patch", "-", "--json"], &wrong)?;
    assert!(!output.status.success());
    assert!(
        !fixture
            .output(BASE, &["get", &handle, "--json"], "")?
            .status
            .success()
    );
    let text = fixture.output(
        BASE,
        &["review-context", "--root", root.to_str().unwrap()],
        &patch,
    )?;
    assert!(!text.status.success());
    let report = format!(
        "{}{}",
        String::from_utf8_lossy(&text.stdout),
        String::from_utf8_lossy(&text.stderr)
    );
    assert!(report.contains("partial"), "{report}");
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL, git and pinned base model assets"]
fn unpublished_working_diff_is_cited_and_unrelated_later_edits_preserve_index_evidence()
-> Result<()> {
    let (fixture, root) = git_fixture()?;
    let file = root.join("worker.rs");
    fs::write(&file, "fn publish_job() {\n    let value = 2;\n}\n")?;
    let patch = git(&root, &["diff", "--no-ext-diff", "--no-color"])?;
    let unpublished = review(&fixture, &patch, Some(&root), 4000)?;
    assert_eq!(unpublished["status"], "partial");
    assert_patch_citation(&fixture, &unpublished, &patch)?;
    let clipped = review(&fixture, &patch, Some(&root), 0)?;
    assert_ne!(clipped["status"], "complete");
    assert!(array(&clipped, "patch_sources").is_empty());
    assert_eq!(clipped["context"], "");

    fixture.index(BASE, &[&root])?;
    fs::write(
        &file,
        "fn publish_job() {\n    let value = 2;\n}\nfn unrelated() {}\n",
    )?;
    let verified = review(&fixture, &patch, Some(&root), 4000)?;
    assert_eq!(verified["status"], "complete");
    assert_eq!(verified["hunks"][0]["status"], "complete");
    assert!(!array(&verified["hunks"][0], "index_handles").is_empty());
    for source in array(&verified, "sources") {
        assert_citation(&fixture, BASE, source)?;
    }
    Ok(())
}
