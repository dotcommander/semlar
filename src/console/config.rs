//! Inspect and persist Semlar's user settings.
use laravel::console::{clap, command};

/// Inspect and manage persistent Semlar configuration.
#[derive(clap::Parser)]
#[command(name = "config")]
pub(crate) struct Config {
    #[command(subcommand)]
    action: Action,
}

#[derive(clap::Subcommand)]
enum Action {
    /// Show effective settings and their sources, with credentials masked.
    Show {
        #[arg(long)]
        json: bool,
    },
    /// Store one setting in the user configuration file.
    Set { key: String, value: String },
    /// Remove one stored setting.
    Unset { key: String },
}

#[command]
impl Config {
    async fn handle(self) -> laravel::Result<()> {
        use std::io::Write;
        match self.action {
            Action::Show { json } => {
                let settings = crate::config::user::show()?;
                if json {
                    super::emit_json(&settings)?;
                } else {
                    let mut out = std::io::stdout().lock();
                    for (key, setting) in settings {
                        writeln!(
                            out,
                            "{key} = {} ({})",
                            setting.value.as_deref().unwrap_or("<unset>"),
                            setting.source
                        )?;
                    }
                }
            }
            Action::Set { key, value } => crate::config::user::update(&key, Some(&value))?,
            Action::Unset { key } => crate::config::user::update(&key, None)?,
        }
        Ok(())
    }
}
