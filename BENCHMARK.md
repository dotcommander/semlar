# Semlar benchmarks

## Run the public benchmark

The [v0.10.0 fixture](fixtures/retrieval/public.json) asks three questions about Semlar itself. It records the source hashes and accepted lines for indexed-root selection, the matched-source budget, and regex search. The runner checks the frozen sources before indexing and verifies returned citations against their source text.

Use Rust 1.99 or later with Cargo and a C/C++ toolchain, Python 3, curl, and a local PostgreSQL server with pgvector. The example assumes your login role can create a disposable database and enable pgvector. Run it in a shell with the PostgreSQL command-line tools on your path.

```sh
git clone --branch v0.10.0 --depth 1 https://github.com/dotcommander/semlar.git
cd semlar
cargo build --release --locked --bin semlar
target/release/semlar model install --model potion-base-32M
target/release/semlar model install --model potion-code-16M-v2
(
  set -e
  config=$(mktemp)
  trap 'rm -f "$config"' EXIT
  db="semlar_bench_$$"
  createdb -h localhost "$db"
  trap 'dropdb -h localhost "$db"; rm -f "$config"' EXIT
  export SEMLAR_CONFIG="$config"
  export DATABASE_URL="postgresql://localhost/$db"
  export SEMLAR_DATABASE_URL="$DATABASE_URL"
  unset SEMLAR_MODEL_DIR
  target/release/semlar migrate --force
  python3 scripts/retrieval_bench.py --phase laravel --binary target/release/semlar \
    --warmup-rounds 1 --rounds 1 --out benchmark-v0.10.0.json
)
```

The JSON report includes the three questions, ordered hits, line anchors, verified citation count and measured timings for lexical, semantic and hybrid search under each model. Compare rankings against the accepted lines. Timings depend on your hardware. Pass `--manifest PATH` to run a different frozen corpus.

## Historical local measurements

The tables below retain the corpora, executable versions and timing protocols used for each experiment.

### Native release profiles

Measured on an Apple M2 Max with macOS 27.2.1 and Homebrew Rust 1.100.1 on December 5, 2026. The first comparison used the locked dependency graph before the dependency refresh. Each candidate used the existing native packager, ten Cargo jobs, a separate empty target directory, and the same warm offline Cargo registry. The rebuild appended the same comment to `src/lib.rs` in every candidate. Times are Cargo wall times from `--timings` and exclude archive creation. Sizes are from the clean build.

| Release profile | Binary bytes | Archive bytes | Clean build (s) | Source-only rebuild (s) |
| --- | ---: | ---: | ---: | ---: |
| Cargo defaults | 56,794,928 | 18,650,140 | 152.8 | 21.1 |
| Strip symbols | 44,513,264 | 16,626,864 | 129.5 | 20.2 |
| Strip symbols, ThinLTO, one codegen unit | 35,329,568 | 13,644,278 | 208.4 | 183.2 |

Stripping saved 10.9% of archive bytes and passed the native smoke checks. ThinLTO and one codegen unit saved another 17.9%, but the source-only build took 183.2 seconds against a 24.2-second limit. The release profile uses symbol stripping alone.

In the initial stripped build, Cargo reported 0.42 s for `base64` 0.22.1 via Semlar and SQLx, 0.63 s for 0.23.1 via Laravel, Reqwest, and others, and 0.32 s for 0.13.1 via `spm_precompiled`. Tokenizers took 38.34 s. The `onig_sys` native build script took 7.45 s and the Tree-sitter build script took 4.55 s. These units can overlap. Semlar moved its direct `base64` dependency to 0.23.1 in the dependency refresh. SQLx still requires 0.22.1.

### Tokenizer backends after the dependency refresh

Both candidates used symbol stripping, Laravel Rust 0.2.0, Model2Vec 0.6.0, and Tokenizers 0.23.2 on the same Mac and Rust toolchain. The Cargo timing protocol above also applies here.

| Tokenizer backend | Binary bytes | Archive bytes | Clean build (s) | Source-only rebuilds (s) | Median rebuild (s) |
| --- | ---: | ---: | ---: | --- | ---: |
| Oniguruma | 37,055,232 | 13,498,298 | 103.9 | 16.7, 35.9, 26.5 | 26.5 |
| `fancy-regex` | 36,772,912 | 13,409,615 | 141.5 | 16.0, 18.4, 19.3 | 18.4 |

