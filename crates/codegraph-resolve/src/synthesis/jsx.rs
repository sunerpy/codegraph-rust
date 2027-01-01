//! The JSX render pass (upstream `reactJsxChildEdges` at `e8ddc4e2`, built
//! on the base graph as OD-A4 decided): a function, method or component
//! that renders `<Child />` links to what the tag's static `references` edge
//! reaches (`jsx-render`). The tags and their targets are the base graph's;
//! only a tag's position is checked against the file text. The pass reads
//! tsx, jsx and JavaScript files, upstream's `JSX_FAMILY` (W7-28).
//!
//! A wrapper component with no render function of its own (`styled(Base)`,
//! `memo(Base)`) renders the component it wraps, with no tag to read
//! (upstream #2738's `wrapped` edges): in any TS/JS file a wrapper call is
//! written in ([`JSX_WRAPPER_GATE`]), the name its declaration hands over
//! ([`wrapped_component_name`]) binds only to what the file declares under
//! it at its top or to the project module the file imports it from
//! ([`resolve_via_import`], the import resolver's own reading of a default
//! or a named export), read through the view.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use codegraph_core::types::{Edge, EdgeKind, Language, Node, NodeKind};
use serde_json::json;

use super::dispatch::synthesized;
use super::footprint::TextGate;
use super::stage::View;
use crate::frameworks::js_scan::is_js_space;
use crate::frameworks::react::wrapped_component_name;
use crate::import_resolver::resolve_via_import;
use crate::js_call_scope::JsScopeFile;
use crate::name_matcher::crosses_code_boundary;
use crate::types::RefView;

/// The children one parent links at most (upstream `MAX_JSX_CHILDREN`).
const MAX_CHILDREN: usize = 30;
/// The kinds that render the tags their whole line range holds.
const PARENT_KINDS: [NodeKind; 3] = [NodeKind::Function, NodeKind::Method, NodeKind::Component];
/// The kinds of a top-level value that renders the tags it owns.
const VALUE_KINDS: [NodeKind; 2] = [NodeKind::Constant, NodeKind::Variable];
/// The kinds a tag renders: upstream's components, functions and classes,
/// and the values it reads as components. Not a method, which a tag's
/// static reference reaches only through a name match.
const CHILD_KINDS: [NodeKind; 5] = [
    NodeKind::Component,
    NodeKind::Function,
    NodeKind::Class,
    NodeKind::Constant,
    NodeKind::Variable,
];

/// Upstream's gate (`has(...JS_FAMILY)`): the index has JavaScript or
/// TypeScript files.
pub(super) fn gate(languages: &HashSet<Language>) -> bool {
    [
        Language::TypeScript,
        Language::JavaScript,
        Language::Tsx,
        Language::Jsx,
    ]
    .iter()
    .any(|language| languages.contains(language))
}

/// The JSX pass's per-file check (upstream's JSX-file gate): a tsx, jsx or
/// JavaScript file holding a `</` or a `/>`. No JSX element is written
/// without one, so a file holding neither has no tag, and its nodes and
/// edges go unread (most of a large project's `.js` files).
pub(super) static JSX_GATE: TextGate = TextGate {
    name: "jsx",
    scope: |_, language| {
        matches!(
            language,
            Language::Tsx | Language::Jsx | Language::JavaScript
        )
    },
    check: |input| input.text.contains("</") || input.text.contains("/>"),
};

/// The wrapper pass's per-file check (upstream `WRAPPER_CALL_RE`,
/// `\b(?:styled|memo|forwardRef)\s*\(\s*[A-Z]`): a TypeScript, TSX,
/// JavaScript or JSX file that calls a wrapper on a capitalized name. A
/// styles `.ts` file declares wrappers with no markup of its own, so the
/// gate is not [`JSX_GATE`]'s.
pub(super) static JSX_WRAPPER_GATE: TextGate = TextGate {
    name: "jsx-wrapper",
    scope: |_, language| {
        matches!(
            language,
            Language::TypeScript | Language::Tsx | Language::JavaScript | Language::Jsx
        )
    },
    check: |input| has_wrapper_call(input.text),
};

/// Whether `text` holds `styled`, `memo` or `forwardRef` as a word, then
/// `(` and a capital, whitespace allowed between them.
fn has_wrapper_call(text: &str) -> bool {
    let bytes = text.as_bytes();
    ["styled", "memo", "forwardRef"].iter().any(|word| {
        text.match_indices(word).any(|(at, _)| {
            let before_is_word = at > 0
                && bytes
                    .get(at - 1)
                    .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_');
            if before_is_word {
                return false;
            }
            let rest = text[at + word.len()..].trim_start_matches(is_js_space);
            rest.strip_prefix('(').is_some_and(|rest| {
                rest.trim_start_matches(is_js_space)
                    .starts_with(|c: char| c.is_ascii_uppercase())
            })
        })
    })
}

