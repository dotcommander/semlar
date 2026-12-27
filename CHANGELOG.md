# Release notes

## 0.11.0

- **Default port `8787`:** `semlar serve` now defaults to `127.0.0.1:8787` to match service manifests and avoid colliding with services on port `8000`.
- **OpenAI `/v1/embeddings` `input_type`:** Pass `"input_type": "query"` or `"document"` (default) to select role encoding. Invalid values return HTTP `400` with `param: "input_type"`.
- **Unified `semlar review`:** Removed the separate `semlar-review` binary and `semlar review-context` subcommand. Use `semlar review --require-index` (defaults to a `2000`-token budget) to fail non-zero unless index coverage is `"complete"`. `semlar get patch1-... --patch FILE` remains offline.
- **In-process offline search:** `semlar find` and `semlar ask` now search supported files in-process using `ignore` + `regex::bytes` with no external `rg` binary required. Removed `--rg-json`, `--function-context` flags (bounded function context is automatic), and hardcoded retry/termination synonym tables.
- **`call_occurrences` replaces `passage_calls`:** All syntactic call lookups (`impact`, `outline`, `review`, hybrid `related_passages`) now match `call_occurrences` against passage byte ranges, removing per-call upsert writes during indexing. Added `ensure_exact_index` guards and a cleanup migration dropping `passage_calls`.
- **Self-contained CPU embeddings:** Removed `MlxEncoder`, `gemma_passages`, `benchmark-gemma2`/`frozen-benchmark` features, and `get-batch`. Added a cleanup migration dropping `gemma_passages` tables and triggers. Folded legacy `Embedder` into `SearchModel` with shared batch validation.
- **Simpler hybrid ranking:** Removed the Semlar-specific `named_command` promotion pass (restoring the fast 20-candidate SQL window for first-page queries) and added `ensure!(` / `require!(` to diagnostic error-guard scoring under `--rerank`.
- **Documentation:** Rewrote `README.md` and `docs/{setup,commands,http,services}.md` with task-first navigation tables, copy-paste examples, and updated defaults.

**Upgrade from 0.10.1:** Run `semlar migrate --force` (drops legacy `passage_calls` and `gemma_passages` tables if present) and refresh existing roots with `semlar index` so exact call lookups use `call_occurrences`.

## 0.10.1

- `semlar watch` retries failed scans and settings lookups without waiting for another edit. The delay starts at 250 ms and doubles up to 30 seconds.
- `--strict-root` now overrides global search defaults. Choose either `--strict-root` or `--all-roots`, not both. HTTP search and context validate the root even with a directory filter.
- `semlar forget` matches absolute paths exactly, so retrying after a move cannot remove the target of a replacement symlink.
- Model repairs preserve unrelated files that arrive during installation. Replace registered models using the original ID spelling. Semlar reclaims unreferenced managed assets and checks embedding dimensions against the model serving the request.
- Review limits the total path bytes across patch hunks to 8 MiB. Indexing limits expanded passage metadata to 8 MiB per file.

## 0.10.0

- Use `semlar list` to find commands and `semlar config` to keep settings across shell sessions. Use `semlar watch` to keep a registered root current as files change.
- Search Python and Markdown with structural context. Indexed search tracks root freshness and uses tighter byte limits for review context.
- Register local Model2Vec assets for embeddings. The API documents model selection, readiness, and truncation behavior.
- See [service setup](docs/services.md) for launchd, systemd, and Docker configurations.

## 0.9.0

- **Upgrade:** Bare `semlar` now prints the quick guide and exits successfully. Change server startup commands, launchd jobs and systemd services to `semlar serve`.

