use clap::builder::styling::{AnsiColor, Style};
use std::{
    io::{self, IsTerminal, Write},
    process::ExitCode,
};

const VERSION: &str = concat!("Semlar ", env!("CARGO_PKG_VERSION"));
fn write_guide(out: &mut impl Write, color: bool) -> io::Result<()> {
    let (title, heading, note) = if color {
        (
            AnsiColor::Cyan.on_default().bold(),
            Style::new().bold(),
            Style::new().dimmed(),
        )
    } else {
        (Style::new(), Style::new(), Style::new())
    };
    writeln!(
        out,
        "{title}{VERSION}{title:#}

Search code and documents, follow citations, or serve local embeddings.

Usage: semlar [COMMAND] [OPTIONS]

{heading}Try it in your repo{heading:#}
  semlar find --ask 'When do retries stop?'

  Requires ripgrep (rg). Add a regex to narrow the candidates:
  semlar find 'retry|backoff' --ask 'When do retries stop?'

{heading}Try it in the Semlar checkout{heading:#}
  semlar find ordered_batch

{heading}Get embeddings for an app{heading:#}
  Run semlar serve --port 9000 and follow the model install prompt.
  Copy the printed /api/embed request into a second terminal.

{heading}Search a whole project{heading:#}
  Install the model and migrate a PostgreSQL database with pgvector.
  Run semlar index ., then semlar search 'your question' in this checkout.
  Open a result with semlar get HANDLE.

{note}The README has examples for all three tasks.{note:#}

{heading}Explore further{heading:#}
  semlar search --help           Ranking modes, Rust functions and batch queries
  semlar help COMMAND            Arguments and options for one command
  semlar list                    All commands, including administration
  semlar --version               Semlar package version"
    )
}

fn main() -> ExitCode {
    // The framework fixes the root help and version to its own product.
    // Handle informational requests here; it still owns command parsing.
    let mut args = std::env::args_os().skip(1).filter(|arg| {
        !arg.to_str().is_some_and(|s| {
            s == "--no-interaction"
                || s == "--verbose"
                || s.strip_prefix('-').is_some_and(|flags| {
                    !flags.is_empty() && flags.chars().all(|c| matches!(c, 'n' | 'v'))
                })
        })
    });
    if let (Some(arg), None) = (args.next(), args.next()) {
        let result = match arg.to_str() {
            Some("-h" | "--help" | "help") => {
                let stdout = io::stdout();
                let color = stdout.is_terminal()
                    && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
                    && std::env::var_os("TERM").as_deref() != Some(std::ffi::OsStr::new("dumb"));
                write_guide(&mut stdout.lock(), color)
            }
            Some("-V" | "--version") => writeln!(io::stdout().lock(), "{VERSION}"),
            _ => return app::configure().run(),
        };
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("Could not write Semlar help: {e}");
                ExitCode::FAILURE
            }
        };
    }
    app::configure().run()
}
