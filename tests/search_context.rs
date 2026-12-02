use anyhow::Result;
use sem::{MODEL, Ranking, SearchIndex, SearchModel, default_model_dir, store};
use std::fs;

#[test]
fn exact_symbols_evidence_and_context_budget() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("project");
    fs::create_dir(&root)?;
    let code = "pub fn resume_missed_callback() { retry_pending_job(); }";
    fs::write(
        root.join("work.rs"),
        format!("// unrelated prelude\n\n{code}\n"),
    )?;
    fs::write(
        root.join("duplicate.rs"),
        format!("// separate prelude\n\n{code}\n"),
    )?;
    fs::write(
        root.join("plan.md"),
        "# Design\nA proposal for background jobs.\n",
    )?;
    let model = SearchModel::load(MODEL, &default_model_dir()?)?;
    let db = tmp.path().join("index.sqlite3");
    store::refresh(&db, &[root], &model)?;
    let index = SearchIndex::open(&db, model)?;
    let results = index.search("resume_missed_callback", 3, Ranking::Hybrid)?;
    let first = &results.hits[0];
    assert_eq!(
        (first.symbol.as_str(), first.start_line, first.end_line),
        ("resume_missed_callback", 3, 3)
    );
    assert_eq!(first.text, code);
    let bundle = index.context("resume_missed_callback", 190, 10, Ranking::Hybrid)?;
    assert!(bundle.used_tokens <= 190);
    assert_eq!(bundle.sources[0].symbol, "resume_missed_callback");
    assert_eq!(serde_json::to_string(&bundle)?.matches(code).count(), 1);
    assert_eq!(bundle.context.matches(code).count(), 1);
    assert!(bundle.context.contains(":3-3 [code]"));
    assert!(
        index
            .context("resume_missed_callback", 1, 2, Ranking::Hybrid)?
            .context
            .is_empty()
    );
    assert!(index.search("OR *) AND (\"", 5, Ranking::Lexical).is_ok());
    Ok(())
}

#[test]
#[ignore = "requires scripts/setup-model --model potion-code-16M-v2"]
fn code_model_indexes_with_its_native_tokenizer() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("project");
    fs::create_dir(&root)?;
    fs::write(root.join("job.go"), "package work\nfunc RetryJob() {}\n")?;
    let model = SearchModel::load(sem::CODE_MODEL, &sem::search_model_dir(sem::CODE_MODEL)?)?;
    assert!(model.tokens(&"retry ".repeat(700))? >= 700);
    let vector = model.embed("retry pending work")?;
    assert_eq!(vector.len(), 256);
    assert!((vector.iter().map(|x| x * x).sum::<f32>() - 1.0).abs() < 1e-4);
    let db = tmp.path().join("index.sqlite3");
    store::refresh(&db, &[root], &model)?;
    let index = SearchIndex::open(&db, model)?;
    let hits = index.search("RetryJob", 1, Ranking::Hybrid)?.hits;
    assert_eq!(hits[0].symbol, "RetryJob");
    assert!(hits[0].semantic_rank.is_some());
    let wrong = SearchModel::load(MODEL, &default_model_dir()?)?;
    assert!(
        SearchIndex::open(&db, wrong)?
            .search("retry", 1, Ranking::Hybrid)
            .is_err()
    );
    Ok(())
}

#[test]
fn test_and_caller_queries_find_actual_call_sites() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("project");
    fs::create_dir(&root)?;
    fs::write(
        root.join("worker.rs"),
        "/// Publishes a scheduled job.\npub fn publish_job() {}\nfn dispatch() { publish_job(); }\n",
    )?;
    fs::write(
        root.join("worker_test.rs"),
        "#[test]\nfn handles_empty_queue() { publish_job(); }\n",
    )?;
    fs::write(
        root.join("design.md"),
        "# publish_job\nTests for publish_job and all of its callers.\n",
    )?;
    let model = SearchModel::load(MODEL, &default_model_dir()?)?;
    let db = tmp.path().join("index.sqlite3");
    store::refresh(&db, &[root], &model)?;
    let ix = SearchIndex::open(&db, model)?;
    let def = &ix.search("publish_job", 1, Ranking::Hybrid)?.hits[0];
    assert_eq!((def.start_line, def.declaration_line), (1, 2));
    assert_eq!(def.signature, "pub fn publish_job()");
    assert!(def.text.starts_with("/// Publishes"));
    let tests = ix.search("which tests call publish_job?", 1, Ranking::Hybrid)?;
    assert_eq!(tests.hits[0].symbol, "handles_empty_queue");
    assert_eq!(tests.hits[0].kind, "test");
    let callers = ix.search("who calls publish_job?", 2, Ranking::Hybrid)?;
    assert!(callers.hits.iter().any(|h| h.symbol == "dispatch"));
    Ok(())
}

#[test]
fn kind_filters_run_before_shortlisting_and_apply_to_relation_hits() -> Result<()> {
    use sem::{PassageKind, SearchOptions};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("project");
    fs::create_dir(&root)?;
    let mut notes = String::new();
    for i in 0..120 {
        notes.push_str(&format!(
            "# Dispatch queue {i}\nWhich tests call dispatch_queue?\n"
        ));
    }
    fs::write(root.join("guide.md"), notes)?;
    fs::write(
        root.join("work.rs"),
        "fn dispatch_queue() {}\nfn worker() { dispatch_queue(); }\n#[test]\nfn runs() { dispatch_queue(); }\n",
    )?;
    let db = tmp.path().join("index.sqlite3");
    let model = SearchModel::load(MODEL, &default_model_dir()?)?;
    store::refresh(&db, &[root], &model)?;
    let ix = SearchIndex::open(&db, model)?;
    for mode in [
        Ranking::Hybrid,
        Ranking::Fusion,
        Ranking::Lexical,
        Ranking::Semantic,
    ] {
        let opts = SearchOptions {
            kinds: &[PassageKind::Test],
            ..Default::default()
        };
        let res = ix.search_with_options("which tests call dispatch_queue?", 1, mode, opts)?;
        assert_eq!(res.hits.len(), 1, "{mode:?}");
        assert_eq!(res.hits[0].symbol, "runs");
        let ctx =
            ix.context_with_options("which tests call dispatch_queue?", 256, 1, mode, opts)?;
        assert_eq!(ctx.sources[0].kind, "test");
    }
    let opts = SearchOptions {
        kinds: &[PassageKind::Test, PassageKind::Code],
        file_pass: true,
        candidate_audit: true,
    };
    let res = ix.search_with_options("dispatch_queue", 5, Ranking::Hybrid, opts)?;
    assert_eq!(res.candidate_audit.as_ref().unwrap().window, 20);
    assert!(res.hits.iter().all(|h| h.kind != "note"));
    assert!(
        res.candidate_audit
            .unwrap()
            .hits
            .iter()
            .all(|h| h.path.ends_with("work.rs"))
    );
    assert!(
        ix.search_with_options("dispatch_queue", 1, Ranking::Semantic, opts)
            .is_err()
    );
    Ok(())
}
