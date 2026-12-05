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
    if matches.is_empty()
        || !path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("rs"))
    {
        return Ok(ranges);
    }
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_rust::LANGUAGE.into())?;
    let Some(tree) = parser.parse(source, None) else {
        return Ok(ranges);
    };

    // Preorder visits enclosing functions before their children. Two sibling
    // functions sharing a matched line cannot be distinguished by line range.
    let mut owners = vec![None::<Node>; matches.len()];
    let mut ambiguous = vec![false; matches.len()];
    crate::passages::walk_named(tree.root_node(), |node| {
        if node.kind() == "function_item" {
            let first = node.start_position().row + 1;
            let last = node.end_position().row + 1;
            let start = matches.partition_point(|(lines, _)| lines.start_line < first);
            for (index, (lines, _)) in matches.iter().enumerate().skip(start) {
                if lines.start_line > last {
                    break;
                }
                if lines.end_line <= last {
                    if owners[index].is_some_and(|owner| owner.end_byte() <= node.start_byte()) {
                        ambiguous[index] = true;
                    }
                    owners[index] = Some(node);
                }
            }
        }
        true
    });

    for (index, owner) in owners.into_iter().enumerate() {
        let Some(node) = owner else { continue };
        if ambiguous[index] || node.has_error() {
            continue;
        }
        let Some(name) = node.child_by_field_name("name") else {
            continue;
        };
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
