mod common;
use anyhow::Result;
use common::*;
use std::fs;

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn retired_citations_suggest_moves_renames_and_explicitly_report_deletions() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("project")?;
    let original = root.join("old.rs");
    let moved = root.join("new.rs");
    fs::write(&original, "fn work() { println!(\"hello\"); }\n")?;
    fixture.index(BASE, &[&root])?;
    let cited = fixture.hit(BASE, "work")?;
    assert_eq!(
        fixture.json(BASE, &["relocate", handle(&cited), "--json"])?["status"],
        "current"
    );
    fs::rename(&original, &moved)?;
    fixture.index(BASE, &[&root])?;
    let result = fixture.json(BASE, &["relocate", handle(&cited), "--json"])?;
    assert_eq!(result["status"], "suggestions");
    assert_eq!(result["candidates"][0]["path"], moved.to_str().unwrap());
    assert_citation(&fixture, BASE, &result["candidates"][0])?;
    assert!(
        !fixture
            .output(BASE, &["get", handle(&cited), "--json"], "")?
            .status
            .success()
    );
    fs::write(&moved, "fn renamed() { println!(\"hello\"); }\n")?;
    fixture.index(BASE, &[&root])?;
    let result = fixture.json(BASE, &["relocate", handle(&cited), "--json"])?;
    assert_eq!(result["candidates"][0]["symbol"], "renamed");
    fs::remove_file(moved)?;
    fixture.index(BASE, &[&root])?;
    assert_eq!(
        fixture.json(BASE, &["relocate", handle(&cited), "--json"])?["status"],
        "no_candidates"
    );
    for invalid in ["", "1", "sem1-no-id-abcdef"] {
        assert!(
            !fixture
                .output(BASE, &["relocate", invalid, "--json"], "")?
                .status
                .success()
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn duplicate_relocation_candidates_preserve_ambiguity_and_root_boundaries() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("project")?;
    let other = fixture.root("other")?;
    fs::write(root.join("old.rs"), "fn work() { old(); }\n")?;
    fixture.index(BASE, &[&root])?;
    let cited = fixture.hit(BASE, "work")?;
    fs::remove_file(root.join("old.rs"))?;
    for name in ["one.rs", "two.rs"] {
        fs::write(root.join(name), "fn work() { old(); }\n")?;
    }
    fs::write(other.join("foreign.rs"), "fn work() { old(); }\n")?;
    fixture.index(BASE, &[&root, &other])?;
    let result = fixture.json(
        BASE,
        &["relocate", handle(&cited), "--limit", "1", "--json"],
    )?;
    assert_eq!(result["total_candidates"], 2);
    assert_eq!(result["ambiguous"], true);
    assert_eq!(result["candidates"][0]["root"], root.to_str().unwrap());
    fixture.sql("DELETE FROM passage_history")?;
    assert_eq!(
        fixture.json(BASE, &["relocate", handle(&cited), "--json"])?["status"],
        "history_unavailable"
    );
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL"]
fn relocation_batches_keep_exact_totals_late_ties_and_top_k_for_both_models() -> Result<()> {
    let fixture = Fixture::new()?;
    let retired = format!("sem1-999999-{}", "0".repeat(64));
    let content_hash = blake3::hash(b"same").to_hex().to_string();
    for (model, table) in [(BASE, "base_passages"), (CODE, "code_passages")] {
        fixture.sql(&format!(
            "INSERT INTO passage_history (model,handle,root,path,symbol,kind,signature_hash,start_line,end_line,declaration_line,content_hash,normalized_hash)
             VALUES ('{model}','{retired}','/project','/project/old.rs','work','code','',1,1,1,'{content_hash}','');
             INSERT INTO {table} (path,root,symbol,kind,start_line,end_line,text,content_hash,signature,identifiers,declaration_line)
             SELECT CASE WHEN n>=299 THEN '/project/z.rs' ELSE '/project/' || lpad(n::text,4,'0') || '.rs' END,
                    '/project',CASE WHEN n<=300 THEN 'work' ELSE 'unrelated' END,'code',1,1,
                    CASE WHEN n IN (299,300) THEN 'same' ELSE 'different' END,'','','',1
             FROM generate_series(1,317) n;
             INSERT INTO {table} (path,root,symbol,kind,start_line,end_line,text,content_hash,signature,identifiers,declaration_line)
             VALUES ('/foreign/work.rs','/foreign','work','code',1,1,'same','','','',1)"
        ))?;
        let result = fixture.json(model, &["relocate", &retired, "--limit", "4", "--json"])?;
        assert_eq!(result["total_candidates"], 300);
        assert_eq!(result["ambiguous"], true);
        assert_eq!(result["status"], "suggestions");
        let candidates = array(&result, "candidates");
        assert_eq!(candidates.len(), 4);
        assert_eq!(candidates[0]["score"], 100);
        assert_eq!(candidates[1]["score"], 100);
        assert!(handle(&candidates[0]) < handle(&candidates[1]));
        assert_eq!(candidates[2]["path"], "/project/0001.rs");
        assert_eq!(candidates[3]["path"], "/project/0002.rs");
        assert!(candidates.iter().all(|c| c["root"] == "/project"));
        let limited = fixture.json(model, &["relocate", &retired, "--limit", "1", "--json"])?;
        assert_eq!(limited["total_candidates"], 300);
        assert_eq!(limited["ambiguous"], true);
        assert_eq!(array(&limited, "candidates"), &candidates[..1]);
    }
    Ok(())
}
