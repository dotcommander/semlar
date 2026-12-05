# Retrieval accuracy checks

## Indexed search and trace

Run the focused CLI regression with PostgreSQL and the pinned indexing model assets available.

```sh
cargo test --locked --test self_repo retrieval_guards_and_live_diagnostics_rank_in_both_models -- --ignored --exact --nocapture
cargo test --locked --test self_repo named_command_controls_and_pages -- --ignored --exact
cargo test --locked --test trace -- --ignored
```

The regression prints the first correct rank and resolves its citation for each indexing model. The controls exercise command intent, kind restrictions, unknown commands, pagination, ambiguity and observed file locations.

The recorded queries, source excerpts, fixed-corpus identity and before-and-after ranks are available in the [measurement receipt](retrieval-accuracy.json).

## Rust function context

We ranked ripgrep matches from 36 Rust files for 12 behavior questions. A first-result hit required the first displayed excerpt to contain the complete expected answer. The replay displayed whole excerpts in score order, skipping any that exceeded its remaining budget of 2,048 source bytes across all results.

| Ranking mode | First result with the original function context | First result with the updated function context | Anywhere displayed with the updated function context |
|---|---:|---:|---:|
| Lexical | 5/12 | 10/12 | 11/12 |
| Hybrid | 5/12 | 11/12 | 11/12 |

Both updated modes also kept all four exact-match controls first. These figures describe the fixed questions used during development. For a checkout example and the CLI’s per-function size limit, see [Rank a ripgrep result set](commands.md#rank-a-ripgrep-result-set).

Run the worktree CLI regression checks, including match locations and fallback windows, with `cargo test --locked --test rg_search`.
