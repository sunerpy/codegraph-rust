//! A JVM or C# supertype is read as it is written (upstream
//! `generic-supertypes.test.ts`, `8f8f04b7`; `jvm-dotted-supertypes.test.ts`,
//! `25144678` #3051; `java-supertype-reach.test.ts`, `fab65e9d` #3188):
//!
//! - a parameterized Java supertype (`implements Store<String>`, `extends
//!   Base<Integer>`, an interface's `extends Store<T>`) names its type, so it
//!   links, and the interface-impl links follow from it;
//! - a dotted supertype (`extends Outer.Inner`, Kotlin's `: Outer.Inner()`,
//!   C#'s `: Outer.IListener`) names the nested type it spells, when the file
//!   can name the path's first type, of several the nearest in the tree and
//!   none on a tie; a Java anonymous class keeps the written path;
//! - a Kotlin object expression (`object : Listener { … }`) is an anonymous
//!   class, as Java's is: its overrides are its own members, reached through
//!   the type it implements and named only inside the declaration holding it;
//! - what a Java or C# type inherits goes all the way up, and does not depend
//!   on which reference is resolved first, nor on a namesake out of the
//!   file's reach; a name written through a package or a type is that one's.
//!
//! Each upstream test file is one indexed project here, its `it`s labelled
//! checks of one probe, all run and reported together.

use super::support::{Graph, NodeRow, Project};

/// Labelled checks of one indexed graph, all run before any failure is
/// reported.
struct Checks<'g> {
    graph: &'g Graph,
    failed: Vec<String>,
}

impl<'g> Checks<'g> {
    fn new(graph: &'g Graph) -> Self {
        Self {
            graph,
            failed: Vec::new(),
        }
    }

    fn eq(&mut self, label: &str, got: Vec<String>, want: &[&str]) {
        if got != want {
            self.failed
                .push(format!("{label}: got {got:?}, want {want:?}"));
        }
    }

    fn contains(&mut self, label: &str, got: &[String], want: &str) {
        if !got.iter().any(|item| item == want) {
            self.failed
                .push(format!("{label}: got {got:?}, want it to contain {want:?}"));
        }
    }

    fn lacks(&mut self, label: &str, got: &[String], unwanted: &str) {
        if got.iter().any(|item| item == unwanted) {
            self.failed.push(format!(
                "{label}: got {got:?}, want it without {unwanted:?}"
            ));
        }
    }

    #[track_caller]
    fn finish(self) {
        assert!(
            self.failed.is_empty(),
            "{} check(s) failed:\n{}\n{}",
            self.failed.len(),
            self.failed.join("\n"),
            self.graph.report()
        );
    }
}

/// `kind qualified-name` of the supertypes the class or interface named
/// `name` in `file` links to, sorted; the first by line of that name, else
/// the first whose name starts with it (upstream `supertypes`).
fn supertypes(graph: &Graph, file: &str, name: &str) -> Vec<String> {
    let mut types: Vec<&NodeRow> = graph
        .nodes
        .iter()
        .filter(|node| {
            node.file_path == file && matches!(node.kind.as_str(), "class" | "interface")
        })
        .collect();
    types.sort_by(|a, b| (a.start_line, &a.id).cmp(&(b.start_line, &b.id)));
    let Some(from) = types
        .iter()
        .find(|node| node.name == name)
        .or_else(|| types.iter().find(|node| node.name.starts_with(name)))
    else {
        let names: Vec<&str> = types.iter().map(|node| node.name.as_str()).collect();
        return vec![format!("<no type {name} in {file}: {names:?}>")];
    };
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| {
            edge.source == from.id && matches!(edge.kind.as_str(), "extends" | "implements")
        })
        .filter_map(|edge| {
            graph
                .node(&edge.target)
                .map(|target| format!("{} {}", edge.kind, target.qualified_name))
        })
        .collect();
    out.sort();
    out
}

/// The qualified names of what the node `qualified_name` links to by
/// `kind` edges, sorted (upstream `callees`); the first such node by file
/// and line.
fn callees(graph: &Graph, qualified_name: &str, kind: &str) -> Vec<String> {
    let mut from: Vec<&NodeRow> = graph
        .nodes
        .iter()
        .filter(|node| node.qualified_name == qualified_name && node.kind != "file")
        .collect();
    from.sort_by(|a, b| {
        (&a.file_path, a.start_line, &a.id).cmp(&(&b.file_path, b.start_line, &b.id))
    });
    let Some(from) = from.first() else {
        return vec![format!("<no node {qualified_name}>")];
    };
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.source == from.id && edge.kind == kind)
        .filter_map(|edge| graph.node(&edge.target))
        .map(|target| target.qualified_name.clone())
        .collect();
    out.sort();
    out
}

/// The qualified names the `interface-impl` pass links the method `name`
/// of `file` to, sorted.
fn implementations(graph: &Graph, file: &str, name: &str) -> Vec<String> {
    let Some(from) = graph
        .nodes
        .iter()
        .find(|node| node.file_path == file && node.kind == "method" && node.name == name)
    else {
        return vec![format!("<no method {name} in {file}>")];
    };
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| {
            edge.source == from.id
                && edge.kind == "calls"
                && edge.metadata.get("synthesizedBy").and_then(|v| v.as_str())
                    == Some("interface-impl")
        })
        .filter_map(|edge| graph.node(&edge.target))
        .map(|target| target.qualified_name.clone())
        .collect();
    out.sort();
    out
}

