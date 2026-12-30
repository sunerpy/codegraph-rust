//! A JSX tag naming a local of the component it is written in (upstream
//! #2442, #2676).
//!
//! `(Widget, index) => <Widget />` and outline's `const Content = variant ===
//! "dropdown" ? DropdownMenu.SubContent : ContextMenu.SubContent; … <Content
//! />` render the value the component binds, never a same-named component of
//! another file. A tag whose name its component binds itself (a parameter, a
//! plain `const` / `let` / `var` by the tag's line, or a name it destructures
//! from a value or its props), or a function around the component binds,
//! renders only a component, function or class that function declares
//! inside itself (`const Row = ({ row }) => <tr />; … <Row />`), else
//! nothing ([`crate::jsx_scopes::binder`]). A tag above the local keeps the
//! outer one.
//!
//! Upstream reads tags off the parent's text with a pattern, so it also had
//! to skip a name written in a type argument or parameter list
//! (`useState<User>()`, `<PaginatedList<Document>`, `<Entry extends Base>(…)
//! =>`); the walker emits a tag's reference from the syntax tree, where those
//! are no tags.
//!
//! A JavaScript file's tags are references too (W7-28, OD-B46), and there
//! the tag rules read only a tag ([`is_javascript_tag`]): colby's jsx-render
//! pass reads the tags of every file that can write JSX, while its Pattern 1
//! reads no reference of a JavaScript file.

use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};

use crate::types::{RefView, ResolutionContext, ResolvedRef};

/// `result` for a JSX tag's reference, unless a binding around the tag holds
/// its name ([`crate::jsx_scopes::binder`]): then a component that binding's
/// function declares inside itself, or nothing.
pub(crate) fn gate_jsx_local_tag(
    result: Option<ResolvedRef>,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let result = result?;
    if reference.reference_kind != EdgeKind::References
        || !matches!(
            reference.language,
            Language::Tsx | Language::Jsx | Language::JavaScript
        )
        || !is_tag_at(reference, context)
    {
        return Some(result);
    }
    let name = reference.reference_name.as_str();
    let Some(binder) = crate::jsx_scopes::binder(name, reference, context) else {
        return Some(result);
    };
    declared_inside(result, name, &binder, context)
}

/// What a tag renders when `binder` binds its name: `result` when its
/// target lies where the binder declares (its node's lines, or, for a tag
/// the file or a top-level value owns, where a node the binding in force
/// declares starts), else the first (by line, column and id) component,
/// function or class of the name declared there, else nothing (upstream
/// `declaredInside`, which takes the first in its lookup's order and reads
/// the owner's lines). Any other local is no node, and a same-named
/// component elsewhere is only a guess at what it holds.
fn declared_inside(
    result: ResolvedRef,
    name: &str,
    binder: &crate::jsx_scopes::Binder,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let owner = &binder.node;
    let facts = binder
        .declares_at
        .as_ref()
        .and_then(|_| context.source_facts(&owner.file_path));
    let inside = |node: &Node| {
        node.id != owner.id
            && node.file_path == owner.file_path
            && match &binder.declares_at {
                Some(starts) => facts
                    .as_deref()
                    .and_then(|facts| crate::jsx_scopes::node_offset(node, facts))
                    .is_some_and(|at| starts.contains(&at)),
                None => node.start_line >= owner.start_line && node.start_line <= owner.end_line,
            }
    };
    if context
        .get_node_by_id_shared(&result.target_node_id)
        .is_some_and(|target| inside(&target))
    {
        return Some(result);
    }
    let inner = context
        .get_nodes_in_file_shared(&owner.file_path)
        .into_iter()
        .filter(|node| {
            node.name == name
                && matches!(
                    node.kind,
                    NodeKind::Component | NodeKind::Function | NodeKind::Class
                )
                && inside(node)
        })
        .min_by(|a, b| {
            (a.start_line, a.start_column, &a.id).cmp(&(b.start_line, b.start_column, &b.id))
        })?;
    Some(ResolvedRef {
        target_node_id: inner.id.clone(),
        ..result
    })
}

