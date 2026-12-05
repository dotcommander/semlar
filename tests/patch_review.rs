mod common;
use anyhow::{Result, ensure};
use serde_json::Value;
use std::{
    io::Write,
    process::{Command, Stdio},
};

const PATCH: &str = "diff --git a/new.rs b/new.rs\nnew file mode 100644\n--- /dev/null\n+++ b/new.rs\n@@ -0,0 +1 @@\n+fn café() {}\ndiff --git a/gone.rs b/gone.rs\ndeleted file mode 100644\n--- a/gone.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-fn gone() {}\n";

fn offline(args: &[&str], patch: &str) -> Result<std::process::Output> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_semlar"))
        .arg("review")
        .args(args)
        .env("DATABASE_URL", "postgres://localhost:1/unavailable")
        .env("SEMLAR_MODEL_DIR", "/missing-semlar-patch-review-assets")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child.stdin.take().unwrap().write_all(patch.as_bytes())?;
    Ok(child.wait_with_output()?)
}

#[test]
fn offline_review_cites_additions_deletions_and_accounts_for_full_rendering() -> Result<()> {
    let output = offline(&["--json"], PATCH)?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["change_coverage"], "complete");
    assert_eq!(result["index_evidence"]["status"], "unavailable");
    assert_eq!(
        result["used_bytes"],
        result["context"].as_str().unwrap().len()
    );
    assert!(result["used_tokens"].is_null());
    let sources = result["patch_sources"].as_array().unwrap();
    assert_eq!(sources.len(), 2);
    for source in sources {
        let evidence =
            app::review_context::resolve_patch(PATCH, source["handle"].as_str().unwrap())?;
        assert_eq!(evidence.text, source["text"]);
        assert!(result["context"].as_str().unwrap().contains(&evidence.text));
    }
    let first = sources[0]["text"].as_str().unwrap();
    let header_end = result["context"].as_str().unwrap().find(first).unwrap();
    let first_budget = header_end + first.len() + 2;
    let clipped = offline(
        &["--json", "--budget-bytes", &first_budget.to_string()],
        PATCH,
    )?;
    assert!(!clipped.status.success());
    let clipped: Value = serde_json::from_slice(&clipped.stdout)?;
    assert_eq!(clipped["change_coverage"], "partial");
    assert_eq!(clipped["patch_sources"].as_array().unwrap().len(), 1);
    assert_eq!(clipped["hunks"][1]["shown"], false);
    let zero = offline(&["--json", "--budget-bytes", "0"], PATCH)?;
    assert!(!zero.status.success());
    let zero: Value = serde_json::from_slice(&zero.stdout)?;
    assert_eq!(zero["change_coverage"], "unmatched");
    assert_eq!(zero["context"], "");
    let empty = offline(&["--json"], "")?;
    assert!(empty.status.success());
    let empty: Value = serde_json::from_slice(&empty.stdout)?;
    assert_eq!(empty["change_coverage"], "complete");
    assert_eq!(empty["hunks"].as_array().unwrap().len(), 0);
    let tokens = offline(&["--budget", "100"], PATCH)?;
    assert!(!tokens.status.success());
    assert!(
        String::from_utf8_lossy(&tokens.stderr).contains("--budget requires the local tokenizer")
    );
    for patch in [
        "not a diff",
        "@@@ -1 -1 +1 @@@\n",
        "--- a/x\n+++ b/x\n@@ -1 +1 @@\n+new\n",
    ] {
        assert!(!offline(&["--json"], patch)?.status.success());
    }
    for suffix in [
        "diff --git a/blob b/blob\nBinary files a/blob and b/blob differ\n",
        "diff --git a/old b/new\nsimilarity index 100%\nrename from old\nrename to new\n",
        "@@ malformed extra header\n",
        "--- a/other.rs\n@@ -1 +1 @@\n-old\n+new\n",
    ] {
        assert!(
            !offline(&["--json"], &format!("{PATCH}{suffix}"))?
                .status
                .success()
        );
    }
    assert!(
        !offline(&["--budget", "100", "--budget-bytes", "100"], PATCH)?
            .status
            .success()
    );
    Ok(())
}

