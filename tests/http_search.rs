mod common;

use anyhow::{Context, Result, ensure};
use common::*;
use serde_json::{Value, json};
use std::{
    fs,
    net::TcpListener,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Server {
    child: Child,
    origin: String,
}

impl Server {
    fn start(fixture: &Fixture, model: &str) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        drop(listener);
        let child = fixture
            .command(model, &[])
            .env("SERVER_HOST", "127.0.0.1")
            .env("SERVER_PORT", port.to_string())
            .env("APP_URL", format!("http://127.0.0.1:{port}"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let mut server = Self {
            child,
            origin: format!("http://127.0.0.1:{port}"),
        };
        let started = Instant::now();
        loop {
            ensure!(
                server.child.try_wait()?.is_none(),
                "HTTP server exited during startup"
            );
            let response = Command::new("curl")
                .args([
                    "-fsS",
                    "--max-time",
                    "1",
                    &format!("{}/health", server.origin),
                ])
                .output()?;
            if response.status.success() {
                return Ok(server);
            }
            ensure!(
                started.elapsed() < Duration::from_secs(15),
                "HTTP server did not become ready"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn post(&self, route: &str, body: &Value) -> Result<(u16, Value)> {
        self.raw_post(route, &body.to_string())
    }

    fn raw_post(&self, route: &str, body: &str) -> Result<(u16, Value)> {
        let output = Command::new("curl")
            .args([
                "-sS",
                "--max-time",
                "30",
                "-H",
                "Accept: application/json",
                "-H",
                "Content-Type: application/json",
                "--data-binary",
                body,
                "--write-out",
                "\n%{http_code}",
                &format!("{}{route}", self.origin),
            ])
            .output()?;
        ensure!(
            output.status.success(),
            "HTTP request failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let response = String::from_utf8(output.stdout)?;
        let (body, status) = response.rsplit_once('\n').context("missing HTTP status")?;
        Ok((
            status.parse()?,
            serde_json::from_str(body).with_context(|| format!("invalid JSON response {body}"))?,
        ))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "requires PostgreSQL, curl and both pinned model assets"]
fn http_search_and_context_match_filtered_cli_for_each_model_and_mode() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("project")?;
    let other = fixture.root("other")?;
    fs::write(root.join("worker.rs"), "pub fn retry_pending_job() {}\n")?;
    fs::write(
        root.join("worker_test.rs"),
        "#[test]\nfn resumes_pending() { retry_pending_job(); }\n",
    )?;
    fs::write(
        other.join("worker_test.rs"),
        "#[test]\nfn retry_pending_job_elsewhere() {}\n",
    )?;
    let root_path = root.to_str().unwrap();
    for model in [BASE, CODE] {
        fixture.index(model, &[&root, &other])?;
        let server = Server::start(&fixture, model)?;
        for mode in ["lexical", "semantic", "hybrid"] {
            let query = "retry_pending_job";
            let cli = fixture.json(
                model,
                &[
                    "search", query, "--mode", mode, "--kind", "test", "--root", root_path,
                    "--limit", "5", "--json",
                ],
            )?;
            let (status, http) = server.post(
                "/api/search",
                &json!({
                    "query": query, "mode": mode, "kinds": ["test"], "root": root_path, "limit": 5,
                }),
            )?;
            assert_eq!(status, 200, "{http}");
            assert_eq!(http["hits"], cli["hits"]);
            assert!(!array(&http, "hits").is_empty());
            for hit in array(&http, "hits") {
                assert_eq!(hit["kind"], "test");
                assert_eq!(hit["root"], root_path);
                assert_citation(&fixture, model, hit)?;
            }
            for budget in [0, 190, 2000] {
                let cli = fixture.json(
                    model,
                    &[
                        "context",
                        query,
                        "--mode",
                        mode,
                        "--kind",
                        "test",
                        "--root",
                        root_path,
                        "--limit",
                        "5",
                        "--budget",
                        &budget.to_string(),
                        "--json",
                    ],
                )?;
                let (status, http) = server.post(
                    "/api/context",
                    &json!({
                        "query": query, "mode": mode, "kinds": ["test"], "root": root_path,
                        "limit": 5, "budget": budget,
                    }),
                )?;
                assert_eq!(status, 200, "{http}");
                assert_eq!(http, cli);
                assert!(http["used_tokens"].as_u64().unwrap() <= budget);
            }
        }
        let (status, explained) = server.post(
            "/api/search",
            &json!({
                "query": "retry_pending_job", "root": root_path, "explain": true, "rerank": false,
            }),
        )?;
        assert_eq!(status, 200, "{explained}");
        let cli = fixture.json(
            model,
            &[
                "search",
                "retry_pending_job",
                "--root",
                root_path,
                "--explain",
                "--rerank=false",
                "--json",
            ],
        )?;
        assert!(!array(&explained, "hits").is_empty());
        assert!(explained["hits"][0]["explanation"].is_object());
        assert_eq!(explained["hits"], cli["hits"]);
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL and curl"]
fn http_rejects_invalid_input_and_preserves_backend_error_status() -> Result<()> {
    let fixture = Fixture::new()?;
    let server = Server::start(&fixture, BASE)?;
    for route in ["/api/search", "/api/context"] {
        for body in [
            json!({}),
            json!({"query": " "}),
            json!({"query": "\u{0000}"}),
            json!({"query": "worker", "limit": 0}),
            json!({"query": "worker", "limit": 1001}),
            json!({"query": "worker", "limit": -1}),
            json!({"query": "worker", "mode": "unknown"}),
            json!({"query": "worker", "kinds": ["unknown"]}),
            json!({"query": "worker", "root": fixture.temp.path().join("missing")}),
            json!({"query": "worker", "rerank": "yes"}),
        ] {
            let (status, error) = server.post(route, &body)?;
            assert_eq!(status, 422, "{route} {body} returned {error}");
        }
        let (status, _) = server.raw_post(route, "{invalid")?;
        assert_eq!(status, 400);
    }
    let (status, _) = server.post("/api/context", &json!({"query": "worker", "budget": -1}))?;
    assert_eq!(status, 422);
    fixture.sql("ALTER TABLE base_passages RENAME TO unavailable_passages")?;
    let (status, _) = server.post(
        "/api/search",
        &json!({"query": "worker", "mode": "lexical"}),
    )?;
    assert_eq!(status, 500);
    Ok(())
}

#[test]
#[ignore = "requires curl, PostgreSQL and both pinned models"]
fn batch_embeddings_preserve_order_and_wire_bits() -> Result<()> {
    let fixture = Fixture::new()?;
    let long = "many ".repeat(350);
    let texts = [
        "Café δ",
        "fn retry() {}",
        "Café δ",
        "東京",
        "123",
        long.as_str(),
        "[SEP]",
        "tail",
    ];
    for model in [BASE, CODE] {
        let server = Server::start(&fixture, model)?;
        let (status, json) = server.post("/api/embed", &json!({"texts":texts,"kind":"query"}))?;
        assert_eq!(status, 200);
        let expected: Vec<Vec<f32>> = serde_json::from_value(json["embeddings"].clone())?;
        let mut wire = vec![];
        for (text, row) in texts.iter().zip(expected) {
            let (status, single) =
                server.post("/api/embed", &json!({"texts":[text],"kind":"query"}))?;
            assert_eq!(status, 200);
            let scalar: Vec<f32> = serde_json::from_value(single["embeddings"][0].clone())?;
            assert_eq!(row, scalar);
            wire.extend(row.into_iter().flat_map(f32::to_le_bytes));
        }
        let output = Command::new("curl")
            .args([
                "-fsS",
                "--max-time",
                "15",
                "-H",
                "Content-Type: application/json",
                "--data-binary",
                &json!({"texts":texts,"kind":"query","format":"f32le"}).to_string(),
                &format!("{}/api/embed", server.origin),
            ])
            .output()?;
        assert!(output.status.success());
        assert_eq!(output.stdout, wire);
        let (status, _) = server.post(
            "/api/embed",
            &json!({"texts":["sample"],"format":"unknown"}),
        )?;
        assert_eq!(status, 422);
    }
    Ok(())
}
