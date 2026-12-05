# Command guide

## Find a passage

```sh
semlar search 'how do we roll back a failed refresh?' --limit 5
```

Start with hybrid `search` when you can describe the behavior but cannot name its implementation. Switch to `--mode lexical` when the words themselves matter, or `--mode semantic` when the source may express the idea differently. Interactive searches beneath an indexed checkout select its nearest registered root and print `Searching <root>`. Outside indexed checkouts they print `Searching all indexed roots`. Use `--root PATH` to choose the project or `--all-roots` to search every project. JSON, batch, redirected and `--no-interaction` searches retain global scope unless you supply `--root`. Ask for `--kind test` when you want an executable example, `--kind code` for the implementation, or `--kind note` for a written explanation.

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

## Group similar passages

```sh
semlar cluster --root ./notes --kind note --json
```

The command reads the selected model’s stored vectors. It visits passages in path and line order. Each passage joins the group with the closest representative when its cosine similarity meets `--threshold` (default `0.75`). Otherwise it starts a candidate group. The first passage stays the representative, so every member meets the threshold against the passage shown. The result depends on passage order. Independent sources can land in the same group through shared vocabulary or boilerplate. Each member keeps its own citation. The caller decides whether the sources share an origin.

The command copies the selected rows, spilling to a temporary file above 4 MiB, and releases its database transaction before comparing vectors. At threshold 1 it uses an exact direction lookup, including positively scaled vectors. Lower thresholds compare representatives with conservative distance bounds. Their worst-case comparison count remains quadratic in the number of passages.

Groups contain at least two passages. Singletons and passages with missing or zero vectors appear under `unassigned`. Each member has a citation accepted by `semlar get`. Omit `--kind` to include all kinds, or repeat it to combine kinds. Lower the threshold for broader groups or raise it for tighter matches.

## Follow a citation

Replace `HANDLE` with a citation from your search results.

| When you want to… | Run |
|---|---|
| Read the excerpt and three surrounding lines | `semlar get HANDLE --context-lines 3` |
| See declarations and directly calling tests in its file | `semlar outline HANDLE` |
| Find code and tests that call the same name in the indexed root | `semlar impact HANDLE` |
| Rank passages in another indexed project by vector similarity | `semlar analog HANDLE --root /path/to/other-project` |
| Find possible replacements for an old citation | `semlar relocate HANDLE` |

Call relationships come from syntax. If multiple declarations share a name, inspect the cited candidates. Relocation searches the selected model's last 10,000 retired citations.

## Review a patch

`semlar review-context` reads a unified diff from stdin. Index the working tree to retrieve enclosing declarations for matching changes. If you stage a change after indexing, save the diff so you can reopen a patch citation against the original bytes. The example uses `jq` to select the first patch handle from the review JSON.

```sh
git diff --cached > staged.patch
semlar review-context --root "$PWD" --budget 1500 --json < staged.patch > review.json
if handle=$(jq -er '.patch_sources[0].handle // empty' review.json); then
  semlar get "$handle" --patch staged.patch
fi
```

Each hunk reports coverage. `complete` means the index verifies the new-side lines and the output includes an enclosing declaration for every added line. When the diff differs from the index, a `patch1-` citation identifies the supplied patch bytes. `partial` means some evidence was returned. `unmatched` means none fit or could be verified. Incomplete coverage gives a nonzero exit status, including with `--json`. The optional `semlar-review` companion is available through the [Cargo install command](../README.md#set-up-once).

## Work with more than one project

```sh
semlar index /path/to/app /path/to/library
semlar search 'retry policy' --root /path/to/library
semlar trace 'src/main.rs:42' --root /path/to/app
semlar refs retry_policy --root /path/to/library
```

Use separate, non-overlapping roots. Run `semlar index` with no paths to refresh every registered root for the selected model. An unchanged refresh computes zero new embeddings. After moving or deleting a checkout, run `semlar forget /old/absolute/path` for the selected model. This retires its indexed passages and removes the registration in one transaction. A repeated removal reports zero removed roots. Index the new path if the checkout moved.

For an admitted document collection, use `semlar index --notes-only /path/to/records --json`. This registration admits visible, regular UTF-8 `.md` and `.txt` files, including uppercase extensions, and retains that filter on later refreshes. It skips binary files, hidden entries and symlinks. Ignore rules apply by default. To include otherwise eligible files in ignored paths and normally skipped directories such as `build` and `vendor`, run `semlar index --include-ignored /path/to/records`. Restore the default with `semlar index --respect-ignores /path/to/records`. Both choices persist on the named registration. `semlar status --root /path/to/records --json` reads its committed generation, admission settings, indexed model identity, dimensions, chunker version, and file and passage counts without loading model assets. Unknown roots return `registered=false`. A committed empty root returns `registered=true` and zero counts. Refresh publishes its generation and source rows in one transaction.

Root-scoped search and clustering return a `snapshot` with the same metadata from the transaction that read their rows. Search hits and cluster members include the full source's `source_sha256` and half-open UTF-8 `start_byte` and `end_byte`. Existing installations populate digest and offset fields on their next refresh. The excerpt retains the indexed source bytes, including CRLF. Clients can reopen a source and verify its digest and byte slice before exposing the citation.

`trace` accepts file-and-line locations for every indexed extension. Python and Swift have searchable, citable text excerpts. Markdown also has indexed headings. Declaration and call queries use the Rust, Go, TypeScript/TSX, JavaScript/JSX and PHP grammars. Outline JSON reports the file's `capability` and any `limitation`.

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
