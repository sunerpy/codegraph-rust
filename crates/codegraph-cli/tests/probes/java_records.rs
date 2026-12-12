//! A Java `record` is a class: its body holds methods, constructors (the
//! compact `Point { … }` one too), static fields and nested types, and its
//! header declares components, each a private field and a public accessor
//! `x()` (upstream `java-records.test.ts`, `3a93f57a`). An implicit accessor
//! is reached only through what types its receiver, never by a name-only
//! guess. An interface's constants are indexed as a `static final` field is
//! (`java-static-field-receivers.test.ts`, `bc9291af` #3055, its extraction
//! half). Upstream runs each case on two engines; here there is one.

use super::support::{Graph, Indexed, NodeRow, Project, assert_edge, assert_no_edge};

/// The nodes of `kind` whose qualified name is `qualified_name`.
fn node<'g>(graph: &'g Graph, qualified_name: &str, kind: &str) -> Vec<&'g NodeRow> {
    graph
        .nodes
        .iter()
        .filter(|node| node.qualified_name == qualified_name && node.kind == kind)
        .collect()
}

/// Whether an edge of `kind` joins the node qualified `source` to the node
/// qualified `target` (upstream `has`).
fn has(graph: &Graph, kind: &str, source: &str, target: &str) -> bool {
    graph.edges.iter().any(|edge| {
        edge.kind == kind
            && graph
                .node(&edge.source)
                .is_some_and(|node| node.qualified_name == source)
            && graph
                .node(&edge.target)
                .is_some_and(|node| node.qualified_name == target)
    })
}

const SHAPE: &str = "package p;\npublic interface Shape { double norm(); }\n";

const POINT: &str = "package p;

public record Point(int x, int y) implements Shape {
    public static final Point ORIGIN = new Point(0, 0);
    public Point {
        if (x < 0) throw new IllegalArgumentException();
    }
    public Point(int v) { this(v, v); }
    public double norm() { return Math.sqrt(x * x + y * y); }
    record Inner(String name) {}
}
";

const PAIR: &str = "package p;
public record Pair<A, B>(A first, B second) {
    public A left() { return first; }
}
";

