use std::{path::PathBuf, sync::Arc};
use tokio::sync::OnceCell;

use crate::{SearchModel, config::ModelSettings, search_model, search_model_dir};

/// One configured model per app. Exact evidence queries need only its name.
pub(crate) struct Encoder {
    name: String,
    directory: Option<PathBuf>,
    loaded: OnceCell<Arc<SearchModel>>,
}

impl Encoder {
    pub fn new(settings: &ModelSettings) -> laravel::Result<Self> {
        search_model::check_name(&settings.name)?;
        Ok(Self {
            name: settings.name.clone(),
            directory: settings.directory.as_ref().map(PathBuf::from),
            loaded: OnceCell::new(),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub async fn load(&self) -> laravel::Result<Arc<SearchModel>> {
        let model = self
            .loaded
            .get_or_try_init(|| async {
                let name = self.name.clone();
                let directory = match self.directory.clone() {
                    Some(path) => path,
                    None => search_model_dir(&name)?,
                };
                let model =
                    tokio::task::spawn_blocking(move || SearchModel::load(&name, &directory))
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
