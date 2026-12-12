use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::search_model::ModelKind;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

const ASSETS: [&str; 3] = ["config.json", "tokenizer.json", "model.safetensors"];

/// A dedicated thread also permits guided installation from an async command.
pub(super) fn install(
    model: ModelKind,
    source: Option<&Path>,
    directory: Option<&Path>,
) -> Result<()> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| install_inner(model, source, directory))
            .join()
            .map_err(|_| anyhow::anyhow!("model installer thread failed"))?
    })
}

fn install_inner(model: ModelKind, source: Option<&Path>, directory: Option<&Path>) -> Result<()> {
    let requested = match directory {
        Some(directory) => directory.to_owned(),
        None => crate::search_model_dir(model.name())?,
    };
    let requested = if requested.is_absolute() {
        requested
    } else {
        env::current_dir()?.join(requested)
    };
    let name = requested
        .file_name()
        .context("model directory must have a final directory name")?;
    let parent = requested
        .parent()
        .context("model directory must have a parent")?;
    fs::create_dir_all(parent)?;
    let parent = parent.canonicalize()?;
    let destination = parent.join(name);
    let lock_path = parent.join(format!(".{}.install.lock", name.to_string_lossy()));
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)?;
    lock.lock().context("locking model installation")?;

    validate_destination(&destination)?;

    let revision = model.revision();
    let manifest = pinned_manifest(model);
    let checksums: Vec<_> = manifest
        .lines()
        .map(|line| {
            let (digest, name) = line
                .split_once("  ")
                .context("invalid pinned checksum manifest")?;
            ensure!(
                ASSETS.contains(&name) && digest.len() == 64,
                "invalid pinned asset {name}"
            );
            Ok((name, digest))
        })
        .collect::<Result<_>>()?;
    ensure!(
        checksums.len() == ASSETS.len(),
        "incomplete pinned asset manifest"
    );
    if checksums
        .iter()
        .all(|(name, digest)| matches(&destination.join(name), digest))
    {
        // Upgrade an older record or repair a damaged one after verifying all assets.
        let record = destination.join("installation.json");
        if record.exists() {
            let expected = installation_record(model)?;
            if fs::read(&record)? != expected {
                let mut replacement = tempfile::NamedTempFile::new_in(&destination)?;
                replacement.write_all(&expected)?;
                replacement.as_file().sync_all()?;
                replacement.persist(&record)?;
                #[cfg(unix)]
                File::open(&destination)?.sync_all()?;
            }
        }
        eprintln!("Verified {} is already installed.", model.name());
        println!("{}", destination.display());
        return Ok(());
    }
    let mut sources = vec![destination.clone()];
    if let Some(source) = source {
        sources.push(source.to_owned());
    }
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .context("set HOME to locate model caches")?;
    let cache = location("XDG_CACHE_HOME", home.join(".cache"));
    let hf = location("HF_HOME", cache.join("huggingface"));
    let hub = location("HF_HUB_CACHE", hf.join("hub"));
    sources.push(
        hub.join(format!("models--minishlab--{}", model.name()))
            .join("snapshots")
            .join(revision),
    );
    sources.push(
        location("XDG_CONFIG_HOME", home.join(".config"))
            .join("sem/models")
            .join(model.name()),
    );
    let mut client: Option<reqwest::blocking::Client> = None;
    let stage = stage_assets(&parent, &sources, &checksums, |name, target| {
        if client.is_none() {
            client = Some(download_client()?);
        }
        let client = client.as_ref().expect("initialized download client");
        let url = format!(
            "https://huggingface.co/minishlab/{}/resolve/{revision}/{name}",
            model.name()
        );
        download(client, &url, target, name, pinned_size(model, name))
    })?;
    fs::write(
        stage.path().join("installation.json"),
        installation_record(model)?,
    )?;
    File::open(stage.path().join("installation.json"))?.sync_all()?;
    #[cfg(unix)]
    File::open(stage.path())?.sync_all()?;
    publish(stage, &destination)?;
    #[cfg(unix)]
    File::open(&parent)?.sync_all()?;
    println!("{}", destination.display());
    Ok(())
}

fn installation_record(model: ModelKind) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&serde_json::json!({
        "model": model.name(), "revision": model.revision(),
    }))?)
}

