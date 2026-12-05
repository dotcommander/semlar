use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    for sql in [
        "CREATE TABLE file_declarations (
            id BIGSERIAL PRIMARY KEY,
            model TEXT NOT NULL,
            path TEXT NOT NULL,
            root TEXT NOT NULL,
            name TEXT NOT NULL,
            kind TEXT NOT NULL,
            ordinal INTEGER NOT NULL CHECK (ordinal >= 0),
            start_byte BIGINT NOT NULL CHECK (start_byte >= 0),
            end_byte BIGINT NOT NULL CHECK (end_byte > start_byte),
            body_start_byte BIGINT,
            body_end_byte BIGINT,
            FOREIGN KEY(model,path) REFERENCES files(model,path) ON DELETE CASCADE,
            UNIQUE(model,path,ordinal),
            CHECK ((body_start_byte IS NULL AND body_end_byte IS NULL) OR
                   (body_start_byte >= start_byte AND body_end_byte <= end_byte AND
                    body_end_byte >= body_start_byte))
        )",
        "CREATE INDEX file_declarations_path ON file_declarations(model,path,start_byte)",
        "CREATE TABLE call_occurrences (
            id BIGSERIAL PRIMARY KEY,
            model TEXT NOT NULL,
            path TEXT NOT NULL,
            root TEXT NOT NULL,
            name TEXT NOT NULL,
            target TEXT NOT NULL,
            start_byte BIGINT NOT NULL CHECK (start_byte >= 0),
            end_byte BIGINT NOT NULL CHECK (end_byte > start_byte),
            declaration_id BIGINT REFERENCES file_declarations(id) ON DELETE SET NULL,
            FOREIGN KEY(model,path) REFERENCES files(model,path) ON DELETE CASCADE,
            UNIQUE(model,path,start_byte,end_byte)
        )",
        "CREATE INDEX call_occurrences_name ON call_occurrences USING hash(name)",
        "CREATE INDEX call_occurrences_target ON call_occurrences USING hash(target)",
        "CREATE INDEX call_occurrences_path ON call_occurrences(model,path,start_byte)",
    ] {
        tx.query(sql).statement().await?;
    }
    Ok(())
}
