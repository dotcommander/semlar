# Set up Semlar

You need Rust 1.99 or later, Cargo, a C/C++ toolchain, Python 3, curl, and a running PostgreSQL server with pgvector installed.

## Build the CLI and prepare the model

Build from the Semlar checkout. The setup script prepares the default embedding model.

```sh
cargo build --release --locked --bin semlar
export PATH="$PWD/target/release:$PATH"
./scripts/setup-model
```

The script verifies the downloaded files against pinned checksums. To use files you already have, pass `--source /path/to/assets`.

## Create the database

These commands assume a local PostgreSQL server that uses your login name.

```sh
createdb semlar
export DATABASE_URL="postgresql://localhost/semlar"
semlar migrate --force
```

For another server, set the host and role in `DATABASE_URL`. The role needs permission to create tables. If it cannot enable pgvector, ask the database owner to run `CREATE EXTENSION vector;` in the Semlar database before migration. Keep the same `DATABASE_URL` when you open a new shell.

Your first search starts with the repository you want to index. [Try the README example](../README.md#run-your-first-search)

## Use the code model

The default model, `potion-base-32M`, returns 512-dimensional vectors. To try the 256-dimensional code model, prepare it and index the same roots under its name.

```sh
./scripts/setup-model --model potion-code-16M-v2
export SEMLAR_MODEL=potion-code-16M-v2
semlar index "$PWD"
```

Keep that model selected when searching or opening its citations. Each model has a separate index in the same database. Assets live under `${XDG_DATA_HOME:-$HOME/.local/share}/sem-rs/models/<model>`. Use `SEMLAR_MODEL_DIR` to point at a prepared model elsewhere.

## Rebuild an index from 0.1

Keep your 0.1 binary and SQLite database to resolve old citations. Follow the setup above to create a fresh PostgreSQL database, then index the same source roots once for each model you use. Use the new handles for subsequent queries. The 0.2 executable is `semlar`.

For an existing 0.2 PostgreSQL database, run `semlar migrate --force` between refreshes. The migrations preserve handles and reuse existing embeddings. Allow disk space for the term indexes and rewritten rows. PostgreSQL locks the passage tables during the upgrade.