/// One JSX tag: where it is, its name, the node its static reference comes
/// from and the node that reference reaches.
struct Tag {
    line: i64,
    col: i64,
    name: String,
    source: String,
    target: String,
}

/// JSX children (`reactJsxChildEdges`): each function, method or component
/// links to what the tags in its line range render, a top-level value or
/// the file to what the tags it owns render, at most [`MAX_CHILDREN`] a
/// parent.
pub(super) fn jsx_render_edges(view: &View<'_>) -> Result<Vec<Edge>> {
    let mut edges = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    wrapped_edges(view, &mut edges, &mut seen)?;
    let mut targets: HashMap<String, Option<Node>> = HashMap::new();
    // The files that can write JSX (upstream `JSX_FAMILY`): tsx, jsx and
    // JavaScript, whose tags the walker records (`extract_jsx_component_ref`,
    // W7-28).
    for (file, content) in view.gated_texts(&JSX_GATE, 0, |_| true)? {
        #[cfg(test)]
        tests::note_read(&file);
        let nodes = view.nodes_in_file(&file)?;
        let starts = line_starts(&content);
        let mut tags = Vec::new();
        for node in &nodes {
            for edge in view.edges_from(&node.id, EdgeKind::References)? {
                let (Some(line), Some(col)) = (edge.line, edge.col) else {
                    continue;
                };
                if let Some(name) = tag_at(&content, &starts, line, col) {
                    tags.push(Tag {
                        line,
                        col,
                        name: name.to_string(),
                        source: node.id.clone(),
                        target: edge.target.clone(),
                    });
                }
            }
        }
        if tags.is_empty() {
            continue;
        }
        tags.sort_by_key(|tag| (tag.line, tag.col));

        // A line a function, method, component or class spans is theirs;
        // the others belong to the value or the file the syntax tree gives
        // them to.
        let held = |line: i64| {
            nodes.iter().any(|node| {
                (PARENT_KINDS.contains(&node.kind) || node.kind == NodeKind::Class)
                    && node.start_line <= line
                    && line <= node.end_line
            })
        };
        let mut parents: Vec<(&Node, Vec<&Tag>)> = Vec::new();
        for node in nodes
            .iter()
            .filter(|node| PARENT_KINDS.contains(&node.kind))
        {
            let spanned = tags
                .iter()
                .filter(|tag| node.start_line <= tag.line && tag.line <= node.end_line)
                .collect();
            parents.push((node, spanned));
        }
        for node in nodes.iter().filter(|node| VALUE_KINDS.contains(&node.kind)) {
            parents.push((node, owned(&tags, node, &held)));
        }
        if let Some(node) = nodes.iter().find(|node| node.kind == NodeKind::File) {
            parents.push((node, owned(&tags, node, &held)));
        }

        for (parent, tags) in parents {
            let mut added = 0;
            let mut names: HashSet<&str> = HashSet::new();
            for tag in tags {
                if added >= MAX_CHILDREN {
                    break;
                }
                if !names.insert(&tag.name) {
                    continue;
                }
                if !targets.contains_key(&tag.target) {
                    targets.insert(tag.target.clone(), view.node(&tag.target)?);
                }
                let Some(child) = targets[&tag.target].as_ref() else {
                    continue;
                };
                if !CHILD_KINDS.contains(&child.kind)
                    || child.id == parent.id
                    || crosses_code_boundary(parent.language, child.language)
                    || !seen.insert((parent.id.clone(), child.id.clone()))
                {
                    continue;
                }
                edges.push(synthesized(
                    parent,
                    child,
                    EdgeKind::Calls,
                    parent.start_line,
                    json!({"synthesizedBy": "jsx-render", "via": tag.name}),
                ));
                added += 1;
            }
        }
    }
    Ok(edges)
}

