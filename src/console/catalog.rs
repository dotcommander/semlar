//! Stable command discovery for people and automation.
use laravel::console::command;
use serde::Serialize;
use std::io::{self, Write};

#[derive(Serialize)]
struct Descriptor {
    name: &'static str,
    group: &'static str,
    summary: &'static str,
    requires_database: bool,
    requires_model: bool,
    supports_json: bool,
}

const fn descriptor(
    name: &'static str,
    group: &'static str,
    summary: &'static str,
    requires_database: bool,
    requires_model: bool,
    supports_json: bool,
) -> Descriptor {
    Descriptor {
        name,
        group,
        summary,
        requires_database,
        requires_model,
        supports_json,
    }
}

// Dependency flags describe the default invocation. Summaries identify optional
// modes that can run with fewer dependencies.
const COMMANDS: &[Descriptor] = &[
    descriptor(
        "ask",
        "worktree",
        "Ask a question using the checkout index when available, with offline search as a fallback",
        false,
        false,
        false,
    ),
    descriptor(
        "find",
        "worktree",
        "Find a source excerpt offline using a question or ripgrep regex",
        false,
        false,
        true,
    ),
    descriptor(
        "search",
        "indexed_search",
        "Rank indexed passages; lexical mode needs no model assets",
        true,
        true,
        true,
    ),
    descriptor(
        "context",
        "indexed_search",
        "Pack cited passages within a budget; lexical byte mode needs no model assets",
        true,
        true,
        true,
    ),
    descriptor(
        "refs",
        "indexed_search",
        "Find literal mentions grouped by source kind",
        true,
        false,
        true,
    ),
    descriptor(
        "cluster",
        "indexed_search",
        "Group indexed passages by stored vector similarity",
        true,
        false,
        true,
    ),
    descriptor(
        "get",
        "citations",
        "Read a citation; supplied patch citations work offline",
        true,
        false,
        true,
    ),
    descriptor(
        "outline",
        "citations",
        "List a cited file's declarations and direct calling tests",
        true,
        false,
        true,
    ),
    descriptor(
        "impact",
        "citations",
        "Find syntactic callers and tests for a cited declaration",
        true,
        false,
        true,
    ),
    descriptor(
        "analog",
        "citations",
        "Find similar indexed passages in another root",
        true,
        false,
        true,
    ),
    descriptor(
        "trace",
        "citations",
        "Locate diagnostics or exact syntactic call targets",
        true,
        false,
        true,
    ),
    descriptor(
        "relocate",
        "citations",
        "Suggest current citations for a retired handle",
        true,
        false,
        true,
    ),
    descriptor(
        "review",
        "patch_review",
        "Cite supplied patch hunks with optional indexed enrichment",
        false,
        false,
        true,
    ),
    descriptor(
        "review-context",
        "patch_review",
        "Assemble index-verified review context with a token budget",
        true,
        true,
        true,
    ),
    descriptor(
        "index",
        "administration",
        "Index directories or refresh registered roots",
        true,
        true,
        true,
    ),
    descriptor(
        "status",
        "administration",
        "Inspect root metadata and optionally check disk freshness",
        true,
        false,
        true,
    ),
    descriptor(
        "forget",
        "administration",
        "Remove an indexed root",
        true,
        false,
        true,
    ),
    descriptor(
        "migrate",
        "administration",
        "Apply database migrations",
        true,
        false,
        false,
    ),
    descriptor(
        "model",
        "administration",
        "Install verified local embedding model assets",
        false,
        false,
        false,
    ),
    descriptor(
        "serve",
        "administration",
        "Serve local embeddings and indexed retrieval over HTTP",
        false,
        true,
        false,
    ),
    descriptor(
        "watch",
        "administration",
        "Keep registered roots refreshed with one warm model",
        true,
        true,
        true,
    ),
    descriptor(
        "config",
        "administration",
        "Show or change persistent user configuration",
        false,
        false,
        true,
    ),
    descriptor(
        "list",
        "administration",
        "List grouped Semlar commands and capabilities",
        false,
        false,
        true,
    ),
];

const GROUPS: &[(&str, &str)] = &[
    ("worktree", "Worktree (no DB / no model)"),
    ("indexed_search", "Indexed Search & Context"),
    ("citations", "Citations & Navigation"),
    ("patch_review", "Patch Review"),
    ("administration", "Index, Models & Server"),
];

/// List grouped Semlar commands and their capabilities.
#[command("list")]
async fn list(
    /// Print machine-readable command descriptors.
    #[arg(long, conflicts_with = "all")]
    json: bool,
    /// Include framework commands for administration and diagnostics.
    #[arg(long)]
    all: bool,
) -> laravel::Result<()> {
    let mut out = io::stdout().lock();
    if all {
        let mut catalog = laravel::console::commands();
        write!(out, "{}", catalog.render_long_help())?;
    } else if json {
        serde_json::to_writer(&mut out, COMMANDS)?;
        writeln!(out)?;
    } else {
        writeln!(out, "Semlar {}", env!("CARGO_PKG_VERSION"))?;
        for (group, title) in GROUPS {
            writeln!(out, "\n{title}")?;
            for command in COMMANDS.iter().filter(|command| command.group == *group) {
                writeln!(out, "  {:15} {}", command.name, command.summary)?;
            }
        }
        writeln!(
            out,
            "\nDependency flags in --json describe default invocations."
        )?;
    }
    out.flush()?;
    Ok(())
}
