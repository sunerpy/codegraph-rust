//! What a Dart name reaches through a typedef, a library's private names and
//! Dart 3.13's constructors: a typedef references the types it aliases
//! (upstream `dart-typedef-refs.test.ts`, #2763); a `_name` is private to its
//! library, the library file and its parts (`dart-part-privacy`, #2832); a
//! primary constructor's parameter types are its class's, a named one and a
//! concise one are constructors its class's name reaches
//! (`dart-primary-constructors`, #3406); and a named constructor called with
//! type arguments links that constructor (`dart-generic-constructor-calls`,
//! #3406). Each upstream file is a project of its own.

use super::support::{Graph, Indexed, NodeRow, Project};

/// `files` indexed as one project.
fn index(files: &[(&str, &str)]) -> Indexed {
    let mut project = Project::new();
    for (path, source) in files {
        project = project.file(path, source);
    }
    project.index()
}

/// Mismatches collected over one project, reported together.
#[derive(Default)]
struct Checks {
    failed: Vec<String>,
}

impl Checks {
    fn eq<T: std::fmt::Debug + PartialEq>(&mut self, label: &str, got: T, want: T) {
        if got != want {
            self.failed
                .push(format!("{label}\n    got:  {got:?}\n    want: {want:?}"));
        }
    }

    #[track_caller]
    fn done(self, graph: &Graph) {
        assert!(
            self.failed.is_empty(),
            "{} mismatches:\n{}\n{}",
            self.failed.len(),
            self.failed.join("\n"),
            graph.report()
        );
    }
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

/// The one node of `file` other than an import whose qualified name is
/// `qualified_name`.
#[track_caller]
fn node<'g>(graph: &'g Graph, file: &str, qualified_name: &str) -> &'g NodeRow {
    let found: Vec<&NodeRow> = graph
        .nodes
        .iter()
        .filter(|n| n.file_path == file && n.qualified_name == qualified_name && n.kind != "import")
        .collect();
    assert_eq!(found.len(), 1, "{qualified_name} in {file}: {found:?}");
    found[0]
}

/// `kind file:qualified_name` of each target of the `kind` edges from the
/// node, without repeats, sorted.
fn targets(graph: &Graph, from: &NodeRow, kind: &str) -> Vec<String> {
    let mut found: Vec<String> = graph
        .edges
        .iter()
        .filter(|e| e.source == from.id && e.kind == kind)
        .filter_map(|e| graph.node(&e.target))
        .map(|n| format!("{} {}:{}", n.kind, n.file_path, n.qualified_name))
        .collect();
    found.sort();
    found.dedup();
    found
}

/// `kind file:name` of every node with an edge other than `contains` into
/// the node, without repeats, sorted.
fn callers(graph: &Graph, to: &NodeRow) -> Vec<String> {
    let mut found: Vec<String> = graph
        .edges
        .iter()
        .filter(|e| e.target == to.id && e.kind != "contains")
        .filter_map(|e| graph.node(&e.source))
        .map(|n| format!("{} {}:{}", n.kind, n.file_path, n.name))
        .collect();
    found.sort();
    found.dedup();
    found
}

// ----- dart-typedef-refs (#2763) -------------------------------------------

const TYPEDEFS: &[(&str, &str)] = &[
    (
        "pubspec.yaml",
        "name: repro\nenvironment:\n  sdk: \">=3.0.0 <4.0.0\"\n",
    ),
    // The issue's repro.
    (
        "lib/report.dart",
        "class Report {\n  final int score;\n  const Report(this.score);\n}\n",
    ),
    (
        "lib/callback.dart",
        "import 'report.dart';\n\ntypedef ReportCallback = void Function(Report r);\n",
    ),
    // A namesake reached only through the `m.` prefix.
    ("lib/model.dart", "class Report {}\n"),
    // Project types named like the type parameters, imported where those
    // are declared.
    ("lib/params.dart", "class T {}\n\nclass X {}\n"),
    // A project `Future` the typedefs' library does not import.
    ("lib/async.dart", "class Future {}\n"),
    (
        "lib/typedefs.dart",
        "import 'model.dart' as m;
import 'params.dart';
import 'report.dart';

typedef ReportMaker = Report Function();
typedef Reports = List<Report>;
typedef Report LegacyMaker(int n);
typedef Mapper<T> = T Function(Report r);
typedef Picker = T Function<T>(T a, Report r);
typedef Bounded<X extends Report> = List<X>;
typedef Sdk = Future<String>;
typedef Prefixed = m.Report;
typedef Pair = (Report, {m.Report other});
",
    ),
];

