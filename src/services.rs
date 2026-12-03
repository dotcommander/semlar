use std::{path::PathBuf, sync::Arc};
use tokio::sync::OnceCell;

use crate::{SearchModel, config::ModelSettings, search_model::ModelKind, search_model_dir};

/// One configured model per app. Exact evidence queries need only its name.
pub(crate) struct Encoder {
    kind: ModelKind,
    directory: Option<PathBuf>,
    loaded: OnceCell<Arc<SearchModel>>,
}

impl Encoder {
    pub fn new(settings: &ModelSettings) -> laravel::Result<Self> {
        Ok(Self {
            kind: ModelKind::parse(&settings.name)?,
            directory: settings.directory.as_ref().map(PathBuf::from),
            loaded: OnceCell::new(),
        })
    }

    pub fn name(&self) -> &'static str {
        self.kind.name()
    }

    pub fn dimensions(&self) -> usize {
        self.kind.dimensions()
    }

    pub fn indexed_name(&self) -> laravel::Result<&'static str> {
        if self.kind == ModelKind::Retrieval {
            laravel::abort!(
                422,
                "potion-retrieval-32M supports /api/embed and /api/chunk. For indexed search select potion-base-32M or potion-code-16M-v2."
            );
        }
        Ok(self.name())
    }

    pub async fn load_indexed(&self) -> laravel::Result<Arc<SearchModel>> {
        self.indexed_name()?;
        self.load().await
    }

    pub(crate) async fn load(&self) -> laravel::Result<Arc<SearchModel>> {
        let model = self
            .loaded
            .get_or_try_init(|| async {
                let name = self.name();
                let directory = match self.directory.clone() {
                    Some(path) => path,
                    None => search_model_dir(name)?,
                };
                let model =
                    tokio::task::spawn_blocking(move || SearchModel::load(name, &directory))
                        .await??;
                Ok::<_, laravel::Error>(Arc::new(model))
            })
            .await?;
        Ok(model.clone())
    }

    pub async fn embed(&self, texts: Vec<String>) -> laravel::Result<Vec<Vec<f32>>> {
        let model = self.load().await?;
        Ok(tokio::task::spawn_blocking(move || model.embed_batch(&texts)).await??)
    }
}
