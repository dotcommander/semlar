use std::{
    fs,
    io::{self, IsTerminal, Write},
    path::PathBuf,
    process::Command,
};

use anyhow::{Context, Result, ensure};
use laravel::console::{clap, command};

use crate::search_model::ModelKind;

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
}

#[command(long_running)]
impl Serve {
    async fn handle(
        self,
        app: &laravel::Application,
        console: &mut laravel::console::Console,
        encoder: laravel::container::Inject<crate::services::Encoder>,
    ) -> laravel::Result<()> {
        prepare_server_model(&encoder, !console.no_interaction)?;
        let host = self
            .host
            .unwrap_or_else(|| app.config().server.host.clone());
        let port = self.port.unwrap_or(app.config().server.port);
        app.clone().serve((host.as_str(), port)).await?;
        Ok(())
    }
}

fn prepare_server_model(encoder: &crate::services::Encoder, interaction: bool) -> Result<()> {
    let directory = match encoder.directory() {
        Some(directory) => directory.to_owned(),
        None => crate::search_model_dir(encoder.name())?,
    };
    let missing: Vec<_> = ["config.json", "tokenizer.json", "model.safetensors"]
        .into_iter()
        .filter(|file| !directory.join(file).is_file())
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    eprintln!(
        "Model {} is missing {} in {}.",
        encoder.name(),
        missing.join(", "),
        directory.display()
    );
    if encoder.directory().is_some() {
        eprintln!("Correct SEMLAR_MODEL_DIR or unset it to use the standard installation.");
    } else if interaction && io::stdin().is_terminal() && io::stdout().is_terminal() {
        eprintln!("Installing {} may download model files.", encoder.name());
        eprint!("Install now? [y/N] ");
        io::stderr().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            return install(ModelKind::parse(encoder.name())?, None);
        }
    }
    eprintln!(
        "Install with: semlar model install --model {}",
        encoder.name()
    );
    Ok(())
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
    /// Install verified assets from local files or a pinned download.
    Install {
        /// Model to prepare.
        #[arg(long, default_value = crate::MODEL, value_name = "NAME")]
        model: String,
        /// Look here for verified assets before downloading.
        #[arg(long, value_name = "DIR")]
        source: Option<PathBuf>,
    },
}

#[command]
impl Model {
    async fn handle(self) -> laravel::Result<()> {
        let Action::Install { model, source } = self.action;
        install(ModelKind::parse(&model)?, source)?;
        Ok(())
    }
}

fn install(model: ModelKind, source: Option<PathBuf>) -> Result<()> {
    let bundle = tempfile::tempdir()?;
    let script = bundle.path().join("setup-model");
    fs::write(&script, include_bytes!("../../scripts/setup-model"))?;
    let checksums = bundle.path().join("checksums");
    fs::create_dir(&checksums)?;
    let manifest: &[u8] = match model {
        ModelKind::Base => include_bytes!("../../scripts/checksums/potion-base-32M.sha256"),
        ModelKind::Code => include_bytes!("../../scripts/checksums/potion-code-16M-v2.sha256"),
        ModelKind::Retrieval => {
            include_bytes!("../../scripts/checksums/potion-retrieval-32M.sha256")
        }
    };
    fs::write(checksums.join(format!("{}.sha256", model.name())), manifest)?;

    let mut python = Command::new("python3");
    python.arg(script).args(["--model", model.name()]);
    if let Some(dir) = source {
        python.arg("--source").arg(dir);
    }
    let status = python
        .status()
        .context("starting python3 for model installation")?;
    ensure!(status.success(), "model installer exited with {status}");
    Ok(())
}
