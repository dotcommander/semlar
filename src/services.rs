use std::{path::PathBuf, sync::Arc};
use tokio::{sync::Mutex, task::JoinHandle};

use crate::{SearchModel, config::ModelSettings, search_model::ModelKind, search_model_dir};

/// Index operations use the configured model. Embedding requests can select a model independently.
pub(crate) struct Encoder {
    kind: ModelKind,
    directory: Option<PathBuf>,
    loaded: [Mutex<LoadState<SearchModel>>; 3],
}

enum LoadState<T> {
    Empty,
    Loading(JoinHandle<anyhow::Result<T>>),
    Ready(Arc<T>),
}

// The cache retains the handle if a caller drops its future while awaiting I/O.
async fn load_shared<T: Send + Sync + 'static>(
    cache: &Mutex<LoadState<T>>,
    load: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> laravel::Result<Arc<T>> {
    let mut state = cache.lock().await;
    if matches!(*state, LoadState::Empty) {
        *state = LoadState::Loading(tokio::task::spawn_blocking(load));
    }
    let task = match &mut *state {
        LoadState::Ready(model) => return Ok(model.clone()),
        LoadState::Loading(task) => task,
        LoadState::Empty => unreachable!("load was just started"),
    };
    let result = task.await;
    *state = LoadState::Empty;
    let model = Arc::new(result??);
    *state = LoadState::Ready(model.clone());
    Ok(model)
}

impl Encoder {
    pub fn new(settings: &ModelSettings) -> laravel::Result<Self> {
        Ok(Self {
            kind: ModelKind::parse(&settings.name)?,
            directory: settings.directory.as_ref().map(PathBuf::from),
            loaded: std::array::from_fn(|_| Mutex::new(LoadState::Empty)),
        })
    }

    pub(crate) fn directory(&self) -> Option<&std::path::Path> {
        self.directory.as_deref()
    }

    pub fn name(&self) -> &'static str {
        self.kind.name()
    }

    pub(crate) fn embedding_kind(&self, requested: Option<&str>) -> anyhow::Result<ModelKind> {
        requested
            .map(ModelKind::parse)
            .transpose()
            .map(|kind| kind.unwrap_or(self.kind))
    }

    pub fn dimensions(&self) -> usize {
        self.kind.dimensions()
    }

    pub fn indexed_name(&self) -> laravel::Result<&'static str> {
        if self.kind == ModelKind::Retrieval {
            laravel::abort!(
                422,
                "potion-retrieval-32M supports /api/embed, /api/rank and /api/chunk. For indexed search select potion-base-32M or potion-code-16M-v2."
            );
        }
        Ok(self.name())
    }

    pub async fn load_indexed(&self) -> laravel::Result<Arc<SearchModel>> {
        self.indexed_name()?;
        self.load().await
    }

    pub(crate) async fn load(&self) -> laravel::Result<Arc<SearchModel>> {
        self.load_kind(self.kind).await
    }

    pub(crate) async fn load_kind(&self, kind: ModelKind) -> laravel::Result<Arc<SearchModel>> {
        let name = kind.name();
        let directory = if kind == self.kind {
            self.directory.clone()
        } else {
            None
        };
        let index = match kind {
            ModelKind::Base => 0,
            ModelKind::Code => 1,
            ModelKind::Retrieval => 2,
        };
        load_shared(&self.loaded[index], move || {
            let directory = match directory {
                Some(path) => path,
                None => search_model_dir(name)?,
            };
            SearchModel::load(name, &directory)
        })
        .await
    }

    pub async fn embed(&self, texts: Vec<String>) -> laravel::Result<Vec<Vec<f32>>> {
        let model = self.load().await?;
        Ok(tokio::task::spawn_blocking(move || model.embed_batch(&texts)).await??)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn cancelled_waiter_keeps_the_original_load() {
        let cache = Arc::new(Mutex::new(LoadState::Empty));
        let (started, running) = oneshot::channel();
        let (release, finish) = std::sync::mpsc::channel();
        let first = tokio::spawn({
            let cache = cache.clone();
            async move {
                load_shared(&cache, move || {
                    started.send(()).unwrap();
                    finish.recv()?;
                    Ok(42)
                })
                .await
            }
        });
        running.await.unwrap();
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        let second = tokio::spawn({
            let cache = cache.clone();
            async move { load_shared(&cache, || panic!("second initialization")).await }
        });
        release.send(()).unwrap();
        let model = second.await.unwrap().unwrap();
        let cached = load_shared(&cache, || panic!("warm reload")).await.unwrap();
        assert_eq!(*model, 42);
        assert!(Arc::ptr_eq(&model, &cached));
    }

    #[tokio::test]
    async fn failed_load_can_be_retried() {
        let cache = Mutex::new(LoadState::Empty);
        assert!(
            load_shared(&cache, || anyhow::bail!("temporary failure"))
                .await
                .is_err()
        );
        assert_eq!(*load_shared(&cache, || Ok(42)).await.unwrap(), 42);
    }
}
