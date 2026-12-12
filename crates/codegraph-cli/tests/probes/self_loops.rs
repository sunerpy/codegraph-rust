//! A receiver-word guess never takes the method making the call when the
//! receiver is another object (upstream `0b194448`,
//! `isForeignReceiverSelfLoop` at `461a5d87`): a wrapper handing its call on,
//! as `wrapped.unbind(value)` inside `unbind`, gets no edge back to itself
//! from that guess. A call through `this` or `self`, a Go call, and a C#
//! extension method calling itself on an element a lambda of its body
//! receives (upstream `092e6cf8`) keep theirs. The ignored probes hold
//! upstream's result for C# extension-method declarations read more narrowly
//! here; the last probe pins a self loop the exact-name match makes, as
//! upstream's does.

use super::support::{Graph, Project};

/// The names of `file`'s methods and functions with a `calls` edge to
/// themselves, sorted (upstream `selfLoops`).
fn self_loops<'g>(graph: &'g Graph, file: &str) -> Vec<&'g str> {
    let mut names: Vec<&str> = graph
        .nodes
        .iter()
        .filter(|node| {
            node.file_path == file && matches!(node.kind.as_str(), "method" | "function")
        })
        .flat_map(|node| {
            graph
                .edges
                .iter()
                .filter(|edge| {
                    edge.kind == "calls" && edge.source == node.id && edge.target == node.id
                })
                .map(|_| node.name.as_str())
        })
        .collect();
    names.sort_unstable();
    names
}

/// [`self_loops`] of each of `files`, in order, for one assertion over a
/// whole tree.
fn self_loops_by_file<'g, 'f>(graph: &'g Graph, files: &[&'f str]) -> Vec<(&'f str, Vec<&'g str>)> {
    files
        .iter()
        .map(|&file| (file, self_loops(graph, file)))
        .collect()
}

/// Upstream `resolution.test.ts`, "Name-only method match never binds a
/// delegating call to its own caller" (`0b194448`, four cases in one tree,
/// each in its own folder). A Scala and a TypeScript wrapper handing their
/// call to another object link no edge to themselves; recursion through
/// `this.`, a bare call and a Go named receiver keeps its edge. The fourth
/// case, Go recursion through a range variable over the type's own
/// children, keeps its edge upstream; here the receiver `child` shares no
/// word with `Node`, so nothing links the call (KEEP-RUST, KNOWN_DIFFS
/// "Receiver words"), before the change as after it.
#[test]
fn a_delegating_call_never_links_back_to_its_caller() {
    let project = Project::new()
        .file(
            "wrapper/Form.scala",
            "\npackage play.api.data\nclass WrappedMapping(wrapped: Mapping) {\n  def unbind(value: String): String = wrapped.unbind(value)\n}\n",
        )
        .file(
            "parameter/wrapped.ts",
            "\nexport class WrappedMapping {\n  unbind(wrapped, value: string): string {\n    return wrapped.unbind(value);\n  }\n}\n",
        )
        .file(
            "recursion/Tree.java",
            "\npublic class Tree {\n  public int depth(int n) { return n == 0 ? 0 : this.depth(n - 1); }\n  public int size(int n) { return n == 0 ? 0 : size(n - 1); }\n}\n",
        )
        .file(
            "recursion/relay.go",
            "\npackage relay\ntype relayClient struct{}\nfunc (r *relayClient) sendBatchAttempt(retry bool) error {\n\tif retry {\n\t\treturn r.sendBatchAttempt(false)\n\t}\n\treturn nil\n}\n",
        )
        .file(
            "range/node.go",
            "\npackage tree\ntype Node struct{ children []*Node }\nfunc (n *Node) Size() int {\n\ttotal := 1\n\tfor _, child := range n.children {\n\t\ttotal += child.Size()\n\t}\n\treturn total\n}\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(
        self_loops_by_file(
            graph,
            &[
                "wrapper/Form.scala",
                "parameter/wrapped.ts",
                "recursion/Tree.java",
                "recursion/relay.go",
                "range/node.go",
            ]
        ),
        [
            ("wrapper/Form.scala", vec![]),
            ("parameter/wrapped.ts", vec![]),
            ("recursion/Tree.java", vec!["depth", "size"]),
            ("recursion/relay.go", vec!["sendBatchAttempt"]),
            ("range/node.go", vec![]),
        ],
        "{report}"
    );
    assert_eq!(
        graph
            .unresolved_matching("method Node::Size", "calls", "child.Size")
            .len(),
        1,
        "{report}"
    );
}

