use anyhow::Result;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};

fn search(root: &Path, stream: &str, args: &[&str]) -> Result<Output> {
    search_format(root, stream, args, true)
}

fn search_format(root: &Path, stream: &str, args: &[&str], json: bool) -> Result<Output> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_semlar"))
        .current_dir(root)
        .env("DATABASE_URL", "postgres:///unavailable_rg_search_fixture")
        .args([
            "search",
            "which failed scrapes consume credits",
            "--rg-json",
            "-",
        ])
        .args(json.then_some("--json"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child.stdin.take().unwrap().write_all(stream.as_bytes())?;
    Ok(child.wait_with_output()?)
}

fn record(path: &str, line: usize, offset: usize, text: &str) -> String {
    json!({"type":"match","data":{"path":{"text":path},"line_number":line,"absolute_offset":offset,"lines":{"text":text}}}).to_string() + "\n"
}

#[test]
fn only_verified_supplied_blocks_become_worktree_hits() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path();
    let a = "// résumé\r\n";
    let b = "if failed_scrapes_consume_credits { shouldBill(); }\r\n";
    let c = "log(shouldBill);\r\n";
    fs::write(root.join("billing.rs"), format!("{a}{b}\r\n{c}"))?;
    fs::write(
        root.join("omitted.rs"),
        "which failed scrapes consume credits",
    )?;
    let context = record("./billing.rs", 1, 0, a).replace("\"match\"", "\"context\"");
    let decision = record("billing.rs", 2, a.len(), b);
    let log = record("billing.rs", 4, a.len() + b.len() + 2, c);
    let stream = format!(
        "{}{log}{context}{decision}{decision}",
        "{\"type\":\"begin\",\"data\":{}}\n"
    );
    let result = search(root, &stream, &["--mode", "lexical", "--explain"])?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let output: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(output["source"], "worktree");
    let hits = output["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2);
    let first = &hits[0];
    assert_eq!(first["path"], "billing.rs");
    assert_eq!(
        first["source_sha256"],
        "a040c13dbaacc7f7e2a7c7d1da7c50f63797c916dcda7c3053ea81e2cc51b7b7"
    );
    assert_eq!(first["start_line"], 1);
    assert_eq!(first["end_line"], 2);
    assert_eq!(first["start_byte"], 0);
    assert_eq!(first["end_byte"], a.len() + b.len());
    assert_eq!(first["text"], format!("{a}{b}"));
    assert!(first.get("handle").is_none());
    for invalid in [
        record("billing.rs", 3, a.len(), b),
        record("billing.rs", 2, 1, b),
        "{bad json".into(),
    ] {
        let result = search(root, &(log.clone() + &invalid), &["--mode", "lexical"])?;
        assert!(!result.status.success() && result.stdout.is_empty());
    }
    fs::write(root.join("billing.rs"), format!("{a}// changed\r\n"))?;
    let stale = search(root, &decision, &["--mode", "lexical"])?;
    assert!(!stale.status.success() && stale.stdout.is_empty());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("stale"));
    Ok(())
}

#[test]
fn enforced_admission_and_empty_input() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("root");
    fs::create_dir(&root)?;
    fs::write(root.join(".ignore"), "ignored.rs\n")?;
    fs::write(temp.path().join("outside.rs"), "abc")?;
    let mut paths = vec![
        ".secret.rs",
        "ignored.rs",
        "vendor/file.rs",
        "../outside.rs",
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(temp.path().join("outside.rs"), root.join("link.rs"))?;
        paths.push("link.rs");
    }
    fs::create_dir(root.join("vendor"))?;
    for name in [".secret.rs", "ignored.rs", "vendor/file.rs"] {
        fs::write(root.join(name), "abc")?;
    }
    for path in paths {
        let output = search(&root, &record(path, 1, 0, "abc"), &["--mode", "lexical"])?;
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{path}"
        );
    }
    let empty = search(&root, "", &[])?;
    assert!(empty.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&empty.stdout)?["hits"],
        json!([])
    );
    Ok(())
}

