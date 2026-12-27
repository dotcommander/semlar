use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    for sql in [
        "CREATE TABLE gemma_passages (id BIGINT PRIMARY KEY DEFAULT nextval('passage_ids'),path TEXT NOT NULL,root TEXT NOT NULL,symbol TEXT NOT NULL,kind TEXT NOT NULL,start_line BIGINT NOT NULL,end_line BIGINT NOT NULL,text TEXT NOT NULL,content_hash TEXT NOT NULL,signature TEXT NOT NULL,identifiers TEXT NOT NULL,declaration_line BIGINT NOT NULL,embedding vector(768),start_byte BIGINT,end_byte BIGINT)",
        "ALTER TABLE gemma_passages ALTER COLUMN embedding SET STORAGE PLAIN",
        "CREATE INDEX gemma_passages_path ON gemma_passages(path)",
        "CREATE INDEX gemma_passages_symbol ON gemma_passages(root,symbol)",
        "CREATE TABLE gemma_passages_terms (term text NOT NULL,passage_id bigint NOT NULL REFERENCES gemma_passages(id) ON DELETE CASCADE,tf real NOT NULL CHECK (tf > 0))",
        "CREATE TABLE gemma_passages_lengths (passage_id bigint PRIMARY KEY REFERENCES gemma_passages(id) ON DELETE CASCADE,length integer NOT NULL CHECK (length >= 0))",
        "CREATE INDEX gemma_passages_terms_term ON gemma_passages_terms(md5(term)) INCLUDE(passage_id,tf)",
        "CREATE INDEX gemma_passages_terms_passage ON gemma_passages_terms(passage_id)",
        r#"CREATE FUNCTION gemma_passages_sync_terms() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        DELETE FROM gemma_passages_terms WHERE passage_id=NEW.id;
        DELETE FROM gemma_passages_lengths WHERE passage_id=NEW.id;
    END IF;
    WITH tokens AS MATERIALIZED (
        SELECT * FROM semlar_bm25_tokens(NEW.path,NEW.root,NEW.symbol,NEW.text,NEW.identifiers,NEW.signature)
    ), postings AS (
        INSERT INTO gemma_passages_terms(term,passage_id,tf)
        SELECT term,NEW.id,tf FROM tokens
    )
    INSERT INTO gemma_passages_lengths(passage_id,length)
    SELECT NEW.id,coalesce(sum(occurrences),0)::integer FROM tokens;
    RETURN NEW;
END
$$"#,
        "CREATE TRIGGER gemma_passages_terms_insert AFTER INSERT ON gemma_passages FOR EACH ROW EXECUTE FUNCTION gemma_passages_sync_terms()",
        "CREATE TRIGGER gemma_passages_terms_update AFTER UPDATE OF path,root,symbol,text,identifiers,signature ON gemma_passages FOR EACH ROW WHEN ((OLD.path,OLD.root,OLD.symbol,OLD.text,OLD.identifiers,OLD.signature) IS DISTINCT FROM (NEW.path,NEW.root,NEW.symbol,NEW.text,NEW.identifiers,NEW.signature)) EXECUTE FUNCTION gemma_passages_sync_terms()",
    ] {
        tx.query(sql).statement().await?;
    }
    Ok(())
}
