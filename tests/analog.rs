mod common;
use anyhow::Result;
use common::*;
use std::fs;

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn counterparts_use_chosen_root_and_valid_citations_with_direct_test_evidence() -> Result<()> {
    let fixture = Fixture::new()?;
    let source = fixture.root("source")?;
    let target = fixture.root("target")?;
    let foreign = fixture.root("foreign")?;
    fs::write(source.join("load.rs"), "fn load() { read_record(); }\n")?;
    fs::write(target.join("fetch.rs"), "fn fetch() { read_record(); }\n")?;
    fs::write(
        target.join("fetch_test.rs"),
        "#[test]\nfn test_fetch() { fetch(); }\n",
    )?;
    fs::write(foreign.join("load.rs"), "fn load() { read_record(); }\n")?;
    fixture.index(BASE, &[&source, &target, &foreign])?;
    let cited = fixture.hit(BASE, "load")?;
    let result = fixture.json(
        BASE,
        &[
            "analog",
            handle(&cited),
            "--root",
            target.to_str().unwrap(),
            "--json",
        ],
    )?;
    assert!(!array(&result, "matches").is_empty());
    for hit in array(&result, "matches") {
        let evidence = &hit["target"]["evidence"];
        assert_eq!(evidence["root"], target.to_str().unwrap());
        assert_citation(&fixture, BASE, evidence)?;
    }
    let counterpart = array(&result, "matches")
        .iter()
        .find(|m| m["target"]["evidence"]["symbol"] == "fetch")
        .unwrap();
    assert_eq!(counterpart["target"]["tests"][0]["symbol"], "test_fetch");
    fs::write(
        target.join("duplicate.rs"),
        "fn fetch() { read_record(); }\n",
    )?;
    fixture.index(BASE, &[&target])?;
    let result = fixture.json(
        BASE,
        &[
            "analog",
            handle(&cited),
            "--root",
            target.to_str().unwrap(),
            "--json",
        ],
    )?;
    assert!(
        array(&result, "matches")
            .iter()
            .filter(|m| m["target"]["evidence"]["symbol"] == "fetch")
            .all(|m| array(&m["target"], "tests").is_empty())
    );
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn analog_rejects_bad_handles_same_or_unknown_roots_and_invalid_limits() -> Result<()> {
    let fixture = Fixture::new()?;
    let source = fixture.root("source")?;
    let empty = fixture.root("empty")?;
    fs::write(source.join("load.rs"), "fn load() { read_record(); }\n")?;
    fixture.index(BASE, &[&source, &empty])?;
    let cited = fixture.hit(BASE, "load")?;
    let result = fixture.json(
        BASE,
        &[
            "analog",
            handle(&cited),
            "--root",
            empty.to_str().unwrap(),
            "--json",
        ],
    )?;
    assert!(array(&result, "matches").is_empty());
    for root in [source.as_path(), fixture.temp.path()] {
        assert!(
            !fixture
                .output(
                    BASE,
                    &[
                        "analog",
                        handle(&cited),
                        "--root",
                        root.to_str().unwrap(),
                        "--json"
                    ],
                    ""
                )?
                .status
                .success()
        );
    }
    for limit in ["0", "101"] {
        assert!(
            !fixture
                .output(
                    BASE,
                    &[
                        "analog",
                        handle(&cited),
                        "--root",
                        empty.to_str().unwrap(),
                        "--limit",
                        limit,
                        "--json"
                    ],
                    ""
                )?
                .status
                .success()
        );
    }
    assert!(
        !fixture
            .output(
                BASE,
                &[
                    "analog",
                    "invalid",
                    "--root",
                    empty.to_str().unwrap(),
                    "--json"
                ],
                ""
            )?
            .status
            .success()
    );
    Ok(())
}
