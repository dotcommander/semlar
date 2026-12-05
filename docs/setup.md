# Set up Semlar

## Install a release archive

On Linux x86_64 or arm64, or for a manual Apple Silicon install, run this block. It selects the archive for your machine and verifies its entry in the release's shared checksum file. The Linux build baseline is Debian 12 (glibc 2.36).

```sh
(
  set -eu
  case "$(uname -s)-$(uname -m)" in
    Darwin-arm64)  target=macos-aarch64 ;;
    Linux-x86_64)  target=linux-x86_64 ;;
    Linux-aarch64) target=linux-aarch64 ;;
    *) echo "Unsupported platform" >&2; exit 1 ;;
  esac
  stage=$(mktemp -d)
  trap 'rm -rf "$stage"' EXIT
  repo=https://github.com/dotcommander/semlar
  latest=$(curl -fsSL -o /dev/null -w '%{url_effective}' "$repo/releases/latest")
  tag=${latest#"$repo/releases/tag/"}
  if ! printf '%s\n' "$tag" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$'; then
    echo "Could not resolve the latest Semlar release tag" >&2
    exit 1
  fi
  release=$repo/releases/download/$tag
  name=semlar-${tag#v}-$target
  cd "$stage"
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

## Build from source

From the Semlar checkout, build with Rust 1.99 or later, Cargo, and a C/C++ toolchain.

```sh
cargo install --locked --path . --bin semlar
export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
```

The optional standalone review helper has a separate source install.

```sh
cargo install --locked --path . --bin semlar-review
```

With the release archive, use the built-in `semlar review-context` and `semlar get --patch` commands. [Review commands](commands.md)

## Build release archives

Run packaging from the checkout you intend to distribute. Check that `git rev-parse HEAD` matches the intended release commit and that `git status --porcelain` is empty. The packager builds the files in the working tree.

On a supported macOS or Linux platform, `scripts/package-release` builds the native archive. To build both Linux targets on Debian 12, use Docker with a running daemon and Buildx. The host also needs Python 3.11 or later and Cargo. If the target architecture differs from the builder's host, the builder needs emulation for that platform. Docker Desktop provides it. On other builders, configure QEMU with binfmt support or use a native builder for each architecture.

```sh
scripts/package-release --docker --target linux-x86_64
scripts/package-release --docker --target linux-aarch64
```

Both modes write to `target/packages/` by default, under Cargo's target directory. Pass `--output-dir /path/to/packages` to choose another directory. Existing archives are protected. Use a different output directory for repeat builds on the same builder to reuse its per-architecture caches.

## Prepare the model

[Install the CLI](../README.md#install-semlar). Run the native model installer from any directory. It downloads and verifies the pinned assets.

```sh
semlar model install
```

The installer verifies the files against pinned checksums and prints the installed directory. To use files you already have, pass `--source /path/to/assets`. From the checkout, `./scripts/setup-model` runs the same installer.

For a custom installation location, pass a dedicated model directory with `--directory`. Repairs replace the complete directory atomically. If an existing directory contains unrelated files, the installer asks you to choose a dedicated destination.

## Start the embedding server

Direct `semlar serve` defaults to `127.0.0.1:8000`. Run the following in your first terminal. To change the defaults, set `server_host` or `server_port` with `semlar config set`. Use `--host` and `--port` for a single invocation. The server also reads `SEMLAR_SERVER_HOST` and `SEMLAR_SERVER_PORT`, followed by the legacy `SERVER_HOST` and `SERVER_PORT` variables.

```sh
semlar serve --preload
```

In a second terminal, check that the server answers on the same port.

```sh
curl -fsS http://127.0.0.1:8000/ready
```

`GET /health` checks liveness and reports the default encoder load state. `GET /ready` loads the default model and returns 503 if its assets need repair. `--preload` loads before accepting traffic and exits nonzero if loading fails.

Send embedding requests to `http://127.0.0.1:8000/api/embed`. [Example request body](http.md#use-embeddings-in-an-app)

## Use the retrieval model for app embeddings

To match English queries to documents, install the retrieval-tuned model. On a server that also serves indexed search, keep the base or code model as the server default and send `"model":"potion-retrieval-32M"` on embedding requests. For an embedding-only server, you can make retrieval the default.

```sh
semlar model install --model potion-retrieval-32M
SEMLAR_MODEL=potion-retrieval-32M semlar serve
```