The rebuild trials alternated which candidate ran first. `fancy-regex` finished faster in all three pairs, with variable timing between rounds. Its clean build took 37.6 s longer in the single clean comparison.

Removing Oniguruma eliminated `onig` and `onig_sys` from the active native build graph. The Oniguruma build spent 7.43 s in the `onig_sys` build script. The alternative spent 9.20 s compiling `fancy-regex` 0.17.0. Tree-sitter 0.27.2 still builds native code, with 5.95 s and 14.44 s in its build script in these clean runs. Cargo units overlap, and the individual clean runs include ordinary timing variation. Both graphs use `base64` 0.23.1 through Semlar, Laravel, and Reqwest, 0.22.1 through SQLx, and 0.13.1 through `spm_precompiled`.

The two builds returned the same token IDs and packed embedding bytes for 17 cases each on `potion-base-32M`, `potion-code-16M-v2`, and `potion-retrieval-32M`. Two cases per model forced the Tokenizers fallback using a lookahead in the tokenizer's split pattern. The frozen Go token fixtures and 512 generated cases from the Go tokenizer oracle passed for each backend. The packaged HTTP servers also returned identical packed embeddings and OpenAI responses for 11 inputs per model. These results met the adoption criteria, and both tokenizer dependency declarations now use `fancy-regex`.

### Semlar 0.2 retrieval comparison

Measured on an Apple M2 Max running macOS 27.2.1 with PostgreSQL 18.7 on December 2, 2026. The repaired application recovered the 0.1 file and passage hit counts in five model/mode combinations. Code hybrid matched its 28 file hits and returned 21 passage hits against 0.1's 22. For the remaining question, `rust-anything-24`, the correct file ranked first and the passage containing the cycle guard ranked seventh.

These dated measurements cover code retrieval and the embedding benchmarks below. For current document-collection commands and citation semantics, see the [command guide](docs/commands.md).

The historical `sem` corpus had thirty questions and 130 source files across Go sem, Laravel for Rust, and rust-anything. The manifest SHA-256 is `209502a869cc41ff213a933eb3e586253aced3aa17bceab5700a418ba68413c1`. Every input hash matched. Each version indexed 123 files with its ordinary source filters, producing 6,114 base-model passages and 6,011 code-model passages.

A file hit means one of the first five results names an accepted source file. A passage hit also requires its reported line range to contain an accepted anchor line. The questions and anchors were frozen before scoring. Their relevance judgments cover a bounded set of accepted answers.

| Model | Mode | 0.1 file/passage hits | Before repair file/passage hits | Repaired file/passage hits |
|---|---|---:|---:|---:|
| Base, 512 dimensions | Lexical | 24/21 | 8/8 | 24/21 |
| Base, 512 dimensions | Semantic | 20/18 | 20/17 | 20/18 |
| Base, 512 dimensions | Hybrid | 24/21 | 20/17 | 24/21 |
| Code, 256 dimensions | Lexical | 24/21 | 9/8 | 24/21 |
| Code, 256 dimensions | Semantic | 24/19 | 19/18 | 24/19 |
| Code, 256 dimensions | Hybrid | 28/22 | 20/18 | 28/21 |

All counts are out of thirty questions. The 0.1 baseline was freshly built from this repository's unmodified revision `ca6a03b4eefc958733813f20ce89f8046a6e70d7`. The before and repaired runs used the same persistent corpus paths, PostgreSQL database, passage IDs, and embedding vectors. Both models retained their original passage counts and encoder identities.

### Warm query latency

Each before and repaired model/mode run used its own debug binary process. The process received the thirty queries twice for warmup, followed by seven measured repetitions. Medians and nearest-rank p95 values below cover 210 measured queries per mode. The application's `elapsed_us` measures each search. Discarded warmup queries include lazy model loading and initial connection work. Citation validation ran after each timed batch. Final measurements ran while the other fixture and benchmark loads were idle.

| Model | Mode | Before median | Before p95 | Repaired median | Repaired p95 |
|---|---|---:|---:|---:|---:|
| Base | Lexical | 134.09 ms | 140.15 ms | 12.60 ms | 18.88 ms |
| Base | Semantic | 12.15 ms | 14.54 ms | 10.30 ms | 11.97 ms |
| Base | Hybrid | 153.23 ms | 184.11 ms | 24.28 ms | 37.49 ms |
| Code | Lexical | 135.52 ms | 139.78 ms | 12.43 ms | 18.24 ms |
| Code | Semantic | 7.83 ms | 11.59 ms | 11.74 ms | 13.35 ms |
| Code | Hybrid | 144.66 ms | 148.82 ms | 20.74 ms | 34.74 ms |

