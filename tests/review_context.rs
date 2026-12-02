use anyhow::Result;
use sem::{
    MODEL, SearchModel, default_model_dir, evidence,
    review_context::{self, ReviewResult},
    store,
};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn model() -> Result<SearchModel> {
    SearchModel::load(MODEL, &default_model_dir()?)
}

fn setup() -> Result<(tempfile::TempDir, PathBuf, PathBuf, SearchModel)> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("project");
    fs::create_dir(&root)?;
    let root = fs::canonicalize(root)?;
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
        "# Operations\nA publish_job mention.\n",
    )?;
    let db = tmp.path().join("index.sqlite3");
    let model = model()?;
    store::refresh(&db, std::slice::from_ref(&root), &model)?;
    Ok((tmp, db, root, model))
}

const PATCH: &str = "diff --git a/worker.rs b/worker.rs\n--- a/worker.rs\n+++ b/worker.rs\n@@ -1,3 +1,3 @@\n pub fn publish_job() {\n-    let new_value = 1;\n+    let new_value = 2;\n }\n";

fn reasons(result: &ReviewResult, symbol: &str) -> Vec<String> {
    result
        .sources
        .iter()
        .filter(|s| s.symbol == symbol)
        .flat_map(|s| s.reasons.clone())
        .collect()
}

#[test]
fn changed_declarations_direct_tests_and_mentions_have_real_same_root_citations() -> Result<()> {
    let (_tmp, db, root, model) = setup()?;
    let result = review_context::review_context(&db, PATCH, Some(&root), 4000, &model)?;
    assert!(result.unmatched_hunks.is_empty());
    assert!(
        reasons(&result, "publish_job")
            .iter()
            .any(|r| r.contains("changed new-side line 2"))
    );
    assert!(
        reasons(&result, "handles_empty_queue")
            .iter()
            .any(|r| r.contains("direct call-name evidence"))
    );
    assert!(
        reasons(&result, "dispatch")
            .iter()
            .any(|r| r.contains("symbol mention"))
    );
    assert!(result.sources.iter().any(|s| s.kind == "note"));
    let mut handles = std::collections::BTreeSet::new();
    for source in &result.sources {
        assert_eq!(source.root, root.to_string_lossy());
        assert!(handles.insert(&source.handle));
        let cited = evidence::get(&db, &source.handle, 0)?;
        assert_eq!(cited.path, source.path);
        assert_eq!(cited.symbol, source.symbol);
        assert!(result.context.contains(&source.handle));
        assert!(result.context.contains(&cited.text));
    }
    assert_eq!(result.used_tokens, model.tokens(&result.context)?);
    assert!(result.used_tokens <= 4000);
    let repeated = review_context::review_context(&db, PATCH, None, 4000, &model)?;
    assert_eq!(
        serde_json::to_value(&result)?,
        serde_json::to_value(&repeated)?
    );
    let json = serde_json::to_value(&result)?;
    assert_eq!(json["context"], result.context);
    assert_eq!(
        json["sources"].as_array().unwrap().len(),
        result.sources.len()
    );
    Ok(())
}

#[test]
fn budget_includes_headers_reasons_and_snippets_and_json_only_lists_rendered_sources() -> Result<()>
{
    let (_tmp, db, root, model) = setup()?;
    for budget in [0, 1, 50, 200, 4000] {
        let result = review_context::review_context(&db, PATCH, Some(&root), budget, &model)?;
        assert_eq!(result.used_tokens, model.tokens(&result.context)?);
        assert!(result.used_tokens <= budget);
        for source in &result.sources {
            assert!(result.context.contains(&source.handle));
        }
        assert_eq!(
            result.context.matches("### [sem1-").count(),
            result.sources.len()
        );
        if budget <= 1 {
            assert!(result.context.is_empty());
            assert!(result.sources.is_empty());
        }
    }
    Ok(())
}

