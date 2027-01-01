//! Override dispatch and `super` in TypeScript and JavaScript: a class
//! member records whether it is `static`, and the override pass pairs a
//! static method with a static one only (upstream
//! `js-static-override-dispatch.test.ts`, `68fcf2f1` #2813); a
//! `super.m()` call reaches the method of the class's parent or nearest
//! ancestor (`js-super-calls.test.ts`, `ab92c90a` #2818); a named class
//! expression is a class with members of its own, whose name reaches it
//! from inside the expression alone (`js-class-expressions.test.ts`,
//! `013b91c1` #2825); and `.tsx` and `.jsx` classes link their overrides as
//! `.ts` and `.js` classes do (`jsx-override-dispatch.test.ts`, `5b47bc49`
//! #2828). Each upstream file is one fixture project here, run once:
//! upstream's kernel-and-wasm parity cases have no Rust subject (one
//! engine).

use super::support::{EdgeRow, Graph, NodeRow, Project};

const APP: &str = "{\"name\":\"app\"}\n";

/// `static ` for a static node, else nothing, then its qualified name
/// (upstream's `label`).
fn label(node: &NodeRow) -> String {
    format!(
        "{}{}",
        if node.is_static { "static " } else { "" },
        node.qualified_name
    )
}

fn is_synthesized(edge: &EdgeRow) -> bool {
    edge.metadata.get("synthesizedBy").is_some()
}

fn is_override(edge: &EdgeRow) -> bool {
    edge.kind == "calls"
        && edge.metadata.get("synthesizedBy").and_then(|v| v.as_str()) == Some("interface-impl")
}

/// `<base> -> <override>` for every override-dispatch edge out of `file`'s
/// nodes, by kind of method and qualified name, sorted (upstream
/// `overrides`).
fn overrides(graph: &Graph, file: &str) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| is_override(edge))
        .filter_map(|edge| {
            let source = graph.node(&edge.source)?;
            let target = graph.node(&edge.target)?;
            (source.file_path == file).then(|| format!("{} -> {}", label(source), label(target)))
        })
        .collect();
    out.sort();
    out
}

/// [`overrides`], with the target's file name when it is another file
/// (`jsx-override-dispatch`'s `label`).
fn overrides_across(graph: &Graph, file: &str) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| is_override(edge))
        .filter_map(|edge| {
            let source = graph.node(&edge.source)?;
            let target = graph.node(&edge.target)?;
            let named = |node: &NodeRow| {
                if node.file_path == file {
                    label(node)
                } else {
                    let base = node.file_path.rsplit('/').next().unwrap_or(&node.file_path);
                    format!("{} ({base})", label(node))
                }
            };
            (source.file_path == file).then(|| format!("{} -> {}", named(source), named(target)))
        })
        .collect();
    out.sort();
    out
}

/// Every `calls` edge out of a method or a function that resolution made
/// (synthesized dispatch left out), `<caller> -> <callee> [<resolvedBy>]`,
/// sorted (`js-super-calls`' `calls`).
fn calls(graph: &Graph) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls" && !is_synthesized(edge))
        .filter_map(|edge| {
            let source = graph.node(&edge.source)?;
            let target = graph.node(&edge.target)?;
            matches!(source.kind.as_str(), "method" | "function").then(|| {
                format!(
                    "{} -> {} [{}]",
                    label(source),
                    label(target),
                    edge.resolved_by().unwrap_or("")
                )
            })
        })
        .collect();
    out.sort();
    out
}

/// The one node of `file` whose qualified name is `qualified`.
#[track_caller]
fn node_in<'g>(graph: &'g Graph, file: &str, qualified: &str) -> &'g NodeRow {
    let found: Vec<&NodeRow> = graph
        .nodes
        .iter()
        .filter(|node| node.file_path == file && node.qualified_name == qualified)
        .collect();
    assert_eq!(
        found.len(),
        1,
        "{file} {qualified}: {found:?}\n{}",
        graph.report()
    );
    found[0]
}

/// The qualified names of what the `calls` edges out of `qualified` in
/// `file` reach, in edge order.
fn call_targets(graph: &Graph, file: &str, qualified: &str) -> Vec<String> {
    let node = node_in(graph, file, qualified);
    graph
        .edges
        .iter()
        .filter(|edge| edge.source == node.id && edge.kind == "calls")
        .filter_map(|edge| graph.node(&edge.target))
        .map(|target| target.qualified_name.clone())
        .collect()
}

