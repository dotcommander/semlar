//! Source passages with exact excerpts and a bounded embedding token count.
use anyhow::{Result, ensure};
use std::{collections::BTreeSet, path::Path, sync::Arc};
use tree_sitter::{Language, Node, Parser};

mod structure;
pub(crate) use structure::Structure;

const CONTENT_TOKENS: usize = 254;
const CHUNK_BYTES: usize = 4096;

#[derive(Debug, Clone)]
pub(crate) struct Passage {
    pub symbol: String,
    pub parent_headings: Vec<Arc<str>>,
    pub kind: String,
    pub signature: String,
    pub declaration_line: usize,
    pub calls: Vec<String>,
    pub start_byte: usize,
    pub end_byte: usize,
    pub tokens: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub text: String,
}

// Shared by serialization and pre-allocation response accounting, so escaping,
// field names and numeric metadata cannot drift between the two paths.
#[derive(serde::Serialize)]
struct PassageFields<'a> {
    symbol: &'a str,
    start_byte: usize,
    end_byte: usize,
    tokens: usize,
    start_line: usize,
    end_line: usize,
    text: &'a str,
}

impl serde::Serialize for Passage {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(
            &PassageFields {
                symbol: &self.symbol,
                start_byte: self.start_byte,
                end_byte: self.end_byte,
                tokens: self.tokens,
                start_line: self.start_line,
                end_line: self.end_line,
                text: &self.text,
            },
            serializer,
        )
    }
}

pub(crate) const MAX_CHUNK_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
// Bound expanded metadata, including shared headings that downstream
// indexing may materialize for every passage.
const MAX_INDEX_METADATA_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug)]
struct IndexMetadataTooLarge;

impl std::fmt::Display for IndexMetadataTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("index passage metadata exceeds the 8 MiB limit")
    }
}

impl std::error::Error for IndexMetadataTooLarge {}

#[derive(Debug)]
pub(crate) struct ChunkResponseTooLarge;

impl std::fmt::Display for ChunkResponseTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("chunk response exceeds the 8 MiB limit")
    }
}

impl std::error::Error for ChunkResponseTooLarge {}

struct ResponseBudget {
    remaining: usize,
}

impl std::io::Write for ResponseBudget {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.remaining {
            return Err(std::io::Error::other(ChunkResponseTooLarge));
        }
        self.remaining -= bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum SourceKind {
    Code(CodeLanguage),
    Markdown,
    Text { note: bool },
}

#[derive(Clone, Copy)]
enum CodeLanguage {
    Rust,
    Go,
    TypeScript,
    Tsx,
    JavaScript,
    Php,
    Python,
}

fn source_kind(path: &Path) -> Option<SourceKind> {
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if matches!(
        filename,
        "Cargo.lock"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "bun.lock"
            | "bun.lockb"
            | "poetry.lock"
            | "Pipfile.lock"
            | "composer.lock"
            | "Gemfile.lock"
            | "go.sum"
            | "flake.lock"
    ) || filename.ends_with(".min.js")
        || filename.ends_with(".min.css")
        || filename.ends_with(".map")
    {
        return None;
    }
    if matches!(
        filename,
        "Dockerfile" | "Makefile" | "Justfile" | "Containerfile"
    ) {
        return Some(SourceKind::Text { note: false });
    }
    let language = match extension(path).to_ascii_lowercase().as_str() {
        "rs" => CodeLanguage::Rust,
        "go" => CodeLanguage::Go,
        "ts" => CodeLanguage::TypeScript,
        "tsx" => CodeLanguage::Tsx,
        "js" | "jsx" => CodeLanguage::JavaScript,
        "php" => CodeLanguage::Php,
        "py" | "pyi" => CodeLanguage::Python,
        "md" | "markdown" => return Some(SourceKind::Markdown),
        "txt" | "rst" | "org" => return Some(SourceKind::Text { note: true }),
        "toml" | "yaml" | "yml" | "json" | "sql" | "proto" | "tf" | "hcl" | "graphql" | "gql"
        | "ini" | "cfg" | "xml" | "rb" | "java" | "kt" | "swift" | "c" | "h" | "cpp" | "hpp"
        | "sh" | "bash" | "zsh" => return Some(SourceKind::Text { note: false }),
        _ => return None,
    };
    Some(SourceKind::Code(language))
}

pub(crate) fn supported(path: &Path) -> bool {
    source_kind(path).is_some()
}

pub(crate) fn admitted_size(path: &Path, bytes: u64) -> bool {
    supported(path)
        && (!matches!(
            extension(path).to_ascii_lowercase().as_str(),
            "json" | "yaml" | "yml" | "xml"
        ) || bytes <= 262_144)
}

fn code_language(path: &Path) -> Option<CodeLanguage> {
    match source_kind(path) {
        Some(SourceKind::Code(language)) => Some(language),
        _ => None,
    }
}

pub(crate) fn structural_capability(path: &Path) -> &'static str {
    match source_kind(path) {
        Some(SourceKind::Code(_)) => "code_declarations",
        Some(SourceKind::Markdown) => "markdown_headings",
        Some(SourceKind::Text { .. }) => "text_only",
        None => "unsupported",
    }
}