fn event(path: &str, source: &str, start: usize, end: usize, kind: &str) -> String {
    let lines: Vec<_> = source.split_inclusive('\n').collect();
    let offset: usize = lines[..start - 1].iter().map(|s| s.len()).sum();
    record(path, start, offset, &lines[start - 1..end].concat())
        .replace("\"type\":\"match\"", &format!("\"type\":\"{kind}\""))
}

const FUNCTION_ARGS: &[&str] = &["--function-context", "--mode", "lexical"];

fn hits(output: Output) -> Result<Vec<Value>> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    Ok(reply["hits"].as_array().unwrap().clone())
}

#[test]
fn function_hits_keep_original_lines_and_distinct_adjacent_and_nested_owners() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = "// café\r\nfn outer() {\r\n    hit();\r\n    fn nested() {\r\n        hit(); // é\r\n    }\r\n    hit();\r\n}\r\nfn next() {\r\n    hit();\r\n}\r\nfn context_only() {}";
    fs::write(dir.path().join("case.rs"), source)?;
    let mut stream = String::new();
    for (start, end) in [(10, 10), (7, 7), (3, 3), (5, 5), (3, 3), (3, 5)] {
        stream += &event("case.rs", source, start, end, "match");
    }
    for line in [2, 6, 8, 9, 11, 12] {
        stream += &event("case.rs", source, line, line, "context");
    }
    let rows = hits(search(dir.path(), &stream, FUNCTION_ARGS)?)?;
    assert_eq!(rows.len(), 3);
    let lines: Vec<_> = source.split_inclusive('\n').collect();
    let digest = "db93fb434620ffb4ef957ec8e0d6e7e53b0c896528caa29acefaaf4e00ecdb3f";
    for (row, (start, end, matched)) in rows.iter().zip([
        (2, 8, vec![(3, 3), (3, 5), (7, 7)]),
        (4, 6, vec![(5, 5)]),
        (9, 11, vec![(10, 10)]),
    ]) {
        let start_byte: usize = lines[..start - 1].iter().map(|s| s.len()).sum();
        let text = lines[start - 1..end].concat();
        assert_eq!(row["text"], text);
        assert_eq!(row["source_sha256"], digest);
        assert_eq!(row["start_byte"], start_byte);
        assert_eq!(row["end_byte"], start_byte + text.len());
        assert_eq!(row["start_line"], start);
        assert_eq!(row["end_line"], end);
        let matched: Vec<_> = matched
            .into_iter()
            .map(|(s, e)| json!({"start_line":s,"end_line":e}))
            .collect();
        assert_eq!(row["matched_lines"], json!(matched));
    }
    let output = search_format(dir.path(), &stream, FUNCTION_ARGS, false)?;
    assert!(output.status.success());
    assert!(
        String::from_utf8(output.stdout)?.contains("case.rs:2-8 [worktree]  matched 3, 3-5, 7")
    );
    let limited = hits(search(
        dir.path(),
        &stream,
        &["--function-context", "--mode", "lexical", "--limit", "1"],
    )?)?;
    assert_eq!(limited, rows[..1]);
    let stale =
        stream + &record("case.rs", 1, 0, "// stale\r\n").replace("\"match\"", "\"context\"");
    let output = search(dir.path(), &stale, FUNCTION_ARGS)?;
    assert!(!output.status.success() && output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("stale"));
    Ok(())
}