/// `<kind> <source> -> <target> [<resolvedBy> <confidence>]` for the calls,
/// supertypes and instantiations out of `file`'s nodes, synthesized ones
/// left out, sorted (`js-class-expressions`' `edgesFrom`).
fn edges_from(graph: &Graph, file: &str) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| {
            matches!(
                edge.kind.as_str(),
                "calls" | "extends" | "implements" | "instantiates"
            ) && !is_synthesized(edge)
        })
        .filter_map(|edge| {
            let source = graph.node(&edge.source)?;
            let target = graph.node(&edge.target)?;
            (source.file_path == file).then(|| {
                format!(
                    "{} {} -> {} [{} {}]",
                    edge.kind,
                    source.qualified_name,
                    target.qualified_name,
                    edge.resolved_by().unwrap_or(""),
                    edge.confidence()
                        .map_or_else(String::new, |c| c.to_string())
                )
            })
        })
        .collect();
    out.sort();
    out
}

// ---------------------------------------------------------------------------
// js-static-override-dispatch (#2761)

const MEMBERS: &str = "export class Flags {
  static create() {}
  run() {}
  static handler = () => {};
  callback = () => {};
  static count = 0;
  value = 0;
  static async *stream() {}
  static get size() { return 1; }
  static() {}
}
";

const VARIANTS: [&str; 4] = ["ts", "tsx", "js", "jsx"];

/// A JS/TS class member records whether it is static (#2761): in each of
/// the four variants, a JavaScript one as a TypeScript one.
#[test]
fn a_class_member_records_whether_it_is_static() {
    let mut project = Project::new().file("package.json", APP);
    for ext in VARIANTS {
        project = project.file(&format!("src/flags.{ext}"), MEMBERS);
    }
    let indexed = project.index();
    let graph = indexed.graph();
    let members = |ext: &str| -> Vec<String> {
        let file = format!("src/flags.{ext}");
        let mut members: Vec<&NodeRow> = graph
            .nodes
            .iter()
            .filter(|node| {
                node.file_path == file && matches!(node.kind.as_str(), "method" | "property")
            })
            .collect();
        members.sort_by_key(|node| node.start_line);
        members
            .iter()
            .map(|node| {
                format!(
                    "{} {} {}",
                    node.name,
                    node.kind,
                    if node.is_static { "static" } else { "instance" }
                )
            })
            .collect()
    };
    let expected: Vec<String> = [
        "create method static",
        "run method instance",
        "handler method static",
        "callback method instance",
        "count property static",
        "value property instance",
        "stream method static",
        "size method static",
        // A member named `static` is an instance method.
        "static method instance",
    ]
    .iter()
    .map(|line| (*line).to_string())
    .collect();
    let got: Vec<(&str, Vec<String>)> = VARIANTS.iter().map(|ext| (*ext, members(ext))).collect();
    let want: Vec<(&str, Vec<String>)> = VARIANTS
        .iter()
        .map(|ext| (*ext, expected.clone()))
        .collect();
    assert_eq!(got, want, "{}", graph.report());
}

