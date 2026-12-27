use std::{
    io::{self, IsTerminal, Write},
    path::PathBuf,
};

use anyhow::{Context, Result, ensure};
use laravel::console::{clap, command};

use crate::search_model::ModelKind;

mod installer;
use installer::install;

/// Serve local embeddings and the indexed search API.
#[derive(clap::Parser)]
#[command(name = "serve")]
pub(crate) struct Serve {
    /// Address to listen on.
    #[arg(long, value_name = "ADDRESS")]
    host: Option<String>,
    /// Port to listen on.
    #[arg(long, value_name = "PORT")]
    port: Option<u16>,
    /// Load the default model before accepting requests. Exit if it cannot load.
    #[arg(long)]
    preload: bool,
}

#[command(long_running)]
impl Serve {
    async fn handle(
        self,
        app: &laravel::Application,
        console: &mut laravel::console::Console,
        encoder: laravel::container::Inject<crate::services::Encoder>,
    ) -> laravel::Result<()> {
        let selected = encoder.clone();
        let interaction = !console.no_interaction;
        tokio::task::spawn_blocking(move || {
            crate::search_model::validate_embedding_id(selected.name())?;
            prepare_server_model(&selected, interaction)
        })
        .await??;
        if self.preload {
            encoder.ready().await?;
        }
        let host = self
            .host
            .unwrap_or_else(|| app.config().server.host.clone());
        let port = self.port.unwrap_or(app.config().server.port);
        app.clone().serve((host.as_str(), port)).await?;
        Ok(())
    }
}

fn report_missing_assets(encoder: &crate::services::Encoder) -> Result<bool> {
    let directory = match encoder.directory() {
        Some(directory) => directory.to_owned(),
        None => crate::search_model::embedding_model_dir(encoder.name())?,
    };
    let missing: Vec<_> = ["config.json", "tokenizer.json", "model.safetensors"]
        .into_iter()
        .filter(|file| !directory.join(file).is_file())
        .collect();
    if missing.is_empty() {
        return Ok(false);
    }
    eprintln!(
        "Model {} is missing {} in {}.",
        encoder.name(),
        missing.join(", "),
        directory.display()
    );
    Ok(true)
}

fn prepare_server_model(encoder: &crate::services::Encoder, interaction: bool) -> Result<()> {
    match report_missing_assets(encoder) {
        Ok(false) => return Ok(()),
        Ok(true) => {}
        Err(error) if ModelKind::parse(encoder.name()).is_err() => {
            eprintln!(
                "Model {}: {error:#}. Repair with: semlar model register {} --source DIR",
                encoder.name(),
                encoder.name()
            );
            return Ok(());
        }
        Err(error) => return Err(error),
    }
    if encoder.directory().is_some() {
        eprintln!("Correct SEMLAR_MODEL_DIR or unset it to use the standard installation.");
    } else if ModelKind::parse(encoder.name()).is_err() {
        eprintln!(
            "Register repaired assets with: semlar model register {} --source DIR",
            encoder.name()
        );
        return Ok(());
    } else if confirm("Install now?", interaction)? {
        return install(ModelKind::parse(encoder.name())?, None, None);
    }
    eprintln!(
        "Install with: semlar model install --model {}",
        encoder.name()
    );
    Ok(())
}

pub(super) fn confirm(prompt: &str, interaction: bool) -> Result<bool> {
    if !interaction || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Ok(false);
    }
    eprint!("{prompt} [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

pub(super) fn prepare_index_model(
    encoder: &crate::services::Encoder,
    interaction: bool,
) -> Result<()> {
    if !report_missing_assets(encoder)? {
        return Ok(());
    }
    let directory = encoder.directory();
    let mut manual = format!("semlar model install --model {}", encoder.name());
    if let Some(path) = directory {
        manual.push_str(&format!(
            " --directory '{}'",
            path.display().to_string().replace('\'', "'\\''")
        ));
    }
    ensure!(
        confirm("Install now?", interaction)?,
        "Install with `{manual}`, then rerun `semlar index .`."
    );
    install(ModelKind::parse(encoder.name())?, None, directory)
        .with_context(|| format!("Model installation failed. Retry with `{manual}`"))
}

/// Manage local embedding models.
#[derive(clap::Parser)]
#[command(name = "model")]
pub(crate) struct Model {
    #[command(subcommand)]
    action: Action,
}

#[derive(clap::Subcommand)]
enum Action {
    /// Register local Model2Vec assets with optional role prefixes.
    Register {
        id: String,
        #[arg(long, value_name = "DIR")]
        source: PathBuf,
        #[arg(long, default_value = "")]
        query_prefix: String,
        #[arg(long, default_value = "")]
        document_prefix: String,
    },
    /// Install verified assets from local files or a pinned download.
    Install {
        /// Model to prepare.
        #[arg(long, default_value = crate::MODEL, value_name = "NAME")]
        model: String,
        /// Look here for verified assets before downloading.
        #[arg(long, value_name = "DIR")]
        source: Option<PathBuf>,
        /// Install into this directory instead of the standard model location.
        #[arg(long, value_name = "DIR")]
        directory: Option<PathBuf>,
    },
}

#[command]
impl Model {
    async fn handle(self) -> laravel::Result<()> {
        tokio::task::spawn_blocking(move || -> Result<()> {
            match self.action {
                Action::Install {
                    model,
                    source,
                    directory,
                } => {
                    install(
                        ModelKind::parse(&model)?,
                        source.as_deref(),
                        directory.as_deref(),
                    )?;
                }
                Action::Register {
                    id,
                    source,
                    query_prefix,
                    document_prefix,
                } => {
                    let model = crate::search_model::register_model(
                        &id,
                        &source,
                        &query_prefix,
                        &document_prefix,
                    )?;
                    println!(
                        "{}  {} dimensions\n{}",
                        model.id, model.dimensions, model.identity
                    );
                }
            }
            Ok(())
        })
        .await??;
        Ok(())
    }
}
