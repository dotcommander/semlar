# Command guide

Use `semlar -h` for a short guide by task and `semlar list` for a grouped Semlar command catalog. Use `semlar list --json` for command summaries and dependency flags, or `semlar list --all` for framework administration and diagnostics. Dependency flags describe default invocations. Search can use lexical mode without model assets, and review can cite supplied patch hunks with optional database enrichment. To inspect one command, run `semlar help search` or `semlar search --help`. Run `semlar --version` to check the installed version. The quick guide highlights headings in a terminal. Redirecting the output, setting `NO_COLOR=1`, or using `TERM=dumb` gives you plain text.

## Serve embeddings

Install pinned model assets with `semlar model install --model potion-base-32M`. The native installer verifies checksums and reuses verified assets from `--source DIR` or the local cache. Use `--directory DIR` for an explicit installation target.

Register local Model2Vec assets with `semlar model register ID --source DIR`, adding `--query-prefix` and `--document-prefix` when required. Start a warm server with `semlar serve --preload`. `GET /health` reports liveness, and `GET /ready` checks that the default encoder is usable. [Embedding API, roles and truncation](http.md) · [Service templates](services.md)

## Agent quick reference

Use this workflow after indexing the checkout with `semlar index .`. Replace `HANDLE` with a `sem1-` citation returned by indexed search.

```sh
semlar find 'refresh' --root . --json
semlar search 'index refresh' --root . --refresh --json
semlar context 'index refresh' --root . --mode lexical --budget-bytes 2048 --json
semlar get HANDLE --context-lines 3 --json
semlar impact HANDLE --json
git diff | semlar review --root . --json
```

`find` reads the worktree offline. `review` preserves supplied patch output when optional database enrichment fails. Use `index_evidence` to inspect that enrichment result and `change_coverage` to check whether every hunk fit.

`--budget` counts tokens with the selected Potion WordPiece tokenizer. Your LLM can count the same text differently. `--budget-bytes` counts exact UTF-8 output bytes, including citation headers and separators. Context JSON reports `budget_unit`, `used_bytes`, `used_tokens`, `tokenizer`, and `omitted_hits`. Call and test relationships use syntactic names. Inspect duplicate definitions and qualified call targets before choosing a declaration.

## Keep an index current

Use `--refresh` on `search`, `context`, `refs`, `trace`, or `review` to incrementally refresh one registered root before reading indexed evidence. Refresh preserves the root's admission settings and reuses unchanged embeddings. It requires a single root and conflicts with `--all-roots`. JSON includes refresh statistics when a refresh runs. If the index is unavailable, retry `review` without `--refresh` to get patch-only output.

```sh
semlar status --root . --check-freshness --json
semlar watch . --json
```

The freshness check compares admitted disk files with indexed hashes and reports added, changed and deleted counts plus a sorted sample of at most 25 paths. It works without model assets. `watch` performs an initial sync, keeps one model warm, coalesces edits per root, and writes NDJSON lifecycle events. Use `--debounce-ms N` to change its default 300 ms debounce or `--all-roots` to watch every registered root. Add `--register` to initialize a named unregistered root. Ctrl+C or SIGTERM allows the current refresh transaction to finish before exit.

## Find a passage

Use `semlar find PATTERN` to read the best matching excerpt in the current checkout. It runs ripgrep over supported files using Semlar’s ignore rules, then ranks the results lexically. Pass a ripgrep regex to select candidates and an optional question to rank them. Matches in Rust, Go, TypeScript/TSX, JavaScript/JSX, PHP and Python use bounded function context. Other files show up to two surrounding lines on each side. `find` works offline with ripgrep and reads the current files directly. Add `--json`, `--limit N`, `--root PATH`, `--dir DIR`, or `--explain` for scripts and scoped retrieval. Its default text output contains one best excerpt.

```sh
semlar find 'retry|backoff' --ask 'When do retries stop?'
```

For indexed search, ask a question directly.

```sh
semlar search 'how do we roll back a failed refresh?' --limit 5
```