pub(crate) fn declaration_limitation(path: &Path) -> Option<&'static str> {
    match source_kind(path) {
        Some(SourceKind::Code(_)) => None,
        Some(SourceKind::Markdown) => Some(
            "Declaration and call-name indexing are unavailable for Markdown; indexed headings remain searchable.",
        ),
        Some(SourceKind::Text { .. }) => Some(
            "Declaration and call-name indexing are unavailable for this file format; indexed text remains searchable.",
        ),
        None => Some("This file extension is outside the supported index formats."),
    }
}

fn extension(path: &Path) -> &str {
    path.extension().and_then(|s| s.to_str()).unwrap_or("")
}

#[derive(Debug)]
struct Span {
    start: usize,
    end: usize,
    symbol: String,
    parent_headings: Vec<Arc<str>>,
    test: bool,
    signature: String,
    declaration_line: usize,
    calls: Vec<(usize, String)>,
}

#[cfg(test)]
fn extract(
    path: &Path,
    text: &str,
    tokens: &impl Fn(&str) -> Result<usize>,
) -> Result<Vec<Passage>> {
    extract_with_budget(path, text, CONTENT_TOKENS, tokens)
}

pub(crate) fn extract_for_index(
    path: &Path,
    text: &str,
    tokens: &impl Fn(&str) -> Result<usize>,
) -> Result<(Vec<Passage>, Structure)> {
    extract_inner(path, text, CONTENT_TOKENS, tokens, None)
}

#[derive(Debug)]
pub(crate) struct TokenBudgetTooSmall;

impl std::fmt::Display for TokenBudgetTooSmall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("one source character exceeds the requested token budget")
    }
}

impl std::error::Error for TokenBudgetTooSmall {}

#[cfg(test)]
fn extract_with_budget(
    path: &Path,
    text: &str,
    max_tokens: usize,
    tokens: &impl Fn(&str) -> Result<usize>,
) -> Result<Vec<Passage>> {
    extract_inner(path, text, max_tokens, tokens, None).map(|(passages, _)| passages)
}

pub(crate) fn extract_for_response(
    path: &Path,
    text: &str,
    max_tokens: usize,
    envelope_bytes: usize,
    tokens: &impl Fn(&str) -> Result<usize>,
) -> Result<Vec<Passage>> {
    let remaining = MAX_CHUNK_RESPONSE_BYTES
        .checked_sub(envelope_bytes)
        .ok_or(ChunkResponseTooLarge)?;
    extract_inner(
        path,
        text,
        max_tokens,
        tokens,
        Some(ResponseBudget { remaining }),
    )
    .map(|(passages, _)| passages)
}

fn extract_inner(
    path: &Path,
    text: &str,
    max_tokens: usize,
    tokens: &impl Fn(&str) -> Result<usize>,
    mut response_budget: Option<ResponseBudget>,
) -> Result<(Vec<Passage>, Structure)> {
    let kind = source_kind(path);
    let note = matches!(
        kind,
        Some(SourceKind::Markdown | SourceKind::Text { note: true })
    );
    let mut structure = Structure::default();
    let mut spans = if matches!(kind, Some(SourceKind::Markdown)) {
        markdown_spans(text)
    } else if let Some(language) = language(path) {
        let mut parser = Parser::new();
        parser.set_language(&language)?;
        let tree = parser
            .parse(text, None)
            .ok_or_else(|| anyhow::anyhow!("source parsing cancelled"))?;
        let mut spans = Vec::new();
        if response_budget.is_none() {
            structure = structure::from_tree(tree.root_node(), text);
        }
        code_spans(
            path,
            tree.root_node(),
            text,
            &structure.legacy_calls,
            &mut spans,
        );
        spans
    } else {
        Vec::new()
    };
    // A nested target can end before its parent. Merge their coverage so
    // whitespace between declarations needs only one binary search per chunk.
    let mut call_ranges = Vec::<std::ops::Range<usize>>::new();
    for call in &structure.calls {
        let range = call.start_byte..call.end_byte;
        if let Some(last) = call_ranges.last_mut()
            && range.start <= last.end
        {
            last.end = last.end.max(range.end);
        } else {
            call_ranges.push(range);
        }
    }
    spans.sort_by_key(|s| (s.start, s.end));
    let test_file = path.components().any(|p| {
        let name = p.as_os_str().to_string_lossy();
        matches!(name.as_ref(), "test" | "tests" | "__tests__")
    }) || path.file_name().is_some_and(|p| {
        let name = p.to_string_lossy();
        name.starts_with("test_")
            || name.contains("_test.")
            || name.contains(".test.")
            || name.contains(".spec.")
    });
    let mut lines = vec![0];
    lines.extend(text.match_indices('\n').map(|(at, _)| at + 1));
    let mut passages = Vec::new();
    let mut index_metadata_remaining = MAX_INDEX_METADATA_BYTES;
    let mut cursor = 0;
    for span in spans {
        // AST selections are disjoint. Recovery nodes occasionally overlap and
        // their bytes are already represented by the preceding selection.
        if span.start < cursor {
            continue;
        }
        append_chunks(
            text,
            cursor,
            span.start,
            None,
            note,
            test_file,
            &lines,
            max_tokens,
            tokens,
            &mut passages,
            &mut response_budget,
            &mut index_metadata_remaining,
            &call_ranges,
        )?;
        append_chunks(
            text,
            span.start,
            span.end,
            Some(&span),
            note,
            test_file || span.test,
            &lines,
            max_tokens,
            tokens,
            &mut passages,
            &mut response_budget,
            &mut index_metadata_remaining,
            &call_ranges,
        )?;
        cursor = span.end;
    }
    append_chunks(
        text,
        cursor,
        text.len(),
        None,
        note,
        test_file,
        &lines,
        max_tokens,
        tokens,
        &mut passages,
        &mut response_budget,
        &mut index_metadata_remaining,
        &call_ranges,
    )?;
    Ok((passages, structure))
}

