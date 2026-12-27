# Command guide

<p>
  <a href="../README.md">Home</a> ·
  <a href="setup.md">Setup</a> ·
  <strong>Commands</strong> ·
  <a href="http.md">HTTP API</a> ·
  <a href="services.md">Services</a> ·
  <a href="../BENCHMARK.md">Benchmarks</a>
</p>

> [!TIP]
> Stuck in a terminal? Run `semlar -h` for the 10-second cheat sheet, `semlar list` for grouped commands, `semlar list --json` for machine-readable capabilities, or `semlar help COMMAND` for one command's flags.

## Which command do I run?

| When you want to… | Run | DB | Model |
| :--- | :--- | :---: | :---: |
| Ask a question right now (uses index if present, else offline) | `semlar ask 'When do retries stop?'` | Opt | Opt |
| Search current files offline with regex (no `rg` needed) | `semlar find 'retry\|backoff' --root .` | No | No |
| Rank indexed passages by keywords, meaning, or both | `semlar search 'rollback failed refresh'` | Yes | Opt¹ |
| Pack cited excerpts into a strict token or byte budget | `semlar context 'index refresh' --budget 600` | Yes | Opt¹ |
| Find every literal mention grouped by code, test, and note | `semlar refs -- --budget` | Yes | No |
| Locate a stack trace, build error, or exact call site | `semlar trace --call dispatchJob` | Yes | No |
| Group similar indexed passages without writing a query | `semlar cluster --root ./notes` | Yes | No |
| Reopen a citation with surrounding source lines | `semlar get HANDLE --context-lines 3` | Yes² | No |
| List a file's declarations and direct calling tests | `semlar outline HANDLE` | Yes | No |
| Find callers and tests before changing a declaration | `semlar impact HANDLE` | Yes | No |
| Find similar code in *another* indexed project | `semlar analog HANDLE --root ../other` | Yes | No |
| Recover a lead from a retired citation after edits | `semlar relocate HANDLE` | Yes | No |
| Cite unified diff hunks (optionally enforce full index coverage) | `git diff \| semlar review --require-index` | Opt | Opt |
| Index, watch, inspect, or remove a root | `semlar index .` / `watch` / `status` / `forget` | Yes | Yes³ |

<sub>¹ `--mode lexical` (and `--budget-bytes` on `context`) need no model. ² `patch1-` handles work offline with `--patch`. ³ `status` and `forget` need no model.</sub>

---

## The 30-second mental model

Three ideas make every Semlar command click immediately:

1. **Offline vs. Indexed.**
   `find` and `ask` can read your live checkout right now—zero database, zero model, zero external `rg`. Indexed commands (`search`, `context`, `impact`, `outline`, `trace`, `refs`, `cluster`, `analog`) query a committed PostgreSQL snapshot so results are repeatable even while files change.

2. **Two honest citation types.**
   - **`sem1-...`** points to an indexed passage. It fingerprints the row ID, path, line range, and exact bytes. If the file changes underneath, `semlar get --context-lines` catches it instead of feeding you stale lines.
   - **`patch1-...`** points to an exact unified diff hunk. It verifies against the exact diff text—offline, with zero database.

3. **Syntactic calls, never fake certainty.**
   `outline`, `impact`, and `trace --call` read exact AST occurrences from `call_occurrences` (Rust, Go, TypeScript/TSX, JavaScript/JSX, PHP, Python). They tell you *what is written* (`resolution: "syntactic_name"`), and explicitly flag ambiguous names so you never mistake a guess for a proven call graph.

---

## Agent quick reference

Run this workflow after `semlar index .`. Replace `HANDLE` with a `sem1-` handle returned by `search`.

```sh
semlar find 'refresh' --root . --json
semlar search 'index refresh' --root . --refresh --json
semlar context 'index refresh' --root . --mode lexical --budget-bytes 2048 --json
semlar get HANDLE --context-lines 3 --json
semlar impact HANDLE --json
git diff | semlar review --root . --json
```

**Budget flags at a glance:**

- **`--budget N`** counts tokens using the active Potion WordPiece tokenizer (your LLM may count slightly differently).
- **`--budget-bytes N`** counts exact UTF-8 output bytes, including headers and separators—needs no model assets.
- Both JSON responses report `budget_unit`, `used_bytes`, `used_tokens`, `tokenizer`, and `omitted_hits`.

---

## Offline worktree search (`ask`, `find`)

Semlar searches your live checkout **in-process** with `ignore` + `regex::bytes`. You do **not** need ripgrep (`rg`), a database, or a downloaded model.

```sh
# Plain-English question (uses the index if this checkout is indexed, else local search)
semlar ask 'When do retries stop?'

# Regex search across supported files (respects .gitignore and built-in exclusions)
semlar find 'retry|backoff' --root .

# Combine regex candidate selection with question ranking
semlar find 'retry|backoff' --ask 'When do retries stop?' --limit 3

# Scope to one subdirectory and emit exact byte/line ranges as JSON
semlar find 'ordered_batch' --dir src --limit 3 --explain --json
```

