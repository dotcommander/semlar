# Contributing to Semlar

Run the following commands from the checkout.

## Toolchain and model assets

Develop on Apple Silicon macOS with Cargo and the Xcode Command Line Tools. Rustup applies the Rust 1.100.1 pin in `rust-toolchain.toml` and installs its Rustfmt and Clippy components. Homebrew users can use a matching installed toolchain. The package declares Rust 1.99 as its minimum. Put Git, curl, and the PostgreSQL client tools `psql`, `createdb`, and `dropdb` on your PATH.

Install the three pinned models with the CLI built from this checkout.

```sh
cargo run --locked --bin semlar -- model install --model potion-base-32M
cargo run --locked --bin semlar -- model install --model potion-code-16M-v2
cargo run --locked --bin semlar -- model install --model potion-retrieval-32M
```

## Clean up local Rust builds

Run `scripts/clean-rust --dry-run` to preview cleanup and `scripts/clean-rust` to remove the checkout's debug and release artifacts. The command preserves release archives in `target/packages/` and leaves shared Cargo caches, installed binaries, and model files in place.

## PostgreSQL integration tests

Use a test PostgreSQL server with pgvector installed. The fixture role needs permission to connect to the maintenance database, create and drop its own disposable databases, and enable the `vector` extension in each. If your server restricts extension creation, use a test administrator or arrange for its fixture databases to inherit the extension from the default database template.

Set the administrative URL to match your server and role. This example uses a local socket and the current login role. The fixtures supply their own database URLs, so clear any `SEMLAR_DATABASE_URL` or `DB_WRITE_URL` overrides in your test shell.

```sh
unset SEMLAR_DATABASE_URL DB_WRITE_URL
export SEMLAR_TEST_ADMIN_URL=postgres:///postgres
cargo test --locked --test edit_freshness freshness_and_citation_recovery_remain_model_free -- --ignored
```

To include the regular suite, the fixture-backed integration tests, and the frozen Go tokenizer fixtures, run the following. The two omitted tests have separate setup below.

```sh
cargo test --locked -- --include-ignored \
  --skip paused_walk_releases_connection_and_retains_captured_generation \
  --skip generated_go_ids
```

## Freshness database test

The paused-walk test needs a separate, already migrated database. With the local socket setup above, create a disposable database and use the checkout binary to migrate it. For a remote test server, use the same role, host, port, and connection options in `SEMLAR_TEST_FRESHNESS_URL` as in `SEMLAR_TEST_ADMIN_URL`, with the disposable database name.

```sh
freshness_db=semlar_freshness_$$
createdb --maintenance-db "$SEMLAR_TEST_ADMIN_URL" "$freshness_db"
export SEMLAR_TEST_FRESHNESS_URL="postgres:///$freshness_db"
SEMLAR_DATABASE_URL="$SEMLAR_TEST_FRESHNESS_URL" cargo run --locked --bin semlar -- migrate --force
cargo test --locked --lib paused_walk_releases_connection_and_retains_captured_generation -- --ignored
dropdb --maintenance-db "$SEMLAR_TEST_ADMIN_URL" "$freshness_db"
```

## External Go tokenizer oracle

Set `SEM_TOKEN_ORACLE` to an executable implementing the Go tokenizer oracle. It receives the pinned base model's tokenizer JSON path as its argument, reads one JSON string per input line, and writes one JSON array of token IDs per output line.

```sh
SEM_TOKEN_ORACLE=/absolute/path/to/go-tokenizer-oracle \
  cargo test --locked --lib generated_go_ids -- --ignored
```