pub(crate) fn language(path: &Path) -> Option<Language> {
    let Some(SourceKind::Code(language)) = source_kind(path) else {
        return None;
    };
    Some(match language {
        CodeLanguage::Rust => tree_sitter_rust::LANGUAGE.into(),
        CodeLanguage::Go => tree_sitter_go::LANGUAGE.into(),
        CodeLanguage::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        CodeLanguage::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        CodeLanguage::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        CodeLanguage::Php => tree_sitter_php::LANGUAGE_PHP.into(),
        CodeLanguage::Python => tree_sitter_python::LANGUAGE.into(),
    })
}

// Explicit traversal keeps syntax depth independent of the worker thread stack.
// Returning false skips a selected declaration's descendants.
pub(crate) fn walk_named<'tree>(root: Node<'tree>, mut descend: impl FnMut(Node<'tree>) -> bool) {
    let mut cursor = root.walk();
    loop {
        let node = cursor.node();
        if (node.is_named() && descend(node)) && cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}

fn code_spans(
    path: &Path,
    root: Node<'_>,
    source: &str,
    calls: &[(usize, String)],
    spans: &mut Vec<Span>,
) {
    let python = matches!(code_language(path), Some(CodeLanguage::Python));
    walk_named(root, |node| {
        let selected = matches!(
            node.kind(),
            "function_item"
                | "function_declaration"
                | "method_declaration"
                | "method_definition"
                | "function_definition"
                | "generator_function_declaration"
                | "struct_item"
                | "enum_item"
                | "type_item"
                | "type_declaration"
                | "type_alias_declaration"
                | "interface_declaration"
                | "trait_item"
                | "const_item"
                | "static_item"
                | "class_definition"
        ) || (node.kind() == "lexical_declaration" && has_function_value(node));
        if selected {
            let outer = node
                .parent()
                .filter(|parent| parent.kind() == "decorated_definition")
                .unwrap_or(node);
            let mut start = outer.start_byte();
            // Keep immediately adjacent documentation and attributes with their
            // declaration. A blank line ends the association.
            let mut previous = outer.prev_named_sibling();
            while let Some(prefix) = previous {
                if !matches!(
                    prefix.kind(),
                    "attribute_item" | "line_comment" | "block_comment" | "comment"
                ) || source[prefix.end_byte()..start]
                    .chars()
                    .filter(|&c| c == '\n')
                    .count()
                    > 1
                    || !source[prefix.end_byte()..start].trim().is_empty()
                {
                    break;
                }
                start = prefix.start_byte();
                previous = prefix.prev_named_sibling();
            }
            let symbol = node
                .child_by_field_name("name")
                .and_then(|n| source.get(n.byte_range()))
                .map(str::to_owned)
                .unwrap_or_else(|| declaration_name(node, source));
            let end = if python && node.kind() == "class_definition" {
                node.child_by_field_name("body")
                    .map_or(node.end_byte(), |body| body.start_byte())
            } else {
                node.end_byte()
            };
            let Some(snippet) = source.get(start..end).filter(|snippet| !snippet.is_empty()) else {
                return true;
            };
            let python_test = python && {
                let mut parent = node.parent();
                let mut in_test_class = false;
                while let Some(ancestor) = parent {
                    if ancestor.kind() == "class_definition"
                        && ancestor
                            .child_by_field_name("name")
                            .is_some_and(|name| source[name.byte_range()].starts_with("Test"))
                    {
                        in_test_class = true;
                        break;
                    }
                    parent = ancestor.parent();
                }
                in_test_class
            };
            let test = python_test
                || symbol.starts_with("test_")
                || symbol.starts_with("Test")
                || snippet.contains("#[test]")
                || snippet.contains("#[tokio::test]");
            let signature_end = node.child_by_field_name("body").map_or_else(
                || {
                    source[node.byte_range()]
                        .find('{')
                        .map_or(node.end_byte(), |i| node.start_byte() + i)
                },
                |body| body.start_byte(),
            );
            let signature: String = source[node.start_byte()..signature_end]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(512)
                .collect();
            let first_call = calls.partition_point(|(offset, _)| *offset < node.start_byte());
            let after_calls = calls.partition_point(|(offset, _)| *offset < end);
            spans.push(Span {
                start,
                end,
                symbol,
                parent_headings: Vec::new(),
                test,
                signature,
                declaration_line: node.start_position().row + 1,
                calls: calls[first_call..after_calls].to_vec(),
            });
            return python && node.kind() == "class_definition";
        }
        true
    });
}

/// Lowercase terms for snake_case, camelCase and acronym boundaries.
pub(crate) fn identifier_words(text: &str) -> String {
    let mut words = Vec::new();
    for identifier in text.split(|c: char| !c.is_alphanumeric()) {
        let chars: Vec<char> = identifier.chars().collect();
        let mut start = 0;
        for i in 1..chars.len() {
            let boundary = chars[i].is_uppercase()
                && (chars[i - 1].is_lowercase()
                    || chars[i - 1].is_numeric()
                    || (chars[i - 1].is_uppercase()
                        && chars.get(i + 1).is_some_and(|c| c.is_lowercase())));
            if boundary {
                words.push(chars[start..i].iter().collect::<String>().to_lowercase());
                start = i;
            }
        }
        if start < chars.len() {
            words.push(chars[start..].iter().collect::<String>().to_lowercase());
        }
    }
    words.join(" ")
}

fn legacy_call_name<'a>(node: Node<'_>, source: &'a str) -> Option<&'a str> {
    if matches!(
        node.kind(),
        "call"
            | "call_expression"
            | "function_call_expression"
            | "member_call_expression"
            | "scoped_call_expression"
    ) {
        let target = node
            .child_by_field_name("function")
            .or_else(|| node.child_by_field_name("name"));
        return target.and_then(|target| terminal_name(target, source));
    }
    None
}

fn terminal_name<'a>(node: Node<'_>, source: &'a str) -> Option<&'a str> {
    let mut pending = vec![node];
    while let Some(node) = pending.pop() {
        if matches!(node.kind(), "identifier" | "field_identifier" | "name") {
            return source.get(node.byte_range());
        }
        if let Some(child) = ["field", "attribute", "name", "function"]
            .iter()
            .find_map(|field| node.child_by_field_name(field))
        {
            pending.push(child);
        } else {
            // Search the last named child first, matching the rightmost terminal name.
            let mut cursor = node.walk();
            pending.extend(node.named_children(&mut cursor));
        }
    }
    None
}

fn has_function_value(node: Node<'_>) -> bool {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).any(|child| {
        child.child_by_field_name("value").is_some_and(|value| {
            matches!(
                value.kind(),
                "arrow_function" | "function_expression" | "generator_function"
            )
        })
    })
}

