#[test]
#[ignore = "indexes this checkout; requires local PostgreSQL, pgvector and the pinned base model"]
fn navigate_semlar_from_lookup_to_failure_and_caller() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).canonicalize()?;
    let store = root.join("src/store.rs");
    let encoder = root.join("src/search_model.rs");
    let cap = source_line(
        &root,
        "src/store.rs",
        "pub const HISTORY_LIMIT: usize = 10_000;",
    )?;
    let threshold = source_line(&root, "src/search_model.rs", "let rows: Vec<_> = if texts.len() < 8")?;
    let failure = source_line(&root, "src/store.rs", "use their common root")?;
    let caller = source_line(
        &root,
        "src/store.rs",
        "reject_overlapping_roots(&registered",
    )?;

    let fixture = Fixture::new()?;
    let index = fixture.index(BASE, &[&root])?;
    println!(
        "Indexed {} files and {} passages",
        index["files"], index["passages"]
    );

    let refs = fixture.json(BASE, &["refs", "HISTORY_LIMIT", "--json"])?;
    let reference = array(&refs["groups"]["code"], "lines")
        .iter()
        .find(|hit| hit["path"].as_str().map(Path::new) == Some(&store) && hit["line"] == cap)
        .context("refs missed the history cap declaration")?;
    let declaration = fixture.json(BASE, &["get", handle(reference), "--json"])?;
    ensure!(
        covers(&declaration, &store, cap),
        "reference handle points outside its declaration"
    );
    assert_citation(&fixture, BASE, &declaration)?;
    println!("Exact reference and citation: src/store.rs:{cap}");

    let search = fixture.json(
        BASE,
        &[
            "search",
            "When do we encode texts in parallel?",
            "--kind",
            "code",
            "--limit",
            "5",
            "--json",
        ],
    )?;
    let (rank, answer) = array(&search, "hits")
        .iter()
        .enumerate()
        .find(|(_, hit)| covers(hit, &encoder, threshold))
        .context("hybrid search missed the parallel threshold in the first five hits")?;
    assert_citation(&fixture, BASE, answer)?;
    println!(
        "Behavior search: src/search_model.rs:{threshold} at rank {}",
        rank + 1
    );

    let nested = root.join("src");
    let rejected = fixture.output(
        BASE,
        &[
            "index",
            nested.to_str().context("root must be UTF-8")?,
            "--json",
        ],
        "",
    )?;
    ensure!(!rejected.status.success(), "index accepted a nested root");
    let diagnostic = format!(
        "{}\n{}",
        String::from_utf8_lossy(&rejected.stderr),
        String::from_utf8_lossy(&rejected.stdout)
    );
    ensure!(
        diagnostic.contains("overlapping index roots"),
        "unexpected index error: {diagnostic}"
    );
    let trace: Value = serde_json::from_str(&fixture.success(
        BASE,
        &["trace", "--limit", "10", "--json"],
        &diagnostic,
    )?)?;
    let (rank, cause) = array(&trace, "hits")
        .iter()
        .enumerate()
        .find(|(_, hit)| covers(hit, &store, failure) && hit["line"] == failure)
        .with_context(|| {
            format!(
                "trace missed the emitter; truncated={}, hits={}",
                trace["truncated"],
                array(&trace, "hits").len()
            )
        })?;
    ensure!(
        rank == 0,
        "the diagnostic emitter must be the first trace hit"
    );
    ensure!(
        cause["matched_fragment"]
            .as_str()
            .is_some_and(|fragment| fragment.contains("overlapping index roots: {a} and {b}")),
        "trace must identify the source message template"
    );
    assert_citation(&fixture, BASE, cause)?;
    let impact = fixture.json(BASE, &["impact", handle(cause), "--json"])?;
    let site = array(&impact, "files")
        .iter()
        .flat_map(|file| array(file, "callers"))
        .find(|hit| covers(hit, &store, caller))
        .context("impact missed the refresh call site")?;
    assert_citation(&fixture, BASE, site)?;
    println!(
        "Live error: emitter at rank {} (src/store.rs:{failure}); direct caller at src/store.rs:{caller}",
        rank + 1
    );
    Ok(())
}
