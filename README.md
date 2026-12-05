<h1 align="center"><img src="docs/assets/semlar-logo.png" width="520" alt="Semlar"></h1>

**Fast local embeddings for your apps. Cited search for code and document collections.** Run one Semlar process and any app or script on your machine can turn text into vectors over HTTP. For code search, ask a question in your own words and jump to the lines that answer it.

## Install and ask your first question

On Apple Silicon macOS, run these commands from the checkout you want to search.

```sh
brew install dotcommander/tap/semlar
semlar ask 'When do retries stop?'
```

Open the path and line range on the first line. The matching source excerpt follows. Local questions work offline with the Semlar executable alone. Once you index a checkout, the same command searches its index from any directory inside it.

### Search with a regex

Regex search requires ripgrep. On macOS, run `brew install ripgrep`.

```sh
semlar find 'retry|backoff'
```

Add `--ask 'When do retries stop?'` to rank the matching excerpts against a question.

## Download the Apple Silicon executable

Download the [v0.8.1 archive](https://github.com/dotcommander/semlar/releases/download/v0.8.1/semlar-0.8.1-macos-aarch64.tar.gz) and its [SHA-256 checksum](https://github.com/dotcommander/semlar/releases/download/v0.8.1/SHA256SUMS). These commands verify the download and install the executable:

```sh
(
  set -e
  cd "$(mktemp -d)"
  release=https://github.com/dotcommander/semlar/releases/download/v0.8.1
  curl -fLO "$release/semlar-0.8.1-macos-aarch64.tar.gz"
  curl -fLO "$release/SHA256SUMS"
  shasum -a 256 -c SHA256SUMS
  tar -xzf semlar-0.8.1-macos-aarch64.tar.gz
  mkdir -p "$HOME/.local/bin"
  install -m 755 semlar-0.8.1-macos-aarch64/semlar "$HOME/.local/bin/semlar"
)
export PATH="$HOME/.local/bin:$PATH"
semlar --version
```

## Get embeddings for your app

Start the server. If prompted, accept the model installation. Embeddings work without PostgreSQL or a repo index.

```sh
semlar serve
```

Copy the printed request into another terminal. With the default port, it looks like this.

```sh
curl -fsS http://127.0.0.1:8000/api/embed \
  -H 'Content-Type: application/json' \
  -d '{"texts":["retry a failed job","resume an interrupted task"]}'
```

Expected result: **2 vectors × 512 dimensions** in the JSON `embeddings` array, in input order. To choose a different port, run `semlar serve --port 8787` and use the URL it prints.

Send up to 256 texts per request. In the local HTTP benchmark, the warm default model returned packed float32 vectors in **0.20 ms for one text** and **2.91 ms for 256 texts** (medians). [Batch benchmark and methodology](BENCHMARK.md#batch-embedding-throughput) · [Request packed vectors](docs/http.md#read-packed-float32-vectors)

For apps that match questions to documents, try the retrieval-tuned `potion-retrieval-32M` on the same endpoint. [Select the retrieval model](docs/setup.md#use-the-retrieval-model-for-app-embeddings)

To split a document before embedding it, send its text to `POST /api/chunk`. Each passage includes its token count and exact source location. [Chunk a document](docs/http.md#chunk-a-document)

## Run your first search

With PostgreSQL running and pgvector installed on the server, create the database once and select it for your shell:

```sh
createdb semlar
export DATABASE_URL="postgresql://localhost/semlar"
```

From your checkout, run:

```sh
semlar index .
semlar ask 'When do retries stop?'
```

Accept any prompts to apply pending migrations and install the model. On later runs, `index .` refreshes this checkout. Indexed questions use hybrid ranking across the nearest registered checkout, including when you pipe the output.

### Indexed ranking, filters, and batch output

```sh
semlar search 'When do retries stop?' --root . --mode hybrid --kind code --limit 5
semlar search --root . --stdin --json < questions.txt
```

Use the explicit root command printed by `index` to search this checkout from elsewhere. [Command guide](docs/commands.md)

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

To install Semlar and the optional `semlar-review` companion from source, run these commands in the Semlar checkout.

```sh
cargo install --locked --path . --root "$HOME/.local" --bin semlar --bin semlar-review
export PATH="$HOME/.local/bin:$PATH"
```

[Start the embedding server](#get-embeddings-for-your-app) or [index a checkout](#run-your-first-search).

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

Semlar reads a unified diff from stdin and retrieves cited excerpts for its changed lines.

```sh
semlar index "$PWD"
git diff | semlar review-context --root "$PWD" --budget 1500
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
