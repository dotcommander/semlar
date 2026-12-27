mod common;
use anyhow::{Context, Result, ensure};
use common::*;
use laravel::db::sqlx::{self, Connection, PgConnection};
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
    let mut args = vec!["review", "--require-index", "--json", "--budget", &budget];
    if let Some(root) = root {
        args.extend(["--root", root.to_str().unwrap()]);
    }
    let output = fixture.output(BASE, &args, patch)?;
    let mut result: Value = serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "review --require-index failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })?;
    let index_evidence = result["index_evidence"].clone();
    let status = index_evidence["status"]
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
    // Project index coverage fields for concise assertions across legacy cases.
    let unmatched: Vec<Value> = array(&index_evidence, "hunks")
        .iter()
        .filter(|h| h["reason"].is_string())
        .cloned()
        .collect();
    let obj = result.as_object_mut().unwrap();
    obj.insert("status".into(), index_evidence["status"].clone());
    obj.insert("hunks".into(), index_evidence["hunks"].clone());
    obj.insert(
        "omitted_sources".into(),
        index_evidence["omitted_sources"].clone(),
    );
    obj.insert("unmatched_hunks".into(), Value::Array(unmatched));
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
    let ordered: Vec<_> = array(&result, "sources")
        .iter()
        .map(|s| s["symbol"].as_str().unwrap())
        .collect();
    let position = |symbol: &str| ordered.iter().position(|s| *s == symbol).unwrap();
    assert!(position("publish_job") < position("dispatch"));
    assert!(position("dispatch") < position("handles_empty_queue"));
    assert!(position("handles_empty_queue") < position("Operations"));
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
    let output = fixture.output(
        BASE,
        &[
            "review",
            "--require-index",
            "--root",
            offline.to_str().unwrap(),
            "--json",
        ],
        PATCH,
    )?;
    assert!(!output.status.success());
    let result: Value = serde_json::from_slice(&output.stdout)?;
    let error = result["index_evidence"]["reason"].as_str().unwrap_or("");
    assert!(
        error.contains(&format!(
            "review root is not registered in this index: {}",
            offline.display()
        )),
        "{result}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires PostgreSQL and pinned model assets"]