/// Upstream #2763: `callers` of a type list the typedefs built on it, an
/// import prefix names the type its import does, and a type parameter is no
/// project type of its name.
#[test]
fn dart_callers_of_a_type_list_the_typedefs_built_on_it() {
    let project = index(TYPEDEFS);
    let graph = project.graph();
    let report = node(graph, "lib/report.dart", "Report");
    let typedef = |name: &str| node(graph, "lib/typedefs.dart", name);
    let mut checks = Checks::default();
    checks.eq(
        "callers of Report",
        callers(graph, report)
            .into_iter()
            .filter(|c| c.starts_with("type_alias"))
            .collect(),
        strings(&[
            "type_alias lib/callback.dart:ReportCallback",
            "type_alias lib/typedefs.dart:Bounded",
            "type_alias lib/typedefs.dart:LegacyMaker",
            "type_alias lib/typedefs.dart:Mapper",
            "type_alias lib/typedefs.dart:Pair",
            "type_alias lib/typedefs.dart:Picker",
            "type_alias lib/typedefs.dart:ReportMaker",
            "type_alias lib/typedefs.dart:Reports",
        ]),
    );
    let report_class = strings(&["class lib/report.dart:Report"]);
    // A prefixed type is the one its import names.
    checks.eq(
        "Prefixed",
        targets(graph, typedef("Prefixed"), "references"),
        strings(&["class lib/model.dart:Report"]),
    );
    checks.eq(
        "Pair",
        targets(graph, typedef("Pair"), "references"),
        strings(&[
            "class lib/model.dart:Report",
            "class lib/report.dart:Report",
        ]),
    );
    // A type parameter is not the project's `T` or `X`, though both are
    // imported.
    for name in ["Mapper", "Picker", "Bounded"] {
        checks.eq(
            name,
            targets(graph, typedef(name), "references"),
            report_class.clone(),
        );
    }
    checks.eq(
        "callers of T",
        callers(graph, node(graph, "lib/params.dart", "T")),
        Vec::new(),
    );
    checks.eq(
        "callers of X",
        callers(graph, node(graph, "lib/params.dart", "X")),
        Vec::new(),
    );
    // The SDK's Future is not a project class the library does not import.
    checks.eq(
        "Sdk",
        targets(graph, typedef("Sdk"), "references"),
        Vec::new(),
    );
    checks.eq(
        "callers of Future",
        callers(graph, node(graph, "lib/async.dart", "Future")),
        Vec::new(),
    );
    // The legacy typedef is named LegacyMaker; nothing else is named Report
    // there.
    checks.eq(
        "Report in typedefs.dart",
        graph
            .nodes
            .iter()
            .filter(|n| n.file_path == "lib/typedefs.dart" && n.name == "Report")
            .count(),
        0,
    );
    checks.eq(
        "LegacyMaker",
        targets(graph, typedef("LegacyMaker"), "references"),
        report_class,
    );
    checks.done(graph);
}

// ----- dart-part-privacy (#2832) -------------------------------------------