/// The qualified names the method `name` references, sorted (upstream
/// `referenced`); the first method of that name by file and line.
fn referenced(graph: &Graph, name: &str) -> Vec<String> {
    let mut from: Vec<&NodeRow> = graph
        .nodes
        .iter()
        .filter(|node| node.kind == "method" && node.name == name)
        .collect();
    from.sort_by(|a, b| {
        (&a.file_path, a.start_line, &a.id).cmp(&(&b.file_path, b.start_line, &b.id))
    });
    let Some(from) = from.first() else {
        return vec![format!("<no method {name}>")];
    };
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.source == from.id && edge.kind == "references")
        .filter_map(|edge| graph.node(&edge.target))
        .map(|target| target.qualified_name.clone())
        .collect();
    out.sort();
    out
}

/// Every node, edge and unresolved reference of `graph`, one per line, in
/// a fixed order: two indexes of one tree are the same graph when these
/// are equal.
fn canonical(graph: &Graph) -> String {
    let mut lines: Vec<String> = graph
        .nodes
        .iter()
        .map(|node| {
            format!(
                "node {} {} {} {}:{}-{}",
                node.id,
                node.kind,
                node.qualified_name,
                node.file_path,
                node.start_line,
                node.end_line
            )
        })
        .collect();
    lines.extend(graph.edges.iter().map(|edge| {
        format!(
            "edge {} {} {} {:?}:{:?} {}",
            edge.source, edge.kind, edge.target, edge.line, edge.col, edge.metadata
        )
    }));
    lines.extend(graph.unresolved.iter().map(|reference| {
        format!(
            "ref {} {} {} {}:{}",
            reference.from_node_id,
            reference.reference_kind,
            reference.reference_name,
            reference.line,
            reference.col
        )
    }));
    lines.sort();
    lines.join("\n")
}

/// Upstream `generic-supertypes.test.ts`'s fixture: its Java files and the
/// TypeScript file whose case B-TS1's probes port.
fn generic_project() -> Project {
    Project::named("generic-supertypes")
        .file(
            "src/Store.java",
            "package app;\n\npublic interface Store<T> {\n    void save(T entity);\n}\n",
        )
        .file(
            "src/Sub.java",
            "package app;\n\ninterface Sub<T> extends Store<T> {}\n",
        )
        .file(
            "src/MapStore.java",
            "package app;\n\nimport java.io.Serializable;\n\npublic class MapStore implements Store<String>, Serializable {\n    public void save(String entity) {}\n}\n",
        )
        .file(
            "src/Base.java",
            "package app;\n\npublic class Base<T> {\n    public void init() {}\n}\n",
        )
        .file(
            "src/Derived.java",
            "package app;\n\npublic class Derived extends Base<Integer> {\n    public void init() {}\n}\n",
        )
        .file(
            "src/store.ts",
            "export interface Store<T> { save(entity: T): void }\nexport interface Named { name: string }\nexport class MapStore implements Store<string>, Named {\n  name = 'map';\n  save(entity: string) {}\n}\n",
        )
}

/// Upstream `generic-supertypes.test.ts`, the two Java cases: `implements
/// Store<String>`, `extends Base<Integer>` and an interface's `extends
/// Store<T>` link their types, and the interface-impl pass links the
/// interface method to its implementation and the base method to its
/// override.
#[test]
fn a_parameterized_java_supertype_names_its_type() {
    let indexed = generic_project().index();
    let graph = indexed.graph();
    let mut checks = Checks::new(graph);
    checks.eq(
        "implements Store<String>",
        supertypes(graph, "src/MapStore.java", "MapStore"),
        &["implements app::Store"],
    );
    checks.eq(
        "extends Base<Integer>",
        supertypes(graph, "src/Derived.java", "Derived"),
        &["extends app::Base"],
    );
    checks.eq(
        "interface extends Store<T>",
        supertypes(graph, "src/Sub.java", "Sub"),
        &["extends app::Store"],
    );
    checks.eq(
        "the interface method links its implementation",
        implementations(graph, "src/Store.java", "save"),
        &["app::MapStore::save"],
    );
    checks.eq(
        "the base method links its override",
        implementations(graph, "src/Base.java", "init"),
        &["app::Derived::init"],
    );
    checks.finish();
}

