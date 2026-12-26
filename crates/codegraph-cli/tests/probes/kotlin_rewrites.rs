//! Kotlin that tree-sitter-kotlin-ng 1.1.0 cannot read, indexed after a
//! rewrite of the same length: a type body opened and closed on one line
//! (two in a row lose both types), an explicit backing field and a
//! multi-dollar string's literal `${…}` (upstream `69bbb389` #3419, which moved to a newer
//! grammar instead). Before, each lost the types around it without a
//! warning; here the types are indexed and a call in another file reaches
//! their members. A class's own `open()` or `inline(…)` called at a
//! statement's start has no such rewrite (KNOWN_DIFFS).

use super::support::{Graph, Project};

/// `kind target` of every `calls` or `instantiates` edge out of the node
/// `source` names, and `unresolved name` of each call from it that stayed
/// unresolved, sorted.
fn callees(graph: &Graph, source: &str) -> Vec<String> {
    let from: Vec<_> = graph.nodes_matching(source);
    assert_eq!(from.len(), 1, "{source}\n{}", graph.report());
    let id = &from[0].id;
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| &edge.source == id && matches!(edge.kind.as_str(), "calls" | "instantiates"))
        .filter_map(|edge| {
            graph
                .node(&edge.target)
                .map(|target| format!("{} {}", edge.kind, target.qualified_name))
        })
        .chain(
            graph
                .unresolved
                .iter()
                .filter(|reference| {
                    &reference.from_node_id == id && reference.reference_kind == "calls"
                })
                .map(|reference| format!("unresolved {}", reference.reference_name)),
        )
        .collect();
    out.sort();
    out
}

/// Two one-line class bodies in a row, then classes over several lines.
const ONE_LINE_SCREENS: &str = "package p\nclass Ledger { fun post() {} }\nclass Feed { fun refresh() {} }\nabstract class BaseScreen(protected val source: Feed) : java.io.Serializable {\n    protected lateinit var model: Ledger\n}\nopen class MidScreen(origin: Feed) : BaseScreen(origin)\n";

/// One-line bodies of each kind of type, and an object expression's.
const ONE_LINE_MACHINES: &str = "package p\n\ninterface Vm { fun boot() }\nobject Registry { fun all(): Int = 0 }\nenum class Mode { ON, OFF; fun next(): Mode = this }\nclass Host {\n    companion object { fun make(): Host = Host() }\n    val job = object : Runnable { override fun run() { tick() } }\n    fun tick() {}\n}\n";

/// Every type of a one-line body is indexed with its members, and calls in
/// another file reach them.
#[test]
fn one_line_type_bodies_are_indexed_and_reached() {
    let indexed = Project::named("kotlin-one-line-bodies")
        .file("src/p/Screens.kt", ONE_LINE_SCREENS)
        .file("src/p/Machines.kt", ONE_LINE_MACHINES)
        .file(
            "src/p/Use.kt",
            "package p\n\nfun use(l: Ledger, f: Feed, v: Vm) {\n    l.post()\n    f.refresh()\n    v.boot()\n    Registry.all()\n}\n",
        )
        .index();
    let graph = indexed.graph();
    for selector in [
        "class p::Ledger @src/p/Screens.kt:2",
        "method p::Ledger::post @src/p/Screens.kt:2",
        "class p::Feed @src/p/Screens.kt:3",
        "method p::Feed::refresh @src/p/Screens.kt:3",
        "class p::BaseScreen @src/p/Screens.kt:4",
        "class p::MidScreen @src/p/Screens.kt:7",
        "interface p::Vm @src/p/Machines.kt:3",
        "method p::Vm::boot",
        "class p::Registry",
        "method p::Registry::all",
        "enum p::Mode",
        "method p::Mode::next",
        "class p::Host",
        "method p::Host::tick",
    ] {
        assert_eq!(
            graph.nodes_matching(selector).len(),
            1,
            "{selector}\n{}",
            graph.report()
        );
    }
    let calls = callees(graph, "function p::use");
    for want in [
        "calls p::Ledger::post",
        "calls p::Feed::refresh",
        "calls p::Vm::boot",
        "calls p::Registry::all",
    ] {
        assert!(
            calls.iter().any(|got| got == want),
            "{want}: {calls:?}\n{}",
            graph.report()
        );
    }
    graph.assert_edge("class p::MidScreen", "extends", "class p::BaseScreen", None);
    // The object expression's member calls the class's method.
    let run: Vec<_> = graph
        .nodes
        .iter()
        .filter(|node| node.name == "run" && node.file_path == "src/p/Machines.kt")
        .collect();
    assert_eq!(run.len(), 1, "{}", graph.report());
    let run_calls = callees(graph, &format!("method {}", run[0].qualified_name));
    assert_eq!(run_calls, ["calls p::Host::tick"], "{}", graph.report());
}

