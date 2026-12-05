//! Select whole-line function ranges for validated matches in source order.
use super::{LineRange, SourceRange};
use anyhow::Result;
use std::path::Path;
use tree_sitter::{Node, Parser};

const MAX_FUNCTION_BYTES: usize = 2048;

#[derive(Clone, Copy)]
pub(super) struct Owner<'a> {
    pub range: SourceRange,
    pub name: &'a str,
    pub declaration_hit: bool,
}

pub(super) fn owners<'a>(
    path: &Path,
    source: &'a str,
    matches: &[(LineRange, usize)],
) -> Result<Vec<Option<Owner<'a>>>> {
    let mut ranges = vec![None; matches.len()];
    let Some(language) = crate::passages::language(path) else {
        return Ok(ranges);
    };
    if matches.is_empty() {
        return Ok(ranges);
    }
    let mut parser = Parser::new();
    parser.set_language(&language)?;
    let Some(tree) = parser.parse(source, None) else {
        return Ok(ranges);
    };

    // Preorder visits enclosing functions before their children. Two sibling
    // functions sharing a matched line cannot be distinguished by line range.
    let mut owners = vec![None::<(Node, Node)>; matches.len()];
    let mut ambiguous = vec![false; matches.len()];
    crate::passages::walk_named(tree.root_node(), |node| {
        if let Some((node, name)) = function_owner(node) {
            let first = node.start_position().row + 1;
            let last = node.end_position().row + 1;
            let start = matches.partition_point(|(lines, _)| lines.start_line < first);
            for (index, (lines, _)) in matches.iter().enumerate().skip(start) {
                if lines.start_line > last {
                    break;
                }
                if lines.end_line <= last {
                    if owners[index].is_some_and(|(owner, _)| owner.end_byte() <= node.start_byte())
                    {
                        ambiguous[index] = true;
                    }
                    owners[index] = Some((node, name));
                }
            }
        }
        true
    });

    for (index, owner) in owners.into_iter().enumerate() {
        let Some((node, name)) = owner else { continue };
        if ambiguous[index] || node.has_error() {
            continue;
        }
        let declaration_line = name.start_position().row + 1;
        let lines = matches[index].0;
        let declaration_hit = (lines.start_line..=lines.end_line).contains(&declaration_line);
        let start_byte = node.start_byte() - node.start_position().column;
        let limit = (start_byte + MAX_FUNCTION_BYTES).min(source.len());
        let bytes = source.as_bytes();
        let full_end = if node.end_byte() <= limit {
            bytes[node.end_byte()..limit]
                .iter()
                .position(|&b| b == b'\n')
                .map(|offset| node.end_byte() + offset + 1)
                .or_else(|| (limit == bytes.len()).then_some(limit))
        } else {
            None
        };

        let start_line = node.start_position().row + 1;
        let (end_byte, end_line) = if let Some(end) = full_end {
            (end, node.end_position().row + 1)
        } else if declaration_hit {
            // A match on the definition is a lead into its body. Keep the
            // largest whole-line prefix that still includes the supplied match.
            let prefix = &bytes[start_byte..limit];
            let Some(last) = prefix.iter().rposition(|&b| b == b'\n') else {
                continue;
            };
            let end_line = start_line + prefix[..last].iter().filter(|&&b| b == b'\n').count();
            if end_line < lines.end_line {
                continue;
            }
            (start_byte + last + 1, end_line)
        } else {
            continue;
        };
        ranges[index] = Some(Owner {
            range: SourceRange {
                start_byte,
                end_byte,
                lines: LineRange {
                    start_line,
                    end_line,
                },
            },
            name: &source[name.byte_range()],
            declaration_hit,
        });
    }
    Ok(ranges)
}