/// A wrapper component renders the component it wraps (upstream #2738):
/// outline's `const NudeButton = styled(ActionButton)…`, a `memo(Button)`.
/// Without the link a render flow through it ends at the wrapper. The name
/// its declaration hands over binds to the file's own top-level
/// declaration of it (a component, function, class or value no function,
/// method, component, class or value holds, so an object's property
/// function is its value's; the first by position), else to what
/// the file's import of it resolves to in the project, so a package's
/// `styled(Link)`, a path no resolver follows, a name the file destructures
/// and a name only a function's local or a block's declares render
/// nothing. Each wrapper's declaration is read once, and the file's
/// top-level nodes at most once: the work grows with the wrappers' text,
/// the file's text and its nodes.
fn wrapped_edges(
    view: &View<'_>,
    edges: &mut Vec<Edge>,
    seen: &mut HashSet<(String, String)>,
) -> Result<()> {
    let files = view.gated_texts(&JSX_WRAPPER_GATE, 0, |_| true)?;
    if files.is_empty() {
        return Ok(());
    }
    let context = view.context();
    for (file, content) in files {
        let nodes = view.nodes_in_file(&file)?;
        let top = std::cell::OnceCell::new();
        for wrapper in nodes.iter().filter(|node| {
            node.kind == NodeKind::Component
                && matches!(
                    node.language,
                    Language::TypeScript | Language::Tsx | Language::JavaScript | Language::Jsx
                )
        }) {
            let Some(name) = wrapped_component_name(wrapper, &context) else {
                continue;
            };
            let declared = nodes
                .iter()
                .filter(|node| {
                    node.name == name
                        && node.id != wrapper.id
                        && CHILD_KINDS.contains(&node.kind)
                        && top
                            .get_or_init(|| top_level_ids(&nodes, &file, &content))
                            .contains(node.id.as_str())
                })
                .min_by(|a, b| {
                    (a.start_line, a.start_column, &a.id).cmp(&(
                        b.start_line,
                        b.start_column,
                        &b.id,
                    ))
                })
                .cloned();
            let child = match declared {
                Some(node) => Some(node),
                None => {
                    let reference = RefView {
                        row_id: None,
                        from_node_id: wrapper.id.clone(),
                        reference_name: name.clone(),
                        reference_kind: EdgeKind::References,
                        line: wrapper.start_line,
                        column: wrapper.start_column,
                        file_path: file.clone(),
                        language: wrapper.language,
                        is_function_ref: false,
                        reference_subkind: None,
                    };
                    match resolve_via_import(&reference, &context) {
                        Some(resolved) => view.node(&resolved.target_node_id)?,
                        None => None,
                    }
                }
            };
            let Some(child) = child.filter(|child| {
                CHILD_KINDS.contains(&child.kind)
                    && child.id != wrapper.id
                    && !crosses_code_boundary(wrapper.language, child.language)
            }) else {
                continue;
            };
            if !seen.insert((wrapper.id.clone(), child.id.clone())) {
                continue;
            }
            edges.push(synthesized(
                wrapper,
                &child,
                EdgeKind::Calls,
                wrapper.start_line,
                json!({"synthesizedBy": "jsx-render", "via": name, "wrapped": true}),
            ));
        }
    }
    Ok(())
}

/// The ids of the nodes no function, method, component, class, constant or
/// variable of their file holds (by line and column; one spanning exactly
/// what a node spans holds nothing) and, where the file's brackets read
/// soundly ([`outer_bracket_groups`]), that start outside every bracket
/// group: the file's top-level declarations, not a top-level object's
/// property function, nor a TS namespace's member or a declaration in an
/// `if` or a bare block, which no node holds. One sort and one sweep: a
/// node is held when a holder starting at or before it ends at or after
/// it; each node's start is looked up in the groups by halving.
fn top_level_ids<'n>(nodes: &'n [Node], file: &str, content: &str) -> HashSet<&'n str> {
    let groups = outer_bracket_groups(file, content);
    let starts = line_starts(content);
    let outside = |node: &Node| {
        let Some(groups) = &groups else {
            return true;
        };
        let at = usize::try_from(node.start_line - 1)
            .ok()
            .and_then(|line| starts.get(line))
            .zip(usize::try_from(node.start_column).ok())
            .map(|(start, column)| start + column);
        at.is_some_and(|at| {
            let index = groups.partition_point(|&(open, _)| open < at);
            index == 0 || groups[index - 1].1 < at
        })
    };
    let span = |node: &Node| {
        (
            (node.start_line, node.start_column),
            (node.end_line, node.end_column),
        )
    };
    let mut order: Vec<&Node> = nodes.iter().collect();
    order.sort_by(|a, b| {
        let (a, b) = (span(a), span(b));
        a.0.cmp(&b.0).then(b.1.cmp(&a.1))
    });
    let mut top = HashSet::new();
    let mut reach = None;
    for same in order.chunk_by(|a, b| span(a) == span(b)) {
        let end = span(same[0]).1;
        if reach.is_none_or(|reach| reach < end) {
            top.extend(
                same.iter()
                    .filter(|node| outside(node))
                    .map(|node| node.id.as_str()),
            );
        }
        if same
            .iter()
            .any(|node| CHILD_KINDS.contains(&node.kind) || PARENT_KINDS.contains(&node.kind))
        {
            reach = reach.max(Some(end));
        }
    }
    top
}