/// The issue's library (a library file and three parts, one of them in a
/// subdirectory), a library with a generated part, and a library that uses
/// both.
const GREETER: &[(&str, &str)] = &[
    (
        "lib/greeter.dart",
        "part 'greeter_format.dart';
part 'greeter_shout.dart';
part 'src/_greeter_whisper.dart';

class Greeter with _Formatting, _Shouting, _Whispering {
  String greet(String name) => _format(name); // library file -> private member in a part
  String hello() => _local();                 // same-file control
  String _local() => 'hi';
}

void _trace(String s) => print(s);
",
    ),
    (
        "lib/greeter_format.dart",
        "part of 'greeter.dart';

mixin _Formatting {
  String _format(String name) {
    _trace(name); // part -> private top-level function in the library file
    return 'Hello, $name';
  }
}
",
    ),
    (
        "lib/greeter_shout.dart",
        "part of 'greeter.dart';

mixin _Shouting on _Formatting {
  String shout(String name) => _format(name).toUpperCase(); // part -> sibling part
  String echo(Greeter g) => g._local(); // part -> private member, through a receiver
}
",
    ),
    (
        "lib/src/_greeter_whisper.dart",
        "part of '../greeter.dart';

mixin _Whispering on _Formatting {
  String whisper(String name) => _format(name).toLowerCase(); // part in a subdirectory -> sibling part
  void log(String s) => _trace(s); // -> the library file's, not the namesake beside this part
}
",
    ),
    // What code generators write into a part: json_serializable's
    // `_$UserFromJson`, and a base class like riverpod_generator's
    // `_$Counter`.
    (
        "lib/models/user.dart",
        "part 'user.g.dart';

class User {
  final String name;
  User(this.name);
  factory User.fromJson(Map<String, dynamic> json) => _$UserFromJson(json);
}

class Counter extends _$Counter {}
",
    ),
    (
        "lib/models/user.g.dart",
        "part of 'user.dart';

User _$UserFromJson(Map<String, dynamic> json) => User(json['name'] as String);

abstract class _$Counter {}
",
    ),
    // Another library: the greeter library's privates are not its to name,
    // even through an import.
    (
        "lib/other.dart",
        "import 'greeter.dart';
import 'models/user.dart';

void callsOther(Greeter g, Object o) {
  _trace('x');
  g._local();
  if (o is _$Counter) _$UserFromJson({});
}
",
    ),
    // A library that keeps its own `_trace` and `_local`, beside the
    // greeter's part in lib/src/ and so nearer it than the greeter's own.
    (
        "lib/src/farewell.dart",
        "void _trace(String s) => print(s);

class Farewell {
  String _local() => 'bye';
  String bye() => _local();
}

void wave() => _trace('wave');
",
    ),
    // A library whose part is named by the library's name.
    (
        "lib/named.dart",
        "library app.named;

part 'named_part.dart';

int _seed() => 6;
",
    ),
    (
        "lib/named_part.dart",
        "part of app.named;

int usesSeed() => _seed();
",
    ),
    // A part whose library the project doesn't have: its own file is all it
    // can see.
    (
        "lib/stray_part.dart",
        "part of 'missing.dart';

int usesStray() => _seed();
",
    ),
    // A function declared in another function's body is no name the
    // library's other files can call.
    (
        "lib/local.dart",
        "part 'local_part.dart';

void outer() {
  void _make() {}
  _make();
}
",
    ),
    (
        "lib/local_part.dart",
        "part of 'local.dart';

void usesMake() => _make();
",
    ),
];

/// `kind source -> target_file:target_qualified_name` for every edge of
/// `kinds` out of the nodes of `files`, sorted.
fn edges_of(graph: &Graph, files: &[&str], kinds: &[&str]) -> Vec<String> {
    let mut found: Vec<String> = graph
        .edges
        .iter()
        .filter(|e| kinds.contains(&e.kind.as_str()))
        .filter_map(|e| {
            let source = graph.node(&e.source)?;
            if !files.contains(&source.file_path.as_str()) {
                return None;
            }
            let target = graph.node(&e.target)?;
            Some(format!(
                "{} {} -> {}:{}",
                e.kind, source.qualified_name, target.file_path, target.qualified_name
            ))
        })
        .collect();
    found.sort();
    found
}

/// [`edges_of`] for `calls` alone, without the kind.
fn calls_of(graph: &Graph, files: &[&str]) -> Vec<String> {
    edges_of(graph, files, &["calls"])
        .into_iter()
        .map(|edge| edge["calls ".len()..].to_string())
        .collect()
}

