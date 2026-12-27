use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.query("DROP TABLE IF EXISTS passage_calls")
        .statement()
        .await?;
    Ok(())
}
