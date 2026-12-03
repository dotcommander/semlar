use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.query("ALTER TABLE roots ADD COLUMN include_ignored BOOLEAN NOT NULL DEFAULT false")
        .statement()
        .await?;
    Ok(())
}
