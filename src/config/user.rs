//! Persistent Semlar settings, independent of the checkout's environment files.
use anyhow::{Context, Result, bail, ensure};
use laravel::config::Env;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io::Write, path::PathBuf};

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    database_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    server_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    server_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_scope: Option<String>,
}

pub(crate) fn path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("SEMLAR_CONFIG") {
        return Ok(path.into());
    }
    let directory = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(directory) if !directory.is_empty() => PathBuf::from(directory),
        _ => PathBuf::from(
            std::env::var_os("HOME")
                .context("HOME or XDG_CONFIG_HOME is required for Semlar configuration")?,
        )
        .join(".config"),
    };
    Ok(directory.join("semlar/config.toml"))
}

fn load() -> Result<Settings> {
    let path = path()?;
    let contents = match fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Settings::default());
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("reading Semlar configuration {}", path.display()));
        }
    };
    // TOML errors may contain source lines with credentials.
    let settings: Settings = toml::from_str(&contents)
        .map_err(|_| anyhow::anyhow!("invalid Semlar configuration at {}", path.display()))?;
    if let Some(scope) = &settings.default_scope {
        validate_scope(scope)?;
    }
    Ok(settings)
}

const KEYS: [(&str, &str, Option<&str>, Option<&str>); 6] = [
    (
        "database_url",
        "SEMLAR_DATABASE_URL",
        Some("DATABASE_URL"),
        None,
    ),
    ("model", "SEMLAR_MODEL", None, Some(crate::MODEL)),
    ("model_dir", "SEMLAR_MODEL_DIR", None, None),
    (
        "server_host",
        "SEMLAR_SERVER_HOST",
        Some("SERVER_HOST"),
        Some("127.0.0.1"),
    ),
    (
        "server_port",
        "SEMLAR_SERVER_PORT",
        Some("SERVER_PORT"),
        Some("8000"),
    ),
    ("default_scope", "SEMLAR_SCOPE", None, Some("nearest")),
];

#[derive(Serialize)]
pub(crate) struct EffectiveValue {
    pub value: Option<String>,
    pub source: &'static str,
}

fn effective(settings: &Settings) -> BTreeMap<String, EffectiveValue> {
    let configured = BTreeMap::from([
        ("database_url", settings.database_url.clone()),
        ("model", settings.model.clone()),
        ("model_dir", settings.model_dir.clone()),
        ("server_host", settings.server_host.clone()),
        (
            "server_port",
            settings.server_port.map(|port| port.to_string()),
        ),
        ("default_scope", settings.default_scope.clone()),
    ]);
    KEYS.into_iter()
        .map(|(key, env, legacy, default)| {
            let value = if let Ok(value) = std::env::var(env) {
                EffectiveValue {
                    value: Some(value),
                    source: "env",
                }
            } else if let Some(value) = legacy.and_then(|key| std::env::var(key).ok()) {
                EffectiveValue {
                    value: Some(value),
                    source: "env",
                }
            } else if let Some(value) = configured[key].clone() {
                EffectiveValue {
                    value: Some(value),
                    source: "config",
                }
            } else {
                EffectiveValue {
                    value: default.map(str::to_owned),
                    source: "default",
                }
            };
            (key.to_owned(), value)
        })
        .collect()
}

pub(crate) fn environment() -> Env {
    match try_environment() {
        Ok(env) => env,
        Err(error) => {
            // Use the framework's startup error path so malformed user settings
            // fail before any database, model, or server work starts.
            let env = Env::from_iter([("SEMLAR_CONFIGURATION", error.to_string())]);
            env.get::<ConfigurationError>("SEMLAR_CONFIGURATION");
            env
        }
    }
}

struct ConfigurationError;

impl std::str::FromStr for ConfigurationError {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        Err(value.to_owned())
    }
}

fn try_environment() -> Result<Env> {
    let effective = effective(&load()?);
    let mut vars: BTreeMap<String, String> = std::env::vars().collect();
    for (key, env, legacy, _) in KEYS {
        if let Some(value) = &effective[key].value {
            vars.insert(legacy.unwrap_or(env).to_owned(), value.clone());
        }
    }
    Ok(Env::from_iter(vars))
}

pub(crate) fn default_scope() -> Result<String> {
    let scope = effective(&load()?)["default_scope"]
        .value
        .clone()
        .unwrap_or_else(|| "nearest".into());
    validate_scope(&scope)?;
    Ok(scope)
}

fn validate_scope(value: &str) -> Result<()> {
    ensure!(
        matches!(value, "nearest" | "all"),
        "default_scope must be nearest or all"
    );
    Ok(())
}