**What you get back:**

- In Rust, Go, TypeScript/TSX, JavaScript/JSX, PHP, and Python, matches automatically expand to their **bounded enclosing function** (up to 2,048 bytes of complete lines).
- Other supported files show up to **two lines of context** above and below each match.
- Question-only `find --ask` stems words uniformly (including English `i/y` and `-ing` forms) and ranks distinct concept coverage ahead of repeated mentions of one word.
- JSON returns `source: "worktree"`, canonical `root`, and hits with `path`, `source_sha256`, `start_line`, `end_line`, `start_byte`, `end_byte`, and exact `text`.

---

## Indexed search & context (`search`, `context`)

Start with **hybrid** mode (the default) when you know what the code *does* but not what it's *named*. Switch to **lexical** when the exact word matters, or **semantic** when the code probably uses different vocabulary.

```sh
# Default: hybrid search in the nearest registered root
semlar search 'how do we roll back a failed refresh?' --limit 5

# Exact keywords only (no model needed)
semlar search 'AdvisoryLock' --mode lexical

# Filter to executable tests inside one subdirectory
semlar search 'when does a failed job retry?' --root . --dir packages/worker --kind test --limit 3

# Understand *why* results ranked where they did
semlar search 'index refresh' --explain

# Promote nearby passages or error guards in hybrid mode
semlar search 'config validation rejected request_timeout' --rerank --explain

# Pack cited excerpts into a strict 600-token budget
semlar context 'index refresh' --budget 600

# Batch a file of questions (one JSON object per line)
printf '%s\n' 'retry policy' 'queue worker' | semlar search --stdin --json
```

### How scoping works

`search`, `context`, `refs`, and `trace` resolve scope identically:

1. Explicit `--root PATH` → that project only.
2. Explicit `--all-roots` → every registered project.
3. Inside a registered checkout → nearest registered ancestor.
4. Outside any registered checkout → all roots (or fails if you pass `--strict-root`).

Change the global default with `semlar config set default_scope all` or `SEMLAR_SCOPE=all`. JSON always reports the resolved `scope`.

> [!NOTE]
> **Diagnostic reranking:** With `--rerank` in hybrid mode, queries containing diagnostic words (like `error`, `fail`, `rejected`, `panic`, `invalid`) boost code guards followed by `return Err(`, `bail!(`, `ensure!(`, `require!(`, `panic!(`, `throw `, `raise `, or Go error returns across up to three files. See measured cases in [Retrieval accuracy](retrieval-accuracy.md).

---

## Literal mentions, diagnostics & exact call sites (`refs`, `trace`)

Pick the tool that matches the question in your head:

| Question | Command | Example |
| :--- | :--- | :--- |
| "Where is this exact text mentioned in code, tests, or notes?" | `refs` | `semlar refs -- --budget` |
| "Which source lines correspond to this build/test error?" | `trace` | `semlar trace < test.log` |
| "Where is this function call literally written?" | `trace --call` | `semlar trace --call queue.dispatchJob --root ./app` |

```sh
# Locate a diagnostic file:line or pipe a noisy test log (keeps final 64 KiB)
semlar trace 'src/main.rs:42' --root ./app
cargo test 2>&1 | semlar trace --root ./app

# Case-sensitive bare terminal name (matches foo(), a.foo(), b.foo())
semlar trace --call dispatchJob --root ./app --json

# Exact written qualified target (matches only queue.dispatchJob)
semlar trace --call queue.dispatchJob --root ./app --limit 10
```

Each `trace --call` hit returns half-open UTF-8 byte offsets (`start_byte`, `end_byte`) covering only the call target (not its argument list), the enclosing declaration's ranges, `source_sha256`, and ordered `passages` with `sem1-` handles.

> [!IMPORTANT]
> Exact call lookups (`trace --call`, `impact`, `outline` tests, and `review` caller enrichment) verify the root is on the current chunker version. If you upgraded an older index, run `semlar index` once to populate `call_occurrences`.

---

## Group similar passages (`cluster`)

No query in mind? Let `cluster` group passages by cosine similarity of their stored vectors—great for spotting duplicate docs or recurring incident themes.

```sh
semlar cluster --root ./notes --kind note --threshold 0.75 --json
```

Passages are visited in path and line order. Each joins the closest existing representative meeting `--threshold` (default `0.75`), or starts a new candidate group. Groups of size ≥ 2 appear as clusters; singletons and missing/zero vectors appear under `unassigned`.

---

## Follow a citation (`get`, `outline`, `impact`, `analog`, `relocate`)

Once any search hands you a `sem1-` handle, you can walk around the codebase without guessing names:

| When you want to… | Run |
| :--- | :--- |
| Read the passage with 3 verified surrounding lines | `semlar get HANDLE --context-lines 3` |
| See every declaration in that file and tests that call it | `semlar outline HANDLE` |
| Find callers and tests before refactoring that declaration | `semlar impact HANDLE` |
| Find similar code in *another* indexed project | `semlar analog HANDLE --root ../other-project` |
| Recover a lead after edits retired the old handle | `semlar relocate HANDLE` |

**Safety built in:**

- `get --context-lines N` verifies the file's current hash on disk. If you edited the file, `--json` returns `stale_source` with recovery commands instead of silently returning shifted lines.
- `outline` suppresses test links when a symbol name is ambiguous across the root and tells you to inspect candidates with `impact`.
- `relocate` searches the model's last `10,000` retired citations.

---

<a id="review-a-patch"></a>

## Review a patch (`review`, `get --patch`)

Semlar ships one unified command—`semlar review`—for both offline diff citations and strict index-verified review context. It reads a unified Git diff from stdin and never mutates your working tree.

```sh
git diff --cached > staged.patch

# Offline-capable: cite every hunk, enrich from index when available
semlar review --root "$PWD" --json < staged.patch

# Rank hunks by terms in a specific review question
semlar review --question "Which change removed the duplicate invoice guard?" < staged.patch

# Strict CI/agent gate: default token budget 2000, fail unless index coverage is "complete"
semlar review --require-index --root "$PWD" --json < staged.patch

# Reopen an exact hunk later using only the saved diff (no database needed)
semlar get patch1-HANDLE --patch staged.patch
```

**How budgets and coverage work:**

- Without `--require-index`, the default budget is **64 KiB** of rendered UTF-8 context (`--budget-bytes N`, or `--budget N` for tokens—mutually exclusive).
- With `--require-index`, the default switches to **2,000 tokens** (unless you pass `--budget` or `--budget-bytes`), and the command exits **non-zero** unless `index_evidence.status == "complete"`.
- `change_coverage` tells you if every supplied hunk fit in the budget (`complete`, `partial`, `unmatched`).
- `index_evidence.status` independently tells you how much of the diff the index verified and enriched. When a database isn't reachable (and `--require-index` isn't set), you still get clean `patch1-` citations.

---

## Keep an index current (`index`, `status`, `watch`, `forget`)

```sh
# Index one or more non-overlapping roots
semlar index /path/to/app /path/to/library

# Refresh every registered root for the active model (zero new embeddings if unchanged)
semlar index

# Inspect registration, generation, admission flags, and counts (no model needed)
semlar status --root . --json

# Check disk vs. index hashes (added/changed/deleted + up to 25 sample paths, no model needed)
semlar status --root . --check-freshness --json

# Keep one model warm and incrementally refresh on save (NDJSON events)
semlar watch . --debounce-ms 300 --json

# Remove a root and retire its citations in one transaction (no model or files needed)
semlar forget /old/absolute/path
```

**Admission policies persist per root:**

- `--notes-only` indexes only visible, regular UTF-8 `.md` and `.txt` files.
- `--include-ignored` admits ignored files and usually excluded directories (`target`, `vendor`, `node_modules`, `dist`, `build`, `__pycache__`, `venv`).
- `--respect-ignores` restores default ignore rules.
- `--refresh` on `search`, `context`, `refs`, `trace`, or `review` incrementally updates a single registered root right before querying it.

**Failure isolation:** An ordinary `semlar index` (no paths) commits each root in its own transaction—if one root fails, healthy roots stay updated and the failed root keeps its previous generation. A model-identity or chunker-version change rebuilds all roots together atomically.

---

<details>
<summary>How a command becomes a citation</summary>

1. Laravel Rust registers commands, routes, migrations, and the lazy encoder in [app.rs](../src/app.rs).
2. The indexer extracts declarations and AST call occurrences for Rust, Go, TypeScript/TSX, JavaScript/JSX, PHP, and Python; Markdown uses heading hierarchies; other supported text uses bounded excerpts. [passages.rs](../src/passages.rs)
3. Laravel Search embeds only uncached passages inside the refresh transaction. PostgreSQL atomically commits passages, vectors, `file_declarations`, `call_occurrences`, and retired citation history. [store.rs](../src/store.rs)
4. Search filters by root, directory, and kind inside a repeatable-read snapshot, then ranks by BM25, cosine distance, or both. [search_engine.rs](../src/search_engine.rs)
5. `get` verifies the `sem1-` content fingerprint against the committed row—and, with `--context-lines`, verifies the file hash on disk. [evidence.rs](../src/evidence.rs)

</details>

<details>
<summary>Run the PostgreSQL integration checks</summary>

Run `scripts/dogfood` from this checkout to exercise the CLI end-to-end against Semlar's own source in disposable PostgreSQL databases. Follow [CONTRIBUTING.md](../CONTRIBUTING.md) for the full test suite and fixture setup.

</details>
