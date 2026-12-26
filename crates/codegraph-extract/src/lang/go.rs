use codegraph_core::types::{Language, NodeKind};
use tree_sitter::{Language as TsLanguage, Node};

use crate::spec::LanguageSpec;
use crate::walker::{child_by_field, node_text};

pub struct GoSpec;

pub static GO_SPEC: GoSpec = GoSpec;

impl LanguageSpec for GoSpec {
    fn language(&self) -> Language {
        Language::Go
    }
    fn tree_sitter_language(&self) -> TsLanguage {
        tree_sitter_go::LANGUAGE.into()
    }
    fn function_types(&self) -> &'static [&'static str] {
        &["function_declaration"]
    }
    fn class_types(&self) -> &'static [&'static str] {
        &[]
    }
    fn method_types(&self) -> &'static [&'static str] {
        &["method_declaration"]
    }
    fn interface_types(&self) -> &'static [&'static str] {
        &[]
    }
    fn struct_types(&self) -> &'static [&'static str] {
        &[]
    }
    fn enum_types(&self) -> &'static [&'static str] {
        &[]
    }
    fn enum_member_types(&self) -> &'static [&'static str] {
        &[]
    }
    fn type_alias_types(&self) -> &'static [&'static str] {
        // `type A B` and `type A = B` (upstream #2417).
        &["type_spec", "type_alias"]
    }
    fn import_types(&self) -> &'static [&'static str] {
        &["import_declaration"]
    }
    fn call_types(&self) -> &'static [&'static str] {
        &["call_expression"]
    }
    fn variable_types(&self) -> &'static [&'static str] {
        &[
            "var_declaration",
            "short_var_declaration",
            "const_declaration",
        ]
    }
    fn methods_are_top_level(&self) -> bool {
        true
    }
    fn name_field(&self) -> &'static str {
        "name"
    }
    fn body_field(&self) -> &'static str {
        "body"
    }
    fn params_field(&self) -> &'static str {
        "parameters"
    }
    fn return_field(&self) -> &'static str {
        "result"
    }

    fn get_signature(&self, node: Node<'_>, source: &str) -> Option<String> {
        let params = child_by_field(node, "parameters")?;
        let mut signature = node_text(params, source);
        if let Some(result) = child_by_field(node, "result") {
            signature.push(' ');
            signature.push_str(&node_text(result, source));
        }
        Some(signature)
    }

    fn get_return_type(&self, node: Node<'_>, source: &str) -> Option<String> {
        let mut result = child_by_field(node, "result")?;
        if result.kind() == "parameter_list" {
            let first = result
                .named_children(&mut result.walk())
                .find(|child| child.kind() == "parameter_declaration")?;
            result = child_by_field(first, "type").unwrap_or(first);
        }
        if result.kind() == "pointer_type" {
            result = result
                .named_children(&mut result.walk())
                .find(|child| {
                    matches!(
                        child.kind(),
                        "type_identifier" | "qualified_type" | "generic_type"
                    )
                })
                .unwrap_or(result);
        }
        let text = node_text(result, source)
            .trim()
            .trim_start_matches('*')
            .split(['[', '<'])
            .next()
            .unwrap_or_default()
            .rsplit('.')
            .next()
            .unwrap_or_default()
            .trim()
            .to_string();
        is_identifier(&text).then_some(text)
    }

    /// A type declared on its own, `type Foo struct{…}`, is a
    /// `type_declaration` holding one spec, and its doc comment comes before
    /// the declaration, outside the spec (upstream #2438). A member of a
    /// `type ( … )` group has its comment beside it in the parentheses, and
    /// the comment above the group is the group's. A group of one is that
    /// type's declaration, as go doc reads it, unless its member has a
    /// comment of its own.
    fn declaration_wrapper<'tree>(&self, node: Node<'tree>) -> Option<Node<'tree>> {
        let parent = node.parent()?;
        if parent.kind() != "type_declaration" || parent.named_child(0) != Some(node) {
            return None;
        }
        let specs = parent
            .named_children(&mut parent.walk())
            .filter(|child| matches!(child.kind(), "type_spec" | "type_alias"))
            .count();
        (specs == 1).then_some(parent)
    }

    /// A comment after code on its line (`const sides = 4 // sides of a
    /// square.`) is that line's, never the doc of the declaration below it
    /// (upstream #2438).
    fn docstring_skips_trailing_comments(&self) -> bool {
        true
    }

    /// A doc comment ends on the line right above its declaration, and a
    /// blank line ends it, as go doc reads it (go/parser's lead comment): a
    /// banner or a note above that blank line documents nothing (upstream
    /// #2678).
    fn docstring_skips_detached_comments(&self) -> bool {
        true
    }

    /// A directive Go tools read, like `//go:embed static` or
    /// `//nolint:errcheck`, is no part of the doc comment go doc shows
    /// (upstream #2679).
    fn docstring_skips_directives(&self) -> bool {
        true
    }

    fn resolve_type_alias_kind(&self, node: Node<'_>, _source: &str) -> Option<NodeKind> {
        let type_child = child_by_field(node, "type")?;
        match type_child.kind() {
            "struct_type" => Some(NodeKind::Struct),
            "interface_type" => Some(NodeKind::Interface),
            _ => None,
        }
    }

    /// Exported by the case of the `name` field: a function, a method, a
    /// type spec, and a var or const spec, whose first name is the one its
    /// node is given (never the declaration around a spec, which has no
    /// name).
    fn is_exported(&self, node: Node<'_>, source: &str) -> bool {
        child_by_field(node, "name")
            .and_then(|name| node_text(name, source).bytes().next())
            .is_some_and(|first| first.is_ascii_uppercase())
    }

    fn get_receiver_type(&self, node: Node<'_>, source: &str) -> Option<String> {
        let receiver = child_by_field(node, "receiver")?;
        receiver_type_from_text(&node_text(receiver, source))
    }
}