fn stage_assets(
    parent: &Path,
    sources: &[PathBuf],
    checksums: &[(&str, &str)],
    mut download: impl FnMut(&str, &Path) -> Result<()>,
) -> Result<tempfile::TempDir> {
    let stage = tempfile::Builder::new()
        .prefix(".semlar-install-")
        .tempdir_in(parent)?;
    for &(name, digest) in checksums {
        let target = stage.path().join(name);
        if let Some(local) = sources
            .iter()
            .map(|dir| dir.join(name))
            .find(|path| matches(path, digest))
        {
            eprintln!("Reusing {}", local.display());
            fs::copy(&local, &target).with_context(|| format!("copying {}", local.display()))?;
        } else {
            download(name, &target)?;
        }
        ensure!(
            matches(&target, digest),
            "SHA-256 mismatch for {name}; previous installation preserved"
        );
        File::open(&target)?.sync_all()?;
    }
    Ok(stage)
}

fn validate_destination(destination: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(destination) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "installation directory must be a regular directory: {}",
        destination.display()
    );
    for entry in fs::read_dir(destination)? {
        let entry = entry?;
        let name = entry.file_name();
        ensure!(
            ASSETS.iter().any(|asset| name == *asset) || name == "installation.json",
            "{} contains unrelated files; choose a dedicated model directory with --directory",
            destination.display()
        );
        ensure!(
            entry.file_type()?.is_file(),
            "model assets must be regular files: {}",
            entry.path().display()
        );
    }
    Ok(())
}

fn publish(stage: tempfile::TempDir, destination: &Path) -> Result<()> {
    if !destination.exists() {
        fs::rename(stage.path(), destination).context("publishing verified model installation")?;
        // Nothing at the old name belongs to us after a successful rename.
        let _ = stage.keep();
        return Ok(());
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        rustix::fs::renameat_with(
            rustix::fs::CWD,
            stage.path(),
            rustix::fs::CWD,
            destination,
            rustix::fs::RenameFlags::EXCHANGE,
        )
        .context(
            "atomically replacing model installation; previous installation preserved on failure",
        )?;
        // After EXCHANGE this path holds the *old* installation. Never let
        // TempDir recursively delete files added by a non-installer writer.
        let displaced = stage.keep();
        if let Err(error) = retire_installation(&displaced) {
            eprintln!(
                "New model installed; preserved previous files at {}: {error:#}",
                displaced.display()
            );
        }
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    anyhow::bail!(
        "atomic replacement of existing models requires macOS or Linux; choose a new --directory"
    )
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn retire_installation(directory: &Path) -> Result<()> {
    validate_destination(directory)?;
    crate::search_model::remove_bundle(
        directory,
        [ASSETS[0], ASSETS[1], ASSETS[2], "installation.json"],
    )
}

fn location(name: &str, fallback: PathBuf) -> PathBuf {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or(fallback)
}

fn hex_digest(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn matches(path: &Path, expected: &str) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut hasher = Sha256::new();
    let mut buffer = [0; 1024 * 128];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => hasher.update(&buffer[..count]),
            Err(_) => return false,
        }
    }
    hex_digest(&hasher.finalize()) == expected
}

fn download_client() -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(1800))
        .build()?)
}

fn download(
    client: &reqwest::blocking::Client,
    url: &str,
    target: &Path,
    name: &str,
    size: u64,
) -> Result<()> {
    eprintln!("Fetching {name}");
    for attempt in 0..3 {
        match download_once(client, url, target, name, size) {
            Ok(()) => return Ok(()),
            Err(error) if attempt < 2 => eprintln!("Retrying {name}: {error:#}"),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("downloading {name}; previous installation preserved")
                });
            }
        }
    }
    unreachable!()
}

fn download_once(
    client: &reqwest::blocking::Client,
    url: &str,
    target: &Path,
    name: &str,
    size: u64,
) -> Result<()> {
    ensure!(url.starts_with("https://"), "model downloads require HTTPS");
    let response = client.get(url).send()?.error_for_status()?;
    let total = response.content_length();
    ensure!(
        total.is_none_or(|total| total == size),
        "unexpected download size for {name}"
    );
    let mut file = File::create(target)?;
    receive_download(response, &mut file, size, name)?;
    file.sync_all()?;
    Ok(())
}

