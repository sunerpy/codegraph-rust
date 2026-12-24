//! What a JS/TS re-export statement (`export { A, B as C } from './x'`,
//! `export * from './x'`, `export * as ns from './x'`) records, read from
//! its tree: the walker dispatches here, as upstream's `extractImport` and
//! `emitReExportRefs` read the statement (`tree-sitter.ts` at `461a5d87`).

use codegraph_core::types::{Language, NodeKind};
use tree_sitter::Node;

use crate::walker::child_by_field;

/// Whether `node` is a re-export of a language that has one: an
/// `export_statement` with a `source` module.
pub(crate) fn is_re_export(node: Node<'_>, language: Language) -> bool {
    node.kind() == "export_statement"
        && matches!(
            language,
            Language::TypeScript
                | Language::Tsx
                | Language::JavaScript
                | Language::Jsx
                | Language::ArkTs
        )
        && child_by_field(node, "source").is_some()
}

/// The names a re-export passes on from its module, each with the node
/// written for it (G22, upstream `emitReExportRefs`): the module-side name
/// of each `export { … }` specifier (`A` of `A as C`, which is what the
/// module declares), never `default`, which no name match can find.
/// `export *` and `export * as ns` name nothing of the module's.
pub(crate) fn re_exported_names<'t>(node: Node<'t>, source: &str) -> Vec<(String, Node<'t>)> {
    let mut out = Vec::new();
    let Some(clause) = node
        .named_children(&mut node.walk())
        .find(|child| child.kind() == "export_clause")
    else {
        return out;
    };
    for spec in clause.named_children(&mut clause.walk()) {
        if spec.kind() != "export_specifier" {
            continue;
        }
        let Some(name_node) = child_by_field(spec, "name").or_else(|| spec.named_child(0)) else {
            continue;
        };
        let name = &source[name_node.byte_range()];
        if !name.is_empty() && name != "default" {
            out.push((name.to_string(), name_node));
        }
    }
    out
}

/// Whether `node` is the import node of a re-export: a JS-family import
/// whose statement is an `export … from`.
pub(crate) fn is_re_export_import(node: &codegraph_core::types::Node) -> bool {
    node.kind == NodeKind::Import
        && matches!(
            node.language,
            Language::TypeScript
                | Language::Tsx
                | Language::JavaScript
                | Language::Jsx
                | Language::ArkTs
        )
        && node
            .signature
            .as_deref()
            .is_some_and(|signature| signature.starts_with("export"))
}
