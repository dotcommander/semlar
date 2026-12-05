//! Ask one question using the current checkout's index or its local source files.
use super::rg_search;
use crate::{Ranking, SearchIndex, SearchOptions, services::Encoder};
use laravel::console::command;
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) struct Answer {
    pub path: PathBuf,
    pub start_line: usize,
    pub end_line: usize,
    pub text: String,
}

/// Ask a question in this checkout, before or after indexing it.
#[command("ask")]
async fn ask(question: Option<String>) -> laravel::Result<()> {
    let question = question.unwrap_or_default();
    let parsed = rg_search::question::Query::new(&question).map_err(|_| anyhow::anyhow!(
        "Provide a question with searchable terms, for example: semlar ask 'When do retries stop?'"
    ))?;
    let cwd = std::env::current_dir()?;
    let answer = match indexed_answer(&question, &cwd).await {
        Ok(Indexed::Completed(answer)) => answer,
        other => {
            if let Err(reason) = other {
                eprintln!("{reason}; using local search.");
            }
            rg_search::find_question(&question, &parsed).await?
        }
    };
    let mut out = io::stdout().lock();
    if let Some(hit) = answer {
        writeln!(
            out,
            "{}:{}-{}",
            hit.path.display(),
            hit.start_line,
            hit.end_line
        )?;
        out.write_all(hit.text.as_bytes())?;
    } else {
        writeln!(out, "No matches.")?;
    }
    Ok(())
}

enum Indexed {
    NoRoot,
    Completed(Option<Answer>),
}

async fn indexed_answer(question: &str, cwd: &Path) -> Result<Indexed, &'static str> {
    let manager = laravel::db::manager();
    if manager
        .configuration(&manager.default_connection_name())
        .is_err()
    {
        return Ok(Indexed::NoRoot);
    }
    let encoder = laravel::resolve::<Encoder>()
        .await
        .map_err(|_| "The selected model is unavailable")?;
    let model = encoder
        .indexed_name()
        .map_err(|_| "The selected model does not support indexing")?;
    let root = tokio::time::timeout(
        Duration::from_secs(1),
        crate::registered_root::nearest_ancestor(model, cwd),
    )
    .await
    .map_err(|_| "Indexed registry discovery timed out after one second")?
    .map_err(|_| "The indexed registry is unavailable")?;
    let Some(root) = root else {
        return Ok(Indexed::NoRoot);
    };
    encoder
        .load_indexed()
        .await
        .map_err(|_| "The indexed model could not load")?;
    let root_string = root.to_string_lossy();
    let result = SearchIndex::new(model)
        .map_err(|_| "The selected model does not support indexing")?
        .search_with_options(
            question,
            1,
            Ranking::Hybrid,
            SearchOptions {
                root: Some(&root_string),
                ..SearchOptions::default()
            },
        )
        .await
        .map_err(|_| "The indexed search is unavailable")?;
    Ok(Indexed::Completed(result.hits.into_iter().next().map(
        |hit| Answer {
            path: Path::new(&hit.root).join(&hit.path),
            start_line: hit.start_line,
            end_line: hit.end_line,
            text: hit.text,
        },
    )))
}