fn function_owner(node: Node<'_>) -> Option<(Node<'_>, Node<'_>)> {
    if matches!(
        node.kind(),
        "function_item"
            | "function_declaration"
            | "method_declaration"
            | "method_definition"
            | "function_definition"
            | "generator_function_declaration"
    ) {
        let name = node.child_by_field_name("name")?;
        let range = node
            .parent()
            .filter(|parent| parent.kind() == "decorated_definition")
            .unwrap_or(node);
        return Some((range, name));
    }
    if node.kind() == "variable_declarator"
        && node.child_by_field_name("value").is_some_and(|value| {
            matches!(
                value.kind(),
                "arrow_function" | "function_expression" | "generator_function"
            )
        })
    {
        let name = node.child_by_field_name("name")?;
        // Keep siblings distinct even when one declaration binds multiple functions.
        let declaration = node.parent().filter(|parent| {
            matches!(
                parent.kind(),
                "lexical_declaration" | "variable_declaration"
            )
        });
        let range = declaration
            .filter(|parent| parent.named_child_count() == 1)
            .unwrap_or(node);
        return Some((range, name));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn functions_in_each_grammar_expand_to_whole_declarations() -> Result<()> {
        for (path, source, name) in [
            ("a.rs", "fn deliver() {\n    marker();\n}\n", "deliver"),
            (
                "a.go",
                "package a\nfunc deliver() {\n    marker()\n}\n",
                "deliver",
            ),
            (
                "a.ts",
                "const deliver = () => {\n    marker();\n};\n",
                "deliver",
            ),
            (
                "a.tsx",
                "function deliver() {\n    marker();\n    return <div/>;\n}\n",
                "deliver",
            ),
            (
                "a.js",
                "const deliver = function() {\n    marker();\n};\n",
                "deliver",
            ),
            (
                "a.jsx",
                "class Queue {\n    deliver() {\n        marker();\n    }\n}\n",
                "deliver",
            ),
            (
                "a.php",
                "<?php\nfunction deliver() {\n    marker();\n}\n",
                "deliver",
            ),
            (
                "a.py",
                "@decorator\ndef deliver():\n    marker()\n",
                "deliver",
            ),
        ] {
            let offset = source.find("marker()").unwrap();
            let line = source[..offset].bytes().filter(|&b| b == b'\n').count() + 1;
            let matches = [(
                LineRange {
                    start_line: line,
                    end_line: line,
                },
                offset,
            )];
            let result = owners(Path::new(path), source, &matches)?;
            let owner = result[0].as_ref().expect(path);
            assert_eq!(owner.name, name, "{path}");
            let excerpt = &source[owner.range.start_byte..owner.range.end_byte];
            assert!(excerpt.contains("deliver"), "{path}: {excerpt}");
            assert!(excerpt.contains("marker()"), "{path}");
            if path.ends_with(".py") {
                assert!(excerpt.starts_with("@decorator\n"));
            }
        }
        Ok(())
    }

    #[test]
    fn siblings_and_oversized_bodies_keep_window_fallbacks() -> Result<()> {
        for (path, source) in [
            (
                "a.js",
                "function first() { marker(); } function second() { marker(); }\n",
            ),
            ("a.py", "def first(): marker(); marker()\n"),
        ] {
            let result = owners(
                Path::new(path),
                source,
                &[(
                    LineRange {
                        start_line: 1,
                        end_line: 1,
                    },
                    0,
                )],
            )?;
            if path.ends_with(".js") {
                assert!(result[0].is_none());
            } else {
                assert!(result[0].is_some());
            }
        }
        for (path, head, tail) in [
            ("a.go", "package a\nfunc deliver() {\n", "}\n"),
            ("a.ts", "const deliver = () => {\n", "};\n"),
            ("a.php", "<?php\nfunction deliver() {\n", "}\n"),
            ("a.py", "@decorator\ndef deliver():\n", ""),
        ] {
            let source = format!(
                "{head}{}    marker()\n{tail}",
                "    // padding\n"
                    .repeat(250)
                    .replace("//", if path.ends_with(".py") { "# " } else { "//" })
            );
            let offset = source.find("marker()").unwrap();
            let line = source[..offset].bytes().filter(|&b| b == b'\n').count() + 1;
            let result = owners(
                Path::new(path),
                &source,
                &[(
                    LineRange {
                        start_line: line,
                        end_line: line,
                    },
                    offset,
                )],
            )?;
            assert!(result[0].is_none(), "{path}");
        }
        Ok(())
    }
}
