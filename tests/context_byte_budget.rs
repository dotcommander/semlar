mod common;

use anyhow::Result;
use common::*;
use std::fs;

#[test]
#[ignore = "requires PostgreSQL and pinned model assets for fixture indexing"]
fn lexical_byte_context_needs_no_model_assets_after_indexing() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("bytes")?;
    fs::write(
        root.join("work.rs"),
        "pub fn café_budget() { println!(\"東京\"); }\n",
    )?;
    fixture.index(BASE, &[&root])?;
    let token_result = fixture.json(
        BASE,
        &[
            "context",
            "café_budget",
            "--root",
            root.to_str().unwrap(),
            "--mode",
            "lexical",
            "--budget",
            "200",
            "--json",
        ],
    )?;
    assert_eq!(token_result["budget_unit"], "token");
    assert_eq!(token_result["tokenizer"], format!("{BASE}/wordpiece"));
    assert!(token_result["used_tokens"].as_u64().unwrap() <= 200);
    assert_eq!(
        token_result["used_bytes"],
        token_result["context"].as_str().unwrap().len(),
    );
    assert_eq!(token_result["snapshot"]["root"], root.to_str().unwrap());
    let output = fixture
        .command(
            BASE,
            &[
                "context",
                "café_budget",
                "--root",
                root.to_str().unwrap(),
                "--mode",
                "lexical",
                "--budget-bytes",
                "512",
                "--json",
            ],
        )
        .env("SEMLAR_MODEL_DIR", root.join("absent-model-assets"))
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["budget_unit"], "byte");
    assert_eq!(result["used_tokens"], 0);
    assert_eq!(result["tokenizer"], serde_json::Value::Null);
    let context = result["context"].as_str().unwrap();
    assert!(!context.is_empty());
    assert_eq!(result["used_bytes"], context.len());
    assert!(context.len() <= 512);
    Ok(())
}
