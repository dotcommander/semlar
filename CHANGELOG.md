# Release notes

## 0.3.0

- Split documents with `POST /api/chunk`. Each chunk includes its token count, exact UTF-8 byte offsets, and source line range. No database is required.
- Select `potion-retrieval-32M` for local embeddings and chunking. Code indexing and search still use the base or code model. If you switch embedding models, regenerate stored vectors even when the dimensions match.
- Use `--rerank --explain` to surface matching error guards for diagnostic queries. Hybrid search can also find command implementations and their direct supporting calls for questions that name a command.
- Refresh unchanged files with fewer database queries. Exact references and citation relocation read candidate rows in batches, and patch review verifies new-side lines against indexed source.

## 0.2.0

Semlar now runs on Laravel for Rust with PostgreSQL and pgvector. The CLI and HTTP server share a local encoder and a transactional search index.

- Search source with lexical, semantic, or hybrid ranking. Use `--explain` to inspect a hit and `--rerank` to improve passage selection within the highest-ranked file.
- Use `semlar impact HANDLE` to list cited direct callers and tests. The HTTP API also serves search and token-budgeted context.
- Batch up to 256 texts at `POST /api/embed`. JSON is the default. Numerical clients can request little-endian float32 with `"format":"f32le"`.

**Upgrading from 0.1** requires a fresh PostgreSQL index. Keep the old SQLite database and binary to resolve existing citations. Enable pgvector, set `DATABASE_URL`, run `semlar migrate --force`, then reindex your source roots for each model. Invoke the `semlar` binary without arguments to start the server. Update clients using the old `/embed` route or the `sem` executable. [Build and migration guide](README.md#rebuild-an-index-from-01)

## 0.1.0

Semlar's first public source release brings local code search and source citations to the command line.

- Index multiple checkouts and search them with SQLite full-text ranking, local embeddings, or both. Pack results into a token budget for code review or an assistant.
- Follow a diagnostic to an indexed line, find exact references to a config key or flag, and turn a unified diff into cited review context.
- Navigate declarations and directly calling tests, compare likely counterparts across checkouts, and recover a moved citation from retained index history.
- Run batched embeddings through a loopback HTTP server or use the Rust library in process.

Build from source using the locked Cargo dependencies and prepare the pinned model with the setup script. Existing users can keep their indexes, model directories, and the `sem` compatibility executable. [Build and setup](README.md#build-and-try-it)
