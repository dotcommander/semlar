# Vendored crate changes

The SHA-256 values below refer to the original crates.io archives.

| Crate | Version | Tarball SHA-256 |
| --- | --- | --- |
| [model2vec-rs](https://static.crates.io/crates/model2vec-rs/model2vec-rs-0.6.0.crate) | 0.6.0 | `4b81c32b401fe4fa3cb0df1fdd0b1462c7fcef98c1583389666818b5bf52d0e4` |
| [laravel-rust](https://static.crates.io/crates/laravel-rust/laravel-rust-0.2.0.crate) | 0.2.0 | `b0055cdf3fe891b3b74e60b7c5aad4964dbe264320c6a6bf88e248718f42d33f` |

## model2vec-rs 0.6.0

The local WordPiece and embedding patches were carried forward from 0.5.1.

| File relative to the crate | Local change |
| --- | --- |
| `Cargo.toml` | Aligns the tokenizer crate version with Semlar. |
| `src/fast_unigram.rs` | Rust formatting. |
| `src/fast_wordpiece.rs` | Adds framed compatibility, tracks when added tokens can cross a newline, counts input tokens while encoding a clipped prefix, and updates tests for the Tokenizers 0.23 API. Also reformats upstream code. |
| `src/fast_wordpiece/sem.rs` | Adds framed WordPiece compatibility for Go sem v1.4.0 and sugarme/tokenizer v0.3.0, including literal token matching and ordering. |
| `src/fast_wordpiece/sem/go_sort.rs` | Adds an adaptation of Go's sorting implementation for compatibility token ordering. |
| `src/fast_wordpiece/sem/GO-LICENSE` | Adds the Go Authors' BSD-style license for the adapted sort. |
| `src/lib.rs` | Exposes `ReviewTokenizer` for token counts and safe section boundaries before loading embedding weights. |
| `src/model.rs` | Rejects nonfinite embedding values and weights. Adds unknown-row retention, framed and native WordPiece encoding, token IDs, counted encoding, and section-boundary checks. Also reformats upstream code. |
| `src/piece_table.rs` | Rust formatting. |
| `src/trie.rs` | Rust formatting. |

Omitted upstream files are `.cargo_vcs_info.json`, `.github/`, `.gitignore`, `CITATION.cff`, `Cargo.lock`, `Cargo.toml.orig`, `rustfmt.toml`, and `scripts/`.

## laravel-rust 0.2.0

| File relative to the crate | Local change |
| --- | --- |
| `Cargo.toml` | Removes the explicit test targets for the omitted upstream suite. |
| `LICENSE.md` | Removes the trailing blank line. |
| `src/db/mod.rs` | Re-exports `Migrator`. |
| `src/foundation/console.rs` | Prints Semlar health and embedding commands after server bind. Uses a loopback address in the examples for wildcard binds. |
| `src/head.rs` | Gates the `HeadConfigInternals` re-export on `inertia`, matching its consumer. |

Omitted upstream files are `.cargo_vcs_info.json`, `.gitignore`, `Cargo.lock`, `Cargo.toml.orig`, `UPGRADE.md`, `docs/`, `resources/`, and `tests/`.
