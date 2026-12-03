# Set up Semlar

You need Rust 1.99 or later, Cargo, a C/C++ toolchain, Python 3, and curl. Repo search also requires PostgreSQL with pgvector.

## Build the CLI and prepare the model

Build from the Semlar checkout. The setup script prepares the default embedding model.

```sh
cargo build --release --locked --bin semlar --bin semlar-review
export PATH="$PWD/target/release:$PATH"
./scripts/setup-model
```

The script verifies the downloaded files against pinned checksums. To use files you already have, pass `--source /path/to/assets`.

For local embeddings, you can now [start the server and embed a batch](../README.md#get-embeddings-for-your-app).

## Use the retrieval model for app embeddings

To match English queries to documents, install the retrieval-tuned model. On a server that also serves indexed search, keep the base or code model as the server default and send `"model":"potion-retrieval-32M"` on embedding requests. For an embedding-only server, you can make retrieval the default.

```sh
./scripts/setup-model --model potion-retrieval-32M
SEMLAR_MODEL=potion-retrieval-32M SERVER_HOST=127.0.0.1 SERVER_PORT=8787 semlar
```

`GET /health` identifies the selected model. `POST /api/embed` returns 512-dimensional vectors as JSON or packed float32. Embed documents and queries with the same model. If you switch from the base model, regenerate stored vectors even though their dimensions match. Repo indexing and search use the base or code model. [Compare latency and retrieval quality](../BENCHMARK.md#fast-embeddings-for-local-apps)

## Create the database

These commands assume a local PostgreSQL server that uses your login name.

```sh
createdb semlar
export DATABASE_URL="postgresql://localhost/semlar"
semlar migrate --force
```

For another server, set the host and role in `DATABASE_URL`. The role needs permission to create tables. If it cannot enable pgvector, ask the database owner to run `CREATE EXTENSION vector;` in the Semlar database before migration. Keep the same `DATABASE_URL` when you open a new shell.

Your first search starts with the repository you want to index. [Try the README example](../README.md#run-your-first-search)

## Upgrade a running search service

For a 0.3.0 index, back up the database and run the 0.4.0 CLI against the existing `DATABASE_URL` with `semlar migrate --force`. This preserves the indexed passages. Start the updated service with the same database URL and indexed model. On macOS, launchd reads the job’s environment from its plist. Reload the job after changing it.

Refresh each existing root under its indexed model to populate the generation, source digests and byte offsets. Note collections now respect ignore rules on their next refresh. To retain intentionally ignored records in an existing collection, use `semlar index --include-ignored /path/to/records` for that refresh. For new note collections use `semlar index --notes-only /path/to/records`. Readers continue to see the previous committed generation until the refresh succeeds.

Check the running service with `GET /health` and `POST /api/status` for a known root. Confirm its generation and counts against `semlar status --root /path/to/records --json`, then query that same root. For clients using multiple encoders, check the model and identity returned by each embedding request. [HTTP examples](http.md)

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