/// What the rule keeps, and the guess it still takes. A C# extension method
/// calling itself on an element a lambda of its body receives (serilog's
/// `Select(value => value.LiteralValue())`, upstream `092e6cf8`) recurses
/// over a value's children and keeps its edge; on a `foreach` variable, or
/// in a method that is no extension method, the call goes to another
/// object. `this` (`ThisAddIn`'s `this.Retry()`) and `self` (`SelfTest`'s
/// `self:run()`, Python's `self.depth()`) name the caller's own object. A
/// Go call that reaches a guess by name is on a local the resolver could
/// not type, here a range variable over the type's own children. The same
/// guess made from another method (`rebind`) is no self loop and stays.
#[test]
fn recursion_the_receiver_allows_keeps_its_edge() {
    let project = Project::new()
        .file(
            "src/Events/Values.cs",
            "using System.Collections.Generic;\nusing System.Linq;\n\nnamespace Serilog.Events\n{\n    public class LogEventPropertyValue\n    {\n    }\n\n    public class SequenceValue : LogEventPropertyValue\n    {\n        public List<LogEventPropertyValue> Elements;\n    }\n\n    public static class LogEventPropertyValueExtensions\n    {\n        public static object LiteralValue(this LogEventPropertyValue @this)\n        {\n            if (@this is SequenceValue sequence)\n                return sequence.Elements.Select(value => value.LiteralValue()).ToArray();\n            return null;\n        }\n\n        public static object NestedValue(this LogEventPropertyValue @this, IEnumerable<LogEventPropertyValue> values)\n        {\n            foreach (var value in values)\n                return value.NestedValue(values);\n            return null;\n        }\n    }\n\n    public class ValueWalker\n    {\n        public List<ValueWalker> Children;\n\n        public int CountValues()\n        {\n            return Children.Sum(walker => walker.CountValues());\n        }\n    }\n}\n",
        )
        .file(
            "src/AddIn/ThisAddIn.cs",
            "namespace ExcelAddIn\n{\n    public partial class ThisAddIn\n    {\n        private void Retry(int attempts)\n        {\n            if (attempts > 0)\n                this.Retry(attempts - 1);\n        }\n    }\n}\n",
        )
        .file(
            "lua/self_test.lua",
            "local SelfTest = {}\nfunction SelfTest:run(n)\n  if n > 0 then return self:run(n - 1) end\nend\nreturn SelfTest\n",
        )
        .file(
            "py/tree.py",
            "class Tree:\n    def depth(self, n):\n        return self.depth(n - 1)\n",
        )
        .file(
            "go/tree/node.go",
            "package tree\n\ntype TreeNode struct{ children []*TreeNode }\n\nfunc (t *TreeNode) Size() int {\n\ttotal := 1\n\tfor _, node := range t.children {\n\t\ttotal += node.Size()\n\t}\n\treturn total\n}\n",
        )
        .file(
            "ts/wrapped.ts",
            "export class WrappedMapping {\n  unbind(wrapped, value: string): string {\n    return wrapped.unbind(value);\n  }\n\n  rebind(wrapped, value: string): string {\n    return wrapped.unbind(value);\n  }\n}\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(
        self_loops_by_file(
            graph,
            &[
                "src/Events/Values.cs",
                "src/AddIn/ThisAddIn.cs",
                "lua/self_test.lua",
                "py/tree.py",
                "go/tree/node.go",
                "ts/wrapped.ts",
            ]
        ),
        [
            ("src/Events/Values.cs", vec!["LiteralValue"]),
            ("src/AddIn/ThisAddIn.cs", vec!["Retry"]),
            ("lua/self_test.lua", vec!["run"]),
            ("py/tree.py", vec!["depth"]),
            ("go/tree/node.go", vec!["Size"]),
            ("ts/wrapped.ts", vec![]),
        ],
        "{report}"
    );
    graph.assert_edge(
        "method WrappedMapping::rebind",
        "calls",
        "method WrappedMapping::unbind",
        None,
    );
}

