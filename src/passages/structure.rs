//! Occurrence evidence is independent of passage chunking and lexical relationships.
#[cfg(test)]
use super::language;
use super::{legacy_call_name, walk_named};
#[cfg(test)]
use anyhow::Result;
#[cfg(test)]
use std::path::Path;
use tree_sitter::Node;
#[cfg(test)]
use tree_sitter::Parser;

#[derive(Debug, Default)]
pub(crate) struct Structure {
    pub declarations: Vec<DeclarationOccurrence>,
    pub calls: Vec<CallOccurrence>,
    pub(super) legacy_calls: Vec<(usize, String)>,
}

#[derive(Debug)]
pub(crate) struct DeclarationOccurrence {
    pub name: String,
    pub kind: String,
    pub start_byte: usize,
    pub end_byte: usize,
    pub body_start_byte: Option<usize>,
    pub body_end_byte: Option<usize>,
}

#[derive(Debug)]
pub(crate) struct CallOccurrence {
    pub name: String,
    pub target: String,
    pub start_byte: usize,
    pub end_byte: usize,
    pub declaration: Option<usize>,
}

#[cfg(test)]
fn structure(path: &Path, source: &str) -> Result<Structure> {
    let Some(language) = language(path) else {
        return Ok(Structure::default());
    };
    let mut parser = Parser::new();
    parser.set_language(&language)?;
    let tree = parser
        .parse(source, None)
        .ok_or_else(|| anyhow::anyhow!("source parsing cancelled"))?;
    Ok(from_tree(tree.root_node(), source))
}

pub(super) fn from_tree(root: Node<'_>, source: &str) -> Structure {
    let mut result = Structure::default();
    let mut enclosing = Vec::<(usize, usize)>::new();
    walk_named(root, |node| {
        while enclosing
            .last()
            .is_some_and(|&(end, _)| node.start_byte() >= end)
        {
            enclosing.pop();
        }
        if let Some(name) = declaration_name(node) {
            let body = declaration_body(node);
            let ordinal = result.declarations.len();
            result.declarations.push(DeclarationOccurrence {
                name: source[name.byte_range()].to_owned(),
                kind: node.kind().to_owned(),
                start_byte: node.start_byte(),
                end_byte: node.end_byte(),
                body_start_byte: body.map(|body| body.start_byte()),
                body_end_byte: body.map(|body| body.end_byte()),
            });
            enclosing.push((node.end_byte(), ordinal));
        }
        if let Some((start_byte, end_byte, terminal)) = call_target(node, source) {
            result.calls.push(CallOccurrence {
                name: terminal.to_owned(),
                target: source[start_byte..end_byte].to_owned(),
                start_byte,
                end_byte,
                declaration: enclosing.last().map(|&(_, ordinal)| ordinal),
            });
        }
        if let Some(name) = legacy_call_name(node, source) {
            result
                .legacy_calls
                .push((node.start_byte(), name.to_owned()));
        }
        true
    });
    result
}

fn declaration_name(node: Node<'_>) -> Option<Node<'_>> {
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
            | "type_spec"
            | "type_alias"
            | "type_alias_declaration"
            | "interface_declaration"
            | "trait_item"
            | "const_item"
            | "static_item"
            | "class_declaration"
            | "class_definition"
            | "trait_declaration"
            | "enum_declaration"
    ) || (node.kind() == "variable_declarator"
        && node.child_by_field_name("value").is_some_and(|value| {
            matches!(
                value.kind(),
                "arrow_function" | "function_expression" | "generator_function"
            )
        }));
    selected.then(|| node.child_by_field_name("name")).flatten()
}

fn declaration_body(node: Node<'_>) -> Option<Node<'_>> {
    node.child_by_field_name("body").or_else(|| {
        let value = node
            .child_by_field_name("value")
            .or_else(|| node.child_by_field_name("type"))?;
        value.child_by_field_name("body").or_else(|| {
            let mut cursor = value.walk();
            value
                .named_children(&mut cursor)
                .find(|child| child.kind() == "field_declaration_list")
        })
    })
}

fn call_target<'a>(node: Node<'_>, source: &'a str) -> Option<(usize, usize, &'a str)> {
    match node.kind() {
        "call_expression" | "function_call_expression" => {
            let target = node.child_by_field_name("function")?;
            Some((
                target.start_byte(),
                target.end_byte(),
                call_terminal(target, source).unwrap_or(""),
            ))
        }
        "member_call_expression" | "nullsafe_member_call_expression" | "scoped_call_expression" => {
            let name = node.child_by_field_name("name")?;
            let receiver = node
                .child_by_field_name("object")
                .or_else(|| node.child_by_field_name("scope"))?;
            Some((
                receiver.start_byte(),
                name.end_byte(),
                call_terminal(name, source).unwrap_or(""),
            ))
        }
        _ => None,
    }
}