fn receive_download(
    mut response: impl Read,
    file: &mut impl Write,
    size: u64,
    name: &str,
) -> Result<()> {
    let mut buffer = [0; 128 * 1024];
    let mut received = 0u64;
    let mut last = Instant::now();
    let terminal = io::stderr().is_terminal();
    loop {
        let count = response.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        received += count as u64;
        ensure!(received <= size, "download exceeds pinned size for {name}");
        file.write_all(&buffer[..count])?;
        if terminal && last.elapsed() >= Duration::from_millis(100) {
            eprint!("\r{name}  {:.1} MiB", received as f64 / 1_048_576.0);
            eprint!(" / {:.1} MiB", size as f64 / 1_048_576.0);
            io::stderr().flush()?;
            last = Instant::now();
        }
    }
    if terminal {
        eprintln!(
            "\r{name}  {:.1} MiB downloaded",
            received as f64 / 1_048_576.0
        );
    }
    ensure!(received == size, "incomplete download of {name}");
    Ok(())
}

impl ModelKind {
    pub(crate) fn revision(self) -> &'static str {
        match self {
            Self::Base => "1e5a03f8eeb2c98b928fbbd846f22f816360919f",
            Self::Code => "e9d2a44ca6a05ac6685f3b23709ea57eb7352d5b",
            Self::Retrieval => "6fc8051fab2a1e0ee76689cf08c853792ac285e7",
        }
    }
}

// Sizes are pinned to the SHA-256 manifests, including tokenizer and config assets.
fn pinned_size(model: ModelKind, name: &str) -> u64 {
    match (model, name) {
        (ModelKind::Base | ModelKind::Retrieval, "config.json") => 202,
        (ModelKind::Base | ModelKind::Retrieval, "tokenizer.json") => 1_493_150,
        (ModelKind::Base | ModelKind::Retrieval, "model.safetensors") => 129_210_456,
        (ModelKind::Code, "config.json") => 59,
        (ModelKind::Code, "tokenizer.json") => 1_024_340,
        (ModelKind::Code, "model.safetensors") => 32_490_072,
        _ => unreachable!("asset outside pinned manifest"),
    }
}