/// A method taken as a value through another object is that object's
/// method too, since a receiver-qualified method value is matched as a call
/// on that receiver is: `later(wrapped.once, evt)` inside `once` references
/// no method of its own, while the same value taken in `relay` references
/// `once`.
#[test]
fn a_method_value_taken_through_another_object_references_no_self() {
    let project = Project::new()
        .file(
            "js/emitter.js",
            "export class WrappedEmitter {\n  once(wrapped, evt) {\n    return later(wrapped.once, evt);\n  }\n\n  relay(wrapped, evt) {\n    return later(wrapped.once, evt);\n  }\n}\n",
        )
        .index();
    let graph = project.graph();
    graph.assert_no_edge(
        "method WrappedEmitter::once",
        "references",
        "method WrappedEmitter::once",
    );
    graph.assert_edge(
        "method WrappedEmitter::relay",
        "references",
        "method WrappedEmitter::once",
        Some("function-ref"),
    );
}

/// The C# file of the declaration-reading probes below: the struct
/// `PropValue`, whose `Elements` hold more of it, and the static class
/// `ValueTrees` holding `methods`. The receiver `value` shares the word
/// `Value` with `ValueTrees`, and no type is named `Value`, so each method's
/// call on it reaches the one-candidate guess by name.
fn value_trees(methods: &[String]) -> String {
    format!(
        "using System;\nusing System.Collections.Generic;\nusing System.Diagnostics.CodeAnalysis;\nusing System.Linq;\n\nnamespace App.Support\n{{\n    public struct PropValue\n    {{\n        public List<PropValue> Elements;\n    }}\n\n    public static class ValueTrees\n    {{\n{}    }}\n}}\n",
        methods.concat()
    )
}

/// One method of [`value_trees`]: `attributes`, whole lines, above `name`
/// declared with the first parameter `this_param`, calling itself on each
/// element of `@this.Elements` a lambda receives.
fn element_recursion(attributes: &str, name: &str, this_param: &str) -> String {
    format!(
        "{attributes}        public static object {name}({this_param})\n        {{\n            return @this.Elements.Select(value => value.{name}()).ToArray();\n        }}\n\n"
    )
}

/// Upstream's result for a `this` parameter with `ref` or `in` written
/// before `this` (`ref this PropValue @this`), which upstream's
/// `isCsharpExtensionMethod` reads as an extension method: the recursion on
/// a lambda's element keeps its edge. The declaration reading this port
/// shares with extension-method resolution takes a `this` written first
/// only, so the rule drops those two edges; `this ref`, beside them, keeps
/// its edge today.
#[test]
#[ignore = "B-CS2: an extension method's this parameter is read with ref or in written before this"]
fn an_extension_method_with_ref_or_in_before_this_keeps_its_element_recursion() {
    let source = value_trees(&[
        element_recursion("", "RefWalk", "ref this PropValue @this"),
        element_recursion("", "InWalk", "in this PropValue @this"),
        element_recursion("", "ThisRefWalk", "this ref PropValue @this"),
    ]);
    let project = Project::new().file("src/ValueTrees.cs", &source).index();
    let graph = project.graph();
    assert_eq!(
        self_loops(graph, "src/ValueTrees.cs"),
        ["InWalk", "RefWalk", "ThisRefWalk"],
        "{}",
        graph.report()
    );
}

/// Upstream's result for an extension method under an attribute that writes
/// the method's name and a parenthesis (`[Obsolete("Use Flatten(depth)
/// instead")]`): upstream reads the declaration past its attributes, and the
/// recursion on a lambda's element keeps its edge. This port reads the
/// parameter list after the first `Flatten(` from the node's first line,
/// takes `depth` for it and drops the edge; `Unwrap`, whose attribute writes
/// its name with no parenthesis, keeps its edge today.
#[test]
#[ignore = "B-CS2: an extension method's declaration is read past an attribute that writes its name and a parenthesis"]
fn an_extension_method_under_an_attribute_writing_its_name_keeps_its_element_recursion() {
    let source = value_trees(&[
        element_recursion(
            "        [Obsolete(\"Use Flatten(depth) instead\")]\n",
            "Flatten",
            "this PropValue @this",
        ),
        element_recursion(
            "        [Obsolete(\"Use Unwrap with a depth instead\")]\n",
            "Unwrap",
            "this PropValue @this",
        ),
    ]);
    let project = Project::new().file("src/ValueTrees.cs", &source).index();
    let graph = project.graph();
    assert_eq!(
        self_loops(graph, "src/ValueTrees.cs"),
        ["Flatten", "Unwrap"],
        "{}",
        graph.report()
    );
}