/// Upstream `jvm-dotted-supertypes.test.ts`'s fixture.
fn dotted_project() -> Project {
    Project::named("jvm-dotted-supertypes")
        .file(
            "java/p/Api.java",
            "package p;\npublic interface Api {\n    interface Listener { void on(); }\n}\n",
        )
        .file(
            "java/p/Outer.java",
            "package p;\npublic class Outer {\n    public static class Inner { public void run() {} }\n}\n",
        )
        .file(
            "java/p/Users.java",
            "package p;\nclass Named extends Outer.Inner {\n    @Override public void run() {}\n}\nclass Impl implements Api.Listener {\n    public void on() {}\n}\nclass Host {\n    Api.Listener field = new Api.Listener() {\n        public void on() {}\n    };\n}\n",
        )
        .file(
            "java/a/Box.java",
            "package a;\npublic class Box { public static class Part { public void use() {} } }\n",
        )
        .file(
            "java/b/Box.java",
            "package b;\npublic class Box { public static class Part { public void use() {} } }\n",
        )
        .file(
            "java/c/Thing.java",
            "package c;\nimport a.Box;\nclass Thing extends Box.Part {\n    public void use() {}\n}\n",
        )
        .file(
            "java/d/Stray.java",
            "package d;\nclass Stray extends Box.Part {\n    public void use() {}\n}\n",
        )
        .file(
            "java/b2/Message.java",
            "package b2;\npublic class Message {\n    public static class Builder<T extends Builder<T>> {\n        public T content(String c) { return null; }\n    }\n}\n",
        )
        .file(
            "java/b2/Use.java",
            "package b2;\nclass Other {\n    static class Builder {\n        Builder content(String c) { return this; }\n    }\n}\nclass Legacy {\n    static LegacyBuilder builder() { return new LegacyBuilder(); }\n    static final class LegacyBuilder extends Message.Builder<LegacyBuilder> {}\n}\nclass Use {\n    void run() { Legacy.builder().content(\"x\"); }\n}\n",
        )
        .file(
            "kotlin/k/Outer.kt",
            "package k\n\nopen class KOuter {\n    open class KInner { open fun run() {} }\n    interface KListener { fun on() }\n}\n",
        )
        .file(
            "kotlin/k/Users.kt",
            "package k\n\nclass KNamed : KOuter.KInner() {\n    override fun run() {}\n}\n\nclass KImpl : KOuter.KListener {\n    override fun on() {}\n}\n",
        )
        .file(
            "kotlin/k/Flow.kt",
            "package k\n\ninterface Listener { fun onEvent() }\n\nabstract class Base(val n: Int) { abstract fun run() }\n\nclass Bus(private val listener: Listener) {\n    fun fire() { listener.onEvent() }\n}\n\nclass Host {\n    fun wire(): Bus = Bus(object : Listener {\n        override fun onEvent() { handled() }\n    })\n\n    fun build(): Base = object : Base(compute()) {\n        override fun run() { other() }\n    }\n\n    private val held = object : KOuter.KListener {\n        override fun on() { handled() }\n    }\n\n    fun handled() {}\n    fun other() {}\n    fun compute(): Int = 1\n}\n",
        )
        .file(
            "kotlin/k/Client.kt",
            "package k\n\nclass Server {\n    fun url(path: String): String = path\n}\nclass Remote {\n    fun url(path: String): String = path\n}\ninterface Callback {\n    fun onResponse()\n}\nclass Caller(private val backup: Server) {\n    private val remote: Server = Server()\n    fun send(callback: Callback) {}\n    fun run() {\n        send(object : Callback {\n            override fun onResponse() {\n                remote.url(\"/a\")\n                backup.url(\"/b\")\n            }\n        })\n    }\n}\n",
        )
        .file(
            "kotlin/k/JarApi.kt",
            "package k\n\ninterface Jar {\n    fun load()\n}\n",
        )
        .file(
            "kotlin/k/Jar.kt",
            "package k\n\nenum class Override {\n    Jar,\n}\nclass JarUser {\n    fun make(): Any = object : Jar {\n        override fun load() {}\n    }\n}\n",
        )
        .file(
            "kotlin/k/Wrap.kt",
            "package k\n\nabstract class Body {\n    abstract fun measure(): Long\n}\n\nfun wrap(original: Body?): Body =\n    object : Body() {\n        override fun measure(): Long = original!!.measure()\n    }\n\nclass Tasks {\n    interface Task {\n        fun ready(): Boolean\n    }\n    private val queue = ArrayList<Task>()\n    fun add() {\n        queue.add(object : Task {\n            override fun ready() = true\n        })\n    }\n    fun next(): Int = queue.indexOfFirst { it.ready() }\n}\n\ninterface ScrollListener {\n    fun onScroll(d: Int)\n}\nclass Scroller {\n    fun onScroll(d: Int) {}\n    val listener = object : ScrollListener {\n        override fun onScroll(d: Int) = this@Scroller.onScroll(d)\n    }\n}\n\nclass Pipe {\n    fun close() {}\n    val stream = object : java.io.FilterInputStream(null) {\n        override fun close() {\n            super.close()\n        }\n    }\n}\n",
        )
        .file(
            "kotlin/k/Ext.kt",
            "package k\n\nfun String.produce(): Runnable = object : Runnable {\n    override fun run() {}\n    fun request(n: Long) {}\n}\nfun consume(items: List<Any>) {\n    items.forEach { it.request(1) }\n}\n",
        )
        .file(
            "kotlin/k/Padding.kt",
            "package k\n\ninterface Padding { val block: Int }\n\nprivate val padding = object : Padding {\n    override val block = 1\n}\n",
        )
        .file(
            "kotlin/k/Runner.kt",
            "package k\n\nfun runIt(block: () -> Unit) { block() }\n",
        )
        .file(
            "java/v/Visit.java",
            "package v;\ninterface Visitor { void a(); void b(); }\nclass Walker {\n    static final Visitor VISITOR = new Visitor() {\n        public void a() { b(); }\n        public void b() {}\n    };\n}\n",
        )
        .file(
            "csharp/Outer.cs",
            "namespace Shop\n{\n    public class Outer\n    {\n        public class Inner { public virtual void Run() {} }\n        public interface IListener { void On(); }\n    }\n}\n",
        )
        .file(
            "csharp/Users.cs",
            "namespace Shop\n{\n    public class Named : Outer.Inner\n    {\n        public override void Run() {}\n    }\n    public class Impl : Outer.IListener\n    {\n        public void On() {}\n    }\n}\n",
        )
}

