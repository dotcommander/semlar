# HTTP API

<a id="embed-a-batch-of-text"></a>

## Use embeddings in an app

With the CLI installed, start the server in your first terminal. If the configured model is missing, an interactive startup offers to install it and then continues startup. The installer uses Python 3 and verifies the model, using curl if a download is needed. The embedding server runs without PostgreSQL.

```sh
semlar serve --port 9000
```

Accept `Install now? [y/N]` to install the model. For unattended startup, prepare it with `semlar model install` first. Declining the prompt, passing `--no-interaction`, or redirecting input preserves lazy loading and prints the install command. A custom `SEMLAR_MODEL_DIR` must contain `config.json`, `tokenizer.json`, and `model.safetensors`. After binding, the server prints an embedding request with its actual address and port.

In a second terminal, send two texts. This prints `2 vectors × 512 dimensions` after checking that each input received a vector of finite numbers.

```sh
response=$(curl -fsS http://127.0.0.1:9000/api/embed \
  -H 'Content-Type: application/json' \
  -d '{"texts":["retry a failed job","resume an interrupted task"]}') &&
  printf '%s\n' "$response" |
  python3 -c '
import json, math, sys
vectors = json.load(sys.stdin)["embeddings"]
if not (isinstance(vectors, list) and len(vectors) == 2 and all(
    isinstance(v, list) and len(v) == 512 and
    all(type(x) in (int, float) and math.isfinite(x) for x in v)
    for v in vectors
)):
    sys.exit("Expected two vectors of 512 numbers each")
print(f"{len(vectors)} vectors × {len(vectors[0])} dimensions")
'
```

To see the raw JSON for the same request, run this command.

```sh
curl -fsS http://127.0.0.1:9000/api/embed \
  -H 'Content-Type: application/json' \
  -d '{"texts":["retry a failed job","resume an interrupted task"]}'
```

Send 1–256 nonempty strings per request. Vectors follow the input order, so your app can store each one with its record ID. The default `kind` is `document`. Use `"kind":"query"` for search queries.

To check the active model and its dimensions, run `curl -fsS http://127.0.0.1:9000/health`. If you bind to a non-loopback hostname, configure the public origin with `APP_URL`. Browser reads are same-origin by default.

### Select the model per request

One server can embed documents with `potion-base-32M`, `potion-retrieval-32M`, or `potion-code-16M-v2`. Pass `model` to either embedding endpoint. For example, to embed a rewritten passage with the retrieval model:

```sh
curl --fail-with-body -sS http://127.0.0.1:9000/api/embed \
  -H 'Content-Type: application/json' \
  -d '{"model":"potion-retrieval-32M","texts":["how to resume an interrupted job"]}'
```

The server loads each model on first use. `SEMLAR_MODEL_DIR` overrides the directory for the configured default. Additional models use their standard installation directories. If a model cannot load, the request returns HTTP 503. Install or repair its assets with `semlar model install --model NAME` and retry the same request.

Omitting `model` selects the server default. Search and indexing also use that default. Successful embedding responses include `X-Semlar-Model-Identity`, which identifies the model, encoding version, and asset digest. Store it alongside reusable vectors and compare identities before combining vectors. Base and retrieval both produce 512 coordinates in different vector spaces.

### Read packed float32 vectors

JSON is convenient for inspecting one vector. When a numerical client will load a batch straight into an array, request `f32le` to skip parsing thousands of JSON numbers. The response contains consecutive rows of little-endian float32 values.

```sh
curl --fail-with-body -sS http://127.0.0.1:9000/api/embed \
  -H 'Content-Type: application/json' \
  -d '{"texts":["first passage","second passage"],"format":"f32le"}' \
  -D headers.txt -o embeddings.f32
```

Read the row count and dimensions from `X-Semlar-Count` and `X-Semlar-Dim`. With NumPy, use `numpy.fromfile("embeddings.f32", dtype="<f4").reshape(count, dim)`. The response also identifies the model and input kind in `X-Semlar-Model` and `X-Semlar-Kind`.

## Rank your own passages

Send a query and 1–256 passages to `POST /api/rank`. Semlar scores each passage against the query using the dot product of their embeddings. The endpoint works without PostgreSQL or an index. Omit `model` to use the server default, or select a model as you would for `/api/embed`. The same input and request-size limits apply.

```sh
curl -sS http://127.0.0.1:9000/api/rank \
  -H 'Content-Type: application/json' \
  -d '{"model":"potion-base-32M","query":"resume a queued task","texts":["bake a loaf of bread","resume a queued task"]}'
```

The request returns the following scores with the pinned base model.

```json
{"model":"potion-base-32M","results":[{"index":1,"score":0.9999999381297926},{"index":0,"score":0.059807059335507215}]}
```

Use each zero-based `index` to look up the original record. Results are ordered by descending score, with ties in input order. Repeated passages retain their own positions. The `X-Semlar-Model-Identity` response header identifies the encoder used.

## Read the committed index

If a collection picker or search screen shows no results, ask `/api/status` whether the collection is registered and how many passages it contains. When displaying a particular hit, use the snapshot returned *with that search*. A separate status request can observe a later refresh.

