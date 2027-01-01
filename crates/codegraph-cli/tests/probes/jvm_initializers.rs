//! A JVM declaration's initializer is code the declared symbol runs: a Java
//! field's `= …`, a Kotlin property's initializer, `by` delegate and
//! accessors, a Scala `val`'s, `var`'s or `lazy val`'s value (upstream
//! `extraction.test.ts`, `9181dd1e` #1802, for Java, Kotlin and Scala). Its
//! calls are the symbol's, so `target` no longer looks callerless when only
//! a field's lambda or anonymous class calls it. And a Java read of a
//! constant through a qualifier is this file's only through `this` or the
//! class declaring it (`java-value-reads.test.ts`, `c3443661` #3189).
//! What a Kotlin property's code declares (an object expression's member, a
//! function in an accessor, a class in a lambda) is reached by name only
//! from the property's own lines, as is a class or record a Java field's or
//! a Scala `val`'s initializer declares, and a class nested in one of them.
//!
//! Upstream reads the extractor's unresolved references; here each upstream
//! snippet is a file of an indexed project, and the owners of a name are the
//! sources of the call edges to a node of that name together with the nodes
//! whose call of it stayed unresolved.

use super::support::{Graph, Project};

/// `<name>` (or `<kind>:<name>` with `with_kind`) of every node of `file`
/// that calls something named `name`, through an edge or an unresolved
/// reference, sorted (upstream `callersOf`).
fn owners(graph: &Graph, file: &str, name: &str, with_kind: bool) -> Vec<String> {
    let render = |id: &str| {
        graph.node(id).map(|node| {
            if with_kind {
                format!("{}:{}", node.kind, node.name)
            } else {
                node.name.clone()
            }
        })
    };
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls")
        .filter(|edge| {
            graph
                .node(&edge.source)
                .is_some_and(|source| source.file_path == file)
                && graph
                    .node(&edge.target)
                    .is_some_and(|target| target.name == name)
        })
        .filter_map(|edge| render(&edge.source))
        .chain(
            graph
                .unresolved
                .iter()
                .filter(|reference| {
                    reference.file_path == file
                        && reference.reference_kind == "calls"
                        && reference.reference_name == name
                })
                .filter_map(|reference| render(&reference.from_node_id)),
        )
        .collect();
    out.sort();
    out
}

/// The qualified names of the constants the method `method` of `file` reads
/// through a `references` edge, sorted (upstream `reads`).
fn reads(graph: &Graph, file: &str, method: &str) -> Vec<String> {
    let from: Vec<_> = graph
        .nodes
        .iter()
        .filter(|node| node.file_path == file && node.kind == "method" && node.name == method)
        .collect();
    assert_eq!(from.len(), 1, "{file} {method}\n{}", graph.report());
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.source == from[0].id && edge.kind == "references")
        .filter_map(|edge| graph.node(&edge.target))
        .filter(|target| target.kind == "constant")
        .map(|target| target.qualified_name.clone())
        .collect();
    out.sort();
    out
}

const JAVA_FIELDS: &str = "
package p;
class T {
    private final Runnable fieldLambda = () -> target();
    private final Runnable anonClass = new Runnable() {
        public void run() { target(); }
    };
    private final int eager = compute();
    void directCall() { target(); }
    private void target() {}
    private static int compute() { return 1; }
}
";

/// The field initializers of upstream's torture fixture (`Torture.java`,
/// #1802): a lambda and an anonymous class reading a constant.
const JAVA_TORTURE: &str = "package torture;
public class TortureService {
  static final int RETRY_LIMITS = 3;
  /** Field initializers - walked scoped to the field (#693). */
  private final Runnable fieldLambda = () -> helper(RETRY_LIMITS);
  private final Runnable fieldAnonClass = new Runnable() {
    @Override
    public void run() {
      helper(RETRY_LIMITS);
    }
  };
  private final Runnable fieldMethodRef = TortureService::compute;
  static void helper(int n) {}
  static void compute() {}
}
";

/// A method's local anonymous class, beside a field's.
const JAVA_LOCAL_ANON: &str = "package local;
class N {
    private final Runnable held = new Runnable() {
        public void run() { work(); }
    };
    void start() {
        Runnable r = new Runnable() {
            public void run() { work(); }
        };
        r.run();
    }
    void work() {}
}
";

fn java_project() -> super::support::Indexed {
    Project::new()
        .file("T.java", JAVA_FIELDS)
        .file("torture/TortureService.java", JAVA_TORTURE)
        .file("local/N.java", JAVA_LOCAL_ANON)
        .index()
}

/// Upstream `walks a field initializer scoped to the field (#693 for Java)`:
/// a lambda, an anonymous class's override and an eager call in a field
/// initializer each call from the field or the override, not from nothing.
#[test]
fn a_java_field_initializer_calls_from_the_field() {
    let project = java_project();
    let graph = project.graph();
    // `run` is the anonymous class's override, itself extracted under the field.
    assert_eq!(
        owners(graph, "T.java", "target", false),
        ["directCall", "fieldLambda", "run"],
        "{}",
        graph.report()
    );
    assert_eq!(
        owners(graph, "T.java", "compute", false),
        ["eager"],
        "{}",
        graph.report()
    );
}