Code semantic search took longer in the repaired local run. Across the thirty questions its result count rose from 89 to 150 of 150 available slots after lowering the similarity cutoff. A shorter follow-up alternated both binaries on the same upgraded database. The repaired binary recorded medians of 8.13 and 8.86 ms, and the pre-repair binary recorded 7.42 and 7.96 ms. The table retains the original seven-round measurements. These measurements cover one sequential run per version on this host. They measure the complete application search path, including database queries and result construction. The 0.1 receipt supplies relevance and citation evidence. It has no directly comparable latency measurement because its optimized build and measurement protocol differ.

An intermediate repair exposed a query-plan problem that repeatedly calculated scoped document statistics. That run was stopped before the final measurement. Its partial diagnostic results are retained separately from the paired before/final receipt.

### Indexing and migration cost

First-time indexing used separate fresh databases with the identical persistent frozen corpus. Timings include process startup, model loading, extraction, embedding, passage writes, and native search indexing. The repaired indexing measurement used the finalized index/storage implementation before the last query-only adjustment.

| Model | Before first index | Repaired first index | Passages | New embeddings |
|---|---:|---:|---:|---:|
| Base | 9.73 s | 16.17 s | 6,114 | 5,966 |
| Code | 49.30 s | 53.36 s | 6,011 | 5,863 |

Each model reused 148 duplicate-content embeddings in both versions. The repaired index stores native search postings and inline vectors. Its first-time indexing added 6.43 seconds for base and 4.06 seconds for code in this run. Before the final query measurements, an unchanged refresh of each existing model reported all 123 files unchanged and zero new embeddings.

On the populated paired database, migration `000002_add_passage_terms` took 4.20 seconds and `000003_inline_embeddings` took 2.10 seconds, including command startup. Applying all three migrations to the separate empty indexing database took 91 ms. One original pre-upgrade citation per model was saved before migration and resolved afterward with exactly the same handle, path, lines, and text. The final binary reported no pending migrations.

### Citations and identities

The benchmark exercised the actual binaries, stdin batch queries, JSON output, all three ranking modes, and citation lookup. Every distinct returned citation was resolved through `get` and checked against its original search result and the exact source excerpt within its stated lines. All 523 citations from 0.1, 225 from before repair, and 523 from the final repaired run passed.

The base encoder identity was `potion-base-32M/encoding-v1/fca56a254fae6b1757b328621f336f4b618279ee16815dc8c8a542af6f31c019`. The code identity was `potion-code-16M-v2/encoding-v1/895f6cd8b359e9336b68a24347c629f5e6b8defcbfcab6bc53a5d40d7d514550`.

| Executable | SHA-256 |
|---|---|
| 0.1 baseline | `60b289c2e2acc5c315e67fefcb93d0e04860cd21a69ed16e9e7809d3de75c4d0` |
| Before repair | `9f17570a2c8a3ab19977d0e401fe97787e2003dde62d3549f41014140b99dd34` |
| Final repaired | `1ab6df8ce59479fc5f91e0c5f07acf6155584cfde3dd5aa6ca50b3e9f672c790` |
| Repaired index/storage measurement | `3377791a218f8701d227434f6c616191e060adca7eb822260696fe66219be339` |

HTTP behavior, concurrent refreshes, rollback, and the other evidence workflows have separate acceptance checks.

### Follow-up Laravel query and cache optimizations

This comparison uses the repaired 0.2 binary above as the control. Each model and mode received the same thirty questions on the same PostgreSQL index. Separate debug processes ran in prior, optimized, optimized, prior order. Each process discarded one warmup round and timed three rounds, yielding 180 observations per binary per mode. Every ordered hit, including its citation and excerpt, matched. Thirty additional hybrid comparisons covered limits 5, 20, 21, 32 and 100, including root and source-kind filters.

| Model | Mode | Prior median (ms) | Prior p95 (ms) | Optimized median (ms) | Optimized p95 (ms) |
|---|---|---:|---:|---:|---:|
| Base | lexical | 11.22 | 16.53 | 11.27 | 16.88 |
| Base | semantic | 11.11 | 13.26 | 11.61 | 13.80 |
| Base | hybrid | 23.80 | 38.33 | 22.82 | 35.22 |
| Code | lexical | 12.80 | 18.95 | 12.84 | 19.55 |
| Code | semantic | 11.86 | 13.80 | 10.92 | 13.63 |
| Code | hybrid | 20.71 | 33.59 | 20.12 | 31.76 |

