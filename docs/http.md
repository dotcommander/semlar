# HTTP API

<p>
  <a href="../README.md">Home</a> ·
  <a href="setup.md">Setup</a> ·
  <a href="commands.md">Commands</a> ·
  <strong>HTTP API</strong> ·
  <a href="services.md">Services</a> ·
  <a href="../BENCHMARK.md">Benchmarks</a>
</p>

Default listen address: **`http://127.0.0.1:8787`**. All embedding, ranking, and chunking routes work with **zero database**—only `/api/search`, `/api/context`, and `/api/status` need PostgreSQL.

## Endpoint map at a glance

| Method & path | Purpose | Needs Postgres? |
| :--- | :--- | :---: |
| `GET /health` | Process liveness and default model `load_state` | No |
| `GET /ready` | Ensures default model is loaded (`200` or `503`) | No |
| `POST /api/embed` | Embed 1–256 texts as JSON floats or packed `f32le` | No |
| `POST /api/rank` | Score 1–256 passages against a query (dot product) | No |
| `POST /api/chunk` | Split text into token-bounded chunks with byte offsets | No |
| `GET /v1/models` | OpenAI-compatible list of installed models | No |
| `POST /v1/embeddings` | OpenAI-compatible embeddings (supports `input_type`) | No |
| `POST /api/status` | Snapshot metadata for a registered root | Yes |
| `POST /api/search` | Ranked cited passages (`lexical`, `semantic`, `hybrid`) | Yes |
| `POST /api/context` | Token- or byte-budgeted cited context block | Yes |

---

<a id="embed-a-batch-of-text"></a>
<a id="use-embeddings-in-an-app"></a>

## Embed a batch of text (`POST /api/embed`)

Start the server once (use `--preload` in services so startup fails fast if assets are missing):

```sh
semlar model install
semlar serve --preload
```

Send 1–256 non-empty strings. Vectors come back in the exact same order:

```sh
curl -fsS http://127.0.0.1:8787/api/embed \
  -H 'Content-Type: application/json' \
  -d '{"texts":["retry a failed job","resume an interrupted task"]}'
```

**Verify shape and finiteness quickly:**

```sh
curl -fsS http://127.0.0.1:8787/api/embed \
  -H 'Content-Type: application/json' \
  -d '{"texts":["retry a failed job","resume an interrupted task"]}' |
  python3 -c '
import json, math, sys
vectors = json.load(sys.stdin)["embeddings"]
assert len(vectors) == 2 and all(len(v) == 512 and all(math.isfinite(x) for x in v) for v in vectors)
print(f"{len(vectors)} vectors × {len(vectors[0])} dimensions")
'
```

- Default `kind` is `"document"`; pass `"kind":"query"` for search queries.
- Default `format` is `"json"`; pass `"format":"f32le"` for raw little-endian float32 bytes.
- Omit `model` to use the server default, or pass any installed built-in or registered model ID.

### Fast binary output (`f32le`)

Parsing thousands of JSON numbers is slow. For NumPy, Rust, or vector stores, ask for raw float32 bytes instead:

```sh
curl --fail-with-body -sS http://127.0.0.1:8787/api/embed \
  -H 'Content-Type: application/json' \
  -d '{"texts":["first passage","second passage"],"format":"f32le"}' \
  -D headers.txt -o embeddings.f32
```

Read `X-Semlar-Count` and `X-Semlar-Dim` from the headers, then load directly:

```python
import numpy as np
vectors = np.fromfile("embeddings.f32", dtype="<f4").reshape(count, dim)
```

---

## Use the OpenAI Python SDK (`/v1/models`, `/v1/embeddings`)

Point the standard OpenAI SDK at `http://127.0.0.1:8787/v1` with any placeholder API key:

```python
from openai import OpenAI

client = OpenAI(base_url="http://127.0.0.1:8787/v1", api_key="local")
result = client.embeddings.create(
    model="text-embedding-3-small",  # alias for the server default
    input=["retry a failed job", "resume a queued task"],
    extra_body={"input_type": "query"},  # "document" (default) or "query"
)
print(result.model, result.usage.prompt_tokens, len(result.data[0].embedding))
```

Direct `curl` works too:

```sh
curl -fsS http://127.0.0.1:8787/v1/embeddings \
  -H 'Content-Type: application/json' \
  -d '{"input":"retry a failed job","input_type":"query"}'
```

| Field | Behavior |
| :--- | :--- |
| `input` | Single string or array of 1–256 non-empty, printable strings |
| `model` | Exact Semlar model ID, or `text-embedding-3-small` (alias for server default) |
| `input_type` | `"document"` (default) or `"query"`. Any other value returns HTTP `400` (`param: "input_type"`) |
| `dimensions` | Optional; must match the chosen model's exact width (`512` base/retrieval, `256` code) |
| `encoding_format` | `"float"` (default) or `"base64"` (little-endian float32, used by the OpenAI SDK) |

`GET /v1/models` (`client.models.list()`) inspects installed model directories without loading weights into RAM.

---

## Models, roles & `X-Semlar-Model-Identity`

> [!IMPORTANT]
> **Never mix vectors from different models.**
> `potion-base-32M` and `potion-retrieval-32M` both return **512 numbers**, just like latitude/longitude in two rotated coordinate systems. Comparing a dot product across them produces nonsense.

Every successful embedding, rank, and chunk response returns **`X-Semlar-Model-Identity`**—a fingerprint covering the model name, encoding version, role prefixes, and asset digest. Store it next to your vectors and refuse to compare mismatched identities.

### Per-request model selection

One running server can serve all installed built-in and registered models lazily on first request:

```sh
curl --fail-with-body -sS http://127.0.0.1:8787/api/embed \
  -H 'Content-Type: application/json' \
  -d '{"model":"potion-retrieval-32M","texts":["how to resume an interrupted job"]}'
```

### Register a custom Model2Vec model with role prefixes

```sh
semlar model register my-retriever --source ./model2vec-assets \
  --query-prefix 'query: ' --document-prefix 'passage: '
```

Prefixes apply literally (including trailing spaces) when `kind`/`input_type` is `"query"` or `"document"`. The three built-in Potion models use empty prefixes for both roles.

### Token limits & truncation

| Model | Width | Encoding limit |
| :--- | ---: | :--- |
| `potion-base-32M` | 512 | First 256 IDs after start/end framing (up to 254 content tokens) |
| `potion-code-16M-v2` | 256 | First 256 unframed WordPiece IDs |
| `potion-retrieval-32M` | 512 | 512 IDs (with character cutoff applied first per Model2Vec config) |
| Registered model | Varies | Model's configured `max_length`, including any role prefix |

JSON responses include `truncated_indices` (zero-based). Packed `f32le` and `/v1/embeddings` responses report the same array in the `X-Semlar-Truncated-Indices` header. OpenAI `usage.prompt_tokens` counts full content tokens before clipping.

---

## Rank your own passages (`POST /api/rank`)

Give Semlar a query and 1–256 candidate strings; it embeds both and returns them sorted by descending dot product.

```sh
curl -sS http://127.0.0.1:8787/api/rank \
  -H 'Content-Type: application/json' \
  -d '{"model":"potion-base-32M","query":"resume a queued task","texts":["bake a loaf of bread","resume a queued task"]}'
```

Response:

```json
{
  "model": "potion-base-32M",
  "results": [
    { "index": 1, "score": 0.9999999381297926 },
    { "index": 0, "score": 0.059807059335507215 }
  ]
}
```

Use each zero-based `index` to look up your original item. If the query or any passage exceeded the token limit, the response adds `query_truncated: true` or `truncated_indices`.

---

## Chunk a document (`POST /api/chunk`)

