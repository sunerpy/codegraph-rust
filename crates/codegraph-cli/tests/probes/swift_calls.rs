//! What a Swift call reaches through its wrappers and its overloads, and
//! which supertypes a type's head names: a call through a prefix operator,
//! `try` or `await` keeps its callee and receiver (upstream
//! `swift-wrapped-call-receivers.test.ts`, #2686); a local declared through
//! `try`, `await` or a generic constructor has the type constructed
//! (`swift-try-initialized-locals`, #2689); a closure goes to the overload
//! that takes a function (`swift-overload-closure`, #3186); and a type's
//! supertypes are those its own header names, not a nested type's
//! (`swift-type-visibility`'s #3213 cases, #3339). Each upstream file is a
//! project of its own.

use super::support::{Graph, Indexed, Project};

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

/// The qualified names of the Swift nodes the `kinds` edges from the node
/// `source` (a selector's qualified name and kind) reach, sorted.
fn reached(graph: &Graph, kind: &str, qualified_name: &str, kinds: &[&str]) -> Vec<String> {
    let from: Vec<&str> = graph
        .nodes
        .iter()
        .filter(|n| n.kind == kind && n.qualified_name == qualified_name)
        .map(|n| n.id.as_str())
        .collect();
    assert_eq!(from.len(), 1, "one {kind} {qualified_name}: {from:?}");
    let mut names: Vec<String> = graph
        .edges
        .iter()
        .filter(|e| e.source == from[0] && kinds.contains(&e.kind.as_str()))
        .filter_map(|e| graph.node(&e.target))
        .filter(|n| n.language == "swift")
        .map(|n| n.qualified_name.clone())
        .collect();
    names.sort();
    names
}

/// The `calls` edges from the method `qualified_name` to methods named
/// `callee`, as `target@file:line` where `line` is the target's first line.
fn called_overloads(graph: &Graph, qualified_name: &str, callee: &str) -> Vec<String> {
    called_from(graph, qualified_name, None, callee)
}

/// [`called_overloads`] from the overload of `qualified_name` that starts on
/// `line`.
fn called_from_line(graph: &Graph, qualified_name: &str, line: i64, callee: &str) -> Vec<String> {
    called_from(graph, qualified_name, Some(line), callee)
}

fn called_from(
    graph: &Graph,
    qualified_name: &str,
    line: Option<i64>,
    callee: &str,
) -> Vec<String> {
    let from: Vec<&str> = graph
        .nodes
        .iter()
        .filter(|n| {
            n.kind == "method"
                && n.qualified_name == qualified_name
                && line.is_none_or(|line| n.start_line == line)
        })
        .map(|n| n.id.as_str())
        .collect();
    assert_eq!(from.len(), 1, "one method {qualified_name}: {from:?}");
    let mut names: Vec<String> = graph
        .edges
        .iter()
        .filter(|e| e.source == from[0] && e.kind == "calls")
        .filter_map(|e| graph.node(&e.target))
        .filter(|n| n.name == callee)
        .map(|n| format!("{}@{}:{}", n.qualified_name, n.file_path, n.start_line))
        .collect();
    names.sort();
    names
}

// ----- swift-wrapped-call-receivers (#2686) --------------------------------

const WRAPPED_SCREEN: (&str, &str) = (
    "Sources/App/Screen.swift",
    "final class Screen {
    let store = Store()
    func isReady() -> Bool { true }
    func one() -> Bool { !isReady() }
    func two(_ id: Int) -> Bool { !store.contains(id) }
    func three() -> Bool { !Config.check() }
    func four() -> Int { -Config.offset() }
    func five() -> Bool { !Settings.Defaults.isOn() }
    func six(_ s: String) throws -> Int { try Parser.make().parse(s) }
    func seven(_ s: String) -> Int { try! Reader().read(s) }
    func eight(_ s: String) async throws -> Int { try await Loader.shared().fetch(s) }
    func nine() -> Bool { !(isReady()) }
}
",
);