Fresh indexing of the same 123 files in separate databases took 14.94 s before and 14.57 s after for base, and 51.89 s before and 51.79 s after for code. These are single paired observations per model. Both binaries produced matching index statistics and byte-identical ordered exports of passage IDs, paths, lines, excerpts, vectors and cached vectors with their keys. The integration fixture counted three embedding-cache insert statements for 205 new vectors, followed by zero additional inserts on an unchanged refresh.

A temporary instrumented build timed the optimized code-model semantic path separately. For 210 warm top-five queries, Laravel ranked-key retrieval (including query embedding) took 8.19 ms median and 9.27 ms p95. Loading the projected fields, restoring rank order and constructing citations took 1.29 ms median and 1.85 ms p95. Transaction setup and model identity checks sit outside these two timers. These measurements locate time within the optimized path.

### Release comparison with pre-Laravel Semlar

These timings compare Semlar 0.1 at `ca6a03b4` with the Laravel Rust 0.2 release build on the frozen corpus. Each model and mode ran two warmup rounds and seven measured rounds of 30 questions. Latencies cover the application's warm search path. The hit columns give the numbers of questions with an accepted file and an anchored passage among the first five results.

| Model and mode | 0.1 file / passage | 0.2 file / passage | 0.1 median / p95 (ms) | 0.2 median / p95 (ms) |
|---|---:|---:|---:|---:|
| Base lexical | 24 / 21 | 24 / 21 | 1.96 / 3.06 | 10.81 / 16.48 |
| Base semantic | 20 / 18 | 20 / 18 | 8.35 / 8.87 | 5.97 / 6.18 |
| Base hybrid | 24 / 21 | 24 / 21 | 10.76 / 12.25 | 17.78 / 24.17 |
| Code lexical | 24 / 21 | 24 / 21 | 2.08 / 3.23 | 10.54 / 16.04 |
| Code semantic | 24 / 19 | 24 / 19 | 4.65 / 4.90 | 4.78 / 6.23 |
| Code hybrid | 28 / 22 | 28 / 21 | 7.34 / 8.50 | 16.96 / 23.37 |
| Code hybrid with 0.2 `--rerank` | 28 / 22 | 28 / 22 | 7.34 / 8.50 | 17.96 / 25.97 |

The optional reranker moved the cycle guard for `rust-anything-24` from seventh to third. On 33 held-out questions, both settings scored 28 files and 23 passages for base and 31 files and 25 passages for code. On six fresh questions, both settings and models scored six files and five passages. The separate debug acceptance run recorded a reranked code-hybrid p95 of 35.63 ms against the preset 34.94 ms ceiling, so the default remains ordinary hybrid.

Across both release binaries, 1,048 distinct binary/model/citation combinations resolved through the CLI to the original source lines. The timings precede the batch encoder change below. On the final release build, all 210 query configurations retained their ordered top-five source locations and anchor outcomes.

#### Laravel's vector index on this corpus

