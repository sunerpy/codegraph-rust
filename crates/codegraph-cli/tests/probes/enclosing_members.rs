//! A call that means a member of the class it is written in, a
//! receiver-less `render()` in Java or Scala or `this.render()` /
//! `self.render()` / `super.render()` in TypeScript, JavaScript or Python,
//! binds to that class's member, then to what the class inherits through
//! its resolved `extends` and `implements` edges, then (for a bare call) to
//! an enclosing class's, not to whichever same-named method is declared
//! nearest the call (upstream `25776014`, `matchEnclosingScopeMember` at
//! `461a5d87`). Each fixture puts the caller's own `render` far above the
//! call and a sibling class's right below it, which the same-file line
//! distance used to pick.
//!
//! The C++ cases of upstream's `enclosing-class-member-call.test.ts` come
//! with the C++ implicit-`this` lookup; until then C, C++ and Objective-C
//! keep their ranking, which the last probe pins.

use super::support::{EdgeRow, Graph, Indexed, Project};

/// Forty comment lines, each starting with `prefix` (upstream `filler`).
fn filler(prefix: &str) -> String {
    (0..40)
        .map(|i| format!("{prefix} filler {i}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The one method or function whose qualified name is `from`.
#[track_caller]
fn caller<'g>(graph: &'g Graph, from: &str) -> &'g super::support::NodeRow {
    let found: Vec<_> = graph
        .nodes
        .iter()
        .filter(|node| {
            node.qualified_name == from && matches!(node.kind.as_str(), "method" | "function")
        })
        .collect();
    assert_eq!(found.len(), 1, "one caller `{from}`\n{}", graph.report());
    found[0]
}

/// The `calls` edges leaving `from`, in row order.
fn calls_from<'g>(graph: &'g Graph, from: &str) -> Vec<&'g EdgeRow> {
    let id = &caller(graph, from).id;
    graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls" && &edge.source == id)
        .collect()
}

/// The qualified names of every `calls` target of `from` (upstream
/// `callees`).
fn callees(graph: &Graph, from: &str) -> Vec<String> {
    calls_from(graph, from)
        .into_iter()
        .map(|edge| {
            graph
                .node(&edge.target)
                .map_or_else(|| "?".to_string(), |node| node.qualified_name.clone())
        })
        .collect()
}

/// `qualifiedName@file` of every `calls` target of `from` (upstream
/// `calleesIn`).
fn callees_in(graph: &Graph, from: &str) -> Vec<String> {
    calls_from(graph, from)
        .into_iter()
        .map(|edge| {
            graph.node(&edge.target).map_or_else(
                || "?".to_string(),
                |node| format!("{}@{}", node.qualified_name, node.file_path),
            )
        })
        .collect()
}

/// `qualifiedName@file confidence resolvedBy` of every `calls` target of
/// `from`.
fn scored_callees_in(graph: &Graph, from: &str) -> Vec<String> {
    calls_from(graph, from)
        .into_iter()
        .map(|edge| {
            let target = graph.node(&edge.target).map_or_else(
                || "?".to_string(),
                |node| format!("{}@{}", node.qualified_name, node.file_path),
            );
            format!(
                "{target} {} {}",
                edge.confidence()
                    .map_or_else(|| "-".to_string(), |c| c.to_string()),
                edge.resolved_by().unwrap_or("-")
            )
        })
        .collect()
}

fn one_file(file: &str, source: &str) -> Indexed {
    Project::new().file(file, source).index()
}