`POST /api/status` accepts `{"root":"/absolute/collection/path"}` and returns `root`, `registered`, `generation`, `model`, `model_identity`, `dimensions`, `chunker_version`, `notes_only`, `include_ignored`, `files`, and `passages`. It reads PostgreSQL without loading model assets or refreshing source files. `generation` is an opaque string, published in the same transaction as the root's indexed rows. An unknown root reports `registered=false` with an empty generation. A committed empty root reports `registered=true` with zero counts.

Search requests with an explicit registered root return this metadata under `snapshot`, read from the same repeatable-read transaction as the hits. Hits include `source_sha256`, the full indexed source's SHA-256, and nullable `start_byte` and `end_byte` for its half-open UTF-8 excerpt. Refresh an older installation to populate these fields. The text retains the indexed document's exact bytes. Reopen the source and compare its digest and excerpt before presenting it as a current citation.

On upgrade, admission flags describe the policy for the next refresh. Existing passages stay readable until that refresh commits. A registered root upgraded from an older index can have an empty generation until its first refresh. Run `semlar index /absolute/collection/path` and retry. Search and context return HTTP 422 when the requested root is missing or unregistered for the selected model. Send the same absolute root in status and search requests.

<a id="search-indexed-code"></a>

## Search indexed code or notes

Use `/api/search` for a results list where a person or program will choose what to open. Use `/api/context` when the next consumer is a model with a fixed input allowance and you want Semlar to select cited text that fits.

[Create the PostgreSQL database](setup.md#create-the-database) and index your repo with `semlar index "$PWD"` before using the search or context endpoints.

```sh
curl -sS http://127.0.0.1:9000/api/search \
  -H 'Content-Type: application/json' \
  -d '{"query":"what happens when indexing fails?","kinds":["test"],"limit":3}'
```

Use `POST /api/context` for cited excerpts that fit a token budget. Send the same JSON and add `"budget":600` to request up to 600 tokens.

Both endpoints accept `query`, `mode`, `root`, `dir`, `kinds`, `limit` and `rerank`. Set `"dir":"packages/worker"` with a registered `root` to search indexed passages in that directory and its descendants. Search also accepts `explain`. The default limit is 10 (range 1–1000). The default context budget is 2,000 tokens.

## Use the OpenAI Python SDK

If your app already calls `client.embeddings.create`, keep that call and point its SDK at Semlar. Pass a placeholder API key for the SDK. Use an exact Semlar model name to select its vector space. The compatibility alias `text-embedding-3-small` selects the server default, as does omitting `model` in a direct HTTP request. Any other unknown name returns HTTP 400 with `error.param` set to `model`. Read `result.model` to identify the local encoder used.

```python
from openai import OpenAI

client = OpenAI(base_url="http://127.0.0.1:9000/v1", api_key="local")
result = client.embeddings.create(
    model="text-embedding-3-small",
    input=["retry a failed job", "resume a queued task"],
)
print(result.model, result.usage.prompt_tokens, len(result.data[0].embedding))
```

`GET /v1/models` (Python: `client.models.list()`) lists the local models Semlar can load, even before the first embedding request. Pass any returned `id` directly to `client.embeddings.create`. Discovery requires no database. If no models load, the endpoint returns HTTP 200 with `{"object":"list","data":[]}`.

`POST /v1/embeddings` accepts a single string or a batch of 1–256 strings. Each entry’s index matches its input position. With the SDK’s default encoding, Semlar sends padded Base64 and the SDK decodes each vector to floats. Direct HTTP requests default to float arrays. If you supply `dimensions`, use the requested model’s width (512 for base or retrieval, 256 for code).

## Chunk a document

Chunk a long manual when a search result should land on the paragraph that answers the question. Store each chunk’s source range alongside its vector so your app can reopen the passage. A short ticket that already makes sense as one item can go straight to `/api/embed`.

Send a document’s text to `POST /api/chunk`. The optional `path` is a filename hint for finding Markdown headings or code symbols. The server reads the text from the request. This endpoint works with any installed Semlar model and requires no database.

From the Semlar checkout, send the README with a 250-token limit per passage.

```sh
python3 -c 'import json, sys; print(json.dumps({"text": sys.stdin.buffer.read().decode("utf-8"), "path": "README.md", "max_tokens": 250}))' < README.md |
  curl -fsS http://127.0.0.1:9000/api/chunk -H 'Content-Type: application/json' --data-binary @-
```

The response contains the model name and a `chunks` array in source order. Each chunk includes the following fields.

- `text` and `tokens`, measured with the selected model’s tokenizer before framing or truncation. The optional `max_tokens` must be a positive integer and defaults to 250.
- `start_byte` (inclusive) and `end_byte` (exclusive) in the original UTF-8 text. In Python, `source.encode("utf-8")[start_byte:end_byte].decode("utf-8")` reproduces the excerpt.
- `start_line` and `end_line`, both one-based and inclusive.
- `symbol`, the Markdown heading or code declaration when recognized, otherwise an empty string. Semlar recognizes declarations in Rust, Go, TypeScript/TSX, JavaScript/JSX, and PHP.

Omit `path` for plain text. Whitespace-only passages are skipped, so byte ranges can have gaps. If one Unicode character alone exceeds the requested budget, the endpoint returns HTTP 422.

The complete serialized JSON response is limited to 8 MiB, including escaped text, repeated symbols, chunk metadata and the response envelope. Requests that would exceed this limit return HTTP 413; increase `max_tokens` or submit a smaller document. This limit applies only to `/api/chunk` and does not change repository indexing.