/// The outermost bracket groups (`(…)`, `[…]` and `{…}`) of `content`'s
/// code with its comments and literals blanked ([`JsScopeFile`]), each as
/// its opener's and closer's offsets, in order: one pass over the file.
/// `None` where that reading is not the file's own: its blocks are unsound
/// ([`JsScopeFile::blocks_are_sound`]) or its brackets do not pair by
/// depth, as when an apostrophe hides a `)`.
fn outer_bracket_groups(file: &str, content: &str) -> Option<Vec<(usize, usize)>> {
    let scope = JsScopeFile::read(file, content).filter(JsScopeFile::blocks_are_sound)?;
    let mut groups = Vec::new();
    let mut depth = 0usize;
    for (at, byte) in scope.code().bytes().enumerate() {
        match byte {
            b'(' | b'[' | b'{' => {
                if depth == 0 {
                    groups.push((at, at));
                }
                depth += 1;
            }
            b')' | b']' | b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    groups.last_mut()?.1 = at;
                }
            }
            _ => {}
        }
    }
    (depth == 0).then_some(groups)
}

/// The tags `owner` (a top-level value or the file) holds: those on lines no
/// function, method, component or class spans whose reference it makes.
fn owned<'t>(tags: &'t [Tag], owner: &Node, held: &impl Fn(i64) -> bool) -> Vec<&'t Tag> {
    tags.iter()
        .filter(|tag| tag.source == owner.id && !held(tag.line))
        .collect()
}

/// The byte offset each line of `content` starts at.
fn line_starts(content: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(
            content
                .bytes()
                .enumerate()
                .filter(|&(_, byte)| byte == b'\n')
                .map(|(at, _)| at + 1),
        )
        .collect()
}