async fn scoped_file_lookup_reads_one_row_among_100001() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("selected")?;
    let foreign = fixture.root("foreign")?;
    let source = "pub fn publish_job() {\n    let new_value = 2;\n}\n";
    // Include a real declaration with the same relative path in the other root.
    for dir in [&root, &foreign] {
        fs::write(dir.join("worker.rs"), source)?;
    }
    fixture.index(BASE, &[&root, &foreign])?;
    let mut db = PgConnection::connect(&fixture.url).await?;
    let inserted = sqlx::query(
        "INSERT INTO files(model,root,path,hash)
         SELECT $1,$2,$2 || '/' || n::text,'fixture' FROM generate_series(1,99999) n",
    )
    .bind(BASE)
    .bind(foreign.to_str().unwrap())
    .execute(&mut db)
    .await?;
    assert_eq!(inserted.rows_affected(), 99999);
    sqlx::query("ANALYZE files").execute(&mut db).await?;
    let query = format!(
        "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {}",
        include_str!("../src/review_client/scoped_files.sql")
    );
    let plan: Value = sqlx::query_scalar(sqlx::AssertSqlSafe(query))
        .bind(BASE)
        .bind(root.to_str().unwrap())
        .fetch_one(&mut db)
        .await?;
    let top = &plan[0]["Plan"];
    assert_eq!(top["Actual Rows"].as_f64(), Some(1.0), "{top}");
    let scan = if top["Node Type"] == "Sort" {
        &top["Plans"][0]
    } else {
        top
    };
    assert_eq!(scan["Node Type"], "Index Scan", "{top}");
    assert_eq!(scan["Relation Name"], "files");
    let condition = scan["Index Cond"]
        .as_str()
        .context("missing index condition")?;
    assert!(
        condition.contains("model =") && condition.contains("root ="),
        "{top}"
    );
    assert_eq!(scan["Actual Loops"], 1);
    assert_eq!(scan["Actual Rows"].as_f64(), Some(1.0));
    for key in ["Rows Removed by Filter", "Rows Removed by Index Recheck"] {
        if let Some(count) = scan.get(key) {
            assert_eq!(count.as_f64(), Some(0.0), "{top}");
        }
    }
    eprintln!("100,001 files, scoped query plan: {top}");

    let result = review(&fixture, PATCH, Some(&root), 4000)?;
    assert_eq!(result["status"], "complete");
    assert!(!array(&result, "sources").is_empty());
    for source in array(&result, "sources") {
        assert_eq!(source["root"], root.to_str().unwrap());
        assert_citation(&fixture, BASE, source)?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires PostgreSQL and pinned model assets"]
async fn duplicate_roots_require_disambiguation_and_deleted_or_note_changes_are_unmatched()
-> Result<()> {
    let (fixture, root) = setup()?;
    let other = fixture.root("other")?;
    fs::write(other.join("worker.rs"), fs::read(root.join("worker.rs"))?)?;
    fs::write(
        other.join("foreign_test.rs"),
        "#[test]\nfn foreign_test() { publish_job(); }\n",
    )?;
    fixture.index(BASE, &[&other])?;
    let mut connection = PgConnection::connect(&fixture.url).await?;
    let rows: Vec<(String, String, String)> =
        sqlx::query_as(include_str!("../src/review_client/scoped_files.sql"))
            .bind(BASE)
            .bind(root.to_str().unwrap())
            .fetch_all(&mut connection)
            .await?;
    let mut paths: Vec<_> = rows
        .iter()
        .map(|(owner, path, _)| {
            assert_eq!(Path::new(owner), root);
            Path::new(path)
        })
        .collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        ["guide.md", "worker.rs", "worker_test.rs"].map(|path| root.join(path))
    );
    let result = review(&fixture, PATCH, None, 4000)?;
    assert!(array(&result, "sources").is_empty());
    assert!(
        result["unmatched_hunks"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("ambiguous")
    );
    let result = review(&fixture, PATCH, Some(&root), 4000)?;
    assert_eq!(result["status"], "complete");
    let indexed = array(&result["hunks"][0], "index_handles");
    let declaration = array(&result, "sources")
        .iter()
        .find(|s| s["symbol"] == "publish_job" && indexed.contains(&s["handle"]))
        .context("missing indexed citation for publish_job in selected root")?;
    assert_citation(&fixture, BASE, declaration)?;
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
    assert_eq!(review(&fixture, patch, Some(&root), 2000)?, result);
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
        &["review", "--require-index", "--root", root.to_str().unwrap()],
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

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn related_candidates_across_batches_keep_order_reasons_and_omission_counts() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("fanout")?;
    fs::write(root.join("targets.rs"), "fn work() {}\nfn more() {}\n")?;
    let mut callers = String::new();
    for i in 0..133 {
        callers.push_str(&format!("fn caller_{i}() {{ work(); more(); }}\n"));
    }
    callers.push_str("fn unrelated() { /* network worké _work $work workwork */ }\n");
    fs::write(root.join("callers.rs"), callers)?;
    fixture.index(BASE, &[&root])?;
    let patch =
        "--- a/targets.rs\n+++ b/targets.rs\n@@ -0,0 +1,2 @@\n+fn work() {}\n+fn more() {}\n";
    let full = review(&fixture, patch, Some(&root), 50000)?;
    let sources = array(&full, "sources");
    assert_eq!(sources.len(), 135);
    assert_eq!(full["omitted_sources"], 0);
    for (i, caller) in sources[2..].iter().enumerate() {
        assert_eq!(caller["symbol"], format!("caller_{i}"));
        assert_eq!(array(caller, "reasons").len(), 4);
    }
    for budget in [0, 250] {
        let clipped = review(&fixture, patch, Some(&root), budget)?;
        let returned = array(&clipped, "sources").len() + array(&clipped, "patch_sources").len();
        assert_eq!(clipped["omitted_sources"], 136 - returned);
        assert!(clipped["used_tokens"].as_u64().unwrap() <= budget as u64);
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn indented_replacement_runs_keep_indexed_evidence_with_current_and_legacy_offsets() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("indentation")?;
    let cases = [
        ("one_two.rs", "fn work() {}", "    fn work() {\n    }"),
        ("two_one.rs", "fn work() {\n}", "    fn work() {}"),
        ("two_two.rs", "fn work() {\n}", "    fn work() {\n    }"),
        ("one_one.rs", "fn f() {}", "    fn f() {}"),
    ];
    for (name, _, new) in cases {
        fs::write(
            root.join(name),
            format!("struct Item;\nimpl Item {{\n{new}\n}}\n"),
        )?;
    }
    fixture.index(BASE, &[&root])?;
    for legacy in [false, true] {
        if legacy {
            fixture.sql("UPDATE base_passages SET start_byte=NULL,end_byte=NULL")?;
        }
        for (name, old, new) in cases {
            let old_lines: Vec<_> = old.lines().collect();
            let new_lines: Vec<_> = new.lines().collect();
            let removed = old_lines
                .iter()
                .map(|line| format!("-{line}\n"))
                .collect::<String>();
            let added = new_lines
                .iter()
                .map(|line| format!("+{line}\n"))
                .collect::<String>();
            let patch = format!(
                "--- a/{name}\n+++ b/{name}\n@@ -3,{} +3,{} @@\n{removed}{added}",
                old_lines.len(),
                new_lines.len()
            );
            let result = review(&fixture, &patch, Some(&root), 12000)?;
            assert_eq!(result["status"], "complete", "legacy={legacy}: {result}");
            assert!(!array(&result["hunks"][0], "index_handles").is_empty());
            let output = fixture.output(
                BASE,
                &[
                    "review",
                    "--json",
                    "--root",
                    root.to_str().unwrap(),
                    "--budget-bytes",
                    "64000",
                ],
                &patch,
            )?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let result: Value = serde_json::from_slice(&output.stdout)?;
            assert_eq!(
                result["index_evidence"]["status"], "complete",
                "legacy={legacy}: {result}"
            );
            assert!(!array(&result["index_evidence"]["hunks"][0], "index_handles").is_empty());
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn replacement_indentation_does_not_absorb_removed_preceding_code() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("preceding")?;
    fs::write(root.join("work.rs"), "    fn work() {}\n")?;
    fs::write(root.join("shared.rs"), "    fn first() {} fn second() {}\n")?;
    fixture.index(BASE, &[&root])?;
    for legacy in [false, true] {
        if legacy {
            fixture.sql("UPDATE base_passages SET start_byte=NULL,end_byte=NULL")?;
        }
        let shared = "--- a/shared.rs\n+++ b/shared.rs\n@@ -1,2 +1 @@\n-fn first() {}\n-fn second() {}\n+    fn first() {} fn second() {}\n";
        let result = review(&fixture, shared, Some(&root), 4000)?;
        assert_eq!(result["status"], "partial", "{result}");
        assert!(array(&result["hunks"][0], "index_handles").is_empty());
        for old in [
            "    fn other() {} fn work() {}",
            "    preceding(); fn work() {}",
            "    preceding();\nfn work() {}",
        ] {
            let removed = old
                .lines()
                .map(|line| format!("-{line}\n"))
                .collect::<String>();
            let patch = format!(
                "--- a/work.rs\n+++ b/work.rs\n@@ -1,{} +1 @@\n{removed}+    fn work() {{}}\n",
                old.lines().count()
            );
            let result = review(&fixture, &patch, Some(&root), 4000)?;
            assert_eq!(result["status"], "partial", "legacy={legacy}: {result}");
            assert!(array(&result["hunks"][0], "index_handles").is_empty());
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn review_commands_reconstruct_hash_verified_evidence_without_worktree_file() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("reconstruction")?;
    let path = root.join("work.rs");
    fs::write(&path, "fn work() {}\n")?;
    fixture.index(BASE, &[&root])?;
    fs::remove_file(&path)?;
    let patch = "--- a/work.rs\n+++ b/work.rs\n@@ -1 +1 @@\n-fn work() { old(); }\n+fn work() {}\n";
    assert_eq!(
        review(&fixture, patch, Some(&root), 4000)?["status"],
        "complete"
    );
    let result: Value = serde_json::from_str(&fixture.success(
        BASE,
        &["review", "--json", "--root", root.to_str().unwrap()],
        patch,
    )?)?;
    assert_eq!(result["index_evidence"]["status"], "complete");
    assert!(!array(&result, "sources").is_empty());
    Ok(())
}
