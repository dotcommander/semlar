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
        Self::launch(fixture.command(model, &[]))
    }

    fn embeddings(model: &str) -> Result<Self> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_semlar"));
        command
            .env("SEMLAR_MODEL", model)
            .env("DATABASE_URL", "postgresql://127.0.0.1:1/unused");
        Self::launch(command)
    }

    fn launch(mut command: Command) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        drop(listener);
        let child = command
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
#[ignore = "requires curl and all three pinned models"]
fn batch_embeddings_preserve_order_and_wire_bits() -> Result<()> {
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
    for (model, dim) in [(BASE, 512), (CODE, 256), (app::RETRIEVAL_MODEL, 512)] {
        let server = Server::embeddings(model)?;
        let health = Command::new("curl")
            .args(["-fsS", &format!("{}/health", server.origin)])
            .output()?;
        assert_eq!(
            serde_json::from_slice::<Value>(&health.stdout)?,
            json!({"status":"ok", "model":model, "dim":dim})
        );
        let (status, json) = server.post("/api/embed", &json!({"texts":texts,"kind":"query"}))?;
        assert_eq!(status, 200);
        assert_eq!(json["model"], model);
        assert_eq!(json["dim"], dim);
        let expected: Vec<Vec<f32>> = serde_json::from_value(json["embeddings"].clone())?;
        if model == app::RETRIEVAL_MODEL {
            // First eight coordinates for "Café δ" from Model2Vec 0.11.0.
            let reference = [
                0.05247228,
                -0.06848302,
                -0.02888149,
                -0.00357112,
                0.00238097,
                0.02745199,
                -0.07888311,
                0.00739890,
            ];
            for (actual, target) in expected[0].iter().zip(reference) {
                assert!((actual - target).abs() < 1e-6);
            }
        }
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

#[test]
#[ignore = "requires curl"]
fn retrieval_model_rejects_repository_operations_before_accessing_the_database() -> Result<()> {
    let server = Server::embeddings(app::RETRIEVAL_MODEL)?;
    for route in ["/api/search", "/api/context"] {
        let (status, _) = server.post(route, &json!({"query":"find a note"}))?;
        assert_eq!(status, 422);
    }
    Ok(())
}

#[test]
#[ignore = "requires pinned base and retrieval model assets"]
fn equally_wide_model_assets_cannot_be_swapped() -> Result<()> {
    for (selected, actual) in [(BASE, app::RETRIEVAL_MODEL), (app::RETRIEVAL_MODEL, BASE)] {
        let directory = app::search_model_dir(actual)?;
        let error = app::SearchModel::load(selected, &directory)
            .err()
            .context("swapped model loaded")?;
        assert!(error.to_string().contains(app::RETRIEVAL_MODEL));
    }
    Ok(())
}

#[test]
#[ignore = "requires curl and the pinned base model"]
fn chunk_rejects_an_oversized_response_and_continues_serving() -> Result<()> {
    let server = Server::embeddings(BASE)?;
    let source = format!("# {}\n{}", "a".repeat(16 * 1024), "word\n".repeat(1024));
    let (status, _) = server.post(
        "/api/chunk",
        &json!({"text":source, "path":"note.md", "max_tokens":1}),
    )?;
    assert_eq!(status, 413);
    let (status, response) = server.post("/api/chunk", &json!({"text":"hello"}))?;
    assert_eq!(status, 200);
    assert_eq!(response["chunks"][0]["text"], "hello");
    Ok(())
}

#[test]
#[ignore = "requires curl and the pinned base model"]
fn chunk_readme_round_trips_source_with_postgres_offline() -> Result<()> {
    let server = Server::embeddings(BASE)?;
    let source =
        fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md"))?;
    let tokenizer = app::SearchModel::load(BASE, &app::search_model_dir(BASE)?)?;
    let (status, response) = server.post(
        "/api/chunk",
        &json!({
            "text": source, "path": "never-read/README.md", "max_tokens": 250
        }),
    )?;
    assert_eq!(status, 200, "{response}");
    assert_eq!(response["model"], BASE);
    let chunks = response["chunks"].as_array().context("missing chunks")?;
    let mut cursor = 0;
    for chunk in chunks {
        let start = chunk["start_byte"].as_u64().context("start_byte")? as usize;
        let end = chunk["end_byte"].as_u64().context("end_byte")? as usize;
        let text = chunk["text"].as_str().context("chunk text")?;
        assert!(start >= cursor && end > start);
        assert!(source[cursor..start].trim().is_empty());
        assert_eq!(source.get(start..end), Some(text));
        let tokens = tokenizer.tokens(text)?;
        assert_eq!(chunk["tokens"], tokens);
        assert!(tokens <= 250);
        let line_at = |offset: usize| {
            source.as_bytes()[..offset]
                .iter()
                .filter(|&&b| b == b'\n')
                .count()
                + 1
        };
        assert_eq!(chunk["start_line"], line_at(start));
        assert_eq!(chunk["end_line"], line_at(end - 1));
        cursor = end;
    }
    assert!(source[cursor..].trim().is_empty());
    let packed = chunks
        .iter()
        .find(|c| {
            c["text"]
                .as_str()
                .unwrap()
                .contains("returned packed float32 vectors")
        })
        .context("packed float32 passage")?;
    assert_eq!(packed["symbol"], "Get embeddings for your app");
    eprintln!(
        "README: {} chunks, packed vectors at bytes {}..{}, lines {}–{}, {} tokens",
        chunks.len(),
        packed["start_byte"],
        packed["end_byte"],
        packed["start_line"],
        packed["end_line"],
        packed["tokens"]
    );
    Ok(())
}

#[test]
#[ignore = "requires curl and the pinned retrieval model"]
fn chunk_accepts_inline_code_and_plain_text_on_the_retrieval_model() -> Result<()> {
    let server = Server::embeddings(app::RETRIEVAL_MODEL)?;
    let source = "  fn first() {} fn second() {}\r\n";
    let (status, result) =
        server.post("/api/chunk", &json!({"path":"unused.rs", "text":source}))?;
    assert_eq!(status, 200);
    let chunks = result["chunks"].as_array().context("missing chunks")?;
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[1]["symbol"], "second");
    assert_eq!(chunks[1]["start_byte"], source.find("fn second").unwrap());
    assert_eq!(chunks[1]["start_line"], 1);

    let repeated = "猫\r\n猫";
    let (status, result) = server.post("/api/chunk", &json!({"text":repeated,"max_tokens":1}))?;
    assert_eq!(status, 200, "{result}");
    let chunks = result["chunks"].as_array().context("missing chunks")?;
    assert_eq!(chunks.len(), 2);
    let mut previous_end = 0;
    for chunk in chunks {
        let start = chunk["start_byte"].as_u64().context("missing start byte")? as usize;
        let end = chunk["end_byte"].as_u64().context("missing end byte")? as usize;
        assert!(repeated[previous_end..start].trim().is_empty());
        let excerpt = &repeated[start..end];
        assert_eq!(chunk["text"], excerpt);
        assert_eq!(excerpt.trim(), "猫");
        assert_eq!(chunk["tokens"], 1);
        assert_eq!(chunk["symbol"], "");
        previous_end = end;
    }
    assert_eq!(previous_end, repeated.len());
    let (status, blank) = server.post("/api/chunk", &json!({"text":" \r\n "}))?;
    assert_eq!(status, 200, "{blank}");
    assert_eq!(blank["chunks"], json!([]));
    for invalid in [
        json!({"text":"text","max_tokens":0}),
        json!({"text":"text","max_tokens":-1}),
        json!({"path":"README.md"}),
    ] {
        assert_eq!(server.post("/api/chunk", &invalid)?.0, 422);
    }
    Ok(())
}
