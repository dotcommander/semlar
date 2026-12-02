# Semlar

Semlar searches local source code and notes and returns passages with a file, line range, and citation handle. Semlar 0.2 runs as a Laravel for Rust application. PostgreSQL stores the source index and its vectors. Both supported encoders run locally.

## Build and try it

Use Rust 1.99 or later, Cargo, a C/C++ toolchain, Python 3, curl, and PostgreSQL with pgvector installed on the server. The database role needs to create the application tables. Have the database owner enable the `vector` extension first if the application role lacks that privilege.

From this checkout, prepare the pinned base model and create a dedicated database. These examples use the local PostgreSQL role associated with your login. Set the host, role and credentials in `DATABASE_URL` for your installation.

```sh
cargo build --release --locked --bin semlar
export PATH="$PWD/target/release:$PATH"
./scripts/setup-model
createdb semlar
export DATABASE_URL="postgresql://localhost/semlar"
semlar migrate --force
semlar index "$PWD"
semlar search 'embedding' --mode lexical --limit 3 --json
```

To switch to the code encoder, prepare it and build its index in the same database. Keep the same model selection for subsequent queries and evidence commands.

```sh
./scripts/setup-model --model potion-code-16M-v2
export SEMLAR_MODEL=potion-code-16M-v2
semlar index "$PWD"
semlar search 'embedding' --mode hybrid --limit 3
```

The default `potion-base-32M` encoder produces 512 values. `potion-code-16M-v2` produces 256. The setup script verifies the pinned asset checksums. It also accepts `--source /path/to/assets`. The model directory defaults to `${XDG_DATA_HOME:-$HOME/.local/share}/sem-rs/models/<model>`. Set `SEMLAR_MODEL_DIR` to point at a prepared model directory. Exact evidence commands can read an existing index while the model assets are offline.

### Rebuild an index from 0.1

Keep your 0.1 binary and original SQLite database for resolving citations from that version. Create a fresh PostgreSQL database, run the migration above, then index the same non-overlapping source roots using 0.2. Run this once for each model you use.

```sh
semlar index /path/to/project-a /path/to/project-b --json
semlar search 'retry pending job' --limit 5 --json
```

Use the handles returned by the rebuilt index in subsequent commands. The migration works entirely in PostgreSQL. The executable for 0.2 is `semlar`.

### Upgrade an existing PostgreSQL index

After rebuilding 0.2, run `semlar migrate --force` on the existing database. The migrations build a weighted term index for each model and move externally stored vectors into the passage rows for faster cosine scans. They reuse the existing embeddings and preserve citation handles. Schedule the upgrade between refreshes and allow disk space for the term indexes and rewritten rows. PostgreSQL locks the passage tables during the upgrade.

## From a command to a citation

1. **Startup.** `src/main.rs` calls the application builder in `src/app.rs`. Laravel discovers the console commands, registers the migrations and HTTP routes, and binds a single lazy encoder. The same service supplies vectors to Laravel Search through `app.search().embed_with`.
2. **Index.** The `index` command receives the encoder through Laravel injection. The refresh service in `src/store.rs` locks the selected model for the transaction, checks file hashes, and asks `src/passages.rs` to extract declarations and call names. The passage records carry their original path, lines and text.
3. **Embed and commit.** The base and code passage models declare separate searchable tables and fixed vector dimensions in `src/models/mod.rs`. During refresh, Semlar suppresses automatic search synchronization. It reuses cached vectors and explicitly calls Laravel Search to synchronize batches needing inference. Each synchronization batch copies its vectors into the embedding cache in one database statement. PostgreSQL commits passages, vectors, calls and retired citations together. An unchanged refresh reports zero new embeddings.
4. **Search.** The `search` command calls the model's Laravel search builder in `src/retrieval.rs`. Source-kind and root filters restrict the candidates. Laravel calls the registered PostgreSQL search driver in `src/search_engine.rs`. Lexical search ranks matching terms with BM25 and gives source identifiers extra weight. Semantic search ranks by cosine similarity over the selected model’s vectors. Hybrid search combines the two rankings with matches in symbols, signatures, paths and passage text. For questions about tests or callers, it also uses recorded calls to unambiguous declarations. Semlar reads the ordered keys from Laravel Search, loads the citation fields with Laravel’s query builder in the same transaction, and returns the hits in key order.
5. **Resolve.** Copy a result's `handle` into `semlar get "$handle" --json`. The command verifies the handle and returns the indexed text. With `--context-lines`, it also verifies the current file hash before showing surrounding lines.

## Workflows

