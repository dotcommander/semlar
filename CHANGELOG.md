# Release notes

## 0.1.0

Semlar's first public source release brings local code search and source citations to the command line.

- Index multiple checkouts and search them with SQLite full-text ranking, local embeddings, or both. Pack results into a token budget for code review or an assistant.
- Follow a diagnostic to an indexed line, find exact references to a config key or flag, and turn a unified diff into cited review context.
- Navigate declarations and directly calling tests, compare likely counterparts across checkouts, and recover a moved citation from retained index history.
- Run batched embeddings through a loopback HTTP server or use the Rust library in process.

Build from source using the locked Cargo dependencies and prepare the pinned model with the setup script. Existing users can keep their indexes, model directories, and the `sem` compatibility executable. [Build and setup](README.md#build-and-try-it)