#[test]
fn function_context_cap_counts_full_utf8_lines_and_preserves_fallback_windows() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for length in [2047, 2048, 2049] {
        let template = "  fn f() {\r\n    // éPAD\r\n    hit();\r\n    // context\r\n  }\r\n";
        let source = template.replace("PAD", &"x".repeat(length - (template.len() - 3)));
        assert_eq!(source.len(), length);
        fs::write(dir.path().join("case.rs"), &source)?;
        let stream =
            event("case.rs", &source, 3, 3, "match") + &event("case.rs", &source, 4, 4, "context");
        let rows = hits(search(dir.path(), &stream, FUNCTION_ARGS)?)?;
        assert_eq!(rows.len(), 1);
        let expected = if length <= 2048 {
            &source
        } else {
            "    hit();\r\n    // context\r\n"
        };
        assert_eq!(rows[0]["text"], expected);
        let start = source.find(expected).unwrap();
        assert_eq!(rows[0]["start_byte"], start);
        assert_eq!(rows[0]["end_byte"], start + expected.len());
        assert_eq!(
            rows[0]["matched_lines"],
            json!([{"start_line":3,"end_line":3}])
        );
    }
    for path in ["case.rs", "case.txt"] {
        let source = "// context\nconst HIT: u8 = 1;\n\nfn f() {\n    hit();\n}";
        fs::write(dir.path().join(path), source)?;
        let stream = event(path, source, 1, 1, "context")
            + &event(path, source, 2, 2, "match")
            + &event(path, source, 5, 5, "match");
        let rows = hits(search(dir.path(), &stream, FUNCTION_ARGS)?)?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["text"], "// context\nconst HIT: u8 = 1;\n");
        assert_eq!(
            rows[1]["text"],
            if path == "case.rs" {
                "fn f() {\n    hit();\n}"
            } else {
                "    hit();\n"
            }
        );
        let context_only = event(path, source, 5, 5, "context");
        assert!(hits(search(dir.path(), &context_only, FUNCTION_ARGS)?)?.is_empty());
    }
    Ok(())
}

#[test]
fn function_context_requires_rg_json() -> Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_semlar"))
        .args(["search", "x", "--function-context"])
        .output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--rg-json"));
    Ok(())
}

#[test]
fn a_declaration_hit_returns_a_bounded_whole_line_prefix_with_its_body() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = format!(
        "// π\r\n  fn allocate_ticket() {{\r\n    reserve_sequence();\r\n    // {}\r\n  }}\r\n",
        "é".repeat(1100)
    );
    fs::write(dir.path().join("allocation.rs"), &source)?;
    let stream = event("allocation.rs", &source, 2, 2, "match");
    let rows = hits(search(dir.path(), &stream, FUNCTION_ARGS)?)?;
    let expected = "  fn allocate_ticket() {\r\n    reserve_sequence();\r\n";
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["text"], expected);
    assert_eq!(rows[0]["start_byte"], "// π\r\n".len());
    assert_eq!(rows[0]["end_byte"], "// π\r\n".len() + expected.len());
    assert_eq!(rows[0]["end_line"], 3);
    assert_eq!(
        rows[0]["matched_lines"],
        json!([{"start_line":2,"end_line":2}])
    );
    // A multiline match extending beyond the prefix must survive intact.
    let stream = event("allocation.rs", &source, 2, 4, "match");
    let rows = hits(search(dir.path(), &stream, FUNCTION_ARGS)?)?;
    assert_eq!(
        rows[0]["text"],
        source
            .split_inclusive('\n')
            .skip(1)
            .take(3)
            .collect::<String>()
    );
    Ok(())
}

#[test]
fn a_matching_definition_outranks_an_incidental_formatting_caller() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let caller =
        "fn print_receipt() {\n    display(charge(), \"failed scrapes consume credits\");\n}\n";
    let definition = "fn charge() {\n    if failed_scrapes_consume_credits() {\n        account.debit();\n    }\n}\n";
    for (path, source) in [("a.rs", caller), ("z.rs", definition)] {
        fs::write(dir.path().join(path), source)?;
    }
    let stream = event("a.rs", caller, 2, 2, "match") + &event("z.rs", definition, 1, 1, "match");
    let rows = hits(search(dir.path(), &stream, FUNCTION_ARGS)?)?;
    assert_eq!(rows[0]["path"], "z.rs");
    assert_eq!(rows[0]["text"], definition);
    Ok(())
}
