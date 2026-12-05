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

{heading}Ask a question in your checkout{heading:#}
  semlar ask 'When do retries stop?'

  Open the path and line range on the first line of the result.
  Local questions work offline. Once you index the checkout, ask uses its index.

{heading}Index this checkout{heading:#}
  semlar index .
  With PostgreSQL and pgvector available, follow the setup prompts.
  Then run the same question again.

{heading}Search with a regex{heading:#}
  Requires ripgrep. On macOS, run brew install ripgrep.
  semlar find 'retry|backoff'

{heading}Get embeddings for an app{heading:#}
  semlar serve
  Copy the printed two-text request into a second terminal.

{note}The README includes copyable examples for installation and database setup.{note:#}

{heading}Explore further{heading:#}
  semlar search --help           Indexed ranking, filters and batch queries
  semlar help COMMAND            Arguments and options for one command
  semlar list                    Browse commands by workflow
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
    let first = args.next();
    if args.next().is_some() {
        return app::configure().run();
    }
    let result = match first.as_deref() {
        None => print_guide(),
        Some(arg) => match arg.to_str() {
            Some("-h" | "--help" | "help") => print_guide(),
            Some("-V" | "--version") => writeln!(io::stdout().lock(), "{VERSION}"),
            _ => return app::configure().run(),
        },
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Could not write Semlar help: {e}");
            ExitCode::FAILURE
        }
    }
}

fn print_guide() -> io::Result<()> {
    let stdout = io::stdout();
    let color = stdout.is_terminal()
        && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
        && std::env::var_os("TERM").as_deref() != Some(std::ffi::OsStr::new("dumb"));
    write_guide(&mut stdout.lock(), color)
}