fn receiver_type_from_text(text: &str) -> Option<String> {
    let inner = text.trim().trim_start_matches('(').trim();
    let parts = inner.split_whitespace().collect::<Vec<_>>();
    let candidate = if parts.len() >= 2 {
        parts[1]
    } else {
        parts.first()?
    };
    let clean = candidate
        .trim_start_matches('*')
        .split(['[', ')'])
        .next()
        .unwrap_or_default()
        .trim();
    is_identifier(clean).then_some(clean.to_string())
}

fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> tree_sitter::Tree {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_go::LANGUAGE.into())
            .unwrap();
        parser.parse(src, None).unwrap()
    }

    fn first_of_kind<'t>(node: Node<'t>, kind: &str) -> Option<Node<'t>> {
        if node.kind() == kind {
            return Some(node);
        }
        for i in 0..node.named_child_count() {
            let child = node.named_child(i as u32)?;
            if let Some(found) = first_of_kind(child, kind) {
                return Some(found);
            }
        }
        None
    }

    #[test]
    fn trait_field_constants_are_stable() {
        assert!(GO_SPEC.enum_member_types().is_empty());
        assert!(GO_SPEC.methods_are_top_level());
        assert_eq!(GO_SPEC.name_field(), "name");
        assert_eq!(GO_SPEC.body_field(), "body");
        assert_eq!(GO_SPEC.params_field(), "parameters");
        assert_eq!(GO_SPEC.return_field(), "result");
    }

    #[test]
    fn parameter_list_return_and_single_word_receiver() {
        let src = "package p\nfunc (Store) f() (Widget, error) { return }\n";
        let tree = parse(src);
        let method = first_of_kind(tree.root_node(), "method_declaration").unwrap();
        assert_eq!(
            GO_SPEC.get_return_type(method, src).as_deref(),
            Some("Widget")
        );
        assert_eq!(
            GO_SPEC.get_receiver_type(method, src).as_deref(),
            Some("Store")
        );
    }
}