Start with hybrid `search` when you can describe the behavior but cannot name its implementation. Switch to `--mode lexical` when the words themselves matter, or `--mode semantic` when the source may express the idea differently. Search, context, refs and trace resolve scope in the same order for terminal, JSON, piped, batch and `--no-interaction` use. An explicit `--root PATH` selects one project, and `--all-roots` selects every indexed project. By default, Semlar selects the nearest registered ancestor of the working directory. Outside a registered checkout it searches all roots, or fails if you pass `--strict-root`. Set `SEMLAR_SCOPE=all` or `semlar config set default_scope all` to keep global scope inside a checkout. JSON reports the resolved `scope`. Ask for `--kind test` when you want an executable example, `--kind code` for the implementation, or `--kind note` for a written explanation.

| When you want to… | Run |
|---|---|
| Find cited code in one indexed directory and its descendants | `semlar search 'when does a failed job retry?' --root . --dir packages/worker --kind code --limit 1` |
| List literal mentions of a known flag, grouped into code, tests, and notes | `semlar refs -- --budget` |
| Hand a model cited excerpts with only 600 tokens available | `semlar context 'index refresh' --budget 600` |
| Understand why an unexpected hit appeared near the top | `semlar search 'index refresh' --explain` |
| Check nearby passages when the leading hit is in the right file but the wrong part | `semlar search 'index refresh' --rerank` |

Indexed `search` and `context` accept `--dir DIR` within the resolved single root. Use a relative directory, or `.` for the whole root. Trailing slashes are accepted. A directory outside that root is rejected.

For a report such as “config validation rejected request_timeout,” try
`semlar search 'config validation rejected request_timeout' --rerank --explain`.
When a queried identifier appears in a condition followed by an error, hybrid
search can promote the matching code across up to three files. The explanation
shows the guard's contribution. Explicit requests for tests keep test-intent ranking.

Measured guard and diagnostic trace cases for both indexing models, with reproduction commands and resolved excerpts, are recorded in [Retrieval accuracy](retrieval-accuracy.md).

If a failure gives you a file and line, an error message, or a Rust test log, start with `trace`. It uses those clues to locate indexed source you can inspect. For example, pipe the saved log into `semlar trace < test.log`. A plain-language question about how failures are handled belongs in `search`.

## Group similar passages

Use `cluster` when you have a collection but no particular search question. For example, group a folder of incident notes to see which reports describe similar symptoms, then open the cited passages to decide whether the incidents share a cause.

```sh
semlar cluster --root ./notes --kind note --json
```

The command reads the selected model’s stored vectors. It visits passages in path and line order. Each passage joins the group with the closest representative when its cosine similarity meets `--threshold` (default `0.75`). Otherwise it starts a candidate group. The first passage stays the representative, so every member meets the threshold against the passage shown. The result depends on passage order. Independent sources can land in the same group through shared vocabulary or boilerplate. Each member keeps its own citation. The caller decides whether the sources share an origin.

The command copies the selected rows, spilling to a temporary file above 4 MiB, and releases its database transaction before comparing vectors. At threshold 1 it uses an exact direction lookup, including positively scaled vectors. Lower thresholds compare representatives with conservative distance bounds. Their worst-case comparison count remains quadratic in the number of passages.

Groups contain at least two passages. Singletons and passages with missing or zero vectors appear under `unassigned`. Each member has a citation accepted by `semlar get`. Omit `--kind` to include all kinds, or repeat it to combine kinds. Lower the threshold for broader groups or raise it for tighter matches.

## Follow a citation

Once a search turns up a useful passage, the next command depends on what you still need to know. Replace `HANDLE` with its indexed citation.

| When you want to… | Run |
|---|---|
| Check what a quoted line meant in its surrounding code | `semlar get HANDLE --context-lines 3` |
| Orient yourself in an unfamiliar file by listing its declarations and directly calling tests | `semlar outline HANDLE` |
| Before changing a declaration, find callers and tests worth inspecting in this root | `semlar impact HANDLE` |
| Given a working implementation, find comparable code in another project without guessing its names | `semlar analog HANDLE --root /path/to/other-project` |
| Recover a lead from a retired citation after an edit, then inspect the suggested replacement | `semlar relocate HANDLE` |

Call relationships come from syntax. JSON identifies this with `resolution: "syntactic_name"`. If multiple declarations share a name, outline reports the root-scoped definition count and suppresses ambiguous test links. Inspect the cited candidates with `impact`. Call lookup reports whether it matched a terminal name or a qualified written target in `match_kind`. Relocation searches the selected model's last 10,000 retired citations.

