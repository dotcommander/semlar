mod common;

use anyhow::Result;
use common::*;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

const SOURCE: &str = include_str!("../fixtures/call-sites.ts");

fn calls(fixture: &Fixture, name: &str, root: &Path) -> Result<Value> {
    fixture.json(
        BASE,
        &[
            "trace",
            "--call",
            name,
            "--root",
            root.to_str().unwrap(),
            "--json",
        ],
    )
}

fn verify(fixture: &Fixture, hit: &Value, source: &str) -> Result<()> {
    let start = hit["start_byte"].as_u64().unwrap() as usize;
    let end = hit["end_byte"].as_u64().unwrap() as usize;
    assert_eq!(hit["target"], &source[start..end]);
    assert_eq!(
        hit["source_sha256"],
        Sha256::digest(source)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let mut cursor = start;
    let mut resolved = String::new();
    for passage in array(hit, "passages") {
        let citation = fixture.json(BASE, &["get", handle(passage), "--json"])?;
        assert_eq!(citation["path"], hit["path"]);
        assert_eq!(citation["root"], hit["root"]);
        let lo = passage["start_byte"].as_u64().unwrap() as usize;
        let hi = passage["end_byte"].as_u64().unwrap() as usize;
        assert!(lo <= cursor && cursor < hi && cursor < end);
        let excerpt = text(&citation);
        assert_eq!(excerpt, &source[lo..hi]);
        let next = end.min(hi);
        resolved.push_str(&excerpt[cursor - lo..next - lo]);
        cursor = next;
    }
    assert_eq!(cursor, end);
    assert_eq!(hit["target"], resolved);
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned base model"]
fn two_receivers_cite_exact_bytes_and_survive_working_file_removal() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("checkout")?;
    let path = root.join("deliver.ts");
    fs::write(&path, SOURCE)?;
    fixture.index(BASE, &[&root])?;
    let bare = calls(&fixture, "dispatchJob", &root)?;
    assert_eq!(bare["resolution"], "syntactic_name");
    assert_eq!(bare["match_kind"], "terminal_name");
    assert!(
        bare["evidence"]
            .as_str()
            .unwrap()
            .contains("not type-resolved")
    );
    assert_eq!(array(&bare, "hits").len(), 2);
    for (i, target) in ["queue.dispatchJob", "worker.dispatchJob"]
        .iter()
        .enumerate()
    {
        let qualified = calls(&fixture, target, &root)?;
        assert_eq!(qualified["resolution"], "syntactic_name");
        assert_eq!(qualified["match_kind"], "qualified_target");
        assert_eq!(array(&qualified, "hits"), &[bare["hits"][i].clone()]);
        let hit = &qualified["hits"][0];
        assert_eq!(hit["target"], *target);
        assert_eq!(hit["declaration"]["name"], "deliver");
        assert_eq!(hit["start_byte"], SOURCE.find(target).unwrap());
        verify(&fixture, hit, SOURCE)?;
    }
    let empty = calls(&fixture, "DispatchJob", &root)?;
    assert!(array(&empty, "hits").is_empty());
    assert_eq!(empty["resolution"], "syntactic_name");
    assert_eq!(empty["match_kind"], "terminal_name");
    let rendered = fixture.success(
        BASE,
        &["trace", "--call", "queue.dispatchJob"],
        "irrelevant stdin",
    )?;
    assert!(rendered.contains("queue.dispatchJob in deliver"));
    let conflict = fixture.output(BASE, &["trace", "diagnostic", "--call", "dispatchJob"], "")?;
    assert!(!conflict.status.success());

    // The written target starts four bytes before the 4 KiB passage boundary.
    let head = "function outer() { function inner() { /*雪";
    let spaced = format!(
        "{head}{}*/queue.dispatchJob(); }} }}\n",
        "x".repeat(4092 - head.len() - 2)
    );
    for source in [spaced.clone(), format!("/* café */{spaced}")] {
        fs::write(&path, &source)?;
        fixture.index(BASE, &[&root])?;
        let result = calls(&fixture, "queue.dispatchJob", &root)?;
        let hit = &result["hits"][0];
        assert_eq!(hit["declaration"]["name"], "inner");
        if source == spaced {
            assert!(array(hit, "passages").len() > 1);
        }
        assert_eq!(hit["start_byte"], source.find("queue.dispatchJob").unwrap());
        verify(&fixture, hit, &source)?;
        fs::remove_file(&path)?;
        let removed = calls(&fixture, "queue.dispatchJob", &root)?;
        assert_eq!(removed, result);
        verify(&fixture, &removed["hits"][0], &source)?;
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned base model"]
fn ordering_root_scope_and_limit_apply_to_occurrences() -> Result<()> {
    let fixture = Fixture::new()?;
    let a = fixture.root("a")?;
    let z = fixture.root("z")?;
    for root in [&z, &a] {
        fs::write(root.join("same.ts"), SOURCE)?;
    }
    fixture.index(BASE, &[&z, &a])?;
    let result = fixture.json(BASE, &["trace", "--call", "dispatchJob", "--json"])?;
    assert_eq!(result["truncated"], true);
    assert_eq!(array(&result, "hits").len(), 3);
    assert_eq!(result["hits"][0]["root"], a.to_str().unwrap());
    assert_eq!(result["hits"][1]["root"], a.to_str().unwrap());
    assert_eq!(result["hits"][2]["root"], z.to_str().unwrap());
    assert_eq!(result["hits"][1]["target"], "worker.dispatchJob");
    let scoped = calls(&fixture, "dispatchJob", &z)?;
    assert_eq!(array(&scoped, "hits").len(), 2);
    assert_eq!(scoped["truncated"], false);
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned base model"]
fn retained_passages_track_shifted_offsets_and_grouped_go_types() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("edits")?;
    let path = root.join("edits.ts");
    let go = "package p\ntype (\n A [len(\"x\")]byte\n B [len(\"xy\")]byte\n)\n";
    fs::write(root.join("types.go"), go)?;
    let source = "let label='é'; function stable() { const f = queue.run(); }";
    let shifted = source.replace("é", "résumé");
    let mut first_handle = String::new();
    for (i, source) in [source, shifted.as_str()].into_iter().enumerate() {
        fs::write(&path, source)?;
        fixture.index(BASE, &[&root])?;
        let result = calls(&fixture, "run", &root)?;
        let hit = &result["hits"][0];
        verify(&fixture, hit, source)?;
        assert_eq!(hit["start_byte"], source.find("queue.run").unwrap());
        let cited = handle(&hit["passages"][0]);
        if i == 0 {
            first_handle = cited.to_owned();
        } else {
            assert_eq!(cited, first_handle);
        }
    }
    let types = calls(&fixture, "len", &root)?;
    assert_eq!(array(&types, "hits").len(), 2);
    for (hit, typ) in array(&types, "hits")
        .iter()
        .zip(["A [len(\"x\")]byte", "B [len(\"xy\")]byte"])
    {
        verify(&fixture, hit, go)?;
        let decl = &hit["declaration"];
        let lo = decl["start_byte"].as_u64().unwrap() as usize;
        let hi = decl["end_byte"].as_u64().unwrap() as usize;
        assert_eq!(&go[lo..hi], typ);
        assert_eq!(decl["name"], &typ[..1]);
    }
    let spaced = format!(
        "function spaced() {{ queue\n{}.dispatchJob(); }}",
        " ".repeat(12_000)
    );
    fs::write(&path, &spaced)?;
    fixture.index(BASE, &[&root])?;
    let result = calls(&fixture, "dispatchJob", &root)?;
    let hit = &result["hits"][0];
    assert!(array(hit, "passages").len() >= 3);
    verify(&fixture, hit, &spaced)?;
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned base model"]
fn structural_grammars_resolve_written_targets_through_the_cli() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("languages")?;
    let files = [
        (
            "a.go",
            "package p\nfunc deliver(){ queue.run() }",
            "queue.run",
        ),
        ("a.js", "function deliver(){ queue.run() }", "queue.run"),
        (
            "a.php",
            "<?php function deliver(){ $queue->run(); }",
            "$queue->run",
        ),
        ("a.rs", "fn deliver(){ queue.run(); }", "queue.run"),
        ("a.ts", "function deliver(){ queue.run() }", "queue.run"),
        (
            "a.tsx",
            "const deliver = () => { queue.run(); return <div/>; }",
            "queue.run",
        ),
    ];
    for (file, source, _) in files {
        fs::write(root.join(file), source)?;
    }
    fixture.index(BASE, &[&root])?;
    let result = fixture.json(
        BASE,
        &[
            "trace",
            "--call",
            "run",
            "--root",
            root.to_str().unwrap(),
            "--limit",
            "10",
            "--json",
        ],
    )?;
    assert_eq!(array(&result, "hits").len(), files.len());
    for (hit, (file, source, target)) in array(&result, "hits").iter().zip(files) {
        assert_eq!(hit["path"], root.join(file).to_str().unwrap());
        assert_eq!(hit["target"], target);
        assert_eq!(hit["declaration"]["name"], "deliver");
        verify(&fixture, hit, source)?;
    }
    let php = calls(&fixture, "$queue->run", &root)?;
    assert_eq!(php["match_kind"], "qualified_target");
    assert_eq!(array(&php, "hits").len(), 1);
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned base model"]
fn scoped_call_targets_report_qualified_matching() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("qualified")?;
    let source = "fn deliver() { queue::run(); other::run(); }\n";
    fs::write(root.join("deliver.rs"), source)?;
    fixture.index(BASE, &[&root])?;
    let bare = calls(&fixture, "run", &root)?;
    assert_eq!(bare["resolution"], "syntactic_name");
    assert_eq!(bare["match_kind"], "terminal_name");
    assert_eq!(array(&bare, "hits").len(), 2);
    let qualified = calls(&fixture, "queue::run", &root)?;
    assert_eq!(qualified["match_kind"], "qualified_target");
    assert_eq!(array(&qualified, "hits").len(), 1);
    verify(&fixture, &qualified["hits"][0], source)?;
    Ok(())
}