fn pinned_manifest(model: ModelKind) -> &'static str {
    match model {
        ModelKind::Base => include_str!("../../../scripts/checksums/potion-base-32M.sha256"),
        ModelKind::Code => include_str!("../../../scripts/checksums/potion-code-16M-v2.sha256"),
        ModelKind::Retrieval => {
            include_str!("../../../scripts/checksums/potion-retrieval-32M.sha256")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streamed_downloads_obey_the_pinned_size() {
        let mut target = Vec::new();
        assert!(receive_download(&b"four"[..], &mut target, 3, "test").is_err());
        assert!(target.is_empty());
        assert!(receive_download(&b"two"[..], &mut target, 4, "test").is_err());
        target.clear();
        receive_download(&b"four"[..], &mut target, 4, "test").unwrap();
        assert_eq!(target, b"four");
    }

    #[cfg(unix)]
    #[test]
    fn installer_rejects_a_symlink_destination_before_reuse() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        fs::create_dir(&source).unwrap();
        let destination = temp.path().join("destination");
        std::os::unix::fs::symlink(&source, &destination).unwrap();
        let error = install_inner(ModelKind::Base, None, Some(&destination)).unwrap_err();
        assert!(error.to_string().contains("regular directory"));
        assert!(source.is_dir());
    }

    #[test]
    #[ignore = "requires the pinned base model"]
    fn refused_reinstall_preserves_a_usable_model() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let destination = temp.path().join("model");
        fs::create_dir(&destination)?;
        let source = crate::search_model_dir(crate::MODEL)?;
        for name in ASSETS {
            if fs::hard_link(source.join(name), destination.join(name)).is_err() {
                fs::copy(source.join(name), destination.join(name))?;
            }
        }
        fs::write(destination.join("keep.txt"), "user file")?;
        let error = install_inner(ModelKind::Base, None, Some(&destination)).unwrap_err();
        assert!(error.to_string().contains("unrelated files"));
        let model = crate::SearchModel::load(crate::MODEL, &destination)?;
        assert_eq!(model.embed("still usable")?.len(), crate::DIM);
        assert_eq!(
            fs::read_to_string(destination.join("keep.txt"))?,
            "user file"
        );
        Ok(())
    }

    #[test]
    fn downloads_require_https_before_opening_a_target() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("asset");
        // Application startup installs the TLS provider used by the installer.
        let _app = crate::configure()
            .replace_env(laravel::config::Env::default())
            .create();
        let client = download_client().unwrap();
        assert!(download_once(&client, "http://127.0.0.1/asset", &target, "asset", 1).is_err());
        assert!(!target.exists());
    }

    fn digests(values: &[&[u8]; 3]) -> Vec<String> {
        values
            .iter()
            .map(|value| hex_digest(&Sha256::digest(value)))
            .collect()
    }

    fn write_bundle(directory: &Path, values: &[&[u8]; 3]) {
        fs::create_dir_all(directory).unwrap();
        for (name, value) in ASSETS.iter().zip(values) {
            fs::write(directory.join(name), value).unwrap();
        }
    }

    fn assert_bundle(directory: &Path, values: &[&[u8]; 3]) {
        for (name, value) in ASSETS.iter().zip(values) {
            assert_eq!(fs::read(directory.join(name)).unwrap(), *value);
        }
    }

    #[test]
    fn failed_checksum_preserves_previous_complete_bundle() {
        let temp = tempfile::tempdir().unwrap();
        let destination = temp.path().join("model");
        let previous: [&[u8]; 3] = [b"old config", b"old tokenizer", b"old weights"];
        let replacement: [&[u8]; 3] = [b"new config", b"new tokenizer", b"new weights"];
        write_bundle(&destination, &previous);
        let hashes = digests(&replacement);
        let checksums: Vec<_> = ASSETS
            .iter()
            .zip(&hashes)
            .map(|(&name, hash)| (name, hash.as_str()))
            .collect();
        let result = stage_assets(temp.path(), &[], &checksums, |name, target| {
            let index = ASSETS.iter().position(|asset| *asset == name).unwrap();
            fs::write(
                target,
                if index == 2 {
                    b"corrupt".as_slice()
                } else {
                    replacement[index]
                },
            )?;
            Ok(())
        });
        assert!(result.unwrap_err().to_string().contains("SHA-256 mismatch"));
        assert_bundle(&destination, &previous);
    }

    #[test]
    fn interrupted_download_preserves_previous_complete_bundle() {
        let temp = tempfile::tempdir().unwrap();
        let destination = temp.path().join("model");
        let previous: [&[u8]; 3] = [b"old config", b"old tokenizer", b"old weights"];
        let replacement: [&[u8]; 3] = [b"new config", b"new tokenizer", b"new weights"];
        write_bundle(&destination, &previous);
        let hashes = digests(&replacement);
        let checksums: Vec<_> = ASSETS
            .iter()
            .zip(&hashes)
            .map(|(&name, hash)| (name, hash.as_str()))
            .collect();
        let result = stage_assets(temp.path(), &[], &checksums, |name, target| {
            let index = ASSETS.iter().position(|asset| *asset == name).unwrap();
            if index == 2 {
                fs::write(target, b"partial")?;
                anyhow::bail!("connection interrupted");
            }
            fs::write(target, replacement[index])?;
            Ok(())
        });
        assert!(result.unwrap_err().to_string().contains("interrupted"));
        assert_bundle(&destination, &previous);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn verified_local_bundle_replaces_previous_bundle_atomically() {
        let temp = tempfile::tempdir().unwrap();
        let destination = temp.path().join("model");
        let source = temp.path().join("source");
        let previous: [&[u8]; 3] = [b"old config", b"old tokenizer", b"old weights"];
        let replacement: [&[u8]; 3] = [b"new config", b"new tokenizer", b"new weights"];
        write_bundle(&destination, &previous);
        write_bundle(&source, &replacement);
        let hashes = digests(&replacement);
        let checksums: Vec<_> = ASSETS
            .iter()
            .zip(&hashes)
            .map(|(&name, hash)| (name, hash.as_str()))
            .collect();
        let stage = stage_assets(temp.path(), &[source], &checksums, |_, _| {
            panic!("verified local files must avoid downloads")
        })
        .unwrap();
        let displaced = stage.path().to_owned();
        publish(stage, &destination).unwrap();
        assert_bundle(&destination, &replacement);
        assert!(!displaced.exists());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn audit_exchange_preserves_files_added_during_staging() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let destination = parent.path().join("model");
        fs::create_dir(&destination)?;
        validate_destination(&destination)?;
        let stage = tempfile::tempdir_in(parent.path())?;
        let displaced = stage.path().to_owned();
        fs::write(stage.path().join("config.json"), b"new")?;
        fs::write(destination.join("notes.txt"), b"keep")?;
        publish(stage, &destination)?;
        assert_eq!(fs::read(destination.join("config.json"))?, b"new");
        assert_eq!(fs::read(displaced.join("notes.txt"))?, b"keep");
        Ok(())
    }
}