`get --context-lines N` verifies the current source hash before returning surrounding lines. If the file changed, `--json` returns a `stale_source` error with recovery commands. A retired handle reports the recovery information retained in the index. Refresh the root, then use `relocate` to find current citations.

## Review a patch

Use `git diff` for a quick read. Use `semlar review` when handing changes to a reviewer who needs to cite individual hunks or know which edits fit in the handoff. It reads a unified diff from stdin and renders whole hunks in input order by default. With `--question TEXT`, it ranks hunks by the fraction of distinct question terms in their path or diff text, including removed lines. Ties keep input order. If a hunk exceeds the remaining budget, review skips it and tries the next one. Save the exact diff to reopen its citations later.

```sh
git diff --cached > staged.patch
semlar review --root "$PWD" --json < staged.patch
semlar review --question "Which change removed the duplicate invoice guard?" < staged.patch
semlar get PATCH_HANDLE --patch staged.patch
```

The default budget is 64 KiB of rendered UTF-8 context, including citation headers and separators. Use `--budget-bytes N` to set it, including zero. `--budget N` counts tokens with the configured local `tokenizer.json` and requires that asset. The two budget flags conflict. Each displayed hunk has a `patch1-` citation that resolves against the exact supplied diff.

`change_coverage` reports `complete` when all hunks are shown, `partial` when some fit, and `unmatched` when none fit. Each hunk reports its path, ordinal `hunk`, `shown`, optional `patch_handle`, and omission `reason`. Empty input succeeds with zero changes. A valid nonempty patch exits successfully exactly when change coverage is complete. Malformed, binary-only, rename-only, and combined diffs produce errors.

Indexed context uses the space left after the supplied hunks. With `--root`, enrichment uses that registered root. Otherwise the current checkout must identify one registered root. `index_evidence` reports enrichment coverage independently, including an unavailable database, unregistered or ambiguous root, or enrichment failure. Patch citations and complete change coverage work when the database and model assets are unavailable. Indexed enrichment with a byte budget also works without model assets.

Choose `semlar-review context` (also `semlar review-context`) when the reviewer needs to know which edits the index can verify and which declarations cover them. Its coverage result answers that stricter question. To install the standalone review client from the Semlar checkout, run the following command.

```sh
cargo install --locked --path . --bin semlar-review
```

```sh
semlar-review context --root "$PWD" --budget 1500 --json < staged.patch
semlar-review get PATCH_HANDLE --patch staged.patch
```

Those commands spend the token budget on exact supplied hunks in patch order, then on declarations, callers, tests, and mentions. A hunk is `complete` when the output shows the edit, the index verifies the new-side lines (including whether the final newline is present), and a rendered declaration covers the change on every added line. Ambiguous same-line edits, unindexed changes, and deletion-only hunks remain `partial` when their patch is shown. `partial` means some evidence was returned. `unmatched` means none fit or could be verified. Incomplete coverage gives a nonzero exit status, including with `--json`.

## Cite exact call sites

Use `trace --call` when the question is “where is this call written?” It gives you a source range for each occurrence, even for two calls on one line. Use `refs` when comments, docs, and other literal mentions also matter. Use `impact` when you already have a declaration handle and want a shortlist of callers and tests to inspect.

```sh
semlar trace --call dispatchJob --root ./app --json
semlar trace --call queue.dispatchJob --root ./app
```

`semlar trace --call NAME [--root PATH] [--limit N] [--json]` matches a case-sensitive terminal name or exact written target. A bare `dispatchJob` returns every syntactic occurrence with that terminal name, including repeated calls on one line. A qualified spelling matches only that written target. `--call` conflicts with a positional diagnostic and bypasses diagnostic stdin.

Each hit carries `root`, `path`, `source_sha256`, `target`, `start_byte`, `end_byte`, an optional enclosing declaration with node and body byte ranges, and ordered `passages` with `sem1-` handles and their absolute byte ranges. Half-open UTF-8 offsets cover the target and exclude its argument list. Evidence uses indexed bytes even after the working file disappears. The limit defaults to 3 and allows up to 20, applied after root, path, and start-byte ordering. These are syntactic matches. Run `semlar index` after schema migration to populate older indexes before exact call lookup.

## Work with more than one project

Index a root when you expect to ask repeated questions or need citations you can reopen later. Refresh it after editing source that should appear in those answers. If a query comes back empty, check `semlar status --root PATH` first. Its registration, generation, and counts help distinguish a missing collection from a search that found little. Use `forget` when you retire a checkout and want its old results removed from future searches.