/// An override pairs a static method with a static one only (#2761), in
/// TypeScript and JavaScript, for methods and callable fields; Java's
/// override edges stay as they were.
#[test]
fn an_override_pairs_a_static_method_with_a_static_one_only() {
    let classes = [
        // The issue's reproduction, and the other direction.
        "class B { s() {} }",
        "class A extends B { static s() {} }",
        "class StaticBase { static t() {} }",
        "class InstanceDerived extends StaticBase { t() {} }",
        // A static overriding a static, an instance method an instance one.
        "class SB { static make() {} }",
        "class SD extends SB { static make() {} }",
        "class IB { go() {} }",
        "class ID extends IB { go() {} }",
        // A base with both: each pairs with its own kind.
        "class Mixed { static m() {} m() {} }",
        "class StaticOnly extends Mixed { static m() {} }",
        "class InstanceOnly extends Mixed { m() {} }",
        // A subclass with both, like webpack's modules with a `static
        // deserialize()` beside the instance one: only that one overrides.
        "class Both extends IB { static go() {} go() {} }",
        // Callable class fields.
        "class FieldBase { run = () => {}; static start = () => {}; }",
        "class FieldDerived extends FieldBase { static run = () => {}; start = () => {}; }",
        "",
    ]
    .join("\n");
    let indexed = Project::new()
        .file("package.json", APP)
        .file("src/classes.ts", &classes)
        .file("src/classes.js", &classes)
        .file(
            "src/shapes.ts",
            "export interface Shape { area(): number }\nexport class Square implements Shape { static area(): number { return 0; } }\nexport class Circle implements Shape { area(): number { return 1; } }\n",
        )
        // Java uses instance overriding; a static declaration hides the base method.
        .file(
            "src/Base.java",
            "class Base { static void s() {} void r() {} }\nclass Derived extends Base { static void s() {} void r() {} }\n",
        )
        .index();
    let graph = indexed.graph();
    let expected = vec![
        "IB::go -> Both::go".to_string(),
        "IB::go -> ID::go".to_string(),
        "Mixed::m -> InstanceOnly::m".to_string(),
        "static Mixed::m -> static StaticOnly::m".to_string(),
        "static SB::make -> static SD::make".to_string(),
    ];
    let got = [
        ("src/classes.ts", overrides(graph, "src/classes.ts")),
        ("src/classes.js", overrides(graph, "src/classes.js")),
        ("src/shapes.ts", overrides(graph, "src/shapes.ts")),
        ("src/Base.java", overrides(graph, "src/Base.java")),
    ];
    let want = [
        ("src/classes.ts", expected.clone()),
        ("src/classes.js", expected),
        (
            "src/shapes.ts",
            vec!["Shape::area -> Circle::area".to_string()],
        ),
        ("src/Base.java", vec!["Base::r -> Derived::r".to_string()]),
    ];
    assert_eq!(got, want, "{}", graph.report());

    // Check the concrete Java endpoints independently of the formatted list.
    // A missing method would otherwise also make a negative edge check pass.
    let method = |qualified: &str, line: i64| {
        let mut matches = graph.nodes.iter().filter(|n| {
            n.file_path == "src/Base.java"
                && n.kind == "method"
                && n.qualified_name == qualified
                && n.start_line == line
        });
        let found = matches
            .next()
            .expect("Java method exists at the fixture line");
        assert!(
            matches.next().is_none(),
            "ambiguous Java endpoint {qualified}"
        );
        found
    };
    let (base_r, child_r) = (method("Base::r", 1), method("Derived::r", 2));
    let (base_s, child_s) = (method("Base::s", 1), method("Derived::s", 2));
    assert!(!base_r.is_static && !child_r.is_static && base_s.is_static && child_s.is_static);
    let dispatch = |from: &str, to: &str| {
        graph.edges.iter().any(|e| {
            e.kind == "calls"
                && e.metadata["synthesizedBy"] == "interface-impl"
                && e.source == from
                && e.target == to
        })
    };
    assert!(dispatch(&base_r.id, &child_r.id), "{}", graph.report());
    assert!(!dispatch(&base_s.id, &child_s.id), "{}", graph.report());
}

// ---------------------------------------------------------------------------
// js-super-calls (#2497)

const SUPER_BASE: &str = "export class Base {
  run() { return 1; }
  init() {}
  static make() { return new Base(); }
  make() { return 2; }
}
";

const SUPER_CHILDREN: &str = "import { Base } from './base';
export class Decoy { run() { return 'decoy'; } missing() {} }
export class Child extends Base {
  run() { return super.run(); }
}
export class Worker extends Base {
  work() { return super.run(); }
}
export class Lonely extends Base {
  go() { return super.missing(); }
}
export class Mid extends Base {}
export class Leaf extends Mid {
  run() { return super.run(); }
}
export class Mid2 extends Base {
  run() { return 3; }
}
export class Leaf2 extends Mid2 {
  run() { return super.run(); }
}
export class Maker extends Base {
  static make() { return super.make(); }
  make() { return super.make(); }
  constructor() {
    super();
    super.init();
  }
  later = () => super.init();
  each() { return [1].map(() => super.run()); }
  named() {
    const go = () => super.run();
    return go();
  }
  noted() {
    // runs the parent class's run, as webpack writes \"class-static-block\"
    const kind = 'class-static-block';
    return super.run(kind);
  }
  split() {
    return super
      .run();
  }
}
export class Counter extends Base {
  run(n) { return n > 0 ? this.run(n - 1) : super.run(); }
}
";

const SUPER_OUTSIDE: &str = "export class Widget extends HTMLElement {
  connectedCallback() { super.connectedCallback(); }
  attach() { return super.connectedCallback(); }
}
export class Panel {
  connectedCallback() {}
}
";

