//! Dart 3.13 primary and concise constructors (upstream #3406,
//! `dart-primary-constructors.test.ts`, `dart-generic-constructor-calls` and
//! their kernel-parity fixture `TorturePrimaryCtors.dart`).
//!
//! tree-sitter-dart 0.3.0 parses a class whose header declares its
//! constructor, `class Point(final int x, final int y) { … }`, with the
//! constructor in a `primary_constructor` node. The types a header's
//! parameters name are the class's, as a field's declared type is; a named
//! one (`class const Origin.zero(…)`) is a method of its class; the concise
//! constructors (`new named()`, `factory make()`) are the named
//! constructors they are, and `new()`, `factory()` and a primary
//! constructor's body part (`this : … { … }`) the unnamed one, which no
//! method stands for: their bodies are the class's.
//!
//! KEEP-RUST: a reference sits where this grammar's call starts, at the
//! callee rather than at its arguments, and the class of a named
//! constructor call through its name (`Concise.named(1)`) is no reference of
//! the caller.

use codegraph_core::types::{EdgeKind, ExtractionResult, Language, NodeKind};
use codegraph_extract::extract_source;

/// The issue's four forms, verbatim.
const ISSUE: &str = "// 1. Indexed as a class named `const`. Its members become `const::b`.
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

/// The rest of Dart 3.13's constructor syntax.
const CONSTRUCTORS: &str =
    "class Shape(final Offset origin, {required var Size size, Paint? paint});

class Label(String text) extends Widget {
  final String upper;
  this : upper = text.toUpperCase(), super(Key(text)) {
    log(upper);
  }
}

enum const Tone(final Color color) {
  light(Color(1)), dark(Color(0));
  this : assert(color != null);
}

class Concise {
  const new();
  new named(this.x);
  new () {}
  factory make() => Concise.named(1);
  factory() => Concise();
  const factory redirect() = Concise.new;
  final int x;
}

class const Origin.zero(final Offset at);
";

fn nodes_of(result: &ExtractionResult) -> Vec<String> {
    let mut nodes: Vec<String> = result
        .nodes
        .iter()
        .filter(|n| n.kind != NodeKind::File)
        .map(|n| format!("{} {}", n.kind.as_str(), n.qualified_name))
        .collect();
    nodes.sort();
    nodes
}

fn refs_of(result: &ExtractionResult, kinds: &[EdgeKind]) -> Vec<String> {
    let mut refs: Vec<String> = result
        .unresolved_references
        .iter()
        .filter(|r| kinds.contains(&r.reference_kind))
        .map(|r| {
            let from = result
                .nodes
                .iter()
                .find(|n| n.id == r.from_node_id)
                .map_or("?", |n| n.qualified_name.as_str());
            format!(
                "{from} {} {} {}:{}",
                r.reference_kind.as_str(),
                r.reference_name,
                r.line,
                r.col
            )
        })
        .collect();
    refs.sort();
    refs
}

#[test]
fn each_class_of_the_issue_is_named_and_keeps_its_members() {
    let result = extract_source("lib/forms.dart", ISSUE, Some(Language::Dart));
    assert_eq!(
        nodes_of(&result),
        [
            "class Bar",
            "class Foo",
            "class Point",
            "class _M",
            "method Bar::zero",
            "method Foo::b",
            "method Point::sum",
            "method _M::f",
        ]
    );
    // The supertypes, and no `implements ()`.
    assert_eq!(
        refs_of(&result, &[EdgeKind::Extends, EdgeKind::Implements]),
        [
            "Bar implements Baz 12:40",
            "Foo extends StatelessWidget 2:59"
        ]
    );
}

#[test]
fn the_constructors_dart_3_13_writes_are_read() {
    let result = extract_source("lib/constructors.dart", CONSTRUCTORS, Some(Language::Dart));
    // `new named()`, `factory make()`, `const factory redirect()` and the
    // header's `Origin.zero(…)` are named constructors; `new()`, `const
    // new()`, `factory()` and the body part of Label's primary constructor
    // are the unnamed one, which no method stands for.
    assert_eq!(
        nodes_of(&result),
        [
            "class Concise",
            "class Label",
            "class Origin",
            "class Shape",
            "enum Tone",
            "enum_member Tone::dark",
            "enum_member Tone::light",
            "method Concise::make",
            "method Concise::named",
            "method Concise::redirect",
            "method Origin::zero",
        ]
    );
    let method = |name: &str| {
        result
            .nodes
            .iter()
            .find(|n| n.qualified_name == name)
            .unwrap_or_else(|| panic!("{name}"))
    };
    let zero = method("Origin::zero");
    assert_eq!(
        (
            zero.return_type.as_deref(),
            zero.signature.as_deref(),
            zero.start_line
        ),
        (Some("Origin"), Some("(final Offset at)"), 25)
    );
    assert_eq!(
        method("Concise::make").return_type.as_deref(),
        Some("Concise")
    );
    assert_eq!(
        method("Concise::named").return_type.as_deref(),
        Some("Concise")
    );
    assert_eq!(
        refs_of(
            &result,
            &[EdgeKind::References, EdgeKind::Calls, EdgeKind::Extends]
        ),
        [
            // The unnamed factory's body is the class's, as the unnamed
            // constructor's is; so is the body of Label's primary
            // constructor.
            "Concise calls Concise 20:15",
            "Concise::make calls Concise.named 19:20",
            "Concise::redirect references Concise 21:29",
            "Label calls log 6:4",
            "Label extends Widget 3:33",
            "Origin references Offset 25:30",
            // A primary constructor's parameter types are its class's
            // (`String` is built in).
            "Shape references Offset 1:18",
            "Shape references Paint 1:58",
            "Shape references Size 1:47",
            "Tone references Color 10:22",
        ]
    );
}

