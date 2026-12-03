mod common;
use anyhow::Result;
use common::*;
use std::fs;

#[test]
#[ignore = "requires PostgreSQL and both pinned model assets"]
fn each_native_ranking_mode_returns_valid_citations_for_both_models_and_roots() -> Result<()> {
    let fixture = Fixture::new()?;
    let a = fixture.root("rust")?;
    let b = fixture.root("go")?;
    fs::write(
        a.join("work.rs"),
        "// prelude\n\npub fn resume_missed_callback() { retry_pending_job(); }\n",
    )?;
    fs::write(
        b.join("work.go"),
        "package work\nfunc RetryPendingJob() {}\n",
    )?;
    for model in [BASE, CODE] {
        fixture.index(model, &[&a, &b])?;
        for mode in ["lexical", "semantic", "hybrid"] {
            for symbol in ["resume_missed_callback", "RetryPendingJob"] {
                let result = fixture.json(
                    model,
                    &["search", symbol, "--mode", mode, "--limit", "5", "--json"],
                )?;
                assert!(
                    array(&result, "hits")
                        .iter()
                        .any(|hit| hit["symbol"] == symbol),
                    "missing expected declaration {model} {mode} {symbol}: {result}"
                );
                for hit in array(&result, "hits") {
                    assert_citation(&fixture, model, hit)?;
                }
            }
        }
        for root in [&a, &b] {
            let result = fixture.json(
                model,
                &[
                    "search",
                    "retry pending callback",
                    "--root",
                    root.to_str().unwrap(),
                    "--mode",
                    "semantic",
                    "--limit",
                    "5",
                    "--json",
                ],
            )?;
            assert!(!array(&result, "hits").is_empty());
            assert!(
                array(&result, "hits")
                    .iter()
                    .all(|hit| hit["root"] == root.to_str().unwrap()),
                "root filter leaked {model}: {result}"
            );
            let context = fixture.json(
                model,
                &[
                    "context",
                    "retry pending callback",
                    "--root",
                    root.to_str().unwrap(),
                    "--budget",
                    "2000",
                    "--json",
                ],
            )?;
            assert!(!array(&context, "sources").is_empty());
            assert!(
                array(&context, "sources")
                    .iter()
                    .all(|source| source["root"] == root.to_str().unwrap())
            );
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn context_respects_tokens_deduplicates_and_kind_filters_run_before_limit() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("project")?;
    let code = "pub fn resume_missed_callback() { retry_pending_job(); }";
    fs::write(root.join("work.rs"), format!("// prelude\n\n{code}\n"))?;
    fs::write(
        root.join("duplicate.rs"),
        format!("// separate prelude\n\n{code}\n"),
    )?;
    fs::write(
        root.join("worker_test.rs"),
        "#[test]\nfn test_resume_missed_callback() { resume_missed_callback(); }\n",
    )?;
    fs::write(
        root.join("guide.md"),
        "# resume_missed_callback\nTests and callers.\n".repeat(100),
    )?;
    fixture.index(BASE, &[&root])?;
    for budget in [0, 1, 190, 2000] {
        let result = fixture.json(
            BASE,
            &[
                "context",
                "resume_missed_callback",
                "--budget",
                &budget.to_string(),
                "--json",
            ],
        )?;
        assert!(result["used_tokens"].as_u64().unwrap() <= budget);
        assert!(result["context"].as_str().unwrap().matches(code).count() <= 1);
        if budget <= 1 {
            assert_eq!(result["context"], "");
        }
        for source in array(&result, "sources") {
            assert_citation(&fixture, BASE, source)?;
        }
    }
    for mode in ["lexical", "semantic", "hybrid"] {
        let result = fixture.json(
            BASE,
            &[
                "search",
                "resume_missed_callback",
                "--mode",
                mode,
                "--kind",
                "test",
                "--limit",
                "1",
                "--json",
            ],
        )?;
        assert_eq!(array(&result, "hits").len(), 1);
        assert_eq!(result["hits"][0]["kind"], "test");
    }
    fixture.json(
        BASE,
        &["search", "OR *) AND (\"", "--mode", "lexical", "--json"],
    )?;
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn batch_search_reads_stdin_and_emits_one_json_object_per_query() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("project")?;
    fs::write(root.join("work.rs"), "fn alpha() {}\nfn beta() {}\n")?;
    fixture.index(BASE, &[&root])?;
    let output = fixture.success(
        BASE,
        &["search", "--stdin", "--mode", "lexical", "--json"],
        "alpha\nbeta\n",
    )?;
    let rows: Vec<serde_json::Value> = output
        .lines()
        .map(serde_json::from_str)
        .collect::<std::result::Result<_, _>>()?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["hits"][0]["symbol"], "alpha");
    assert_eq!(rows[1]["hits"][0]["symbol"], "beta");
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn lexical_sentence_finds_partial_terms_in_source_identifiers() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("project")?;
    fs::write(
        root.join("ledger.rs"),
        "fn reconcile_ledger() {\n    let ledger = read_entries();\n    reconcile(ledger);\n}\n",
    )?;
    fs::write(root.join("network.rs"), "fn open_socket() {}\n")?;
    fixture.index(BASE, &[&root])?;
    let result = fixture.json(
        BASE,
        &[
            "search",
            "where does the ledger reconcile outstanding entries",
            "--mode",
            "lexical",
            "--limit",
            "1",
            "--json",
        ],
    )?;
    let hit = &result["hits"][0];
    assert_eq!(hit["symbol"], "reconcile_ledger");
    assert_citation(&fixture, BASE, hit)?;
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn hybrid_finds_the_test_that_calls_a_named_declaration() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("accounting")?;
    fs::write(root.join("ledger.rs"), "pub fn reconcile_ledger() {}\n")?;
    fs::write(
        root.join("ledger_test.rs"),
        "#[test]\nfn balances_after_replay() { reconcile_ledger(); }\n",
    )?;
    fs::write(
        root.join("guide.md"),
        "# How to test reconcile_ledger\nThe reconcile_ledger tests document ledger reconciliation.\n",
    )?;
    fixture.index(BASE, &[&root])?;
    let result = fixture.json(
        BASE,
        &[
            "search",
            "Which tests call reconcile_ledger?",
            "--mode",
            "hybrid",
            "--limit",
            "1",
            "--json",
        ],
    )?;
    let hit = &result["hits"][0];
    assert_eq!(hit["symbol"], "balances_after_replay");
    assert_citation(&fixture, BASE, hit)?;
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn explanations_preserve_order_and_report_only_executed_ranking_legs() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("ledger")?;
    fs::write(root.join("ledger.rs"), "fn reconcile_ledger() {}\n")?;
    fs::write(
        root.join("ledger_test.rs"),
        "#[test]\nfn balances_after_replay() { reconcile_ledger(); }\n",
    )?;
    fixture.index(BASE, &[&root])?;
    for mode in ["lexical", "semantic", "hybrid"] {
        let mut args = vec![
            "search",
            "Which tests call reconcile_ledger?",
            "--limit",
            "5",
            "--mode",
            mode,
            "--rerank",
            "--json",
        ];
        let plain = fixture.json(BASE, &args)?;
        args.push("--explain");
        let explained = fixture.json(BASE, &args)?;
        let hits = array(&explained, "hits");
        let original = array(&plain, "hits");
        assert!(!hits.is_empty());
        assert_eq!(hits.len(), original.len());
        for (i, (hit, expected)) in hits.iter().zip(original).enumerate() {
            assert!(expected.get("explanation").is_none());
            assert_eq!(hit["handle"], expected["handle"]);
            let details = &hit["explanation"];
            assert!(details.is_object());
            if mode == "lexical" {
                assert_eq!(details["lexical_rank"], i + 1);
                assert!(details["semantic_rank"].is_null());
            } else if mode == "semantic" {
                assert_eq!(details["semantic_rank"], i + 1);
                assert!(details["lexical_rank"].is_null());
            }
        }
        if mode == "hybrid" {
            assert_eq!(hits[0]["symbol"], "balances_after_replay");
            assert!(
                hits[0]["explanation"]["relationship_boost"]
                    .as_f64()
                    .unwrap()
                    > 0.0
            );
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn diagnostic_boosts_are_bounded_by_file_and_explained() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("service")?;
    for name in ["reader", "writer", "sender", "worker"] {
        fs::write(
            root.join(format!("{name}.go")),
            format!(
                "package app\nfunc {name}(jobTimeout int) error {{\n if jobTimeout == 0 {{\n  return errors.New(\"invalid job timeout\")\n }}\n return nil\n}}\n"
            ),
        )?;
    }
    fixture.index(BASE, &[&root])?;
    let query = "why is job_timeout rejected?";
    let hits_for = |rerank| fixture.json(BASE, &["search", query, rerank, "--explain", "--json"]);
    let baseline = hits_for("--rerank=false")?;
    assert!(
        array(&baseline, "hits")
            .iter()
            .all(|h| h["explanation"]["diagnostic_boost"].is_null())
    );
    let ranked = hits_for("--rerank")?;
    let boosted_paths: std::collections::HashSet<_> = array(&ranked, "hits")
        .iter()
        .filter(|h| {
            h["explanation"]["diagnostic_boost"]
                .as_f64()
                .is_some_and(|boost| boost > 0.0)
        })
        .map(|h| h["path"].as_str().unwrap())
        .collect();
    assert_eq!(boosted_paths.len(), 3);
    Ok(())
}