#[test]
fn verifies_added_and_context_content_and_can_use_committed_passages() -> Result<()> {
    let (_tmp, db, root, model) = setup()?;
    for wrong in [
        PATCH.replace("+    let new_value = 2;", "+    let new_value = 99;"),
        PATCH.replace(" pub fn publish_job() {", " pub fn wrong_name() {"),
    ] {
        let result = review_context::review_context(&db, &wrong, Some(&root), 4000, &model)?;
        assert!(result.sources.is_empty());
        assert!(
            result.unmatched_hunks[0]
                .reason
                .contains("index/diff mismatch")
        );
    }
    fs::write(root.join("worker.rs"), "// changed after index\n")?;
    let committed = review_context::review_context(&db, PATCH, Some(&root), 4000, &model)?;
    assert!(committed.unmatched_hunks.is_empty());
    assert!(!committed.sources.is_empty());
    fs::remove_file(root.join("worker.rs"))?;
    assert!(
        !review_context::review_context(&db, PATCH, Some(&root), 4000, &model)?
            .sources
            .is_empty()
    );
    Ok(())
}

#[test]
fn duplicate_roots_are_ambiguous_and_explicit_root_excludes_other_roots() -> Result<()> {
    let (tmp, db, root, model) = setup()?;
    let other = tmp.path().join("other");
    fs::create_dir(&other)?;
    fs::write(other.join("worker.rs"), fs::read(root.join("worker.rs"))?)?;
    fs::write(
        other.join("tests.rs"),
        "#[test]\nfn foreign_test() { publish_job(); }\n",
    )?;
    store::refresh(&db, &[other], &model)?;
    let ambiguous = review_context::review_context(&db, PATCH, None, 4000, &model)?;
    assert!(ambiguous.sources.is_empty());
    assert!(ambiguous.unmatched_hunks[0].reason.contains("ambiguous"));
    let result = review_context::review_context(&db, PATCH, Some(&root), 4000, &model)?;
    assert!(result.sources.iter().all(|s| Path::new(&s.root) == root));
    assert!(reasons(&result, "foreign_test").is_empty());
    Ok(())
}

#[test]
fn deleted_zero_count_and_non_declaration_changes_are_explicitly_unmatched() -> Result<()> {
    let (_tmp, db, root, model) = setup()?;
    let patch = "--- a/worker.rs\n+++ /dev/null\n@@ -1,3 +0,0 @@\n-pub fn publish_job() {\n-    let new_value = 2;\n-}\n--- a/worker.rs\n+++ b/worker.rs\n@@ -2 +1,0 @@\n-    let new_value = 2;\n";
    let result = review_context::review_context(&db, patch, Some(&root), 4000, &model)?;
    assert!(result.sources.is_empty());
    assert_eq!(result.unmatched_hunks.len(), 2);
    assert!(result.unmatched_hunks[0].reason.contains("deleted file"));
    assert_eq!(result.unmatched_hunks[0].path, "worker.rs");
    assert!(result.unmatched_hunks[1].reason.contains("zero-count"));
    let note = "--- a/guide.md\n+++ b/guide.md\n@@ -1 +1 @@\n-# Old\n+# Operations\n";
    let result = review_context::review_context(&db, note, Some(&root), 4000, &model)?;
    assert!(result.sources.is_empty());
    assert!(
        result.unmatched_hunks[0]
            .reason
            .contains("no indexed enclosing declaration")
    );
    Ok(())
}

