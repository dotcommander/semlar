# Semlar

Semlar searches local source code and project notes. Give it a question, a diagnostic, or a Git diff and it returns indexed passages with file paths, line numbers, and handles you can look up again. It runs locally with SQLite, Tree-sitter, and a compact embedding model.

## Build and try it

You need Rust 1.88 or newer, Cargo, a C/C++ build toolchain, Python 3, and curl. From a source checkout, build the CLI and prepare the default model. Setup downloads missing model files and verifies their pinned SHA-256 digests. You can supply existing model files with `./scripts/setup-model --source /path/to/files`.

```sh
git clone https://github.com/dotcommander/semlar.git
cd semlar
cargo build --release --locked --bin semlar
./scripts/setup-model
./target/release/semlar index ./src
./target/release/semlar search 'how are stale citations checked?' --limit 3
```

To put the command on your Cargo binary path, run `cargo install --locked --path . --bin semlar`. The examples below use the installed command. Existing integrations can also build the compatibility executable with `cargo build --release --locked --bin sem`.

## Find and cite source

```sh
semlar index /path/to/project-a /path/to/project-b
semlar search 'where does the worker schedule a retry?' --kind code --limit 5 --json
semlar context 'what happens when a retry fails?' --budget 1200 --json
semlar refs QUEUE_CONNECTION
```

Use a handle from a search result to retrieve the indexed excerpt or navigate the file. Replace the sample handle variable with a value from your result.

```sh
semlar get "$handle" --context-lines 4
semlar outline "$handle"
semlar analog "$handle" --root /path/to/project-b
```

| Command | What it returns |
|---|---|
| `index` | Indexes the supplied non-overlapping roots. With no arguments it refreshes all registered roots. A successful refresh publishes one SQLite transaction. |
| `search` | Ranked passages with their source location and handle. Choose hybrid, lexical, semantic, or fusion ranking. Repeat `--kind` to combine code, tests, and notes. |
| `context` | Cited excerpts packed to a token budget, measured by the selected model's tokenizer. |
| `get` | The exact indexed excerpt. Extra context lines require the current file to match its indexed hash. |
| `outline` | Declarations in the cited file, plus tests with an unambiguous direct call in the same root. |
| `analog` | Likely counterparts in a second indexed checkout with signatures, excerpts, and available direct tests. Similarity is a clue to inspect. |
| `refs` | Exact, case-sensitive literal references, grouped by code, test, and note. Use `semlar refs -- --flag` for a leading dash. |
| `trace` | The most specific file/line or message evidence in a diagnostic, with a matched fragment and citation. Returns an empty list when evidence is insufficient. |
| `review-context` | Changed declarations, directly calling tests, and lexical mentions for a unified Git diff. JSON reports unmatched hunks, omitted sources, and measured tokens. |
| `relocate` | Ranked current citations for a retired handle within its original root. Candidate reasons include exact content and matching signatures. |
| `serve` | A local HTTP endpoint for health checks and batched embeddings. |

### Diagnostics and diffs

```sh
cargo test 2>&1 | semlar trace --json
semlar index "$PWD"
git diff | semlar review-context --root "$PWD" --budget 1500 --json
semlar relocate "$old_handle" --json
```

Refresh the repository after editing so the new side of the diff matches indexed source. Hunks with only deletions have no new-side declaration. Relocation keeps metadata for up to 10,000 retired citations across the database. Older handles can fall outside that history.

### Storage and language support

The default database is `${XDG_CACHE_HOME:-$HOME/.cache}/sem-rs/<model>.sqlite3`. Use the same `--db PATH` for indexing and querying a separate database. The index contains excerpts of the source you select, including canonical paths. Indexes and queries stay local after model setup.

The default model is `potion-base-32M`. Models live under `${XDG_DATA_HOME:-$HOME/.local/share}/sem-rs/models`. For the code model, run `./scripts/setup-model --model potion-code-16M-v2`, then pass `--model potion-code-16M-v2` to the index and query commands. The default directory names preserve existing Sem indexes and models. `get`, `outline`, `refs`, `trace`, `analog`, and `relocate` can read a prepared index without loading the model.

Tree-sitter extracts declarations from Rust, Go, TypeScript/TSX, JavaScript/JSX, and PHP. Markdown uses headings. Other supported text files use bounded excerpts. Call relationships are syntactic. Aliases, dynamic dispatch, and ambiguous names can require manual inspection.

### HTTP and Rust

```sh
semlar serve --addr 127.0.0.1:8787
# From another terminal
curl -s http://127.0.0.1:8787/health
curl -s http://127.0.0.1:8787/embed -d '{"texts":["retry the queued job"]}'
```

The default HTTP model returns 512 components per input. The Rust library target is named `sem`. A sibling Cargo project can use `sem = { package = "semlar", path = "../semlar" }` and call `sem::SearchIndex` or `sem::Embedder` in process.

## Development

```sh
cargo test --locked --test trace --test analog --test evidence
./scripts/setup-model
cargo test --locked --test review_context
```

Model-backed checks use pinned assets. Tests that explicitly exercise the code model also require `./scripts/setup-model --model potion-code-16M-v2`. The ignored tokenizer comparison accepts an external oracle via `SEM_TOKEN_ORACLE`. The oracle takes the tokenizer path as its sole argument and maps JSON strings on stdin to JSON token-ID arrays on stdout, one per line.

## License

Semlar is MIT licensed. The source includes a modified copy of Model2Vec and a Go-derived sorting implementation with their own notices. Model weights are obtained separately during setup. [MIT license](LICENSE) · [Third-party notices](THIRD_PARTY.md)