/// Upstream `it.each(OWN_CLASS)`, "binds to the caller's own class, not the
/// nearer sibling", without its two C++ rows: a Scala bare call, Python's
/// `self.` and TypeScript's `this.`.
#[test]
fn a_call_on_the_callers_own_class_binds_its_member_not_the_nearer_sibling() {
    let cases = [
        (
            "Scala",
            "A.scala",
            format!(
                "class A {{\n  def render(): String = \"a\"\n{}\n  def show(): String = render()\n}}\nclass B {{\n  def render(): String = \"b\"\n}}\n",
                filler("  //")
            ),
        ),
        (
            "Python (self.)",
            "a.py",
            format!(
                "class A:\n    def render(self):\n        return \"a\"\n{}\n    def show(self):\n        return self.render()\nclass B:\n    def render(self):\n        return \"b\"\n",
                filler("    #")
            ),
        ),
        (
            "TypeScript (this.)",
            "a.ts",
            format!(
                "export class A {{\n  render() {{ return \"a\"; }}\n{}\n  show() {{ return this.render(); }}\n}}\nexport class B {{\n  render() {{ return \"b\"; }}\n}}\n",
                filler("  //")
            ),
        ),
    ];
    let mut wrong = Vec::new();
    let mut reports = String::new();
    for (language, file, source) in cases {
        let indexed = one_file(file, &source);
        let graph = indexed.graph();
        let out = callees(graph, "A::show");
        if !out.iter().any(|q| q.eq_ignore_ascii_case("a::render"))
            || out.iter().any(|q| q.eq_ignore_ascii_case("b::render"))
        {
            wrong.push((language, out));
            reports.push_str(&format!("{language}:\n{}", graph.report()));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}\n{reports}");
}

/// Upstream "Java: `super.render()` skips the overriding method itself".
#[test]
fn a_java_super_call_skips_the_overriding_method_itself() {
    let indexed = one_file(
        "S.java",
        &format!(
            "class Base {{\n  String render() {{ return \"base\"; }}\n}}\n{}\nclass Kid extends Base {{\n  String render() {{ return super.render(); }}\n}}\n",
            filler("//")
        ),
    );
    let graph = indexed.graph();
    assert_eq!(
        callees(graph, "Kid::render"),
        ["Base::render"],
        "{}",
        graph.report()
    );
}

/// Upstream "Java: same-named nested types only inherit from what their own
/// header names".
#[test]
fn same_named_nested_java_types_inherit_only_from_their_own_header() {
    let indexed = one_file(
        "Msg.java",
        &format!(
            "interface AOrBuilder {{ String describe(); }}\ninterface BOrBuilder {{ String describe(); }}\nclass A {{\n  static class Builder implements AOrBuilder {{\n    public String describe() {{ return \"a\"; }}\n  }}\n}}\nclass B {{\n  static class Builder implements BOrBuilder {{\n    String show() {{ return describe(); }}\n    public String describe() {{ return \"b\"; }}\n  }}\n}}\nclass C {{\n  static abstract class Builder implements AOrBuilder {{\n{}\n    String show() {{ return describe(); }}\n  }}\n}}\n",
            filler("    //")
        ),
    );
    let graph = indexed.graph();
    assert_eq!(
        callees(graph, "C::Builder::show"),
        ["AOrBuilder::describe"],
        "{}",
        graph.report()
    );
}

/// Upstream "Python: a base named like types in other files is not taken for
/// the one another file declares". The walk climbs the resolved edges, so
/// the call reaches the base above the middle class, decided (0.9) rather
/// than guessed. The two same-named classes' folders are swapped in a
/// second tree, so the answer is not the first namesake's in path order.
#[test]
fn a_python_base_named_like_another_files_type_is_not_taken_for_it() {
    for (pg, lite) in [("b", "c"), ("c", "b")] {
        let indexed = Project::new()
            .file(
                "a/base.py",
                "class BaseEditor:\n    def execute(self, sql):\n        return sql\n",
            )
            .file(
                &format!("{pg}/pg.py"),
                "from a.base import BaseEditor\n\nclass DatabaseSchemaEditor(BaseEditor):\n    def execute(self, sql):\n        return super().execute(sql)\n",
            )
            .file(
                &format!("{lite}/lite.py"),
                "from a.base import BaseEditor\n\nclass DatabaseSchemaEditor(BaseEditor):\n    sql_create = \"x\"\n",
            )
            .file(
                "d/gis.py",
                &format!(
                    "from {lite}.lite import DatabaseSchemaEditor\n\nclass GisEditor(DatabaseSchemaEditor):\n    def drop(self):\n        return self.execute(\"drop\")\n"
                ),
            )
            .index();
        let graph = indexed.graph();
        let out = callees_in(graph, "GisEditor::drop");
        assert!(
            !out.contains(&format!("DatabaseSchemaEditor::execute@{pg}/pg.py")),
            "{out:?}\n{}",
            graph.report()
        );
        assert_eq!(
            scored_callees_in(graph, "GisEditor::drop"),
            ["BaseEditor::execute@a/base.py 0.9 exact-match"],
            "{}",
            graph.report()
        );
    }
}

/// Upstream "Python: the first base listed that has the member is the one
/// `self.` reaches", both classes in one index.
#[test]
fn the_first_python_base_listed_with_the_member_is_the_one_self_reaches() {
    let indexed = one_file(
        "mixins.py",
        "class Second:\n    def describe(self):\n        return \"second\"\n\nclass First:\n    def describe(self):\n        return \"first\"\n\nclass Both(First, Second):\n    def show(self):\n        return self.describe()\n\nclass Other(Second, First):\n    def show(self):\n        return self.describe()\n",
    );
    let graph = indexed.graph();
    assert_eq!(
        callees_in(graph, "Both::show"),
        ["First::describe@mixins.py"],
        "{}",
        graph.report()
    );
    assert_eq!(
        callees_in(graph, "Other::show"),
        ["Second::describe@mixins.py"],
        "{}",
        graph.report()
    );
}

/// Python looks `self.m` up in the class's method resolution order (C3),
/// which finishes a base's own bases before the next base: `C(A, B)` with
/// `A(X)` reaches `X.m` before `B.m`, though `B` is one level nearer.
#[test]
fn python_self_reaches_a_bases_own_base_before_the_next_base() {
    let indexed = one_file(
        "left.py",
        "class B:\n    def m(self):\n        return \"b\"\n\nclass X:\n    def m(self):\n        return \"x\"\n\nclass A(X):\n    pass\n\nclass C(A, B):\n    def run(self):\n        return self.m()\n",
    );
    let graph = indexed.graph();
    assert_eq!(
        scored_callees_in(graph, "C::run"),
        ["X::m@left.py 0.9 exact-match"],
        "{}",
        graph.report()
    );
}

/// A diamond, `D(B, C)` with `B(A)` and `C(A)`: the order is `D, B, C, A`,
/// so `C`'s override wins over the shared base's method.
#[test]
fn a_python_diamond_reaches_the_override_before_the_shared_base() {
    let indexed = one_file(
        "diamond.py",
        "class A:\n    def m(self):\n        return \"a\"\n\nclass B(A):\n    pass\n\nclass C(A):\n    def m(self):\n        return \"c\"\n\nclass D(B, C):\n    def run(self):\n        return self.m()\n",
    );
    let graph = indexed.graph();
    assert_eq!(
        scored_callees_in(graph, "D::run"),
        ["C::m@diamond.py 0.9 exact-match"],
        "{}",
        graph.report()
    );
}

/// `Z(X, Y)` with `Y(X)` has no consistent order (Python refuses the
/// class): the walk does not guess one, and the call keeps the ranking's
/// answer, the nearer sibling's, at its guessed confidence.
#[test]
fn a_python_class_with_no_consistent_order_keeps_the_ranking() {
    let indexed = one_file(
        "bad.py",
        &format!(
            "class X:\n    def m(self):\n        return \"x\"\n{}\n\nclass Y(X):\n    pass\n\nclass Z(X, Y):\n    def run(self):\n        return self.m()\n\nclass Sib:\n    def m(self):\n        return \"sib\"\n",
            filler("#")
        ),
    );
    let graph = indexed.graph();
    assert_eq!(
        scored_callees_in(graph, "Z::run"),
        ["Sib::m@bad.py 0.4 exact-match"],
        "{}",
        graph.report()
    );
}

/// `S(A, B)`, `A(Y)`, `B(P)`, `P(Q)`, `Q(D4)`, `D4(Y)`, `B` and `Y`
/// declaring `m`: Python's order is `S A B P Q D4 Y`, so `self.m()` is
/// `B.m`. `D4` is four levels up and its base `Y` within the five levels a
/// Python walk reads, so the walk forms the whole order and answers there
/// (a netbox test class's hierarchy is as deep).
#[test]
fn a_python_order_five_levels_deep_reaches_the_method_python_finds() {
    let indexed = one_file(
        "deep.py",
        &format!(
            "class Y:\n    def m(self):\n        return \"y\"\n\nclass D4(Y):\n    pass\n\nclass Q(D4):\n    pass\n\nclass P(Q):\n    pass\n\nclass B(P):\n    def m(self):\n        return \"b\"\n\nclass A(Y):\n    pass\n{}\n\nclass S(A, B):\n    def run(self):\n        return self.m()\n\nclass Sib:\n    def m(self):\n        return \"sib\"\n",
            filler("#")
        ),
    );
    let graph = indexed.graph();
    assert_eq!(
        scored_callees_in(graph, "S::run"),
        ["B::m@deep.py 0.9 exact-match"],
        "{}",
        graph.report()
    );
}

/// The same with `R` between `Q` and `D5`: `S A B P Q R D5 Y`, `self.m()`
/// is `B.m`. `D5 < Y` lies past the five levels the walk reads, and the
/// order formed without it puts `Y` first: the walk does not answer through
/// a hierarchy it reads only part of, and the call keeps the ranking's
/// answer, the nearer sibling's.
#[test]
fn a_python_order_with_bases_past_the_walks_levels_keeps_the_ranking() {
    let indexed = one_file(
        "deep.py",
        &format!(
            "class Y:\n    def m(self):\n        return \"y\"\n\nclass D5(Y):\n    pass\n\nclass R(D5):\n    pass\n\nclass Q(R):\n    pass\n\nclass P(Q):\n    pass\n\nclass B(P):\n    def m(self):\n        return \"b\"\n\nclass A(Y):\n    pass\n{}\n\nclass S(A, B):\n    def run(self):\n        return self.m()\n\nclass Sib:\n    def m(self):\n        return \"sib\"\n",
            filler("#")
        ),
    );
    let graph = indexed.graph();
    assert_eq!(
        scored_callees_in(graph, "S::run"),
        ["Sib::m@deep.py 0.4 exact-match"],
        "{}",
        graph.report()
    );
}

/// Upstream "Java: a class further up that implements the member wins over
/// an interface that only declares it". The ranking reached the same method
/// by proximity; the walk decides it.
#[test]
fn a_java_class_further_up_wins_over_an_interface_that_only_declares_it() {
    let indexed = Project::new()
        .file(
            "p/Rotation.java",
            "package p;\ninterface Rotation {\n  String current();\n}\n",
        )
        .file(
            "p/Dispatcher.java",
            "package p;\nclass Dispatcher {\n  String current() { return \"d\"; }\n}\n",
        )
        .file(
            "p/Contextual.java",
            "package p;\nclass Contextual extends Dispatcher {\n}\n",
        )
        .file(
            "p/RotationButton.java",
            "package p;\nclass RotationButton extends Contextual implements Rotation {\n  String show() { return current(); }\n}\n",
        )
        .index();
    let graph = indexed.graph();
    assert_eq!(
        callees_in(graph, "p::RotationButton::show"),
        ["p::Dispatcher::current@p/Dispatcher.java"],
        "{}",
        graph.report()
    );
    assert_eq!(
        scored_callees_in(graph, "p::RotationButton::show"),
        ["p::Dispatcher::current@p/Dispatcher.java 0.9 exact-match"],
        "{}",
        graph.report()
    );
}

/// Upstream "Java: a variable named `parent` is not `super`". The extractor
/// drops the `parent.` receiver, so the call arrives as a bare `getName()`.
#[test]
fn a_java_variable_named_parent_is_not_super() {
    let indexed = Project::new()
        .file(
            "p/Base.java",
            "package p;\nclass Base {\n  String getName() { return \"base\"; }\n}\n",
        )
        .file(
            "p/Child.java",
            "package p;\nclass Node {\n  String getName() { return \"node\"; }\n}\nclass Child extends Base {\n  Node parent;\n  String getName() { return \"child\"; }\n  String show() { return parent.getName(); }\n}\n",
        )
        .index();
    let graph = indexed.graph();
    let out = callees_in(graph, "p::Child::show");
    assert!(
        !out.contains(&"p::Base::getName@p/Base.java".to_string()),
        "{out:?}\n{}",
        graph.report()
    );
}

/// Only the languages' own words name the instance. A Java receiver named
/// `parent`, `base` or `cls`, which the extractor drops, is a variable,
/// never `super`: no call reaches the base's method its own class
/// overrides, and each keeps the ranking's answer. A Scala call through a
/// call's result (`make().render()`), whose receiver is dropped too, is no
/// bare call: it keeps the nearer sibling's method the ranking guessed,
/// where the own class's would be the walk's.
#[test]
fn a_receiver_named_like_another_languages_self_or_super_is_a_variable() {
    let java = Project::new()
        .file(
            "p/Base.java",
            "package p;\nclass Base {\n  String getName() { return \"base\"; }\n}\n",
        )
        .file(
            "p/Child.java",
            "package p;\nclass Node {\n  String getName() { return \"node\"; }\n}\nclass Child extends Base {\n  Node parent;\n  Node base;\n  Node cls;\n  String getName() { return \"child\"; }\n  String viaParent() { return parent.getName(); }\n  String viaBase() { return base.getName(); }\n  String viaCls() { return cls.getName(); }\n}\n",
        )
        .index();
    let graph = java.graph();
    let mut out = Vec::new();
    for from in [
        "p::Child::viaParent",
        "p::Child::viaBase",
        "p::Child::viaCls",
    ] {
        out.push(format!(
            "{from} -> {}",
            scored_callees_in(graph, from).join(", ")
        ));
    }
    assert_eq!(
        out,
        [
            "p::Child::viaParent -> p::Child::getName@p/Child.java 0.9 exact-match",
            "p::Child::viaBase -> p::Node::getName@p/Child.java 0.9 instance-method",
            "p::Child::viaCls -> p::Child::getName@p/Child.java 0.9 exact-match",
        ],
        "{}",
        graph.report()
    );
    let scala = one_file(
        "A.scala",
        &format!(
            "class A {{\n  def render(): String = \"a\"\n{}\n  def show(): String = make().render()\n  def make(): B = new B\n}}\nclass B {{\n  def render(): String = \"b\"\n}}\n",
            filler("  //")
        ),
    );
    let graph = scala.graph();
    assert_eq!(
        scored_callees_in(graph, "A::show"),
        [
            "A::make@A.scala 0.9 exact-match",
            "B::render@A.scala 0.4 exact-match"
        ],
        "{}",
        graph.report()
    );
}

/// A bare Scala call in a nested class whose own body and supertypes lack
/// the member reaches the class it is nested in, not a nearer sibling's.
#[test]
fn a_bare_call_in_a_nested_class_reaches_the_enclosing_class() {
    let indexed = one_file(
        "Outer.scala",
        &format!(
            "class Outer {{\n  def render(): String = \"outer\"\n{}\n  class Inner {{\n    def show(): String = render()\n  }}\n}}\nclass Sib {{\n  def render(): String = \"sib\"\n}}\n",
            filler("  //")
        ),
    );
    let graph = indexed.graph();
    assert_eq!(
        scored_callees_in(graph, "Outer::Inner::show"),
        ["Outer::render@Outer.scala 0.9 exact-match"],
        "{}",
        graph.report()
    );
}

/// A class whose head names a supertype the index never resolved may
/// inherit the member from it: a bare call stops there instead of reaching
/// the enclosing class, and `self.` stops at the class itself. Both keep
/// the ranking's answer, the nearer sibling's, at its guessed confidence.
#[test]
fn a_supertype_outside_the_index_leaves_the_call_to_the_ranking() {
    let scala = one_file(
        "Outer.scala",
        &format!(
            "class Outer {{\n  def render(): String = \"outer\"\n{}\n  class Kid extends Missing {{\n    def show(): String = render()\n  }}\n}}\nclass Sib {{\n  def render(): String = \"sib\"\n}}\n",
            filler("  //")
        ),
    );
    let graph = scala.graph();
    assert_eq!(
        scored_callees_in(graph, "Outer::Kid::show"),
        ["Sib::render@Outer.scala 0.4 exact-match"],
        "{}",
        graph.report()
    );
    let python = one_file(
        "kid.py",
        &format!(
            "from missing import Missing\n\nclass Own:\n    def render(self):\n        return \"own\"\n{}\nclass Kid(Missing):\n    def show(self):\n        return self.render()\n\nclass Sib:\n    def render(self):\n        return \"sib\"\n",
            filler("#")
        ),
    );
    let graph = python.graph();
    assert_eq!(
        scored_callees_in(graph, "Kid::show"),
        ["Sib::render@kid.py 0.4 exact-match"],
        "{}",
        graph.report()
    );
}

/// The scope names the member, not the overload: the class's own overloads
/// are ranked among themselves, and a sibling class's namesake, nearer the
/// call, stays out of that pool.
#[test]
fn a_siblings_namesake_stays_out_of_the_overload_pool() {
    let indexed = one_file(
        "A.scala",
        &format!(
            "class A {{\n  def render(): String = \"a\"\n  def render(n: Int): String = \"a\" + n\n{}\n  def show(): String = render()\n}}\nclass B {{\n  def render(): String = \"b\"\n}}\n",
            filler("  //")
        ),
    );
    let graph = indexed.graph();
    let out = callees(graph, "A::show");
    assert_eq!(out, ["A::render"], "{}", graph.report());
}

/// Above the 500-candidate ceiling the ranking declines a name: a
/// generated module declaring `render` on 510 more classes left the
/// caller's `self.render()` and `this.render()` unresolved. The caller's own
/// class still names its member.
#[test]
fn a_member_call_past_the_ambiguity_ceiling_reaches_the_callers_class() {
    let python = one_file(
        "gen/view_pb2.py",
        &format!(
            "class View:\n    def render(self):\n        return \"view\"\n\n    def show(self):\n        return self.render()\n\n{}",
            (0..510)
                .map(|i| format!("class V{i}:\n    def render(self):\n        return {i}\n\n"))
                .collect::<String>()
        ),
    );
    let graph = python.graph();
    assert_eq!(
        scored_callees_in(graph, "View::show"),
        ["View::render@gen/view_pb2.py 0.9 exact-match"],
        "{}",
        graph.report()
    );
    let typescript = one_file(
        "gen/view.ts",
        &format!(
            "export class View {{\n  render() {{ return \"v\"; }}\n  show() {{ return this.render(); }}\n}}\n{}",
            (0..510)
                .map(|i| format!("export class V{i} {{\n  render() {{ return {i}; }}\n}}\n"))
                .collect::<String>()
        ),
    );
    let graph = typescript.graph();
    assert_eq!(
        scored_callees_in(graph, "View::show"),
        ["View::render@gen/view.ts 0.9 exact-match"],
        "{}",
        graph.report()
    );
}

/// The files of one C-family fixture, the caller and the callees pinned.
type Fixture<'a> = (Vec<(&'a str, String)>, &'a str, Vec<&'a str>);