/// A super call reaches the parent class (#2497): the parent's or the
/// nearest ancestor's method, of the caller's kind, and nothing else.
fn super_calls_reach_the_parent_class(ext: &str) {
    let indexed = Project::new()
        .file("package.json", APP)
        .file(&format!("src/base.{ext}"), SUPER_BASE)
        .file(&format!("src/children.{ext}"), SUPER_CHILDREN)
        .file(&format!("src/outside.{ext}"), SUPER_OUTSIDE)
        .index();
    let graph = indexed.graph();
    let expected: Vec<String> = [
        // The issue's override, and its renamed form: not the sibling Decoy's
        // or Child's `run`, which share the file.
        "Child::run -> Base::run [instance-method]",
        // Real recursion keeps its edge beside a super call on the same line.
        "Counter::run -> Base::run [instance-method]",
        "Counter::run -> Counter::run [exact-match]",
        // A grandparent's method, and a nearer ancestor's over it.
        "Leaf2::run -> Mid2::run [instance-method]",
        "Leaf::run -> Base::run [instance-method]",
        // A constructor, an arrow field, an arrow callback, a named arrow and
        // a call split over two lines are the instance method's; a static
        // one the static's.
        "Maker::constructor -> Base::init [instance-method]",
        "Maker::each -> Base::run [instance-method]",
        "Maker::later -> Base::init [instance-method]",
        "Maker::make -> Base::make [instance-method]",
        "Maker::named -> Maker::named::go [exact-match]",
        "Maker::named::go -> Base::run [instance-method]",
        // A `class` in a comment or a string is no class expression.
        "Maker::noted -> Base::run [instance-method]",
        "Maker::split -> Base::run [instance-method]",
        "Worker::work -> Base::run [instance-method]",
        "static Maker::make -> static Base::make [instance-method]",
        // A method no ancestor has (Decoy's `missing`), and a parent outside
        // the project (HTMLElement, not Panel), link nothing.
    ]
    .iter()
    .map(|line| (*line).to_string())
    .collect();
    assert_eq!(calls(graph), expected, "{ext}\n{}", graph.report());
}

#[test]
fn a_super_call_reaches_the_parent_class_in_javascript() {
    super_calls_reach_the_parent_class("js");
}

#[test]
fn a_super_call_reaches_the_parent_class_in_typescript() {
    super_calls_reach_the_parent_class("ts");
}

/// A super call in a class expression is not read as the enclosing
/// class's (#2497): an anonymous class expression has no node, so its call
/// is recorded from `make`, and its `super` is `Other`, never `Holder`'s
/// parent.
#[test]
fn a_super_call_in_a_class_expression_is_not_the_enclosing_classs() {
    let indexed = Project::new()
        .file("package.json", APP)
        .file("src/base.js", SUPER_BASE)
        .file(
            "src/holder.js",
            "import { Base } from './base.js';\nexport class Other { run() { return 0; } }\nexport class Holder extends Base {\n  make() {\n    return class extends Other { run() { return super.run(); } };\n  }\n}\n",
        )
        .index();
    let graph = indexed.graph();
    let targets = call_targets(graph, "src/holder.js", "Holder::make");
    assert!(
        !targets.iter().any(|target| target == "Base::run"),
        "{targets:?}\n{}",
        graph.report()
    );
}

/// A TypeScript class's `super` reaches the class it extends, not an
/// interface it implements (#2497).
#[test]
fn a_typescript_super_call_reaches_the_class_it_extends_not_an_interface() {
    let indexed = Project::new()
        .file("package.json", APP)
        .file(
            "src/base.ts",
            "export class Base<T = unknown> { run(): number { return 1; } }\n",
        )
        .file(
            "src/both.ts",
            "import { Base as Parent } from './base';\nexport interface Runner { run(): number }\nexport class Both extends Parent<string> implements Runner {\n  run(): number { return super.run(); }\n}\n",
        )
        .index();
    let graph = indexed.graph();
    let both = node_in(graph, "src/both.ts", "Both::run");
    let targets: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.source == both.id && edge.kind == "calls")
        .filter_map(|edge| {
            let target = graph.node(&edge.target)?;
            Some(format!(
                "{} [{}]",
                target.qualified_name,
                edge.resolved_by().unwrap_or("")
            ))
        })
        .collect();
    assert_eq!(
        targets,
        vec!["Base::run [instance-method]".to_string()],
        "{}",
        graph.report()
    );
}

/// The self-call gate reads a JavaScript call where it starts: on one line,
/// `super.go()` inside `go` links nothing back to `go`, and a `this.go()`
/// beside it keeps its edge, whether the line writes the super call first
/// or last.
#[test]
fn a_self_call_beside_a_super_call_on_its_line_keeps_its_edge() {
    let indexed = Project::new()
        .file("package.json", APP)
        .file(
            "src/loop.js",
            "export class Root { go() { return 0; } }\nexport class First extends Root {\n  go(n) { return super.go() + (n > 0 ? this.go(n - 1) : 0); }\n}\nexport class Last extends Root {\n  go(n) { return n > 0 ? this.go(n - 1) : super.go(); }\n}\n",
        )
        .index();
    let graph = indexed.graph();
    let got = [
        ("First::go", call_targets(graph, "src/loop.js", "First::go")),
        ("Last::go", call_targets(graph, "src/loop.js", "Last::go")),
    ]
    .map(|(name, mut targets)| {
        targets.sort();
        (name, targets)
    });
    let want = [
        (
            "First::go",
            vec!["First::go".to_string(), "Root::go".to_string()],
        ),
        (
            "Last::go",
            vec!["Last::go".to_string(), "Root::go".to_string()],
        ),
    ];
    assert_eq!(got, want, "{}", graph.report());
}

