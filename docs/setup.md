# Set up Semlar

<p>
  <a href="../README.md">Home</a> ·
  <strong>Setup</strong> ·
  <a href="commands.md">Commands</a> ·
  <a href="http.md">HTTP API</a> ·
  <a href="services.md">Services</a> ·
  <a href="../BENCHMARK.md">Benchmarks</a>
</p>

## Pick your setup tier

| Tier | What you get | Time | Steps needed |
| :--- | :--- | :---: | :--- |
| **1. CLI only** | Offline `semlar ask`, `semlar find`, and patch citations (`semlar review`) | 10 sec | [Install](#install-with-homebrew) |
| **2. Local embedding server** | `/api/embed`, `/v1/embeddings`, `/api/rank`, `/api/chunk` on port `8787` | 1 min | Install + [Model](#prepare-the-model) + [Serve](#start-the-embedding-server) |
| **3. Full index & citations** | Hybrid search, `sem1-` handles, `impact`, `outline`, `trace --call`, `watch` | 2 min | Tier 2 + [PostgreSQL](#create-the-database) |

---

## Install with Homebrew

On Apple Silicon macOS:

```sh
brew install dotcommander/tap/semlar
semlar --version
```

<a id="build-from-source"></a>

## Build from source

Requires Rust 1.99+, Cargo, and a C/C++ toolchain on Apple Silicon macOS:

```sh
cargo install --locked --path . --bin semlar
export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
```

One binary—`semlar`—includes everything: offline search, embedding server, indexing, citations, and patch review (`semlar review` + `semlar get --patch`).

---

## Prepare the model

Download and SHA-256-verify the default CPU embedding model (`potion-base-32M`):

```sh
semlar model install
```

Already have the asset files locally? Pass `--source /path/to/assets`. Want them stored somewhere specific? Pass `--directory /path/to/dir`. From a Semlar checkout, `./scripts/setup-model` runs the same installer.

---

## Start the embedding server

Semlar serves on **`127.0.0.1:8787`** by default:

```sh
semlar serve --preload
```

In a second terminal, confirm it is ready:

```sh
curl -fsS http://127.0.0.1:8787/ready
```

- `GET /health` checks process liveness without loading weights.
- `GET /ready` loads the default model and returns `200` (or `503` if assets need repair).
- `--preload` loads weights *before* opening port `8787` and exits non-zero if loading fails.
- Override host/port once with `--host`/`--port`, or persistently with `semlar config set server_port PORT`.

For `launchd`, `systemd`, or Docker Compose templates, see [Services](services.md).

---

<a id="choose-an-indexed-model"></a>

## Choose a model

Every Semlar model is 100% self-contained on CPU via static Model2Vec embeddings—no external inference daemon required.

| Model ID | Width | Indexed search? | Best for |
| :--- | ---: | :---: | :--- |
| `potion-base-32M` | 512 | Yes | **Default.** Fast mixed code + docs search and app embeddings |
| `potion-code-16M-v2` | 256 | Yes | Lightweight code-focused search index |
| `potion-retrieval-32M` | 512 | No (API only) | App retrieval via `/api/embed`, `/v1/embeddings`, `/api/rank`, `/api/chunk` |
| Custom (`model register`) | Varies | No (API only) | Any local Model2Vec assets with optional `--query-prefix` / `--document-prefix` |

> [!TIP]
> Each indexed model owns its own tables in PostgreSQL (`base_passages` and `code_passages`). You can index the same repo under both `potion-base-32M` and `potion-code-16M-v2` and compare their results side by side.

**Install and use the code model:**

```sh
semlar model install --model potion-code-16M-v2
export SEMLAR_MODEL=potion-code-16M-v2
semlar index "$PWD"
```

**Install the retrieval model for app embeddings:**

```sh
semlar model install --model potion-retrieval-32M
SEMLAR_MODEL=potion-retrieval-32M semlar serve --preload
```

**Register your own local Model2Vec assets:**

```sh
semlar model register local-model --source /path/to/model \
  --query-prefix 'query: ' --document-prefix 'passage: '
```

---

<a id="create-the-database"></a>

## Create the database (PostgreSQL + `pgvector`)

### Option A — Local PostgreSQL

```sh
createdb semlar
semlar config set database_url "postgresql://localhost/semlar"
semlar migrate --force
```

If your role cannot enable `pgvector`, ask a database owner to run `CREATE EXTENSION vector;` in `semlar` first.

### Option B — Quick container (PostgreSQL 17 + `pgvector`)

```sh
docker run -d --name semlar-postgres \
  -p 127.0.0.1:55432:5432 -v semlar-pgdata:/var/lib/postgresql/data \
  -e POSTGRES_USER=semlar -e POSTGRES_PASSWORD=semlar -e POSTGRES_DB=semlar \
  pgvector/pgvector:0.8.7-pg17
```

Wait until `docker exec semlar-postgres pg_isready -h 127.0.0.1 -U semlar -d semlar` passes, then:

```sh
semlar config set database_url postgresql://semlar:semlar@127.0.0.1:55432/semlar
semlar config set model potion-base-32M
semlar model install
semlar migrate --force
semlar index .
semlar ask 'When do retries stop?'
```

### Option C — Unix socket (for sandboxed agents)

If an agent sandbox blocks TCP loopback, point at PostgreSQL's socket directory:

```sh
semlar config set database_url 'postgresql:///semlar?host=/tmp/pgsock'
```

---

## Persistent configuration

Settings live in `${XDG_CONFIG_HOME:-$HOME/.config}/semlar/config.toml` (written atomically with user-only permissions). Override the file location with `SEMLAR_CONFIG`.

```sh
semlar config set database_url postgresql://localhost/semlar
semlar config set server_port 8787
semlar config set default_scope nearest
semlar config show          # credentials are masked
semlar config unset model_dir
```

**Precedence (highest wins):**

1. Explicit CLI flags (`--port`, `--root`, `--all-roots`)
2. Exported `SEMLAR_*` environment variables
3. Exported legacy variables (`DATABASE_URL`, `SERVER_HOST`, `SERVER_PORT`)
4. User config file (`config.toml`)
5. Built-in defaults (`server_host = 127.0.0.1`, `server_port = 8787`, `model = potion-base-32M`, `default_scope = nearest`)

> [!NOTE]
> Semlar intentionally **ignores** checkout-local `.env` files so jumping between repos never silently switches your database or model.

---

<details>
<summary>Upgrading an existing index</summary>

Back up your database, then run:

```sh
semlar migrate --force
semlar index
```

Recent migrations retired the legacy `passage_calls` and `gemma_passages` tables safely with `IF EXISTS`. Running `semlar index` with no arguments refreshes every registered root to the current chunker version (`passages-v6`) so exact lookups (`trace --call`, `impact`, `outline`, `review`) use `call_occurrences`.

Check health with:

```sh
semlar status --root /path/to/repo --json
```

</details>
