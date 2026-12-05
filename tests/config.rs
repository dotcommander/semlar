use anyhow::Result;
use std::{
    fs,
    process::{Command, Output},
};

fn command(directory: &std::path::Path, config: &std::path::Path, args: &[&str]) -> Result<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_semlar"))
        .current_dir(directory)
        .env_clear()
        .env("HOME", directory)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("SEMLAR_CONFIG", config)
        .args(args)
        .output()?)
}

#[test]
fn persists_masks_and_ignores_checkout_dotenv() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let config = root.join("settings/config.toml");
    fs::write(
        root.join(".env"),
        "DATABASE_URL=postgresql://wrong:wrong@localhost/application\nSEMLAR_MODEL=broken\nSERVER_PORT=garbage\n",
    )?;
    let output = command(
        root,
        &config,
        &[
            "config",
            "set",
            "database_url",
            "postgresql://me:secret@localhost/semlar",
        ],
    )?;
    assert!(output.status.success(), "{output:?}");
    let output = command(root, &config, &["config", "show", "--json"])?;
    assert!(output.status.success(), "{output:?}");
    let values: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(values["database_url"]["source"], "config");
    assert_eq!(
        values["database_url"]["value"],
        "postgresql://me:***@localhost/semlar"
    );
    assert_eq!(values["model"]["value"], "potion-base-32M");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("secret"));
    let output = Command::new(env!("CARGO_BIN_EXE_semlar"))
        .current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("SEMLAR_CONFIG", &config)
        .env("DATABASE_URL", "postgresql://legacy/db")
        .env("SEMLAR_DATABASE_URL", "postgresql://namespaced/db")
        .args(["config", "show", "--json"])
        .output()?;
    assert!(output.status.success(), "{output:?}");
    let values: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        values["database_url"]["value"],
        "postgresql://namespaced/db"
    );
    assert_eq!(values["database_url"]["source"], "env");
    let output = command(root, &config, &["config", "unset", "database_url"])?;
    assert!(output.status.success(), "{output:?}");
    assert!(!fs::read_to_string(&config)?.contains("database_url"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&config)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(config.parent().unwrap())?.permissions().mode() & 0o777,
            0o700
        );
    }
    Ok(())
}

#[test]
fn invalid_values_leave_configuration_intact() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let config = temp.path().join("settings/config.toml");
    let output = command(
        temp.path(),
        &config,
        &["config", "set", "default_scope", "all"],
    )?;
    assert!(output.status.success(), "{output:?}");
    let original = fs::read(&config)?;
    for (key, value) in [
        ("default_scope", "bad"),
        ("server_port", "70000"),
        ("model", "missing"),
        ("no_key", "x"),
    ] {
        let output = command(temp.path(), &config, &["config", "set", key, value])?;
        assert!(!output.status.success(), "{output:?}");
        assert_eq!(fs::read(&config)?, original);
    }
    Ok(())
}

#[test]
fn query_passwords_are_masked_and_malformed_config_is_a_startup_error() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let config = temp.path().join("settings.toml");
    let output = command(
        temp.path(),
        &config,
        &[
            "config",
            "set",
            "database_url",
            "postgresql://localhost?%70assword=hidden&host=/tmp",
        ],
    )?;
    assert!(output.status.success(), "{output:?}");
    let output = command(temp.path(), &config, &["config", "show", "--json"])?;
    assert!(output.status.success(), "{output:?}");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("hidden"));
    fs::write(&config, "database_url = [this is not valid toml secret]\n")?;
    let output = command(temp.path(), &config, &["config", "show", "--json"])?;
    assert!(!output.status.success());
    let text = String::from_utf8([output.stdout, output.stderr].concat())?;
    assert!(text.contains("invalid Semlar configuration"), "{text}");
    assert!(!text.contains("panicked"), "{text}");
    assert!(!text.contains("secret"), "{text}");
    Ok(())
}