/// An enum whose entries have bodies written on one line, two in a row, then
/// a class.
const ONE_LINE_ENTRIES: &str = "package p\nenum class Op {\n    PLUS { override fun apply(a: Int) = a },\n    MINUS { override fun apply(a: Int) = -a };\n    abstract fun apply(a: Int): Int\n}\nclass After { fun keep() {} }\n";

/// An enum entry's one-line body is a class body too: the enum, its
/// entries' members and the class after it are indexed, and a call in
/// another file reaches that class's method.
#[test]
fn one_line_enum_entry_bodies_are_indexed_and_reached() {
    let indexed = Project::named("kotlin-one-line-entries")
        .file("src/p/Op.kt", ONE_LINE_ENTRIES)
        .file(
            "src/p/Use.kt",
            "package p\n\nfun use(a: After) {\n    a.keep()\n}\n",
        )
        .index();
    let graph = indexed.graph();
    for selector in [
        "enum p::Op @src/p/Op.kt:2",
        "method p::Op::PLUS::apply @src/p/Op.kt:3",
        "method p::Op::MINUS::apply @src/p/Op.kt:4",
        "method p::Op::apply @src/p/Op.kt:5",
        "class p::After @src/p/Op.kt:7",
        "method p::After::keep @src/p/Op.kt:7",
    ] {
        assert_eq!(
            graph.nodes_matching(selector).len(),
            1,
            "{selector}\n{}",
            graph.report()
        );
    }
    let calls = callees(graph, "function p::use");
    assert!(
        calls.iter().any(|got| got == "calls p::After::keep"),
        "{calls:?}\n{}",
        graph.report()
    );
}

/// Upstream `kotlin-backing-field.test.ts`'s source, its calls followed into
/// the index: an explicit backing field's initializer is the property's
/// code.
#[test]
fn a_backing_field_initializer_calls_from_its_property() {
    let indexed = Project::named("kotlin-backing-field")
        .file(
            "src/app/StatsViewModel.kt",
            "package app\n\nclass StatsViewModel : ViewModel() {\n    val state: StateFlow<State>\n        field = MutableStateFlow(State())\n\n    val refreshing: StateFlow<Boolean>\n        field: MutableStateFlow<Boolean> = MutableStateFlow(loading())\n\n    fun loading(): Boolean = false\n}\n\nclass State\n",
        )
        .index();
    let graph = indexed.graph();
    assert!(
        graph.nodes.iter().all(|node| node.name != "field"),
        "{}",
        graph.report()
    );
    let state = callees(graph, "field app::StatsViewModel::state");
    assert!(
        state.iter().any(|got| got == "unresolved MutableStateFlow"),
        "{state:?}"
    );
    assert!(
        state
            .iter()
            .any(|got| got.ends_with(" app::State") && !got.starts_with("unresolved")),
        "{state:?}\n{}",
        graph.report()
    );
    let refreshing = callees(graph, "field app::StatsViewModel::refreshing");
    assert!(
        refreshing
            .iter()
            .any(|got| got == "unresolved MutableStateFlow"),
        "{refreshing:?}"
    );
    assert!(
        refreshing
            .iter()
            .any(|got| got == "calls app::StatsViewModel::loading"),
        "{refreshing:?}\n{}",
        graph.report()
    );
}

