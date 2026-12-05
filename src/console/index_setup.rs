//! Prerequisites and next commands for the indexed-search entry point.
use std::collections::BTreeSet;

use anyhow::Context;
use laravel::{Result, db};

pub(super) async fn prepare_database(migrations: &db::Migrations, interaction: bool) -> Result<()> {
    if let Err(error) = prepare(migrations, interaction).await {
        eprintln!("Search immediately with: semlar ask 'When do retries stop?'");
        return Err(error);
    }
    Ok(())
}

async fn prepare(migrations: &db::Migrations, interaction: bool) -> Result<()> {
    let connection = db::default_connection().map_err(|_| {
        anyhow::anyhow!("Configure PostgreSQL with `export DATABASE_URL='postgresql://localhost/semlar'`. Create the database explicitly with `createdb semlar`.")
    })?;
    let status = connection
        .query("SELECT current_database() AS database, coalesce(inet_server_addr()::text, 'local socket') AS host, current_setting('port') AS port, EXISTS(SELECT 1 FROM pg_available_extensions WHERE name='vector') AS available")
        .use_write_connection()
        .select_one()
        .await
        .map_err(|_| anyhow::anyhow!("{}", connection_remedy(&connection)))?
        .context("PostgreSQL returned no setup status")?;
    let database: String = status.try_get("database")?;
    let host: String = status.try_get("host")?;
    let port: String = status.try_get("port")?;
    crate::require!(
        status.try_get::<bool>("available")?,
        "pgvector is missing on {host}:{port} for database {database}. Install pgvector for this PostgreSQL server, then run `semlar migrate --force`."
    );

    let migrator = db::Migrator {
        connection,
        migrations,
    };
    let ran: BTreeSet<_> = migrator
        .ran()
        .await?
        .into_iter()
        .map(|row| row.name)
        .collect();
    let pending = migrations
        .by_name()
        .into_keys()
        .find(|name| !ran.contains(*name));
    if let Some(pending) = pending {
        eprintln!("Pending migration {pending} on {host}:{port}, database {database}.");
        crate::require!(
            super::model::confirm("Apply pending migrations?", interaction)?,
            "Apply pending migrations with `semlar migrate --force`, then rerun `semlar index .`."
        );
        migrator
            .migrate(|name| eprintln!("Migrating {name}..."))
            .await?;
        let ran: BTreeSet<_> = migrator
            .ran()
            .await?
            .into_iter()
            .map(|row| row.name)
            .collect();
        crate::require!(
            migrations
                .by_name()
                .into_keys()
                .all(|name| ran.contains(name)),
            "Migrations remain pending. Run `semlar migrate --force`, then rerun `semlar index .`."
        );
    }
    let enabled = migrator
        .connection
        .query("SELECT EXISTS(SELECT 1 FROM pg_extension WHERE extname='vector') AS enabled")
        .use_write_connection()
        .select_one()
        .await?
        .context("PostgreSQL returned no extension status")?
        .try_get::<bool>("enabled")?;
    crate::require!(
        enabled,
        "pgvector is available but is not enabled in database {database}. Run `semlar migrate --force` with a role allowed to create the extension, or ask a database administrator to run `CREATE EXTENSION vector`. Then rerun `semlar index .`."
    );
    Ok(())
}

fn connection_remedy(connection: &db::AnyConnection) -> String {
    use db::sqlx::postgres::PgConnectOptions;
    use laravel::config::database::{Host, Source};

    let configuration = connection.configuration();
    let writer = configuration
        .write
        .as_ref()
        .and_then(|endpoint| endpoint.hosts.first());
    let options = match writer {
        Some(Host::Url(url)) => url.parse::<PgConnectOptions>().ok(),
        _ => match &configuration.source {
            Source::Url(url) => url.parse::<PgConnectOptions>().ok(),
            Source::Postgres(options) => Some(options.clone()),
            _ => None,
        },
    };
    match options {
        Some(options) => {
            let host = match writer {
                Some(Host::Address(address)) => address.as_str(),
                _ => options.get_host(),
            };
            let host = options
                .get_socket()
                .and_then(|path| path.to_str())
                .unwrap_or(host);
            let port = options.get_port();
            let database = options.get_database().unwrap_or(options.get_username());
            let quoted_db = database.replace('\'', "'\\''");
            let quoted_host = host.replace('\'', "'\\''");
            format!(
                "Cannot connect to PostgreSQL at {host}:{port}, database {database}. Check the server and connection settings. If the database is missing, run `createdb --host '{quoted_host}' --port {port} -- '{quoted_db}'`."
            )
        }
        None => format!(
            "Cannot connect to PostgreSQL connection {}. Check DATABASE_URL and DB_WRITE_URL, then rerun `semlar index .`.",
            connection.name()
        ),
    }
}

pub(super) fn print_searches(paths: &[String]) {
    for root in paths {
        let quoted = format!("'{}'", root.replace('\'', "'\\''"));
        println!(
            "\nSearch this checkout\n  cd {quoted} && semlar ask 'When do retries stop?'\n\nSearch from elsewhere\n  semlar search 'What does this project do?' --root {quoted} --mode semantic --limit 1"
        );
    }
}