/// The anonymous class a field initializer builds is the field's: it is
/// qualified under the field (the shape of upstream's
/// `Walker::VISITOR::<Visitor$anon@4>::a`), and so is its override.
#[test]
fn a_java_field_initializer_s_anonymous_class_is_the_field_s() {
    let project = java_project();
    let graph = project.graph();
    assert_eq!(
        graph
            .nodes_matching("class p::T::anonClass::<Runnable$anon@5> @T.java:5")
            .len(),
        1,
        "{}",
        graph.report()
    );
    super::support::assert_edge!(
        graph,
        "method p::T::anonClass::<Runnable$anon@5>::run" => calls => "method p::T::target"
    );
}

/// Upstream's torture fixture fields: the lambda and the anonymous class's
/// override call `helper`. A method reference that is the whole initializer
/// is the declarator's function value, captured for the class as before
/// (upstream's dispatcher scan reads the declarator, and skips only the
/// walked value), so it is no reference from the field.
#[test]
fn the_torture_fields_call_from_the_field_and_its_override() {
    let project = java_project();
    let graph = project.graph();
    let file = "torture/TortureService.java";
    assert_eq!(
        owners(graph, file, "helper", false),
        ["fieldLambda", "run"],
        "{}",
        graph.report()
    );
    super::support::assert_edge!(
        graph,
        "class torture::TortureService" => references => "method torture::TortureService::compute"
    );
    super::support::assert_no_edge!(
        graph,
        "field torture::TortureService::fieldMethodRef" => references
            => "method torture::TortureService::compute"
    );
}

/// A method's own anonymous class stays the method's; the field's is the
/// field's.
#[test]
fn a_method_s_local_anonymous_class_stays_the_method_s() {
    let project = java_project();
    let graph = project.graph();
    let file = "local/N.java";
    let anonymous: Vec<String> = graph
        .nodes
        .iter()
        .filter(|node| {
            node.file_path == file && node.kind == "class" && node.name.contains("$anon@")
        })
        .map(|node| node.qualified_name.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    assert_eq!(
        anonymous,
        [
            "local::N::held::<Runnable$anon@3>",
            "local::N::start::<Runnable$anon@7>"
        ],
        "{}",
        graph.report()
    );
    super::support::assert_edge!(
        graph,
        "method local::N::start::<Runnable$anon@7>::run" => calls => "method local::N::work"
    );
    super::support::assert_edge!(
        graph,
        "method local::N::held::<Runnable$anon@3>::run" => calls => "method local::N::work"
    );
}

const KOTLIN_REPRO: &str = "
package repro

class Repro {
    private val fieldLambda: () -> Unit = { target() }
    private val samField = Runnable { target() }
    private val plain = target()
    private val delegated by lazy { target() }
    private val anonObject = object : Runnable { override fun run() { target() } }

    fun directCall() { target() }
    fun lambdaInMethod() { run { target() } }

    private fun target() {}
}

object Holder {
    val topLevelLambda: () -> Unit = { hit() }
    private fun hit() {}
}
";

const KOTLIN_ACCESSORS: &str = "
package p

class C {
    val sameLine: Int get() = compute()
    val nextLine: Int
        get() = compute()
    var written: Int = 0
        set(v) { store(v) }
    private fun compute(): Int = 1
    private fun store(v: Int) {}
}
";

const KOTLIN_INIT: &str = "
package q

class C {
    init { val q = initCall() }
    val (a, b) = makePair()
}

val (t1, t2) = topMakePair()
";

/// A property's declared type is a reference from the property, and only
/// that (W2-03d): walking its initializer adds no call of the type.
const KOTLIN_TYPED: &str = "package typed

class Handler

class Owner {
    val handler: Handler = makeHandler()
    private fun makeHandler(): Handler = Handler()
}
";

fn kotlin_project() -> super::support::Indexed {
    Project::new()
        .file("Repro.kt", KOTLIN_REPRO)
        .file("p/C.kt", KOTLIN_ACCESSORS)
        .file("q/C.kt", KOTLIN_INIT)
        .file("typed/Owner.kt", KOTLIN_TYPED)
        .index()
}

/// Upstream `a lambda / SAM / plain / delegated / object initializer calls
/// FROM the property` and `a property in an object singleton is a caller
/// too`.
#[test]
fn a_kotlin_property_initializer_calls_from_the_property() {
    let project = kotlin_project();
    let graph = project.graph();
    // `run` is the anonymous object's override, extracted as its own node
    // under `anonObject`.
    assert_eq!(
        owners(graph, "Repro.kt", "target", false),
        [
            "delegated",
            "directCall",
            "fieldLambda",
            "lambdaInMethod",
            "plain",
            "run",
            "samField"
        ],
        "{}",
        graph.report()
    );
    assert_eq!(
        owners(graph, "Repro.kt", "hit", false),
        ["topLevelLambda"],
        "{}",
        graph.report()
    );
}

/// Upstream `an accessor body belongs to its property, written on either
/// line`.
#[test]
fn a_kotlin_accessor_body_calls_from_its_property() {
    let project = kotlin_project();
    let graph = project.graph();
    assert_eq!(
        owners(graph, "p/C.kt", "compute", true),
        ["field:nextLine", "field:sameLine"],
        "{}",
        graph.report()
    );
    assert_eq!(
        owners(graph, "p/C.kt", "store", true),
        ["field:written"],
        "{}",
        graph.report()
    );
}

/// Upstream `an init block and a destructuring RHS no longer vanish`: they
/// mint no symbol, so their calls are the enclosing scope's.
#[test]
fn a_kotlin_init_block_and_destructuring_call_from_the_enclosing_scope() {
    let project = kotlin_project();
    let graph = project.graph();
    assert_eq!(
        owners(graph, "q/C.kt", "initCall", true),
        ["class:C"],
        "{}",
        graph.report()
    );
    assert_eq!(
        owners(graph, "q/C.kt", "makePair", true),
        ["class:C"],
        "{}",
        graph.report()
    );
    assert_eq!(
        owners(graph, "q/C.kt", "topMakePair", true),
        ["namespace:q"],
        "{}",
        graph.report()
    );
}

/// The initializer's call is the property's; its declared type stays one
/// reference from the property, with no call of the type and nothing from
/// the class.
#[test]
fn a_kotlin_property_type_stays_a_reference_from_the_property() {
    let project = kotlin_project();
    let graph = project.graph();
    let file = "typed/Owner.kt";
    assert_eq!(
        owners(graph, file, "makeHandler", true),
        ["field:handler"],
        "{}",
        graph.report()
    );
    let handler_refs: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| {
            edge.kind != "contains"
                && graph
                    .node(&edge.target)
                    .is_some_and(|target| target.name == "Handler")
                && graph
                    .node(&edge.source)
                    .is_some_and(|source| source.file_path == file && source.name != "makeHandler")
        })
        .map(|edge| graph.describe_edge(edge))
        .collect();
    assert_eq!(
        handler_refs.len(),
        1,
        "{handler_refs:#?}\n{}",
        graph.report()
    );
    super::support::assert_edge!(
        graph,
        "field typed::Owner::handler" => references => "class typed::Handler"
    );
}

