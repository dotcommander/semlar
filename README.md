<h1 align="center"><img src="docs/assets/semlar-logo.png" width="520" alt="Semlar"></h1>

**Fast local embeddings for your apps. Cited search for code and document collections.** Run one Semlar process and any app or script on your machine can turn text into vectors over HTTP. For code search, ask a question in your own words and jump to the lines that answer it.

## Try code search

From a checkout with ripgrep (`rg`) installed, ask a question:

```sh
semlar find --ask 'When do retries stop?'
```

The first line gives the path and line range, followed by the source excerpt. This search runs locally without a model or database. To restrict candidates to lines matching a regex, pass it before the question:

```sh
semlar find 'retry|backoff' --ask 'When do retries stop?'
```

In Semlar’s own checkout, use `semlar find ordered_batch` to see where embedding switches from serial to parallel processing.

## Install Semlar on Apple Silicon macOS

Download the [v0.5.0 archive](https://github.com/dotcommander/semlar/releases/download/v0.5.0/semlar-0.5.0-macos-aarch64.tar.gz) and its [SHA-256 checksum](https://github.com/dotcommander/semlar/releases/download/v0.5.0/SHA256SUMS). These commands verify the download and install the executable:

```sh
(
  set -e
  cd "$(mktemp -d)"
  release=https://github.com/dotcommander/semlar/releases/download/v0.5.0
  curl -fLO "$release/semlar-0.5.0-macos-aarch64.tar.gz"
  curl -fLO "$release/SHA256SUMS"
  shasum -a 256 -c SHA256SUMS
  tar -xzf semlar-0.5.0-macos-aarch64.tar.gz
  mkdir -p "$HOME/.local/bin"
  install -m 755 semlar-0.5.0-macos-aarch64/semlar "$HOME/.local/bin/semlar"
)
export PATH="$HOME/.local/bin:$PATH"
semlar --version
```

The archive prints `Semlar 0.5.0` and supports question-only `find`. Install ripgrep (`brew install ripgrep`) if your checkout lacks the `rg` command. Build from the current source for interactive checkout selection and the first-run server prompt.

## Get embeddings for your app

With a build from the current source, start the server and accept the model installation prompt if it appears. The embedding endpoint works without PostgreSQL or a repo index.

```sh
semlar serve --host 127.0.0.1 --port 8787
```

From another terminal, embed two texts in one request.

```sh
curl -fsS http://127.0.0.1:8787/api/embed \
  -H 'Content-Type: application/json' \
  -d '{"texts":["retry a failed job","resume an interrupted task"]}'
```

The default model returns one 512-dimensional vector per text in input order. Use the vectors to find similar notes, group related stories, or rank search results in your own app.

Send up to 256 texts per request. In the local HTTP benchmark, the warm default model returned packed float32 vectors in **0.20 ms for one text** and **2.91 ms for 256 texts** (medians). [Batch benchmark and methodology](BENCHMARK.md#batch-embedding-throughput) · [Request packed vectors](docs/http.md#read-packed-float32-vectors)

For apps that match questions to documents, try the retrieval-tuned `potion-retrieval-32M` on the same endpoint. [Select the retrieval model](docs/setup.md#use-the-retrieval-model-for-app-embeddings)

To split a document before embedding it, send its text to `POST /api/chunk`. Each passage includes its token count and exact source location. [Chunk a document](docs/http.md#chunk-a-document)

## Run your first search

In the Semlar checkout, index the repo once. Then ask a question in your own words.

```sh
semlar index .
semlar search 'When do we encode texts in parallel?' --kind code --limit 1
```

```text
src/search_model.rs:158-172 [code] ordered_batch  sem1-1497-…
    …
    if texts.len() < 8 {
        return texts.iter().map(|text| encode(text)).collect();
    }
    texts
        .par_iter()
        …
```

**The answer is eight texts.** Smaller batches run serially. You can open the file at that line or pass the full citation handle to `semlar get` to read the function again. Examples below use repo-relative paths and shorten long output with `…`. Handles depend on your index.

New here? [Set up Semlar](#set-up-once), then run the search above.

## Search a collection of notes

With the database configured, register a folder of Markdown and plain-text records. Use its path on every query to keep results inside the collection.

```sh
semlar index --notes-only ./records
semlar status --root ./records --json
semlar search 'how do we restore a backup?' --root ./records --kind note --json
semlar cluster --root ./records --kind note --threshold 0.80 --json
```

Scoped search returns the committed index generation, source digest, and byte and line ranges. Clustering groups similar passages for comparison. Each member keeps its own citation. After editing records, run the index command again to publish a fresh generation. [Command guide](docs/commands.md#work-with-more-than-one-project) · [HTTP snapshot and citations](docs/http.md#read-the-committed-index)

## You need

- **To build** — Rust 1.99 or newer, Cargo, and a C/C++ toolchain.
- **To store the index** — a running PostgreSQL server with pgvector installed.
- **To download the model** — Python 3 and curl. Once downloaded, the model runs locally.

<a name="build-and-try-it"></a>

## Set up once

From the Semlar checkout, install the CLI and download the default model.

```sh
cargo install --locked --path . --root "$HOME/.local" --bin semlar --bin semlar-review
export PATH="$HOME/.local/bin:$PATH"
./scripts/setup-model
```

For embeddings, you can now [start the server](#get-embeddings-for-your-app). For repo search, create a local database for the index. These commands use your PostgreSQL login.

```sh
createdb semlar
export DATABASE_URL="postgresql://localhost/semlar"
semlar migrate --force
```

## Pick a task

### Find the setting you need to change

You keep model files on another disk. Which setting points Semlar there?

```sh
semlar refs SEMLAR_MODEL_DIR
```

```text
[code]
…
src/config.rs:10  #[env("SEMLAR_MODEL_DIR")]  sem1-258-…
```

Set `SEMLAR_MODEL_DIR` to your prepared model directory. The same command lists other places that read or document that setting.

### Find what triggered an error

You see an error in a log. Give Semlar the message to find the condition that produced it.

```sh
semlar trace 'cannot embed empty text'
```

```text
src/search_model.rs:148  literal message
  Matched "cannot embed empty text"
  sem1-519-…
…
        if text.trim_start().is_empty() {
            bail!("cannot embed empty text");
        }
```

The check also rejects whitespace-only input. That tells you which values to look for in the failing batch. For a failing Rust test, you can pipe its output directly into `semlar trace`.

### Give a reviewer the surrounding code

The companion CLI reads a unified diff and retrieves cited excerpts for its changed lines.

```sh
semlar index "$PWD"
git diff | semlar-review context --root "$PWD" --budget 1500
```

For staged diffs, coverage and patch citations, see the [patch-review command guide](docs/commands.md#review-a-patch).

## Go further

- [Command guide](docs/commands.md) — find call-name matches, related tests, or similar code in another repo.
- [HTTP API](docs/http.md) — search from an app or embed up to 256 texts at once.
- [Setup guide](docs/setup.md) — use the code model or configure a different database.

<a name="rebuild-an-index-from-01"></a>

**Upgrading from 0.3.0?** [Migrate and refresh the existing index](docs/setup.md#upgrade-a-running-search-service).

**Upgrading from 0.1?** Keep your SQLite database for old citations. [Rebuild the index in PostgreSQL](docs/setup.md#rebuild-an-index-from-01)

[Benchmarks](BENCHMARK.md) · [Release notes](CHANGELOG.md) · [MIT license](LICENSE) · [Third-party notices](THIRD_PARTY.md)