#[test]
fn concurrent_updates_preserve_both_settings() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let config = temp.path().join("settings/config.toml");
    let mut first = Command::new(env!("CARGO_BIN_EXE_semlar"))
        .current_dir(temp.path())
        .env_clear()
        .env("HOME", temp.path())
        .env("SEMLAR_CONFIG", &config)
        .args(["config", "set", "default_scope", "all"])
        .spawn()?;
    let mut second = Command::new(env!("CARGO_BIN_EXE_semlar"))
        .current_dir(temp.path())
        .env_clear()
        .env("HOME", temp.path())
        .env("SEMLAR_CONFIG", &config)
        .args(["config", "set", "server_port", "9000"])
        .spawn()?;
    assert!(first.wait()?.success());
    assert!(second.wait()?.success());
    let output = command(temp.path(), &config, &["config", "show", "--json"])?;
    assert!(output.status.success(), "{output:?}");
    let values: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(values["default_scope"]["value"], "all");
    assert_eq!(values["server_port"]["value"], "9000");
    Ok(())
}

#[test]
fn ambiguous_database_urls_are_rejected_and_fully_masked() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let config = temp.path().join("settings.toml");
    let invalid = [
        "postgresql://me:credential@other@localhost/db",
        "postgresql://me:first@credential/suffix@localhost/db",
        "postgresql://me:credential/part@localhost/db",
        "postgresql://me:credential?part@localhost/db",
        "postgresql://me:credential#part@localhost/db",
        "postgresql://me:credential%xx@localhost/db",
        "postgresql://me:credential\\part@localhost/db",
        "postgresql://me:credential part@localhost/db",
    ];
    for value in invalid {
        let output = command(
            temp.path(),
            &config,
            &["config", "set", "database_url", value],
        )?;
        assert!(!output.status.success(), "{value}: {output:?}");
        assert!(!String::from_utf8_lossy(&output.stderr).contains("credential"));
        for json in [false, true] {
            let args = if json {
                vec!["config", "show", "--json"]
            } else {
                vec!["config", "show"]
            };
            for from_environment in [false, true] {
                fs::write(
                    &config,
                    format!("database_url = {}\n", serde_json::to_string(value)?),
                )?;
                let mut process = Command::new(env!("CARGO_BIN_EXE_semlar"));
                process
                    .env_clear()
                    .env("HOME", temp.path())
                    .env("SEMLAR_CONFIG", &config)
                    .args(&args);
                if from_environment {
                    fs::write(&config, "")?;
                    process.env("SEMLAR_DATABASE_URL", value);
                }
                let output = process.output()?;
                assert!(output.status.success(), "{output:?}");
                let text = String::from_utf8(output.stdout)?;
                if json {
                    let settings: serde_json::Value = serde_json::from_str(&text)?;
                    assert_eq!(settings["database_url"]["value"], "***");
                } else {
                    assert!(
                        text.lines()
                            .any(|line| line.starts_with("database_url = *** (")),
                        "{text}"
                    );
                }
                assert!(!text.contains("credential"), "{text}");
            }
        }
        fs::remove_file(&config)?;
    }
    Ok(())
}

#[test]
fn encoded_database_credentials_remain_valid_and_redacted() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let config = temp.path().join("settings.toml");
    let value = "postgresql://me:encoded%40credential@localhost:5432/db?%70assword=query-secret&ssl%70assword=tls-secret&%70assfile=file-secret&application_name=semlar";
    let output = command(
        temp.path(),
        &config,
        &["config", "set", "database_url", value],
    )?;
    assert!(output.status.success(), "{output:?}");
    for args in [vec!["config", "show"], vec!["config", "show", "--json"]] {
        let output = command(temp.path(), &config, &args)?;
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout)?;
        for secret in ["encoded", "query-secret", "tls-secret", "file-secret"] {
            assert!(!text.contains(secret), "{text}");
        }
        assert!(text.contains("application_name=semlar"), "{text}");
    }
    Ok(())
}