| Command | Result |
|---|---|
| `index [ROOT ...]` | Refresh selected roots together. Omit roots to refresh all roots registered for the selected model. |
| `search QUERY` | Ranked passages. Use `--mode lexical\|semantic\|hybrid`, `--root PATH`, repeatable `--kind code\|test\|note`, and `--limit N`. |
| `context QUERY` | Deduplicated cited excerpts that fit `--budget N` tokens, including headings. Accepts the same search filters. |
| `get HANDLE` | Indexed excerpt with optional verified surrounding lines. |
| `outline HANDLE` | Declarations in the file and tests with an unambiguous direct call in its root. |
| `analog HANDLE --root PATH` | Possible counterparts in another indexed root, with vector similarity, source, and available tests. |
| `impact HANDLE` | Cited direct callers and tests grouped by file in the handle’s root. A shared name lists all candidate declarations and marks the matches ambiguous. |
| `refs LITERAL` | Case-sensitive references grouped by code, test and note. For a leading dash, use `refs -- --flag`. |
| `trace [DIAGNOSTIC]` | A verified file/line match or a supported message emitter. Reads stdin when the argument is omitted. |
| `review-context` | Cited review material for a unified diff on stdin, with unmatched hunks reported separately. |
| `relocate HANDLE` | Current citation or suggested replacements from the selected model's last 10,000 retired citations. |

Each workflow supports `--json`. Use `--limit` to set the result count. Laravel reserves `-n` for non-interactive invocation. In search JSON, `score` is the reciprocal of the result’s one-based rank. Batch search reads one query per line and emits one JSON object per query. Index the new side of a patch before requesting review context.

```sh
printf '%s\n' 'retry job' 'queue worker' | semlar search --stdin --json
cargo test 2>&1 | semlar trace --json
semlar index "$PWD"
git diff | semlar review-context --root "$PWD" --budget 1500 --json
```

Use `semlar search QUERY --explain` to inspect the lexical and semantic ranks, symbol/signature word overlap, and caller or test contributions behind each hit. With `--json`, each hit gains an `explanation` field. An absent rank means that passage had no place in the returned candidate window for that leg. Hybrid engine scores are distinct from the reciprocal position in the top-level `score` field.

Passage reranking is opt-in for both models. Use `--rerank` with hybrid `search` or `context` to compare neighboring passages when the first-ranked file occupies multiple places in the first five results. The reranker preserves those file positions and can bring the opening of a split declaration into view. Use `--rerank=false` to disable it explicitly.

Tree-sitter extracts declarations from Rust, Go, TypeScript/TSX, JavaScript/JSX, and PHP. Markdown uses headings. Other supported text files use bounded excerpts. Call relationships are syntactic. Alias resolution and dynamic dispatch may require inspecting the cited source.

## HTTP

Start the server by running the binary without arguments. Set the bind address and port through Laravel's environment settings. For a non-loopback hostname, configure the public origin with `APP_URL`.

```sh
SERVER_HOST=127.0.0.1 SERVER_PORT=8787 semlar
# In a second terminal
curl -s http://127.0.0.1:8787/health
curl -s http://127.0.0.1:8787/api/embed \
  -H 'Content-Type: application/json' \
  -d '{"texts":["retry the queued job"],"kind":"query"}'
```

The embedding endpoint accepts 1–256 nonempty strings per request and returns one vector per input, in order. Send several passages in one request to use the shared CPU worker pool. The default response is JSON. For numerical clients, set `format` to `f32le` to receive a packed matrix. For example, with your texts in `batch.json`:

```sh
# batch.json contains {"texts":["first passage","second passage"],"format":"f32le"}
curl --fail-with-body -sS http://127.0.0.1:8787/api/embed \
  -H 'Content-Type: application/json' --data-binary @batch.json \
  -D embedding-headers.txt -o embeddings.f32
```

The body contains consecutive rows of little-endian IEEE 754 float32 values. Read the shape from `X-Semlar-Count` and `X-Semlar-Dim`, and the model and input kind from `X-Semlar-Model` and `X-Semlar-Kind`. For example, NumPy can read it with `numpy.fromfile("embeddings.f32", dtype="<f4").reshape(count, dim)`. The base model has 512 dimensions and the code model has 256.

The same server exposes `POST /api/search` and `POST /api/context`. Both return indexed source excerpts and use the same retrieval, filters and citations as the CLI. Send `query` and optionally `mode`, `kinds`, `root`, `limit` (1–1000, default 10), and `rerank`. Search accepts `explain`. Context accepts a token `budget` (default 2000).

```sh
curl -s http://127.0.0.1:8787/api/search -H 'Content-Type: application/json' \
  -d '{"query":"Which tests call retry_pending_job?","kinds":["test"],"explain":true}'
curl -s http://127.0.0.1:8787/api/context -H 'Content-Type: application/json' \
  -d '{"query":"retry a pending job","mode":"hybrid","budget":600}'
```

## Verification

The PostgreSQL fixtures use the actual application binary. They require both pinned models and a local role that can create test databases. Set `SEMLAR_TEST_ADMIN_URL` to change the administrative connection.

```sh
cargo test --locked --test store_refresh --test search_context --test evidence \
  --test analog --test trace --test relocate --test review_context --test impact --test http_search -- --ignored
```

The frozen retrieval benchmark compares both versions on the same questions and source files. [Benchmark results](BENCHMARK.md)

## License

Semlar uses the MIT license. The vendored Model2Vec implementation and Go-derived sorting code retain their notices. Model assets are obtained separately. [License](LICENSE) · [Third-party notices](THIRD_PARTY.md)
