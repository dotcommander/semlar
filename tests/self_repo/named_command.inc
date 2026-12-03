#[tokio::test]
#[ignore = "indexes this checkout; requires local PostgreSQL, pgvector and the pinned base model"]
async fn named_command_controls_and_pages() -> Result<()> {
    use app::models::BasePassage;
    use laravel::config::database::ConnectionConfig;

    let fixture = Fixture::new()?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).canonicalize()?;
    fixture.index(BASE, &[&root])?;
    let search = |question: &str, options: &[&str]| {
        let mut args = vec![
            "search",
            question,
            "--root",
            root.to_str().unwrap(),
            "--explain",
            "--limit",
            "5",
            "--json",
        ];
        args.extend_from_slice(options);
        fixture.json(BASE, &args)
    };
    let guard = source_line(
        &root,
        "src/refs.rs",
        "!literal.trim().is_empty() && !literal.contains",
    )?;
    for q in [
        "Why does `semlar refs` reject a lookup pasted across two lines?",
        "Why does semlar refs reject a lookup pasted across two lines?",
    ] {
        let answer = search(q, &[])?;
        ensure!(
            array(&answer, "hits").iter().take(3).any(|h| covers(
                h,
                &root.join("src/refs.rs"),
                guard
            )),
            "missing multiline guard for {q}: {}",
            answer["hits"]
        );
    }
    let usage = search(
        "How do I use `semlar get` to show three surrounding lines?",
        &[],
    )?;
    let example = source_line(
        &root,
        "docs/commands.md",
        "semlar get HANDLE --context-lines 3",
    )?;
    ensure!(array(&usage, "hits").iter().any(|h| covers(
        h,
        &root.join("docs/commands.md"),
        example
    )));
    let q = "I edited a file after indexing it. `semlar get` still shows the old passage, but asking for three surrounding lines fails. Why?";
    let notes = search(q, &["--kind", "note"])?;
    ensure!(!array(&notes, "hits").is_empty());
    ensure!(
        array(&notes, "hits")
            .iter()
            .all(|h| h["kind"] == "note" && h["explanation"]["command_promotion"].is_null())
    );
    let unknown = search(
        "Why does `imaginary-tool get` reject surrounding lines?",
        &[],
    )?;
    ensure!(
        array(&unknown, "hits")
            .iter()
            .all(|h| h["explanation"]["command_promotion"].is_null())
    );

    let answer = search(q, &[])?;
    let read = source_line(&root, "src/evidence.rs", "p.text,f.hash FROM")?;
    let hash = source_line(
        &root,
        "src/evidence.rs",
        "blake3::hash(&bytes).to_hex().as_str() == file_hash",
    )?;
    let hits = array(&answer, "hits");
    let primary = hits
        .iter()
        .take(3)
        .find(|h| covers(h, &root.join("src/evidence.rs"), hash))
        .context("missing get hash check")?;
    let helper = hits
        .iter()
        .find(|h| covers(h, &root.join("src/evidence.rs"), read))
        .context("missing stored read")?;
    ensure!(helper["explanation"]["command_promotion"]["called_from"] == primary["handle"]);

    let url = fixture.url.clone();
    let app = app::configure()
        .with_config(move |config, _| {
            config.database.default = "fixture".into();
            config
                .database
                .add_connection("fixture", ConnectionConfig::new(url));
        })
        .create();
    app.scope(async || -> laravel::Result<()> {
        let query = BasePassage::search(q).hybrid().min_similarity(0.0);
        let expected = query.clone().limit(24).keys().await?;
        let mut paged = Vec::new();
        for n in 1..=6 {
            let page = query.paginate(4).page(n).await?;
            paged.extend(page.items().iter().map(|p| p.id));
        }
        assert_eq!(paged, expected);
        assert_eq!(
            paged.iter().collect::<std::collections::HashSet<_>>().len(),
            24
        );
        Ok(())
    })
    .await
    .map_err(|error| anyhow::anyhow!("{error}"))?;
    // Introduce a second declaration into the disposable index only.
    fixture.sql("UPDATE base_passages SET symbol='validated' WHERE symbol='snapshot' AND path LIKE '%/src/evidence.rs'")?;
    let ambiguous = search(q, &[])?;
    ensure!(
        array(&ambiguous, "hits")
            .iter()
            .all(|h| h["explanation"]["command_promotion"]["symbol"] != "validated")
    );
    Ok(())
}