const SCALA_VALS: &str = "
class C {
  val fieldLambda: () => Unit = () => target()
  val direct = target()
  lazy val lazily = target()
  private def target(): Unit = {}
}

object O {
  val topLambda = () => hit()
  def hit(): Unit = {}
}
";

/// Upstream `walks a val/var initializer scoped to the declared symbol (#693
/// for Scala)`, plus a `var`.
#[test]
fn a_scala_val_initializer_calls_from_the_value() {
    let project = Project::new()
        .file("C.scala", SCALA_VALS)
        .file(
            "V.scala",
            "class V {\n  var counter = start()\n  private def start(): Int = 0\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        owners(graph, "C.scala", "target", false),
        ["direct", "fieldLambda", "lazily"],
        "{}",
        graph.report()
    );
    assert_eq!(
        owners(graph, "C.scala", "hit", false),
        ["topLambda"],
        "{}",
        graph.report()
    );
    assert_eq!(
        owners(graph, "V.scala", "start", false),
        ["counter"],
        "{}",
        graph.report()
    );
}

const OTHER: &str = "package p;\n\npublic class Other {\n    public static final Object PARSER = new Object();\n}\n";

const REQ: &str = "package p;

public class Req {
    public static final Object PARSER = new Object();
    public static final Object FIELDS = new Object();

    public static class Inner {
        public static final Object DEEP_ONE = new Object();
    }

    Object foreign() {
        return Other.PARSER;
    }

    Object foreignChain() {
        return Other.PARSER.toString();
    }

    Object bare() {
        return PARSER;
    }

    Object ownClass() {
        return Req.PARSER;
    }

    Object viaThis() {
        return this.PARSER;
    }

    Object bothForms() {
        return Other.PARSER == null ? FIELDS : PARSER;
    }

    Object nested() {
        return Inner.DEEP_ONE;
    }
}
";

/// A local that shadows a constant reads the local (the file's other readers
/// of the name are dropped with it, so it has a file of its own).
const SHADOW: &str = "package p;

public class Shadow {
    static final int LIMIT_VALUE = 1;

    int local() {
        int LIMIT_VALUE = 2;
        return LIMIT_VALUE;
    }
}
";

fn value_reads_project() -> super::support::Indexed {
    Project::new()
        .file("src/p/Other.java", OTHER)
        .file("src/p/Req.java", REQ)
        .file("src/p/Shadow.java", SHADOW)
        .index()
}

/// Upstream `keeps another class's constant from reading this file's`.
#[test]
fn a_java_read_of_another_class_s_constant_is_not_this_file_s() {
    let project = value_reads_project();
    let graph = project.graph();
    let file = "src/p/Req.java";
    assert!(
        reads(graph, file, "foreign").is_empty(),
        "{}",
        graph.report()
    );
    assert!(
        reads(graph, file, "foreignChain").is_empty(),
        "{}",
        graph.report()
    );
}

/// Upstream `keeps a read that is bare, through the class itself, or
/// through this`.
#[test]
fn a_java_read_bare_through_its_class_or_this_is_this_file_s() {
    let project = value_reads_project();
    let graph = project.graph();
    let file = "src/p/Req.java";
    assert_eq!(reads(graph, file, "bare"), ["p::Req::PARSER"]);
    assert_eq!(reads(graph, file, "ownClass"), ["p::Req::PARSER"]);
    assert_eq!(reads(graph, file, "viaThis"), ["p::Req::PARSER"]);
    assert_eq!(
        reads(graph, file, "bothForms"),
        ["p::Req::FIELDS", "p::Req::PARSER"]
    );
    assert_eq!(reads(graph, file, "nested"), ["p::Req::Inner::DEEP_ONE"]);
}

/// A local of the constant's name is what the method reads.
#[test]
fn a_java_local_shadowing_a_constant_is_no_read_of_it() {
    let project = value_reads_project();
    let graph = project.graph();
    assert!(
        reads(graph, "src/p/Shadow.java", "local").is_empty(),
        "{}",
        graph.report()
    );
}

