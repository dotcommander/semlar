mod common;
use anyhow::Result;
use common::*;
use std::fs;

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn citation_reads_survive_source_changes_and_surrounding_lines_require_matching_hash() -> Result<()>
{
    let fixture = Fixture::new()?;
    let root = fixture.root("project")?;
    let file = root.join("work.rs");
    fs::write(&file, "// prelude\nfn work() {}\n// footer\n")?;
    fixture.index(BASE, &[&root])?;
    let cited = fixture.hit(BASE, "work")?;
    assert_citation(&fixture, BASE, &cited)?;
    let widened = fixture.json(
        BASE,
        &["get", handle(&cited), "--context-lines", "1", "--json"],
    )?;
    assert_eq!(widened["start_line"], 1);
    assert!(text(&widened).contains("// prelude"));
    let assert_stale = || -> Result<()> {
        let output = fixture.output(
            BASE,
            &["get", handle(&cited), "--context-lines", "1", "--json"],
            "",
        )?;
        assert!(!output.status.success());
        let error: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(error["error"], "stale_source");
        assert_eq!(error["handle"], handle(&cited));
        assert_eq!(
            fixture.json(BASE, &["get", handle(&cited), "--json"])?["text"],
            cited["text"]
        );
        Ok(())
    };
    fs::write(&file, "fn different() {}\n")?;
    assert_stale()?;
    fs::remove_file(&file)?;
    assert_stale()?;
    fs::create_dir(&file)?;
    assert_stale()?;
    fs::remove_dir(&file)?;
    #[cfg(unix)]
    {
        // Even identical bytes outside the root cannot verify the working source.
        let outside = fixture.temp.path().join("outside.rs");
        fs::write(&outside, "// prelude\nfn work() {}\n// footer\n")?;
        std::os::unix::fs::symlink(&outside, &file)?;
        assert_stale()?;
        fs::remove_file(&file)?;
    }
    let oversized = vec![b'x'; (8 << 20) + 1];
    fs::write(&file, &oversized)?;
    // A matching indexed hash isolates the optional read limit from hash rejection.
    fixture.sql(&format!(
        "UPDATE files SET hash='{}'",
        blake3::hash(&oversized)
    ))?;
    assert_stale()?;
    fixture.sql("UPDATE base_passages SET text='replacement' WHERE symbol='work'")?;
    assert!(
        !fixture
            .output(BASE, &["get", handle(&cited), "--json"], "")?
            .status
            .success()
    );
    for invalid in ["", "1", "sem1-0-abcdef", "sem1-no-id-abcdef"] {
        assert!(
            !fixture
                .output(BASE, &["get", invalid, "--json"], "")?
                .status
                .success()
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn outline_orders_declarations_and_abstains_from_ambiguous_direct_test_links() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("project")?;
    let other = fixture.root("other")?;
    fs::write(
        root.join("work.rs"),
        "fn alpha() {}\nfn work() {}\nfn clash() {}\nfn clash() {}\n",
    )?;
    fs::write(
        root.join("work_test.rs"),
        "#[test]\nfn test_work() { work(); work(); }\n#[test]\nfn test_clash() { clash(); }\n",
    )?;
    fs::write(
        other.join("foreign_test.rs"),
        "fn work() {}\n#[test]\nfn foreign_work() { work(); }\n",
    )?;
    fixture.index(BASE, &[&root, &other])?;
    let search = fixture.json(
        BASE,
        &[
            "search",
            "work",
            "--root",
            root.to_str().unwrap(),
            "--mode",
            "lexical",
            "--json",
        ],
    )?;
    let cited = array(&search, "hits")
        .iter()
        .find(|hit| hit["symbol"] == "work")
        .unwrap();
    let result = fixture.json(BASE, &["outline", handle(&cited), "--json"])?;
    assert_eq!(result["resolution"], "syntactic_name");
    assert!(
        result["evidence"]
            .as_str()
            .unwrap()
            .contains("not type-resolved")
    );
    let declarations = array(&result, "declarations");
    assert_eq!(
        declarations
            .iter()
            .map(|d| d["symbol"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["alpha", "work", "clash", "clash"]
    );
    assert_eq!(array(&declarations[1], "tests").len(), 1);
    assert_eq!(declarations[1]["ambiguous_symbol"], false);
    assert_eq!(declarations[1]["ambiguous_definition_count"], 1);
    assert_eq!(declarations[1]["tests"][0]["symbol"], "test_work");
    for d in declarations {
        assert_citation(&fixture, BASE, d)?;
    }
    assert!(
        declarations
            .iter()
            .filter(|d| d["symbol"] == "clash")
            .all(|d| array(d, "tests").is_empty()
                && d["ambiguous_symbol"] == true
                && d["ambiguous_definition_count"] == 2)
    );
    fs::write(root.join("duplicate.rs"), "fn work() {}\n")?;
    fixture.index(BASE, &[&root])?;
    let result = fixture.json(BASE, &["outline", handle(&cited), "--json"])?;
    assert!(
        array(&result, "declarations")
            .iter()
            .filter(|d| d["symbol"] == "work")
            .all(|d| array(d, "tests").is_empty()
                && d["ambiguous_symbol"] == true
                && d["ambiguous_definition_count"] == 2)
    );
    let rendered = fixture.success(BASE, &["outline", handle(&cited)], "")?;
    assert!(rendered.contains("ambiguous across 2 definitions; run semlar impact"));
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn refs_return_exact_lines_grouped_by_source_kind_without_model_assets() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("project")?;
    fs::write(
        root.join("work.rs"),
        "fn work() {}\nfn worker() { work(); }\n",
    )?;
    fs::write(
        root.join("work_test.rs"),
        "#[test]\nfn test_work() { work(); }\n",
    )?;
    fs::write(root.join("guide.md"), "# Work\nCall work here.\n")?;
    fixture.index(BASE, &[&root])?;
    let mut command = fixture.command(BASE, &["refs", "work", "--json"]);
    let output = command
        .env("SEMLAR_MODEL_DIR", "/missing/semlar-test-assets")
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    for kind in ["code", "test", "note"] {
        assert!(
            !result["groups"][kind]["lines"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        for hit in result["groups"][kind]["lines"].as_array().unwrap() {
            let got = fixture.json(BASE, &["get", handle(hit), "--json"])?;
            assert_eq!(got["path"], hit["path"]);
            let line = hit["line"].as_u64().unwrap() as usize;
            let source = fs::read_to_string(hit["path"].as_str().unwrap())?;
            assert_eq!(hit["text"], source.lines().nth(line - 1).unwrap());
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL"]
fn refs_batch_boundaries_preserve_line_order_deduplication_and_group_limits() -> Result<()> {
    let fixture = Fixture::new()?;
    for (model, table) in [(BASE, "base_passages"), (CODE, "code_passages")] {
        // Adjacent excerpts overlap one source line, including at each batch
        // boundary. Substring-only rows sort first and must not create groups.
        fixture.sql(&format!(
            "INSERT INTO {table} (path,root,symbol,kind,start_line,end_line,text,content_hash,signature,identifiers,declaration_line)
             SELECT '/project/file.rs','/project','',kind,n,n+1,E'needle\\nneedle\\n','','','',0
             FROM generate_series(1,300) n CROSS JOIN (VALUES ('code'),('note'),('test'),('zz-custom')) kinds(kind);
             INSERT INTO {table} (path,root,symbol,kind,start_line,end_line,text,content_hash,signature,identifiers,declaration_line)
             VALUES ('/project/a.rs','/project','','other',1,1,'needle_suffix','','','',0)"
        ))?;
        let all = fixture.json(model, &["refs", "needle", "--limit", "1000", "--json"])?;
        assert_eq!(all["groups"].as_object().unwrap().len(), 4);
        for kind in ["code", "note", "test", "zz-custom"] {
            let group = &all["groups"][kind];
            assert_eq!(group["truncated"], false);
            let lines = array(group, "lines");
            assert_eq!(lines.len(), 301);
            for (offset, line) in lines.iter().enumerate() {
                assert_eq!(line["line"], offset + 1);
                assert_eq!(line["path"], "/project/file.rs");
                assert_eq!(line["text"], "needle");
            }
        }
        let limited = fixture.json(model, &["refs", "needle", "--limit", "130", "--json"])?;
        for kind in ["code", "note", "test", "zz-custom"] {
            assert_eq!(limited["groups"][kind]["truncated"], true);
            assert_eq!(
                array(&limited["groups"][kind], "lines"),
                &array(&all["groups"][kind], "lines")[..130]
            );
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn outline_distinguishes_text_only_formats_from_empty_supported_code() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("project")?;
    fs::write(root.join("work.py"), "def python_marker(): pass\n")?;
    fs::write(root.join("work.swift"), "func swift_marker() {}\n")?;
    fs::write(
        root.join("empty.rs"),
        "// rust_marker has no declarations\n",
    )?;
    fs::write(root.join("guide.md"), "# heading_marker\n")?;
    fixture.index(BASE, &[&root])?;
    for (query, capability, limited) in [
        ("python_marker", "code_declarations", false),
        ("swift_marker", "text_only", true),
        ("rust_marker", "code_declarations", false),
        ("heading_marker", "markdown_headings", true),
    ] {
        let hits = fixture.json(BASE, &["search", query, "--mode", "lexical", "--json"])?;
        let hit = &array(&hits, "hits")[0];
        assert_citation(&fixture, BASE, hit)?;
        let outline = fixture.json(BASE, &["outline", handle(hit), "--json"])?;
        assert_eq!(outline["capability"], capability);
        assert_eq!(
            array(&outline, "declarations").is_empty(),
            query != "python_marker"
        );
        assert_eq!(outline["limitation"].is_string(), limited);
        let output = fixture.success(BASE, &["outline", handle(hit)], "")?;
        if limited {
            assert!(output.contains(outline["limitation"].as_str().unwrap()));
        } else {
            assert!(!output.contains("unavailable"));
        }
    }
    Ok(())
}