/// Upstream `jvm-dotted-supertypes.test.ts`, its 13 cases, but for the
/// four checks of the Kotlin types `KOuter` nests, which
/// [`a_kotlin_dotted_supertype_names_its_nested_type_in_upstream_s_fixture`]
/// makes: kotlin-ng 1.1.0 reads no class body written on one line, and
/// `kotlin/k/Outer.kt` writes two.
#[test]
fn a_dotted_supertype_names_its_nested_type() {
    let indexed = dotted_project().index();
    let graph = indexed.graph();
    let mut checks = Checks::new(graph);
    // Java: a dotted supertype.
    checks.eq(
        "Java names the nested type it spells (extends)",
        supertypes(graph, "java/p/Users.java", "Named"),
        &["extends p::Outer::Inner"],
    );
    checks.eq(
        "Java names the nested type it spells (implements)",
        supertypes(graph, "java/p/Users.java", "Impl"),
        &["implements p::Api::Listener"],
    );
    checks.eq(
        "Java keeps the path whole on an anonymous class",
        supertypes(graph, "java/p/Users.java", "<Listener$anon@"),
        &["implements p::Api::Listener"],
    );
    let run = callees(graph, "b2::Use::run", "calls");
    checks.eq(
        "Java passes on the methods of the nested type it names (extends)",
        supertypes(graph, "java/b2/Use.java", "LegacyBuilder"),
        &["extends b2::Message::Builder"],
    );
    checks.contains(
        "Java passes on the methods of the nested type it names",
        &run,
        "b2::Message::Builder::content",
    );
    checks.lacks(
        "Java passes on no namesake's methods",
        &run,
        "b2::Other::Builder::content",
    );
    checks.eq(
        "Java starts at the type the file imports",
        supertypes(graph, "java/c/Thing.java", "Thing"),
        &["extends a::Box::Part"],
    );
    checks.eq(
        "Java starts at no type the file cannot name",
        supertypes(graph, "java/d/Stray.java", "Stray"),
        &[],
    );
    // Kotlin: an object expression.
    let mut anonymous: Vec<String> = graph
        .nodes
        .iter()
        .filter(|node| {
            node.file_path == "kotlin/k/Flow.kt"
                && node.kind == "class"
                && node.name.contains("$anon@")
        })
        .map(|node| node.qualified_name.clone())
        .collect();
    anonymous.sort();
    checks.eq(
        "an object expression is an anonymous class",
        anonymous,
        &[
            "k::Host::build::<Base$anon@16>",
            "k::Host::held::<KListener$anon@20>",
            "k::Host::wire::<Listener$anon@12>",
        ],
    );
    checks.eq(
        "an object expression implements its interface",
        supertypes(graph, "kotlin/k/Flow.kt", "<Listener$anon@"),
        &["implements k::Listener"],
    );
    checks.eq(
        "an object expression extends the class it builds",
        supertypes(graph, "kotlin/k/Flow.kt", "<Base$anon@"),
        &["extends k::Base"],
    );
    checks.eq(
        "an object expression is instantiated by the code around it",
        callees(graph, "k::Host::wire", "instantiates"),
        &["k::Bus", "k::Listener"],
    );
    checks.eq(
        "an object expression instantiates no enum entry of its name",
        callees(graph, "k::JarUser::make", "instantiates"),
        &["k::Jar"],
    );
    checks.contains(
        "an object expression keeps its header in the code around it",
        &callees(graph, "k::Host::build", "calls"),
        "k::Host::compute",
    );
    checks.eq(
        "an object expression keeps its body in its members (build)",
        callees(graph, "k::Host::build::<Base$anon@16>::run", "calls"),
        &["k::Host::other"],
    );
    checks.eq(
        "an object expression keeps its body in its members (wire)",
        callees(graph, "k::Host::wire::<Listener$anon@12>::onEvent", "calls"),
        &["k::Host::handled"],
    );
    checks.eq(
        "an object expression is reached through the interface it implements",
        callees(graph, "k::Listener::onEvent", "calls"),
        &["k::Host::wire::<Listener$anon@12>::onEvent"],
    );
    checks.eq(
        "an object expression is reached through the class it extends",
        callees(graph, "k::Base::run", "calls"),
        &["k::Host::build::<Base$anon@16>::run"],
    );
    checks.eq(
        "an object expression sees the properties of the class it is written in",
        callees(
            graph,
            "k::Caller::run::<Callback$anon@16>::onResponse",
            "calls",
        ),
        &["k::Server::url", "k::Server::url"],
    );
    checks.eq(
        "an override's call on another object is not the override",
        callees(graph, "k::wrap::<Body$anon@8>::measure", "calls"),
        &["k::Body::measure"],
    );
    checks.eq(
        "an override's call through this@Outer is the outer class's",
        callees(
            graph,
            "k::Scroller::listener::<ScrollListener$anon@30>::onScroll",
            "calls",
        ),
        &["k::Scroller::onScroll"],
    );
    checks.eq(
        "super.close() is the library parent's",
        callees(
            graph,
            "k::Pipe::stream::<FilterInputStream$anon@37>::close",
            "calls",
        ),
        &[],
    );
    // Upstream links `it.ready()` to the interface's `ready`, its one method
    // of the name once the object's override is out of reach; here a
    // receiver nothing types binds a single candidate only when it shares a
    // word with the owner, and `it` shares none with `Task` (KNOWN_DIFFS
    // "Receiver words"). Neither guesses the override.
    checks.eq(
        "an override out of the object's reach is no guess for the call",
        callees(graph, "k::Tasks::next", "calls"),
        &[],
    );
    // An anonymous class's members.
    let anonymous_callees = |qualified_name: &str| -> Vec<String> {
        callees(graph, qualified_name, "calls")
            .into_iter()
            .filter(|target| target.contains("$anon@"))
            .collect()
    };
    checks.eq(
        "an anonymous class's member is named only inside its holder",
        anonymous_callees("k::runIt"),
        &[],
    );
    checks.eq(
        "an extension function's anonymous class's member is named only inside it",
        anonymous_callees("k::consume"),
        &[],
    );
    checks.eq(
        "a Java anonymous class's member is named inside its holder",
        callees(graph, "v::Walker::VISITOR::<Visitor$anon@4>::a", "calls"),
        &["v::Walker::VISITOR::<Visitor$anon@4>::b"],
    );
    // C#: a dotted base type.
    checks.eq(
        "C# names the nested type it spells (extends)",
        supertypes(graph, "csharp/Users.cs", "Named"),
        &["extends Shop::Outer::Inner"],
    );
    checks.eq(
        "C# names the nested type it spells (implements)",
        supertypes(graph, "csharp/Users.cs", "Impl"),
        &["implements Shop::Outer::IListener"],
    );
    checks.finish();
}

