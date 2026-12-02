use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    for sql in [
        "CREATE EXTENSION IF NOT EXISTS vector",
        "CREATE SEQUENCE passage_ids",
        "CREATE TABLE roots (id BIGSERIAL PRIMARY KEY,model TEXT NOT NULL, path TEXT NOT NULL, UNIQUE(model,path))",
        "CREATE TABLE files (id BIGSERIAL PRIMARY KEY,model TEXT NOT NULL,path TEXT NOT NULL,root TEXT NOT NULL,hash TEXT NOT NULL,UNIQUE(model,path),FOREIGN KEY(model,root) REFERENCES roots(model,path))",
        "CREATE INDEX files_root ON files(model,root)",
        "CREATE TABLE meta (id BIGSERIAL PRIMARY KEY,model TEXT NOT NULL,key TEXT NOT NULL,value TEXT NOT NULL,UNIQUE(model,key))",
        "CREATE TABLE embeddings (model TEXT NOT NULL,cache_key TEXT NOT NULL,embedding vector NOT NULL,PRIMARY KEY(model,cache_key))",
        "CREATE TABLE base_passages (id BIGINT PRIMARY KEY DEFAULT nextval('passage_ids'),path TEXT NOT NULL,root TEXT NOT NULL,symbol TEXT NOT NULL,kind TEXT NOT NULL,start_line BIGINT NOT NULL,end_line BIGINT NOT NULL,text TEXT NOT NULL,content_hash TEXT NOT NULL,signature TEXT NOT NULL,identifiers TEXT NOT NULL,declaration_line BIGINT NOT NULL,embedding vector(512))",
        "CREATE INDEX base_passages_path ON base_passages(path)",
        "CREATE INDEX base_passages_symbol ON base_passages(root,symbol)",
        "CREATE TABLE code_passages (id BIGINT PRIMARY KEY DEFAULT nextval('passage_ids'),path TEXT NOT NULL,root TEXT NOT NULL,symbol TEXT NOT NULL,kind TEXT NOT NULL,start_line BIGINT NOT NULL,end_line BIGINT NOT NULL,text TEXT NOT NULL,content_hash TEXT NOT NULL,signature TEXT NOT NULL,identifiers TEXT NOT NULL,declaration_line BIGINT NOT NULL,embedding vector(256))",
        "CREATE INDEX code_passages_path ON code_passages(path)",
        "CREATE INDEX code_passages_symbol ON code_passages(root,symbol)",
        "CREATE TABLE passage_calls (id BIGSERIAL PRIMARY KEY,model TEXT NOT NULL,passage_id BIGINT NOT NULL,root TEXT NOT NULL,name TEXT NOT NULL,UNIQUE(model,passage_id,name))",
        "CREATE INDEX passage_calls_name ON passage_calls(model,root,name)",
        "CREATE TABLE passage_history (sequence BIGSERIAL PRIMARY KEY,model TEXT NOT NULL,handle TEXT NOT NULL,root TEXT NOT NULL,path TEXT NOT NULL,symbol TEXT NOT NULL,kind TEXT NOT NULL,signature_hash TEXT NOT NULL,start_line BIGINT NOT NULL,end_line BIGINT NOT NULL,declaration_line BIGINT NOT NULL,content_hash TEXT NOT NULL,normalized_hash TEXT NOT NULL,UNIQUE(model,handle))",
    ] {
        tx.query(sql).statement().await?;
    }
    Ok(())
}
