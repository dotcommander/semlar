use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    for sql in [
        "DROP TABLE IF EXISTS gemma_passages_terms",
        "DROP TABLE IF EXISTS gemma_passages_lengths",
        "DROP TABLE IF EXISTS gemma_passages",
        "DROP FUNCTION IF EXISTS gemma_passages_sync_terms()",
    ] {
        tx.query(sql).statement().await?;
    }
    Ok(())
}
