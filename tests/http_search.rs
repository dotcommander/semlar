mod common;

use anyhow::{Context, Result, ensure};
use common::*;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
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
            .arg("serve")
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
        self.request(route, Some(body))
    }

    fn request(&self, route: &str, body: Option<&str>) -> Result<(u16, Value)> {
        let mut curl = Command::new("curl");
        if let Some(body) = body {
            curl.args([
                "-H",
                "Content-Type: application/json",
                "--data-binary",
                body,
            ]);
        }
        let output = curl
            .args([
                "-sS",
                "--max-time",
                "30",
                "-H",
                "Accept: application/json",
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

fn discovery_server(data: &std::path::Path) -> Result<Server> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_semlar"));
    command
        .env("HOME", data)
        .env("XDG_DATA_HOME", data)
        .env("SEMLAR_MODEL", BASE)
        .env("SEMLAR_MODEL_DIR", data.join("sem-rs/models").join(BASE))
        .env("DATABASE_URL", "postgresql://127.0.0.1:1/unused");
    Server::launch(command)
}

#[test]
fn model_discovery_without_assets() -> Result<()> {
    let data = tempfile::tempdir()?;
    let server = discovery_server(data.path())?;
    let response = server.request("/v1/models", None)?;
    assert_eq!(response, (200, json!({"object":"list","data":[]})));
    Ok(())
}

#[cfg(unix)]
#[test]
#[ignore = "requires curl and pinned base and code assets"]
fn model_discovery_returns_usable_embedding_ids() -> Result<()> {
    let data = tempfile::tempdir()?;
    let models = data.path().join("sem-rs/models");
    fs::create_dir_all(&models)?;
    for id in [BASE, CODE] {
        std::os::unix::fs::symlink(app::search_model_dir(id)?, models.join(id))?;
    }

    let server = discovery_server(data.path())?;
    let (status, list) = server.request("/v1/models", None)?;
    assert_eq!(status, 200, "{list}");
    assert_eq!(list["object"], "list");
    let entries = array(&list, "data");
    assert_eq!(entries.len(), 2);
    for (id, width) in [(BASE, 512), (CODE, 256)] {
        let entry = entries.iter().find(|e| e["id"] == id).context(id)?;
        assert_eq!(
            entry,
            &json!({"id":id,"object":"model","owned_by":"semlar","created":0})
        );
        let request = json!({"input":"retry a failed job","model":entry["id"]});
        let (status, response) = server.post("/v1/embeddings", &request)?;
        assert_eq!(status, 200, "{response}");
        assert_eq!(response["model"], id);
        assert_eq!(array(&response["data"][0], "embedding").len(), width);
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL, curl and pinned base model assets"]
fn indexed_directory_scope_matches_cli_and_http() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root("project")?;
    let dir = "packages/src";
    let target = root
        .join("packages")
        .join("src")
        .join("queue")
        .join("retry.rs");
    let sibling = root.join("packages").join("src-old");
    for path in [
        target.parent().unwrap(),
        &sibling,
        &root.join("literal%_"),
        &root.join("literalXX"),
    ] {
        fs::create_dir_all(path)?;
    }
    let query = "retry_failed_job";
    fs::write(
        &target,
        "fn resume() {\n    if retry_failed_job() {\n        panic!(\"queue retry_failed_job failed\");\n    }\n}\n",
    )?;
    fs::write(
        root.join(dir).join("retry_test.rs"),
        "#[test]\nfn retry_failed_job() {}\n",
    )?;
    // More exact declarations than the default hybrid candidate window.
    for index in 0..24 {
        fs::write(
            sibling.join(format!("job{index}.rs")),
            "pub fn retry_failed_job() {}\n",
        )?;
    }
    for name in ["literal%_", "literalXX"] {
        fs::write(root.join(name).join("item.rs"), "fn marker() {}\n")?;
    }
    fixture.index(BASE, &[&root])?;
    let root = root.to_str().unwrap();
    let server = Server::start(&fixture, BASE)?;
    let unscoped = fixture.json(
        BASE,
        &[
            "search", query, "--root", root, "--kind", "code", "--mode", "lexical", "--limit", "1",
            "--json",
        ],
    )?;
    assert!(
        std::path::Path::new(unscoped["hits"][0]["path"].as_str().unwrap()).starts_with(&sibling)
    );
    for mode in ["lexical", "semantic", "hybrid"] {
        for (command, field) in [("search", "hits"), ("context", "sources")] {
            let mut args = vec![
                command,
                query,
                "--dir",
                "packages/src/",
                "--root",
                root,
                "--kind",
                "code",
                "--mode",
                mode,
                "--limit",
                "1",
                "--rerank",
                "--json",
            ];
            if command == "search" {
                args.push("--explain");
            }
            let cli = fixture.json(BASE, &args)?;
            let (status, http) = server.post(
                &format!("/api/{command}"),
                &json!({
                    "query": query, "root": root, "dir": dir, "kinds": ["code"], "mode": mode,
                    "limit": 1, "rerank": true, "explain": command == "search"
                }),
            )?;
            assert_eq!(status, 200, "{http}");
            assert_eq!(array(&cli, field).len(), 1, "{cli}");
            let hit = &cli[field][0];
            assert_eq!(hit["path"], target.to_str().unwrap());
            assert_eq!(
                (&hit["start_line"], &hit["end_line"]),
                (&json!(1), &json!(5))
            );
            assert_eq!(hit["kind"], "code");
            assert_citation(&fixture, BASE, hit)?;
            if command == "search" {
                if mode == "hybrid" {
                    assert!(
                        hit["explanation"]["diagnostic_boost"]
                            .as_f64()
                            .unwrap_or_default()
                            > 0.0
                    );
                }
                assert_eq!(cli["snapshot"], unscoped["snapshot"]);
                assert_eq!(http["snapshot"], cli["snapshot"]);
                assert_eq!(http[field], cli[field]);
            } else {
                assert_eq!(http, cli);
            }
        }
    }
    let (status, bytes) = server.post(
        "/api/context",
        &json!({
            "query": query, "root": root, "dir": dir, "mode": "lexical", "budget_bytes": 512
        }),
    )?;
    assert_eq!(status, 200, "{bytes}");
    let context = bytes["context"].as_str().unwrap();
    assert!(!context.is_empty() && context.len() <= 512);
    assert_eq!(bytes["budget_unit"], "byte");
    assert_eq!(bytes["used_bytes"], context.len());
    assert!(bytes["tokenizer"].is_null());
    // The command is witnessed here, but its exact declaration is in the sibling.
    let (status, promoted) = server.post(
        "/api/search",
        &json!({
            "query": "why does `queue retry_failed_job` fail after a failed job?", "root": root,
            "dir": dir, "kinds": ["code"], "mode": "hybrid", "rerank": false
        }),
    )?;
    assert_eq!(status, 200, "{promoted}");
    assert_eq!(array(&promoted, "hits").len(), 1);
    assert_eq!(promoted["hits"][0]["path"], target.to_str().unwrap());
    for (dir, count) in [("missing", 0), ("literal%_", 1)] {
        let (status, result) = server.post(
            "/api/search",
            &json!({"query":"marker", "root":root, "dir":dir, "mode":"lexical"}),
        )?;
        assert_eq!(status, 200, "{result}");
        assert_eq!(array(&result, "hits").len(), count);
        if count > 0 {
            assert_eq!(
                result["hits"][0]["path"],
                std::path::Path::new(root)
                    .join(dir)
                    .join("item.rs")
                    .to_str()
                    .unwrap()
            );
        }
    }
    let full = fixture.json(
        BASE,
        &[
            "search", query, "--root", root, "--dir", ".", "--kind", "code", "--mode", "lexical",
            "--limit", "1", "--json",
        ],
    )?;
    assert_eq!(full["hits"], unscoped["hits"]);
    let unregistered = fixture.root("unregistered")?;
    for command in ["search", "context"] {
        for (dir, selected) in [
            ("", Some(root)),
            ("/absolute", Some(root)),
            ("packages/../worker", Some(root)),
            (dir, None),
            (dir, unregistered.to_str()),
        ] {
            let mut args = vec![command, query, "--dir", dir, "--json"];
            let mut body = json!({"query":query, "dir":dir});
            if let Some(selected) = selected {
                args.extend(["--root", selected]);
                body["root"] = json!(selected);
            }
            assert!(
                !fixture.output(BASE, &args, "")?.status.success(),
                "{args:?}"
            );
            let (status, error) = server.post(&format!("/api/{command}"), &body)?;
            assert_eq!(status, 422, "{body}: {error}");
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires PostgreSQL, curl and both pinned model assets"]
fn http_search_and_context_match_filtered_cli_for_each_model_and_mode() -> Result<()> {
    compare_indexed_routes(&[BASE, CODE])
}

fn compare_indexed_routes(models: &[&str]) -> Result<()> {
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
    for &model in models {
        fixture.index(model, &[&root, &other])?;
        let server = Server::start(&fixture, model)?;
        let cli = fixture.json(model, &["status", "--root", root_path, "--json"])?;
        let (status, snapshot) = server.post("/api/status", &json!({"root":root_path}))?;
        assert_eq!(status, 200, "{snapshot}");
        assert_eq!(snapshot, cli);
        let identity = snapshot["model_identity"]
            .as_str()
            .context("indexed identity")?;
        let ready = Command::new("curl")
            .args([
                "-fsS",
                "--max-time",
                "135",
                "-D",
                "-",
                &format!("{}/ready", server.origin),
            ])
            .output()?;
        ensure!(ready.status.success(), "readiness failed for {model}");
        let raw = String::from_utf8(ready.stdout)?;
        let (headers, body) = raw
            .split_once("\r\n\r\n")
            .context("missing readiness body")?;
        assert!(
            headers
                .lines()
                .any(|line| line.split_once(':').is_some_and(|(key, value)| key
                    .eq_ignore_ascii_case("x-semlar-model-identity")
                    && value.trim() == identity))
        );
        let ready: Value = serde_json::from_str(body)?;
        assert_eq!(ready["model"], model);
        assert_eq!(ready["dim"], app::IndexedModel::parse(model)?.dimensions());
        assert_eq!(ready["status"], "ready");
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
            json!({"query": "worker", "root": fixture.temp.path()}),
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
#[ignore = "requires curl, base64 and all three pinned models"]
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
        let token_counts = {
            let tokenizer = app::SearchModel::load(model, &app::search_model_dir(model)?)?;
            texts
                .iter()
                .map(|text| tokenizer.tokens(text))
                .collect::<Result<Vec<_>>>()?
        };
        let server = Server::embeddings(model)?;
        let health = Command::new("curl")
            .args(["-fsS", &format!("{}/health", server.origin)])
            .output()?;
        assert_eq!(
            serde_json::from_slice::<Value>(&health.stdout)?,
            json!({"status":"ok", "model":model, "dim":dim, "load_state":"unloaded"})
        );
        let (status, json) = server.post("/api/embed", &json!({"texts":texts,"kind":"query"}))?;
        assert_eq!(status, 200);
        assert_eq!(json["model"], model);
        assert_eq!(json["dim"], dim);
        let expected: Vec<Vec<f32>> = serde_json::from_value(json["embeddings"].clone())?;
        for (input, rows, tokens) in [
            (json!(texts[0]), &expected[..1], token_counts[0]),
            (json!(texts), expected.as_slice(), token_counts.iter().sum()),
        ] {
            let (status, result) = server.post(
                "/v1/embeddings",
                &json!({
                    "input": input, "model": "text-embedding-3-small", "dimensions": dim
                }),
            )?;
            assert_eq!(status, 200, "{result}");
            assert_eq!(result["model"], model);
            assert_eq!(result["object"], "list");
            assert_eq!(
                result["usage"],
                json!({"prompt_tokens": tokens, "total_tokens": tokens})
            );
            let entries = array(&result, "data");
            assert_eq!(entries.len(), rows.len());
            for (index, (entry, row)) in entries.iter().zip(rows).enumerate() {
                assert_eq!(entry["index"], index);
                assert_eq!(entry["object"], "embedding");
                let vector: Vec<f32> = serde_json::from_value(entry["embedding"].clone())?;
                assert_eq!(&vector, row);
            }
        }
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
        let (status, encoded) = server.post(
            "/v1/embeddings",
            &json!({
                "input": texts, "encoding_format": "base64"
            }),
        )?;
        assert_eq!(status, 200, "{encoded}");
        let entries = array(&encoded, "data");
        assert_eq!(entries.len(), texts.len());
        for (index, bytes) in output
            .stdout
            .chunks_exact(dim * size_of::<f32>())
            .enumerate()
        {
            let mut base64 = Command::new("base64")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            base64.stdin.take().unwrap().write_all(bytes)?;
            let reference = base64.wait_with_output()?;
            assert!(reference.status.success());
            let padded: String = String::from_utf8(reference.stdout)?
                .split_whitespace()
                .collect();
            assert_eq!(
                entries[index],
                json!({"object": "embedding", "index": index, "embedding": padded})
            );
        }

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
fn indexed_endpoints_keep_cross_origin_reads_disabled() -> Result<()> {
    let server = Server::embeddings(BASE)?;
    // Validation responses also pass through the global CORS middleware and need no database.
    for route in ["/api/search", "/api/context"] {
        for method in ["OPTIONS", "POST"] {
            let mut curl = Command::new("curl");
            curl.args([
                "-sS",
                "--max-time",
                "5",
                "-D",
                "-",
                "-o",
                "/dev/null",
                "-X",
                method,
                "-H",
                "Origin: https://client.example",
                "-H",
                "Content-Type: application/json",
            ]);
            if method == "OPTIONS" {
                curl.args([
                    "-H",
                    "Access-Control-Request-Method: POST",
                    "-H",
                    "Access-Control-Request-Headers: content-type",
                ]);
            } else {
                curl.args(["--data-binary", "{}"]);
            }
            let output = curl.arg(format!("{}{route}", server.origin)).output()?;
            assert!(output.status.success());
            let headers = String::from_utf8(output.stdout)?.to_ascii_lowercase();
            if method == "POST" {
                assert!(headers.lines().next().unwrap().contains("422"), "{headers}");
            }
            assert!(
                !headers.contains("access-control-allow-origin:"),
                "{headers}"
            );
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires curl"]
fn embeddings_reject_invalid_requests_with_openai_errors() -> Result<()> {
    let server = Server::embeddings(BASE)?;
    for body in [
        json!({}),
        json!({"input": ""}),
        json!({"input": []}),
        json!({"input": ["valid", " "]}),
        json!({"input": "a\u{0}b"}),
        json!({"input": vec!["x"; 257]}),
        json!({"input": [1, 2]}),
        json!({"input": [[1, 2]]}),
        json!({"input": "x", "encoding_format": "binary"}),
        json!({"input": "x", "encoding_format": {"base64": null}}),
        json!({"input": "x", "dimensions": 256}),
        json!({"input": "x", "model": 3}),
        json!(["x"]),
    ]
    .into_iter()
    .map(|body| body.to_string())
    .chain(["{invalid".into()])
    {
        let (status, response) = server.raw_post("/v1/embeddings", &body)?;
        assert_eq!(status, 400, "{body}: {response}");
        let error = &response["error"];
        assert_eq!(error["type"], "invalid_request_error");
        assert!(error["message"].as_str().is_some_and(|s| !s.is_empty()));
    }
    for name in ["", "unknown", "text-embedding-3-smal", "potion-typo"] {
        let (status, body) = server.post("/v1/embeddings", &json!({"input":"x", "model":name}))?;
        assert_eq!(status, 400, "{name:?}: {body}");
        assert_eq!(body["error"]["param"], "model");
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
    let embeddings = chunks
        .iter()
        .find(|chunk| {
            chunk["text"]
                .as_str()
                .is_some_and(|text| text.contains("You get one vector per note, ready to compare."))
        })
        .context("embeddings quickstart passage")?;
    assert_eq!(embeddings["symbol"], "Get embeddings for your app");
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

#[test]
#[ignore = "requires curl and pinned base assets"]
fn rank_matches_embed_without_postgres() -> Result<()> {
    let server = Server::embeddings(BASE)?;
    let query = "resume a queued task";
    let texts = ["bake a loaf of bread", query, "restart a failed job", query];
    let (status, queries) = server.post(
        "/api/embed",
        &json!({"kind":"query","texts":[query],"model":BASE}),
    )?;
    assert_eq!(status, 200, "{queries}");
    let (status, docs) = server.post("/api/embed", &json!({"texts":texts,"model":BASE}))?;
    assert_eq!(status, 200, "{docs}");
    let q: Vec<f64> = serde_json::from_value(queries["embeddings"][0].clone())?;
    let docs: Vec<Vec<f64>> = serde_json::from_value(docs["embeddings"].clone())?;
    let mut expected: Vec<_> = docs
        .iter()
        .enumerate()
        .map(|(index, doc)| {
            let score: f64 = q.iter().zip(doc).map(|(a, b)| a * b).sum();
            (index, score)
        })
        .collect();
    expected.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));

    let (status, ranked) = server.post("/api/rank", &json!({"query":query,"texts":texts}))?;
    assert_eq!(status, 200, "{ranked}");
    assert_eq!(ranked["model"], BASE);
    assert_eq!(ranked.as_object().unwrap().len(), 2);
    let results = array(&ranked, "results");
    assert_eq!(results.len(), texts.len());
    for (row, (index, score)) in results.iter().zip(expected) {
        assert_eq!(row.as_object().unwrap().len(), 2);
        assert_eq!(row["index"], index);
        assert!((row["score"].as_f64().context("missing score")? - score).abs() <= 1e-6);
    }

    for count in [1, 256] {
        let (status, ranked) = server.post(
            "/api/rank",
            &json!({"query":query,"texts":vec![query; count]}),
        )?;
        assert_eq!(status, 200, "{ranked}");
        assert_eq!(array(&ranked, "results").len(), count);
    }
    Ok(())
}

#[test]
fn rank_validates_input_before_loading_model() -> Result<()> {
    let data = tempfile::tempdir()?;
    let server = discovery_server(data.path())?;
    for invalid in [
        json!({"query":"q","texts":[]}),
        json!({"query":"q","texts":vec!["a"; 257]}),
        json!({"query":"  ","texts":["a"]}),
        json!({"query":"\u{1}","texts":["a"]}),
        json!({"query":"q","texts":["a"," "]}),
        json!({"query":"q","texts":["\u{1}"]}),
        json!({"query":"q","texts":["a"],"model":"unknown"}),
    ] {
        assert_eq!(server.post("/api/rank", &invalid)?.0, 422, "{invalid}");
    }
    let (status, error) = server.post("/api/rank", &json!({"query":"q","texts":["a"]}))?;
    assert_eq!(status, 503);
    assert_eq!(
        (status, error),
        server.post("/api/embed", &json!({"texts":["a"]}))?
    );
    Ok(())
}

#[test]
#[ignore = "requires curl and pinned base and retrieval assets"]
fn embeddings_route_by_model_and_recover_when_assets_arrive() -> Result<()> {
    let data = tempfile::tempdir()?;
    let base = app::search_model_dir(BASE)?;
    let retrieval = app::search_model_dir(app::RETRIEVAL_MODEL)?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_semlar"));
    command
        .env("XDG_DATA_HOME", data.path())
        .env("SEMLAR_MODEL", BASE)
        .env("SEMLAR_MODEL_DIR", &base)
        .env("DATABASE_URL", "postgresql://127.0.0.1:1/unused");
    let server = Server::launch(command)?;
    let sample = "Café δ";
    let request = json!({"input": sample, "model": app::RETRIEVAL_MODEL});
    let (status, body) = server.post("/v1/embeddings", &request)?;
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["error"]["code"], "model_unavailable");
    let native = json!({"texts":[sample], "model": app::RETRIEVAL_MODEL});
    assert_eq!(server.post("/api/embed", &native)?.0, 503);
    let (status, default) = server.post(
        "/v1/embeddings",
        &json!({"input":sample,"model":"text-embedding-3-small"}),
    )?;
    assert_eq!(status, 200);
    assert_eq!(default["model"], BASE);

    let installed = data.path().join("sem-rs/models").join(app::RETRIEVAL_MODEL);
    fs::create_dir_all(&installed)?;
    for asset in ["model.safetensors", "tokenizer.json", "config.json"] {
        fs::copy(retrieval.join(asset), installed.join(asset))?;
    }
    for (model, dir) in [(app::RETRIEVAL_MODEL, retrieval), (BASE, base)] {
        let reference = app::SearchModel::load(model, &dir)?;
        let expected = reference.embed_batch(&[sample.to_owned()])?;
        let req = json!({"input":sample, "model":model});
        let (status, body) = server.post("/v1/embeddings", &req)?;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["model"], model);
        let vector: Vec<f32> = serde_json::from_value(body["data"][0]["embedding"].clone())?;
        assert_eq!(vector, expected[0]);

        let req = json!({"texts":[sample],"model":model});
        let (status, body) = server.post("/api/embed", &req)?;
        assert_eq!(status, 200);
        assert_eq!(body["model"], model);
        let vector: Vec<f32> = serde_json::from_value(body["embeddings"][0].clone())?;
        assert_eq!(vector, expected[0]);
        for (endpoint, req) in [
            ("/api/embed", req),
            (
                "/api/rank",
                json!({"query":sample,"texts":[sample],"model":model}),
            ),
            ("/v1/embeddings", json!({"input":sample,"model":model})),
        ] {
            let headers = Command::new("curl")
                .args([
                    "-fsS",
                    "-D",
                    "-",
                    "-o",
                    "/dev/null",
                    "-H",
                    "Content-Type: application/json",
                    "--data-binary",
                    &req.to_string(),
                    &format!("{}{endpoint}", server.origin),
                ])
                .output()?;
            assert!(headers.status.success());
            assert!(String::from_utf8(headers.stdout)?.lines().any(|line| {
                line.split_once(':').is_some_and(|(key, value)| {
                    key.eq_ignore_ascii_case("x-semlar-model-identity")
                        && value.trim() == reference.identity()
                })
            }));
        }
    }
    let (status, body) = server.post(
        "/v1/embeddings",
        &json!({"input":sample,"model":"potion-retrival-32M"}),
    )?;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["param"], "model");
    assert_eq!(
        server
            .post("/api/embed", &json!({"texts":[sample],"model":"unknown"}))?
            .0,
        422
    );
    Ok(())
}

#[test]
fn audit_http_root_validation_with_directory_without_database() -> Result<()> {
    let data = tempfile::tempdir()?;
    let file = data.path().join("file");
    fs::write(&file, "not a directory")?;
    let missing = data.path().join("missing");
    let server = discovery_server(data.path())?;
    for route in ["/api/search", "/api/context"] {
        for root in [&missing, &file] {
            for dir in [".", "child"] {
                let body = json!({"query":"example", "mode":"lexical", "budget_bytes":512, "root":root, "dir":dir});
                let (status, response) = server.post(route, &body)?;
                assert_eq!(status, 422, "{route} {body}: {response}");
                assert!(
                    response
                        .to_string()
                        .contains("root must be an existing directory"),
                    "{response}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn context_rejects_conflicting_budgets_without_assets_or_database() -> Result<()> {
    let data = tempfile::tempdir()?;
    let server = discovery_server(data.path())?;
    let (status, body) = server.post(
        "/api/context",
        &json!({"query": "example", "mode": "lexical", "budget": 100, "budget_bytes": 512}),
    )?;
    assert_eq!(status, 422, "{body}");
    Ok(())
}
