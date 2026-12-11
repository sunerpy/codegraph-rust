//! Java records (upstream `3a93f57a`): a record's implicit component
//! accessor `x()` is reached only through what types its receiver (a typed
//! receiver, `Record::x`, `Record.x`) or from inside the record. A name-only
//! guess bound `result.content()` on a library type to any record with a
//! `content` component, so a name-only result that lands on one from outside
//! its record is no answer at all.

use codegraph_core::types::{Language, NodeKind};
use codegraph_extract::lang::{IMPLICIT_RECORD_ACCESSOR_DOC, RECORD_ACCESSOR_DECORATOR};

use crate::types::{RefView, ResolutionContext, ResolvedBy, ResolvedRef};

/// `result` unless a name-only strategy (an exact-name or fuzzy match, or a
/// receiver-word guess) chose a Java record's implicit accessor for a
/// reference outside that record (upstream `isGuessedRecordAccessor`).
pub(crate) fn gate_record_accessor(
    result: Option<ResolvedRef>,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let result = result?;
    if !(result.by_name
        || matches!(
            result.resolved_by,
            ResolvedBy::ExactMatch | ResolvedBy::Fuzzy
        ))
    {
        return Some(result);
    }
    let Some(target) = context.get_node_by_id_shared(&result.target_node_id) else {
        return Some(result);
    };
    if target.kind != NodeKind::Method
        || target.language != Language::Java
        || target.docstring.as_deref() != Some(IMPLICIT_RECORD_ACCESSOR_DOC)
        || !target
            .decorators
            .iter()
            .any(|decorator| decorator == RECORD_ACCESSOR_DECORATOR)
    {
        return Some(result);
    }
    let Some((record, _)) = target.qualified_name.rsplit_once("::") else {
        return None;
    };
    let inside = reference.file_path == target.file_path
        && context
            .get_nodes_in_file_shared(&target.file_path)
            .iter()
            .any(|node| {
                node.kind == NodeKind::Class
                    && node.qualified_name == record
                    && node.start_line <= reference.line
                    && node.end_line >= reference.line
            });
    inside.then_some(result)
}

#[cfg(test)]
mod tests {
    use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};

    use super::gate_record_accessor;
    use crate::types::{ImportMapping, RefView, ResolutionContext, ResolvedBy, ResolvedRef};

    fn node(id: &str, kind: NodeKind, qualified_name: &str, lines: (i64, i64)) -> Node {
        Node {
            id: id.to_string(),
            kind,
            name: qualified_name.rsplit("::").next().unwrap().to_string(),
            qualified_name: qualified_name.to_string(),
            file_path: "p/Money.java".to_string(),
            language: Language::Java,
            start_line: lines.0,
            end_line: lines.1,
            start_column: 0,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        }
    }

    /// The record `p::Money` (lines 2-4) with its implicit accessor `amount`.
    struct Records {
        nodes: Vec<Node>,
    }

    impl Records {
        fn new() -> Self {
            let mut accessor = node(
                "method:amount",
                NodeKind::Method,
                "p::Money::amount",
                (2, 2),
            );
            accessor.docstring = Some(super::IMPLICIT_RECORD_ACCESSOR_DOC.to_string());
            accessor.decorators = vec![super::RECORD_ACCESSOR_DECORATOR.to_string()];
            Self {
                nodes: vec![
                    node("class:money", NodeKind::Class, "p::Money", (2, 4)),
                    accessor,
                ],
            }
        }
    }

    impl ResolutionContext for Records {
        fn get_nodes_in_file(&self, file_path: &str) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|node| node.file_path == file_path)
                .cloned()
                .collect()
        }
        fn get_nodes_by_name(&self, name: &str) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|node| node.name == name)
                .cloned()
                .collect()
        }
        fn get_nodes_by_qualified_name(&self, _qualified_name: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_nodes_by_kind(&self, _kind: NodeKind) -> Vec<Node> {
            Vec::new()
        }
        fn file_exists(&self, _file_path: &str) -> bool {
            false
        }
        fn read_file(&self, _file_path: &str) -> Option<String> {
            None
        }
        fn get_project_root(&self) -> &str {
            "/proj"
        }
        fn get_all_files(&self) -> Vec<String> {
            Vec::new()
        }
        fn get_nodes_by_lower_name(&self, _lower_name: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_node_by_id(&self, id: &str) -> Option<Node> {
            self.nodes.iter().find(|node| node.id == id).cloned()
        }
        fn get_import_mappings(&self, _file_path: &str, _language: Language) -> Vec<ImportMapping> {
            Vec::new()
        }
    }

    fn reference(file_path: &str, line: i64) -> RefView {
        RefView {
            row_id: None,
            from_node_id: "method:caller".to_string(),
            reference_name: "amount".to_string(),
            reference_kind: EdgeKind::Calls,
            line,
            column: 4,
            file_path: file_path.to_string(),
            language: Language::Java,
            is_function_ref: false,
            reference_subkind: None,
        }
    }

    fn landed(by: ResolvedBy, reference: &RefView) -> Option<ResolvedRef> {
        Some(ResolvedRef::new(
            reference.clone(),
            "method:amount".to_string(),
            0.9,
            by,
        ))
    }

    /// Upstream gates the exact-name and fuzzy strategies by their kind, and
    /// every receiver-word guess by its mark; a typed or qualified answer,
    /// and any answer inside the record, stands.
    #[test]
    fn a_name_only_answer_reaches_an_accessor_only_inside_its_record() {
        let context = Records::new();
        let outside = reference("p/Other.java", 3);
        for by in [ResolvedBy::ExactMatch, ResolvedBy::Fuzzy] {
            assert_eq!(
                gate_record_accessor(landed(by, &outside), &outside, &context),
                None,
                "{by:?}"
            );
        }
        let guessed =
            landed(ResolvedBy::InstanceMethod, &outside).map(ResolvedRef::guessed_by_name);
        assert_eq!(gate_record_accessor(guessed, &outside, &context), None);
        for by in [
            ResolvedBy::InstanceMethod,
            ResolvedBy::QualifiedName,
            ResolvedBy::FunctionRef,
        ] {
            assert!(
                gate_record_accessor(landed(by, &outside), &outside, &context).is_some(),
                "{by:?}"
            );
        }
        let inside = reference("p/Money.java", 3);
        assert!(
            gate_record_accessor(landed(ResolvedBy::ExactMatch, &inside), &inside, &context)
                .is_some()
        );
        // Below the record in its own file is outside it.
        let below = reference("p/Money.java", 9);
        assert_eq!(
            gate_record_accessor(landed(ResolvedBy::ExactMatch, &below), &below, &context),
            None
        );
    }
}