/// The four checks of upstream `jvm-dotted-supertypes.test.ts` on the
/// Kotlin types `KOuter` nests, on its fixture as written: `kotlin/k/Outer.kt`
/// writes `KInner`'s and `KListener`'s bodies on one line each, which
/// kotlin-ng 1.1.0 cannot read, so neither type is indexed.
#[test]
#[ignore = "B-KT1: kotlin-ng 1.1.0 reads no one-line class body, and upstream's kotlin/k/Outer.kt writes two"]
fn a_kotlin_dotted_supertype_names_its_nested_type_in_upstream_s_fixture() {
    let indexed = dotted_project().index();
    check_kotlin_dotted(indexed.graph());
}

/// The same four checks, `kotlin/k/Outer.kt` written over several lines.
#[test]
fn a_kotlin_dotted_supertype_names_its_nested_type() {
    let indexed = Project::named("kotlin-dotted-supertypes")
        .file(
            "kotlin/k/Outer.kt",
            "package k\n\nopen class KOuter {\n    open class KInner {\n        open fun run() {}\n    }\n    interface KListener {\n        fun on()\n    }\n}\n",
        )
        .file(
            "kotlin/k/Users.kt",
            "package k\n\nclass KNamed : KOuter.KInner() {\n    override fun run() {}\n}\n\nclass KImpl : KOuter.KListener {\n    override fun on() {}\n}\n",
        )
        .file(
            "kotlin/k/Flow.kt",
            "package k\n\nclass Host {\n    private val held = object : KOuter.KListener {\n        override fun on() { handled() }\n    }\n\n    fun handled() {}\n}\n",
        )
        .index();
    check_kotlin_dotted(indexed.graph());
}

/// Upstream's checks of the Kotlin supertypes written through `KOuter`.
fn check_kotlin_dotted(graph: &Graph) {
    let mut checks = Checks::new(graph);
    checks.eq(
        "Kotlin names the nested type, not its first segment (extends)",
        supertypes(graph, "kotlin/k/Users.kt", "KNamed"),
        &["extends k::KOuter::KInner"],
    );
    checks.eq(
        "Kotlin names the nested type, not its first segment (implements)",
        supertypes(graph, "kotlin/k/Users.kt", "KImpl"),
        &["implements k::KOuter::KListener"],
    );
    checks.eq(
        "an object expression implements a dotted interface",
        supertypes(graph, "kotlin/k/Flow.kt", "<KListener$anon@"),
        &["implements k::KOuter::KListener"],
    );
    checks.eq(
        "an object expression is instantiated as its supertype is written",
        callees(graph, "k::Host::held", "instantiates"),
        &["k::KOuter::KListener"],
    );
    checks.finish();
}