/// The JSX tag name a reference at `line` and byte column `col` starts, as
/// upstream's `JSX_TAG_RE` reads one: right after a `<`, an ASCII capital
/// and then letters, digits or `_`, followed by whitespace, `/`, `>` or `<`
/// (so a member tag `<Foo.Bar>` is none). A `<` right after an identifier
/// or a `.` opens a type argument (`Array<Box>`), not a tag.
fn tag_at<'t>(content: &'t str, starts: &[usize], line: i64, col: i64) -> Option<&'t str> {
    let start = *starts.get(usize::try_from(line - 1).ok()?)?;
    let at = start.checked_add(usize::try_from(col).ok()?)?;
    let bytes = content.as_bytes();
    if at == 0 || at >= bytes.len() || bytes[at - 1] != b'<' {
        return None;
    }
    if at >= 2
        && (bytes[at - 2].is_ascii_alphanumeric() || matches!(bytes[at - 2], b'_' | b'$' | b'.'))
    {
        return None;
    }
    let rest = &content[at..];
    if !rest.as_bytes()[0].is_ascii_uppercase() {
        return None;
    }
    let len = rest
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        .count();
    let next = rest[len..].chars().next()?;
    (is_js_space(next) || matches!(next, '/' | '>' | '<')).then(|| &rest[..len])
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::synthesis::stage::test_stage;

    thread_local! {
        /// The files whose nodes the pass read on this thread.
        static READ: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    /// Record that the pass read `file`'s nodes.
    pub(super) fn note_read(file: &str) {
        READ.with(|read| read.borrow_mut().push(file.to_string()));
    }

    fn at(content: &str, line: i64, col: i64) -> Option<&str> {
        tag_at(content, &line_starts(content), line, col)
    }

    #[test]
    fn a_tag_is_a_capital_name_right_after_a_lone_angle_bracket() {
        assert_eq!(at("x\n  return <Card />;", 2, 10), Some("Card"));
        assert_eq!(at("(<Row>x</Row>)", 1, 2), Some("Row"));
        assert_eq!(at("<A\u{FEFF}b={1}/>", 1, 1), Some("A"));
        assert_eq!(at("<Card\n/>", 1, 1), Some("Card"));
        // lowercase, member, type argument, generic call, no `<`
        assert_eq!(at("<div />", 1, 1), None);
        assert_eq!(at("<Foo.Bar />", 1, 1), None);
        assert_eq!(at("Array<Box> = []", 1, 6), None);
        assert_eq!(at("foo<Box>(1)", 1, 4), None);
        assert_eq!(at("x.y<Box>", 1, 4), None);
        assert_eq!(at(" Card />", 1, 1), None);
        assert_eq!(at("<Card", 1, 1), None);
    }

    /// Upstream `WRAPPER_CALL_RE`: the wrapper's name as a word, then `(`
    /// and a capital, whitespace between them.
    #[test]
    fn a_wrapper_call_is_its_word_then_a_paren_and_a_capital() {
        for text in [
            "export const A = styled(Base)``;",
            "const M = memo( Button, areEqual);",
            "const F = React.forwardRef(\n  Inner);",
            "x = $memo(Y)",
        ] {
            assert!(has_wrapper_call(text), "{text}");
        }
        for text in [
            "const A = styled.div``;",
            "const c = memo(compute);",
            "const s = mystyled(Base)``;",
            "memoize(Base)",
            "const s = styled('a')``;",
        ] {
            assert!(!has_wrapper_call(text), "{text}");
        }
    }

    #[test]
    fn columns_are_bytes_of_the_line() {
        // `é` is two bytes.
        assert_eq!(at("é <Card />", 1, 4), Some("Card"));
        assert_eq!(at("é <Card />", 1, 3), None);
    }

    /// A store and a project directory holding `files`, each a JavaScript
    /// file recorded with its current stat, with a function node `id` that
    /// spans its first three lines.
    fn javascript_files(
        name: &str,
        files: &[(&str, &str, &str)],
    ) -> (codegraph_store::Store, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "cg-jsx-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = codegraph_store::Store::open(&dir.join("index.db")).unwrap();
        let mut nodes = Vec::new();
        for (path, id, text) in files {
            let on_disk = dir.join(path);
            std::fs::create_dir_all(on_disk.parent().unwrap()).unwrap();
            std::fs::write(&on_disk, text).unwrap();
            let metadata = std::fs::metadata(&on_disk).unwrap();
            store
                .upsert_file(&codegraph_core::types::FileRecord {
                    path: path.to_string(),
                    content_hash: codegraph_core::node_id::hash_content(text),
                    language: Language::JavaScript,
                    size: metadata.len() as i64,
                    modified_at: metadata
                        .modified()
                        .unwrap()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_millis() as i64,
                    indexed_at: 0,
                    node_count: 1,
                    errors: Vec::new(),
                    generated: false,
                })
                .unwrap();
            nodes.push(Node {
                id: id.to_string(),
                kind: NodeKind::Function,
                name: id.to_string(),
                qualified_name: id.to_string(),
                file_path: path.to_string(),
                language: Language::JavaScript,
                start_line: 1,
                end_line: 3,
                start_column: 0,
                end_column: 1,
                docstring: None,
                signature: None,
                visibility: None,
                is_exported: true,
                is_async: false,
                is_static: false,
                is_abstract: false,
                decorators: Vec::new(),
                type_parameters: Vec::new(),
                return_type: None,
                updated_at: 0,
            });
        }
        store.upsert_nodes(&nodes).unwrap();
        (store, dir)
    }

    /// W7-28: the pass reads a JavaScript file's tags as a tsx or jsx
    /// file's, and skips a file whose text holds neither `</` nor `/>`
    /// (colby's JSX-file gate): no JSX element is written without one, so
    /// the gate drops no tag. `B`'s reference sits at a `<Card>` a file
    /// without either holds, which a pass without the gate would read.
    #[test]
    fn a_javascript_file_renders_and_one_without_a_closing_tag_is_skipped() {
        let (mut store, dir) = javascript_files(
            "gate",
            &[
                (
                    "src/card.js",
                    "Card",
                    "export function Card() {\n  return null;\n}\n",
                ),
                (
                    "src/tagged.js",
                    "A",
                    "export function A() {\n  return <Card />;\n}\n",
                ),
                (
                    "src/untagged.js",
                    "B",
                    "export function B() {\n  return <Card>;\n}\n",
                ),
            ],
        );
        let tag = |source: &str| Edge {
            id: None,
            source: source.to_string(),
            target: "Card".to_string(),
            kind: EdgeKind::References,
            metadata: None,
            line: Some(2),
            col: Some(10),
            provenance: None,
        };
        store.insert_edges(&[tag("A"), tag("B")]).unwrap();
        test_stage!(stage, &mut store, &dir, 1 << 20);
        let view = View::new(&stage);
        READ.with(|read| read.borrow_mut().clear());
        let edges = jsx_render_edges(&view).unwrap();
        let ends: Vec<(&str, &str)> = edges
            .iter()
            .map(|edge| (edge.source.as_str(), edge.target.as_str()))
            .collect();
        assert_eq!(ends, [("A", "Card")]);
        // The gate comes before the file's nodes are read.
        assert_eq!(READ.with(|read| read.borrow().clone()), ["src/tagged.js"]);
        drop(view);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