/// A named constructor called with type arguments (`Future<void>.delayed(d)`,
/// `Map<String, int>.of(m)`) is a `constructor_invocation` in this grammar,
/// wherever it is written: upstream's grammar split some of them into
/// comparisons, which its extractor reads back; this one needs no such
/// reading. KEEP-RUST: the call is recorded by its constructor's name where
/// the type is written, and the type it is called through is no reference
/// (`Box` in `Box<Item>.named(1)`), its type arguments are.
#[test]
fn a_named_constructor_called_with_type_arguments_is_recorded_by_its_name() {
    let source = "import 'box.dart' as p;

Widget a() => BlocProvider<CounterCubit>.value(value: c, child: w);

Future<Object> b() async {
  final s = StreamController<Event>.broadcast();
  g(x: BlocProvider<CounterCubit>.value(value: c));
  await Future<void>.delayed(d);
  final l = [Box<Item>.named(1), Box<p.Item>.named(2)];
  final m = {'k': Pair<Item, Item>.of(x)};
  h(y: Pair<Item, Gem>.of(x), z: 2);
  final q = p.Box<Item>.named(3);
  final t = _Box<Item>.named(4).value;
  final u = List<Map<String, Item>>.from(v);
  BlocProvider<CounterCubit>.value(value: c);
  p.Box<Item>.named(5);
  return Future<int>.value(1).then((v) => v);
}
";
    let result = extract_source("lib/app.dart", source, Some(Language::Dart));
    assert_eq!(
        refs_of(&result, &[EdgeKind::References, EdgeKind::Calls]),
        [
            "a calls value 3:14",
            "a references CounterCubit 3:27",
            "a references Widget 3:0",
            "b calls broadcast 6:12",
            "b calls delayed 8:8",
            "b calls from 14:12",
            "b calls g 7:2",
            "b calls h 11:2",
            "b calls named 12:12",
            "b calls named 13:12",
            "b calls named 16:2",
            "b calls named 9:13",
            "b calls named 9:33",
            "b calls of 10:18",
            "b calls of 11:7",
            "b calls then 17:9",
            "b calls value 15:2",
            "b calls value 17:9",
            "b calls value 7:7",
            "b references CounterCubit 15:15",
            "b references CounterCubit 7:20",
            "b references Event 6:29",
            "b references Future 5:0",
            "b references Gem 11:18",
            "b references Item 10:23",
            "b references Item 10:29",
            "b references Item 11:12",
            "b references Item 12:18",
            "b references Item 13:17",
            "b references Item 14:29",
            "b references Item 16:8",
            "b references Item 9:17",
            "b references Item 9:39",
            "b references Map 14:17",
            "b references Object 5:7",
        ]
    );
}

/// The kernel-parity fixture: primary and concise constructors and the
/// generic named-constructor calls, its CRLF variant reading alike.
#[test]
fn the_primary_constructor_fixture_reads_alike_with_crlf_line_ends() {
    let source = include_str!("../fixtures/dart_primary_constructors/TorturePrimaryCtors.dart")
        .replace("\r\n", "\n");
    let lf = extract_source("TorturePrimaryCtors.dart", &source, Some(Language::Dart));
    let crlf = extract_source(
        "TorturePrimaryCtors.dart",
        &source.replace('\n', "\r\n"),
        Some(Language::Dart),
    );
    assert!(lf.nodes.len() >= 20, "{}", lf.nodes.len());
    assert_eq!(nodes_of(&lf), nodes_of(&crlf));
    let all = [
        EdgeKind::References,
        EdgeKind::Calls,
        EdgeKind::Extends,
        EdgeKind::Implements,
    ];
    assert_eq!(refs_of(&lf, &all), refs_of(&crlf, &all));
    // No `<anonymous>` method and no class named `const`: every constructor
    // Dart 3.13 writes is named or the unnamed one.
    assert!(
        !lf.nodes
            .iter()
            .any(|n| n.name == "<anonymous>" || n.name == "const"),
        "{:#?}",
        nodes_of(&lf)
    );
    for name in ["Foo", "Point", "Bar", "_M", "Label", "Concise"] {
        assert!(
            lf.nodes
                .iter()
                .any(|n| n.kind == NodeKind::Class && n.qualified_name == name),
            "class {name}: {:#?}",
            nodes_of(&lf)
        );
    }
    for name in [
        "Bar::zero",
        "Bar::one",
        "Concise::named",
        "Concise::make",
        "Concise::redirect",
        "Concise::_hidden",
    ] {
        assert!(
            lf.nodes
                .iter()
                .any(|n| n.kind == NodeKind::Method && n.qualified_name == name),
            "method {name}: {:#?}",
            nodes_of(&lf)
        );
    }
    // The header's parameter types are the class's.
    let point = refs_of(&lf, &[EdgeKind::References])
        .into_iter()
        .filter(|r| r.starts_with("Point references "))
        .collect::<Vec<_>>();
    assert_eq!(
        point,
        [
            "Point references Offset 11:18",
            "Point references Paint 11:58",
            "Point references Size 11:47"
        ]
    );
}