/// Upstream `java-supertype-reach.test.ts`'s fixture.
fn reach_project() -> Project {
    Project::named("java-supertype-reach")
        .file(
            "src/o/L0.java",
            "package o;\n\npublic class L0 extends L1 {\n}\n",
        )
        .file(
            "src/o/L1.java",
            "package o;\n\npublic class L1 extends L2 {\n}\n",
        )
        .file(
            "src/o/L2.java",
            "package o;\n\npublic class L2 extends L3 {\n}\n",
        )
        .file(
            "src/o/L3.java",
            "package o;\n\npublic class L3 extends L4 {\n}\n",
        )
        .file(
            "src/o/L4.java",
            "package o;\n\npublic class L4 extends L5 {\n}\n",
        )
        .file(
            "src/o/L5.java",
            "package o;\n\npublic class L5 extends L6 {\n}\n",
        )
        .file(
            "src/o/L6.java",
            "package o;\n\npublic class L6 implements Writer {\n}\n",
        )
        .file(
            "src/o/Writer.java",
            "package o;\n\npublic interface Writer {\n    interface Reader<V> {\n    }\n}\n",
        )
        .file(
            "src/o/Deep.java",
            "package o;\n\npublic class Deep extends L0 {\n    Reader<String> farUp() { return null; }\n}\n",
        )
        .file(
            "src/o/Near.java",
            "package o;\n\npublic class Near extends L3 {\n    Reader<String> inherited() { return null; }\n}\n",
        )
        .file(
            "src/o/Own.java",
            "package o;\n\npublic class Own {\n    public interface Scanner {\n    }\n    Object make(Theirs theirs) {\n        Theirs.Scanner other = theirs.scanner();\n        return new Scanner() {\n        };\n    }\n}\n",
        )
        .file(
            "src/o/Theirs.java",
            "package o;\n\npublic class Theirs {\n    public interface Scanner {\n    }\n    Scanner scanner() { return null; }\n}\n",
        )
        .file(
            "src/o/Holder.java",
            "package o;\n\npublic class Holder {\n    public interface Bucket {\n        interface Reader<B> {\n        }\n    }\n}\n",
        )
        .file(
            "src/o/Written.java",
            "package o;\n\nimport o.Holder.Bucket;\n\npublic class Written extends L6 {\n    java.io.Reader throughPackage() { return null; }\n    Bucket.Reader<String> throughType() { return null; }\n}\n",
        )
        .file(
            "server/src/main/java/org/es/search/aggregations/bucket/geogrid/GeoGrid.java",
            "package org.es.search.aggregations.bucket.geogrid;\n\npublic interface GeoGrid {\n}\n",
        )
        .file(
            "server/src/main/java/org/es/search/aggregations/bucket/geogrid/InternalGeoGrid.java",
            "package org.es.search.aggregations.bucket.geogrid;\n\npublic abstract class InternalGeoGrid<B> extends Base<\n    InternalGeoGrid<B>,\n    B> implements GeoGrid {\n}\n",
        )
        .file(
            "server/src/main/java/org/es/search/aggregations/bucket/geogrid/Base.java",
            "package org.es.search.aggregations.bucket.geogrid;\n\npublic abstract class Base<A, B> {\n}\n",
        )
        .file(
            "server/src/main/java/org/es/index/mapper/blockloader/BlockLoaderFunctionConfig.java",
            "package org.es.index.mapper.blockloader;\n\npublic sealed interface BlockLoaderFunctionConfig {\n    record GeoGrid(int precision) implements BlockLoaderFunctionConfig {\n    }\n}\n",
        )
        .file(
            "cs/Types.cs",
            "namespace O\n{\n    public class CL6 : CWriter { }\n    public class CL5 : CL6 { }\n    public class CL4 : CL5 { }\n    public class CL3 : CL4 { }\n    public class CL2 : CL3 { }\n    public class CL1 : CL2 { }\n    public class CL0 : CL1 { }\n    public interface CWriter\n    {\n        public interface CReader<V> { }\n    }\n}\n",
        )
        .file(
            "cs/ADeep.cs",
            "namespace O\n{\n    public class ADeep : CL0\n    {\n        CReader<string> FarUp() { return null; }\n    }\n}\n",
        )
        .file(
            "cs/Near.cs",
            "namespace O\n{\n    public class Near : CL3\n    {\n        CReader<string> Inherited() { return null; }\n    }\n}\n",
        )
        .file(
            "src/c/Template.java",
            "package c;\n\npublic class Template {\n    public String lifecycle() { return \"\"; }\n}\n",
        )
        .file(
            "src/d/FailureStore.java",
            "package d;\n\npublic class FailureStore {\n    public record Template(String lifecycle, int enabled) {\n    }\n}\n",
        )
        .file(
            "src/e/Use.java",
            "package e;\n\nimport c.Template;\nimport java.util.Optional;\n\npublic class Use {\n    Object viaImport(Template t) {\n        return Optional.ofNullable(t).map(Template::lifecycle);\n    }\n}\n",
        )
        .file(
            "src/p/Outer.java",
            "package p;\n\npublic class Outer {\n    public static class Helper {\n    }\n}\n",
        )
        .file(
            "src/q/Sub.java",
            "package q;\n\nimport p.Outer;\n\npublic class Sub extends Outer {\n    Helper helper() { return null; }\n}\n",
        )
}

/// The checks of upstream `java-supertype-reach.test.ts`'s 9 cases on
/// `graph`.
fn check_reach(graph: &Graph) {
    let mut checks = Checks::new(graph);
    checks.eq(
        "does not depend on a walk from further down having passed first",
        referenced(graph, "inherited"),
        &["o::Writer::Reader"],
    );
    checks.eq(
        "goes all the way up",
        referenced(graph, "farUp"),
        &["o::Writer::Reader"],
    );
    checks.eq(
        "takes a name written through a package for that package's",
        referenced(graph, "throughPackage"),
        &[],
    );
    let mut scanner: Vec<String> = graph
        .nodes
        .iter()
        .filter(|node| node.kind == "class" && node.name.starts_with("<Scanner$anon@"))
        .flat_map(|anonymous| {
            graph
                .edges
                .iter()
                .filter(|edge| {
                    edge.source == anonymous.id
                        && matches!(edge.kind.as_str(), "implements" | "extends")
                })
                .filter_map(|edge| graph.node(&edge.target))
                .map(|target| target.qualified_name.clone())
        })
        .collect();
    scanner.sort();
    checks.eq(
        "reads the qualifier of this reference, not of a line near it",
        scanner,
        &["o::Own::Scanner"],
    );
    let through_type = referenced(graph, "throughType");
    checks.contains(
        "takes a name written through a type for the one nested in it",
        &through_type,
        "o::Holder::Bucket::Reader",
    );
    checks.lacks(
        "takes a name written through a type for no inherited one",
        &through_type,
        "o::Writer::Reader",
    );
    checks.eq(
        "does not depend on that in C# either (far)",
        referenced(graph, "FarUp"),
        &["O::CWriter::CReader"],
    );
    checks.eq(
        "does not depend on that in C# either (near)",
        referenced(graph, "Inherited"),
        &["O::CWriter::CReader"],
    );
    let internal: Vec<String> = graph
        .nodes
        .iter()
        .filter(|node| node.kind == "class" && node.name == "InternalGeoGrid")
        .flat_map(|class| {
            graph
                .edges
                .iter()
                .filter(|edge| edge.source == class.id && edge.kind == "implements")
                .filter_map(|edge| graph.node(&edge.target))
                .map(|target| format!("{} {}", target.kind, target.qualified_name))
        })
        .collect();
    checks.eq(
        "goes through the supertype the file can see, not a namesake nested elsewhere",
        internal,
        &["interface org.es.search.aggregations.bucket.geogrid::GeoGrid"],
    );
    checks.contains(
        "takes Type::method to the type the file can see",
        &referenced(graph, "viaImport"),
        "c::Template::lifecycle",
    );
    checks.eq(
        "keeps a nested type a subclass inherits from another package",
        referenced(graph, "helper"),
        &["p::Outer::Helper"],
    );
    checks.finish();
}