// ---------------------------------------------------------------------------
// js-class-expressions (#2499)

const EXPRESSIONS: &str = "class Base { run() { return 1; } }
register(class Widget extends Base {
  run() { return super.run(); }
  extra() { return this.run(); }
});
export const Panel = class PanelImpl extends Base {
  go() { return 3; }
};
register(class extends Base { anonymous() { return 4; } });
";

/// The classes, methods and functions `file` declares, sorted: each by its
/// kind and qualified name, a class with its signature, and whether it is
/// exported.
fn expression_symbols(graph: &Graph, file: &str) -> Vec<String> {
    let mut out: Vec<String> = graph
        .nodes
        .iter()
        .filter(|node| {
            node.file_path == file && matches!(node.kind.as_str(), "class" | "method" | "function")
        })
        .map(|node| {
            let signature = match (&node.signature, node.kind.as_str()) {
                (Some(signature), "class") => format!(" ({signature})"),
                _ => String::new(),
            };
            format!(
                "{} {}{signature}{}",
                node.kind,
                node.qualified_name,
                if node.is_exported { " exported" } else { "" }
            )
        })
        .collect();
    out.sort();
    out
}

/// The supertypes the symbols of `file` name, sorted: the resolved
/// `extends` edges and the unresolved `extends` references.
fn expression_supertypes(graph: &Graph, file: &str) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "extends")
        .filter_map(|edge| {
            let source = graph.node(&edge.source)?;
            let target = graph.node(&edge.target)?;
            (source.file_path == file)
                .then(|| format!("{} extends {}", source.qualified_name, target.name))
        })
        .chain(
            graph
                .unresolved
                .iter()
                .filter(|reference| {
                    reference.file_path == file && reference.reference_kind == "extends"
                })
                .filter_map(|reference| {
                    let source = graph.node(&reference.from_node_id)?;
                    Some(format!(
                        "{} extends {}",
                        source.qualified_name, reference.reference_name
                    ))
                }),
        )
        .collect();
    out.sort();
    out
}

/// What [`expression_symbols`] and [`expression_supertypes`] read from
/// [`EXPRESSIONS`] (upstream's expected symbols and supertypes).
fn expected_expressions() -> (Vec<String>, Vec<String>) {
    let mut symbols: Vec<String> = [
        "class Base",
        "method Base::run",
        "class Widget (class Widget extends Base)",
        "method Widget::run",
        "method Widget::extra",
        "class Panel::PanelImpl (class PanelImpl extends Base)",
        "method Panel::PanelImpl::go",
        // An anonymous class expression is passed over, as before.
        "function anonymous",
    ]
    .iter()
    .map(|line| (*line).to_string())
    .collect();
    symbols.sort();
    let supertypes = vec![
        "Panel::PanelImpl extends Base".to_string(),
        "Widget extends Base".to_string(),
    ];
    (symbols, supertypes)
}

/// A named class expression is a class (#2499): it has a node, its head as
/// its signature, never exported by itself, members of its own and the
/// supertypes it names; an anonymous one is passed over, as before.
#[test]
fn a_named_class_expression_is_a_class() {
    let mut project = Project::new().file("package.json", APP);
    for ext in VARIANTS {
        project = project.file(&format!("src/widgets.{ext}"), EXPRESSIONS);
    }
    let indexed = project.index();
    let graph = indexed.graph();
    let (expected_symbols, expected_supertypes) = expected_expressions();
    let got: Vec<(&str, Vec<String>, Vec<String>)> = VARIANTS
        .iter()
        .map(|ext| {
            let file = format!("src/widgets.{ext}");
            (
                *ext,
                expression_symbols(graph, &file),
                expression_supertypes(graph, &file),
            )
        })
        .collect();
    let want: Vec<(&str, Vec<String>, Vec<String>)> = VARIANTS
        .iter()
        .map(|ext| (*ext, expected_symbols.clone(), expected_supertypes.clone()))
        .collect();
    assert_eq!(got, want, "{}", graph.report());
}

/// An ArkTS named class expression is a class as a TypeScript one is
/// (#2499): upstream's ArkTS extractor takes the TypeScript extractor's
/// class types, and its class-expression languages name ArkTS. The `.ets`
/// copy of [`EXPRESSIONS`] reads as the `.ts` one.
#[test]
fn an_arkts_named_class_expression_is_a_class() {
    let indexed = Project::new()
        .file("package.json", APP)
        .file("src/widgets.ts", EXPRESSIONS)
        .file("src/widgets.ets", EXPRESSIONS)
        .index();
    let graph = indexed.graph();
    let (expected_symbols, expected_supertypes) = expected_expressions();
    let got: Vec<(&str, Vec<String>, Vec<String>)> = ["ts", "ets"]
        .iter()
        .map(|ext| {
            let file = format!("src/widgets.{ext}");
            (
                *ext,
                expression_symbols(graph, &file),
                expression_supertypes(graph, &file),
            )
        })
        .collect();
    let want: Vec<(&str, Vec<String>, Vec<String>)> = ["ts", "ets"]
        .iter()
        .map(|ext| (*ext, expected_symbols.clone(), expected_supertypes.clone()))
        .collect();
    assert_eq!(got, want, "{}", graph.report());
}