/// Upstream's `FILES`, each target's namesake on another type declared after
/// it.
const WRAPPED: &[(&str, &str)] = &[
    (
        "Sources/App/Store.swift",
        "final class Store {
    func contains(_ id: Int) -> Bool { false }
}
final class Bag {
    func contains(_ id: Int) -> Bool { true }
}
",
    ),
    (
        "Sources/App/Config.swift",
        "enum Config {
    static func check() -> Bool { true }
    static func offset() -> Int { 1 }
}
enum Audit {
    static func check() -> Bool { false }
    static func offset() -> Int { 2 }
}
",
    ),
    (
        "Sources/App/Settings.swift",
        "enum Settings {
    enum Defaults {
        static func isOn() -> Bool { true }
    }
}
enum Flags {
    enum Defaults {
        static func isOn() -> Bool { false }
    }
}
",
    ),
    (
        "Sources/App/Parser.swift",
        "final class Parser {
    static func make() -> Parser { Parser() }
    func parse(_ s: String) throws -> Int { 0 }
}
final class Lexer {
    func parse(_ s: String) throws -> Int { 1 }
}
final class Reader {
    func read(_ s: String) throws -> Int { 0 }
}
final class Tape {
    func read(_ s: String) throws -> Int { 1 }
}
final class Loader {
    static func shared() -> Loader { Loader() }
    func fetch(_ s: String) async throws -> Int { 0 }
}
final class Cache {
    func fetch(_ s: String) async throws -> Int { 1 }
}
",
    ),
    WRAPPED_SCREEN,
];

/// The same declarations with every namesake declared first, so neither a
/// first-declared guess nor the declaration order picks the target.
const WRAPPED_DECOYS_FIRST: &[(&str, &str)] = &[
    (
        "Sources/App/Store.swift",
        "final class Bag {
    func contains(_ id: Int) -> Bool { true }
}
final class Store {
    func contains(_ id: Int) -> Bool { false }
}
",
    ),
    (
        "Sources/App/Config.swift",
        "enum Audit {
    static func check() -> Bool { false }
    static func offset() -> Int { 2 }
}
enum Config {
    static func check() -> Bool { true }
    static func offset() -> Int { 1 }
}
",
    ),
    (
        "Sources/App/Settings.swift",
        "enum Flags {
    enum Defaults {
        static func isOn() -> Bool { false }
    }
}
enum Settings {
    enum Defaults {
        static func isOn() -> Bool { true }
    }
}
",
    ),
    (
        "Sources/App/Parser.swift",
        "final class Lexer {
    func parse(_ s: String) throws -> Int { 1 }
}
final class Parser {
    static func make() -> Parser { Parser() }
    func parse(_ s: String) throws -> Int { 0 }
}
final class Tape {
    func read(_ s: String) throws -> Int { 1 }
}
final class Reader {
    func read(_ s: String) throws -> Int { 0 }
}
final class Cache {
    func fetch(_ s: String) async throws -> Int { 1 }
}
final class Loader {
    static func shared() -> Loader { Loader() }
    func fetch(_ s: String) async throws -> Int { 0 }
}
",
    ),
    WRAPPED_SCREEN,
];

/// Upstream #2686: a call through a prefix operator, `try` or `await` keeps
/// its name and receiver, whichever of two namesakes is declared first.
#[test]
fn swift_a_call_through_a_prefix_operator_try_or_await_keeps_its_name_and_receiver() {
    let mut all = Checks::default();
    let mut reports = Vec::new();
    for (order, files) in [
        ("declared first", WRAPPED),
        ("declared second", WRAPPED_DECOYS_FIRST),
    ] {
        let project = index(files);
        let graph = project.graph();
        let reach = |caller: &str| {
            reached(
                graph,
                "method",
                &format!("Screen::{caller}"),
                &["calls", "instantiates"],
            )
        };
        let mut checks = Checks::default();
        // `!isReady()` was a call of `!isReady`.
        checks.eq("one", reach("one"), vec!["Screen::isReady".to_string()]);
        // Through the receiver's type, not the first `contains`/`check`/`isOn`.
        checks.eq("two", reach("two"), vec!["Store::contains".to_string()]);
        checks.eq("three", reach("three"), vec!["Config::check".to_string()]);
        checks.eq("four", reach("four"), vec!["Config::offset".to_string()]);
        checks.eq(
            "five",
            reach("five"),
            vec!["Settings::Defaults::isOn".to_string()],
        );
        // A chain after `try`, `try!` and `try await`: on what the first call
        // returns.
        checks.eq(
            "six",
            reach("six"),
            vec!["Parser::make".to_string(), "Parser::parse".to_string()],
        );
        checks.eq(
            "seven",
            reach("seven"),
            vec!["Reader".to_string(), "Reader::read".to_string()],
        );
        checks.eq(
            "eight",
            reach("eight"),
            vec!["Loader::fetch".to_string(), "Loader::shared".to_string()],
        );
        // A negated parenthesized call reaches the call inside.
        checks.eq("nine", reach("nine"), vec!["Screen::isReady".to_string()]);
        all.failed.extend(
            checks
                .failed
                .into_iter()
                .map(|failed| format!("[target {order}] {failed}")),
        );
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

/// A prefix operator before a chain on a type's factory call: tree-sitter-swift
/// 0.7.4 binds `!` to the factory's callee (`(!Config.make)()`), so the last
/// call's receiver is read from inside the wrapper (upstream
/// `swiftUnwrappedText`), with a namesake of every method declared first.
const PREFIXED_CHAINS: &[(&str, &str)] = &[
    (
        "Sources/App/A_Decoy.swift",
        "final class Decoy {
    func isOn() -> Bool { false }
    func value() -> Int { 0 }
    func count() -> Int { 0 }
}
",
    ),
    (
        "Sources/App/Factories.swift",
        "final class Config {
    static func make() -> Config { Config() }
    func isOn() -> Bool { true }
}
final class Offset {
    static func make() -> Offset { Offset() }
    func value() -> Int { 1 }
}
final class Tally {
    static func load() -> Tally { Tally() }
    func count() -> Int { 2 }
}
",
    ),
    (
        "Sources/App/Use.swift",
        "final class Use {
    func not() -> Bool { return !Config.make().isOn() }
    func neg() -> Int { return -Offset.make().value() }
    func tilde() -> Int { return ~Tally.load().count() }
}
",
    ),
];