Laravel Rust documents `table.vector_index("embedding")` for an existing vector column. We tested it on a disposable copy of the 6,011-passage code index. PostgreSQL selected HNSW for nearest-neighbor search. On 30 questions with three timed rounds, semantic p95 fell from 4.11 to 0.84 ms. The aggregate hit counts held at 24 files and 19 passages, although three questions returned a different ordered top five. Reranked hybrid passage hits fell from 22 to 21. Ten root- and kind-filtered searches returned only 12 of the 50 hits returned by exact search. Semlar therefore retains exact cosine search by default. This experiment used the default HNSW settings. [Laravel Rust schema guide](https://docs.rs/crate/laravel-rust/0.1.4/source/docs/schema.md) · [pgvector indexing and filtering](https://github.com/pgvector/pgvector#filtering)

### Batch embedding throughput

The control is the serial 0.2 release immediately before the batch change. The updated service uses the same scalar encoder for each row, distributing batches of eight or more across a shared Rayon pool. Laravel Search indexing and the HTTP endpoint share that encoder.

| Model | Texts per request | Serial JSON median (ms) | Parallel JSON median (ms) | Packed float32 median (ms) | Packed float32 p95 (ms) | Packed texts/s at median |
|---|---:|---:|---:|---:|---:|---:|
| Base | 1 | 0.216 | 0.196 | 0.203 | 0.216 | 4,931 |
| Base | 100 | 3.559 | 2.823 | 1.363 | 1.537 | 73,356 |
| Base | 256 | 9.364 | 6.730 | 2.912 | 3.220 | 87,898 |
| Code | 1 | 0.455 | 0.433 | 0.420 | 0.435 | 2,383 |
| Code | 100 | 17.862 | 4.780 | 3.896 | 4.098 | 25,665 |
| Code | 256 | 46.914 | 10.887 | 8.987 | 9.691 | 28,487 |

A single local HTTP client posted deterministic source excerpts from the frozen corpus over a persistent loopback connection. The 256-text request contained 223,626 bytes of source text, with a median of 855 bytes per excerpt. Each measurement includes request transfer, encoding, response serialization and reading the full body. It excludes cold model loading, client-side float decoding and database writes. Each model ran in serial, parallel, parallel, serial order, with two warmup requests per size and format in each process and 20 measured requests per table cell across both processes.

At 256 texts, the packed responses were 524,288 bytes for base and 262,144 bytes for code, down from 1,627,120 and 796,683 bytes of JSON. For both models at all three sizes, decoding the serial and parallel JSON to float32 produced byte-identical matrices to the packed responses.

### Fast embeddings for local apps

We tested a documentation assistant with 24 questions and 24 passages from Semlar’s own guides. Each question had one expected passage. We froze the questions, passages and labels before encoding, then ranked passages by cosine similarity alone.

| Model | Expected passage first | In the top five | One text, median | 256 texts, median |
|---|---:|---:|---:|---:|
| Potion Base 32M | 21/24 | 24/24 | 0.180 ms | 1.741 ms |
| Potion Retrieval 32M | 20/24 | 24/24 | 0.168 ms | 1.543 ms |
| BGE Small EN v1.5 | 23/24 | 24/24 | 27.30 ms | 9,371 ms |

On an Apple M2 Max, the two Potion models ran through Semlar’s packed HTTP endpoint over a persistent loopback connection. BGE ran in a separate Python experiment with ONNX Runtime 1.23.2 on CPU, using the model’s retrieval prefix for queries and normalized CLS vectors. Its timing excludes HTTP. Each runtime used four compute threads. Timings cover document encoding after three warmups, with 15 measured requests per batch size. The batch of 256 cycles through the same 24 passages. BGE pads each batch to its longest input.

Base remains the default. Potion Retrieval had comparable latency and one fewer first-place answer on this small, hand-labeled task. BGE gained two first-place answers over base at substantially higher CPU latency. These measurements cover short English documentation passages. [BGE model and pooling instructions](https://huggingface.co/BAAI/bge-small-en-v1.5/tree/5c38ec7c405ec4b44b94cc5a9bb96e735b38267a)

### Finding the line that caused a bug

We searched committed Go sources from three pre-fix jskill revisions. Each comparison used the same index, base embedding model, query, and ten-result limit across all three modes. The benchmark checks the file, line range, and source text at the known cause. For the lock-wait case it scores the supporting test separately.

| Query target | Hybrid | Previous reranker | Diagnostic reranker |
|---|---:|---:|---:|
| Validator rejecting an omitted lock wait | 10th | 10th | 3rd |
| Supporting test when requested explicitly | 1st | 1st | 1st |
| Parser rejecting a missing selection-config path | Outside top 10 | Outside top 10 | Outside top 10 |
| Hidden Markdown file admitted to knowledge search | Outside top 10 | Outside top 10 | Outside top 10 |

Following the diagnostic results in order reached the lock-wait guard after three distinct files, compared with five for both earlier modes. The two held-out bugs concern a parser field annotation and a missing exclusion. Neither produced a top-ten causal hit. This limits the case for enabling diagnostic reranking by default.

Across the existing 33 held-out questions, code-model passage hits in the top five rose from 25 to 26 against the previous reranker. Base-model hits stayed at 23. Both models retained their previous reranked hit counts on the original 30 questions and six additional questions. On the existing 210-query debug code-model timing check, warm p95 was 28.21 ms against the 34.936 ms ceiling. That timing uses the frozen three-repository corpus. The separate jskill lock-wait query on the base model measured 57.83 ms p95 over seven warm runs.

To reproduce the diagnostic cases, supply an unchanged 0.2 release binary, the candidate binary, a jskill clone containing the pinned revisions, and a fresh disposable PostgreSQL database. The runner migrates that database and indexes temporary source snapshots. It prints line ranks, distinct file counts, and warm latency per query. [Case definitions](fixtures/diagnostic-ranking.json)

```sh
python3 scripts/diagnostic_bench.py --jskill /path/to/jskill \
  --baseline /path/to/previous/semlar --candidate target/release/semlar \
  --database-url postgresql://localhost/semlar_diagnostic_bench
```

### Winter 2026 CPU embedding comparison

**Retain Potion Code v2 for cited code retrieval.** On the 33 held-out questions, ordinary hybrid search returned the accepted file and source lines in the top five for 25 questions with Potion, 22 with Granite and 21 with Bekko. Granite recovered one passage Potion missed and lost four that Potion found. Bekko lost four and gained none. All citations resolved correctly.

| Model | Frozen hybrid file / anchored hits @5 (30) | Held-out hybrid file / anchored hits @5 (33) | Held-out hybrid median / p95 | Fresh code index | Application size |
|---|---:|---:|---:|---:|---:|
| Potion Code v2, 256d | 28 / 21 | 31 / **25** | 16.67 / 23.90 ms | 7.51 s | 80.70 MiB |
| Bekko Static v1, 512d FP16 | 24 / 21 | 27 / **21** | 18.63 / 26.05 ms | 10.61 s | 99.05 MiB |
| IBM Granite 97M Multilingual R2, 384d | 25 / 22 | 28 / **22** | 23.86 / 31.03 ms | 270.99 s | 89.00 MiB |

The table below lists every held-out hybrid question whose anchored outcome changed against Potion. A loss identifies the passage Potion returned. A gain identifies the passage the candidate recovered. Both candidates missed the same three Laravel application passages.

| Question | Returned passage in frozen source | Bekko vs Potion | Granite vs Potion |
|---|---|---|---|
| Where do scoped npm subpath imports reduce to the package name? | `rust-anything/src/ts/deps.rs:35–47` (anchor 36) | Both missed | Gain |
| Where is a session status message shared with Inertia pages? | `laravel/app/src/http/middleware/handle_inertia_requests.rs:7–12` (anchor 10) | Loss | Loss |
| Where is the Inertia error component chosen? | `laravel/app/src/http/middleware/handle_inertia_requests.rs:14–16` (anchor 15) | Loss | Loss |
| Where is the JSON endpoint exposing the framework version registered? | `laravel/app/src/routes/api.rs:4–6` (anchor 5) | Loss | Loss |
| How does panic detection honor an INFALLIBLE comment on the previous line? | `rust-anything/src/error_paths.rs:208–234` (anchor 224) | Loss | Both hit |
| Which HTTP methods bypass the default CSRF middleware checks? | `laravel/docs/csrf.md:22–30` (anchor 28) | Both hit | Loss |

Granite did improve **semantic-only** anchored retrieval, reaching 21/30 frozen and 21/33 held-out against Potion's 19/30 and 19/33. Bekko scored 17/30 and 13/33. The single lexical control scored 21/30 and 21/33. Across both question sets, all three hybrid runs reached the accepted lines for 9/9 exact identifiers and 4/10 symptom queries. Potion found the right file for all ten symptom queries. Both candidates found it for nine.

On the 24-question documentation fixture, semantic search ranked the expected passage first for Potion 18 times, Bekko 21 times and Granite 24 times. Top-five counts were 24, 23 and 24 respectively. Hybrid ranked the expected passage first on all 24 questions for every model. At the default clustering threshold of 0.75, Granite grouped 8/12 related Laravel documentation pairs and falsely merged 2/12 unrelated pairs. Potion and Bekko each grouped 2/12 related pairs and falsely merged 0/12.

The December 2–3 run used isolated CPU release builds on the M2 Max. PostgreSQL indexed the same 6,011 ordered code passages and 24 ordered documentation passages for every model. Both candidate encoders matched their reference implementations within a maximum absolute error of `2.4e-7`. Neither truncated any passage or query. Every distinct citation from search or clustering passed Semlar lookup and frozen-source checks, covering 6,011 code citations and 24 documentation citations per model.

The latency columns use 231 warm held-out queries per model after two discarded rounds. The fresh-index column measures one end-to-end CLI run per model, after schema migration. The candidate timings include local Python worker communication and ONNX CPU inference. Potion used its native Rust encoder. The relative costs apply to these implementations and this corpus.