/// A class expression's name reaches it from inside alone (#2499): the
/// class's supertypes, super and this calls link, and nothing outside it
/// reaches it or its members by its name.
fn a_class_expressions_name_reaches_it_from_inside_alone(ext: &str) {
    let mut project = Project::new()
        .file("package.json", APP)
        .file(
            &format!("src/base.{ext}"),
            "export class Base { run() { return 1; } }\nexport function register(T) { return T; }\n",
        )
        .file(
            &format!("src/widgets.{ext}"),
            "import { Base, register } from './base';
register(class Widget extends Base {
  run() { return super.run(); }
  extra() { return this.run(); }
  other() { return new PanelImpl(); }
});
export const Panel = class PanelImpl extends Base {
  go() { return super.run(); }
};
export function make() { return new Widget(); }
export function panel() { return new Panel(); }
",
        )
        .file(
            &format!("src/shadow.{ext}"),
            "import { Base, register } from './base';
export class Gadget { run() { return 0; } }
export const list = [class Gadget extends Base { run() { return super.run(); } }];
export const Tool = class Tool extends Base { static make() { return new Tool(); } };
export function build() { return new Gadget(); }
export function tool() { return new Tool(); }
export function helper() { return Tool.make(); }
",
        );
    // nitro's shape: an interface, and a class expression of its name that a
    // factory returns. A value typed by the name is the interface's.
    if ext == "ts" {
        project = project.file(
            "src/env.ts",
            "export interface Env { fetch(url: string): string }\nexport function define() { return class Env { fetch(url: string) { return url; } }; }\nexport function use(env: Env) { return env.fetch(\"/\"); }\n",
        );
    }
    let indexed = project.index();
    let graph = indexed.graph();
    let widgets: Vec<String> = [
        "calls Panel::PanelImpl::go -> Base::run [instance-method 0.9]".to_string(),
        "calls Widget::extra -> Widget::run [exact-match 0.9]".to_string(),
        "calls Widget::run -> Base::run [instance-method 0.9]".to_string(),
        format!("calls src/widgets.{ext} -> register [import 0.9]"),
        "extends Panel::PanelImpl -> Base [import 0.9]".to_string(),
        "extends Widget -> Base [import 0.9]".to_string(),
        // `new Panel()` is the constant's, as before; `new Widget()` outside
        // the expression links nothing.
        "instantiates panel -> Panel [exact-match 0.9]".to_string(),
    ]
    .to_vec();
    let shadow: Vec<String> = [
        "calls list::Gadget::run -> Base::run [instance-method 0.9]",
        "extends Tool::Tool -> Base [import 0.9]",
        "extends list::Gadget -> Base [import 0.9]",
        // Outside the expressions, the declaration and the constant keep the
        // names, at the confidence they had; inside its own body, `Tool` is
        // the class.
        "instantiates Tool::Tool::make -> Tool::Tool [exact-match 0.4]",
        "instantiates build -> Gadget [exact-match 0.9]",
        "instantiates tool -> Tool [exact-match 0.9]",
    ]
    .iter()
    .map(|line| (*line).to_string())
    .collect();
    let mut got = vec![
        ("widgets", edges_from(graph, &format!("src/widgets.{ext}"))),
        ("shadow", edges_from(graph, &format!("src/shadow.{ext}"))),
    ];
    let mut want = vec![("widgets", widgets), ("shadow", shadow)];
    if ext == "ts" {
        got.push((
            "env",
            edges_from(graph, "src/env.ts")
                .into_iter()
                .filter(|edge| edge.starts_with("calls use"))
                .collect(),
        ));
        want.push((
            "env",
            vec!["calls use -> Env::fetch [instance-method 0.9]".to_string()],
        ));
    }
    assert_eq!(got, want, "{ext}\n{}", graph.report());
}

#[test]
fn a_javascript_class_expressions_name_reaches_it_from_inside_alone() {
    a_class_expressions_name_reaches_it_from_inside_alone("js");
}

#[test]
fn a_typescript_class_expressions_name_reaches_it_from_inside_alone() {
    a_class_expressions_name_reaches_it_from_inside_alone("ts");
}

