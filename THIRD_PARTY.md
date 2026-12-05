# Third-party notices

The vendored copy of Minish Lab's `model2vec-rs` 0.6.0 is distributed under the MIT License. Local changes support pinned-model inference, WordPiece framing, and tokenizer compatibility. [Upstream project](https://github.com/MinishLab/model2vec-rs) · [Bundled license](vendor/model2vec-rs/LICENSE)

The tokenizer includes an adaptation of Go's sorting implementation. The source retains The Go Authors' copyright statement and the BSD-style redistribution conditions. [Adapted source](vendor/model2vec-rs/src/fast_wordpiece/sem/go_sort.rs) · [Bundled Go license](vendor/model2vec-rs/src/fast_wordpiece/sem/GO-LICENSE)

The vendored Laravel for Rust 0.2.0 library prints Semlar’s health and embedding requests after the server binds. [Upstream project](https://github.com/laravel/rust-framework) · [Bundled license](vendor/laravel-rust/LICENSE.md)

Cargo resolves the other Rust dependencies listed in the lockfile under their respective licenses. The model setup script downloads pinned assets separately. Each model's repository supplies its attribution and terms. [Base model](https://huggingface.co/minishlab/potion-base-32M/tree/1e5a03f8eeb2c98b928fbbd846f22f816360919f) · [Code model](https://huggingface.co/minishlab/potion-code-16M-v2/tree/e9d2a44ca6a05ac6685f3b23709ea57eb7352d5b)
