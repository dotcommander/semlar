#[test]
#[ignore = "indexes this checkout; requires local PostgreSQL, pgvector and the pinned base model"]
fn investigate_an_edited_citation() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).canonicalize()?;
    let fixture = Fixture::new()?;
    let scratch = fixture.root("edited")?;
    let file = scratch.join("sample.rs");
    fs::write(
        &file,
        "// before\nfn sample_dogfood_value() -> u8 { 17 }\n// after\n",
    )?;
    fixture.index(BASE, &[&scratch])?;
    let original = fixture.hit(BASE, "sample_dogfood_value")?;
    let cited = handle(&original);
    let widened_args = ["get", cited, "--context-lines", "3", "--json"];
    let widened = fixture.json(BASE, &widened_args)?;
    ensure!(
        common::text(&widened).contains("// before") && common::text(&widened).contains("// after")
    );
    fs::write(&file, "fn sample_dogfood_value() -> u8 { 29 }\n")?;
    let stored = fixture.json(BASE, &["get", cited, "--json"])?;
    ensure!(stored["text"] == original["text"] && common::text(&stored).contains("17"));
    let rejected = fixture.output(BASE, &widened_args, "")?;
    let error = format!(
        "{}{}",
        String::from_utf8_lossy(&rejected.stdout),
        String::from_utf8_lossy(&rejected.stderr)
    );
    ensure!(
        !rejected.status.success() && error.contains("cited source has changed"),
        "{error}"
    );
    println!(
        "Reproduced: plain get returned 17 after the file changed to 29. Widened get failed: {}",
        error.trim()
    );

    let index = fixture.index(BASE, &[&root])?;
    println!(
        "Self-repo corpus: {} files, {} passages",
        index["files"], index["passages"]
    );
    let question = "I edited a file after indexing it. `semlar get` still shows the old passage, but asking for three surrounding lines fails. Why?";
    let search = fixture.json(
        BASE,
        &[
            "search",
            question,
            "--root",
            root.to_str().context("UTF-8 repository path")?,
            "--limit",
            "5",
            "--json",
        ],
    )?;
    let hits = array(&search, "hits");
    for (i, hit) in hits.iter().enumerate() {
        println!(
            "Rank {} {}:{}-{}\n{}",
            i + 1,
            hit["path"],
            hit["start_line"],
            hit["end_line"],
            common::text(hit)
        );
    }
    ensure!(!hits.is_empty(), "empty search result");
    let choice = hits
        .iter()
        .position(|hit| common::text(hit).contains("--context-lines"))
        .unwrap_or(0);
    let follow = fixture.json(
        BASE,
        &[
            "get",
            handle(&hits[choice]),
            "--context-lines",
            "3",
            "--json",
        ],
    )?;
    println!(
        "Follow-up on rank {} {}:{}-{}\n{}",
        choice + 1,
        follow["path"],
        follow["start_line"],
        follow["end_line"],
        common::text(&follow)
    );
    let owner = root.join("src/evidence.rs");
    let mut missing = Vec::new();
    for (label, anchor) in [
        ("database passage read", "p.text,f.hash FROM"),
        (
            "working-file hash check",
            "blake3::hash(&bytes).to_hex().as_str() == file_hash",
        ),
    ] {
        let line = source_line(&root, "src/evidence.rs", anchor)?;
        let rank = hits
            .iter()
            .position(|hit| covers(hit, &owner, line))
            .map(|i| i + 1);
        let in_follow = covers(&follow, &owner, line);
        println!("{label}: rank {rank:?}, in follow-up: {in_follow}");
        if rank.is_none() && !in_follow {
            missing.push(label);
        }
    }
    ensure!(
        missing.is_empty(),
        "manual source lookup required for {}",
        missing.join(" and ")
    );
    Ok(())
}
