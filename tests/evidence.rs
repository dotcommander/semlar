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
    fs::write(&file, "fn different() {}\n")?;
    assert_eq!(
        fixture.json(BASE, &["get", handle(&cited), "--json"])?["text"],
        cited["text"]
    );
    assert!(
        !fixture
            .output(
                BASE,
                &["get", handle(&cited), "--context-lines", "1", "--json"],
                ""
            )?
            .status
            .success()
    );
    fs::remove_file(&file)?;
    assert_eq!(
        fixture.json(BASE, &["get", handle(&cited), "--json"])?["text"],
        cited["text"]
    );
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
        "#[test]\nfn foreign_work() { work(); }\n",
    )?;
    fixture.index(BASE, &[&root, &other])?;
    let cited = fixture.hit(BASE, "work")?;
    let result = fixture.json(BASE, &["outline", handle(&cited), "--json"])?;
    let declarations = array(&result, "declarations");
    assert_eq!(
        declarations
            .iter()
            .map(|d| d["symbol"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["alpha", "work", "clash", "clash"]
    );
    assert_eq!(array(&declarations[1], "tests").len(), 1);
    assert_eq!(declarations[1]["tests"][0]["symbol"], "test_work");
    for d in declarations {
        assert_citation(&fixture, BASE, d)?;
    }
    assert!(
        declarations
            .iter()
            .filter(|d| d["symbol"] == "clash")
            .all(|d| array(d, "tests").is_empty())
    );
    fs::write(root.join("duplicate.rs"), "fn work() {}\n")?;
    fixture.index(BASE, &[&root])?;
    let result = fixture.json(BASE, &["outline", handle(&cited), "--json"])?;
    assert!(
        array(&result, "declarations")
            .iter()
            .filter(|d| d["symbol"] == "work")
            .all(|d| array(d, "tests").is_empty())
    );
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