Split a long Markdown file, source file, or plain note into token-bounded chunks with exact UTF-8 byte offsets so search hits point back to the right paragraph.

```sh
python3 -c 'import json, sys; print(json.dumps({"text": sys.stdin.buffer.read().decode("utf-8"), "path": "README.md", "max_tokens": 250}))' < README.md |
  curl -fsS http://127.0.0.1:8787/api/chunk -H 'Content-Type: application/json' --data-binary @-
```

Each entry in `chunks` includes:

- **`text`** and **`tokens`** (measured before framing/truncation; `max_tokens` defaults to `250`).
- **`start_byte`** (inclusive) and **`end_byte`** (exclusive) in UTF-8: `source.encode("utf-8")[start_byte:end_byte].decode("utf-8")` reproduces the excerpt byte-for-byte.
- **`start_line`** and **`end_line`** (1-based, inclusive).
- **`symbol`**: Markdown heading or recognized code declaration (Rust, Go, TypeScript/TSX, JavaScript/JSX, PHP, Python), else `""`.

Serialized responses are capped at **8 MiB** (HTTP `413` if exceeded).

---

<a id="search-indexed-code"></a>

## Search indexed code & notes (`POST /api/search`, `/api/context`, `/api/status`)

These three endpoints query the server's configured `SEMLAR_MODEL` index in PostgreSQL (default: `potion-base-32M`, or `potion-code-16M-v2` for a code index server).

```sh
# 1. Check whether a root is registered and see its committed generation
curl -fsS http://127.0.0.1:8787/api/status \
  -H 'Content-Type: application/json' \
  -d '{"root":"/absolute/checkout"}'

# 2. Search indexed passages
curl -fsS http://127.0.0.1:8787/api/search \
  -H 'Content-Type: application/json' \
  -d '{"root":"/absolute/checkout","query":"what happens when indexing fails?","kinds":["test"],"limit":3}'

# 3. Pack cited excerpts for an LLM prompt
curl -fsS http://127.0.0.1:8787/api/context \
  -H 'Content-Type: application/json' \
  -d '{"root":"/absolute/checkout","query":"retry failed jobs","budget":600}'
```

**Supported fields on `/api/search` and `/api/context`:**

- `query`, `mode` (`"hybrid"` default, `"lexical"`, `"semantic"`), `root`, `dir`, `kinds` (`["code"|"test"|"note"]`), `limit` (default `10`, range `1–1000`), `rerank`.
- `/api/search` also accepts `explain: true`.
- `/api/context` accepts either `budget` (tokens, default `2000`) **or** `budget_bytes` (UTF-8 bytes)—sending both returns `422`. Lexical byte mode needs no model assets.

> [!NOTE]
> When `root` is supplied, the response wraps hits alongside a `snapshot` read from the **same repeatable-read PostgreSQL transaction**. Always trust that `snapshot` over a separate `/api/status` call when displaying citations.

---

## Health, readiness & error codes

- **`GET /health`** returns `status`, `model`, `dim`, and `load_state` (`unloaded`, `loading`, `ready`, or `failed`) without loading weights.
- **`GET /ready`** loads (or reuses) the default encoder. Returns `200` with `X-Semlar-Model-Identity`, or `503` with repair instructions.
- If binding to a non-loopback host, set `APP_URL` to your public origin; browser reads are same-origin by default.

| Status | Meaning |
| :---: | :--- |
| `400` | Malformed JSON or invalid OpenAI `/v1/embeddings` parameter (e.g. bad `input_type`, `encoding_format`, or `dimensions`) |
| `413` | `/api/chunk` serialized JSON response exceeded 8 MiB |
| `422` | Invalid `/api/*` input (empty/binary text, >256 items, bad `dir`, unregistered `root`, or both `budget` and `budget_bytes`) |
| `503` | Requested model assets are missing or failed to load (run `semlar model install --model NAME` or re-register) |
