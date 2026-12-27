//! Laravel Search driver for Semlar's PostgreSQL passage tables.
use crate::ranked_search;
use anyhow::Context;
use laravel::{
    Result, db,
    db::sqlx::AssertSqlSafe,
    search::{Document, EMBEDDING_COLUMN, Engine, Hits, Index, Operator, Search},
};
use serde_json::Value;

pub(crate) const DRIVER: &str = "semlar-postgres";
pub(crate) struct PassageEngine;

fn passage_table(index: &Index) -> Result<&'static str> {
    match index.model {
        "BasePassage" => Ok(crate::IndexedModel::Base.table()),
        "CodePassage" => Ok(crate::IndexedModel::Code.table()),
        other => crate::fail!("unsupported searchable model {other}"),
    }
}

impl Engine for PassageEngine {
    async fn search(&self, index: &Index, request: &Search) -> Result<Hits> {
        let mut root = None;
        let mut kinds = None;
        for filter in &request.filters {
            match (filter.field.as_str(), filter.operator) {
                ("root", Operator::Eq) if root.is_none() => {
                    root = Some(filter.value.as_str().context("root must be a path")?);
                }
                ("kind", Operator::In) if kinds.is_none() => {
                    kinds = Some(serde_json::from_value::<Vec<String>>(filter.value.clone())?);
                }
                _ => crate::fail!("unsupported passage filter on {}", filter.field),
            }
        }
        ranked_search::ranked_ids(passage_table(index)?, request, root, kinds).await
    }

    async fn upsert(&self, index: &Index, documents: &[Document]) -> Result<()> {
        // Laravel supplies the same local embedder for queries and synchronized
        // documents. Store the whole sync batch in the active refresh transaction.
        let table = passage_table(index)?;
        let mut vectors = Vec::with_capacity(documents.len());
        for doc in documents {
            vectors.push((
                doc.key.as_i64().context("invalid passage key")?,
                doc.fields.get(EMBEDDING_COLUMN),
            ));
        }
        let sql = format!(
            "UPDATE {table} p SET embedding = (v.item ->> 1)::vector
                           FROM jsonb_array_elements($1) v(item)
                           WHERE p.id = (v.item ->> 0)::bigint"
        );
        db::default_connection()?
            .query(AssertSqlSafe(sql))
            .bind(serde_json::to_value(vectors)?)
            .update()
            .await?;
        Ok(())
    }

    async fn delete(&self, index: &Index, _keys: &[Value]) -> Result<()> {
        // Passage deletion removes postings through the database foreign keys.
        passage_table(index)?;
        Ok(())
    }

    async fn sync_index(&self, index: &Index) -> Result<()> {
        let table = format!("{}_terms", passage_table(index)?);
        let present = db::query!("SELECT to_regclass({table}) IS NOT NULL")
            .scalar::<bool>()
            .await?;
        require!(
            present == Some(true),
            "run semlar migrate before using search"
        );
        Ok(())
    }

    async fn flush(&self, _: &Index) -> Result<()> {
        crate::fail!(
            "passages and their search index are maintained together; use semlar index to refresh them"
        )
    }

    async fn delete_index(&self, _: &str) -> Result<bool> {
        crate::fail!("passage search tables are managed by database migrations")
    }
}
