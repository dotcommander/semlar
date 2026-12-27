mod common;

use anyhow::{Result, ensure};
use common::*;
use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

fn offline_find(root: &Path, pattern: &str) -> Result<std::process::Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_semlar"))
        .current_dir(root)
        .args(["find", pattern])
        .env("DATABASE_URL", "postgres://127.0.0.1:1/unavailable")
        .env("SEMLAR_MODEL_DIR", root.join("missing-model"))
        .output()?)
}

#[test]
fn offline_find_admits_configuration_and_skips_noise_and_large_data() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path();
    for name in [
        "settings.toml",
        "settings.yaml",
        "data.json",
        "schema.sql",
        "api.proto",
        "Dockerfile",
        "Makefile",
    ] {
        fs::write(
            root.join(name),
            format!("coverage_{}\n", name.replace('.', "_")),
        )?;
        let output = offline_find(root, &format!("coverage_{}", name.replace('.', "_")))?;
        ensure!(output.status.success(), "{:?}", output);
        assert!(String::from_utf8(output.stdout)?.starts_with(&format!("{name}:")));
    }
    for name in [
        "package-lock.json",
        "pnpm-lock.yaml",
        "bundle.min.js",
        "bundle.js.map",
    ] {
        fs::write(root.join(name), "noise_marker\n")?;
    }
    for (name, size) in [("at_cap.json", 262_144), ("over_cap.json", 262_145)] {
        let mut text = format!("{name} boundary_marker\n");
        text.push_str(&" ".repeat(size - text.len()));
        fs::write(root.join(name), text)?;
    }
    assert_eq!(offline_find(root, "noise_marker")?.stdout, b"No matches.\n");
    let at_cap = offline_find(root, "at_cap.json")?;
    ensure!(at_cap.status.success(), "{:?}", at_cap);
    assert!(String::from_utf8(at_cap.stdout)?.starts_with("at_cap.json:"));
    assert_eq!(
        offline_find(root, "over_cap.json")?.stdout,
        b"No matches.\n"
    );
    Ok(())
}