/// Upstream `kotlin-newer-syntax.test.ts`: a `when` guard, `..<`, a
/// multi-dollar string and a nullable function-type receiver keep the class
/// around them and every method; and a multi-dollar string whose `${…}` is
/// text keeps its class, whose method a call in another file reaches.
#[test]
fn newer_kotlin_syntax_keeps_the_class_around_it_and_every_method() {
    let indexed = Project::named("kotlin-newer-syntax")
        .file(
            "src/Dialect.kt",
            "package app\n\nclass Dialect(private val mode: Int) {\n    fun sql(value: Any?): String = when (value) {\n        is String if mode == 2 -> \"text\"\n        is Int if (\n            mode > 0\n        ) -> \"int\"\n        is Long -> if (mode == 1) \"long\" else \"big\"\n        else -> \"other\"\n    }\n\n    fun ranges(n: Int) {\n        for (i in 0..<n) println(i)\n    }\n\n    fun path(team: String) = $$\"?(@.user.team == $team)\"\n\n    fun adjust(body: Op<Boolean>?.() -> Op<Boolean>): Dialect = this\n\n    fun after(): Int = 1\n}\n\nclass Op<T>\n",
        )
        .file(
            "src/Config.kt",
            "package app\n\nclass Config {\n    @Value($$\"${spring.exposed.show-sql:false}\")\n    var showSql: Boolean = false\n\n    fun after(): Int = 1\n}\n",
        )
        .file(
            "src/Use.kt",
            "package app\n\nfun use(config: Config): Int = config.after()\n",
        )
        .index();
    let graph = indexed.graph();
    let mut methods: Vec<&str> = graph
        .nodes
        .iter()
        .filter(|node| node.file_path == "src/Dialect.kt" && node.kind == "method")
        .map(|node| node.qualified_name.as_str())
        .collect();
    methods.sort();
    assert_eq!(
        methods,
        [
            "app::Dialect::adjust",
            "app::Dialect::after",
            "app::Dialect::path",
            "app::Dialect::ranges",
            "app::Dialect::sql",
        ]
    );
    graph.assert_edge(
        "function app::use",
        "calls",
        "method app::Config::after",
        None,
    );
}

/// Upstream `kotlin-modifier-named-calls.test.ts`, end to end: a class's
/// own `open()` and `inline(…)` called at a statement's start.
#[test]
#[ignore = "deferred: kotlin-ng 1.1.0 reads a statement-start open() or inline(…) as a modifier"]
fn upstream_kotlin_modifier_named_calls_end_to_end() {
    let indexed = Project::named("kotlin-modifier-calls")
        .file(
            "build.gradle.kts",
            "plugins {\n    kotlin(\"plugin.jpa\") version \"2.1.0\"\n}\n\nallOpen {\n    annotation(\"jakarta.persistence.Entity\")\n    annotation(\"jakarta.persistence.MappedSuperclass\")\n}\n\nnoArg {\n    annotation(\"jakarta.persistence.Entity\")\n}\n",
        )
        .file(
            "src/main/kotlin/com/example/Door.kt",
            "package com.example\n\nimport com.example.support.Lock\n\nclass Door {\n    fun open() {}\n    fun close() {}\n    fun inline(x: Int): Int = x\n\n    fun reopen() {\n        open()\n    }\n\n    fun toggle(isOpen: Boolean) {\n        if (isOpen) close() else open()\n    }\n\n    fun widen(): Int {\n        inline(1)\n        return 0\n    }\n}\n",
        )
        .index();
    let graph = indexed.graph();
    graph.assert_edge(
        "method com.example::Door::reopen",
        "calls",
        "method com.example::Door::open",
        None,
    );
    graph.assert_edge(
        "method com.example::Door::toggle",
        "calls",
        "method com.example::Door::open",
        None,
    );
    graph.assert_edge(
        "method com.example::Door::toggle",
        "calls",
        "method com.example::Door::close",
        None,
    );
    graph.assert_edge(
        "method com.example::Door::widen",
        "calls",
        "method com.example::Door::inline",
        None,
    );
}