/// Upstream #2686: `!Config.make().isOn()` calls `isOn` on what
/// `Config.make()` returns, as `Config.make().isOn()` does, and not the first
/// `isOn` declared; the same through `-` and `~`.
#[test]
fn swift_a_prefix_operator_before_a_types_factory_chain_keeps_the_chain() {
    let project = index(PREFIXED_CHAINS);
    let graph = project.graph();
    let reach = |caller: &str| {
        reached(
            graph,
            "method",
            &format!("Use::{caller}"),
            &["calls", "instantiates"],
        )
    };
    let mut checks = Checks::default();
    checks.eq(
        "not",
        reach("not"),
        vec!["Config::isOn".to_string(), "Config::make".to_string()],
    );
    checks.eq(
        "neg",
        reach("neg"),
        vec!["Offset::make".to_string(), "Offset::value".to_string()],
    );
    checks.eq(
        "tilde",
        reach("tilde"),
        vec!["Tally::count".to_string(), "Tally::load".to_string()],
    );
    checks.done(graph);
}

// ----- swift-try-initialized-locals (#2689) --------------------------------

/// Upstream's `FILES`: every target has a namesake declared before it on
/// another type, and no local is named like its type.
const TRY_LOCALS: &[(&str, &str)] = &[
    (
        "Sources/App/Decoys.swift",
        "final class Archive {
    func store(_ v: Int) {}
}
final class Reloader {
    func load() {}
}
final class Lookup {
    func value(forKey k: String) -> Int? { nil }
}
final class Outbox {
    func send() {}
}
",
    ),
    (
        "Sources/App/Types.swift",
        "final class Storage {
    init(path: String) throws {}
    func store(_ v: Int) {}
}
final class Loader {
    init() async {}
    func load() {}
}
enum Disk {
    final class Backend<T> {
        init(config: Int) throws {}
        func value(forKey k: String) throws -> T? { nil }
    }
}
final class Pool<T> {
    init(capacity: Int) {}
    func value(forKey k: String) -> T? { nil }
}
final class Connection {
    func send() {}
}
final class Vault {
    init() throws {}
    func write<T>(_ block: () -> T) -> T { block() }
    func freeze() -> Vault { self }
}
final class Note {
    func freeze() -> Note { self }
}
final class Builder {
    init(host: String) throws {}
    func connect() -> Connection { Connection() }
}
",
    ),
    (
        "Sources/App/Screen.swift",
        "final class Screen {
    func a() { let x = try! Storage(path: \"x\"); x.store(1) }
    func b() throws { let y = try Storage(path: \"y\"); y.store(2) }
    func c() { let z = try? Storage(path: \"z\"); z?.store(3) }
    func d() async { let w = await Loader(); w.load() }
    func e() async throws { let r = try await Loader(); r.load() }
    func f() throws { let v = try Disk.Backend<Int>(config: 1); _ = try v.value(forKey: \"k\") }
    func g() { let t = Pool<String>(capacity: 1); _ = t.value(forKey: \"k\") }
    func h() { let u = Archive(); u.store(4) }
    func i() throws {
        var conn: Connection? = nil
        conn = try Builder(host: \"i\")
            .connect()
        conn?.send()
    }
    func j() {
        let obj = try! Vault().write { Note() }
        _ = obj.freeze()
    }
}
",
    ),
];

/// Upstream #2689: a local initialized through `try`, `try!`, `try?` or
/// `await`, or with a generic type's constructor, has the type constructed.
#[test]
fn swift_a_local_initialized_through_try_await_or_a_generic_constructor_has_its_type() {
    let project = index(TRY_LOCALS);
    let graph = project.graph();
    // The methods each function calls (constructions aside).
    let methods = |caller: &str| -> Vec<String> {
        let from = graph
            .nodes
            .iter()
            .find(|n| n.kind == "method" && n.qualified_name == format!("Screen::{caller}"))
            .unwrap_or_else(|| panic!("method Screen::{caller}"));
        let mut names: Vec<String> = graph
            .edges
            .iter()
            .filter(|e| e.source == from.id && e.kind == "calls")
            .filter_map(|e| graph.node(&e.target))
            .filter(|n| n.kind == "method")
            .map(|n| n.qualified_name.clone())
            .collect();
        names.sort();
        names
    };
    let one = |name: &str| vec![name.to_string()];
    let mut checks = Checks::default();
    checks.eq("a", methods("a"), one("Storage::store"));
    checks.eq("b", methods("b"), one("Storage::store"));
    checks.eq("c", methods("c"), one("Storage::store"));
    checks.eq("d", methods("d"), one("Loader::load"));
    checks.eq("e", methods("e"), one("Loader::load"));
    checks.eq("f", methods("f"), one("Disk::Backend::value"));
    checks.eq("g", methods("g"), one("Pool::value"));
    // Already typed before: a plain constructor.
    checks.eq("h", methods("h"), one("Archive::store"));
    // An assignment through `try` that goes on into a chain (`.connect()` on
    // the next line) is no declaration of the chain head's type: the local
    // keeps the type it was declared with.
    checks.eq(
        "i",
        methods("i"),
        vec![
            "Builder::connect".to_string(),
            "Connection::send".to_string(),
        ],
    );
    // A member after the call makes the local a value of what it returns
    // (realm-swift's `let obj = try! Realm().write { … }`): not a Vault.
    let j = methods("j");
    checks.eq(
        "j calls write",
        j.contains(&"Vault::write".to_string()),
        true,
    );
    checks.eq(
        "j does not call freeze on a Vault",
        j.contains(&"Vault::freeze".to_string()),
        false,
    );
    checks.done(graph);
}

// ----- swift-overload-closure (#3186) --------------------------------------

/// Upstream's `FILES`.
const CLOSURES: &[(&str, &str)] = &[
    (
        "Protected.swift",
        "final class Protected<Value> {
    private var value: Value
    init(_ value: Value) { self.value = value }
    @discardableResult
    func write<U>(_ closure: (inout Value) throws -> U) rethrows -> U {
        try closure(&self.value)
    }
    func write(_ value: Value) {
        write { $0 = value }
    }
}
",
    ),
    (
        "Cache.swift",
        "final class Cache {
    func clear(handler: (@Sendable () -> Void)? = nil) {}
    func clear() async {
        await withCheckedContinuation { continuation in
            clear { continuation.resume() }
        }
    }
    func store(_ image: String, forKey key: String, options: Int, done: @escaping (Int) -> Void) {}
    func store(_ image: String, forKey key: String, done: @escaping (Int) -> Void) {}
    func accept(contentType: @autoclosure () -> String) {}
    func accept(statusCode: Int) {}
    func take(_ items: [() -> Void]) {}
    func take(_ count: Int) {}
    func has(_ key: String, then done: () -> Void) -> Bool { true }
    func has(_ key: String) -> Bool { true }
}
",
    ),
    (
        "Use.swift",
        "final class Use {
    func value() {
        let completed = Protected<Int?>(nil)
        completed.write(3)
    }
    func closure() {
        let completed = Protected<Int?>(nil)
        completed.write { $0 = 1 }
    }
    func closureInParens() {
        let completed = Protected<Int?>(nil)
        completed.write({ $0 = 1 })
    }
    func trailingWithLabels(cache: Cache) {
        cache.store(\"a\", forKey: \"k\") { _ in }
    }
    func trailingWithAllLabels(cache: Cache) {
        cache.store(\"a\", forKey: \"k\", options: 1) { _ in }
    }
    func autoclosure(cache: Cache) {
        cache.accept(contentType: \"text\")
    }
    func condition(cache: Cache) {
        if cache.has(\"k\") {
            print(\"yes\")
        }
    }
}
",
    ),
    // The receiver typed three ways (the audit's variant): a generic
    // constructor, a plain one, and an annotation.
    (
        "Typed.swift",
        "final class Typed {
    func generic() {
        let completed = Protected<Int?>(nil)
        completed.write(3)
    }
    func plain() {
        let completed = Protected(1)
        completed.write(3)
    }
    func annotated() {
        let completed: Protected<Int> = Protected(1)
        completed.write(3)
    }
    func plainClosure() {
        let completed = Protected(1)
        completed.write { $0 = 2 }
    }
}
",
    ),
    // Two overloads alike in their labels, one taking a function and one an
    // `@autoclosure`, called from another file: a value goes to the
    // `@autoclosure` one, declared second, and a closure to the other.
    (
        "Auto.swift",
        "final class Auto {
    func pick(_ build: () -> String) {}
    func pick(_ value: @autoclosure () -> String) {}
}
",
    ),
    (
        "AutoUse.swift",
        "final class AutoUse {
    func value(auto: Auto) {
        auto.pick(\"text\")
    }
    func closure(auto: Auto) {
        auto.pick { \"text\" }
    }
}
",
    ),
    // Two overloads that both take a function: the closure says nothing of
    // which, and the call stays where the ranking puts it.
    (
        "Both.swift",
        "final class Runner {
    func run(_ body: () -> Void) {}
    func run(_ body: (Int) -> Void) {}
    func start() {
        run { }
    }
}
",
    ),
];

/// Upstream #3186: a Swift closure goes to the overload that takes a
/// function, a value to the other one.
#[test]
fn swift_a_closure_goes_to_the_overload_that_takes_a_function() {
    let project = index(CLOSURES);
    let graph = project.graph();
    let closure_write = "Protected::write@Protected.swift:4".to_string();
    let value_write = "Protected::write@Protected.swift:8".to_string();
    let mut checks = Checks::default();
    // A value goes to the overload that takes one.
    checks.eq(
        "value",
        called_overloads(graph, "Use::value", "write"),
        vec![value_write.clone()],
    );
    // A closure, trailing or in the parentheses, to the one that takes a
    // function.
    checks.eq(
        "closure",
        called_overloads(graph, "Use::closure", "write"),
        vec![closure_write.clone()],
    );
    checks.eq(
        "closureInParens",
        called_overloads(graph, "Use::closureInParens", "write"),
        vec![closure_write.clone()],
    );
    // A call inside an overload goes to the other one, not to itself.
    checks.eq(
        "write in write",
        called_from_line(graph, "Protected::write", 8, "write"),
        vec![closure_write.clone()],
    );
    checks.eq(
        "clear in clear",
        called_from_line(graph, "Cache::clear", 3, "clear"),
        vec!["Cache::clear@Cache.swift:2".to_string()],
    );
    // A trailing closure is read with the labels before it.
    checks.eq(
        "trailingWithLabels",
        called_overloads(graph, "Use::trailingWithLabels", "store"),
        vec!["Cache::store@Cache.swift:9".to_string()],
    );
    checks.eq(
        "trailingWithAllLabels",
        called_overloads(graph, "Use::trailingWithAllLabels", "store"),
        vec!["Cache::store@Cache.swift:8".to_string()],
    );
    // The `{` after a condition is the statement's.
    checks.eq(
        "condition",
        called_overloads(graph, "Use::condition", "has"),
        vec!["Cache::has@Cache.swift:15".to_string()],
    );
    // An `@autoclosure` parameter takes a value.
    checks.eq(
        "autoclosure",
        called_overloads(graph, "Use::autoclosure", "accept"),
        vec!["Cache::accept@Cache.swift:10".to_string()],
    );
    // The receiver typed by a generic or plain constructor or by an
    // annotation.
    for caller in ["Typed::generic", "Typed::plain", "Typed::annotated"] {
        checks.eq(
            caller,
            called_overloads(graph, caller, "write"),
            vec![value_write.clone()],
        );
    }
    checks.eq(
        "Typed::plainClosure",
        called_overloads(graph, "Typed::plainClosure", "write"),
        vec![closure_write.clone()],
    );
    checks.eq(
        "AutoUse::value",
        called_overloads(graph, "AutoUse::value", "pick"),
        vec!["Auto::pick@Auto.swift:3".to_string()],
    );
    checks.eq(
        "AutoUse::closure",
        called_overloads(graph, "AutoUse::closure", "pick"),
        vec!["Auto::pick@Auto.swift:2".to_string()],
    );
    // Both overloads take a function: the closure picks neither, and the
    // call keeps the ranking's pick, the overload nearer the call.
    checks.eq(
        "Runner::start",
        called_overloads(graph, "Runner::start", "run"),
        vec!["Runner::run@Both.swift:3".to_string()],
    );
    checks.done(graph);
}

// ----- swift-type-visibility, #3213 (#3339) --------------------------------

/// Every non-`contains` edge whose target's qualified name ends in `suffix`,
/// as `kind source -> target (file:line)`, sorted (upstream's `edges(cg)`
/// filtered).
fn edges_to(graph: &Graph, suffix: &str) -> Vec<String> {
    let mut found: Vec<String> = graph
        .edges
        .iter()
        .filter(|e| e.kind != "contains")
        .filter_map(|e| {
            let source = graph.node(&e.source)?;
            let target = graph.node(&e.target)?;
            target.qualified_name.ends_with(suffix).then(|| {
                let file = target
                    .file_path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&target.file_path);
                format!(
                    "{} {} -> {} ({file}:{})",
                    e.kind, source.qualified_name, target.qualified_name, target.start_line
                )
            })
        })
        .collect();
    found.sort();
    found
}

/// Upstream #3213: a type's supertypes are the ones its own header names. Its
/// first lines are its members, and a nested type's clause there is not its
/// own.
#[test]
fn swift_a_type_reads_its_own_inheritance_clause_not_a_nested_types() {
    let project = index(&[(
        "Sources/Scope.swift",
        "class Base {
    enum State { case idle }
}

struct Screen {
    class Helper: Base {}

    var state: State
}

struct Plain {
    class Helper {}

    var state: State
}

final class Panel: Base {
    struct Row: Hashable {}
    var state: State?
}
",
    )]);
    let graph = project.graph();
    assert_eq!(
        edges_to(graph, "Base::State"),
        ["references Panel -> Base::State (Scope.swift:2)"],
        "{}",
        graph.report()
    );
}

/// Upstream #3213: a type keyword, colon or brace in a comment or an
/// attribute's string before the header is no part of it.
#[test]
fn swift_a_head_skips_keywords_colons_and_braces_in_comments_and_attribute_strings() {
    let project = index(&[(
        "Sources/Kinds.swift",
        r##"class Base {
    enum State { case idle }
}
class Other {
    enum State { case idle }
}
// struct Decoy: Base {
@available(*, deprecated) /* enum Decoy: Base { /* nested */ } */
struct LineComment {
    var state: State?
}
@available(*, deprecated, message: """
    use class Decoy: Base {
    """)
struct MultilineMessage {
    var state: State?
}
@available(*, deprecated, message: #"class Decoy: Base { \"#)
struct RawMessage {
    var state: State?
}
@available(*, deprecated, message: "a \"class Decoy: Other {\" b") // class Decoy: Other {
final class Child<T>:
    Base
where T: Equatable {
    class Helper: Other {}
    var state: State?
}
"##,
    )]);
    let graph = project.graph();
    // Only Child's own header names a supertype, Base.
    assert_eq!(
        edges_to(graph, "::State"),
        ["references Child -> Base::State (Kinds.swift:2)"],
        "{}",
        graph.report()
    );
}

/// A nested type's conformance is not the outer type's: a call on the outer
/// type reaches no member an extension of what the nested type conforms to
/// adds.
#[test]
fn swift_a_nested_types_conformance_gives_the_outer_type_no_extension_member() {
    let project = index(&[
        (
            "App/Card.swift",
            "extension View {\n    func cardStyle() -> Int { 1 }\n}\n",
        ),
        (
            "App/Home.swift",
            "struct Home {\n    struct Row: View {\n    }\n}\n\nstruct Page: View {\n}\n",
        ),
        (
            "App/Main.swift",
            "func makeHome() -> Int {\n    return Home().cardStyle()\n}\n\nfunc makePage() -> Int {\n    return Page().cardStyle()\n}\n",
        ),
    ]);
    let graph = project.graph();
    let mut checks = Checks::default();
    checks.eq(
        "makeHome",
        reached(graph, "function", "makeHome", &["calls"]),
        Vec::<String>::new(),
    );
    checks.eq(
        "makePage",
        reached(graph, "function", "makePage", &["calls"]),
        vec!["View::cardStyle".to_string()],
    );
    checks.done(graph);
}