fn declaration_name(node: Node<'_>, source: &str) -> String {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .find_map(|child| {
            child
                .child_by_field_name("name")
                .and_then(|name| source.get(name.byte_range()))
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

fn markdown_spans(text: &str) -> Vec<Span> {
    let mut sections = Vec::<Span>::new();
    let mut headings = Vec::<(usize, Arc<str>)>::new();
    let mut offset = 0;
    let mut fence: Option<(u8, usize)> = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start_matches(' ');
        let bytes = trimmed.as_bytes();
        let marker = bytes.first().copied().unwrap_or(0);
        let run = bytes.iter().take_while(|&&c| c == marker).count();
        if matches!(marker, b'`' | b'~') && run >= 3 && line.len() - trimmed.len() <= 3 {
            match fence {
                None => fence = Some((marker, run)),
                Some((kind, count))
                    if kind == marker && run >= count && trimmed[run..].trim().is_empty() =>
                {
                    fence = None
                }
                _ => {}
            }
        } else if fence.is_none()
            && marker == b'#'
            && run <= 6
            && bytes.get(run).is_some_and(u8::is_ascii_whitespace)
            && line.len() - trimmed.len() <= 3
        {
            if let Some(previous) = sections.last_mut() {
                previous.end = offset;
            }
            headings.retain(|(level, _)| *level < run);
            let title = trimmed[run..].trim().trim_end_matches('#').trim();
            sections.push(Span {
                start: offset,
                end: text.len(),
                symbol: title.to_owned(),
                parent_headings: headings
                    .iter()
                    .map(|(_, title)| Arc::clone(title))
                    .collect(),
                test: false,
                signature: String::new(),
                declaration_line: 0,
                calls: Vec::new(),
            });
            headings.push((run, Arc::from(title)));
        }
        offset += line.len();
    }
    sections
}

