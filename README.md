<h1 align="center"><img src="docs/assets/semlar-logo.png" width="520" alt="Semlar"></h1>

**Find the code behind a question.** Semlar searches your local repositories and returns a source excerpt, its file and lines, and a handle you can use to open it again.

## You need

- **To build** — Rust 1.99 or newer, Cargo, and a C/C++ toolchain.
- **To store the index** — a running PostgreSQL server with pgvector installed.
- **To download the model** — Python 3 and curl. Once downloaded, the model runs locally.

<a name="build-and-try-it"></a>

## Set up once

From the Semlar checkout, build the CLI and download the default model.

```sh
cargo build --release --locked --bin semlar
export PATH="$PWD/target/release:$PATH"
./scripts/setup-model
```

Create a local database for the index. These commands use your PostgreSQL login.

```sh
createdb semlar
export DATABASE_URL="postgresql://localhost/semlar"
semlar migrate --force
```

## Run your first search

```sh
semlar index "$PWD"
semlar search 'where are batches of embeddings computed?' --limit 3
```

**Each hit starts with a file and line range.** Read the excerpt below it, or copy its handle and run `semlar get HANDLE` to reopen it.

## Pick a task

### Find where a setting is used

```sh
semlar refs SEMLAR_MODEL_DIR
```

In this repo, one match is `#[env("SEMLAR_MODEL_DIR")]` at line 10 of [src/config.rs](src/config.rs#L10).

### Trace a failing test

In an indexed Rust project, pipe the failure into Semlar. It looks for the reported file and line or the code that emitted the message.

```sh
cargo test 2>&1 | semlar trace
```

### Review an unstaged change

Refresh the index so it contains your edits. Then collect the relevant source in a 1,500-token budget.

```sh
semlar index "$PWD"
git diff | semlar review-context --root "$PWD" --budget 1500
```

## Go further

- [Command guide](docs/commands.md) — find callers, related tests, or code in another repo.
- [HTTP API](docs/http.md) — search from an app or embed up to 256 texts at once.
- [Setup guide](docs/setup.md) — use the code model or configure a different database.

<a name="rebuild-an-index-from-01"></a>

**Upgrading from 0.1?** Keep your SQLite database for old citations. [Rebuild the index in PostgreSQL](docs/setup.md#rebuild-an-index-from-01)

[Benchmarks](BENCHMARK.md) · [Release notes](CHANGELOG.md) · [MIT license](LICENSE) · [Third-party notices](THIRD_PARTY.md)