#[test]
fn spaces_renames_quoted_paths_and_traversal_stay_in_the_indexed_root() -> Result<()> {
    let (_tmp, db, root, model) = setup()?;
    fs::write(root.join("new name.rs"), "fn renamed() {}\n")?;
    store::refresh(&db, std::slice::from_ref(&root), &model)?;
    for header in ["b/new name.rs", "\"b/new name.rs\""] {
        let patch = format!(
            "diff --git a/old name.rs b/new name.rs\nsimilarity index 90%\nrename from old name.rs\nrename to new name.rs\n--- a/old name.rs\n+++ {header}\n@@ -1 +1 @@\n-fn old() {{}}\n+fn renamed() {{}}\n"
        );
        let result = review_context::review_context(&db, &patch, None, 4000, &model)?;
        assert!(result.unmatched_hunks.is_empty());
        assert_eq!(result.sources[0].symbol, "renamed");
    }
    let traversal = PATCH.replace("+++ b/worker.rs", "+++ b/../project/worker.rs");
    let result = review_context::review_context(&db, &traversal, Some(&root), 4000, &model)?;
    assert!(result.sources.is_empty());
    assert!(result.unmatched_hunks[0].reason.contains("not indexed"));
    Ok(())
}

#[test]
fn repository_relative_paths_resolve_for_a_subdirectory_index_root() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let repo = fs::canonicalize(tmp.path())?;
    fs::create_dir(repo.join(".git"))?;
    let root = repo.join("src");
    fs::create_dir(&root)?;
    fs::write(root.join("work.rs"), "fn work() {}\n")?;
    let model = model()?;
    let db = repo.join("index.sqlite");
    store::refresh(&db, std::slice::from_ref(&root), &model)?;
    let patch =
        "--- a/src/work.rs\n+++ b/src/work.rs\n@@ -1 +1 @@\n-fn previous() {}\n+fn work() {}\n";
    let result = review_context::review_context(&db, patch, None, 2000, &model)?;
    assert!(result.unmatched_hunks.is_empty());
    assert_eq!(result.sources[0].symbol, "work");
    Ok(())
}

#[test]
fn malformed_hunks_fail_and_empty_input_is_empty_context() -> Result<()> {
    let (_tmp, db, root, model) = setup()?;
    assert!(
        review_context::review_context(
            &db,
            "--- a/x\n+++ b/x\n@@ -1 +1 @@\n+value\n",
            Some(&root),
            100,
            &model
        )
        .is_err()
    );
    let empty = review_context::review_context(&db, "", None, 0, &model)?;
    assert!(empty.context.is_empty());
    assert!(empty.sources.is_empty());
    assert!(empty.unmatched_hunks.is_empty());
    Ok(())
}

#[test]
fn registered_offline_root_uses_committed_content_and_unknown_roots_error() -> Result<()> {
    let (_tmp, db, root, model) = setup()?;
    let offline = root.with_file_name("offline");
    fs::rename(&root, &offline)?;
    let result = review_context::review_context(&db, PATCH, Some(&root), 4000, &model)?;
    assert!(result.unmatched_hunks.is_empty());
    assert!(!result.sources.is_empty());
    let error =
        review_context::review_context(&db, PATCH, Some(&offline), 4000, &model).unwrap_err();
    assert!(error.to_string().contains("not registered"));
    Ok(())
}

#[test]
fn mnemonic_and_unprefixed_git_paths_resolve_to_the_correct_declaration() -> Result<()> {
    let (_tmp, db, root, model) = setup()?;
    fs::create_dir(root.join("w"))?;
    fs::copy(root.join("worker.rs"), root.join("w/worker.rs"))?;
    store::refresh(&db, std::slice::from_ref(&root), &model)?;
    for (old, new, expected) in [
        ("i/", "w/", "worker.rs"),
        ("c/", "i/", "worker.rs"),
        ("w/", "w/", "w/worker.rs"),
    ] {
        let patch = PATCH
            .replace("a/worker.rs", &format!("{old}worker.rs"))
            .replace("b/worker.rs", &format!("{new}worker.rs"));
        let result = review_context::review_context(&db, &patch, Some(&root), 4000, &model)?;
        assert!(result.unmatched_hunks.is_empty());
        assert_eq!(Path::new(&result.sources[0].path), root.join(expected));
    }
    Ok(())
}
