# HTTP API

[Build Semlar and prepare the model](setup.md#build-the-cli-and-prepare-the-model), then start the server.

```sh
SERVER_HOST=127.0.0.1 SERVER_PORT=8787 semlar
```

In a second terminal, run `curl -sS http://127.0.0.1:8787/health` to see the selected model and its dimensions. If you bind to a non-loopback hostname, configure the public origin with `APP_URL`.

## Search indexed code

[Create the PostgreSQL database](setup.md#create-the-database) and index your repo with `semlar index "$PWD"` before using the search or context endpoints.

```sh
curl -sS http://127.0.0.1:8787/api/search \
  -H 'Content-Type: application/json' \
  -d '{"query":"what happens when indexing fails?","kinds":["test"],"limit":3}'
```

Use `POST /api/context` for cited excerpts that fit a token budget. Send the same JSON and add `"budget":600` to request up to 600 tokens.

Both endpoints accept `query`, `mode`, `root`, `kinds`, `limit` and `rerank`. Search also accepts `explain`. The default limit is 10 (range 1–1000). The default context budget is 2,000 tokens.

## Embed a batch of text

```sh
curl -sS http://127.0.0.1:8787/api/embed \
  -H 'Content-Type: application/json' \
  -d '{"texts":["retry a failed job","resume a queued task"]}'
```

Send 1–256 nonempty strings per request. The JSON response contains one vector per input, in the same order. The default `kind` is `document`. Use `"kind":"query"` for search queries.

### Read packed float32 vectors

For a numerical client, request `f32le` to receive consecutive rows of little-endian float32 values.

```sh
curl --fail-with-body -sS http://127.0.0.1:8787/api/embed \
  -H 'Content-Type: application/json' \
  -d '{"texts":["first passage","second passage"],"format":"f32le"}' \
  -D headers.txt -o embeddings.f32
```

Read the row count and dimensions from `X-Semlar-Count` and `X-Semlar-Dim`. With NumPy, use `numpy.fromfile("embeddings.f32", dtype="<f4").reshape(count, dim)`. The response also identifies the model and input kind in `X-Semlar-Model` and `X-Semlar-Kind`.

## Chunk a document

Send a document’s text to `POST /api/chunk`. The optional `path` is a filename hint for finding Markdown headings or code symbols. The server reads the text from the request. This endpoint works with any installed Semlar model and requires no database.

From the Semlar checkout, send the README with a 250-token limit per passage.

```sh
python3 -c 'import json, sys; print(json.dumps({"text": sys.stdin.buffer.read().decode("utf-8"), "path": "README.md", "max_tokens": 250}))' < README.md |
  curl -fsS http://127.0.0.1:8787/api/chunk -H 'Content-Type: application/json' --data-binary @-
```

The response contains the model name and a `chunks` array in source order. Each chunk includes the following fields.

- `text` and `tokens`, measured with the selected model’s tokenizer before framing or truncation. The optional `max_tokens` must be a positive integer and defaults to 250.
- `start_byte` (inclusive) and `end_byte` (exclusive) in the original UTF-8 text. In Python, `source.encode("utf-8")[start_byte:end_byte].decode("utf-8")` reproduces the excerpt.
- `start_line` and `end_line`, both one-based and inclusive.
- `symbol`, the Markdown heading or code declaration when recognized, otherwise an empty string. Semlar recognizes declarations in Rust, Go, TypeScript/TSX, JavaScript/JSX, and PHP.

Omit `path` for plain text. Whitespace-only passages are skipped, so byte ranges can have gaps. If one Unicode character alone exceeds the requested budget, the endpoint returns HTTP 422.

The complete serialized JSON response is limited to 8 MiB, including escaped text, repeated symbols, chunk metadata and the response envelope. Requests that would exceed this limit return HTTP 413; increase `max_tokens` or submit a smaller document. This limit applies only to `/api/chunk` and does not change repository indexing.