const HTTP: &str = "package p;
public class Http {
    public record RemoteInfo(String remoteAddress, int port) {
        public String describe() { return remoteAddress + \":\" + port; }
        public String remoteAddress() { return remoteAddress.trim(); }
    }
    private RemoteInfo info;
    public String use(Point p, RemoteInfo param) {
        Point local = new Point(1, 2);
        double a = local.norm();
        double b = p.norm();
        String c = info.remoteAddress();
        String d = param.describe();
        int e = p.x();
        Pair<String, Integer> pr = new Pair<>(\"a\", 1);
        String f = pr.left();
        return c + d + a + b + e + f;
    }
}
";

fn fixture() -> Indexed {
    Project::new()
        .file("p/Shape.java", SHAPE)
        .file("p/Point.java", POINT)
        .file("p/Pair.java", PAIR)
        .file("p/Http.java", HTTP)
        .index()
}

/// Upstream `indexes a record as a class that contains its members and
/// implements its interfaces`.
#[test]
fn a_java_record_is_a_class_holding_its_members() {
    let project = fixture();
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(node(graph, "p::Point", "class").len(), 1, "{report}");
    assert_eq!(node(graph, "p::Pair", "class").len(), 1, "{report}");
    // Nested records qualify under their outer type.
    assert_eq!(
        node(graph, "p::Http::RemoteInfo", "class").len(),
        1,
        "{report}"
    );
    assert_eq!(node(graph, "p::Point::Inner", "class").len(), 1, "{report}");
    assert!(
        has(graph, "contains", "p::Http", "p::Http::RemoteInfo"),
        "{report}"
    );
    assert!(
        has(graph, "contains", "p::Point", "p::Point::Inner"),
        "{report}"
    );
    // Body members hang off the record, not the package.
    assert!(
        has(graph, "contains", "p::Point", "p::Point::norm"),
        "{report}"
    );
    assert!(node(graph, "p::norm", "function").is_empty(), "{report}");
    assert_eq!(
        node(graph, "p::Point::ORIGIN", "constant").len(),
        1,
        "{report}"
    );
    // Both the compact and the explicit constructor.
    assert_eq!(
        node(graph, "p::Point::Point", "method").len(),
        2,
        "{report}"
    );
    assert!(has(graph, "implements", "p::Point", "p::Shape"), "{report}");
}

/// Upstream `synthesizes a field and an accessor per component, never
/// shadowing a declared accessor`. Each accessor is marked as the record's
/// (a `record` decorator beside upstream's docstring).
#[test]
fn a_java_record_component_is_a_field_and_an_accessor() {
    let project = fixture();
    let graph = project.graph();
    let report = graph.report();
    let signatures = |qualified_name: &str, kind: &str| -> Vec<Option<String>> {
        node(graph, qualified_name, kind)
            .into_iter()
            .map(|node| node.signature.clone())
            .collect()
    };
    assert_eq!(
        signatures("p::Point::x", "field"),
        [Some("int x".to_string())],
        "{report}"
    );
    assert_eq!(
        signatures("p::Point::x", "method"),
        [Some("int x()".to_string())],
        "{report}"
    );
    assert_eq!(
        signatures("p::Pair::first", "field"),
        [Some("A first".to_string())],
        "{report}"
    );
    assert_eq!(
        node(graph, "p::Point::Inner::name", "method").len(),
        1,
        "{report}"
    );
    // RemoteInfo declares remoteAddress() itself: exactly one, the
    // hand-written one.
    let accessor = node(graph, "p::Http::RemoteInfo::remoteAddress", "method");
    assert_eq!(accessor.len(), 1, "{report}");
    assert_eq!(accessor[0].docstring, None, "{report}");
    assert!(
        !accessor[0]
            .decorators
            .as_array()
            .is_some_and(|decorators| decorators.iter().any(|d| d == "record")),
        "{report}"
    );
    let port = node(graph, "p::Http::RemoteInfo::port", "method");
    assert_eq!(port.len(), 1, "{report}");
    assert_eq!(
        port[0].docstring.as_deref(),
        Some("Implicit record component accessor"),
        "{report}"
    );
    assert_eq!(
        port[0].decorators,
        serde_json::json!(["record"]),
        "{report}"
    );
    assert_eq!(port[0].visibility.as_deref(), Some("public"), "{report}");
    let field = node(graph, "p::Http::RemoteInfo::port", "field");
    assert_eq!(field.len(), 1, "{report}");
    assert_eq!(field[0].visibility.as_deref(), Some("private"), "{report}");
}

/// Upstream `resolves calls on record-typed locals, fields and parameters to
/// the record`.
#[test]
fn a_call_on_a_record_typed_receiver_reaches_the_record() {
    let project = fixture();
    let graph = project.graph();
    let report = graph.report();
    // A local and a parameter.
    assert!(
        has(graph, "calls", "p::Http::use", "p::Point::norm"),
        "{report}"
    );
    assert!(
        !has(graph, "calls", "p::Http::use", "p::Shape::norm"),
        "{report}"
    );
    // A field.
    assert!(
        has(
            graph,
            "calls",
            "p::Http::use",
            "p::Http::RemoteInfo::remoteAddress"
        ),
        "{report}"
    );
    // A parameter.
    assert!(
        has(
            graph,
            "calls",
            "p::Http::use",
            "p::Http::RemoteInfo::describe"
        ),
        "{report}"
    );
    // An implicit accessor.
    assert!(
        has(graph, "calls", "p::Http::use", "p::Point::x"),
        "{report}"
    );
    // A generic record.
    assert!(
        has(graph, "calls", "p::Http::use", "p::Pair::left"),
        "{report}"
    );
    assert!(
        has(graph, "instantiates", "p::Http::use", "p::Point"),
        "{report}"
    );
}

/// Upstream `resolves a call on the record type itself when a sealed
/// interface permits it first`: `permits Circle,` in the interface's head is
/// no member named `Circle`.
#[test]
fn a_sealed_interface_s_permits_list_names_no_member() {
    let project = Project::new()
        .file(
            "p/Shape.java",
            "package p;\npublic sealed interface Shape permits Circle, Square {\n    double area();\n}\n",
        )
        .file(
            "p/Circle.java",
            "package p;\npublic record Circle(double r) implements Shape {\n    static Circle unit() { return new Circle(1); }\n    public double area() { return r * r; }\n    Circle twice() { return Circle.unit(); }\n}\n",
        )
        .file(
            "p/Square.java",
            "package p;\npublic record Square(double side) implements Shape {\n    public double area() { return side * side; }\n}\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    assert!(
        has(graph, "calls", "p::Circle::twice", "p::Circle::unit"),
        "{report}"
    );
    assert!(
        has(graph, "implements", "p::Circle", "p::Shape"),
        "{report}"
    );
    // The head mints no member of the interface.
    let members: Vec<&str> = graph
        .nodes
        .iter()
        .filter(|node| node.qualified_name.starts_with("p::Shape::"))
        .map(|node| node.qualified_name.as_str())
        .collect();
    assert_eq!(members, ["p::Shape::area"], "{report}");
}

const GUESS_POINT: &str = "package p;
public record Point(int x, int y) {
    int sum() { return x() + y(); }
}
";

const GUESS_USE: &str = "package p;
import java.util.List;
public class Use {
    int typed(Point p) { return p.x(); }
    void guessed(List<Object> points) { points.forEach(point -> point.x()); }
    int ref(List<Point> ps) { return ps.stream().mapToInt(Point::y).sum(); }
}
";

/// Upstream `reaches an implicit accessor through a typed receiver, never by
/// a name-only guess`: `point` in the lambda has no type the resolver can
/// read, and its name matching the record's is no evidence that it is one.
#[test]
fn an_implicit_accessor_is_reached_by_type_never_by_name() {
    let project = Project::new()
        .file("p/Point.java", GUESS_POINT)
        .file("p/Use.java", GUESS_USE)
        .index();
    let graph = project.graph();
    let report = graph.report();
    assert!(
        has(graph, "calls", "p::Use::typed", "p::Point::x"),
        "{report}"
    );
    assert!(
        has(graph, "references", "p::Use::ref", "p::Point::y"),
        "{report}"
    );
    assert!(
        has(graph, "calls", "p::Point::sum", "p::Point::x"),
        "{report}"
    );
    assert!(
        !has(graph, "calls", "p::Use::guessed", "p::Point::x"),
        "{report}"
    );
}

/// A bare call of an accessor's name from another class, and a call through
/// an untyped receiver named after the record, land on no accessor; a
/// hand-written method keeps the receiver-word match.
#[test]
fn an_implicit_accessor_is_no_name_match_from_outside_its_record() {
    let project = Project::new()
        .file(
            "p/Money.java",
            "package p;\npublic record Money(long amount, String currency) {}\n",
        )
        .file(
            "p/Ledger.java",
            "package p;\npublic class Ledger {\n    public long balance() { return 0; }\n}\n",
        )
        .file(
            "p/Report.java",
            "package p;\nimport java.util.List;\npublic class Report {\n    long own() { return amount(); }\n    long amount() { return 1; }\n}\n",
        )
        .file(
            "p/Stray.java",
            "package p;\nimport java.util.List;\npublic class Stray {\n    String bare() { return currency(); }\n    void guess(List<Object> monies) { monies.forEach(money -> money.amount()); }\n    void keptGuess(List<Object> ledgers) { ledgers.forEach(ledger -> ledger.balance()); }\n}\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    // The bare call is the class's own method.
    assert!(
        has(graph, "calls", "p::Report::own", "p::Report::amount"),
        "{report}"
    );
    assert!(
        !has(graph, "calls", "p::Report::own", "p::Money::amount"),
        "{report}"
    );
    // A bare call from a class the record is not.
    assert!(
        !has(graph, "calls", "p::Stray::bare", "p::Money::currency"),
        "{report}"
    );
    // An untyped receiver named after the record.
    assert!(
        !has(graph, "calls", "p::Stray::guess", "p::Money::amount"),
        "{report}"
    );
    // A hand-written method keeps the receiver-word match.
    assert!(
        has(graph, "calls", "p::Stray::keptGuess", "p::Ledger::balance"),
        "{report}"
    );
}

/// A record and a nested type of the same name each keep their own
/// qualified name; the nested record's methods are its own.
#[test]
fn a_java_record_and_a_same_named_nested_type_keep_their_names() {
    let project = Project::new()
        .file(
            "p/Event.java",
            "package p;\npublic record Event(String id) {\n    public record Event2(int n) { int twice() { return n * 2; } }\n    static class Event3 { void touch() {} }\n    String label() { return id; }\n}\n",
        )
        .file(
            "p/Outer.java",
            "package p;\npublic class Outer {\n    public record Event(String kind) { String upper() { return kind.toUpperCase(); } }\n}\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    assert_eq!(node(graph, "p::Event", "class").len(), 1, "{report}");
    assert_eq!(node(graph, "p::Outer::Event", "class").len(), 1, "{report}");
    assert_eq!(
        node(graph, "p::Event::Event2::twice", "method").len(),
        1,
        "{report}"
    );
    assert_eq!(
        node(graph, "p::Event::Event3::touch", "method").len(),
        1,
        "{report}"
    );
    assert_eq!(
        node(graph, "p::Event::label", "method").len(),
        1,
        "{report}"
    );
    assert_eq!(
        node(graph, "p::Outer::Event::upper", "method").len(),
        1,
        "{report}"
    );
    assert_eq!(
        node(graph, "p::Outer::Event::kind", "method").len(),
        1,
        "{report}"
    );
    assert!(
        node(graph, "p::Event::kind", "method").is_empty(),
        "{report}"
    );
    assert!(node(graph, "p::twice", "function").is_empty(), "{report}");
}

/// `java-static-field-receivers.test.ts`, `is indexed, as a static final
/// field is`: an interface's constants are constants.
#[test]
fn an_interface_constant_is_indexed() {
    let project = Project::new()
        .file(
            "r/Consts.java",
            "package r;\npublic interface Consts {\n    int MAX = 10;\n    Helper HELPER = new Helper();\n    String NAME = \"x\";\n    int LOW = 1, HIGH = 2;\n    void method();\n}\n",
        )
        .file(
            "r/Helper.java",
            "package r;\npublic class Helper { public void go() {} }\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    let mut constants: Vec<&NodeRow> = graph
        .nodes
        .iter()
        .filter(|node| node.file_path == "r/Consts.java" && node.kind == "constant")
        .collect();
    constants.sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
    assert_eq!(
        constants
            .iter()
            .map(|node| node.qualified_name.as_str())
            .collect::<Vec<_>>(),
        [
            "r::Consts::HELPER",
            "r::Consts::HIGH",
            "r::Consts::LOW",
            "r::Consts::MAX",
            "r::Consts::NAME"
        ],
        "{report}"
    );
    // Implicitly `public static final`.
    assert!(constants.iter().all(|node| node.is_static), "{report}");
    assert_eq!(
        constants[0].signature.as_deref(),
        Some("Helper HELPER"),
        "{report}"
    );
    // Its initializer is code the constant runs.
    assert_edge!(graph, "constant r::Consts::HELPER" => instantiates => "class r::Helper");
    assert_no_edge!(graph, "interface r::Consts" => instantiates => "class r::Helper");
}

/// The other two receiver-word guesses never settle on an implicit accessor
/// either: a receiver sharing a word with the record's name and the one
/// method of that name (`paidMoney.amount()`), and the best of several
/// (`paidMoney.currency()`, where `Wallet` declares a `currency()` too). The
/// best guess being an accessor is no answer at all: the call does not fall
/// to the hand-written method instead.
#[test]
fn no_receiver_word_guess_settles_on_an_implicit_accessor() {
    let project = Project::new()
        .file(
            "p/Money.java",
            "package p;\npublic record Money(long amount, String currency) {}\n",
        )
        .file(
            "p/Wallet.java",
            "package p;\npublic class Wallet {\n    public String currency() { return \"EUR\"; }\n}\n",
        )
        .file(
            "p/Till.java",
            "package p;\nimport java.util.List;\npublic class Till {\n    void sum(List<Object> paid) { paid.forEach(paidMoney -> paidMoney.amount()); }\n    void code(List<Object> paid) { paid.forEach(paidMoney -> paidMoney.currency()); }\n    void kept(List<Object> wallets) { wallets.forEach(myWallet -> myWallet.currency()); }\n}\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    assert!(
        !has(graph, "calls", "p::Till::sum", "p::Money::amount"),
        "{report}"
    );
    assert!(
        !has(graph, "calls", "p::Till::code", "p::Money::currency"),
        "{report}"
    );
    assert!(
        !has(graph, "calls", "p::Till::code", "p::Wallet::currency"),
        "{report}"
    );
    // A hand-written method keeps the guess.
    assert!(
        has(graph, "calls", "p::Till::kept", "p::Wallet::currency"),
        "{report}"
    );
}

/// A method's `throws` clause names no member: `Failure.raise()` in a record
/// that throws `Failure` is the class's static method.
#[test]
fn a_throws_clause_names_no_member() {
    let project = Project::new()
        .file(
            "p/Failure.java",
            "package p;\npublic class Failure extends Exception {\n    static void raise() {}\n}\n",
        )
        .file(
            "p/Task.java",
            "package p;\npublic record Task(String name) {\n    void check() throws Failure {\n        Failure.raise();\n    }\n}\n",
        )
        .index();
    let graph = project.graph();
    let report = graph.report();
    assert!(
        has(graph, "calls", "p::Task::check", "p::Failure::raise"),
        "{report}"
    );
}
