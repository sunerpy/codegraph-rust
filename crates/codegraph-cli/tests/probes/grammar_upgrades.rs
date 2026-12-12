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

/// tree-sitter-swift 0.7.4 parses a member call written after `try`, `try?`
/// or `try!` and an infix operator as a call of the `try` expression
/// (`try a + b.c()` is `(try a + b.c)()`); 0.7.3 parsed it as a member access
/// on it (`(try a + b).c()`). Either way the call links the method it names.
/// So does the inner call of `try a / b.c() % b.c()` and of
/// `try a + b.c() + b.c()`: it starts where the outer call does, so only an
/// unresolved reference would show it.
#[test]
fn swift_a_member_call_after_try_and_an_operator_links_what_it_calls() {
    let project = Project::new()
        .file(
            "Sources/App/Run.swift",
            "final class Box {\n    func c() throws -> Int { 1 }\n    func d() throws -> Int { 2 }\n    var e: Box { self }\n}\n\nfunc run(a: Int, box: Box) throws -> Int {\n    let sum = try a + box.c()\n    let maybe = try? a + box.c()\n    let forced = try! a + box.c()\n    let product = try a * box.c()\n    let negated = try a + -box.c()\n    let remainder = try a / box.c() % box.c()\n    let chained = try a + box.e.d()\n    let twice = try a + box.c() + box.c()\n    return try a + box.c()\n}\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(
        edge_lines(graph, "function run", "calls", "method Box::c"),
        [8, 9, 10, 11, 12, 13, 15, 16],
        "{report}"
    );
    assert_eq!(
        edge_lines(graph, "function run", "calls", "method Box::d"),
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

/// A member call after `await`, `try await` or `unsafe` and an infix
/// operator: tree-sitter-swift 0.7.4 keeps the call inside the `await` or
/// `unsafe` expression, so it is a call after an operator and links the
/// method it names.
#[test]
fn swift_a_member_call_after_await_or_unsafe_and_an_operator_links_what_it_calls() {
    let project = Project::new()
        .file(
            "Sources/App/Run.swift",
            "final class Box {\n    func c() async -> Int { 1 }\n    func d() async throws -> Int { 2 }\n    func e() -> Int { 3 }\n}\n\nfunc run(a: Int, box: Box) async throws -> Int {\n    let waited = await a + box.c()\n    let tried = try await a + box.d()\n    let raw = unsafe a + box.e()\n    return waited + tried + raw\n}\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(
        edge_lines(graph, "function run", "calls", "method Box::c"),
        [8],
        "{report}"
    );
    assert_eq!(
        edge_lines(graph, "function run", "calls", "method Box::d"),
        [9],
        "{report}"
    );
    assert_eq!(
        edge_lines(graph, "function run", "calls", "method Box::e"),
        [10],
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

/// A C# 14 extension block, `extension(string text) { … }` in a static
/// class, as tree-sitter-c-sharp 0.24.0 reads it: an `extension_declaration`
/// whose `extension_body` holds the members. No rule names the block, so
/// its members are methods of the class around it, and their calls link as
/// any method's do; the receiver parameter is no node. 0.23.5 read the
/// block as a constructor named `extension` whose members were local
/// functions.
#[test]
fn csharp_an_extension_blocks_members_are_methods_of_its_class() {
    let project = Project::new()
        .file(
            "src/TextExtensions.cs",
            "namespace App;\n\npublic static class TextExtensions\n{\n    extension(string text)\n    {\n        public bool IsBlank() => string.IsNullOrWhiteSpace(text);\n        public string Shout() { return Helper.Upper(text); }\n    }\n\n    public static int Twice(this int n) => n * 2;\n}\n",
        )
        .file(
            "src/Helper.cs",
            "namespace App;\n\npublic static class Helper\n{\n    public static string Upper(string s) => s.ToUpperInvariant();\n}\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    let mut members: Vec<(String, String, i64)> = graph
        .nodes
        .iter()
        .filter(|node| node.file_path == "src/TextExtensions.cs")
        .filter(|node| !matches!(node.kind.as_str(), "file" | "namespace"))
        .map(|node| {
            (
                node.kind.clone(),
                node.qualified_name.clone(),
                node.start_line,
            )
        })
        .collect();
    members.sort();
    assert_eq!(
        members,
        [
            ("class".to_string(), "App::TextExtensions".to_string(), 3),
            (
                "method".to_string(),
                "App::TextExtensions::IsBlank".to_string(),
                7
            ),
            (
                "method".to_string(),
                "App::TextExtensions::Shout".to_string(),
                8
            ),
            (
                "method".to_string(),
                "App::TextExtensions::Twice".to_string(),
                11
            ),
        ],
        "{report}"
    );
    assert_eq!(
        edge_lines(
            graph,
            "method App::TextExtensions::Shout",
            "calls",
            "method App::Helper::Upper"
        ),
        [8],
        "{report}"
    );
}