// Only syntax fields that spell the invoked terminal qualify for a bare lookup.
// Arbitrary expressions still retain their full written target for exact lookup.
fn call_terminal<'a>(mut node: Node<'_>, source: &'a str) -> Option<&'a str> {
    loop {
        match node.kind() {
            "identifier" | "field_identifier" | "property_identifier" | "name" => {
                return source.get(node.byte_range());
            }
            "member_expression" => node = node.child_by_field_name("property")?,
            "field_expression" | "selector_expression" => {
                node = node.child_by_field_name("field")?
            }
            "scoped_identifier" | "qualified_name" | "relative_name" => {
                let mut cursor = node.walk();
                node = node.named_children(&mut cursor).last()?;
            }
            "generic_function" => node = node.child_by_field_name("function")?,
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_two_receivers_after_multibyte_text() {
        let source = include_str!("../../fixtures/call-sites.ts");
        let evidence = structure(Path::new("calls.ts"), source).unwrap();
        assert_eq!(evidence.calls.len(), 2);
        for (call, target) in evidence
            .calls
            .iter()
            .zip(["queue.dispatchJob", "worker.dispatchJob"])
        {
            assert_eq!(call.name, "dispatchJob");
            assert_eq!(call.target, target);
            assert_eq!(&source[call.start_byte..call.end_byte], target);
            assert_eq!(
                evidence.declarations[call.declaration.unwrap()].name,
                "deliver"
            );
        }
    }

    #[test]
    fn picks_innermost_declaration_and_keeps_node_ranges() {
        let source =
            "// docs\nfunction outer() { function inner() { queue.run(); } worker.run(); }";
        let evidence = structure(Path::new("calls.ts"), source).unwrap();
        assert_eq!(evidence.declarations.len(), 2);
        assert_eq!(evidence.calls[0].declaration, Some(1));
        assert_eq!(evidence.calls[1].declaration, Some(0));
        let outer = &evidence.declarations[0];
        assert_eq!(outer.start_byte, source.find("function outer").unwrap());
        assert_eq!(
            &source[outer.body_start_byte.unwrap()..outer.body_end_byte.unwrap()],
            "{ function inner() { queue.run(); } worker.run(); }"
        );
    }

    #[test]
    fn grouped_go_types_have_individual_ranges() {
        let source = "package fixture\ntype (\n First struct { Value int }\n Second = string\n)\n";
        let evidence = structure(Path::new("calls.go"), source).unwrap();
        assert_eq!(evidence.declarations.len(), 2);
        assert_eq!(evidence.declarations[0].name, "First");
        assert_eq!(evidence.declarations[1].name, "Second");
        assert_eq!(
            &source[evidence.declarations[0].start_byte..evidence.declarations[0].end_byte],
            "First struct { Value int }"
        );
        assert_eq!(
            &source[evidence.declarations[1].start_byte..evidence.declarations[1].end_byte],
            "Second = string"
        );
    }

    #[test]
    fn passage_handles_can_cover_whitespace_inside_a_call_target() {
        let source = format!(
            "function deliver() {{ queue\n{}.dispatchJob(); }}",
            " ".repeat(12_000)
        );
        let evidence = structure(Path::new("calls.ts"), &source).unwrap();
        assert_eq!(evidence.calls.len(), 1);
        let call = &evidence.calls[0];
        let passages = crate::passages::extract(Path::new("calls.ts"), &source, &|text| {
            Ok(text.split_whitespace().count())
        })
        .unwrap();
        let mut covered = call.start_byte;
        for passage in passages.iter().filter(|passage| {
            passage.start_byte < call.end_byte && passage.end_byte > call.start_byte
        }) {
            assert!(passage.start_byte <= covered);
            covered = passage.end_byte;
        }
        assert!(covered >= call.end_byte);
    }

    #[test]
    fn expression_targets_remain_occurrences_without_spurious_terminal_names() {
        let source = "function run() { factory()(); queue['run'](); queue[index](); queue.run(); }";
        let (_, evidence) =
            crate::passages::extract_for_index(Path::new("calls.ts"), source, &|text| {
                Ok(text.split_whitespace().count())
            })
            .unwrap();
        let targets: Vec<_> = evidence
            .calls
            .iter()
            .map(|call| (call.target.as_str(), call.name.as_str()))
            .collect();
        assert_eq!(
            targets,
            [
                ("factory()", ""),
                ("factory", "factory"),
                ("queue['run']", ""),
                ("queue[index]", ""),
                ("queue.run", "run"),
            ]
        );
        for call in &evidence.calls {
            assert_eq!(&source[call.start_byte..call.end_byte], call.target);
        }
    }

    #[test]
    fn existing_structural_grammars_keep_written_targets() {
        for (path, source, target, declaration) in [
            (
                "calls.rs",
                "fn deliver() { queue.dispatchJob(); }",
                "queue.dispatchJob",
                "deliver",
            ),
            (
                "calls.go",
                "package p\nfunc deliver() { queue.dispatchJob() }",
                "queue.dispatchJob",
                "deliver",
            ),
            (
                "calls.js",
                "function deliver() { queue.dispatchJob(); }",
                "queue.dispatchJob",
                "deliver",
            ),
            (
                "calls.tsx",
                "const deliver = () => { queue.dispatchJob(); return <div/>; };",
                "queue.dispatchJob",
                "deliver",
            ),
            (
                "calls.php",
                "<?php function deliver() { $queue->dispatchJob(); }",
                "$queue->dispatchJob",
                "deliver",
            ),
            (
                "scope.php",
                "<?php function deliver() { Queue::dispatchJob(); }",
                "Queue::dispatchJob",
                "deliver",
            ),
            (
                "safe.php",
                "<?php function deliver() { $queue?->dispatchJob(); }",
                "$queue?->dispatchJob",
                "deliver",
            ),
        ] {
            let evidence = structure(Path::new(path), source).unwrap();
            assert_eq!(evidence.calls.len(), 1, "{path}");
            let call = &evidence.calls[0];
            assert_eq!(call.target, target, "{path}");
            assert_eq!(call.name, "dispatchJob", "{path}");
            assert_eq!(&source[call.start_byte..call.end_byte], target, "{path}");
            assert_eq!(
                evidence.declarations[call.declaration.unwrap()].name,
                declaration,
                "{path}"
            );
        }
    }
}
