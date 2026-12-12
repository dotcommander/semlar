use super::*;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

pub const ASSETS: [&str; 3] = ["tokenizer.json", "config.json", "model.safetensors"];

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RegisteredModel {
    pub id: String,
    pub dimensions: usize,
    pub token_limit: Option<usize>,
    pub identity: String,
    pub query_prefix: String,
    pub document_prefix: String,
    pub asset_digest: String,
    pub directory: PathBuf,
}

fn registry_dir() -> Result<PathBuf> {
    Ok(default_model_dir()?
        .parent()
        .context("model directory has no parent")?
        .join(".registered"))
}

fn safe_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
            && id != "."
            && id != "..",
        "model ID must contain 1-128 ASCII letters, numbers, dots, underscores or hyphens"
    );
    Ok(())
}

pub fn validate_embedding_id(id: &str) -> Result<()> {
    if ModelKind::parse(id).is_ok() {
        return Ok(());
    }
    // Path existence alone accepts case aliases on a case-insensitive volume.
    registered_model(id).with_context(|| format!("unsupported embedding model {id:?}"))?;
    Ok(())
}

pub fn registered_model(id: &str) -> Result<RegisteredModel> {
    safe_id(id)?;
    let path = registry_dir()?.join(format!("{id}.json"));
    let mut metadata: RegisteredModel = serde_json::from_slice(
        &fs::read(&path).with_context(|| format!("reading {}", path.display()))?,
    )?;
    ensure!(metadata.id == id, "registered model ID mismatch");
    if metadata.directory.is_relative() {
        metadata.directory = registry_dir()?.join(&metadata.directory);
    }
    Ok(metadata)
}

pub fn registered_models() -> Result<Vec<RegisteredModel>> {
    let root = registry_dir()?;
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut models = Vec::new();
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            if let Some(id) = path.file_stem().and_then(|id| id.to_str()) {
                if let Ok(model) = registered_model(id) {
                    models.push(model);
                }
            }
        }
    }
    models.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(models)
}

pub fn embedding_model_dir(id: &str) -> Result<PathBuf> {
    let directory = if ModelKind::parse(id).is_ok() {
        search_model_dir(id)?
    } else {
        registered_model(id)?.directory
    };
    // Resolve a published symlink only once so each load reads one asset set.
    Ok(directory.canonicalize().unwrap_or(directory))
}

pub(super) fn digest_assets(assets: &[Vec<u8>; 3]) -> String {
    let mut digest = blake3::Hasher::new();
    for asset in assets {
        digest.update(&(asset.len() as u64).to_le_bytes());
        digest.update(asset);
    }
    digest.finalize().to_hex().to_string()
}

pub(super) fn custom_identity(id: &str, asset_digest: &str, query: &str, document: &str) -> String {
    let mut digest = blake3::Hasher::new();
    for value in [asset_digest, query, document] {
        digest.update(&(value.len() as u64).to_le_bytes());
        digest.update(value.as_bytes());
    }
    format!("{id}/native-role-v1/{}", digest.finalize().to_hex())
}

pub fn register_model(
    id: &str,
    source: &Path,
    query_prefix: &str,
    document_prefix: &str,
) -> Result<RegisteredModel> {
    safe_id(id)?;
    ensure!(
        ModelKind::parse(id).is_err() && id != "text-embedding-3-small",
        "model ID {id:?} is reserved"
    );
    let assets = read_assets(source)?;
    let model = StaticModel::from_bytes(&assets[0], &assets[2], &assets[1], None)?;
    ensure!(model.dim() > 0, "model must produce at least one dimension");
    ensure!(
        model.max_length() != Some(0),
        "model max_length must be positive or null"
    );
    // Exercise the tokenizer and pooling during registration, before publication.
    let (sample, _, _) =
        model.encode_counted("registration validation", None, model.max_length(), false)?;
    ensure!(
        sample.iter().all(|value| value.is_finite()),
        "model produced nonfinite values"
    );
    let asset_digest = digest_assets(&assets);
    let identity = custom_identity(id, &asset_digest, query_prefix, document_prefix);
    let metadata = RegisteredModel {
        id: id.to_owned(),
        dimensions: model.dim(),
        token_limit: model.max_length(),
        identity,
        query_prefix: query_prefix.to_owned(),
        document_prefix: document_prefix.to_owned(),
        asset_digest,
        directory: PathBuf::new(),
    };
    publish_registration(&registry_dir()?, metadata, &assets)
}

