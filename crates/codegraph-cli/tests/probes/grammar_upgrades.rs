//! What the grammar crate upgrades keep: each probe pins a tree shape a
//! grammar version changes, through the real pipeline, so the walker change
//! that follows an upgrade is held to the graph the previous grammar gave.

use super::support::{Graph, Project};

/// The lines of the `kind` edges from nodes matching `source` to nodes
/// matching `target`, sorted.
fn edge_lines(graph: &Graph, source: &str, kind: &str, target: &str) -> Vec<i64> {
    let mut lines: Vec<i64> = graph
        .edges_matching(source, kind, target)
        .iter()
        .filter_map(|edge| edge.line)
        .collect();
    lines.sort_unstable();
    lines
}

/// tree-sitter-swift 0.7.4 parses a member call written after an infix `+`,
/// `-` or `*`, or after a prefix `-` or `!`, as a call of the operator
/// expression whose right operand is the member access (`a + b.c()` is
/// `(a + b.c)()`); 0.7.3 parsed it as a member access on the operator
/// expression (`(a + b).c()`). Either way the call links the method it names.
#[test]
fn swift_a_member_call_after_an_operator_links_what_it_calls() {
    let project = Project::new()
        .file(
            "Sources/App/Run.swift",
            "final class Box {\n    func c() -> Int { 1 }\n}\n\nfinal class Flag {\n    func b() -> Bool { true }\n}\n\nfunc run(a: Int, box: Box, flag: Flag) -> Int {\n    let sum = a + box.c()\n    let product = a * box.c()\n    let difference = a - box.c()\n    let negated = -box.c()\n    let inverted = !flag.b()\n    return inverted ? sum : product + difference + negated\n}\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(
        edge_lines(graph, "function run", "calls", "method Box::c"),
        [10, 11, 12, 13],
        "{report}"
    );
    assert_eq!(
        edge_lines(graph, "function run", "calls", "method Flag::b"),
        [14],
        "{report}"
    );
    assert!(
        graph
            .unresolved
            .iter()
            .all(|reference| reference.reference_kind != "calls"),
        "{report}"
    );
}

/// A cfscript `include "x.cfm";` at a component's top level or in a
/// `<cfscript>` block is an import of that file, in tree-sitter-cfml 0.26.43
/// and 0.26.47 alike: both give the statement its `string` as a direct
/// child. One in a function body is not read as an import (upstream #2838,
/// a later package).
#[test]
fn cfml_an_include_statement_imports_the_file_it_names() {
    let project = Project::new()
        .file(
            "Page.cfc",
            "component {\n    include \"helpers.cfm\";\n    function run() {\n        include \"helpers.cfm\";\n        return helperA();\n    }\n}\n",
        )
        .file(
            "index.cfm",
            "<cfscript>\ninclude \"helpers.cfm\";\nwriteOutput(helperA());\n</cfscript>\n",
        )
        .file(
            "helpers.cfm",
            "<cfscript>\nfunction helperA() { return 1; }\n</cfscript>\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    let mut imports: Vec<(String, String, i64)> = graph
        .nodes
        .iter()
        .filter(|node| node.kind == "import")
        .map(|node| {
            (
                node.file_path.clone(),
                node.qualified_name.clone(),
                node.start_line,
            )
        })
        .collect();
    imports.sort();
    assert_eq!(
        imports,
        [
            ("Page.cfc".to_string(), "Page::helpers.cfm".to_string(), 2),
            ("index.cfm".to_string(), "helpers.cfm".to_string(), 2),
        ],
        "{report}"
    );
    assert_eq!(
        edge_lines(graph, "class Page.cfc::Page", "imports", "file:helpers.cfm"),
        [2],
        "{report}"
    );
    assert_eq!(
        edge_lines(graph, "file:index.cfm", "imports", "file:helpers.cfm"),
        [2],
        "{report}"
    );
    assert_eq!(
        edge_lines(graph, "method Page::run", "calls", "function helperA"),
        [5],
        "{report}"
    );
}