#[allow(clippy::too_many_arguments)]
fn append_chunks(
    source: &str,
    mut start: usize,
    end: usize,
    span: Option<&Span>,
    note: bool,
    test: bool,
    lines: &[usize],
    max_tokens: usize,
    tokens: &impl Fn(&str) -> Result<usize>,
    output: &mut Vec<Passage>,
    response_budget: &mut Option<ResponseBudget>,
    index_metadata_remaining: &mut usize,
    call_ranges: &[std::ops::Range<usize>],
) -> Result<()> {
    // Compute once per span, not per chunk. Arc-backed headings still count
    // at their full expanded size for each passage.
    let metadata_bytes = if response_budget.is_none() {
        if let Some(span) = span {
            span.parent_headings
                .iter()
                .try_fold(span.symbol.len(), |size, heading| {
                    size.checked_add(heading.len())
                })
                .and_then(|size| size.checked_add(span.signature.len()))
                .ok_or(IndexMetadataTooLarge)?
        } else {
            0
        }
    } else {
        0
    };
    while start < end {
        let mut cut = if end - start <= CHUNK_BYTES {
            end
        } else {
            boundary(source, start, start + CHUNK_BYTES)
        };
        let token_count = loop {
            let candidate = &source[start..cut];
            if candidate.trim().is_empty() {
                break 0;
            }
            let count = tokens(candidate)?;
            if count <= max_tokens {
                break count;
            }
            ensure!(
                source[start..cut].chars().nth(1).is_some(),
                TokenBudgetTooSmall
            );
            cut = boundary(source, start, start + (cut - start) / 2);
        };
        let excerpt = &source[start..cut];
        if !excerpt.trim().is_empty()
            || call_ranges
                .get(call_ranges.partition_point(|range| range.end <= start))
                .is_some_and(|range| range.start < cut)
        {
            let fields = PassageFields {
                symbol: span.map_or("", |span| span.symbol.as_str()),
                start_byte: start,
                end_byte: cut,
                tokens: token_count,
                start_line: lines.partition_point(|&line| line <= start),
                end_line: lines.partition_point(|&line| line < cut),
                text: excerpt,
            };
            let indexing = response_budget.is_none();
            if let Some(budget) = response_budget.as_mut() {
                // The envelope already includes both array brackets; later
                // elements add one comma. Reject before allocating any labels.
                if !output.is_empty() {
                    std::io::Write::write_all(budget, b",").map_err(|_| ChunkResponseTooLarge)?;
                }
                serde_json::to_writer(budget, &fields).map_err(|_| ChunkResponseTooLarge)?;
            } else {
                *index_metadata_remaining = index_metadata_remaining
                    .checked_sub(metadata_bytes)
                    .ok_or(IndexMetadataTooLarge)?;
            }
            output.push(Passage {
                symbol: span.map_or_else(String::new, |span| span.symbol.clone()),
                parent_headings: if indexing {
                    span.map_or_else(Vec::new, |span| span.parent_headings.clone())
                } else {
                    Vec::new()
                },
                signature: if indexing {
                    span.map_or_else(String::new, |span| span.signature.clone())
                } else {
                    String::new()
                },
                declaration_line: span.map_or(0, |span| span.declaration_line),
                calls: if indexing {
                    span.map_or_else(Vec::new, |span| {
                        span.calls
                            .iter()
                            .filter(|(offset, _)| *offset >= start && *offset < cut)
                            .map(|(_, name)| name.clone())
                            .collect::<BTreeSet<_>>()
                            .into_iter()
                            .collect()
                    })
                } else {
                    Vec::new()
                },
                kind: if note {
                    "note"
                } else if test {
                    "test"
                } else {
                    "code"
                }
                .into(),
                start_byte: start,
                end_byte: cut,
                tokens: token_count,
                start_line: fields.start_line,
                end_line: fields.end_line,
                text: excerpt.to_owned(),
            });
        }
        start = cut;
    }
    Ok(())
}

