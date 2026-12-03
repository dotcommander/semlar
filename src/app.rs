use laravel::{Application, foundation::ApplicationBuilder};

use crate::{config::ModelSettings, routes, services::Encoder};

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_migrations(laravel::db::migrations!("database/migrations"))
        .with_commands(|commands, _| {
            // Laravel implements no-argument startup with its built-in serve command.
            // Keep that default and retire the explicit spelling in the public CLI.
            if std::env::args_os().nth(1).is_some() {
                commands.add::<crate::console::RetiredServe>();
            }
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
                let encoder = laravel::resolve::<Encoder>().await?;
                encoder.indexed_name()?;
                let vectors = encoder.embed(texts).await?;
                Ok(vectors.into_iter().map(Into::into).collect())
            });
        })
        .with_middleware(|middleware, config| {
            // The default deployment is a loopback service. Retain Laravel's host
            // policy when an operator configures an external application URL.
            if config.app.url == "http://localhost" {
                middleware.trust_hosts(["localhost", "127.0.0.1", "[::1]"]);
            }
        })
        .with_routing(|routing, _| {
            routing.routes(routes::health_route).api(routes::api);
        })
}