/// Upstream #2832: a Dart `_name` is private to its library, the library
/// file and every file its `part` directives name, with a pubspec.yaml
/// above the files or without one.
#[test]
fn dart_a_private_name_is_its_librarys_across_its_parts() {
    let mut all = Checks::default();
    let mut reports = Vec::new();
    for pubspec in [true, false] {
        let mut files: Vec<(&str, &str)> = GREETER.to_vec();
        if pubspec {
            files.push(("pubspec.yaml", "name: greeter\n"));
        }
        let project = index(&files);
        let graph = project.graph();
        let label = |case: &str| {
            format!(
                "[{} a pubspec] {case}",
                if pubspec { "with" } else { "without" }
            )
        };
        let mut checks = Checks::default();
        // A call to a private member or function declared in another file
        // of the library links.
        checks.eq(
            &label("the greeter library"),
            calls_of(
                graph,
                &[
                    "lib/greeter.dart",
                    "lib/greeter_format.dart",
                    "lib/greeter_shout.dart",
                    "lib/src/_greeter_whisper.dart",
                ],
            ),
            strings(&[
                "Greeter::greet -> lib/greeter_format.dart:_Formatting::_format",
                "Greeter::hello -> lib/greeter.dart:Greeter::_local",
                "_Formatting::_format -> lib/greeter.dart:_trace",
                "_Shouting::echo -> lib/greeter.dart:Greeter::_local",
                "_Shouting::shout -> lib/greeter_format.dart:_Formatting::_format",
                "_Whispering::log -> lib/greeter.dart:_trace",
                "_Whispering::whisper -> lib/greeter_format.dart:_Formatting::_format",
            ]),
        );
        // The private function and class a generated part declares.
        checks.eq(
            &label("the generated part"),
            edges_of(graph, &["lib/models/user.dart"], &["calls", "extends"]),
            strings(&[
                "calls User::fromJson -> lib/models/user.g.dart:_$UserFromJson",
                "extends Counter -> lib/models/user.g.dart:_$Counter",
            ]),
        );
        // Another library's private names never link, even where the file
        // imports that library: only the public `Greeter` the parameter
        // names.
        checks.eq(
            &label("another library"),
            edges_of(
                graph,
                &["lib/other.dart"],
                &["calls", "references", "instantiates"],
            ),
            strings(&["references callsOther -> lib/greeter.dart:Greeter"]),
        );
        // Another library's private namesakes stay that library's.
        checks.eq(
            &label("farewell"),
            calls_of(graph, &["lib/src/farewell.dart"]),
            strings(&[
                "Farewell::bye -> lib/src/farewell.dart:Farewell::_local",
                "wave -> lib/src/farewell.dart:_trace",
            ]),
        );
        // The library a part names by library name.
        checks.eq(
            &label("named part"),
            calls_of(graph, &["lib/named_part.dart"]),
            strings(&["usesSeed -> lib/named.dart:_seed"]),
        );
        // Nothing from a part whose library isn't in the project.
        checks.eq(
            &label("stray part"),
            calls_of(graph, &["lib/stray_part.dart"]),
            Vec::new(),
        );
        // A function local to another function of the library is no call
        // target of its parts.
        checks.eq(
            &label("local function"),
            calls_of(graph, &["lib/local_part.dart"]),
            Vec::new(),
        );
        all.failed.extend(checks.failed);
        reports.push(graph.report());
    }
    assert!(
        all.failed.is_empty(),
        "{} mismatches:\n{}\n{}",
        all.failed.len(),
        all.failed.join("\n"),
        reports.join("\n")
    );
}

// ----- dart-primary-constructors (#3406) -----------------------------------

/// The issue's four forms, verbatim.
const PRIMARY_ISSUE: &str = "// 1. Indexed as a class named `const`. Its members become `const::b`.
class const Foo({required final int a, super.key}) extends StatelessWidget {
  int get b => a;
}

// 2. The whole file parses as one top-level ERROR node. No class, no members.
class Point(final int x, final int y) {
  int sum() => x + y;
}

// 3. Same as 2.
class const Bar(final int v) implements Baz {
  const Bar.zero() : this(0);
}

// 4. Named correctly, but `()` is read as an `implements` clause,
//    so the class gets an `implements ()` reference.
abstract final class _M() {
  static void f() {}
}
";

