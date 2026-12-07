//! A method guessed by its name alone is never the method making the call
//! when the receiver is another object (upstream `0b194448`,
//! `isForeignReceiverSelfLoop` at `461a5d87`): a wrapper handing its call on,
//! as `wrapped.unbind(value)` inside `unbind`, gets no edge back to itself.
//! A call through `this` or `self`, a Go call, and a C# extension method
//! calling itself on an element a lambda of its body receives (upstream
//! `092e6cf8`) keep theirs.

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
fn n63_a_delegating_call_never_links_back_to_its_caller() {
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
fn n63_recursion_the_receiver_allows_keeps_its_edge() {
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
fn n63_a_method_value_taken_through_another_object_references_no_self() {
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