/// A comment between a Kotlin property's `=` and its initializer is no
/// initializer: the call after it is still the property's (upstream takes
/// the comment for the initializer and walks nothing; KEEP-RUST).
#[test]
fn a_comment_after_a_kotlin_property_s_eq_is_no_initializer() {
    let project = Project::new()
        .file(
            "c/Commented.kt",
            "package c\n\nclass Commented {\n    private val held = // built eagerly\n        build()\n    private fun build(): Int = 1\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        owners(graph, "c/Commented.kt", "build", true),
        ["field:held"],
        "{}",
        graph.report()
    );
}

/// Upstream's torture fixture (`torture.kt`, `461a5d87`): a class property
/// and a top-level property each hold an object expression, and the file's
/// `run { helper() }` is the standard library's scope function. Each object
/// is an anonymous class filed under its property
/// (`held::<Runnable$anon@11>::run`, upstream #3051).
const KOTLIN_HELD_OBJECTS: &str = "package torture

fun helper() {
}

fun caller() {
    run { helper() }
}

class ObjectExpressions {
    val held = object : Runnable {
        fun on() {
            run()
        }
        override fun run() {
            helper()
        }
    }
}

val initObject = object : Runnable {
    override fun run() {
        caller()
    }
}
";

/// A member of an object expression a property holds is the property's: a
/// bare `run` elsewhere in the file is not it, while the object's own code
/// still reaches it and calls out of it.
#[test]
fn a_kotlin_property_s_object_member_is_no_bare_call_elsewhere_in_its_file() {
    let project = Project::new()
        .file("torture/torture.kt", KOTLIN_HELD_OBJECTS)
        .index();
    let graph = project.graph();
    super::support::assert_no_edge!(
        graph,
        "function torture::caller" => calls => "method torture::ObjectExpressions::held::<Runnable$anon@11>::run"
    );
    super::support::assert_no_edge!(
        graph,
        "function torture::caller" => calls => "method torture::initObject::<Runnable$anon@21>::run"
    );
    super::support::assert_unresolved!(graph, "function torture::caller" => calls => "run");
    super::support::assert_edge!(
        graph,
        "method torture::ObjectExpressions::held::<Runnable$anon@11>::on" => calls => "method torture::ObjectExpressions::held::<Runnable$anon@11>::run"
    );
    super::support::assert_edge!(
        graph,
        "method torture::ObjectExpressions::held::<Runnable$anon@11>::run" => calls => "function torture::helper"
    );
    super::support::assert_edge!(
        graph,
        "method torture::initObject::<Runnable$anon@21>::run" => calls => "function torture::caller"
    );
}

const KOTLIN_HELD_TASKS: &str = "package a