fn review_json(output: std::process::Output, complete: bool) -> Result<Value> {
    ensure!(
        output.status.success() == complete,
        "review exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn question_prioritizes_deleted_guard_and_preserves_exact_citation() -> Result<()> {
    let mut patch = String::new();
    for i in 1..12 {
        patch.push_str(&format!(
            "--- a/{i}.rs\n+++ b/{i}.rs\n@@ -1 +1 @@\n-old\n+new\n"
        ));
    }
    let deleted = "@@ -1 +0,0 @@\r\n-duplicateInvoiceGuard();\r\n";
    patch.push_str(&format!("--- a/billing.rs\n+++ /dev/null\n{deleted}"));

    let args = ["--json", "--budget-bytes", "200"];
    let plain = review_json(offline(&args, &patch)?, false)?;
    let mut ranked_args = args.to_vec();
    ranked_args.extend([
        "--question",
        "Which change removed the duplicate invoice guard?",
    ]);
    let ranked = review_json(offline(&ranked_args, &patch)?, false)?;
    for (result, ordinal) in [(&plain, 1), (&ranked, 12)] {
        assert_eq!(result["change_coverage"], "partial");
        assert_eq!(result["patch_sources"].as_array().unwrap().len(), 1);
        let source = &result["patch_sources"][0];
        assert_eq!(source["hunk"], ordinal);
        assert_eq!(
            result["hunks"][ordinal - 1]["patch_handle"],
            source["handle"]
        );
    }

    let temp = tempfile::tempdir()?;
    let file = temp.path().join("release.patch");
    std::fs::write(&file, &patch)?;
    let handle = ranked["patch_sources"][0]["handle"].as_str().unwrap();
    let reopen = || {
        Command::new(env!("CARGO_BIN_EXE_semlar"))
            .args(["get", handle, "--patch"])
            .arg(&file)
            .output()
    };
    let exact = reopen()?;
    assert!(exact.status.success());
    assert_eq!(exact.stdout, deleted.as_bytes());
    std::fs::write(&file, patch.replacen("+new", "+New", 1))?;
    let changed = reopen()?;
    assert!(!changed.status.success());
    assert!(String::from_utf8_lossy(&changed.stderr).contains("does not match"));
    Ok(())
}

#[test]
fn question_skips_oversized_hits_and_keeps_tied_scores_in_patch_order() -> Result<()> {
    let patch = format!(
        "--- a/large\n+++ b/large\n@@ -1 +1 @@\n-guard invoice\n+{}\n\
         --- a/old\n+++ b/old\n@@ -1 +1 @@\n-other\n+other\n\
         --- a/Invoice.rs\n+++ b/Invoice.rs\n@@ -1 +1 @@\n-a\n+b\n\
         --- a/noop\n+++ b/noop\n@@ -1 +1 @@\n-guard_guard\n+b\n",
        "x".repeat(600)
    );
    let result = review_json(
        offline(
            &[
                "--json",
                "--question",
                "guard guard invoice",
                "--budget-bytes",
                "300",
            ],
            &patch,
        )?,
        false,
    )?;
    let order: Vec<_> = result["patch_sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|source| source["hunk"].as_u64().unwrap())
        .collect();
    assert_eq!(order, [3, 4]);
    for question in ["", "?!_"] {
        let rejected = offline(&["--question", question], &patch)?;
        assert!(!rejected.status.success());
        assert!(String::from_utf8_lossy(&rejected.stderr).contains("searchable term"));
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn enrichment_appends_to_the_same_question_ranked_patch() -> Result<()> {
    let fixture = common::Fixture::new()?;
    let root = fixture.root("billing")?;
    std::fs::write(root.join("job.rs"), "fn invoice_guard() {}\n")?;
    fixture.index(common::BASE, &[&root])?;
    let patch = "--- a/other\n+++ b/other\n@@ -1 +1 @@\n-x\n+y\n\
                 --- a/job.rs\n+++ b/job.rs\n@@ -1 +1 @@\n-fn job() {}\n+fn invoice_guard() {}\n";
    for (budget, complete) in [("200", false), ("2000", true)] {
        let args = [
            "--json",
            "--question",
            "invoice guard",
            "--budget-bytes",
            budget,
        ];
        let plain = review_json(offline(&args, patch)?, complete)?;
        let mut indexed_args = vec!["review", "--root", root.to_str().unwrap()];
        indexed_args.extend(args);
        let indexed = review_json(
            fixture.output(common::BASE, &indexed_args, patch)?,
            complete,
        )?;
        assert_eq!(plain["patch_sources"][0]["hunk"], 2);
        assert_eq!(indexed["patch_sources"], plain["patch_sources"]);
        assert_eq!(indexed["hunks"], plain["hunks"]);
        assert_eq!(indexed["change_coverage"], plain["change_coverage"]);
        let context = indexed["context"].as_str().unwrap();
        assert!(context.starts_with(plain["context"].as_str().unwrap()));
        assert!(context.len() <= budget.parse::<usize>()?);
        for (coverage, change) in indexed["index_evidence"]["hunks"]
            .as_array()
            .unwrap()
            .iter()
            .zip(indexed["hunks"].as_array().unwrap())
        {
            assert_eq!(coverage["patch_handle"], change["patch_handle"]);
        }
        if complete {
            assert!(!indexed["sources"].as_array().unwrap().is_empty());
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn indexed_review_keeps_patch_coverage_independent_of_stale_or_unindexed_edits() -> Result<()> {
    let fixture = common::Fixture::new()?;
    let root = fixture.root("patch-review")?;
    std::fs::write(root.join("job.rs"), "fn job() { let x = 2; }\n")?;
    fixture.index(common::BASE, &[&root])?;
    let patch = "--- a/job.rs\n+++ b/job.rs\n@@ -1 +1 @@\n-fn job() { let x = 1; }\n+fn job() { let x = 2; }\n";
    let run = |patch: &str| -> Result<Value> {
        let mut child = fixture
            .command(
                common::BASE,
                &["review", "--root", root.to_str().unwrap(), "--json"],
            )
            .env("SEMLAR_MODEL_DIR", "/missing-semlar-patch-review-assets")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child.stdin.take().unwrap().write_all(patch.as_bytes())?;
        let output = child.wait_with_output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    let result = run(patch)?;
    assert_eq!(result["change_coverage"], "complete");
    assert_eq!(result["index_evidence"]["status"], "complete");
    assert!(!result["sources"].as_array().unwrap().is_empty());
    std::fs::write(root.join("job.rs"), "stale working file\n")?;
    assert_eq!(run(patch)?["change_coverage"], "complete");
    assert_eq!(run(PATCH)?["change_coverage"], "complete");
    let legacy = fixture.output(
        common::BASE,
        &[
            "review-context",
            "--root",
            root.to_str().unwrap(),
            "--budget",
            "4000",
            "--json",
        ],
        PATCH,
    )?;
    assert!(!legacy.status.success());
    let legacy: Value = serde_json::from_slice(&legacy.stdout)?;
    assert_eq!(legacy["status"], "partial");
    assert_eq!(legacy["patch_sources"].as_array().unwrap().len(), 2);
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn review_root_selection_and_enrichment_failures_preserve_supplied_patch() -> Result<()> {
    let fixture = common::Fixture::new()?;
    let checkout = fixture.root("checkout")?;
    std::fs::create_dir(checkout.join(".git"))?;
    let first = checkout.join("first");
    let second = checkout.join("second");
    std::fs::create_dir_all(&first)?;
    std::fs::create_dir_all(&second)?;
    std::fs::write(first.join("job.rs"), "fn job() { let x = 2; }\n")?;
    std::fs::write(second.join("other.rs"), "fn other() {}\n")?;
    fixture.index(common::BASE, &[&first])?;
    let patch = "--- a/first/job.rs\n+++ b/first/job.rs\n@@ -1 +1 @@\n-fn job() { let x = 1; }\n+fn job() { let x = 2; }\n";
    let run = |cwd: &std::path::Path, root: Option<&std::path::Path>| -> Result<Value> {
        let mut command = fixture.command(common::BASE, &["review", "--json"]);
        if let Some(root) = root {
            command.arg("--root").arg(root);
        }
        let mut child = command
            .current_dir(cwd)
            .env("SEMLAR_MODEL_DIR", "/missing-semlar-patch-review-assets")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child.stdin.take().unwrap().write_all(patch.as_bytes())?;
        let output = child.wait_with_output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(result["change_coverage"], "complete");
        assert_eq!(result["patch_sources"].as_array().unwrap().len(), 1);
        let source = &result["patch_sources"][0];
        let resolved =
            app::review_context::resolve_patch(patch, source["handle"].as_str().unwrap())?;
        assert_eq!(resolved.text, source["text"]);
        Ok(result)
    };
    assert_eq!(
        run(&checkout, None)?["index_evidence"]["status"],
        "complete"
    );
    // A parent directory outside a checkout does not select descendant roots.
    assert_eq!(
        run(fixture.temp.path(), None)?["index_evidence"]["status"],
        "unregistered"
    );
    assert_eq!(
        run(&checkout, Some(&checkout.join("unknown")))?["index_evidence"]["status"],
        "unregistered"
    );
    fixture.index(common::BASE, &[&second])?;
    assert_eq!(
        run(&checkout, None)?["index_evidence"]["status"],
        "ambiguous"
    );
    // Root resolution still succeeds, then the enrichment query fails.
    fixture.sql("ALTER TABLE files RENAME TO unavailable_files")?;
    let failed = run(&checkout, Some(&first))?;
    assert_eq!(failed["index_evidence"]["status"], "failed");
    assert!(
        failed["index_evidence"]["reason"]
            .as_str()
            .unwrap()
            .contains("indexed enrichment failed")
    );
    Ok(())
}
