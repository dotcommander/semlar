mod common;
use anyhow::Result;
use common::*;
use std::{collections::BTreeSet, fs, path::Path};

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn clusters_indexed_topics_and_preserves_every_scoped_citation() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("notes")?;
    let foreign = fixture.root("other")?;
    let backup = "# PostgreSQL backups\nArchive WAL segments and restore PostgreSQL backups with point in time recovery.";
    let baking = "# Sourdough baking\nFeed the sourdough starter, knead the bread dough, and bake the loaf in a hot oven.";
    for (name, content) in [
        ("a-backups.md", backup.to_owned()),
        ("b-restore.md", format!("{backup} Verify the restored database.")),
        ("c-starter.md", baking.to_owned()),
        ("d-loaves.md", format!("{baking} Cool the bread before slicing.")),
        ("e-outlier.md", "# Stellar parallax\nAstronomers measure the apparent angular displacement of distant stars.".into()),
        ("ignored.rs", "pub fn restore_backup() {}".into()),
    ] {
        fs::write(root.join(name), content)?;
    }
    fs::write(foreign.join("foreign.md"), backup)?;
    fixture.index(BASE, &[&root, &foreign])?;
    let args = [
        "cluster",
        "--root",
        root.to_str().unwrap(),
        "--kind",
        "note",
        "--json",
    ];
    let result = fixture.json(BASE, &args)?;
    assert_eq!(result, fixture.json(BASE, &args)?);
    let groups = array(&result, "groups");
    assert_eq!(groups.len(), 2, "{result}");
    for (group, expected) in groups.iter().zip([
        ["a-backups.md", "b-restore.md"],
        ["c-starter.md", "d-loaves.md"],
    ]) {
        let members = array(group, "members");
        let mut names = BTreeSet::new();
        for member in members {
            assert_citation(&fixture, BASE, member)?;
            let path = Path::new(member["path"].as_str().unwrap());
            assert_eq!(path.parent(), Some(root.as_path()));
            names.insert(path.file_name().unwrap().to_str().unwrap());
        }
        assert_eq!(members.len(), 2);
        assert_eq!(names, BTreeSet::from(expected));
        assert_eq!(handle(&group["representative"]), handle(&members[0]));
        assert_citation(&fixture, BASE, &group["representative"])?;
    }
    let unassigned = array(&result, "unassigned");
    assert_eq!(unassigned.len(), 1);
    assert!(
        unassigned[0]["path"]
            .as_str()
            .unwrap()
            .ends_with("e-outlier.md")
    );
    assert_citation(&fixture, BASE, &unassigned[0])?;
    let plain = fixture.success(BASE, &args[..args.len() - 1], "")?;
    assert!(plain.contains("2 groups, 1 unassigned"));
    assert!(plain.contains(handle(&unassigned[0])));
    let mut invalid = args.to_vec();
    invalid.extend(["--threshold", "1.2"]);
    assert!(!fixture.output(BASE, &invalid, "")?.status.success());
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and pinned model assets"]
fn exact_threshold_handles_scaled_null_and_zero_vectors_with_stable_citations() -> Result<()> {
    for model in [BASE, CODE] {
        let fixture = Fixture::new()?;
        let root = fixture.root("directions")?;
        for name in ["a", "b", "c", "d", "e", "f"] {
            fs::write(
                root.join(format!("{name}.txt")),
                format!("{name} passage\n"),
            )?;
        }
        fixture.index(model, &[&root])?;
        let width = if model == BASE { 512 } else { 256 };
        let vector = |x: f32, y: f32| {
            let mut components = vec![0.0_f32; width];
            components[0] = x;
            components[1] = y;
            serde_json::to_string(&components).unwrap()
        };
        let table = app::store::passage_table(model).map_err(|e| anyhow::anyhow!("{e}"))?;
        fixture.sql(&format!(
            "UPDATE {table} SET embedding=CASE
             WHEN right(path,5)='a.txt' THEN '{}'::vector
             WHEN right(path,5)='b.txt' THEN '{}'::vector
             WHEN right(path,5)='c.txt' THEN '{}'::vector
             WHEN right(path,5)='d.txt' THEN '{}'::vector
             WHEN right(path,5)='e.txt' THEN NULL
             WHEN right(path,5)='f.txt' THEN '{}'::vector END",
            vector(1.0, 0.0),
            vector(1.0, 0.000001),
            vector(2.0, 0.0),
            vector(0.0, 0.0),
            vector(-1.0, 0.0),
        ))?;
        let result = fixture.json(
            model,
            &[
                "cluster",
                "--root",
                root.to_str().unwrap(),
                "--threshold",
                "1",
                "--json",
            ],
        )?;
        let groups = array(&result, "groups");
        assert_eq!(groups.len(), 1, "{result}");
        let members = array(&groups[0], "members");
        assert_eq!(members.len(), 2);
        assert!(members[0]["path"].as_str().unwrap().ends_with("a.txt"));
        assert!(members[1]["path"].as_str().unwrap().ends_with("c.txt"));
        let unassigned = array(&result, "unassigned");
        let names: Vec<_> = unassigned
            .iter()
            .map(|member| {
                Path::new(member["path"].as_str().unwrap())
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
            })
            .collect();
        assert_eq!(names, ["b.txt", "d.txt", "e.txt", "f.txt"]);
        for citation in members.iter().chain(unassigned) {
            assert_citation(&fixture, model, citation)?;
        }
    }
    Ok(())
}
