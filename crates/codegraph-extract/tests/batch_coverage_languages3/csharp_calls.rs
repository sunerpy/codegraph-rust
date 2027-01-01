//! What the C# extractor records for a call through a null-conditional or
//! null-forgiving receiver and for a method group through a receiver
//! (upstream `csharp-null-conditional-calls.test.ts`, `da7089da` #3387;
//! `csharp-method-groups.test.ts`, `9253fea5` #3391):
//!
//! - `_maybe?.Send(…)` and `_maybe!.Send(…)` call what `_maybe.Send(…)`
//!   calls, so the call is named with plain dots; a `?[` is kept as written;
//! - `Task.Run(worker.Run)`, `Action later = worker.Run;` name a method as a
//!   value: the value keeps its receiver, less a `this.` before a field, and
//!   is recorded where the member's name is written.
//!
//! The resolution of both is pinned by the `csharp_calls` probes.

use codegraph_core::types::{EdgeKind, Language};
use codegraph_extract::extract_source;

const NULL_CONDITIONAL: &str = "public class Mailer\n{\n    public void Send(string to) { }\n}\n\npublic class Queue\n{\n    public void Send(string to) { }\n}\n\npublic class Consumer\n{\n    private readonly Mailer _mailer = new Mailer();\n    private Mailer? _maybe;\n    private Mailer? Maybe { get; set; }\n\n    public void Plain() { _mailer.Send(\"a\"); }\n    public void NullConditional() { _maybe?.Send(\"b\"); }\n    public void NullForgiving() { _maybe!.Send(\"c\"); }\n    public void ThisNullConditional() { this._maybe?.Send(\"d\"); }\n    public void Property() { Maybe?.Send(\"e\"); }\n    public void Parameter(Mailer? m) { m?.Send(\"f\"); }\n    public void Wrapped()\n    {\n        _maybe\n            ?.Send(\"g\");\n    }\n}\n";

const METHOD_GROUPS: &str = "using System;\nusing System.Threading.Tasks;\n\nnamespace App;\n\npublic class Worker\n{\n    public string Name { get; set; } = \"\";\n    public void Run() { }\n    public static void Tick() { }\n}\n\npublic class Runner\n{\n    public void Run() { }\n}\n\npublic class Consumer\n{\n    private readonly Worker _worker = new Worker();\n\n    public Task MethodGroupArgument()\n    {\n        var worker = new Worker();\n        return Task.Run(worker.Run);\n    }\n\n    public Action MethodGroupAssignment()\n    {\n        var worker = new Worker();\n        Action later = worker.Run;\n        return later;\n    }\n\n    public void Field() { Task.Run(this._worker.Run); }\n\n    public void Static() { Task.Run(Worker.Tick); }\n\n    public string Property(Worker w) { var name = w.Name; return name; }\n\n    public void Keyword(string s) { Func<string> f = s.Trim; }\n}\n";

/// The `calls` references of `source`, whitespace dropped, sorted.
fn calls(source: &str) -> Vec<String> {
    let result = extract_source("Consumer.cs", source, Some(Language::CSharp));
    let mut names: Vec<String> = result
        .unresolved_references
        .iter()
        .filter(|r| r.reference_kind == EdgeKind::Calls)
        .map(|r| r.reference_name.split_whitespace().collect())
        .collect();
    names.sort();
    names
}

/// The function values of `source`, `name line:column`, sorted.
fn function_values(source: &str) -> Vec<String> {
    let result = extract_source("Consumer.cs", source, Some(Language::CSharp));
    let mut values: Vec<String> = result
        .unresolved_references
        .iter()
        .filter(|r| r.is_function_ref)
        .map(|r| format!("{} {}:{}", r.reference_name, r.line, r.col))
        .collect();
    values.sort();
    values
}

#[test]
fn pr3387_null_conditional_and_null_forgiving_calls_are_named_with_plain_dots() {
    assert_eq!(
        calls(NULL_CONDITIONAL),
        [
            "Maybe.Send",
            "_mailer.Send",
            "_maybe.Send",
            "_maybe.Send",
            "_maybe.Send",
            "m.Send",
            "this._maybe.Send",
        ]
    );
}

/// Each `?.` and `!.` of a chain is a plain `.`, read left to right, once:
/// the `.` one leaves is not read again. An element access through `?[`
/// keeps its spelling, as no member call is written through it.
#[test]
fn pr3387_every_null_conditional_link_of_a_chain_is_a_plain_dot() {
    let source = "public class Consumer\n{\n    public void Chain(Holder a) { a?.Get()?.Send(\"x\"); }\n    public void Forgiven(Holder a) { a!?.Send(\"y\"); }\n    public void Element(Holder[]? list) { list?[0].Send(\"z\"); }\n}\n";
    assert_eq!(
        calls(source),
        ["a!.Send", "a.Get", "a.Get().Send", "list?[0].Send"]
    );
}

#[test]
fn pr3391_a_method_group_through_a_receiver_keeps_it() {
    assert_eq!(
        function_values(METHOD_GROUPS),
        [
            "Worker.Tick 37:43",
            "_worker.Run 35:48",
            "s.Trim 41:55",
            "w.Name 39:52",
            "worker.Run 25:31",
            "worker.Run 31:30",
        ]
    );
}

/// A value whose receiver is no dotted name of words (a call's result, an
/// element) is no method group this records; `this.Run` stays the bare
/// member it has always been.
#[test]
fn pr3391_a_receiver_that_is_no_dotted_name_is_no_method_group() {
    let source = "using System;\n\npublic class Consumer\n{\n    public void Run() { }\n    public void Values(Worker[] all, Worker w)\n    {\n        Action a = Make().Run;\n        Action b = all[0].Run;\n        Action d = this.Run;\n    }\n}\n";
    assert_eq!(function_values(source), ["Run 10:24"]);
}
