# HTTP API

Start Semlar from a shell with your [database and model configured](setup.md). Running the binary without a subcommand starts the server.

```sh
SERVER_HOST=127.0.0.1 SERVER_PORT=8787 semlar
```

In a second terminal, run `curl -sS http://127.0.0.1:8787/health` to see the selected model and its dimensions. If you bind to a non-loopback hostname, configure the public origin with `APP_URL`.

## Search indexed code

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
