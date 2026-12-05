use super::*;
use serde::{Deserialize, Serialize};
use std::io::Write;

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
    safe_id(id)?;
    ensure!(
        registry_dir()?.join(format!("{id}.json")).is_file(),
        "unsupported embedding model {id:?}"
    );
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
    let root = registry_dir()?;
    let asset_root = root.join("assets");
    fs::create_dir_all(&asset_root)?;
    let reusable = registered_model(id).ok().filter(|existing| {
        existing.asset_digest == asset_digest
            && existing.directory.starts_with(&root)
            && registry_assets_match(&existing.directory, &asset_digest)
    });
    let directory = if let Some(existing) = reusable {
        existing.directory
    } else {
        let stage = tempfile::Builder::new()
            .prefix(&format!("{asset_digest}-"))
            .tempdir_in(&asset_root)?;
        for (name, bytes) in ASSETS.iter().zip(&assets) {
            let mut file = fs::File::create(stage.path().join(name))?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        // Damaged generations are replaced by a fresh immutable generation.
        // Readers holding the previous manifest keep their original asset set.
        stage.keep()
    };
    let metadata = RegisteredModel {
        id: id.to_owned(),
        dimensions: model.dim(),
        token_limit: model.max_length(),
        identity,
        query_prefix: query_prefix.to_owned(),
        document_prefix: document_prefix.to_owned(),
        asset_digest,
        directory: directory.strip_prefix(&root)?.to_owned(),
    };
    let mut manifest = tempfile::NamedTempFile::new_in(&root)?;
    serde_json::to_writer_pretty(&mut manifest, &metadata)?;
    manifest.as_file().sync_all()?;
    manifest.persist(root.join(format!("{id}.json")))?;
    Ok(metadata)
}

fn registry_assets_match(directory: &Path, expected: &str) -> bool {
    read_assets(directory).is_ok_and(|assets| digest_assets(&assets) == expected)
}

pub(super) fn read_assets(directory: &Path) -> Result<[Vec<u8>; 3]> {
    Ok([
        fs::read(directory.join(ASSETS[0]))
            .with_context(|| format!("reading {}", directory.join(ASSETS[0]).display()))?,
        fs::read(directory.join(ASSETS[1]))
            .with_context(|| format!("reading {}", directory.join(ASSETS[1]).display()))?,
        fs::read(directory.join(ASSETS[2]))
            .with_context(|| format!("reading {}", directory.join(ASSETS[2]).display()))?,
    ])
}
