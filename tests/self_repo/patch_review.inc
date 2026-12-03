// Final hunk of the real src/search_model.rs diff in 863c8e3, captured with -U0.
#[test]
#[ignore = "indexes this checkout; requires local PostgreSQL, pgvector and the pinned base model"]
fn review_parallel_encoding_change_and_find_its_callers() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).canonicalize()?;
    fixture.index(BASE, &[&root])?;
    // Keep the recorded patch intact, but locate its new-side hunk in this checkout.
    let hunk_start = source_line(&root, "src/search_model.rs", "/// Indexed parallel iteration")? - 1;
    let (before, after) = include_str!("ordered_batch.patch")
        .split_once("+107,16 @@")
        .context("recorded patch hunk header changed")?;
    let patch = format!("{before}+{hunk_start},16 @@{after}");
    let output = fixture.output(
        BASE,
        &[
            "review-context",
            "--root",
            root.to_str().context("UTF-8 checkout")?,
            "--budget",
            "1200",
            "--json",
        ],
        &patch,
    )?;
    let review: Value = serde_json::from_slice(&output.stdout)
        .with_context(|| String::from_utf8_lossy(&output.stderr).into_owned())?;
    ensure!(matches!(review["status"].as_str(), Some("complete" | "partial"))
        && output.status.success() == (review["status"] == "complete"), "unexpected coverage: {review}");
    let used = review["used_tokens"]
        .as_u64()
        .context("missing token count")?;
    let threshold = source_line(&root, "src/search_model.rs", "if texts.len() < 8")?;
    let passages = array(&review, "sources");
    let changed = passages
        .iter()
        .find(|source| {
            covers(source, &root.join("src/search_model.rs"), threshold)
                && array(source, "reasons").iter().any(|r| {
                    r.as_str()
                        .is_some_and(|s| s.starts_with("changed new-side line "))
                })
        })
        .with_context(|| format!("patch review missed the changed threshold: {review}"))?;
    ensure!(
        used <= 1200
            && review["context"]
                .as_str()
                .context("missing context")?
                .contains(handle(changed))
    );
    assert_citation(&fixture, BASE, changed)?;
    println!(
        "Patch review: cited src/search_model.rs:{threshold} using {used}/1200 tokens. Unmatched hunks: {}",
        review["unmatched_hunks"]
    );

    // Spend one follow-up on the citation that review-context returned.
    let impact = fixture.json(BASE, &["impact", handle(changed), "--limit", "5", "--json"])?;
    ensure!(
        impact["ambiguous"] == false,
        "ambiguous impact target: {impact}"
    );
    for (path, call) in [
        ("src/lib.rs", "search_model::ordered_batch(texts,"),
        (
            "src/search_model.rs",
            "ordered_batch(texts, |text| self.embed(text))",
        ),
    ] {
        let line = source_line(&root, path, call)?;
        let hit = array(&impact, "files")
            .iter()
            .flat_map(|f| array(f, "callers"))
            .find(|h| covers(h, &root.join(path), line))
            .with_context(|| format!("impact missed {path}:{line} in five results: {impact}"))?;
        assert_citation(&fixture, BASE, hit)?;
        println!("Verified direct caller {} at {path}:{line}", hit["symbol"]);
    }
    Ok(())
}
