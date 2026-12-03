mod common;

use anyhow::Result;
use common::*;
use serde_json::Value;
use std::{fs, path::Path};

fn trace(fixture: &Fixture, diagnostic: &str, root: Option<&Path>) -> Result<Value> {
    let mut args = vec!["trace", "--limit", "1", "--json"];
    if let Some(root) = root {
        args.extend(["--root", root.to_str().unwrap()]);
    }
    Ok(serde_json::from_str(
        &fixture.success(BASE, &args, diagnostic)?,
    )?)
}

#[test]
#[ignore = "requires PostgreSQL and pinned base model assets"]
fn roots_scope_locations_messages_and_reference_limits_even_offline() -> Result<()> {
    let fixture = Fixture::new()?;
    let a = fixture.root("a")?;
    let b = fixture.root("b")?;
    for root in [&a, &b] {
        fs::create_dir(root.join("src"))?;
        fs::write(
            root.join("src/main.rs"),
            "fn open() {\n    panic!(\"cache generation mismatch\");\n}\n",
        )?;
    }
    // More references in the first root must not consume the second root's limit.
    fs::write(a.join("extra.rs"), "fn another() { needle(); }\n")?;
    fs::write(a.join("more.rs"), "fn more() { needle(); }\n")?;
    fs::write(b.join("reference.rs"), "fn one() { needle(); }\n")?;
    fs::write(b.join("worker.py"), "def work():\n    return 1\n")?;
    fixture.index(BASE, &[&a, &b])?;
    let python = trace(&fixture, "worker.py:2", Some(&b))?;
    let hit = &python["hits"][0];
    assert_eq!(hit["line"], 2);
    assert_citation(&fixture, BASE, hit)?;
    assert!(array(&trace(&fixture, "src/main.rs:2", None)?, "hits").is_empty());

    for root in [&a, &b] {
        for input in ["src/main.rs:2", "cache generation mismatch"] {
            let result = trace(&fixture, input, Some(root))?;
            let hits = array(&result, "hits");
            assert_eq!(hits.len(), 1, "{result}");
            assert_eq!(hits[0]["path"], root.join("src/main.rs").to_str().unwrap());
            assert_eq!(result["truncated"], false);
            assert_citation(&fixture, BASE, &hits[0])?;
        }
    }

    let references = fixture.json(
        BASE,
        &[
            "refs",
            "needle",
            "--root",
            b.to_str().unwrap(),
            "--limit",
            "1",
            "--json",
        ],
    )?;
    let code = &references["groups"]["code"];
    assert_eq!(array(code, "lines").len(), 1);
    assert_eq!(code["truncated"], false);
    assert_eq!(
        code["lines"][0]["path"],
        b.join("reference.rs").to_str().unwrap()
    );
    let limited = fixture.json(
        BASE,
        &[
            "refs",
            "needle",
            "--root",
            a.to_str().unwrap(),
            "--limit",
            "1",
            "--json",
        ],
    )?;
    assert_eq!(limited["groups"]["code"]["truncated"], true);

    fs::remove_dir_all(&b)?;
    assert_eq!(
        trace(&fixture, "src/main.rs:2", Some(&b))?["hits"][0]["path"],
        b.join("src/main.rs").to_str().unwrap()
    );
    let offline = fixture.json(
        BASE,
        &[
            "refs",
            "needle",
            "--root",
            b.to_str().unwrap(),
            "--limit",
            "1",
            "--json",
        ],
    )?;
    assert_eq!(references, offline);
    assert!(
        !fixture
            .output(
                BASE,
                &[
                    "refs",
                    "needle",
                    "--root",
                    "/missing/unregistered-root",
                    "--json"
                ],
                "",
            )?
            .status
            .success()
    );
    Ok(())
}
