use std::{
    fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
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

fn report_missing_assets(encoder: &crate::services::Encoder) -> Result<bool> {
    let directory = match encoder.directory() {
        Some(directory) => directory.to_owned(),
        None => crate::search_model_dir(encoder.name())?,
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
    if !report_missing_assets(encoder)? {
        return Ok(());
    }
    if encoder.directory().is_some() {
        eprintln!("Correct SEMLAR_MODEL_DIR or unset it to use the standard installation.");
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
        let Action::Install {
            model,
            source,
            directory,
        } = self.action;
        install(
            ModelKind::parse(&model)?,
            source.as_deref(),
            directory.as_deref(),
        )?;
        Ok(())
    }
}

fn install(model: ModelKind, source: Option<&Path>, directory: Option<&Path>) -> Result<()> {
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
    if let Some(dir) = directory {
        python.arg("--directory").arg(dir);
    }
    let status = python
        .status()
        .context("starting python3 for model installation")?;
    ensure!(status.success(), "model installer exited with {status}");
    Ok(())
}