fn decode_parameter(key: &str) -> String {
    let mut bytes = key.bytes();
    let mut decoded = Vec::new();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let digits = [
                bytes.next().unwrap_or_default(),
                bytes.next().unwrap_or_default(),
            ];
            if let Ok(digits) = std::str::from_utf8(&digits)
                && let Ok(byte) = u8::from_str_radix(digits, 16)
            {
                decoded.push(byte);
                continue;
            }
        }
        decoded.push(byte);
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn mask_database_url(value: &str) -> String {
    if validate_database_url(value).is_err() {
        return "***".into();
    }
    let Some((scheme, rest)) = value.split_once("://") else {
        return "***".into();
    };
    let (address, query) = rest
        .split_once('?')
        .map_or((rest, None), |(address, query)| (address, Some(query)));
    let (authority, path) = address
        .split_once('/')
        .map_or((address, None), |(authority, path)| (authority, Some(path)));
    let authority = if let Some((userinfo, host)) = authority.rsplit_once('@') {
        let username = userinfo
            .split_once(':')
            .map_or(userinfo, |(username, _)| username);
        format!("{username}:***@{host}")
    } else {
        authority.to_owned()
    };
    let mut masked = format!("{scheme}://{authority}");
    if let Some(path) = path {
        masked.push('/');
        masked.push_str(path);
    }
    if let Some(query) = query {
        let query = query
            .split('&')
            .map(|part| {
                if let Some((key, _)) = part.split_once('=')
                    && matches!(
                        decode_parameter(key).to_ascii_lowercase().as_str(),
                        "password" | "passfile" | "sslpassword"
                    )
                {
                    return format!("{key}=***");
                }
                part.to_owned()
            })
            .collect::<Vec<_>>()
            .join("&");
        masked.push('?');
        masked.push_str(&query);
    }
    masked
}

fn validate_database_url(value: &str) -> Result<()> {
    const MESSAGE: &str = "database_url must be an unambiguous PostgreSQL URL with reserved characters percent-encoded";
    ensure!(
        value.starts_with("postgres://") || value.starts_with("postgresql://"),
        "database_url must be a PostgreSQL URL"
    );
    ensure!(
        !value
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
            && !value.contains(['\\', '#']),
        MESSAGE
    );
    let bytes = value.as_bytes();
    for (position, byte) in bytes.iter().enumerate() {
        if *byte == b'%' {
            ensure!(
                bytes.get(position + 1).is_some_and(u8::is_ascii_hexdigit)
                    && bytes.get(position + 2).is_some_and(u8::is_ascii_hexdigit),
                MESSAGE
            );
        }
    }
    let rest = value.split_once("://").unwrap().1;
    let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, suffix) = rest.split_at(authority_end);
    ensure!(
        authority.matches('@').count() <= 1 && !suffix.contains('@'),
        MESSAGE
    );
    reqwest::Url::parse(value).map_err(|_| anyhow::anyhow!(MESSAGE))?;
    Ok(())
}

pub(crate) fn show() -> Result<BTreeMap<String, EffectiveValue>> {
    let mut values = effective(&load()?);
    if let Some(value) = &mut values.get_mut("database_url").unwrap().value {
        *value = mask_database_url(value);
    }
    Ok(values)
}

pub(crate) fn update(key: &str, value: Option<&str>) -> Result<()> {
    let path = std::path::absolute(path()?)?;
    let parent = path
        .parent()
        .context("configuration path requires a parent directory")?;
    let mut directories = fs::DirBuilder::new();
    directories.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directories.mode(0o700);
    }
    directories.create(parent)?;
    let mut lock_options = fs::OpenOptions::new();
    lock_options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        lock_options.mode(0o600);
    }
    let mut lock_name = path
        .file_name()
        .context("configuration path requires a filename")?
        .to_os_string();
    lock_name.push(".lock");
    let lock = lock_options.open(parent.join(lock_name))?;
    lock.lock()?;
    let mut settings = load()?;
    match key {
        "database_url" => {
            if let Some(value) = value {
                validate_database_url(value)?;
            }
            settings.database_url = value.map(str::to_owned);
        }
        "model" => {
            if let Some(value) = value {
                crate::search_model::validate_embedding_id(value)?;
            }
            settings.model = value.map(str::to_owned);
        }
        "model_dir" => settings.model_dir = value.map(str::to_owned),
        "server_host" => settings.server_host = value.map(str::to_owned),
        "server_port" => {
            settings.server_port = value
                .map(str::parse::<u16>)
                .transpose()
                .context("server_port must be an integer between 0 and 65535")?
        }
        "default_scope" => {
            if let Some(value) = value {
                validate_scope(value)?;
            }
            settings.default_scope = value.map(str::to_owned);
        }
        _ => bail!("unknown configuration key {key}"),
    }
    if let Some(value) = value {
        ensure!(
            !value.is_empty() && !value.contains('\0'),
            "configuration values must be nonempty and contain no NUL bytes"
        );
    }
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    temporary.write_all(toml::to_string_pretty(&settings)?.as_bytes())?;
    temporary.as_file().sync_all()?;
    temporary.persist(&path).map_err(|error| error.error)?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
