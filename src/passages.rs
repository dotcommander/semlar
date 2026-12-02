//! Source passages with exact excerpts and a bounded embedding token count.
use anyhow::{Result, ensure};
use std::{collections::BTreeSet, path::Path};
use tree_sitter::{Language, Node, Parser};

const CONTENT_TOKENS: usize = 254;
const CHUNK_BYTES: usize = 4096;

#[derive(Debug, Clone)]
pub(crate) struct Passage {
    pub symbol: String,
    pub kind: String,
    pub signature: String,
    pub declaration_line: usize,
    pub calls: Vec<String>,
    pub start_line: usize,
    pub end_line: usize,
    pub text: String,
}

pub(crate) fn supported(path: &Path) -> bool {
    matches!(
        extension(path),
        "rs" | "go"
            | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "php"
            | "py"
            | "rb"
            | "java"
            | "kt"
            | "swift"
            | "c"
            | "h"
            | "cpp"
            | "hpp"
            | "sh"
            | "bash"
            | "zsh"
            | "md"
            | "markdown"
            | "txt"
            | "rst"
            | "org"
    )
}

fn extension(path: &Path) -> &str {
    path.extension().and_then(|s| s.to_str()).unwrap_or("")
}

#[derive(Debug)]
struct Span {
    start: usize,
    end: usize,
    symbol: String,
    test: bool,
    signature: String,
    declaration_line: usize,
    calls: Vec<(usize, String)>,
}

pub(crate) fn extract(
    path: &Path,
    text: &str,
    tokens: &impl Fn(&str) -> Result<usize>,
) -> Result<Vec<Passage>> {
    let note = matches!(extension(path), "md" | "markdown" | "txt" | "rst" | "org");
    let mut spans = if matches!(extension(path), "md" | "markdown") {
        markdown_spans(text)
    } else if let Some(language) = language(path) {
        let mut parser = Parser::new();
        parser.set_language(&language)?;
        let tree = parser
            .parse(text, None)
            .ok_or_else(|| anyhow::anyhow!("source parsing cancelled"))?;
        let mut spans = Vec::new();
        code_spans(tree.root_node(), text, &mut spans);
        spans
    } else {
        Vec::new()
    };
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
            tokens,
            &mut passages,
        )?;
        append_chunks(
            text,
            span.start,
            span.end,
            Some(&span),
            note,
            test_file || span.test,
            &lines,
            tokens,
            &mut passages,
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
        tokens,
        &mut passages,
    )?;
    Ok(passages)
}

fn language(path: &Path) -> Option<Language> {
    Some(match extension(path) {
        "rs" => tree_sitter_rust::LANGUAGE.into(),
        "go" => tree_sitter_go::LANGUAGE.into(),
        "ts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX.into(),
        "js" | "jsx" => tree_sitter_javascript::LANGUAGE.into(),
        "php" => tree_sitter_php::LANGUAGE_PHP.into(),
        _ => return None,
    })
}

fn code_spans(node: Node<'_>, source: &str, spans: &mut Vec<Span>) {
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
    ) || (node.kind() == "lexical_declaration" && has_function_value(node));
    if selected {
        let mut start = node.start_byte();
        // Keep immediately adjacent documentation and attributes with their
        // declaration. A blank line ends the association.
        let mut previous = node.prev_named_sibling();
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
        let snippet = &source[start..node.end_byte()];
        let test = symbol.starts_with("test_")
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
        let mut calls = Vec::new();
        call_names(node, source, &mut calls);
        spans.push(Span {
            start,
            end: node.end_byte(),
            symbol,
            test,
            signature,
            declaration_line: node.start_position().row + 1,
            calls,
        });
        return;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        code_spans(child, source, spans);
    }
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

fn call_names(node: Node<'_>, source: &str, calls: &mut Vec<(usize, String)>) {
    if matches!(
        node.kind(),
        "call_expression"
            | "function_call_expression"
            | "member_call_expression"
            | "scoped_call_expression"
    ) {
        let target = node
            .child_by_field_name("function")
            .or_else(|| node.child_by_field_name("name"));
        if let Some(target) = target
            && let Some(name) = terminal_name(target, source)
        {
            calls.push((node.start_byte(), name.to_owned()));
        }
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        call_names(child, source, calls);
    }
}

fn terminal_name<'a>(node: Node<'_>, source: &'a str) -> Option<&'a str> {
    if matches!(node.kind(), "identifier" | "field_identifier" | "name") {
        return source.get(node.byte_range());
    }
    // Rust fields/scoped paths and Go selectors expose the called name here.
    for field in ["field", "name", "function"] {
        if let Some(child) = node.child_by_field_name(field) {
            return terminal_name(child, source);
        }
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter_map(|child| terminal_name(child, source))
        .last()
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
    let mut sections = Vec::new();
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
            sections.push((
                offset,
                trimmed[run..]
                    .trim()
                    .trim_end_matches('#')
                    .trim()
                    .to_owned(),
            ));
        }
        offset += line.len();
    }
    sections
        .iter()
        .enumerate()
        .map(|(i, (start, title))| Span {
            start: *start,
            end: sections.get(i + 1).map_or(text.len(), |s| s.0),
            symbol: title.clone(),
            test: false,
            signature: String::new(),
            declaration_line: 0,
            calls: Vec::new(),
        })
        .collect()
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
    tokens: &impl Fn(&str) -> Result<usize>,
    output: &mut Vec<Passage>,
) -> Result<()> {
    while start < end {
        let mut cut = if end - start <= CHUNK_BYTES {
            end
        } else {
            boundary(source, start, start + CHUNK_BYTES)
        };
        while tokens(&source[start..cut])? > CONTENT_TOKENS {
            ensure!(
                source[start..cut].chars().count() > 1,
                "one source character exceeds passage token budget"
            );
            cut = boundary(source, start, start + (cut - start) / 2);
        }
        let excerpt = &source[start..cut];
        if !excerpt.trim().is_empty() {
            output.push(Passage {
                symbol: span.map_or_else(String::new, |span| span.symbol.clone()),
                signature: span.map_or_else(String::new, |span| span.signature.clone()),
                declaration_line: span.map_or(0, |span| span.declaration_line),
                calls: span.map_or_else(Vec::new, |span| {
                    span.calls
                        .iter()
                        .filter(|(offset, _)| *offset >= start && *offset < cut)
                        .map(|(_, name)| name.clone())
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect()
                }),
                kind: if note {
                    "note"
                } else if test {
                    "test"
                } else {
                    "code"
                }
                .into(),
                start_line: lines.partition_point(|&line| line <= start),
                end_line: lines.partition_point(|&line| line < cut),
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
    fn markdown_fences_keep_code_headings_inside_the_section() {
        let text = "# A\n\n\x60\x60\x60python\n# comment\n\x60\x60\x60\n\n# B\nbody\n";
        let passages = extract(Path::new("a.md"), text, &count).unwrap();
        assert_eq!(passages.len(), 2);
        assert_eq!(passages[0].symbol, "A");
        assert_eq!(passages[1].symbol, "B");
    }
}