/// Upstream #3406: classes with primary constructors are indexed, and a
/// named primary constructor and the concise ones are constructors the
/// class's name reaches, as `Bar.zero()` is.
#[test]
fn dart_classes_with_primary_constructors_are_indexed_and_their_uses_link() {
    let forms = format!("import 'base.dart';\n{PRIMARY_ISSUE}");
    let project = index(&[
        (
            "pubspec.yaml",
            "name: app\nenvironment:\n  sdk: \">=3.13.0 <4.0.0\"\n",
        ),
        ("lib/forms.dart", &forms),
        (
            "lib/base.dart",
            "class StatelessWidget {
  const StatelessWidget({Object? key});
}

abstract interface class Baz {}

class Offset {}
",
        ),
        (
            "lib/use.dart",
            "import 'base.dart';
import 'forms.dart';

class Canvas(final Offset origin) {
  int area(Point p) => p.sum();
}

class const Spot.at(final Offset offset);

class Pin {
  new at(this.x);
  factory make() => Pin.at(0);
  final int x;
}

int draw() => Bar.zero().v + Point(1, 2).sum() + Spot.at(Offset()).hashCode + Pin.make().x;
",
        ),
    ]);
    let graph = project.graph();
    let names = |from: &NodeRow, kind: &str| -> Vec<String> {
        let mut found: Vec<String> = graph
            .edges
            .iter()
            .filter(|e| e.source == from.id && e.kind == kind)
            .filter_map(|e| graph.node(&e.target))
            .map(|n| n.qualified_name.clone())
            .collect();
        found.sort();
        found.dedup();
        found
    };
    let mut checks = Checks::default();
    // No class is named `const`, and each is found by its own name.
    checks.eq(
        "nodes named const",
        graph
            .nodes
            .iter()
            .filter(|n| n.file_path == "lib/forms.dart" && n.name == "const")
            .count(),
        0,
    );
    for name in ["Foo", "Point", "Bar", "_M"] {
        checks.eq(
            name,
            node(graph, "lib/forms.dart", name).kind.as_str(),
            "class",
        );
    }
    checks.eq(
        "Foo extends",
        names(node(graph, "lib/forms.dart", "Foo"), "extends"),
        strings(&["StatelessWidget"]),
    );
    checks.eq(
        "Bar implements",
        names(node(graph, "lib/forms.dart", "Bar"), "implements"),
        strings(&["Baz"]),
    );
    checks.eq(
        "_M implements",
        names(node(graph, "lib/forms.dart", "_M"), "implements"),
        Vec::new(),
    );
    checks.eq(
        "Canvas references",
        names(node(graph, "lib/use.dart", "Canvas"), "references"),
        strings(&["Offset"]),
    );
    checks.eq(
        "Canvas::area calls",
        names(node(graph, "lib/use.dart", "Canvas::area"), "calls"),
        strings(&["Point::sum"]),
    );
    let draw = node(graph, "lib/use.dart", "draw");
    checks.eq(
        "draw calls",
        names(draw, "calls"),
        strings(&["Bar::zero", "Pin::make", "Point::sum", "Spot::at"]),
    );
    checks.eq(
        "draw instantiates",
        names(draw, "instantiates"),
        strings(&["Offset", "Point"]),
    );
    checks.eq(
        "Pin::make calls",
        names(node(graph, "lib/use.dart", "Pin::make"), "calls"),
        strings(&["Pin::at"]),
    );
    checks.done(graph);
}