/// Upstream's result for an extension method under twelve lines of
/// attributes: upstream reads the declaration past all of them, and the
/// recursion on a lambda's element keeps its edge. This port reads twelve
/// lines from the node's first line, which holds the first attribute, finds
/// no parameter list and drops the edge; `Shallow`, under eleven lines,
/// keeps its edge today.
#[test]
#[ignore = "B-CS2: an extension method's declaration is read past any number of attribute lines"]
fn an_extension_method_under_twelve_attribute_lines_keeps_its_element_recursion() {
    let suppressions = |count: usize| -> String {
        (1..=count)
            .map(|n| format!("        [SuppressMessage(\"Usage\", \"CA22{n:02}\")]\n"))
            .collect()
    };
    let source = value_trees(&[
        element_recursion(&suppressions(12), "Stacked", "this PropValue @this"),
        element_recursion(&suppressions(11), "Shallow", "this PropValue @this"),
    ]);
    let project = Project::new().file("src/ValueTrees.cs", &source).index();
    let graph = project.graph();
    assert_eq!(
        self_loops(graph, "src/ValueTrees.cs"),
        ["Shallow", "Stacked"],
        "{}",
        graph.report()
    );
}

/// Each `calls` edge from a method of `file` to itself, as `<name>
/// <resolvedBy> <confidence>`, sorted.
fn self_loop_edges(graph: &Graph, file: &str) -> Vec<String> {
    let mut lines: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls" && edge.source == edge.target)
        .filter_map(|edge| {
            let node = graph.node(&edge.source)?;
            (node.file_path == file && node.kind == "method").then(|| {
                format!(
                    "{} {} {}",
                    node.name,
                    edge.resolved_by().unwrap_or("-"),
                    edge.confidence()
                        .map_or_else(|| "-".to_string(), |confidence| confidence.to_string()),
                )
            })
        })
        .collect();
    lines.sort();
    lines
}

/// Where the rule stops: a Scala or Swift wrapper handing its call down a
/// receiver chain (`holder.wrapped.unbind(value)` inside `unbind`). The
/// receiver-word guess is refused as above; the call then matches by its
/// bare name `unbind`, as upstream records the call in both languages
/// (KNOWN_DIFFS "Nested receivers"), and the exact-name match takes the one
/// `unbind`, the caller itself, at 0.9. Upstream's exact-name match links a
/// lone candidate at 0.9 too, so this self loop is upstream's as well; the
/// probe pins today's edge and score. Each language has a tree of its own:
/// beside the Scala `unbind`, the Swift call has two candidates, and its
/// pick, being the caller itself, keeps the proximity score (0.4).
#[test]
fn a_wrapper_calling_down_a_receiver_chain_links_back_by_its_bare_name() {
    let scala = Project::new()
        .file(
            "wrapper/Form.scala",
            "package play.api.data\n\nclass WrappedMapping(holder: Holder) {\n  def unbind(value: String): String = holder.wrapped.unbind(value)\n}\n",
        )
        .index();
    let swift = Project::new()
        .file(
            "wrapper/Mapping.swift",
            "class WrappedMapping {\n  let holder: AnyObject\n\n  init(holder: AnyObject) {\n    self.holder = holder\n  }\n\n  func unbind(_ value: String) -> String {\n    return holder.wrapped.unbind(value)\n  }\n}\n",
        )
        .index();
    for (project, file) in [
        (&scala, "wrapper/Form.scala"),
        (&swift, "wrapper/Mapping.swift"),
    ] {
        let graph = project.graph();
        assert_eq!(
            self_loop_edges(graph, file),
            ["unbind exact-match 0.9"],
            "{file}\n{}",
            graph.report()
        );
    }
}
