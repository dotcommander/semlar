use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::sync::watch;

tokio::task_local! {
    static PREPARED_QUERY: (String, Vec<f32>);
}

/// Reuse the query prepared before opening the ranking snapshot.
pub(crate) fn prepared_query(texts: &[String]) -> Option<Vec<Vec<f32>>> {
    PREPARED_QUERY
        .try_with(|(query, vector)| {
            (texts.len() == 1 && texts[0] == *query).then(|| vec![vector.clone()])
        })
        .ok()
        .flatten()
}

pub(crate) async fn with_prepared_query<T>(
    prepared: Option<(String, Vec<f32>)>,
    future: impl std::future::Future<Output = T>,
) -> T {
    match prepared {
        Some(prepared) => PREPARED_QUERY.scope(prepared, future).await,
        None => future.await,
    }
}

use crate::{
    IndexedModel, SearchModel,
    config::ModelSettings,
    search_model::{self, ModelKind},
};

type LoadResult<T> = Result<Arc<T>, String>;

// Each request subscribes to the same result, even if the initiating request
// disconnects. Keep a failed result for health until the next request retries.
struct Load<T> {
    generation: Option<String>,
    result: watch::Receiver<Option<LoadResult<T>>>,
}

impl<T: Send + Sync + 'static> Load<T> {
    fn state(&self) -> &'static str {
        match self.result.borrow().as_ref() {
            Some(Ok(_)) => "ready",
            Some(Err(_)) => "failed",
            None if self.result.has_changed().is_err() => "failed",
            None => "loading",
        }
    }

    fn start(
        generation: Option<String>,
        load: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
    ) -> Self {
        let (sender, result) = watch::channel(None);
        tokio::spawn(async move {
            let loaded = tokio::task::spawn_blocking(load)
                .await
                .map_err(anyhow::Error::from)
                .and_then(|model| model)
                .map(Arc::new)
                .map_err(|error| format!("{error:#}"));
            sender.send_replace(Some(loaded));
        });
        Self { generation, result }
    }
}

#[derive(serde::Deserialize)]
struct Installation {
    model: String,
    revision: String,
}