fn publish_registration(
    root: &Path,
    mut metadata: RegisteredModel,
    assets: &[Vec<u8>; 3],
) -> Result<RegisteredModel> {
    let asset_root = root.join("assets");
    fs::create_dir_all(&asset_root)?;
    ensure!(
        asset_root.symlink_metadata()?.is_dir(),
        "expected a registry assets directory"
    );
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(".register.lock"))?;
    lock.lock()?;
    // Preserve the spelling of existing IDs, including legacy mixed-case IDs.
    let filename = format!("{}.json", metadata.id);
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if let Some(name) = entry.file_name().to_str() {
            ensure!(
                name == filename || !name.eq_ignore_ascii_case(&filename),
                "model ID {} conflicts with existing registration {name}",
                metadata.id
            );
        }
    }
    let manifest_path = root.join(filename);
    let previous = match fs::read(&manifest_path) {
        Ok(bytes) => serde_json::from_slice::<RegisteredModel>(&bytes).ok(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let previous = previous.filter(|old| old.id == metadata.id && owned_generation(old));
    let mut staged = None;
    if let Some(old) = &previous
        && old.asset_digest == metadata.asset_digest
        && registry_assets_match(&root.join(&old.directory), &metadata.asset_digest)
    {
        metadata.directory = old.directory.clone();
    } else {
        let stage = tempfile::Builder::new()
            .prefix(&format!("{}-", metadata.asset_digest))
            .tempdir_in(&asset_root)?;
        for (name, bytes) in ASSETS.iter().zip(assets) {
            let mut file = fs::File::create(stage.path().join(name))?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        #[cfg(unix)]
        {
            fs::File::open(stage.path())?.sync_all()?;
            fs::File::open(&asset_root)?.sync_all()?;
        }
        metadata.directory = stage.path().strip_prefix(root)?.to_owned();
        staged = Some(stage);
    }
    let mut manifest = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer_pretty(&mut manifest, &metadata)?;
    manifest.as_file().sync_all()?;
    manifest.persist(manifest_path)?;
    // Failure before persist drops only the unpublished bundle. Once the
    // manifest is visible, even a directory sync failure must leave it usable.
    if let Some(stage) = staged {
        let _ = stage.keep();
    }
    #[cfg(unix)]
    fs::File::open(root)?.sync_all()?;
    if let Some(old) = previous
        && old.directory != metadata.directory
        && let Err(e) = retire_generation(root, &old.directory)
    {
        eprintln!(
            "Registered {}; retained previous assets at {}: {e:#}",
            metadata.id,
            root.join(old.directory).display()
        );
    }
    Ok(metadata)
}

// Only directories allocated by the registry are eligible for reclamation.
// Never delete a legacy external directory or follow a manifest traversal.
fn owned_generation(model: &RegisteredModel) -> bool {
    model.directory.parent() == Some(Path::new("assets"))
        && model.asset_digest.len() == 64
        && model.asset_digest.bytes().all(|b| b.is_ascii_hexdigit())
        && model
            .directory
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|name| name.starts_with(&format!("{}-", model.asset_digest)))
}

fn retire_generation(root: &Path, relative: &Path) -> Result<()> {
    let dir = root.join(relative);
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            let model: RegisteredModel = serde_json::from_slice(&fs::read(path)?)?;
            if root.join(model.directory) == dir {
                return Ok(());
            }
        }
    }
    remove_bundle(&dir, ASSETS)
}

/// Unlink only files owned by the publisher. A late unrelated entry prevents
/// the final non-recursive rmdir; it must never turn into recursive cleanup.
pub(crate) fn remove_bundle<const N: usize>(dir: &Path, names: [&str; N]) -> Result<()> {
    #[cfg(unix)]
    let held = {
        use rustix::fs::{Mode, OFlags, open};
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        fs::File::from(open(dir, flags, Mode::empty())?)
    };
    #[cfg(not(unix))]
    ensure!(
        dir.symlink_metadata()?.is_dir(),
        "expected an asset directory"
    );
    for name in names {
        #[cfg(unix)]
        let result = rustix::fs::unlinkat(&held, name, rustix::fs::AtFlags::empty())
            .map_err(std::io::Error::from);
        #[cfg(not(unix))]
        let result = fs::remove_file(dir.join(name));
        match result {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            other => other?,
        }
    }
    fs::remove_dir(dir)?;
    Ok(())
}