class Tasks {
    val job = object : Runnable {
        override fun run() {
            println(\"job\")
        }
    }
    val cmp = object : Comparator<String> {
        override fun compare(x: String, y: String): Int = x.length - y.length
    }
}
";

const KOTLIN_HELD_TASKS_USE: &str = "package b

fun work(): Int {
    val n = run { 1 + 2 }
    return n
}

class Sorter {
    fun pick(a: String, b: String): Int = compare(a, b)
}
";

/// Another package's bare `run { … }` and `compare(a, b)`, with no import,
/// never reach the members of object expressions a class's properties hold.
#[test]
fn a_kotlin_property_s_object_member_is_no_bare_call_of_another_package() {
    let project = Project::new()
        .file("src/a/Tasks.kt", KOTLIN_HELD_TASKS)
        .file("src/b/Use.kt", KOTLIN_HELD_TASKS_USE)
        .index();
    let graph = project.graph();
    super::support::assert_no_edge!(
        graph,
        "function b::work" => calls => "method a::Tasks::job::<Runnable$anon@4>::run"
    );
    super::support::assert_unresolved!(graph, "function b::work" => calls => "run");
    super::support::assert_no_edge!(
        graph,
        "method b::Sorter::pick" => calls => "method a::Tasks::cmp::<Comparator$anon@9>::compare"
    );
    super::support::assert_unresolved!(graph, "method b::Sorter::pick" => calls => "compare");
}

const KOTLIN_HELD_LOCALS: &str = "package a

class Holders {
    val lazyCmp by lazy {
        object : Comparator<Int> {
            override fun compare(x: Int, y: Int): Int = x - y
        }
    }
    val computed: Int
        get() {
            fun localHelper(): Int = 1
            return localHelper()
        }
    val built = listOf(1).map {
        class Local {
            fun inner(): Int = 1
        }
        Local().inner()
    }
}
";

const KOTLIN_HELD_LOCALS_USE: &str = "package b

fun work(): Int = compare(1, 2) + localHelper()

fun make() = Local()
";

/// A member of the object a `by lazy { … }` delegate builds, a function
/// declared in a getter and a class declared in an initializer's lambda are
/// the property's: another package's bare name never reaches them, while
/// the getter's own call of its local function does.
#[test]
fn a_kotlin_property_s_delegate_accessor_and_lambda_declarations_are_its_own() {
    let project = Project::new()
        .file("src/a/Holders.kt", KOTLIN_HELD_LOCALS)
        .file("src/b/Use.kt", KOTLIN_HELD_LOCALS_USE)
        .index();
    let graph = project.graph();
    super::support::assert_no_edge!(
        graph,
        "function b::work" => calls => "method a::Holders::lazyCmp::<Comparator$anon@5>::compare"
    );
    super::support::assert_unresolved!(graph, "function b::work" => calls => "compare");
    super::support::assert_no_edge!(
        graph,
        "function b::work" => calls => "function a::Holders::computed::localHelper"
    );
    super::support::assert_unresolved!(graph, "function b::work" => calls => "localHelper");
    super::support::assert_edge!(
        graph,
        "field a::Holders::computed" => calls => "function a::Holders::computed::localHelper"
    );
    super::support::assert_no_edge!(
        graph,
        "function b::make" => instantiates => "class a::Holders::built::Local"
    );
    super::support::assert_edge!(
        graph,
        "field a::Holders::built" => instantiates => "class a::Holders::built::Local"
    );
}

const KOTLIN_HELD_VARS: &str = "package vars

var current = object : Runnable {
    override fun run() {
    }
}

object Slots {
    var next = object : Comparator<Int> {
        override fun compare(x: Int, y: Int): Int = x - y
    }
}

fun caller(): Int {
    run { 1 }
    return compare(1, 2)
}
";

/// A `var` at the top level or in an `object` is a variable, and the
/// members of an object expression it holds are its own as a `val`'s are.
#[test]
fn a_kotlin_var_s_object_member_is_no_bare_call_elsewhere_in_its_file() {
    let project = Project::new()
        .file("vars/Vars.kt", KOTLIN_HELD_VARS)
        .index();
    let graph = project.graph();
    super::support::assert_no_edge!(
        graph,
        "function vars::caller" => calls => "method vars::current::<Runnable$anon@3>::run"
    );
    super::support::assert_unresolved!(graph, "function vars::caller" => calls => "run");
    super::support::assert_no_edge!(
        graph,
        "function vars::caller" => calls => "method vars::Slots::next::<Comparator$anon@9>::compare"
    );
    super::support::assert_unresolved!(graph, "function vars::caller" => calls => "compare");
}

const JAVA_FIELD_HELPER: &str = "package p;

public class F {
    private final Runnable r = () -> {
        class Helper {
            void help() { }
        }
        new Helper().help();
    };
    void elsewhere() {
        new Helper();
    }
}
";

const JAVA_FIELD_HELPER_PACKAGE: &str = "package p;

public class G {
    void use() {
        new Helper();
    }
}
";

const JAVA_FIELD_HELPER_OTHER: &str = "package q;

public class H {
    Object use() { return new Helper(); }
}
";

const JAVA_METHOD_HELPER: &str = "package p;

public class M {
    void m() {
        Runnable r = () -> {
            class Helper2 { }
            new Helper2();
        };
    }
    void other() { new Helper2(); }
}
";

/// A class a Java field's lambda declares is the field's: the rest of its
/// file, its package and another package never reach it by name, while the
/// field's own initializer does, as a method's lambda keeps its class.
#[test]
fn a_java_field_lambda_s_local_class_is_reached_only_from_the_field() {
    let project = Project::new()
        .file("src/p/F.java", JAVA_FIELD_HELPER)
        .file("src/p/G.java", JAVA_FIELD_HELPER_PACKAGE)
        .file("src/q/H.java", JAVA_FIELD_HELPER_OTHER)
        .file("src/p/M.java", JAVA_METHOD_HELPER)
        .index();
    let graph = project.graph();
    for caller in [
        "method p::F::elsewhere",
        "method p::G::use",
        "method q::H::use",
    ] {
        super::support::assert_no_edge!(
            graph,
            caller => instantiates => "class p::F::r::Helper"
        );
        super::support::assert_unresolved!(graph, caller => instantiates => "Helper");
    }
    super::support::assert_edge!(
        graph,
        "field p::F::r" => instantiates => "class p::F::r::Helper"
    );
    super::support::assert_edge!(
        graph,
        "method p::M::m" => instantiates => "class p::M::m::Helper2"
    );
    super::support::assert_unresolved!(graph, "method p::M::other" => instantiates => "Helper2");
}

const JAVA_FIELD_TYPES: &str = "package p;

class Helper3 { }

public class T {
    private final Runnable lam = () -> {
        record Rec(int v) { }
        new Rec(1);
    };
    static final Runnable SHARED = () -> {
        class Kept { }
        new Kept();
    };
}
";

const JAVA_FIELD_TYPES_PACKAGE: &str = "package p;

public class S {
    Object c() { return new Rec(3); }
    Object k() { return new Kept(); }
}
";

const JAVA_FIELD_TYPES_OTHER: &str = "package q;

public class U {
    Object a() { return new Helper3(); }
    Object c() { return new Rec(2); }
    Object k() { return new Kept(); }
}
";

/// A record a field's lambda declares and a class a constant's lambda
/// declares are theirs alone: neither the package nor another package
/// reaches them, as another package never reaches a package-private class.
#[test]
fn a_java_field_s_local_record_and_a_constant_s_local_class_are_their_own() {
    let project = Project::new()
        .file("src/p/T.java", JAVA_FIELD_TYPES)
        .file("src/p/S.java", JAVA_FIELD_TYPES_PACKAGE)
        .file("src/q/U.java", JAVA_FIELD_TYPES_OTHER)
        .index();
    let graph = project.graph();
    for caller in ["method p::S::c", "method q::U::c"] {
        super::support::assert_no_edge!(
            graph,
            caller => instantiates => "class p::T::lam::Rec"
        );
        super::support::assert_unresolved!(graph, caller => instantiates => "Rec");
    }
    for caller in ["method p::S::k", "method q::U::k"] {
        super::support::assert_no_edge!(
            graph,
            caller => instantiates => "class p::T::SHARED::Kept"
        );
        super::support::assert_unresolved!(graph, caller => instantiates => "Kept");
    }
    super::support::assert_edge!(
        graph,
        "field p::T::lam" => instantiates => "class p::T::lam::Rec"
    );
    super::support::assert_edge!(
        graph,
        "constant p::T::SHARED" => instantiates => "class p::T::SHARED::Kept"
    );
    super::support::assert_unresolved!(graph, "method q::U::a" => instantiates => "Helper3");
}

const JAVA_NESTED_FIELDS: &str = "package p;

public class K {
    private final Runnable outer = () -> {
        class Shell {
            private final Runnable inner = () -> {
                class Core { }
                new Core();
            };
            Object m() { return new Core(); }
        }
        new Shell();
    };
}
";

const JAVA_NESTED_FIELDS_OTHER: &str = "package q;

public class Use {
    Object b() { return new Core(); }
}
";

/// A class declared in the lambda of a field of a class that another
/// field's lambda declares is the inner field's: the local class's own
/// method, outside that field, does not reach it, nor does another package.
#[test]
fn a_class_in_a_nested_java_field_s_lambda_is_the_inner_field_s() {
    let project = Project::new()
        .file("src/p/K.java", JAVA_NESTED_FIELDS)
        .file("src/q/Use.java", JAVA_NESTED_FIELDS_OTHER)
        .index();
    let graph = project.graph();
    for caller in ["method p::K::outer::Shell::m", "method q::Use::b"] {
        super::support::assert_no_edge!(
            graph,
            caller => instantiates => "class p::K::outer::Shell::inner::Core"
        );
        super::support::assert_unresolved!(graph, caller => instantiates => "Core");
    }
    super::support::assert_edge!(
        graph,
        "field p::K::outer::Shell::inner" => instantiates => "class p::K::outer::Shell::inner::Core"
    );
    super::support::assert_edge!(
        graph,
        "field p::K::outer" => instantiates => "class p::K::outer::Shell"
    );
}

const JAVA_TWIN: &str = "package p;

public class K {
    static final int Twin = 1;
    static class Twin {
        int twinValue() { return 2; }
    }
}
";

const JAVA_TWIN_USE: &str = "package q;

import p.K;

public class Use {
    int c(K.Twin t) { return t.twinValue(); }
}
";

/// A nested class named like a constant of its class is not that
/// constant's: its method lies outside the constant's line and is still
/// reached through a typed receiver.
#[test]
fn a_java_nested_class_named_like_a_constant_is_not_the_constant_s() {
    let project = Project::new()
        .file("src/p/K.java", JAVA_TWIN)
        .file("src/q/Use.java", JAVA_TWIN_USE)
        .index();
    let graph = project.graph();
    super::support::assert_edge!(
        graph,
        "method q::Use::c" => calls => "method p::K::Twin::twinValue"
    );
}

const SCALA_VAL_TYPES: &str = "package p

object V {
  val built = {
    class Loc { def f(): Int = 1 }
    new Loc().f()
  }
  val fn = () => {
    case class Inner(n: Int)
    Inner(1)
  }
  var slot = {
    class Held
    new Held()
  }
  def made(): Any = {
    class InDef
    new InDef()
  }
  def elsewhere(): Any = new Loc()
}

class C {
  val inClass = {
    class InClass
    new InClass()
  }
}
";

const SCALA_VAL_TYPES_OTHER: &str = "package q

object W {
  def a(): Any = new Loc()
  def b(): Any = Inner(2)
  def c(): Any = new Held()
  def d(): Any = new InClass()
  def e(): Any = new InDef()
}
";

/// A class a Scala `val`'s block or lambda declares, a `var`'s and a class
/// `val`'s, is the declaration's: the rest of the object and another
/// package never reach it by name, as a `def`'s block keeps its class.
#[test]
fn a_scala_val_s_block_and_lambda_classes_are_its_own() {
    let project = Project::new()
        .file("src/p/V.scala", SCALA_VAL_TYPES)
        .file("src/q/W.scala", SCALA_VAL_TYPES_OTHER)
        .index();
    let graph = project.graph();
    for caller in ["method V::elsewhere", "method W::a"] {
        super::support::assert_no_edge!(
            graph,
            caller => instantiates => "class V::built::Loc"
        );
        super::support::assert_unresolved!(graph, caller => instantiates => "Loc");
    }
    super::support::assert_no_edge!(
        graph,
        "method W::b" => instantiates => "class V::fn::Inner"
    );
    super::support::assert_unresolved!(graph, "method W::b" => calls => "Inner");
    super::support::assert_no_edge!(
        graph,
        "method W::c" => instantiates => "class V::slot::Held"
    );
    super::support::assert_unresolved!(graph, "method W::c" => instantiates => "Held");
    super::support::assert_no_edge!(
        graph,
        "method W::d" => instantiates => "class C::inClass::InClass"
    );
    super::support::assert_unresolved!(graph, "method W::d" => instantiates => "InClass");
    super::support::assert_unresolved!(graph, "method W::e" => instantiates => "InDef");
    super::support::assert_edge!(
        graph,
        "constant V::built" => instantiates => "class V::built::Loc"
    );
    super::support::assert_edge!(
        graph,
        "constant V::built" => calls => "method V::built::Loc::f"
    );
    super::support::assert_edge!(
        graph,
        "constant V::fn" => instantiates => "class V::fn::Inner"
    );
    super::support::assert_edge!(
        graph,
        "variable V::slot" => instantiates => "class V::slot::Held"
    );
    super::support::assert_edge!(
        graph,
        "field C::inClass" => instantiates => "class C::inClass::InClass"
    );
    super::support::assert_edge!(
        graph,
        "method V::made" => instantiates => "class V::made::InDef"
    );
}

const KOTLIN_NESTED_LOCAL: &str = "package a

object Holders {
    val built = run {
        class Local {
            class Deep { fun d(): Int = 1 }
            fun go(): Int = Deep().d()
        }
        Local().go()
    }
    fun elsewhere(): Any = Deep()
}
";

const KOTLIN_NESTED_LOCAL_USE: &str = "package b

fun use(): Any = Deep()
";

/// A class nested in a class a Kotlin property's lambda declares is the
/// property's too: the rest of the object and another package never reach
/// it by name, while the local class's own code does.
#[test]
fn a_class_nested_in_a_kotlin_property_s_local_class_is_the_property_s() {
    let project = Project::new()
        .file("src/a/N.kt", KOTLIN_NESTED_LOCAL)
        .file("src/b/U.kt", KOTLIN_NESTED_LOCAL_USE)
        .index();
    let graph = project.graph();
    for caller in ["method a::Holders::elsewhere", "function b::use"] {
        super::support::assert_no_edge!(
            graph,
            caller => instantiates => "class a::Holders::built::Local::Deep"
        );
        super::support::assert_unresolved!(graph, caller => calls => "Deep");
    }
    super::support::assert_edge!(
        graph,
        "method a::Holders::built::Local::go" => instantiates => "class a::Holders::built::Local::Deep"
    );
    super::support::assert_edge!(
        graph,
        "constant a::Holders::built" => instantiates => "class a::Holders::built::Local"
    );
}

const JAVA_TWIN_PART: &str = "package p;

public class K {
    static final int Twin = 1;
    static class Twin {
        static class Part { }
    }
    Object make() { return new Part(); }
}
";

const JAVA_TWIN_PART_USE: &str = "package p;

public class L {
    Object make() { return new K.Twin.Part(); }
    Object bare() { return new Part(); }
}
";

const JAVA_TWIN_PART_IMPORT_USE: &str = "package q;

import p.K.Twin.Part;

public class M {
    Object make() { return new Part(); }
}
";

/// A class nested in a class named like a constant of the same class is
/// not filed under the constant, whose one line does not hold it: the
/// written-out `K.Twin.Part` and another package's import of it reach it.
/// It stays nested in `Twin`, constant or not: a bare `new Part()`
/// elsewhere in the package, outside `Twin` and with no import, does not.
///
/// `K.make`'s bare `new Part()` is outside `Twin` with no import too, and
/// javac rejects it: a known wrong edge, which only the same-file fuzzy
/// match keeps, at 0.5. It is pinned to that match until the match is
/// fixed, and is then to reach nothing.
#[test]
fn a_class_nested_in_a_java_class_named_like_a_constant_is_reached_by_name() {
    let project = Project::new()
        .file("src/p/K.java", JAVA_TWIN_PART)
        .file("src/p/L.java", JAVA_TWIN_PART_USE)
        .file("src/q/M.java", JAVA_TWIN_PART_IMPORT_USE)
        .index();
    let graph = project.graph();
    for caller in ["method p::L::make", "method q::M::make"] {
        super::support::assert_edge!(
            graph,
            caller => instantiates => "class p::K::Twin::Part"
        );
    }
    super::support::assert_edge!(
        graph,
        "method p::K::make" => instantiates => "class p::K::Twin::Part",
        resolved_by = "fuzzy"
    );
    super::support::assert_no_edge!(
        graph,
        "method p::L::bare" => instantiates => "class p::K::Twin::Part"
    );
}

const JAVA_OWNED_READERS: [(&str, &str); 5] = [
    (
        "src/p/G.java",
        "package p;\n\npublic class G {\n    Object use() { return new L(); }\n}\n",
    ),
    (
        "src/p/H.java",
        "package p;\n\npublic class H {\n    Object use() { return new F.built.L(); }\n}\n",
    ),
    (
        "src/q/U.java",
        "package q;\n\nimport p.F.built.L;\n\npublic class U {\n    Object use() { return new L(); }\n}\n",
    ),
    (
        "src/r/X.java",
        "package r;\n\nimport p.F.built.*;\n\npublic class X {\n    Object use() { return new L(); }\n}\n",
    ),
    (
        "src/s/Z.java",
        "package s;\n\npublic class Z {\n    Object use() { return new L(); }\n}\n",
    ),
];

/// `F.java`'s `F.built.L` is nested in the type `built`: a bare `new L()`
/// from `F`'s package or from a package with no import never reaches it,
/// and a single-type import, an on-demand import and the written-out
/// `new F.built.L()` do.
fn assert_owned_type_stays_nested(f_java: &str) {
    let mut project = Project::new().file("src/p/F.java", f_java);
    for (path, source) in JAVA_OWNED_READERS {
        project = project.file(path, source);
    }
    let project = project.index();
    let graph = project.graph();
    for caller in ["method p::G::use", "method s::Z::use"] {
        super::support::assert_no_edge!(
            graph,
            caller => instantiates => "class p::F::built::L"
        );
    }
    for caller in ["method p::H::use", "method q::U::use", "method r::X::use"] {
        super::support::assert_edge!(
            graph,
            caller => instantiates => "class p::F::built::L"
        );
    }
}

/// An interface constant named like the interface's nested interface,
/// declared before it or after it, leaves the class in the nested
/// interface nested.
#[test]
fn an_interface_constant_named_like_a_nested_interface_leaves_it_the_owner() {
    assert_owned_type_stays_nested(
        "package p;\n\npublic interface F {\n    int built = 0;\n    interface built {\n        class L { }\n    }\n}\n",
    );
    assert_owned_type_stays_nested(
        "package p;\n\npublic interface F {\n    interface built {\n        class L { }\n    }\n    int built = 0;\n}\n",
    );
}

/// A field named like a nested class, declared before it or after it,
/// leaves the class in the nested class nested.
#[test]
fn a_field_named_like_a_nested_class_leaves_it_the_owner() {
    assert_owned_type_stays_nested(
        "package p;\n\npublic class F {\n    static int built = 0;\n    static class built {\n        static class L { }\n    }\n}\n",
    );
    assert_owned_type_stays_nested(
        "package p;\n\npublic class F {\n    static class built {\n        static class L { }\n    }\n    static int built = 0;\n}\n",
    );
}

/// A method named like a nested class, declared before it or after it,
/// leaves the class in the nested class nested.
#[test]
fn a_method_named_like_a_nested_class_leaves_it_the_owner() {
    assert_owned_type_stays_nested(
        "package p;\n\npublic class F {\n    static int built() { return 0; }\n    static class built {\n        static class L { }\n    }\n}\n",
    );
    assert_owned_type_stays_nested(
        "package p;\n\npublic class F {\n    static class built {\n        static class L { }\n    }\n    static int built() { return 0; }\n}\n",
    );
}

/// An enum constant whose body shares the line of a nested interface of
/// its name: the lines of both hold the class, its columns only the
/// interface's, and the nested interface owns it. (A field, constant or
/// method on that line scopes the class to itself instead.)
#[test]
fn an_enum_constant_on_a_nested_interface_s_line_leaves_it_the_owner() {
    assert_owned_type_stays_nested(
        "package p;\n\npublic enum F {\n    built { }; interface built { class L { } }\n}\n",
    );
}

/// The callers of [`JAVA_OWNED_READERS`] that reach `p::F::built::L` with
/// `f_java` as `F.java`.
fn owned_type_readers(f_java: &str) -> Vec<&'static str> {
    let mut project = Project::new().file("src/p/F.java", f_java);
    for (path, source) in JAVA_OWNED_READERS {
        project = project.file(path, source);
    }
    let project = project.index();
    let graph = project.graph();
    assert_eq!(
        graph.nodes_matching("class p::F::built::L").len(),
        1,
        "one class p::F::built::L:\n{}",
        graph.report()
    );
    [
        "method p::G::use",
        "method p::H::use",
        "method q::U::use",
        "method r::X::use",
        "method s::Z::use",
    ]
    .into_iter()
    .filter(|caller| {
        !graph
            .edges_matching(caller, "instantiates", "class p::F::built::L")
            .is_empty()
    })
    .collect()
}