```sh
semlar index /path/to/app /path/to/library
semlar search 'retry policy' --root /path/to/library
semlar trace 'src/main.rs:42' --root /path/to/app
semlar refs retry_policy --root /path/to/library
```

Use separate, non-overlapping roots. Run `semlar index` with no paths to refresh every registered root for the selected model. An unchanged refresh computes zero new embeddings. After moving or deleting a checkout, run `semlar forget /old/absolute/path` for the selected model. This retires its indexed passages and removes the registration in one transaction. A repeated removal reports zero removed roots. Index the new path if the checkout moved.

An ordinary refresh with no paths commits each root separately, in path order. If a root fails, its previous generation remains available and the command continues with the remaining roots. It then exits nonzero and reports the committed-root count and each failed path and cause on stderr. Fix the cause and rerun `semlar index` to retry. Explicitly named roots commit together. When the model identity or chunker version changes, all registered roots rebuild and commit together with the model metadata; a failed rebuild preserves the previous index.

In both code and notes-only mode, eligible files with invalid UTF-8 or a NUL byte are skipped. The refresh JSON includes `skipped_files`; text output shows the count when nonzero. If a previously indexed file becomes invalid, its old passages are retired through the same path as a deleted file. Filesystem and database errors still fail the affected root.

For an admitted document collection, use `semlar index --notes-only /path/to/records --json`. This registration admits visible, regular UTF-8 `.md` and `.txt` files, including uppercase extensions, and retains that filter on later refreshes. It skips binary files, hidden entries and symlinks. Ignore rules apply by default. To include otherwise eligible files in ignored paths and normally skipped directories such as `build` and `vendor`, run `semlar index --include-ignored /path/to/records`. Restore the default with `semlar index --respect-ignores /path/to/records`. Both choices persist on the named registration. `semlar status --root /path/to/records --json` reads its committed generation, admission settings, indexed model identity, dimensions, chunker version, and file and passage counts without loading model assets. Unknown roots return `registered=false`. A committed empty root returns `registered=true` and zero counts. Refresh publishes its generation and source rows in one transaction.

Root-scoped search and clustering return a `snapshot` with the same metadata from the transaction that read their rows. Search hits and cluster members include the full source's `source_sha256` and half-open UTF-8 `start_byte` and `end_byte`. Existing installations populate digest and offset fields on their next refresh. The excerpt retains the indexed source bytes, including CRLF. Clients can reopen a source and verify its digest and byte slice before exposing the citation.

`trace` accepts file-and-line locations for every indexed extension. Swift has searchable, citable text excerpts. Markdown also has indexed headings. Declaration and call queries use the Rust, Go, TypeScript/TSX, JavaScript/JSX, PHP and Python grammars. Python includes `.pyi` stubs, decorators, classes, methods, tests and bare or qualified calls. Configuration, schema and infrastructure formats are admitted as searchable `text_only` evidence within the documented size and exclusion rules. Outline JSON reports the file's `capability` and any `limitation`.

## Use results in a script

Use `--json` when a script needs fields such as paths and handles. If you have a list of questions for the same index, `search --stdin` reads one query per line and writes one JSON object per query.

```sh
printf '%s\n' 'retry policy' 'queue worker' | semlar search --stdin --json
```

In indexed search JSON, `score` is the reciprocal of the result's position. Add `--explain` for lexical and semantic ranks, word overlaps, and caller or test contributions. Use `semlar trace` for diagnostics and [review a patch](#review-a-patch) for diff input.

### Rank a ripgrep result set

Use this when you have the right grep but too many results. Suppose `shouldBill` occurs in 80 places and you want the one that decides whether a failed scrape is charged. Ripgrep chooses the candidate lines. Semlar ranks those blocks against your question. If grep finds five readable matches, read them directly. If you have no useful pattern yet, start with ordinary `semlar search`.

Run ripgrep and Semlar from the same working directory. The command reads current files directly and works without an index refresh or database.

```sh
rg --json -C 2 'creditCost|shouldBill' src |
  semlar search 'which failed scrapes consume credits?' --rg-json - --root . --json
```

Pass a saved stream with `--rg-json matches.jsonl`. Relative paths in the stream resolve from the current directory. The root defaults to that directory. Files must pass Semlar’s default source-extension, visibility, ignore, and regular-file rules. Each supplied match or context record must agree with its current source bytes, offset and line number. A stale or ineligible block fails the entire request. Overlapping and adjacent records in a file form one block.