fn boundary(text: &str, start: usize, target: usize) -> usize {
    let mut cut = target;
    while cut > start && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    if cut == start {
        return start + text[start..].chars().next().unwrap().len_utf8();
    }
    if cut < text.len()
        && let Some(newline) = text[start..cut].rfind('\n')
        && newline + 1 >= (cut - start) / 2
    {
        return start + newline + 1;
    }
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(s: &str) -> Result<usize> {
        Ok(s.chars().count())
    }

    #[test]
    fn configuration_admission_shares_noise_and_size_boundaries() {
        for name in [
            "settings.toml",
            "settings.yaml",
            "settings.yml",
            "data.json",
            "schema.sql",
            "api.proto",
            "main.tf",
            "main.hcl",
            "api.graphql",
            "api.gql",
            "settings.ini",
            "settings.cfg",
            "settings.xml",
            "Dockerfile",
            "Makefile",
            "Justfile",
            "Containerfile",
        ] {
            let path = Path::new(name);
            assert!(supported(path), "{name}");
            assert_eq!(structural_capability(path), "text_only");
            assert!(
                declaration_limitation(path)
                    .unwrap()
                    .contains("file format")
            );
        }
        for name in [
            "Cargo.lock",
            "package-lock.json",
            "pnpm-lock.yaml",
            "yarn.lock",
            "bun.lock",
            "bun.lockb",
            "poetry.lock",
            "Pipfile.lock",
            "composer.lock",
            "Gemfile.lock",
            "go.sum",
            "flake.lock",
            "bundle.min.js",
            "bundle.min.css",
            "bundle.js.map",
        ] {
            assert!(!supported(Path::new(name)), "{name}");
        }
        for extension in ["json", "yaml", "yml", "xml"] {
            let path = format!("data.{extension}");
            assert!(admitted_size(Path::new(&path), 262_144));
            assert!(!admitted_size(Path::new(&path), 262_145));
        }
        assert!(admitted_size(Path::new("schema.sql"), 262_145));
    }

    #[test]
    fn python_decorated_ranges_share_the_outer_comment_anchor() {
        for extension in ["py", "pyi"] {
            for (declaration, symbol, class) in [
                ("def deliver():\n    pass\n", "deliver", false),
                ("class Queue:\n    pass\n", "Queue", true),
            ] {
                for gap in ["\n", "\n\n"] {
                    let source = format!(
                        "# detached café\n\n# attached café{gap}@trace\n# inside wrapper\n{declaration}"
                    );
                    let path = format!("queue.{extension}");
                    let expected_start = if gap == "\n" {
                        source.find("# attached").unwrap()
                    } else {
                        source.find("@trace").unwrap()
                    };
                    let expected_end = if class {
                        source.find("pass").unwrap()
                    } else {
                        source.find("pass").unwrap() + "pass".len()
                    };
                    let (indexed, _) =
                        extract_for_index(Path::new(&path), &source, &count).unwrap();
                    let chunked =
                        extract_for_response(Path::new(&path), &source, 254, 0, &count).unwrap();
                    for passages in [&indexed, &chunked] {
                        let passage = passages.iter().find(|p| p.symbol == symbol).unwrap();
                        assert_eq!(passage.start_byte, expected_start, "{path}: {source}");
                        assert_eq!(passage.end_byte, expected_end, "{path}: {source}");
                        assert_eq!(passage.text, source[expected_start..expected_end]);
                        assert!(passage.text.contains("# inside wrapper"));
                        assert!(!passage.text.contains("# detached"));
                    }
                }
            }
        }
    }

    #[test]
    fn python_methods_are_separate_test_passages_with_decorators() {
        let source = "class TestQueue:\n    @trace\n    def deliver(self):\n        self.helper()\n\n@trace\ndef ordinary():\n    bare()\n";
        let (passages, structure) = extract_for_index(Path::new("queue.pyi"), source, &|text| {
            Ok(text.split_whitespace().count())
        })
        .unwrap();
        assert_eq!(structure.declarations.len(), 3);
        let method = passages
            .iter()
            .find(|passage| passage.symbol == "deliver")
            .unwrap();
        assert_eq!(method.kind, "test");
        assert!(method.text.starts_with("@trace"));
        assert_eq!(method.calls, ["helper"]);
        let ordinary = passages
            .iter()
            .find(|passage| passage.symbol == "ordinary")
            .unwrap();
        assert_eq!(ordinary.kind, "code");
        assert_eq!(
            structural_capability(Path::new("work.py")),
            "code_declarations"
        );
        assert_eq!(
            structural_capability(Path::new("work.pyi")),
            "code_declarations"
        );
    }

    #[test]
    fn python_nested_class_headers_keep_only_their_own_calls_and_test_kind() {
        let source = "class TestOuter(make_base()):\n    class Inner(other_base()):\n        def deliver(self):\n            self.helper()\n\nclass Ordinary:\n    def run(self):\n        ordinary_call()\n";
        let (passages, _) = extract_for_index(Path::new("queue.py"), source, &count).unwrap();
        for (symbol, calls, kind) in [
            ("TestOuter", vec!["make_base"], "test"),
            ("Inner", vec!["other_base"], "test"),
            ("deliver", vec!["helper"], "test"),
            ("Ordinary", vec![], "code"),
            ("run", vec!["ordinary_call"], "code"),
        ] {
            let passage = passages.iter().find(|p| p.symbol == symbol).unwrap();
            assert_eq!(passage.calls, calls, "{symbol}");
            assert_eq!(passage.kind, kind, "{symbol}");
            assert_eq!(passage.text, source[passage.start_byte..passage.end_byte]);
        }
    }

    #[test]
    fn format_capabilities_preserve_text_and_declaration_extraction() {
        for (path, source) in [("work.swift", "func swift_marker() {}\n")] {
            let path = Path::new(path);
            assert!(supported(path));
            assert_eq!(structural_capability(path), "text_only");
            assert!(declaration_limitation(path).is_some());
            let passages = extract(path, source, &count).unwrap();
            assert_eq!(passages.len(), 1);
            assert_eq!(passages[0].text, source);
            assert!(passages[0].symbol.is_empty());
            assert_eq!(passages[0].declaration_line, 0);
            assert!(passages[0].calls.is_empty());
        }
        assert_eq!(
            structural_capability(Path::new("guide.md")),
            "markdown_headings"
        );
        assert_eq!(
            structural_capability(Path::new("work.rs")),
            "code_declarations"
        );
        assert!(declaration_limitation(Path::new("work.rs")).is_none());
        assert!(!supported(Path::new("work.mjs")));
        assert!(!supported(Path::new("work.cjs")));
        assert_eq!(structural_capability(Path::new("data.bin")), "unsupported");
    }

    #[test]
    fn audit_index_metadata_rejects_amplified_headings() {
        let text = format!("# {}\n## child\n{}", "a".repeat(32_768), "x".repeat(32_768));
        let error = extract_for_index(Path::new("notes.md"), &text, &count).unwrap_err();
        assert!(error.is::<IndexMetadataTooLarge>());
    }

    #[test]
    fn audit_index_metadata_preserves_ordinary_passages() {
        let text = "# Parent\n## Child\nSome text.\n";
        let (passages, _) = extract_for_index(Path::new("notes.md"), text, &count).unwrap();
        assert_eq!(passages.len(), 2);
        assert_eq!(passages[1].symbol, "Child");
        assert_eq!(passages[1].parent_headings[0].as_ref(), "Parent");
        assert_eq!(
            passages.iter().map(|p| p.text.as_str()).collect::<String>(),
            text
        );
        let (code, _) = extract_for_index(Path::new("source.rs"), "fn work() {}", &count).unwrap();
        assert_eq!(code[0].symbol, "work");
        assert_eq!(code[0].signature, "fn work()");
    }

    #[test]
    fn response_budget_counts_exact_json_bytes_before_allocating_chunks() {
        let text = "# quoted \"heading\"\n\t\u{1}猫\\more\n";
        let path = Path::new("notes.md");
        let expected = extract_with_budget(path, text, 2, &count).unwrap();
        // Array brackets are part of the envelope; commas are part of extraction.
        let payload_bytes = serde_json::to_vec(&expected).unwrap().len() - 2;
        let envelope_bytes = MAX_CHUNK_RESPONSE_BYTES - payload_bytes;
        let actual = extract_for_response(path, text, 2, envelope_bytes, &count).unwrap();
        assert_eq!(
            serde_json::to_vec(&actual).unwrap(),
            serde_json::to_vec(&expected).unwrap()
        );
        let error = extract_for_response(path, text, 2, envelope_bytes + 1, &count).unwrap_err();
        assert!(error.is::<ChunkResponseTooLarge>());
    }

    #[test]
    fn response_budget_rejects_repeated_long_markdown_labels() {
        // A small input can amplify into tens of MiB with one-character chunks.
        let text = format!("# {}\n{}", "\"".repeat(4096), "x".repeat(4096));
        let error = extract_for_response(Path::new("notes.md"), &text, 1, 64, &count).unwrap_err();
        assert!(error.is::<ChunkResponseTooLarge>());
    }

    #[test]
    fn response_chunks_do_not_copy_hidden_index_metadata() {
        let text = "fn caller() { first(); second(); }";
        let path = Path::new("source.rs");
        let http = extract_for_response(path, text, 4, 64, &count).unwrap();
        assert!(
            http.iter()
                .all(|p| p.signature.is_empty() && p.calls.is_empty())
        );
        let indexed = extract_with_budget(path, text, 4, &count).unwrap();
        assert!(indexed.iter().any(|p| !p.signature.is_empty()));
        assert!(indexed.iter().any(|p| !p.calls.is_empty()));
        assert_eq!(
            serde_json::to_value(http).unwrap(),
            serde_json::to_value(indexed).unwrap()
        );
    }

    #[test]
    fn splits_long_unicode_lines_without_losing_late_source() {
        let text = format!("# Intro\n{}\n# Last\nimportant ending", "猫".repeat(2000));
        let passages = extract(Path::new("notes.md"), &text, &count).unwrap();
        assert!(
            passages
                .iter()
                .all(|p| p.text.chars().count() <= CONTENT_TOKENS)
        );
        assert_eq!(
            passages.iter().map(|p| p.text.as_str()).collect::<String>(),
            text
        );
        assert_eq!(passages.last().unwrap().symbol, "Last");
        assert_eq!(passages.last().unwrap().end_line, 4);
    }

    #[test]
    fn extracts_methods_and_preserves_uncovered_source() {
        let text = "use std::io;\nstruct Client { value: u32 }\nimpl Client {\n fn first(&self) { println!(\"one\"); }\n fn second(&self) { println!(\"two\"); }\n}\n#[test]\nfn test_client() { assert!(true); }\n";
        let passages = extract(Path::new("client.rs"), text, &count).unwrap();
        assert_eq!(
            passages
                .iter()
                .flat_map(|p| p.text.chars())
                .filter(|c| !c.is_whitespace())
                .collect::<String>(),
            text.chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
        );
        assert!(
            passages
                .iter()
                .any(|p| p.symbol == "first" && p.start_line == 4)
        );
        assert!(
            passages
                .iter()
                .any(|p| p.symbol == "second" && p.start_line == 5)
        );
        assert!(
            passages
                .iter()
                .any(|p| p.symbol == "test_client" && p.kind == "test" && p.start_line == 7)
        );
    }

    #[test]
    fn declaration_context_and_calls_follow_exact_continuation_chunks() {
        let text = format!(
            "// Choose a candidate path from configured locations.\nfn getCandidatePaths() {{\n{}client.resolvePath();\n}}\n",
            "    let padding = 1;\n".repeat(40)
        );
        let passages = extract(Path::new("paths.rs"), &text, &count).unwrap();
        let named: Vec<_> = passages
            .iter()
            .filter(|p| p.symbol == "getCandidatePaths")
            .collect();
        assert!(named.len() > 1);
        assert_eq!(named[0].start_line, 1);
        assert!(named[0].text.starts_with("// Choose"));
        for passage in &named {
            assert_eq!(passage.signature, "fn getCandidatePaths()");
            assert_eq!(passage.declaration_line, 2);
            assert!(passage.text.chars().count() <= CONTENT_TOKENS);
        }
        let references: Vec<_> = named
            .iter()
            .filter(|p| p.calls.contains(&"resolvePath".into()))
            .collect();
        assert_eq!(references.len(), 1);
        assert!(references[0].text.contains("client.resolvePath()"));
        assert_eq!(
            passages.iter().map(|p| p.text.as_str()).collect::<String>(),
            text.strip_suffix('\n').unwrap()
        );
        let go = extract(
            Path::new("paths.go"),
            "package paths\nfunc Candidate() { client.ResolvePath(); helpers.Clean() }",
            &count,
        )
        .unwrap();
        let function = go.iter().find(|p| p.symbol == "Candidate").unwrap();
        assert_eq!(function.calls, vec!["Clean", "ResolvePath"]);
    }

    #[test]
    fn identifier_terms_keep_acronyms_and_split_word_boundaries() {
        assert_eq!(
            identifier_words("HTTPServer getCandidatePaths snake_case TLS2Key"),
            "http server get candidate paths snake case tls2 key"
        );
    }

    #[test]
    fn markdown_heading_levels_replace_siblings_and_drop_deeper_ancestors() {
        let text = "# Manual\n### Payments\n##### Retry\n### Inventory\n#### Count\n# End\n";
        let sections = markdown_spans(text);
        let parents: Vec<_> = sections
            .iter()
            .map(|s| s.parent_headings.join("/"))
            .collect();
        assert_eq!(
            parents,
            [
                "",
                "Manual",
                "Manual/Payments",
                "Manual",
                "Manual/Inventory",
                ""
            ]
        );
    }

    #[test]
    fn markdown_fences_keep_code_headings_inside_the_section() {
        let text = "# A\n\n\x60\x60\x60python\n# comment\n\x60\x60\x60\n\n# B\nbody\n";
        let passages = extract(Path::new("a.md"), text, &count).unwrap();
        assert_eq!(passages.len(), 2);
        assert_eq!(passages[0].symbol, "A");
        assert_eq!(passages[1].symbol, "B");
    }
}
