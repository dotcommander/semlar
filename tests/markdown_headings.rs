mod common;

use anyhow::Result;
use common::*;
use serde_json::Value;
use std::fs;

fn top(fixture: &Fixture, query: &str, mode: &str) -> Result<Value> {
    let results = fixture.json(
        BASE,
        &["search", query, "--mode", mode, "--limit", "1", "--json"],
    )?;
    Ok(results["hits"][0].clone())
}

#[test]
#[ignore = "requires PostgreSQL and the pinned base model"]
fn markdown_heading_search_backfills_and_replaces_ancestor_terms() -> Result<()> {
    let fixture = Fixture::new()?;
    let handbook = fixture.root("handbook")?;
    let notes = fixture.root("notes")?;
    let path = handbook.join("manual.md");
    let source = format!(
        "# Payments\n## Recovery\nReconcile the settlement ledger.\n~~~text\n# Example\n~~~\n{}Seal the ledger with caféseal.\n# Inventory\n## Recovery\nRecount the bins and restore the stock snapshot.\n",
        "Compare the receipt with the settlement entry.\n".repeat(48)
    );
    fs::write(&path, &source)?;
    fs::write(notes.join("flat.md"), "Turn the sundial clockwise.\n")?;
    fixture.index(BASE, &[&handbook, &notes])?;

    // Restore the previous index representation: identifiers contained only
    // path, nearest heading and signature. The trigger rebuilds the v3 postings.
    fixture.sql(
        "UPDATE base_passages SET identifiers=split_part(identifiers,chr(10),1) || ' ' || lower(symbol)
         WHERE symbol='Recovery';
         UPDATE roots SET chunker_version='passages-v3';
         UPDATE meta SET value='passages-v3' WHERE key='chunk_version'",
    )?;
    let queries = [("Payments recovery", true), ("Inventory recovery", false)];
    let is_procedure = |hit: &Value, payments: bool| {
        hit["symbol"] == "Recovery"
            && (hit["start_byte"].as_u64().unwrap() < source.find("# Inventory").unwrap() as u64)
                == payments
    };
    for mode in ["lexical", "hybrid"] {
        for (query, payments) in queries {
            let hit = top(&fixture, query, mode)?;
            eprintln!(
                "v3 {mode} {query}: {} at line {}, correct={}",
                hit["symbol"],
                hit["start_line"],
                is_procedure(&hit, payments)
            );
        }
    }
    let stable_rows = || {
        fixture.sql(
            "SELECT id,embedding::text FROM base_passages
             WHERE symbol='Recovery' OR symbol='' ORDER BY id",
        )
    };
    let rows_before = stable_rows()?;
    let control = top(&fixture, "sundial", "lexical")?;
    let cited = top(&fixture, "caféseal", "lexical")?;
    let upgraded = fixture.index(BASE, &[])?;
    assert_eq!(upgraded["new_embeddings"], 0);
    assert_eq!(rows_before, stable_rows()?);
    for mode in ["lexical", "hybrid"] {
        for (query, payments) in queries {
            let hit = top(&fixture, query, mode)?;
            assert!(is_procedure(&hit, payments), "{mode} {query}: {hit}");
        }
    }
    let later = top(&fixture, "caféseal", "lexical")?;
    assert_eq!(later["handle"], cited["handle"]);
    assert_eq!(later["symbol"], "Recovery");
    assert!(later["start_line"].as_u64().unwrap() > 6);
    let postings = || {
        fixture.sql(
            "SELECT t.term FROM base_passages_terms t JOIN base_passages p ON p.id=t.passage_id
         WHERE p.text LIKE '%caféseal%' AND t.term IN ('payments','billing','inventory','example')
         ORDER BY t.term",
        )
    };
    assert_eq!(postings()?, "payments");

    let renamed = source.replacen("# Payments", "# Billing", 1);
    fs::write(&path, &renamed)?;
    fixture.index(BASE, &[])?;
    assert_eq!(rows_before, stable_rows()?);
    assert_eq!(postings()?, "billing");
    for mode in ["lexical", "hybrid"] {
        let hit = top(&fixture, "Billing recovery", mode)?;
        assert!(is_procedure(&hit, true), "{mode} Billing recovery: {hit}");
    }
    let after = top(&fixture, "caféseal", "lexical")?;
    assert_eq!(after["handle"], cited["handle"]);
    for (source, hit) in [(&source, &later), (&renamed, &after)] {
        let start = hit["start_byte"].as_u64().unwrap() as usize;
        let end = hit["end_byte"].as_u64().unwrap() as usize;
        assert_eq!(&source[start..end], text(hit));
    }
    assert_citation(&fixture, BASE, &after)?;
    assert_eq!(
        top(&fixture, "sundial", "lexical")?["handle"],
        control["handle"]
    );
    Ok(())
}
