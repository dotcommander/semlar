#![allow(dead_code)]

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

pub const BASE: &str = "potion-base-32M";
pub const CODE: &str = "potion-code-16M-v2";
static NEXT_DB: AtomicU64 = AtomicU64::new(0);

/// Every fixture owns a fresh database. The administrative connection is used
/// only to create and remove that fixture's database.
pub struct Fixture {
    pub temp: tempfile::TempDir,
    pub url: String,
    admin: String,
    database: String,
}

impl Fixture {
    pub fn new() -> Result<Self> {
        let admin = std::env::var("SEMLAR_TEST_ADMIN_URL")
            .unwrap_or_else(|_| "postgres:///postgres".into());
        let database = format!(
            "semlar_test_{}_{}",
            std::process::id(),
            NEXT_DB.fetch_add(1, Ordering::Relaxed)
        );
        let output = Command::new("createdb")
            .args(["--maintenance-db", &admin, &database])
            .output()
            .context("createdb must be available on PATH")?;
        ensure!(
            output.status.success(),
            "creating fixture database: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let (connection, query) = admin.split_once('?').unwrap_or((&admin, ""));
        let prefix = connection
            .rsplit_once('/')
            .context("SEMLAR_TEST_ADMIN_URL must be a PostgreSQL URL")?
            .0;
        let url = format!(
            "{prefix}/{database}{}",
            if query.is_empty() {
                String::new()
            } else {
                format!("?{query}")
            }
        );
        let fixture = Self {
            temp: tempfile::tempdir()?,
            url,
            admin,
            database,
        };
        fixture.success(BASE, &["migrate", "--force"], "")?;
        Ok(fixture)
    }

    pub fn root(&self, name: &str) -> Result<PathBuf> {
        let root = self.temp.path().join(name);
        fs::create_dir_all(&root)?;
        Ok(fs::canonicalize(root)?)
    }

    pub fn command(&self, model: &str, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_semlar"));
        command
            .env("DATABASE_URL", &self.url)
            .env("SEMLAR_DATABASE_URL", &self.url)
            .env("SEMLAR_MODEL", model)
            .args(args);
        command
    }

    pub fn output(&self, model: &str, args: &[&str], input: &str) -> Result<Output> {
        let mut child = self
            .command(model, args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child.stdin.take().unwrap().write_all(input.as_bytes())?;
        Ok(child.wait_with_output()?)
    }

    pub fn success(&self, model: &str, args: &[&str], input: &str) -> Result<String> {
        let output = self.output(model, args, input)?;
        ensure!(
            output.status.success(),
            "semlar {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    }

    pub fn json(&self, model: &str, args: &[&str]) -> Result<Value> {
        Ok(serde_json::from_str(&self.success(model, args, "")?)?)
    }

    pub fn index(&self, model: &str, roots: &[&Path]) -> Result<Value> {
        let paths: Vec<_> = roots.iter().map(|p| p.to_str().unwrap()).collect();
        let mut args = vec!["index", "--json"];
        args.extend(paths);
        self.json(model, &args)
    }

    pub fn hit(&self, model: &str, symbol: &str) -> Result<Value> {
        let results = self.json(
            model,
            &[
                "search", symbol, "--mode", "lexical", "--limit", "20", "--json",
            ],
        )?;
        results["hits"]
            .as_array()
            .context("search hits must be an array")?
            .iter()
            .find(|hit| hit["symbol"] == symbol)
            .cloned()
            .with_context(|| format!("missing symbol {symbol}: {results}"))
    }

    pub fn sql(&self, sql: &str) -> Result<String> {
        let output = Command::new("psql")
            .args([&self.url, "-XAt", "-v", "ON_ERROR_STOP=1", "-c", sql])
            .output()?;
        ensure!(
            output.status.success(),
            "fixture SQL: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }

    pub fn advisory_lock(&self, key: i64) -> Result<AdvisoryLock> {
        let mut child = Command::new("psql")
            .args([&self.url, "-XqAt", "-v", "ON_ERROR_STOP=1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        writeln!(
            child.stdin.as_mut().unwrap(),
            "SELECT pg_advisory_lock({key}); SELECT 'locked';"
        )?;
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        loop {
            ensure!(
                reader.read_line(&mut line)? > 0,
                "advisory lock session exited before locking"
            );
            if line.trim() == "locked" {
                break;
            }
            line.clear();
        }
        child.stdout = Some(reader.into_inner());
        Ok(AdvisoryLock {
            child: Some(child),
            key,
        })
    }

    pub fn spawn_index(&self, model: &str, root: &Path) -> Result<Child> {
        Ok(self
            .command(model, &["index", root.to_str().unwrap(), "--json"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = Command::new("dropdb")
            .args(["--maintenance-db", &self.admin, "--force", &self.database])
            .output();
    }
}

pub fn handle(value: &Value) -> &str {
    value["handle"].as_str().unwrap()
}
pub fn text(value: &Value) -> &str {
    value["text"].as_str().unwrap()
}
pub fn array<'a>(value: &'a Value, key: &str) -> &'a Vec<Value> {
    value[key].as_array().unwrap()
}

pub fn assert_citation(fixture: &Fixture, model: &str, cited: &Value) -> Result<()> {
    let got = fixture.json(model, &["get", handle(cited), "--json"])?;
    for key in ["path", "start_line", "end_line"] {
        if cited.get(key).is_some() {
            assert_eq!(got[key], cited[key]);
        }
    }
    if cited.get("text").is_some() {
        assert_eq!(got["text"], cited["text"]);
    }
    let source = fs::read_to_string(got["path"].as_str().unwrap())?;
    let start = got["start_line"].as_u64().unwrap() as usize;
    let end = got["end_line"].as_u64().unwrap() as usize;
    // Syntax nodes and bounded chunks can start or end mid-line. Match the
    // exact bytes and require the excerpt to span the full cited line range.
    let lines: Vec<_> = source.split_inclusive('\n').collect();
    let cited_lines = &lines[start - 1..end];
    let excerpt = text(&got);
    assert_eq!(excerpt.split_inclusive('\n').count(), cited_lines.len());
    assert!(
        cited_lines.concat().contains(excerpt),
        "citation differs from {}:{start}-{end}",
        got["path"]
    );
    Ok(())
}

/// Keep the PostgreSQL session alive while a test inspects a blocked refresh.
pub struct AdvisoryLock {
    child: Option<Child>,
    key: i64,
}

impl AdvisoryLock {
    pub fn release(mut self) -> Result<()> {
        let mut child = self.child.take().unwrap();
        writeln!(
            child.stdin.as_mut().unwrap(),
            "SELECT pg_advisory_unlock({});",
            self.key
        )?;
        child.stdin.take();
        ensure!(child.wait()?.success(), "advisory lock session failed");
        Ok(())
    }
}

impl Drop for AdvisoryLock {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