/// Upstream `java-supertype-reach.test.ts`, its 9 cases.
#[test]
fn what_a_java_type_inherits_goes_to_the_top() {
    let indexed = reach_project().index();
    check_reach(indexed.graph());
}

/// The same tree indexed by one worker and by sixteen is the same graph,
/// and both read as upstream's cases do: no walk's answer depends on which
/// reference a worker resolved first.
#[test]
fn what_a_java_type_inherits_does_not_depend_on_the_worker_count() {
    let (one, _) = reach_project().index_with_env(&[("RAYON_NUM_THREADS", "1".as_ref())]);
    let (sixteen, _) = reach_project().index_with_env(&[("RAYON_NUM_THREADS", "16".as_ref())]);
    check_reach(one.graph());
    assert_eq!(
        canonical(one.graph()),
        canonical(sixteen.graph()),
        "one worker and sixteen give different graphs"
    );
}

/// A dotted supertype whose first type the file reaches twice, as near in
/// the tree each time, links neither (Java, Kotlin, C#); of two at different
/// distances the nearer links; and one whose first type the file cannot
/// name links none, in Kotlin and C# as in Java.
#[test]
fn a_dotted_supertype_links_the_nearest_type_and_none_on_a_tie() {
    let indexed = Project::named("dotted-ties")
        .file(
            "java/x/Box.java",
            "package x;\npublic class Box { public static class Part {} }\n",
        )
        .file(
            "java/y/Box.java",
            "package y;\npublic class Box { public static class Part {} }\n",
        )
        .file(
            "java/z/inner/Box.java",
            "package zi;\npublic class Box { public static class Part {} }\n",
        )
        .file(
            "java/z/Both.java",
            "package z;\nimport x.*;\nimport y.*;\nclass Both extends Box.Part {}\n",
        )
        .file(
            "java/z/Near.java",
            "package z;\nimport x.*;\nimport zi.*;\nclass Near extends Box.Part {}\n",
        )
        .file(
            "kotlin/a/Box.kt",
            "package a\n\nopen class Box {\n    open class Part\n}\n",
        )
        .file(
            "kotlin/b/Box.kt",
            "package b\n\nopen class Box {\n    open class Part\n}\n",
        )
        .file(
            "kotlin/d/Stray.kt",
            "package d\n\nclass KStray : Box.Part()\n",
        )
        .file(
            "kotlin/z/Both.kt",
            "package z\n\nimport a.*\nimport b.*\n\nclass KBoth : Box.Part()\n",
        )
        .file(
            "csharp/A.cs",
            "namespace A\n{\n    public class Box\n    {\n        public class Part { }\n    }\n}\n",
        )
        .file(
            "csharp/B.cs",
            "namespace B\n{\n    public class Box\n    {\n        public class Part { }\n    }\n}\n",
        )
        .file(
            "csharp/D.cs",
            "namespace D\n{\n    public class CStray : Box.Part { }\n}\n",
        )
        .file(
            "csharp/Z.cs",
            "using A;\nusing B;\n\nnamespace Z\n{\n    public class CBoth : Box.Part { }\n}\n",
        )
        .index();
    let graph = indexed.graph();
    let mut checks = Checks::new(graph);
    checks.eq(
        "Java: two as near link neither",
        supertypes(graph, "java/z/Both.java", "Both"),
        &[],
    );
    checks.eq(
        "Java: the nearer links",
        supertypes(graph, "java/z/Near.java", "Near"),
        &["extends zi::Box::Part"],
    );
    checks.eq(
        "Kotlin: a first type the file cannot name links none",
        supertypes(graph, "kotlin/d/Stray.kt", "KStray"),
        &[],
    );
    checks.eq(
        "Kotlin: two as near link neither",
        supertypes(graph, "kotlin/z/Both.kt", "KBoth"),
        &[],
    );
    checks.eq(
        "C#: a first type the file cannot name links none",
        supertypes(graph, "csharp/D.cs", "CStray"),
        &[],
    );
    checks.eq(
        "C#: two as near link neither",
        supertypes(graph, "csharp/Z.cs", "CBoth"),
        &[],
    );
    checks.finish();
}

/// A cyclic supertype chain is walked once round, Java's and C#'s: the
/// index is built, and a nested type of a supertype the cycle reaches is in
/// reach.
#[test]
fn a_cyclic_supertype_chain_stops() {
    let indexed = Project::named("cyclic-supertypes")
        .file(
            "src/c/A.java",
            "package c;\n\npublic class A extends B {\n    Reader read() { return null; }\n}\n",
        )
        .file(
            "src/c/B.java",
            "package c;\n\npublic class B extends A implements W {\n}\n",
        )
        .file(
            "src/c/W.java",
            "package c;\n\npublic interface W {\n    interface Reader {\n    }\n}\n",
        )
        .file(
            "cs/C.cs",
            "namespace C\n{\n    public class CA : CB\n    {\n        CReader Read() { return null; }\n    }\n    public class CB : CA, CW { }\n    public interface CW\n    {\n        public interface CReader { }\n    }\n}\n",
        )
        .index();
    let graph = indexed.graph();
    let mut checks = Checks::new(graph);
    checks.eq("Java", referenced(graph, "read"), &["c::W::Reader"]);
    checks.eq("C#", referenced(graph, "Read"), &["C::CW::CReader"]);
    checks.finish();
}