#[test]
fn offline_find_expands_functions_across_supported_languages() -> Result<()> {
    for (path, source) in [
        (
            "a.go",
            "package a\nfunc deliver() {\n    first()\n    marker()\n    last()\n}\n",
        ),
        (
            "a.ts",
            "const deliver = () => {\n    first();\n    marker();\n    last();\n};\n",
        ),
        (
            "a.js",
            "function deliver() {\n    first();\n    marker();\n    last();\n}\n",
        ),
        (
            "a.php",
            "<?php\nfunction deliver() {\n    first();\n    marker();\n    last();\n}\n",
        ),
        (
            "a.py",
            "@decorator\ndef deliver():\n    first()\n    marker()\n    last()\n",
        ),
    ] {
        let fixture = tempfile::tempdir()?;
        fs::write(fixture.path().join(path), source)?;
        let output = offline_find(fixture.path(), "marker")?;
        ensure!(output.status.success(), "{path}: {:?}", output);
        let result = String::from_utf8(output.stdout)?;
        assert!(result.contains("deliver"), "{path}: {result}");
        assert!(
            result.contains("first()") && result.contains("last()"),
            "{path}: {result}"
        );
        if path.ends_with(".py") {
            assert!(result.contains("@decorator"));
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned base model"]
fn python_decorated_ranges_refresh_unchanged_v5_files() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("python-decorated")?;
    let mut source = String::new();
    let mut expected = Vec::new();
    for (symbol, declaration, adjacent, class) in [
        ("attached_function", "def attached_function():", true, false),
        (
            "separated_function",
            "def separated_function():",
            false,
            false,
        ),
        ("AttachedClass", "class AttachedClass:", true, true),
        ("SeparatedClass", "class SeparatedClass:", false, true),
    ] {
        let prefix = "# documentation café\n";
        let base = source.len();
        source.push_str(prefix);
        if !adjacent {
            source.push('\n');
        }
        let decorator = source.len();
        source.push_str("@trace\n# inside wrapper\n");
        source.push_str(declaration);
        source.push_str("\n    ");
        let body = source.len();
        source.push_str("pass\n\n");
        let start = if adjacent { base } else { decorator };
        let end = if class { body } else { body + "pass".len() };
        expected.push((symbol, start, end));
    }
    for extension in ["py", "pyi"] {
        fs::write(root.join(format!("queue.{extension}")), &source)?;
    }
    fixture.index(BASE, &[&root])?;
    let hashes = fixture.sql("SELECT path || ':' || hash FROM files ORDER BY path")?;
    for refresh in [false, true] {
        if refresh {
            // Keep the source hash unchanged while simulating a v5 index with
            // incorrect persisted ranges. Only version invalidation repairs it.
            fixture.sql("UPDATE meta SET value='passages-v5' WHERE key='chunk_version'; UPDATE roots SET chunker_version='passages-v5'; UPDATE base_passages SET start_byte=0,end_byte=0;")?;
            let stats = fixture.index(BASE, &[&root])?;
            assert_eq!(stats["unchanged_files"], 0);
        }
        let rows: Value = serde_json::from_str(&fixture.sql(
            "SELECT json_agg(json_build_object('path',path,'symbol',symbol,'start_byte',start_byte,'end_byte',end_byte,'text',text)) FROM base_passages WHERE symbol <> ''",
        )?)?;
        let rows = rows.as_array().unwrap();
        assert_eq!(rows.len(), expected.len() * 2);
        for extension in ["py", "pyi"] {
            let path = root.join(format!("queue.{extension}"));
            for &(symbol, start, end) in &expected {
                let row = rows
                    .iter()
                    .find(|row| row["path"] == path.to_str().unwrap() && row["symbol"] == symbol)
                    .unwrap();
                assert_eq!(row["start_byte"], start);
                assert_eq!(row["end_byte"], end);
                assert_eq!(row["text"], &source[start..end]);
            }
        }
        assert_eq!(
            fixture.sql("SELECT value FROM meta WHERE key='chunk_version'")?,
            app::store::CHUNK_VERSION
        );
        assert_eq!(
            fixture.sql("SELECT DISTINCT chunker_version FROM roots")?,
            app::store::CHUNK_VERSION
        );
        assert_eq!(
            fixture.sql("SELECT path || ':' || hash FROM files ORDER BY path")?,
            hashes
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned base model"]
fn python_v4_refresh_provides_outline_call_ranges_and_patch_declarations() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("python")?;
    let source = "class Queue:\n    @trace\n    def deliver(self):\n        self.helper()\n\ndef helper():\n    pass\n\ndef test_helper():\n    helper()\n";
    fs::write(root.join("queue.py"), source)?;
    fixture.index(BASE, &[&root])?;
    // Simulate an old chunker marker and absent structural occurrence data.
    fixture.sql("UPDATE meta SET value='passages-v4' WHERE key='chunk_version'; UPDATE roots SET chunker_version='passages-v4'; DELETE FROM call_occurrences; DELETE FROM file_declarations;")?;
    fixture.index(BASE, &[&root])?;
    let root_arg = root.to_str().unwrap();
    let result = fixture.json(
        BASE,
        &[
            "search", "deliver", "--root", root_arg, "--mode", "lexical", "--json",
        ],
    )?;
    let target = array(&result, "hits")
        .iter()
        .find(|hit| hit["symbol"] == "deliver")
        .unwrap();
    let outline = fixture.json(BASE, &["outline", handle(target), "--json"])?;
    assert_eq!(outline["capability"], "code_declarations");
    let declarations = array(&outline, "declarations");
    for name in ["Queue", "deliver", "helper", "test_helper"] {
        assert!(
            declarations
                .iter()
                .any(|declaration| declaration["symbol"] == name),
            "{outline}"
        );
    }
    let helper = declarations
        .iter()
        .find(|declaration| declaration["symbol"] == "helper")
        .unwrap();
    assert!(
        array(helper, "tests")
            .iter()
            .any(|test| test["symbol"] == "test_helper")
    );
    for (query, expected) in [
        ("self.helper", vec!["self.helper"]),
        ("helper", vec!["self.helper", "helper"]),
    ] {
        let calls = fixture.json(
            BASE,
            &["trace", "--call", query, "--root", root_arg, "--json"],
        )?;
        assert_eq!(array(&calls, "hits").len(), expected.len());
        for (hit, expected) in array(&calls, "hits").iter().zip(expected) {
            let start = hit["start_byte"].as_u64().unwrap() as usize;
            let end = hit["end_byte"].as_u64().unwrap() as usize;
            assert_eq!(&source[start..end], expected);
        }
    }
    let impact = fixture.json(BASE, &["impact", handle(target), "--json"])?;
    assert_eq!(impact["target"]["symbol"], "deliver");
    let patch =
        "--- a/queue.py\n+++ b/queue.py\n@@ -4 +4 @@\n-        old()\n+        self.helper()\n";
    let mut child = fixture
        .command(
            BASE,
            &["review", "--require-index", "--root", root_arg, "--json"],
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child.stdin.take().unwrap().write_all(patch.as_bytes())?;
    let output = child.wait_with_output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let review: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(review["index_evidence"]["status"], "complete");
    assert!(
        array(&review, "sources")
            .iter()
            .any(|source| source["symbol"] == "deliver")
    );
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned base model"]
fn indexed_configuration_has_text_evidence_and_enforces_the_data_cap() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("configuration")?;
    for name in [
        "settings.toml",
        "schema.sql",
        "api.proto",
        "Dockerfile",
        "Makefile",
    ] {
        fs::write(root.join(name), "configuration_marker = 42\n")?;
    }
    for (name, size) in [("at_cap.json", 262_144), ("over_cap.json", 262_145)] {
        let mut text = "{\"configuration_marker\":42}".to_owned();
        text.push_str(&" ".repeat(size - text.len()));
        fs::write(root.join(name), text)?;
    }
    fs::write(root.join("package-lock.json"), "configuration_marker")?;
    let stats = fixture.index(BASE, &[&root])?;
    assert_eq!(stats["skipped_files"], 1);
    assert_eq!(fixture.sql("SELECT count(*) FROM files")?, "6");
    assert_eq!(fixture.sql("SELECT count(*) FROM files WHERE path LIKE '%over_cap.json' OR path LIKE '%package-lock.json'")?, "0");
    let results = fixture.json(
        BASE,
        &[
            "search",
            "configuration_marker",
            "--root",
            root.to_str().unwrap(),
            "--mode",
            "lexical",
            "--limit",
            "50",
            "--json",
        ],
    )?;
    for hit in array(&results, "hits") {
        assert_eq!(hit["kind"], "code");
        let outline = fixture.json(BASE, &["outline", handle(hit), "--json"])?;
        assert_eq!(outline["capability"], "text_only");
        assert!(array(&outline, "declarations").is_empty());
        assert!(
            outline["limitation"]
                .as_str()
                .unwrap()
                .contains("file format")
        );
        assert_citation(&fixture, BASE, hit)?;
    }
    Ok(())
}