When the answer spans more lines than the grep window, add `--function-context`. Try this in the Semlar checkout to see when a batch switches from serial to parallel encoding. Lexical mode runs without a model or database.

```sh
rg --json -C 2 -t rust 'ordered_batch' src |
  semlar search 'when are texts encoded in parallel?' --rg-json - --function-context --mode lexical --limit 1
```

Semlar returns the innermost function containing the match in Rust, Go, TypeScript/TSX, JavaScript/JSX, PHP or Python when its full lines fit in 2,048 bytes, including indentation and line endings. For a larger function, a declaration match can return a prefix of complete lines that fits the same cap. If the prefix would cut off the match, Semlar keeps the grep window. Body matches in larger functions, unsupported languages, same-line ambiguous declarations, and matches without a clear owner also keep their grep windows, including the supplied context lines.

Matches sharing a result range appear together. The text header lists their original lines, and JSON preserves them in `matched_lines` as inclusive `start_line` and `end_line` pairs. With function context, lexical ranking uses English word stems, evidence in matching lines and whether the question names the function. Hybrid averages the lexical score with embedding similarity. Use `--limit` to choose how many ranked results to read. [Measured first-result accuracy](retrieval-accuracy.md#rust-function-context)

JSON returns `source: "worktree"`, the canonical root, and ranked hits. Each hit carries a root-relative path, whole-file SHA-256, inclusive line range, half-open byte range, and exact text. These locations can be verified against disk. Durable citation handles belong to indexed search. Empty input yields an empty hit list.

Use `--mode lexical` for query-word coverage, `--mode semantic` for embedding similarity, or the default hybrid mode for their average. Add `--explain` for component scores and `--limit` to cap results. Input limits are 8 MiB of JSON, 32,768 events, 4,096 merged blocks, 8 MiB per source file and 64 MiB of source in total. The separate `--stdin` option still reads one indexed-search query per line.

<details>
<summary>How a command becomes a citation</summary>

1. Laravel registers the commands, routes, migrations and lazy encoder in [app.rs](../src/app.rs).
2. The indexer extracts declarations and calls from Rust, Go, TypeScript/TSX, JavaScript/JSX, PHP and Python. It uses headings for Markdown and bounded excerpts for other supported text. [Passage extraction](../src/passages.rs)
3. Laravel Search batches the passages that need inference. PostgreSQL commits passages, vectors, call relationships and retired citations together. [Index refresh](../src/store.rs)
4. Search filters by root and kind, then ranks passages using term weights, cosine similarity or both. The CLI loads the cited excerpts in ranked order. [Search driver](../src/search_engine.rs)
5. `get` resolves the handle to indexed text. When you request surrounding lines, it also verifies the current file hash. [Citation lookup](../src/evidence.rs)

</details>

<details>
<summary>Run the PostgreSQL integration checks</summary>

Run `scripts/dogfood` from this checkout to exercise the CLI on Semlar's own source. It starts with exact lookup and works up to a multi-file patch review. Each stage creates a disposable PostgreSQL database and uses the pinned base model. The local PostgreSQL role needs permission to create databases.

To run the integration checks locally, prepare all three models and a PostgreSQL server with pgvector. The administrative role must be able to create and remove fixture databases and enable the vector extension. Each integration fixture owns a disposable database. Set `SEMLAR_TEST_ADMIN_URL` to your administrative connection; its default is `postgres:///postgres`.

```sh
semlar model install --model potion-base-32M
semlar model install --model potion-code-16M-v2
semlar model install --model potion-retrieval-32M
export SEMLAR_TEST_ADMIN_URL="postgres:///postgres"
cargo test --locked -- --include-ignored --skip generated_go_ids
```

This command runs the frozen Go tokenizer fixtures and every PostgreSQL integration test. The single exclusion, `generated_go_ids`, needs an external Go tokenizer oracle executable configured through `SEM_TOKEN_ORACLE`. To run it separately, set `SEM_TOKEN_ORACLE` to that executable and run `cargo test --locked generated_go_ids -- --include-ignored`. The oracle receives the tokenizer JSON path as its argument, reads one JSON string per input line, and returns one JSON array of token IDs per output line.

</details>