`GET /health` identifies the selected model. `POST /api/embed` returns 512-dimensional vectors as JSON or packed float32. Embed documents and queries with the same model. If you switch from the base model, regenerate stored vectors even though their dimensions match. Repo indexing and search use the base or code model. [Compare latency and retrieval quality](../BENCHMARK.md#fast-embeddings-for-local-apps)

## Register local Model2Vec assets

```sh
semlar model register local-model --source /path/to/model \
  --query-prefix 'query: ' --document-prefix 'passage: '
```

Registration validates the assets and records their dimensions, token limit and identity. Use the registered ID in embedding and chunk requests, or set `SEMLAR_MODEL` for an embedding-only server. Built-in model IDs and the OpenAI alias are reserved. Native embedding requests choose query or document role. OpenAI embeddings use the document role. [API details and truncation reporting](http.md)

## Run as a service

The launchd, systemd, and Docker templates configure port `8787`. Follow the service instructions for startup, readiness, persistent model storage, logs, and shutdown. [Managed services](services.md)

## Create the database

These commands assume a local PostgreSQL server that uses your login name.

```sh
createdb semlar
semlar config set database_url "postgresql://localhost/semlar"
semlar migrate --force
```

For another server, set the host and role in the configured `database_url`. The role needs permission to create tables. If it cannot enable pgvector, ask the database owner to run `CREATE EXTENSION vector;` in the Semlar database before migration. The configured URL persists when you open a new shell.

## Search a whole project

After you create the database, run these commands from the project you want to search.

```sh
semlar model install
semlar index .
```

From anywhere inside the indexed checkout, run `semlar search 'How are failed jobs retried?'`. The command printed by `index` includes an explicit root and also works from other directories. The result includes a source passage, its path and line numbers, and a citation beginning with `sem1-`. Copy the full citation from your result and use it in place of `HANDLE` to reopen that passage.

```sh
semlar get HANDLE
```

## Use Docker for the index

With Docker running, create a PostgreSQL server with pgvector. The named volume stores the index and the port binds to loopback.

```sh
docker run -d --name semlar-postgres \
  -p 127.0.0.1:55432:5432 -v semlar-pgdata:/var/lib/postgresql/data \
  -e POSTGRES_USER=semlar -e POSTGRES_PASSWORD=semlar -e POSTGRES_DB=semlar \
  pgvector/pgvector:0.8.7-pg17
```

Wait until `docker exec semlar-postgres pg_isready -h 127.0.0.1 -U semlar -d semlar` succeeds, then run these commands from your checkout.

```sh
semlar config set database_url postgresql://semlar:semlar@127.0.0.1:55432/semlar
semlar config set model potion-base-32M
semlar model install
semlar migrate --force
semlar index .
semlar ask 'When do retries stop?'
```

The user configuration persists across shells. Semlar ignores checkout-local `.env` files. Exported Semlar variables take precedence over legacy variables such as `DATABASE_URL`. Both override the user configuration. In a fresh shell, return to the checkout and run `semlar ask` again. Restart the container with `docker start semlar-postgres`.

## Upgrade a running search service

For a 0.3.0 index, back up the database and run the 0.4.0 CLI against the existing `DATABASE_URL` with `semlar migrate --force`. This preserves the indexed passages. Start the updated service with the same database URL and indexed model. On macOS, launchd reads the job’s environment from its plist. Reload the job after changing it.

Refresh each existing root under its indexed model to populate the generation, source digests and byte offsets. Note collections now respect ignore rules on their next refresh. To retain intentionally ignored records in an existing collection, use `semlar index --include-ignored /path/to/records` for that refresh. For new note collections use `semlar index --notes-only /path/to/records`. Readers continue to see the previous committed generation until the refresh succeeds.

Check the running service with `GET /health` and `POST /api/status` for a known root. Confirm its generation and counts against `semlar status --root /path/to/records --json`, then query that same root. For clients using multiple encoders, check the model and identity returned by each embedding request. [HTTP examples](http.md)

## Use the code model

Start with the default model for a general collection. Try the code model when most questions concern implementation and you have a few representative queries to compare. Index the same checkout with both models and see which brings the passages you need closer to the top. The default model, `potion-base-32M`, returns 512-dimensional vectors. To try the 256-dimensional code model, prepare it and index the same roots under its name.

```sh
semlar model install --model potion-code-16M-v2
export SEMLAR_MODEL=potion-code-16M-v2
semlar index "$PWD"
```

Keep that model selected when searching or opening its citations. Each model has a separate index in the same database. Assets live under `${XDG_DATA_HOME:-$HOME/.local/share}/sem-rs/models/<model>`. Use `SEMLAR_MODEL_DIR` to point at a prepared model elsewhere.

## Rebuild an index from 0.1

Keep your 0.1 binary and SQLite database to resolve old citations. Follow the setup above to create a fresh PostgreSQL database, then index the same source roots once for each model you use. Use the new handles for subsequent queries. The 0.2 executable is `semlar`.

For an existing 0.2 PostgreSQL database, run `semlar migrate --force` between refreshes. The migrations preserve handles and reuse existing embeddings. Allow disk space for the term indexes and rewritten rows. PostgreSQL locks the passage tables during the upgrade.

## Persistent configuration and agent shells

Settings live in `${XDG_CONFIG_HOME:-$HOME/.config}/semlar/config.toml`. Set `SEMLAR_CONFIG` to use another file. The file is written atomically with user-only permissions. Inspect effective values and their sources with `semlar config show --json`. Database credentials are masked.

```sh
semlar config set database_url postgresql://localhost/semlar
semlar config set default_scope nearest
semlar config show --json
semlar config unset model_dir
```

Supported keys are `database_url`, `model`, `model_dir`, `server_host`, `server_port`, and `default_scope`. Explicit command flags take precedence, followed by exported `SEMLAR_*` variables, exported legacy `DATABASE_URL`, `SERVER_HOST`, and `SERVER_PORT`, user configuration, and defaults. Semlar ignores `.env` files in the current checkout. Move any Semlar settings previously stored there into the user configuration using `semlar config set`.

For agent sandboxes that restrict TCP loopback, configure PostgreSQL's Unix-domain socket directory.

```sh
semlar config set database_url 'postgresql:///semlar?host=/tmp/pgsock'
```

`find` searches local files offline, without PostgreSQL or model assets. `review` reads a patch locally and preserves patch output when optional database enrichment fails. Omit `--refresh` for that workflow.

```sh
semlar find ordered_batch --json --limit 3 --dir src --explain
git diff | semlar review --json
```

Search, context, refs, and trace infer the nearest registered checkout in interactive and batch use. Scripts that need the complete corpus can pass `--all-roots`, export `SEMLAR_SCOPE=all`, or persist `semlar config set default_scope all`.