/// An ArkTS class expression's name reaches it from inside alone, as a
/// TypeScript one's does (#2499): outside the expressions, `new Widget()`,
/// `w.extra()` and `new PanelImpl()` stay unresolved; inside them, the
/// supertypes and the `this` and `new` calls link. The fixture writes no
/// `super.m()`: ArkTS has no super rule (upstream `js-super-calls.ts`
/// leaves `arkts` out), so the shared probe's super calls read otherwise.
#[test]
fn an_arkts_class_expressions_name_reaches_it_from_inside_alone() {
    let indexed = Project::new()
        .file("package.json", APP)
        .file(
            "src/base.ets",
            "export class Base { run(): number { return 1; } }\nexport function register(c: object): void {}\n",
        )
        .file(
            "src/widgets.ets",
            "import { Base, register } from './base';
register(class Widget extends Base {
  run(): number { return this.extra(); }
  extra(): number { return 2; }
});
export const Panel = class PanelImpl extends Base {
  build(): void { new PanelImpl(); }
};
export function outside(): void { new PanelImpl(); }
",
        )
        .file(
            "src/user.ets",
            "import { Panel } from './widgets';
export function use(): void {
  const w = new Widget();
  w.extra();
  new Panel();
}
",
        )
        .index();
    let graph = indexed.graph();
    let outside: Vec<String> = {
        let mut out: Vec<String> = graph
            .unresolved
            .iter()
            .filter(|reference| {
                ["Widget", "w.extra", "PanelImpl"].contains(&reference.reference_name.as_str())
            })
            .filter_map(|reference| {
                let source = graph.node(&reference.from_node_id)?;
                Some(format!(
                    "{} {} {} -> ? {}",
                    reference.file_path,
                    reference.reference_kind,
                    source.qualified_name,
                    reference.reference_name
                ))
            })
            .collect();
        out.sort();
        out
    };
    let got = vec![
        ("widgets", edges_from(graph, "src/widgets.ets")),
        ("user", edges_from(graph, "src/user.ets")),
        ("unresolved", outside),
    ];
    let want: Vec<(&str, Vec<String>)> = vec![
        (
            "widgets",
            vec![
                "calls Widget::run -> Widget::extra [exact-match 0.9]",
                "calls src/widgets.ets -> register [import 0.9]",
                "extends Panel::PanelImpl -> Base [import 0.9]",
                "extends Widget -> Base [import 0.9]",
                "instantiates Panel::PanelImpl::build -> Panel::PanelImpl [exact-match 0.9]",
            ],
        ),
        // `new Panel()` is the constant's.
        ("user", vec!["instantiates use -> Panel [import 0.9]"]),
        (
            "unresolved",
            vec![
                "src/user.ets calls use -> ? w.extra",
                "src/user.ets instantiates use -> ? Widget",
                "src/widgets.ets instantiates outside -> ? PanelImpl",
            ],
        ),
    ]
    .into_iter()
    .map(|(name, lines)| (name, lines.into_iter().map(str::to_string).collect()))
    .collect();
    assert_eq!(got, want, "{}", graph.report());
}

/// A guess by a receiver's name never reaches a class expression's member
/// from code its value can't reach (#2499): lit's SSR DOM shim declares its
/// document and elements as class expressions.
#[test]
fn a_guess_by_name_never_reaches_a_class_expressions_member_from_outside() {
    let indexed = Project::new()
        .file("package.json", APP)
        .file(
            "src/dom-shim.ts",
            "export const DocumentShim = class Document {\n  createElement(tag: string) { return tag; }\n};\nexport const HTMLElementShim = class HTMLElement {\n  appendChild(child: unknown) { return child; }\n};\n",
        )
        .file(
            "src/format.ts",
            "export class Formatter { appendChild(node: unknown) { return node; } }\n",
        )
        .file(
            "src/view.ts",
            "let container: HTMLElement;\nexport function view() { container = document.createElement('div'); return container; }\n// A class expression of its own, which it reaches.\nexport const Local = class LocalView { show() { return 1; } };\nexport function mount(el: unknown) { container.appendChild(el); }\n",
        )
        .index();
    let graph = indexed.graph();
    // The shims are classes with their members.
    assert_eq!(
        node_in(
            graph,
            "src/dom-shim.ts",
            "HTMLElementShim::HTMLElement::appendChild"
        )
        .kind,
        "method",
        "{}",
        graph.report()
    );
    let got = ["view", "mount"].map(|name| (name, call_targets(graph, "src/view.ts", name)));
    assert_eq!(
        got,
        [("view", Vec::<String>::new()), ("mount", Vec::new())],
        "{}",
        graph.report()
    );
}