fn registry_assets_match(directory: &Path, expected: &str) -> bool {
    read_assets(directory).is_ok_and(|assets| digest_assets(&assets) == expected)
}

// Resolve the directory only once. An installer exchange cannot redirect a
// later open to a different generation. Unlinked open assets remain readable.
#[cfg(unix)]
fn open_asset(directory: &fs::File, name: &str) -> std::io::Result<fs::File> {
    use rustix::fs::{Mode, OFlags, openat};
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK;
    Ok(fs::File::from(openat(
        directory,
        name,
        flags,
        Mode::empty(),
    )?))
}

pub(crate) fn read_assets(directory: &Path) -> Result<[Vec<u8>; 3]> {
    #[cfg(unix)]
    let held = {
        use rustix::fs::{Mode, OFlags, open};
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        fs::File::from(
            open(directory, flags, Mode::empty())
                .with_context(|| format!("opening {}", directory.display()))?,
        )
    };
    let open = |name: &str| -> Result<fs::File> {
        #[cfg(unix)]
        let file = open_asset(&held, name);
        #[cfg(not(unix))]
        let file = fs::File::open(directory.join(name));
        let file = file.with_context(|| format!("opening {}", directory.join(name).display()))?;
        ensure!(
            file.metadata()?.is_file(),
            "expected a regular model asset: {name}"
        );
        Ok(file)
    };
    let mut files = [open(ASSETS[0])?, open(ASSETS[1])?, open(ASSETS[2])?];
    let mut assets = [Vec::new(), Vec::new(), Vec::new()];
    for (file, bytes) in files.iter_mut().zip(&mut assets) {
        file.read_to_end(bytes)?;
    }
    Ok(assets)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn publish(root: &Path, id: &str, byte: u8) -> Result<RegisteredModel> {
        let assets = [vec![byte], vec![byte], vec![byte]];
        let asset_digest = digest_assets(&assets);
        let model = RegisteredModel {
            id: id.into(),
            dimensions: 1,
            token_limit: None,
            identity: custom_identity(id, &asset_digest, "", ""),
            query_prefix: String::new(),
            document_prefix: String::new(),
            asset_digest,
            directory: PathBuf::new(),
        };
        publish_registration(root, model, &assets)
    }

    #[test]
    fn audit_registration_preserves_spelling_and_reclaims_only_unreferenced_assets() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let first = publish(root, "Mixed", 1)?;
        let old = root.join(&first.directory);
        assert!(publish(root, "mixed", 2).is_err());
        assert_eq!(publish(root, "Mixed", 1)?.directory, first.directory);
        let mut reader = fs::File::open(old.join(ASSETS[0]))?;
        let next = publish(root, "Mixed", 2)?;
        assert!(!old.exists());
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes)?;
        assert_eq!(bytes, [1]);
        assert_eq!(read_assets(&root.join(&next.directory))?[0], [2]);
        let mut shared = next.clone();
        shared.id = "other".into();
        fs::write(root.join("other.json"), serde_json::to_vec(&shared)?)?;
        publish(root, "Mixed", 3)?;
        assert!(root.join(shared.directory).exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn audit_pinned_directory_cannot_mix_replacement_assets() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("model");
        fs::create_dir(&dir)?;
        for name in ASSETS {
            fs::write(dir.join(name), b"old")?;
        }
        let held = fs::File::open(&dir)?;
        let mut first = open_asset(&held, ASSETS[0])?;
        fs::rename(&dir, tmp.path().join("old"))?;
        fs::create_dir(&dir)?;
        for name in ASSETS {
            fs::write(dir.join(name), b"new")?;
        }
        let mut bytes = Vec::new();
        first.read_to_end(&mut bytes)?;
        open_asset(&held, ASSETS[1])?.read_to_end(&mut bytes)?;
        open_asset(&held, ASSETS[2])?.read_to_end(&mut bytes)?;
        assert_eq!(bytes, b"oldoldold");
        assert_eq!(read_assets(&dir)?[0], b"new");
        Ok(())
    }
}
