use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    for sql in [
        "ALTER TABLE base_passages ALTER COLUMN embedding SET STORAGE PLAIN",
        "ALTER TABLE code_passages ALTER COLUMN embedding SET STORAGE PLAIN",
        // A self-assignment can keep the old external TOAST pointer. The float
        // array round trip rebuilds the vector without text conversion,
        // normalization, or changing any component's binary representation.
        // pgvector stores an inline vector in 8 + 4 * dimensions bytes.
        // External/compressed values have a smaller stored size. Leave existing
        // inline tuples in place to avoid unnecessary writes on upgrades.
        "UPDATE base_passages SET embedding=embedding::real[]::vector WHERE embedding IS NOT NULL AND pg_column_size(embedding) < 8 + 4 * vector_dims(embedding)",
        "UPDATE code_passages SET embedding=embedding::real[]::vector WHERE embedding IS NOT NULL AND pg_column_size(embedding) < 8 + 4 * vector_dims(embedding)",
    ] {
        tx.query(sql).statement().await?;
    }
    Ok(())
}
