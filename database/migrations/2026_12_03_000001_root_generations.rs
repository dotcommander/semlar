use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    for sql in [
        "CREATE SEQUENCE root_generations",
        "ALTER TABLE roots ADD COLUMN generation TEXT NOT NULL DEFAULT '', ADD COLUMN model_identity TEXT NOT NULL DEFAULT '', ADD COLUMN chunker_version TEXT NOT NULL DEFAULT '', ADD COLUMN notes_only BOOLEAN NOT NULL DEFAULT false",
        "ALTER TABLE files ADD COLUMN source_sha256 TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE base_passages ADD COLUMN start_byte BIGINT, ADD COLUMN end_byte BIGINT",
        "ALTER TABLE code_passages ADD COLUMN start_byte BIGINT, ADD COLUMN end_byte BIGINT",
    ] {
        tx.query(sql).statement().await?;
    }
    Ok(())
}
