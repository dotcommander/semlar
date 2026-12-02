<h1 align="center"><img src="docs/assets/semlar-logo.png" width="520" alt="Semlar"></h1>

**Ask a question about a local repo and jump to the lines that answer it.** Use Semlar when you know the behavior you're looking for but don't know the filename or function name.

## Run your first search

In the Semlar checkout, index the repo once. Then ask a question in your own words.

```sh
semlar index "$PWD"
semlar search 'When do we encode texts in parallel?' --kind code --limit 1
```

```text
src/search_model.rs:108-122 [code] ordered_batch  sem1-521-…
    …
    if texts.len() < 8 {
        return texts.iter().map(|text| encode(text)).collect();
    }
    texts
        .par_iter()
        …
```

**The answer is eight texts.** Smaller batches run serially. You can open the file at that line or pass the full citation handle to `semlar get` to read the function again. Examples below use repo-relative paths and shorten long output with `…`. Handles depend on your index.

New here? [Set up Semlar](#set-up-once), then run the search above.

## You need

- **To build** — Rust 1.99 or newer, Cargo, and a C/C++ toolchain.
- **To store the index** — a running PostgreSQL server with pgvector installed.
- **To download the model** — Python 3 and curl. Once downloaded, the model runs locally.

<a name="build-and-try-it"></a>

## Set up once

From the Semlar checkout, install the CLI and download the default model.

```sh
cargo install --locked --path . --root "$HOME/.local" --bin semlar
export PATH="$HOME/.local/bin:$PATH"
./scripts/setup-model
```

Create a local database for the index. These commands use your PostgreSQL login.

```sh
createdb semlar
export DATABASE_URL="postgresql://localhost/semlar"
semlar migrate --force
```

## Pick a task

### Find the setting you need to change

You keep model files on another disk. Which setting points Semlar there?

```sh
semlar refs SEMLAR_MODEL_DIR
```

```text
[code]
…
src/config.rs:10  #[env("SEMLAR_MODEL_DIR")]  sem1-258-…
```

Set `SEMLAR_MODEL_DIR` to your prepared model directory. The same command lists other places that read or document that setting.

### Find what triggered an error

You see an error in a log. Give Semlar the message to find the condition that produced it.

```sh
semlar trace 'cannot embed empty text'
```

```text
src/search_model.rs:98  literal message
  Matched "cannot embed empty text"
  sem1-519-…
…
        if text.trim_start().is_empty() {
            bail!("cannot embed empty text");
        }
```

The check also rejects whitespace-only input. That tells you which values to look for in the failing batch. For a failing Rust test, you can pipe its output directly into `semlar trace`.

### Give a reviewer the surrounding code

Refresh the index after editing, then pipe your unstaged diff into Semlar. The token budget limits how much source you'll need to read or paste into a review.

```sh
semlar index "$PWD"
git diff | semlar review-context --root "$PWD" --budget 1500
```

Here is one excerpt from reviewing Semlar's 0.2 batch-encoder change.

```text
### [sem1-518-…] src/search_model.rs:92-94 [code] embed_batch
Reason: changed new-side line 92; indexed enclosing declaration embed_batch; …
pub fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        ordered_batch(texts, |text| self.embed(text))
    }
```

The reviewer can see that `embed_batch` delegates to `ordered_batch` and follow the citation to check the implementation. To try this example on a clean checkout, use `git diff v0.1.0 v0.2.0 -- src/search_model.rs` as the input to the same command.

## Go further

- [Command guide](docs/commands.md) — find callers, related tests, or code in another repo.
- [HTTP API](docs/http.md) — search from an app or embed up to 256 texts at once.
- [Setup guide](docs/setup.md) — use the code model or configure a different database.

<a name="rebuild-an-index-from-01"></a>

**Upgrading from 0.1?** Keep your SQLite database for old citations. [Rebuild the index in PostgreSQL](docs/setup.md#rebuild-an-index-from-01)

[Benchmarks](BENCHMARK.md) · [Release notes](CHANGELOG.md) · [MIT license](LICENSE) · [Third-party notices](THIRD_PARTY.md)