/// A class a CommonJS module exports is reached through `require` as a
/// declaration is (#2499): the class, its static method and its
/// instance's method, by what each module exports; a class expression the
/// module doesn't export stays out of reach.
#[test]
fn a_class_a_commonjs_module_exports_is_reached_through_require() {
    let indexed = Project::new()
        .file("package.json", APP)
        .file(
            "src/router.js",
            "module.exports = class Router {\n  static make() { return 1; }\n  route() { return 2; }\n};\n// A class expression the module doesn't export keeps its scope.\nregister(class Hidden { go() { return 3; } });\n",
        )
        .file(
            "src/store.js",
            "exports.Store = class StoreImpl {\n  static open() { return 4; }\n};\n",
        )
        .file(
            "src/app.js",
            "const Router = require('./router.js');\nconst { Store } = require('./store.js');\nexports.start = function start() {\n  const r = new Router();\n  Router.make();\n  Store.open();\n  new Hidden().go();\n  return r.route();\n};\n",
        )
        .index();
    let graph = indexed.graph();
    let start = node_in(graph, "src/app.js", "start");
    let mut targets: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| {
            edge.source == start.id && matches!(edge.kind.as_str(), "calls" | "instantiates")
        })
        .filter_map(|edge| {
            let target = graph.node(&edge.target)?;
            Some(format!(
                "{} {} {} [{}]",
                edge.kind,
                target.kind,
                target.qualified_name,
                edge.resolved_by().unwrap_or("")
            ))
        })
        .collect();
    targets.sort();
    assert_eq!(
        targets,
        vec![
            "calls method Router::make [import]".to_string(),
            "calls method Router::route [instance-method]".to_string(),
            "calls method StoreImpl::open [import]".to_string(),
            "instantiates class Router [import]".to_string(),
        ],
        "{}",
        graph.report()
    );
}

// ---------------------------------------------------------------------------
// jsx-override-dispatch (#2828)

fn jsx_override_project() -> super::support::Indexed {
    let classes = "export class Widget { render() { return null; } static create() { return 1; } }\nexport class Button extends Widget { render() { return null; } static create() { return 2; } }\nexport class Toggle extends Widget { static render() { return null; } }\n";
    Project::new()
        .file("package.json", APP)
        .file("src/widgets.tsx", classes)
        .file("src/widgets.jsx", classes)
        // An interface and an abstract base in a .ts file, implemented in .tsx.
        .file(
            "src/shape.ts",
            "export interface Shape { area(): number }\nexport abstract class Figure { abstract draw(): string; describe(): string { return this.draw(); } }\n",
        )
        .file(
            "src/Circle.tsx",
            "import { Shape, Figure } from './shape';\nexport class Circle extends Figure implements Shape {\n  area(): number { return 3; }\n  draw(): string { return \"o\"; }\n  view() { return <div />; }\n}\n",
        )
        // outline's shape: a base in a .tsx file, a subclass in a .ts one.
        .file(
            "src/BaseEmail.tsx",
            "export class BaseEmail { subject() { return \"\"; } render() { return <p />; } }\n",
        )
        .file(
            "src/WelcomeEmail.ts",
            "import { BaseEmail } from './BaseEmail';\nexport class WelcomeEmail extends BaseEmail { subject() { return \"Welcome\"; } }\n",
        )
        .index()
}

/// `.tsx` and `.jsx` classes link their overrides as `.ts` and `.js` ones
/// do, statics to statics, across `.ts` and `.tsx` files both ways (#2828).
#[test]
fn tsx_and_jsx_classes_link_their_overrides() {
    let indexed = jsx_override_project();
    let graph = indexed.graph();
    let same_file = vec![
        "Widget::render -> Button::render".to_string(),
        "static Widget::create -> static Button::create".to_string(),
    ];
    let got = [
        (
            "src/widgets.tsx",
            overrides_across(graph, "src/widgets.tsx"),
        ),
        (
            "src/widgets.jsx",
            overrides_across(graph, "src/widgets.jsx"),
        ),
        ("src/shape.ts", overrides_across(graph, "src/shape.ts")),
        (
            "src/BaseEmail.tsx",
            overrides_across(graph, "src/BaseEmail.tsx"),
        ),
    ];
    let want = [
        ("src/widgets.tsx", same_file.clone()),
        ("src/widgets.jsx", same_file),
        (
            "src/shape.ts",
            vec![
                "Figure::draw -> Circle::draw (Circle.tsx)".to_string(),
                "Shape::area -> Circle::area (Circle.tsx)".to_string(),
            ],
        ),
        (
            "src/BaseEmail.tsx",
            vec!["BaseEmail::subject -> WelcomeEmail::subject (WelcomeEmail.ts)".to_string()],
        ),
    ];
    assert_eq!(got, want, "{}", graph.report());
}
