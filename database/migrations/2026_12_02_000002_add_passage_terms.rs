use laravel::db::{AnyTransaction, sqlx::AssertSqlSafe};

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    // Keep lexical tokenization independent of optional PostgreSQL extensions.
    // The five weights follow the 0.1 FTS column order. Length is unweighted.
    tx.query(
        r#"
CREATE FUNCTION semlar_bm25_tokens(
    source_path text, source_root text, source_symbol text, source_text text,
    source_identifiers text, source_signature text
) RETURNS TABLE(term text, tf real, occurrences integer)
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT token, sum(weight)::real, count(*)::integer
    FROM (
        VALUES (
            CASE
                WHEN source_path = source_root THEN ''
                WHEN left(source_path, length(rtrim(source_root, '/')) + 1)
                    = rtrim(source_root, '/') || '/'
                THEN substr(source_path, length(rtrim(source_root, '/')) + 2)
                ELSE source_path
            END,
            0.3::real
        ),
        (source_symbol, 5.0::real),
        (source_text, 1.0::real),
        (source_identifiers, 2.5::real),
        (source_signature, 1.25::real)
    ) AS fields(value, weight)
    CROSS JOIN LATERAL regexp_split_to_table(lower(fields.value), '[^[:alnum:]]+') AS tokens(token)
    WHERE token <> ''
    GROUP BY token
$$
"#,
    )
    .statement()
    .await?;

    // These table names are application constants. All source text stays in rows.
    for table in ["base_passages", "code_passages"] {
        let statements = [
            format!("LOCK TABLE {table} IN SHARE ROW EXCLUSIVE MODE"),
            format!(
                "CREATE TABLE {table}_terms (
                    term text NOT NULL,
                    passage_id bigint NOT NULL REFERENCES {table}(id) ON DELETE CASCADE,
                    tf real NOT NULL CHECK (tf > 0)
                )"
            ),
            format!(
                "CREATE TABLE {table}_lengths (
                    passage_id bigint PRIMARY KEY REFERENCES {table}(id) ON DELETE CASCADE,
                    length integer NOT NULL CHECK (length >= 0)
                )"
            ),
            // Materialize the backfill once so each existing passage is tokenized
            // once for both postings and document lengths.
            format!(
                "CREATE TEMP TABLE {table}_bm25_backfill ON COMMIT DROP AS
                 SELECT p.id AS passage_id, tokens.* FROM {table} p
                 CROSS JOIN LATERAL semlar_bm25_tokens(
                    p.path,p.root,p.symbol,p.text,p.identifiers,p.signature
                 ) tokens"
            ),
            format!(
                "INSERT INTO {table}_terms(term,passage_id,tf)
                 SELECT term,passage_id,tf FROM {table}_bm25_backfill"
            ),
            format!(
                "INSERT INTO {table}_lengths(passage_id,length)
                 SELECT p.id, coalesce(sum(tokens.occurrences),0)::integer
                 FROM {table} p LEFT JOIN {table}_bm25_backfill tokens ON tokens.passage_id=p.id
                 GROUP BY p.id"
            ),
            format!("DROP TABLE {table}_bm25_backfill"),
            // An arbitrary source token can exceed a B-tree key's size limit.
            // Match both md5(term) and the original term at query time so hash
            // collisions remain separate postings with exact term semantics.
            format!(
                "CREATE INDEX {table}_terms_term ON {table}_terms(md5(term)) INCLUDE(passage_id,tf)"
            ),
            format!("CREATE INDEX {table}_terms_passage ON {table}_terms(passage_id)"),
            format!(
                r#"
CREATE FUNCTION {table}_sync_terms() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        DELETE FROM {table}_terms WHERE passage_id=NEW.id;
        DELETE FROM {table}_lengths WHERE passage_id=NEW.id;
    END IF;
    WITH tokens AS MATERIALIZED (
        SELECT * FROM semlar_bm25_tokens(
            NEW.path,NEW.root,NEW.symbol,NEW.text,NEW.identifiers,NEW.signature
        )
    ), postings AS (
        INSERT INTO {table}_terms(term,passage_id,tf)
        SELECT term,NEW.id,tf FROM tokens
    )
    INSERT INTO {table}_lengths(passage_id,length)
    SELECT NEW.id,coalesce(sum(occurrences),0)::integer FROM tokens;
    RETURN NEW;
END
$$
"#
            ),
            format!(
                "CREATE TRIGGER {table}_terms_insert AFTER INSERT ON {table}
                 FOR EACH ROW EXECUTE FUNCTION {table}_sync_terms()"
            ),
            format!(
                "CREATE TRIGGER {table}_terms_update
                 AFTER UPDATE OF path,root,symbol,text,identifiers,signature ON {table}
                 FOR EACH ROW WHEN (
                    (OLD.path,OLD.root,OLD.symbol,OLD.text,OLD.identifiers,OLD.signature)
                    IS DISTINCT FROM
                    (NEW.path,NEW.root,NEW.symbol,NEW.text,NEW.identifiers,NEW.signature)
                 ) EXECUTE FUNCTION {table}_sync_terms()"
            ),
        ];
        for statement in statements {
            tx.query(AssertSqlSafe(statement)).statement().await?;
        }
    }
    Ok(())
}
