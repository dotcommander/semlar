<h1 align="center"><img src="docs/assets/semlar-logo.png" width="520" alt="Semlar"></h1>

**Search code and documents, open cited passages, and serve local embeddings to your apps.**

[Use embeddings in an app](docs/http.md#use-embeddings-in-an-app) · [Install Semlar](#install-and-ask-your-first-question)

<a id="install-semlar"></a>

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

## Install a release archive

On Linux x86_64 or arm64, or for a manual Apple Silicon install, run this block. It selects the archive for your machine and verifies its entry in the release's shared checksum file. The Linux build baseline is Debian 12 (glibc 2.36).

```sh
(
  set -e
  case "$(uname -s)-$(uname -m)" in
    Darwin-arm64)  target=macos-aarch64 ;;
    Linux-x86_64)  target=linux-x86_64 ;;
    Linux-aarch64) target=linux-aarch64 ;;
    *) echo "Unsupported platform" >&2; exit 1 ;;
  esac
  cd "$(mktemp -d)"
  release=https://github.com/dotcommander/semlar/releases/download/v0.9.0
  name=semlar-0.9.0-$target
  curl -fLO "$release/$name.tar.gz"
  curl -fLO "$release/SHA256SUMS"
  awk -v file="$name.tar.gz" '$2 == file {print; n++} END {exit n != 1}' SHA256SUMS > selected.sha256
  if [ "$target" = macos-aarch64 ]; then
    shasum -a 256 -c selected.sha256
  else
    sha256sum -c selected.sha256
  fi
  tar -xzf "$name.tar.gz"
  mkdir -p "$HOME/.local/bin"
  install -m 755 "$name/semlar" "$HOME/.local/bin/semlar"
)
export PATH="$HOME/.local/bin:$PATH"
semlar --version
```

For future shells, add the `export PATH` line to `~/.zshrc` for zsh or `~/.bashrc` for Bash.

<a id="get-embeddings-for-an-app"></a>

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

From the checkout you want to index, run this once with Docker running and the Semlar CLI, Python 3 and curl installed. The container listens on loopback port 55432 and stores the index in the named volume `semlar-pgdata`. This example creates a checkout-local `.env`. If you already have one, merge the two settings below into it first.

```sh
(
  set -eu
  docker run -d --name semlar-postgres \
    -p 127.0.0.1:55432:5432 -v semlar-pgdata:/var/lib/postgresql/data \
    -e POSTGRES_USER=semlar -e POSTGRES_PASSWORD=semlar -e POSTGRES_DB=semlar \
    pgvector/pgvector:0.8.7-pg17
  tries=0
  until docker exec semlar-postgres pg_isready -h 127.0.0.1 -U semlar -d semlar >/dev/null; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ] || { docker logs semlar-postgres; exit 1; }
    sleep 1
  done
  if [ ! -e .env ]; then
    (umask 077; set -C; cat > .env <<'SETTINGS'
DATABASE_URL=postgresql://semlar:semlar@127.0.0.1:55432/semlar
SEMLAR_MODEL=potion-base-32M
SETTINGS
    )
  fi
  semlar model install
  semlar migrate --force
  semlar index .
  semlar ask 'When do retries stop?'
)
```

Semlar reads `.env` from the directory where you run the command. Exported environment variables take precedence. Keep local credentials out of version control. To search again from a fresh shell, return to this checkout and run the same `semlar ask` command. Restart a stopped container with `docker start semlar-postgres`.

**Already running PostgreSQL with pgvector?** Create a database once, then migrate and index from your checkout.

```sh
createdb semlar
export DATABASE_URL="postgresql://localhost/semlar"
semlar model install
semlar migrate --force
semlar index .
semlar ask 'When do retries stop?'
```

On later runs, `semlar index .` refreshes this checkout. Indexed questions use hybrid ranking across the nearest registered checkout.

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
semlar search 'how do we restore a backup?' --root ./records --kind note --json
```

<a id="set-up-once"></a>
<a id="build-and-try-it"></a>

## Build from source

Build with Rust 1.99 or later, Cargo, and a C/C++ toolchain. On a supported build platform, `scripts/package-release` builds its native archive in `target/packages/`.

To install Semlar and the optional `semlar-review` companion from source, run these commands from the directory where you want to clone Semlar.

```sh
git clone --branch v0.9.0 https://github.com/dotcommander/semlar.git
cd semlar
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

Review the supplied hunks and reopen their citations without a database or model:

```sh
git diff | semlar review
```

For indexed evidence and saved patch citations, see the [patch-review guide](docs/commands.md#review-a-patch).

## Go further

- [Command guide](docs/commands.md) for working with note collections, tracing errors, and reviewing a diff.
- [HTTP API](docs/http.md) for chunking documents, embedding batches, and reading an index.
- [Setup guide](docs/setup.md) for alternate models, database configuration, and upgrades.
- [Benchmarks](BENCHMARK.md) for latency and retrieval measurements.

[Release notes](CHANGELOG.md) · [MIT license](LICENSE) · [Third-party notices](THIRD_PARTY.md)
