use laravel::db::Vector;
use laravel::model::model;
use laravel::search::Searchable;

#[model(table = "base_passages", searchable(embedding(dimensions = 512)))]
pub struct BasePassage {
    pub id: i64,
    #[search(text, filterable)]
    pub path: String,
    #[search(filterable)]
    pub root: String,
    #[search]
    pub symbol: String,
    #[search(filterable)]
    pub kind: String,
    pub start_line: i64,
    pub end_line: i64,
    #[search(full_text)]
    pub text: String,
    pub content_hash: String,
    #[search]
    pub signature: String,
    #[search]
    pub identifiers: String,
    pub declaration_line: i64,
    pub embedding: Option<Vector>,
}

impl Searchable for BasePassage {
    fn embedding_input(&self) -> Option<String> {
        Some(self.text.clone())
    }
}

#[model(table = "code_passages", searchable(embedding(dimensions = 256)))]
pub struct CodePassage {
    pub id: i64,
    #[search(text, filterable)]
    pub path: String,
    #[search(filterable)]
    pub root: String,
    #[search]
    pub symbol: String,
    #[search(filterable)]
    pub kind: String,
    pub start_line: i64,
    pub end_line: i64,
    #[search(full_text)]
    pub text: String,
    pub content_hash: String,
    #[search]
    pub signature: String,
    #[search]
    pub identifiers: String,
    pub declaration_line: i64,
    pub embedding: Option<Vector>,
}

impl Searchable for CodePassage {
    fn embedding_input(&self) -> Option<String> {
        Some(self.text.clone())
    }
}

#[model(table = "roots")]
pub struct SourceRoot {
    pub id: i64,
    pub model: String,
    pub path: String,
}

#[model(table = "files")]
pub struct SourceFile {
    pub id: i64,
    pub model: String,
    pub path: String,
    pub root: String,
    pub hash: String,
    pub source_sha256: String,
}

#[model(table = "meta")]
pub struct IndexMetadata {
    pub id: i64,
    pub model: String,
    pub key: String,
    pub value: String,
}

#[model(table = "passage_calls")]
pub struct CallRelationship {
    pub id: i64,
    pub model: String,
    pub passage_id: i64,
    pub root: String,
    pub name: String,
}

#[model(table = "passage_history")]
pub struct RetiredCitation {
    #[key]
    pub sequence: i64,
    pub model: String,
    pub handle: String,
    pub root: String,
    pub path: String,
    pub symbol: String,
    pub kind: String,
    pub signature_hash: String,
    pub start_line: i64,
    pub end_line: i64,
    pub declaration_line: i64,
    pub content_hash: String,
    pub normalized_hash: String,
}
