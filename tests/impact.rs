mod common;
use anyhow::Result;
use common::*;
use serde_json::Value;
use std::fs;

fn matching_passages(result: &Value) -> Vec<&Value> {
    array(result, "files")
        .iter()
        .flat_map(|file| array(file, "callers").iter().chain(array(file, "tests")))
        .collect()
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn impact_groups_cited_calls_and_tests_and_reports_ambiguity_within_model_root() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("project")?;
    let foreign = fixture.root("foreign")?;
    fs::write(
        root.join("work.rs"),
        "fn work() {}\nfn worker() { work(); work(); }\n",
    )?;
    fs::write(
        root.join("work_test.rs"),
        "#[test]\nfn test_work() { work(); }\n",
    )?;
    fs::write(
        foreign.join("foreign.rs"),
        "fn work() {}\nfn foreign_caller() { work(); }\n",
    )?;
    for model in [BASE, CODE] {
        fixture.index(model, &[&root, &foreign])?;
        let search = fixture.json(
            model,
            &[
                "search",
                "work",
                "--mode",
                "lexical",
                "--root",
                root.to_str().unwrap(),
                "--json",
            ],
        )?;
        let target = array(&search, "hits")
            .iter()
            .find(|hit| hit["symbol"] == "work")
            .unwrap();
        let result = fixture.json(model, &["impact", handle(target), "--json"])?;
        assert_eq!(result["resolution"], "syntactic_name");
        assert_eq!(result["ambiguous"], false);
        assert_eq!(array(&result, "definitions").len(), 1);
        assert_eq!(array(&result, "files").len(), 2);
        let hits = matching_passages(&result);
        assert_eq!(hits.len(), 2);
        assert!(
            hits.iter()
                .any(|hit| hit["symbol"] == "worker" && hit["kind"] == "code")
        );
        assert!(
            hits.iter()
                .any(|hit| hit["symbol"] == "test_work" && hit["kind"] == "test")
        );
        assert!(hits.iter().all(|hit| hit["root"] == root.to_str().unwrap()));
        for hit in hits.into_iter().chain(array(&result, "definitions")) {
            assert_citation(&fixture, model, hit)?;
        }
        let output = fixture
            .command(model, &["impact", handle(target), "--json"])
            .env("SEMLAR_MODEL_DIR", "/missing/semlar-impact-assets")
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let bounded = fixture.json(model, &["impact", handle(target), "--limit", "1", "--json"])?;
        assert_eq!(bounded["truncated"], true);
        assert_eq!(matching_passages(&bounded).len(), 1);
        assert!(
            !fixture
                .output(
                    model,
                    &[
                        "impact",
                        handle(target),
                        "--root",
                        foreign.to_str().unwrap(),
                        "--json"
                    ],
                    ""
                )?
                .status
                .success()
        );
        let text = fixture.success(model, &["impact", handle(target)], "")?;
        assert!(text.contains("Syntactic call-name matches"));
        assert!(text.contains("[caller]"));
        assert!(text.contains("[test]"));
        fs::write(root.join("duplicate.rs"), "fn work() {}\n")?;
        fixture.index(model, &[&root])?;
        let ambiguous = fixture.json(model, &["impact", handle(target), "--json"])?;
        assert_eq!(ambiguous["resolution"], "syntactic_name");
        assert_eq!(ambiguous["ambiguous"], true);
        assert_eq!(array(&ambiguous, "definitions").len(), 2);
        assert_eq!(matching_passages(&ambiguous).len(), 2);
        for definition in array(&ambiguous, "definitions") {
            assert_citation(&fixture, model, definition)?;
        }
        fs::remove_file(root.join("duplicate.rs"))?;
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn impact_rejects_invalid_stale_and_wrong_model_handles_and_handles_empty_results() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("project")?;
    fs::write(root.join("work.rs"), "fn lonely() {}\n")?;
    fs::write(root.join("guide.md"), "# Guide\nSome project notes.\n")?;
    fixture.index(BASE, &[&root])?;
    let target = fixture.hit(BASE, "lonely")?;
    let result = fixture.json(BASE, &["impact", handle(&target), "--json"])?;
    assert!(array(&result, "files").is_empty());
    assert_eq!(result["truncated"], false);
    assert_eq!(result["ambiguous"], false);
    for args in [
        vec!["impact", "invalid", "--json"],
        vec!["impact", handle(&target), "--limit", "0", "--json"],
        vec!["impact", handle(&target), "--limit", "1001", "--json"],
    ] {
        assert!(!fixture.output(BASE, &args, "")?.status.success());
    }
    assert!(
        !fixture
            .output(CODE, &["impact", handle(&target), "--json"], "")?
            .status
            .success()
    );
    let notes = fixture.json(
        BASE,
        &[
            "search", "Guide", "--mode", "lexical", "--kind", "note", "--json",
        ],
    )?;
    let note = &array(&notes, "hits")[0];
    assert!(
        !fixture
            .output(BASE, &["impact", handle(note), "--json"], "")?
            .status
            .success()
    );
    fs::write(root.join("work.rs"), "fn replacement() {}\n")?;
    fixture.index(BASE, &[&root])?;
    assert!(
        !fixture
            .output(BASE, &["impact", handle(&target), "--json"], "")?
            .status
            .success()
    );
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn impact_explains_text_only_language_capabilities() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("project")?;
    fs::write(root.join("work.py"), "def python_marker(): pass\n")?;
    fs::write(root.join("work.swift"), "func swift_marker() {}\n")?;
    fixture.index(BASE, &[&root])?;
    for query in ["swift_marker"] {
        let search = fixture.json(BASE, &["search", query, "--mode", "lexical", "--json"])?;
        let target = &array(&search, "hits")[0];
        let output = fixture.output(BASE, &["impact", handle(target), "--json"], "")?;
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("Declaration and call-name indexing are unavailable")
        );
    }
    Ok(())
}