fn installed_candidate(name: &str, dir: &Path) -> bool {
    if let Ok(kind) = ModelKind::parse(name) {
        // Earlier installers published just the three assets. New installs
        // also identify the pinned revision at this location.
        match fs::read(dir.join("installation.json")) {
            Ok(bytes) => {
                if !serde_json::from_slice::<Installation>(&bytes)
                    .is_ok_and(|record| record.model == name && record.revision == kind.revision())
                {
                    return false;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    ["tokenizer.json", "config.json", "model.safetensors"]
        .iter()
        .all(|asset| dir.join(asset).is_file())
}

pub(crate) struct Encoder {
    name: String,
    directory: Option<PathBuf>,
    loaded: Mutex<HashMap<String, Load<SearchModel>>>,
}

impl Encoder {
    pub fn new(settings: &ModelSettings) -> laravel::Result<Self> {
        Ok(Self {
            name: settings.name.clone(),
            directory: settings.directory.as_ref().map(PathBuf::from),
            loaded: Mutex::default(),
        })
    }

    pub(crate) fn directory(&self) -> Option<&Path> {
        self.directory.as_deref()
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub(crate) async fn installed_names(&self) -> anyhow::Result<Vec<String>> {
        let selected = self.name.clone();
        let directory = self.directory.clone();
        tokio::task::spawn_blocking(move || {
            let mut names: Vec<_> = ModelKind::ALL
                .iter()
                .map(|kind| kind.name().to_owned())
                .collect();
            names.extend(
                search_model::registered_models()?
                    .into_iter()
                    .map(|model| model.id),
            );
            names.retain(|name| {
                let dir = if *name == selected && directory.is_some() {
                    Ok(directory.clone().unwrap())
                } else {
                    search_model::embedding_model_dir(name)
                };
                dir.is_ok_and(|dir| installed_candidate(name, &dir))
            });
            Ok(names)
        })
        .await?
    }

    pub(crate) async fn embedding_name(&self, requested: Option<&str>) -> anyhow::Result<String> {
        let name = requested.unwrap_or(self.name()).to_owned();
        tokio::task::spawn_blocking(move || {
            search_model::validate_embedding_id(&name)?;
            Ok(name)
        })
        .await?
    }

    pub async fn dimensions(&self) -> Option<usize> {
        self.model_dimensions(self.name()).await
    }

    pub async fn model_dimensions(&self, name: &str) -> Option<usize> {
        if let Some(dimensions) = builtin_dimensions(name) {
            return Some(dimensions);
        }
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || {
            search_model::registered_model(&name)
                .map(|model| model.dimensions)
                .ok()
        })
        .await
        .ok()
        .flatten()
    }

    pub(crate) async fn load_state(&self) -> &'static str {
        let name = self.name.clone();
        let generation = match tokio::task::spawn_blocking(move || model_generation(&name)).await {
            Ok(Ok(generation)) => generation,
            Err(_) => return "failed",
            Ok(Err(_)) => return "failed",
        };
        self.loaded
            .lock()
            .unwrap()
            .get(self.name())
            .filter(|slot| slot.generation == generation)
            .map_or("unloaded", Load::state)
    }

    pub fn indexed_name(&self) -> laravel::Result<&'static str> {
        match IndexedModel::parse(self.name()) {
            Ok(kind) => Ok(kind.name()),
            _ => laravel::abort!(
                422,
                format!(
                    "{} supports /api/embed, /api/rank and /api/chunk. For indexed search select potion-base-32M or potion-code-16M-v2.",
                    self.name()
                )
            ),
        }
    }

    pub async fn load_indexed(&self) -> laravel::Result<Arc<SearchModel>> {
        self.indexed_name()?;
        self.load().await
    }

    pub(crate) async fn ready(&self) -> laravel::Result<Arc<SearchModel>> {
        self.load().await
    }

    pub(crate) async fn load(&self) -> laravel::Result<Arc<SearchModel>> {
        self.load_named(self.name()).await
    }

    pub(crate) async fn load_named(&self, name: &str) -> laravel::Result<Arc<SearchModel>> {
        // Re-registration invalidates only this ID. A request already holding the
        // old receiver can finish against its immutable generation.
        let selected = name.to_owned();
        let override_dir = (name == self.name)
            .then(|| self.directory.clone())
            .flatten();
        let (generation, dir) = tokio::task::spawn_blocking(move || {
            let metadata = if builtin_dimensions(&selected).is_some() {
                None
            } else {
                Some(search_model::registered_model(&selected)?)
            };
            let generation = metadata.as_ref().map(|model| model.identity.clone());
            let dir = match override_dir {
                Some(dir) => dir,
                None => match metadata {
                    Some(model) => model.directory,
                    None => search_model::search_model_dir(&selected)?,
                },
            };
            let dir = dir.canonicalize().unwrap_or(dir);
            Ok::<_, anyhow::Error>((generation, dir))
        })
        .await??;
        let mut result = {
            let mut cache = self.loaded.lock().unwrap();
            if !cache
                .get(name)
                .is_some_and(|slot| slot.generation == generation && slot.state() != "failed")
            {
                let selected = name.to_owned();
                let expected = generation.clone();
                let slot = Load::start(generation, move || {
                    eprintln!("Loading embedding model {selected}");
                    let model = SearchModel::load_embedding(&selected, &dir)?;
                    validate_generation(
                        &selected,
                        expected.as_deref(),
                        model.identity(),
                        model_generation(&selected)?.as_deref(),
                    )?;
                    Ok(model)
                });
                cache.insert(name.to_owned(), slot);
            }
            cache[name].result.clone()
        };
        let completed = result
            .wait_for(Option::is_some)
            .await
            .map_err(|_| anyhow::anyhow!("model loader stopped for {name}"))?;
        completed
            .as_ref()
            .unwrap()
            .clone()
            .map_err(|message| anyhow::anyhow!(message).into())
    }

    pub async fn embed(&self, texts: Vec<String>) -> laravel::Result<Vec<Vec<f32>>> {
        let model = self.load_indexed().await?;
        Ok(tokio::task::spawn_blocking(move || model.embed_batch(&texts)).await??)
    }
}

pub(crate) fn builtin_dimensions(name: &str) -> Option<usize> {
    IndexedModel::parse(name)
        .map(IndexedModel::dimensions)
        .or_else(|_| ModelKind::parse(name).map(ModelKind::dimensions))
        .ok()
}

fn model_generation(name: &str) -> anyhow::Result<Option<String>> {
    if builtin_dimensions(name).is_some() {
        Ok(None)
    } else {
        Ok(Some(search_model::registered_model(name)?.identity))
    }
}

fn validate_generation(
    name: &str,
    expected: Option<&str>,
    loaded: &str,
    current: Option<&str>,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        expected.is_none_or(|identity| identity == loaded && Some(identity) == current),
        "registration changed while loading {name}; retry the request"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancelled_waiter_keeps_the_original_load() {
        let (release, finish) = std::sync::mpsc::channel();
        let slot = Load::start(None, move || {
            finish.recv()?;
            Ok(42)
        });
        let mut cancelled = slot.result.clone();
        let waiter = tokio::spawn(async move {
            let _ = cancelled.changed().await;
        });
        waiter.abort();
        release.send(()).unwrap();
        let mut second = slot.result.clone();
        let result = second.wait_for(Option::is_some).await.unwrap();
        assert_eq!(**result.as_ref().unwrap().as_ref().unwrap(), 42);
        assert_eq!(slot.state(), "ready");
    }

    #[tokio::test]
    async fn shared_load_rejects_changed_registration_and_next_generation_can_load() {
        let (release, finish) = std::sync::mpsc::channel();
        let slot = Load::start(Some("original".into()), move || {
            let current: String = finish.recv()?;
            validate_generation("custom", Some("original"), "original", Some(&current))?;
            Ok(42)
        });
        let mut first = slot.result.clone();
        let mut second = slot.result.clone();
        release.send("replacement".into()).unwrap();
        for waiter in [&mut first, &mut second] {
            let loaded = waiter.wait_for(Option::is_some).await.unwrap();
            assert!(
                loaded
                    .as_ref()
                    .unwrap()
                    .as_ref()
                    .unwrap_err()
                    .contains("registration changed")
            );
        }
        let next = Load::start(Some("replacement".into()), || {
            validate_generation(
                "custom",
                Some("replacement"),
                "replacement",
                Some("replacement"),
            )?;
            Ok(43)
        });
        let mut result = next.result.clone();
        let loaded = result.wait_for(Option::is_some).await.unwrap();
        assert_eq!(**loaded.as_ref().unwrap().as_ref().unwrap(), 43);
    }

    #[tokio::test]
    async fn prepared_query_is_scoped_and_requires_the_exact_single_input() {
        let first = with_prepared_query(Some(("first".into(), vec![1.0])), async {
            tokio::task::yield_now().await;
            assert!(prepared_query(&["different".into()]).is_none());
            assert!(prepared_query(&["first".into(), "first".into()]).is_none());
            prepared_query(&["first".into()])
        });
        let second = with_prepared_query(Some(("second".into(), vec![2.0])), async {
            tokio::task::yield_now().await;
            prepared_query(&["second".into()])
        });
        let (first, second) = tokio::join!(first, second);
        assert_eq!(first, Some(vec![vec![1.0]]));
        assert_eq!(second, Some(vec![vec![2.0]]));
        assert!(prepared_query(&["first".into()]).is_none());
    }
}
