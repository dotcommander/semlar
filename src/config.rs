use laravel::config::{
    self, Env, Section,
    search::{EngineConfig, Search},
};

#[derive(Debug, Clone, Section)]
pub(crate) struct ModelSettings {
    #[env("SEMLAR_MODEL", default = "potion-base-32M")]
    pub name: String,
    #[env("SEMLAR_MODEL_DIR")]
    pub directory: Option<String>,
}

// Vector writes must participate in the same PostgreSQL transaction as the source rows.
#[config::section]
fn search(_env: &Env) -> Search {
    Search {
        engine: EngineConfig::custom(crate::search_engine::DRIVER).into(),
        ..Search::default()
    }
}