/// Extension types whose header names a constructor or type parameters
/// (`extension type const Meters.of(…)`, `extension type Wrap<T>(…)`): the
/// type is named by its identifier alone, as upstream names it, and a named
/// representation is the type's named constructor, as a class's named
/// primary constructor is (`class const Origin.zero(…)`). KEEP-RUST: upstream
/// mints no node for the representation's name, so `Meters.of(…)` stays
/// unresolved there.
#[test]
fn dart_an_extension_type_is_named_by_its_type_and_its_named_representation_constructs_it() {
    let project = index(&[
        ("pubspec.yaml", "name: app\n"),
        (
            "lib/types.dart",
            "extension type const Meters.of(final double value) {}

extension type Wrap<T>(T value) {}

extension type const Token._(String raw) {}

extension type Yards._(int v) {
  factory Yards.parse(String s) => Yards._(int.parse(s));
}
",
        ),
        (
            "lib/use.dart",
            "import 'types.dart';

Meters total(Meters a) => Meters.of(a.value + 1);

Wrap<int> wrap(int x) => Wrap(x);

Token? keep(Token t) => t;

Yards yards(String s) => Yards.parse(s);
",
        ),
    ]);
    let graph = project.graph();
    // The qualified names the `kind` edges from the node `file:qualified_name`
    // reach, or a line saying there is no such node.
    let names = |file: &str, qualified_name: &str, kind: &str| -> Vec<String> {
        let from: Vec<&NodeRow> = graph
            .nodes
            .iter()
            .filter(|n| {
                n.file_path == file && n.qualified_name == qualified_name && n.kind != "import"
            })
            .collect();
        let [from] = from.as_slice() else {
            return vec![format!("{} nodes {qualified_name}", from.len())];
        };
        let mut found: Vec<String> = graph
            .edges
            .iter()
            .filter(|e| e.source == from.id && e.kind == kind)
            .filter_map(|e| graph.node(&e.target))
            .map(|n| n.qualified_name.clone())
            .collect();
        found.sort();
        found.dedup();
        found
    };
    let mut checks = Checks::default();
    let mut declared: Vec<String> = graph
        .nodes
        .iter()
        .filter(|n| {
            n.file_path == "lib/types.dart" && matches!(n.kind.as_str(), "class" | "method")
        })
        .map(|n| format!("{} {}", n.kind, n.qualified_name))
        .collect();
    declared.sort();
    checks.eq(
        "types.dart",
        declared,
        strings(&[
            "class Meters",
            "class Token",
            "class Wrap",
            "class Yards",
            "method Meters::of",
            "method Token::_",
            "method Yards::_",
            "method Yards::parse",
        ]),
    );
    for (label, file, from, kind, want) in [
        (
            "Yards::parse calls",
            "lib/types.dart",
            "Yards::parse",
            "calls",
            &["Yards::_"][..],
        ),
        (
            "total references",
            "lib/use.dart",
            "total",
            "references",
            &["Meters"],
        ),
        (
            "total calls",
            "lib/use.dart",
            "total",
            "calls",
            &["Meters::of"],
        ),
        (
            "wrap references",
            "lib/use.dart",
            "wrap",
            "references",
            &["Wrap"],
        ),
        (
            "wrap instantiates",
            "lib/use.dart",
            "wrap",
            "instantiates",
            &["Wrap"],
        ),
        (
            "keep references",
            "lib/use.dart",
            "keep",
            "references",
            &["Token"],
        ),
        (
            "yards references",
            "lib/use.dart",
            "yards",
            "references",
            &["Yards"],
        ),
        (
            "yards calls",
            "lib/use.dart",
            "yards",
            "calls",
            &["Yards::parse"],
        ),
    ] {
        checks.eq(label, names(file, from, kind), strings(want));
    }
    checks.done(graph);
}

// ----- dart-generic-constructor-calls (#3406) ------------------------------

/// Upstream #3406: a named constructor called with type arguments links
/// that constructor, wherever it is written. KEEP-RUST: the class a named
/// constructor's invocation names is no reference of the call's function
/// (as the class of a `new` or `const` call is not), where upstream also
/// references it; the type arguments are.
#[test]
fn dart_a_named_constructor_called_with_type_arguments_links_it() {
    let project = index(&[
        (
            "pubspec.yaml",
            "name: app\nenvironment:\n  sdk: \">=3.13.0 <4.0.0\"\n",
        ),
        (
            "lib/box.dart",
            "class Item {}

class Gem {}

class Box<T> {
  Box.named(int i);
}

class Pair<A, B> {
  Pair._();

  factory Pair.of(Object source) => Pair._();
}

class BlocProvider<T> {
  const BlocProvider.value({required Object value});
}
",
        ),
        (
            "lib/app.dart",
            "import 'box.dart';
import 'box.dart' as p;

Object build(Object c) => BlocProvider<Item>.value(value: c);

Object make() {
  final l = [Box<Item>.named(1), Box<p.Item>.named(2)];
  final m = {'k': Pair<Item, Gem>.of(l)};
  final q = p.Box<Item>.named(3);
  return [m, q];
}
",
        ),
    ]);
    let graph = project.graph();
    let names = |from: &str, kind: &str| -> Vec<String> {
        let from = node(graph, "lib/app.dart", from);
        let mut found: Vec<String> = graph
            .edges
            .iter()
            .filter(|e| e.source == from.id && e.kind == kind)
            .filter_map(|e| graph.node(&e.target))
            .map(|n| n.qualified_name.clone())
            .collect();
        found.sort();
        found.dedup();
        found
    };
    let mut checks = Checks::default();
    checks.eq(
        "build calls",
        names("build", "calls"),
        strings(&["BlocProvider::value"]),
    );
    checks.eq(
        "build references",
        names("build", "references"),
        strings(&["Item"]),
    );
    checks.eq(
        "make calls",
        names("make", "calls"),
        strings(&["Box::named", "Pair::of"]),
    );
    checks.eq(
        "make references",
        names("make", "references"),
        strings(&["Gem", "Item"]),
    );
    checks.done(graph);
}