/// A class declared in an enum constant's body, beside a nested interface
/// of the constant's name that opens on the class's line after it, on its
/// own line or all on one: the lines of both hold the class, its columns
/// only the constant's, and the constant stays its owner. Every reader
/// reaches it or not as without the interface.
#[test]
fn an_enum_constant_s_class_keeps_the_constant_beside_a_type_on_its_line() {
    for (alone, beside) in [
        (
            "package p;\n\npublic enum F {\n    built {\n        class L { }\n    }, X;\n}\n",
            "package p;\n\npublic enum F {\n    built {\n        class L { } }, X; interface built {\n    }\n}\n",
        ),
        (
            "package p;\n\npublic enum F {\n    built { class L { } }, X;\n}\n",
            "package p;\n\npublic enum F {\n    built { class L { } }, X; interface built { }\n}\n",
        ),
    ] {
        assert_eq!(
            owned_type_readers(beside),
            owned_type_readers(alone),
            "the readers of the constant's class beside the interface:\n{beside}"
        );
    }
}

/// A class a field's lambda or a method declares, beside a nested class of
/// their name that opens on the class's line after it: the field or the
/// method keeps it to itself, with the nested class there or not, and no
/// reader elsewhere reaches it.
#[test]
fn a_field_s_or_method_s_class_stays_theirs_beside_a_type_on_its_line() {
    for f_java in [
        "package p;\n\npublic class F {\n    static Runnable built = () -> {\n        class L { } };\n}\n",
        "package p;\n\npublic class F {\n    static Runnable built = () -> {\n        class L { } }; static class built {\n    }\n}\n",
        "package p;\n\npublic class F {\n    static void built() {\n        class L { } }\n}\n",
        "package p;\n\npublic class F {\n    static void built() {\n        class L { } } static class built {\n    }\n}\n",
    ] {
        assert_eq!(
            owned_type_readers(f_java),
            Vec::<&str>::new(),
            "the readers of the local class:\n{f_java}"
        );
    }
}

const SCALA_VALUE_ELSEWHERE: &str = "package a

object V {
  val built = {
    1
  }
}
";

const SCALA_OBJECT_NAMED_LIKE_IT: &str = "package b

object V {
  object built {
    class Loc2
  }


  def mk(): Any = new Loc2()
}
";

/// Scala qualified names carry no package, so another file's `val` can
/// share the qualified name of an object holding a class: its lines,
/// though they span the class's, are not that class's scope.
#[test]
fn a_scala_value_of_another_file_is_no_scope_of_a_same_named_object_s_class() {
    let project = Project::new()
        .file("src/a/V.scala", SCALA_VALUE_ELSEWHERE)
        .file("src/b/V.scala", SCALA_OBJECT_NAMED_LIKE_IT)
        .index();
    let graph = project.graph();
    super::support::assert_edge!(
        graph,
        "method V::mk" => instantiates => "class V::built::Loc2"
    );
}