/// A method a type inherits is still its nearest ancestor's: walking the
/// ancestors to the top for nested types moves no method call to a farther
/// override.
#[test]
fn an_inherited_method_is_the_nearest_ancestor_s() {
    let indexed = Project::named("nearest-method")
        .file(
            "src/m/Top.java",
            "package m;\n\npublic class Top {\n    public void run() {}\n}\n",
        )
        .file(
            "src/m/Mid.java",
            "package m;\n\npublic class Mid extends Top {\n    public void run() {}\n}\n",
        )
        .file(
            "src/m/Sub.java",
            "package m;\n\npublic class Sub extends Mid {\n    void go() {\n        Sub sub = new Sub();\n        sub.run();\n    }\n}\n",
        )
        .index();
    let graph = indexed.graph();
    let mut checks = Checks::new(graph);
    checks.eq(
        "the nearer override",
        callees(graph, "m::Sub::go", "calls"),
        &["m::Mid::run"],
    );
    checks.finish();
}

/// A Java anonymous class's supertype keeps the path it is written with:
/// `new Theirs.Scanner() { … }` in a class declaring its own `Scanner`
/// implements Theirs's, not the one around it (upstream #3051).
#[test]
fn a_java_anonymous_class_keeps_its_supertype_path() {
    let indexed = Project::named("java-anonymous-path")
        .file(
            "src/o/Own.java",
            "package o;\n\npublic class Own {\n    public interface Scanner {\n    }\n    Object make() {\n        return new Theirs.Scanner() {\n        };\n    }\n}\n",
        )
        .file(
            "src/o/Theirs.java",
            "package o;\n\npublic class Theirs {\n    public interface Scanner {\n    }\n}\n",
        )
        .index();
    let graph = indexed.graph();
    let mut checks = Checks::new(graph);
    checks.eq(
        "the written path, not the namesake around it",
        supertypes(graph, "src/o/Own.java", "<Scanner$anon@"),
        &["implements o::Theirs::Scanner"],
    );
    checks.finish();
}

/// An object expression the declaration walk meets, an argument of a call
/// in an `init` block, is an anonymous class too, its override its own
/// member (upstream #3051).
#[test]
fn a_kotlin_object_expression_in_an_init_block_call_is_an_anonymous_class() {
    let indexed = Project::named("kotlin-init-object")
        .file(
            "k/Main.kt",
            "package k\n\nfun helper() {}\n\nfun register(r: Runnable) {}\n\nclass Holder {\n    init {\n        register(object : Runnable {\n            override fun run() {\n                helper()\n            }\n\n            fun warmUp() {\n            }\n\n            inner class Step\n        })\n    }\n}\n",
        )
        .file(
            "k/Other.kt",
            "package k\n\nfun other() {\n    warmUp()\n}\n\nfun step() = Step()\n",
        )
        .index();
    let graph = indexed.graph();
    let mut checks = Checks::new(graph);
    let mut anonymous: Vec<String> = graph
        .nodes
        .iter()
        .filter(|node| node.kind == "class" && node.name.contains("$anon@"))
        .map(|node| node.qualified_name.clone())
        .collect();
    anonymous.sort();
    checks.eq(
        "the object is an anonymous class",
        anonymous,
        &["k::Holder::<Runnable$anon@9>"],
    );
    checks.eq(
        "its override is its member",
        callees(graph, "k::Holder::<Runnable$anon@9>::run", "calls"),
        &["k::helper"],
    );
    // Its member is named only inside the declaration holding it, the
    // class here: another file's bare `warmUp()` is not it.
    checks.eq(
        "its member is no bare call of another file",
        callees(graph, "k::other", "calls"),
        &[],
    );
    let step: Vec<String> = ["calls", "instantiates"]
        .into_iter()
        .flat_map(|kind| callees(graph, "k::step", kind))
        .collect();
    checks.eq(
        "its nested class is no bare name of another file",
        step,
        &[],
    );
    checks.finish();
}

/// A name written through a type is the one nested in that type
/// (upstream #3188): `Bucket.Impl` in a class inheriting `Writer.Impl`,
/// declared in the same file, is `Bucket`'s, while a bare `Impl` there is
/// the inherited one.
#[test]
fn a_name_written_through_a_type_is_the_one_nested_in_it() {
    let indexed = Project::named("java-through-type")
        .file(
            "src/o/Holder.java",
            "package o;\n\npublic class Holder {\n    public interface Bucket {\n        class Impl {\n        }\n    }\n}\n",
        )
        .file(
            "src/o/Written.java",
            "package o;\n\nimport o.Holder.Bucket;\n\ninterface Writer {\n    class Impl {\n    }\n}\n\npublic class Written implements Writer {\n    Bucket.Impl through() {\n        return null;\n    }\n    Impl bare() {\n        return null;\n    }\n}\n",
        )
        .index();
    let graph = indexed.graph();
    let mut checks = Checks::new(graph);
    checks.eq(
        "through the type, its own",
        referenced(graph, "through"),
        &["o::Holder::Bucket::Impl"],
    );
    checks.eq(
        "bare, the inherited one",
        referenced(graph, "bare"),
        &["o::Writer::Impl"],
    );
    checks.finish();
}
