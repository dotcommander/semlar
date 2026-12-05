use laravel::{Application, foundation::ApplicationBuilder};

use crate::{config::ModelSettings, routes, services::Encoder};

laravel::db::migrations!(fn migrations = "database/migrations");

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .replace_env(crate::config::user::environment())
        .with_migrations(migrations())
        .with_commands(|commands, _| {
            commands.add::<crate::console::model::Model>();
            commands.add::<crate::console::config::Config>();
            commands.add::<crate::console::watch::Watch>();
            commands.add::<crate::console::model::Serve>();
        })
        .with_services(|app| {
            app.singleton(async |container| {
                Encoder::new(container.config().section::<ModelSettings>())
            });
            app.search()
                .extend(crate::search_engine::DRIVER, async |_, _| {
                    Ok(crate::search_engine::PassageEngine)
                });
            app.search().embed_with(|texts| async move {
                if let Some(vectors) = crate::services::prepared_query(&texts) {
                    return Ok(vectors.into_iter().map(Into::into).collect());
                }
                let encoder = laravel::resolve::<Encoder>().await?;
                encoder.indexed_name()?;
                let vectors = encoder.embed(texts).await?;
                Ok(vectors.into_iter().map(Into::into).collect())
            });
        })
        .with_middleware(|middleware, config| {
            use laravel::http::middleware::{ConvertEmptyStringsToNull, TrimStrings};
            // Directory names are literal, and an empty directory is invalid.
            middleware.replace(TrimStrings::except(["dir"]));
            middleware.replace(ConvertEmptyStringsToNull::except(["dir"]));
            // The default deployment is a loopback service. Retain Laravel's host
            // policy when an operator configures an external application URL.
            if config.app.url == "http://localhost" {
                middleware.trust_hosts(["localhost", "127.0.0.1", "[::1]"]);
            }
        })
        .with_routing(|routing, _| {
            routing.routes(routes::root).api(routes::api);
        })
}
