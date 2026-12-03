# Command guide

## Find a passage

```sh
semlar search 'how do we roll back a failed refresh?' --limit 5
```

Hybrid search is the default. Use `--mode lexical` for terms in the source or `--mode semantic` for similar wording. Narrow the search with `--root PATH` or `--kind code`, `--kind test`, or `--kind note`.

| When you want to… | Run |
|---|---|
| Find exact uses of a flag | `semlar refs -- --budget` |
| Get cited text that fits a token budget | `semlar context 'index refresh' --budget 600` |
| See why a passage ranked highly | `semlar search 'index refresh' --explain` |
| Compare neighboring passages in the top-ranked file | `semlar search 'index refresh' --rerank` |

For a report such as “config validation rejected request_timeout,” try
`semlar search 'config validation rejected request_timeout' --rerank --explain`.
When a queried identifier appears in a condition followed by an error, hybrid
search can promote the matching code across up to three files. The explanation
shows the guard's contribution. Explicit requests for tests keep test-intent ranking.

## Follow a citation

Replace `HANDLE` with a citation from your search results.

| When you want to… | Run |
|---|---|
| Read the excerpt and three surrounding lines | `semlar get HANDLE --context-lines 3` |
| See declarations and directly calling tests in its file | `semlar outline HANDLE` |
| Find its direct callers and tests across the indexed root | `semlar impact HANDLE` |
| Look for a counterpart in another indexed project | `semlar analog HANDLE --root /path/to/other-project` |
| Find possible replacements for an old citation | `semlar relocate HANDLE` |

Call relationships come from syntax. If multiple declarations share a name, inspect the cited candidates. Relocation searches the selected model's last 10,000 retired citations.

## Work with more than one project

```sh
semlar index /path/to/app /path/to/library
semlar search 'retry policy' --root /path/to/library
```

Use separate, non-overlapping roots. Run `semlar index` with no paths to refresh every registered root for the selected model. An unchanged refresh computes zero new embeddings.

## Use results in a script

Each workflow accepts `--json`. Batch search reads one query per line and writes one JSON object per query.

```sh
printf '%s\n' 'retry policy' 'queue worker' | semlar search --stdin --json
```

In search JSON, `score` is the reciprocal of the result's position. Add `--explain` for lexical and semantic ranks, word overlaps, and caller or test contributions. For diagnostic and diff input, see the [trace and review examples](../README.md#pick-a-task).

<details>
<summary>How a command becomes a citation</summary>

1. Laravel registers the commands, routes, migrations and lazy encoder in [app.rs](../src/app.rs).
2. The indexer extracts declarations and calls from Rust, Go, TypeScript/TSX, JavaScript/JSX and PHP. It uses headings for Markdown and bounded excerpts for other supported text. [Passage extraction](../src/passages.rs)
3. Laravel Search batches the passages that need inference. PostgreSQL commits passages, vectors, call relationships and retired citations together. [Index refresh](../src/store.rs)
4. Search filters by root and kind, then ranks passages using term weights, cosine similarity or both. The CLI loads the cited excerpts in ranked order. [Search driver](../src/search_engine.rs)
5. `get` resolves the handle to indexed text. When you request surrounding lines, it also verifies the current file hash. [Citation lookup](../src/evidence.rs)

</details>

<details>
<summary>Run the PostgreSQL integration checks</summary>

Run `scripts/dogfood` from this checkout to exercise the CLI on Semlar's own source. It starts with exact lookup and works up to a multi-file patch review. Each stage creates a disposable PostgreSQL database and uses the pinned base model. The local PostgreSQL role needs permission to create databases.

Prepare both pinned models and a local PostgreSQL role that can create test databases. Set `SEMLAR_TEST_ADMIN_URL` to use a different administrative connection.

```sh
cargo test --locked --test store_refresh --test search_context --test evidence \
  --test analog --test trace --test relocate --test review_context --test impact --test http_search -- --ignored
```

</details>
