<h1 align="center"><img src="docs/assets/semlar-logo.png" width="520" alt="Semlar"></h1>

<p align="center">
  <strong>Ask your code a plain-English question. Follow exact citations. Serve local CPU embeddings in under a millisecond.</strong>
</p>

<p align="center">
  <a href="docs/setup.md"><strong>Setup</strong></a> ·
  <a href="docs/commands.md"><strong>Commands</strong></a> ·
  <a href="docs/http.md"><strong>HTTP API</strong></a> ·
  <a href="docs/services.md"><strong>Services</strong></a> ·
  <a href="BENCHMARK.md"><strong>Benchmarks</strong></a>
</p>

---

**No cloud keys. No Python runtime. No external `rg` binary. No GPU server.**
One self-contained Rust binary searches your worktree offline, serves fast local embeddings on `127.0.0.1:8787`, and—when you add PostgreSQL with `pgvector`—remembers exact, tamper-evident citations across your projects.

## Pick your 30-second path

| What you want right now | Needs Postgres? | Needs model? | Jump to |
| :--- | :---: | :---: | :--- |
| Ask questions or regex-search a checkout offline | No | No | [Path 1: Ask your code](#install-and-ask-your-first-question) |
| Serve fast local embeddings (`/api/embed`, `/v1/embeddings`) | No | Yes | [Path 2: Local embedding API](#get-embeddings-for-an-app) |
| Index projects, follow `sem1-` citations, trace calls, review diffs | Yes | Yes | [Path 3: Full index & citations](#search-a-whole-project) |

<a id="install-semlar"></a>
<a id="install-and-ask-your-first-question"></a>

## Path 1 — Ask your code (zero setup)

Install Semlar on Apple Silicon macOS:

```sh
brew install dotcommander/tap/semlar
```

Need a source build instead? [Build from source](docs/setup.md#build-from-source)

Now walk into any repository and ask a question or run a regex:

```sh
semlar ask 'When do retries stop?'
semlar find 'retry|backoff' --root .
```

You get the file path, line numbers, and the enclosing function—straight from your live files:

```text
src/worker.rs:18-29
fn deliver(job: &Job) {
    for attempt in 0..MAX_RETRIES {
        if try_send(job).is_ok() { return; }
        backoff(attempt);
    }
}
```

> [!TIP]
> **Why this works without `ripgrep` or a database:** `semlar find` and `semlar ask` run in-process using `ignore` + `regex::bytes`, honor your `.gitignore`, and automatically expand matches in Rust, Go, TypeScript/TSX, JavaScript/JSX, PHP, and Python to their enclosing function.

<a id="get-embeddings-for-an-app"></a>

## Path 2 — Get embeddings for an app (no Postgres)

Think of an embedding as a **GPS coordinate for meaning**. Two sentences that ask the same thing land close together in space, even when they share zero words.

Download the pinned CPU model once and start the local server on port `8787`:

```sh
semlar model install
semlar serve --preload
```

Send two texts from another terminal:

```sh
curl -fsS http://127.0.0.1:8787/api/embed \
  -H 'Content-Type: application/json' \
  -d '{"texts":["Forgot my password","Recover my account"]}'
```

Already using the OpenAI Python SDK? Point it at Semlar and keep your code:

```python
from openai import OpenAI

client = OpenAI(base_url="http://127.0.0.1:8787/v1", api_key="local")
result = client.embeddings.create(
    model="text-embedding-3-small",
    input=["Forgot my password", "Recover my account"],
    extra_body={"input_type": "query"},  # "document" (default) or "query"
)
print(result.model, len(result.data[0].embedding))  # potion-base-32M 512
```

> [!NOTE]
> `semlar serve` runs completely self-contained on CPU via static Model2Vec embeddings. No GPU, no sidecar daemon, no surprise billing. [Full HTTP API](docs/http.md) · [Run as a service](docs/services.md)

<a id="search-a-whole-project"></a>

## Path 3 — Index projects, follow citations, review diffs

Line numbers drift the moment someone inserts a blank line. **Semlar citations don't lie:** every indexed passage gets a `sem1-` handle fingerprinted with the file path, line range, and exact bytes. Every diff hunk gets a `patch1-` handle bound to the exact diff.

```mermaid
flowchart LR
  Q["Question / Diff"] --> S["semlar search / review"]
  S --> H["Citation handle (sem1- / patch1-)"]
  H --> G["get / outline / impact / relocate"]
```

Once PostgreSQL with `pgvector` is configured ([Setup guide](docs/setup.md#create-the-database)):

```sh
semlar index .
semlar search 'how do we roll back a failed refresh?' --limit 3
semlar get sem1-HANDLE --context-lines 3
semlar impact sem1-HANDLE
git diff | semlar review --require-index
```

The first time you run `semlar index .`, Semlar computes embeddings once and caches them by content hash. Every future refresh skips unchanged files and reuses unchanged vectors.

## Why Semlar?

| If you are using… | What Semlar adds |
| :--- | :--- |
| Plain grep / editor search | Ask in plain English, rank by meaning *and* keywords, get bounded function context offline |
| A hosted embedding API | **0.18 ms** warm median per short passage on an M2 Max, zero network latency, private data stays local |
| Copy-pasted snippets for an LLM | Token- or byte-budgeted `context` packs and verifiable `sem1-` / `patch1-` citation handles |
| Manual PR context gathering | `semlar review --require-index` verifies new-side diff hunks against the committed index |

On an M2 Max, Semlar's default `potion-base-32M` model found the right passage **first on 21 of 24** docs questions (BGE Small found it first on 23) at **0.18 ms** per short passage (warm median, packed `f32le` output). [Benchmark details](BENCHMARK.md#fast-embeddings-for-local-apps)

## Where to go next

- **[Setup](docs/setup.md)** — Homebrew, source build, models, PostgreSQL/Docker, and persistent config
- **[Commands](docs/commands.md)** — every CLI workflow with copy-paste examples and expected behavior
- **[HTTP API](docs/http.md)** — `/api/embed`, `/v1/embeddings`, `/api/rank`, `/api/chunk`, `/api/search`, `/api/context`, `/api/status`
- **[Services](docs/services.md)** — `launchd`, `systemd`, and Docker Compose templates on port `8787`
- **[Benchmarks](BENCHMARK.md)** — measured latency and retrieval quality

## Contribute

[Contributor test setup](CONTRIBUTING.md) · [Report a security vulnerability](SECURITY.md)