- Review unified diffs offline with `semlar review`. Reopen exact patch hunks with `semlar get HANDLE --patch FILE`.
- Locate exact, indexed call occurrences with `semlar trace --call NAME`. Apply pending migrations and refresh older indexes to populate call locations.
- Scope indexed search to a directory with `--dir`. Search and review use more precise declaration and test evidence.
- Refresh registered roots independently when index settings have not changed. A failing root retains its previous generation.
- Run `semlar -h` for a terminal-colored guide by task, including how to start the embedding server on another port. Use `semlar list` for the full catalog or `semlar help COMMAND` for command options. [Server setup](docs/setup.md#start-the-embedding-server-on-a-different-port)
- Rank current ripgrep matches with `semlar search --rg-json`. Add `--function-context` to read the enclosing Rust function and see which lines matched. Lexical mode works without a model or database. [Command examples](docs/commands.md#rank-a-ripgrep-result-set) · [Accuracy checks](docs/retrieval-accuracy.md#rust-function-context)

## 0.8.1

- The Apple Silicon archive uses neutral ownership and permissions. The packager checks its six members and scans the executable for local build paths before publication.
- Run the [public retrieval benchmark](BENCHMARK.md#run-the-public-benchmark) against three source files from this tag with both pinned models.
- The [patch-review examples](docs/commands.md#review-a-patch) use the Homebrew-installed `semlar` executable to review diffs and reopen saved patch citations.

## 0.8.0

- Install on Apple Silicon macOS with `brew install dotcommander/tap/semlar`.
- Ask local questions offline with `semlar ask` or `semlar find --ask`. The executable matches question terms directly and preserves the cited source bytes. Regex searches still use ripgrep.

## 0.7.0

- Ask one question before or after indexing with `semlar ask 'When do retries stop?'`. Open the reported path and line range from the directory where you ran the command.
- Run `semlar index .` to apply pending database migrations and install missing model assets interactively. Unattended runs print the manual setup command when a prerequisite is missing.

## 0.6.0

- Interactive indexed searches select the nearest registered checkout. Use `--all-roots` for global results.
- Start `semlar serve` to install a missing default-location model and print a two-text embedding request.

## 0.5.0

- Ask a question in a checkout with `semlar find --ask 'When do retries stop?'`. The command uses ripgrep and prints the best matching source excerpt. Supply a regex to narrow the candidates.

## 0.4.0

- Search a registered root against a committed index generation. Scoped search and clustering return that generation, source SHA-256 digests, and byte and line ranges. Inspect the index with `semlar status --root ROOT` or `POST /api/status`.
- Index Markdown and plain text with `index --notes-only ROOT`. Ignore rules apply by default. `--include-ignored` and `--respect-ignores` change the policy on an explicitly named root.
- Group passages by cosine similarity with `semlar cluster`. Each passage keeps its own citation. Scope `refs` and `trace` to a registered root with `--root`. Use `semlar forget ROOT` to retire a registration after moving or deleting its source directory.
- Use the companion `semlar-review` CLI to retrieve context for a diff or verify a patch citation. Existing `semlar review-context` and `semlar get HANDLE --patch FILE` commands remain available.
- Select the local encoder per embedding request and read its identity from `X-Semlar-Model-Identity`. On `/v1/embeddings`, `text-embedding-3-small` selects the server default. Unknown names return HTTP 400.
- Browser clients now need a same-origin path to the indexed HTTP endpoints. Local CLI and direct HTTP requests continue to work.
- Keep Potion Code v2 as the recommended model for cited code search. The [CPU embedding comparison](BENCHMARK.md#winter-2026-cpu-embedding-comparison) reports where Granite and Bekko helped and where they fell short.

**Upgrade from 0.3.0.** Apply the database migrations before starting the new service. Refresh existing roots to populate generations and citation offsets. [Upgrade instructions](docs/setup.md#upgrade-a-running-search-service)

## 0.3.0

- Split documents with `POST /api/chunk`. Each chunk includes its token count, exact UTF-8 byte offsets, and source line range. No database is required.
- Select `potion-retrieval-32M` for local embeddings and chunking. Code indexing and search still use the base or code model. If you switch embedding models, regenerate stored vectors even when the dimensions match.
- Use `--rerank --explain` to surface matching error guards for diagnostic queries. Hybrid search can also find command implementations and their direct supporting calls for questions that name a command.
- Refresh unchanged files with fewer database queries. Exact references and citation relocation read candidate rows in batches, and patch review verifies new-side lines against indexed source.

## 0.2.0

Semlar now runs on Laravel for Rust with PostgreSQL and pgvector. The CLI and HTTP server share a local encoder and a transactional search index.

- Search source with lexical, semantic, or hybrid ranking. Use `--explain` to inspect a hit and `--rerank` to improve passage selection within the highest-ranked file.
- Use `semlar impact HANDLE` to list cited direct callers and tests. The HTTP API also serves search and token-budgeted context.
- Batch up to 256 texts at `POST /api/embed`. JSON is the default. Numerical clients can request little-endian float32 with `"format":"f32le"`.

**Upgrading from 0.1** requires a fresh PostgreSQL index. Keep the old SQLite database and binary to resolve existing citations. Enable pgvector, set `DATABASE_URL`, run `semlar migrate --force`, then reindex your source roots for each model. Invoke the `semlar` binary without arguments to start the server. Update clients using the old `/embed` route or the `sem` executable. [Build and migration guide](docs/setup.md#rebuild-an-index-from-01)

## 0.1.0

Semlar's first public source release brings local code search and source citations to the command line.

- Index multiple checkouts and search them with SQLite full-text ranking, local embeddings, or both. Pack results into a token budget for code review or an assistant.
- Follow a diagnostic to an indexed line, find exact references to a config key or flag, and turn a unified diff into cited review context.
- Navigate declarations and directly calling tests, compare likely counterparts across checkouts, and recover a moved citation from retained index history.
- Run batched embeddings through a loopback HTTP server or use the Rust library in process.

Build from source using the locked Cargo dependencies and prepare the pinned model with the setup script. Existing users can keep their indexes, model directories, and the `sem` compatibility executable. [Build and setup](README.md#build-and-try-it)