/// Whether `reference` is a JSX tag of a JavaScript file (W7-28, OD-B61): a
/// `references` reference, no function value, written right after a `<`.
/// It is the one reference of a JavaScript file React's component rules
/// read, as colby finds a tag's child by those rules in its jsx-render pass
/// and its Pattern 1 reads only tsx and jsx references.
pub(crate) fn is_javascript_tag(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    reference.language == Language::JavaScript
        && reference.reference_kind == EdgeKind::References
        && !reference.is_function_ref
        && is_tag_at(reference, context)
}

/// Whether `reference` is a JSX tag of a `.tsx`, `.jsx` or `.js` file: a
/// `references` reference, no function value, written right after a `<`.
/// [`gate_jsx_local_tag`] judges what its component binds (B-TS7 leaves a
/// tag to it: the jsx-render pass reads a parent's tags by name, as
/// colby's reads them off the parent's text).
pub(crate) fn is_jsx_tag(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    reference.reference_kind == EdgeKind::References
        && !reference.is_function_ref
        && matches!(
            reference.language,
            Language::Tsx | Language::Jsx | Language::JavaScript
        )
        && is_tag_at(reference, context)
}

/// Whether the reference is a JSX tag's name: written right after `<`, a
/// plain name (not `<Menu.Item`).
fn is_tag_at(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return false;
    };
    let Some(text) = usize::try_from(reference.line)
        .ok()
        .and_then(|line| line.checked_sub(1))
        .and_then(|index| facts.raw_line(index))
    else {
        return false;
    };
    let Ok(column) = usize::try_from(reference.column) else {
        return false;
    };
    let (Some(before), Some(rest)) = (text.get(..column), text.get(column..)) else {
        return false;
    };
    before.ends_with('<')
        && rest
            .strip_prefix(reference.reference_name.as_str())
            .is_some_and(|after| {
                !after.starts_with(|c: char| {
                    c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '.')
                })
            })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use super::*;
    use crate::source_facts::SourceFacts;
    use crate::types::{ImportMapping, ResolvedBy};

    /// One file's text and the nodes of a project, listed in a given order;
    /// its source facts are kept, as a resolution run keeps them.
    #[derive(Default)]
    struct Ctx {
        files: HashMap<String, String>,
        facts: std::cell::RefCell<HashMap<String, Arc<SourceFacts>>>,
        nodes: Vec<Node>,
    }

    impl ResolutionContext for Ctx {
        fn get_nodes_in_file(&self, file_path: &str) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|n| n.file_path == file_path)
                .cloned()
                .collect()
        }
        fn get_nodes_by_name(&self, name: &str) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|n| n.name == name)
                .cloned()
                .collect()
        }
        fn get_nodes_by_qualified_name(&self, q: &str) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|n| n.qualified_name == q)
                .cloned()
                .collect()
        }
        fn get_nodes_by_kind(&self, kind: NodeKind) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|n| n.kind == kind)
                .cloned()
                .collect()
        }
        fn file_exists(&self, file_path: &str) -> bool {
            self.files.contains_key(file_path)
        }
        fn read_file(&self, file_path: &str) -> Option<String> {
            self.files.get(file_path).cloned()
        }
        fn source_facts(&self, file_path: &str) -> Option<Arc<SourceFacts>> {
            let text = self.files.get(file_path)?;
            Some(Arc::clone(
                self.facts
                    .borrow_mut()
                    .entry(file_path.to_string())
                    .or_insert_with(|| Arc::new(SourceFacts::new(Arc::from(text.as_str())))),
            ))
        }
        fn get_project_root(&self) -> &str {
            "/project"
        }
        fn get_all_files(&self) -> Vec<String> {
            self.files.keys().cloned().collect()
        }
        fn get_nodes_by_lower_name(&self, lower: &str) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|n| n.name.to_lowercase() == lower)
                .cloned()
                .collect()
        }
        fn get_node_by_id(&self, id: &str) -> Option<Node> {
            self.nodes.iter().find(|n| n.id == id).cloned()
        }
        fn get_import_mappings(&self, _file: &str, _l: Language) -> Vec<ImportMapping> {
            Vec::new()
        }
    }

    fn node(
        kind: NodeKind,
        name: &str,
        file: &str,
        lines: (i64, i64),
        columns: (i64, i64),
    ) -> Node {
        Node {
            id: format!("{}:{file}:{name}:{}", kind.as_str(), lines.0),
            kind,
            name: name.to_string(),
            qualified_name: name.to_string(),
            file_path: file.to_string(),
            language: Language::Tsx,
            start_line: lines.0,
            end_line: lines.1,
            start_column: columns.0,
            end_column: columns.1,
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

    /// The gate's answer for `name`'s tag at `line` and `column` of
    /// `file`, from `from`, whose name resolution reached `target`.
    fn gated(
        ctx: &Ctx,
        name: &str,
        file: &str,
        from: &Node,
        at: (i64, i64),
        target: &Node,
    ) -> Option<String> {
        let reference = RefView {
            row_id: None,
            from_node_id: from.id.clone(),
            reference_name: name.to_string(),
            reference_kind: EdgeKind::References,
            line: at.0,
            column: at.1,
            file_path: file.to_string(),
            language: Language::Tsx,
            is_function_ref: false,
            reference_subkind: None,
        };
        let result = ResolvedRef::new(
            reference.clone(),
            target.id.clone(),
            0.9,
            ResolvedBy::ExactMatch,
        );
        gate_jsx_local_tag(Some(result), &reference, ctx).map(|result| result.target_node_id)
    }

    /// A component that destructures a tag's name renders the first of the
    /// components of that name it declares (by line), whichever order the
    /// file's nodes come in, and nothing when it declares none.
    #[test]
    fn a_destructured_tag_renders_the_first_component_its_binder_declares_in_any_order() {
        let file = "src/Grid.tsx";
        let text = "export function Grid({ Cell }) {\n  if (a) { function Cell() { return 1; } }\n  function Cell() { return 2; }\n  return <Cell />;\n}\nexport function List({ Row }) {\n  return <Row />;\n}\n";
        let grid = node(NodeKind::Function, "Grid", file, (1, 5), (0, 1));
        let first = node(NodeKind::Function, "Cell", file, (2, 2), (11, 40));
        let second = node(NodeKind::Function, "Cell", file, (3, 3), (2, 31));
        let list = node(NodeKind::Function, "List", file, (6, 8), (0, 1));
        let decoy_cell = node(NodeKind::Function, "Cell", "lib/Cell.tsx", (1, 1), (0, 10));
        let decoy_row = node(NodeKind::Function, "Row", "lib/Row.tsx", (1, 1), (0, 10));
        let nodes = vec![
            grid.clone(),
            first.clone(),
            second.clone(),
            list.clone(),
            decoy_cell.clone(),
            decoy_row.clone(),
        ];
        let mut reversed = nodes.clone();
        reversed.reverse();
        for order in [nodes, reversed] {
            let ctx = Ctx {
                files: HashMap::from([(file.to_string(), text.to_string())]),
                nodes: order,
                ..Ctx::default()
            };
            assert_eq!(
                gated(&ctx, "Cell", file, &grid, (4, 10), &decoy_cell),
                Some(first.id.clone())
            );
            assert_eq!(
                gated(&ctx, "Cell", file, &grid, (4, 10), &second),
                Some(second.id.clone())
            );
            assert_eq!(gated(&ctx, "Row", file, &list, (7, 10), &decoy_row), None);
        }
    }

    /// A tag the file owns, whose name a test callback's stub binds,
    /// renders the stub the binding in force declares (the innermost block
    /// holding the tag), not the file's first of the name, whichever order
    /// the file's nodes come in.
    #[test]
    fn a_tag_a_callback_binds_renders_the_stub_of_its_own_block_in_any_order() {
        let file = "src/two.test.tsx";
        let text = "import { it } from \"vitest\";\nimport { Card } from \"./Card\";\nit(\"first\", () => {\n  const Card = () => <i />;\n  render(<Card />);\n});\nit(\"second\", () => {\n  function Card() { return <b />; }\n  render(<Card />);\n});\ndescribe(\"d\", () => {\n  const Card = () => <i />;\n  it(\"x\", () => {\n    const Card = () => <b />;\n    render(<Card />);\n  });\n});\n";
        let owner = node(NodeKind::File, "two.test.tsx", file, (1, 17), (0, 0));
        let first = node(NodeKind::Function, "Card", file, (4, 4), (8, 26));
        let second = node(NodeKind::Function, "Card", file, (8, 8), (2, 35));
        let outer = node(NodeKind::Function, "Card", file, (12, 12), (8, 26));
        let inner = node(NodeKind::Function, "Card", file, (14, 14), (10, 28));
        let decoy = node(NodeKind::Function, "Card", "src/Card.tsx", (1, 1), (0, 10));
        let nodes = vec![
            owner.clone(),
            first.clone(),
            second.clone(),
            outer.clone(),
            inner.clone(),
            decoy.clone(),
        ];
        let mut reversed = nodes.clone();
        reversed.reverse();
        for order in [nodes, reversed] {
            let ctx = Ctx {
                files: HashMap::from([(file.to_string(), text.to_string())]),
                nodes: order,
                ..Ctx::default()
            };
            for (line, column, want) in [(5, 10, &first), (9, 10, &second), (15, 12, &inner)] {
                assert_eq!(
                    gated(&ctx, "Card", file, &owner, (line, column), &decoy),
                    Some(want.id.clone()),
                    "line {line}"
                );
            }
        }
    }

    /// A tag the file owns renders only a node the binding in force itself
    /// declares (one starting at its keyword, its name or the value it
    /// assigns, as the extractor places a node): not an earlier test's stub
    /// in the block it holds through, not a nested function's or an
    /// object's property function of the name; a binding with no node of
    /// its own renders nothing, whichever order the file's nodes come in.
    #[test]
    fn a_tag_renders_only_a_stub_its_binding_in_force_declares_in_any_order() {
        let file = "src/n.test.tsx";
        let text = "import { describe, it, vi } from \"vitest\";\ndescribe(\"q\", () => {\n  it(\"a\", () => {\n    const Card = () => <b />;\n    render(<Card />);\n  });\n  const Card = () => <i />;\n  it(\"b\", () => {\n    render(<Card />);\n  });\n});\ndescribe(\"l\", () => {\n  let Tile: any;\n  it(\"a\", () => {\n    function Tile() { return <b />; }\n    render(<Tile />);\n  });\n  it(\"b\", () => {\n    render(<Tile />);\n  });\n});\nit(\"o\", () => {\n  const Chip = vi.fn();\n  const fixtures = { Chip: () => <b /> };\n  render(<Chip />);\n});\nit(\"n\", () => {\n  const Pane = vi.fn();\n  const helper = () => {\n    function Pane() { return <b />; }\n    return <Pane />;\n  };\n  render(<Pane />);\n});\n";
        let owner = node(NodeKind::File, "n.test.tsx", file, (1, 34), (0, 0));
        // Placed as the extractor places them: an arrow's node at the
        // value, a declaration's at its keyword.
        let nested = node(NodeKind::Function, "Card", file, (4, 4), (17, 28));
        let card = node(NodeKind::Function, "Card", file, (7, 7), (15, 26));
        let tile = node(NodeKind::Function, "Tile", file, (15, 15), (4, 37));
        let chip = node(NodeKind::Function, "Chip", file, (24, 24), (27, 38));
        let helper = node(NodeKind::Function, "helper", file, (29, 32), (17, 3));
        let pane = node(NodeKind::Function, "Pane", file, (30, 30), (4, 37));
        let decoys: Vec<Node> = ["Card", "Tile", "Chip", "Pane"]
            .into_iter()
            .map(|name| node(NodeKind::Function, name, "src/lib.tsx", (1, 1), (0, 10)))
            .collect();
        let mut nodes = vec![
            owner.clone(),
            nested.clone(),
            card.clone(),
            tile.clone(),
            chip.clone(),
            helper,
            pane,
        ];
        nodes.extend(decoys.iter().cloned());
        let mut reversed = nodes.clone();
        reversed.reverse();
        let decoy = |name: &str| decoys.iter().find(|node| node.name == name).unwrap();
        for order in [nodes, reversed] {
            let ctx = Ctx {
                files: HashMap::from([(file.to_string(), text.to_string())]),
                nodes: order,
                ..Ctx::default()
            };
            for (name, line, column, want) in [
                ("Card", 5, 12, Some(&nested)),
                ("Card", 9, 12, Some(&card)),
                ("Tile", 16, 12, Some(&tile)),
                ("Tile", 19, 12, None),
                ("Chip", 25, 10, None),
                ("Pane", 33, 10, None),
            ] {
                assert_eq!(
                    gated(&ctx, name, file, &owner, (line, column), decoy(name)),
                    want.map(|node| node.id.clone()),
                    "{name} line {line}"
                );
            }
        }
    }
}