/// C, C++ and Objective-C keep the ranking they had: the C++ cases of
/// upstream's `OWN_CLASS` come with the C++ implicit-`this` lookup, which
/// opens these languages. Pinned as indexed before the walk existed.
#[test]
fn c_family_calls_keep_their_ranking() {
    let cases: [Fixture<'_>; 4] = [
        (
            vec![(
                "a.cpp",
                format!(
                    "class A {{\npublic:\n  int render() {{ return 1; }}\n{}\n  int show() {{ return render(); }}\n}};\nclass B {{\npublic:\n  int render() {{ return 2; }}\n}};\n",
                    filler("  //")
                ),
            )],
            "A::show",
            vec!["B::render@a.cpp 0.4 exact-match"],
        ),
        (
            vec![(
                "b.cpp",
                format!(
                    "class A {{ public: int render(); int show(); }};\nclass B {{ public: int render(); }};\nint A::render() {{ return 1; }}\n{}\nint A::show() {{ return render(); }}\nint B::render() {{ return 2; }}\n",
                    filler("//")
                ),
            )],
            "A::show",
            vec!["B::render@b.cpp 0.4 exact-match"],
        ),
        (
            vec![(
                "a.m",
                format!(
                    "@interface A\n- (int)render;\n- (int)show;\n@end\n@implementation A\n- (int)render {{ return 1; }}\n{}\n- (int)show {{ return [self render]; }}\n@end\n@interface B\n- (int)render;\n@end\n@implementation B\n- (int)render {{ return 2; }}\n@end\n",
                    filler("//")
                ),
            )],
            "A::show",
            vec!["A::render@a.m 0.9 exact-match"],
        ),
        (
            vec![
                (
                    "a.c",
                    format!(
                        "static int render(void) {{ return 1; }}\n{}\nint show(void) {{ return render(); }}\n",
                        filler("//")
                    ),
                ),
                ("b.c", "int render(void) { return 2; }\n".to_string()),
            ],
            "show",
            vec!["render@a.c 0.9 exact-match"],
        ),
    ];
    let mut got = Vec::new();
    let mut want = Vec::new();
    let mut reports = String::new();
    for (files, from, pinned) in cases {
        let mut project = Project::new();
        for (file, source) in &files {
            project = project.file(file, source);
        }
        let indexed = project.index();
        let graph = indexed.graph();
        got.push((files[0].0, scored_callees_in(graph, from)));
        want.push((
            files[0].0,
            pinned.iter().map(|s| (*s).to_string()).collect(),
        ));
        reports.push_str(&format!("{}:\n{}", files[0].0, graph.report()));
    }
    assert_eq!(got, want, "{reports}");
}
