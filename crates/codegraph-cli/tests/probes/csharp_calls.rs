//! C# calls through `this.` and `base.`, through `?.` and `!.`, method
//! groups through a receiver, and calls on what a bare call returns
//! (upstream `csharp-null-conditional-calls.test.ts`, `da7089da` #3387;
//! `csharp-method-groups.test.ts`, `9253fea5` #3391;
//! `csharp-call-result-receiver.test.ts`, `d509d2f5` #3388):
//!
//! - `this.Helper()` calls what the bare `Helper()` calls, a member of the
//!   types around the call or of their bases, never a type a `using static`
//!   brings in; `base.X()` one of the bases', past the caller's own type;
//! - `_maybe?.Send(…)` and `_maybe!.Send(…)` call what `_maybe.Send(…)`
//!   calls, the method of the type `_maybe` is declared with;
//! - a method group through a receiver (`Task.Run(worker.Run)`, `Action
//!   later = worker.Run;`, `Worker.Tick`) is a use of the method of the
//!   receiver's declared type, or of the type it names, and of nothing else:
//!   no keyword type's, no untyped receiver's, no property's;
//! - a call on what a bare call returns (`GetMailer().Send(…)`, with
//!   `this.`, `base.`, through a base or a `using static`) calls the method
//!   of the type the bare call's methods are all declared to return, never
//!   when they declare different ones, a type parameter or a keyword type.
//!
//! Each upstream test file is one indexed project here, its `it`s labelled
//! checks of one probe, all run and reported together.

use super::support::{EdgeRow, Graph, NodeRow, Project};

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

    fn eq<T: PartialEq + std::fmt::Debug>(&mut self, label: &str, got: T, want: T) {
        if got != want {
            self.failed
                .push(format!("{label}: got {got:?}, want {want:?}"));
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

/// `<caller name> -> <target qualified name>` for every `kind` edge into a
/// node of `file` named `name`, from a node of `from_file`, sorted.
fn edges_into(graph: &Graph, kind: &str, file: &str, name: &str, from_file: &str) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == kind)
        .filter_map(|edge| {
            let target = graph.node(&edge.target)?;
            let source = graph.node(&edge.source)?;
            (target.file_path == file && target.name == name && source.file_path == from_file)
                .then(|| format!("{} -> {}", source.name, target.qualified_name))
        })
        .collect();
    out.sort();
    out
}

/// The one node whose qualified name is `qualified_name`, not a file.
fn node<'g>(graph: &'g Graph, qualified_name: &str) -> &'g NodeRow {
    let found: Vec<&NodeRow> = graph
        .nodes
        .iter()
        .filter(|node| node.qualified_name == qualified_name && node.kind != "file")
        .collect();
    assert_eq!(
        found.len(),
        1,
        "one node {qualified_name}:\n{}",
        graph.report()
    );
    found[0]
}

/// What the node `qualified_name` links to by `kind` edges, each as `target
/// qualified name (resolvedBy confidence)`, sorted.
fn links(graph: &Graph, qualified_name: &str, kind: &str) -> Vec<String> {
    let from = node(graph, qualified_name);
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.source == from.id && edge.kind == kind)
        .filter_map(|edge: &EdgeRow| {
            graph.node(&edge.target).map(|target| {
                format!(
                    "{} ({} {})",
                    target.qualified_name,
                    edge.resolved_by().unwrap_or("-"),
                    edge.confidence()
                        .map_or_else(|| "-".to_string(), |c| c.to_string())
                )
            })
        })
        .collect();
    out.sort();
    out
}

/// The targets alone of [`links`].
fn targets(graph: &Graph, qualified_name: &str, kind: &str) -> Vec<String> {
    let from = node(graph, qualified_name);
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.source == from.id && edge.kind == kind)
        .filter_map(|edge| graph.node(&edge.target).map(|t| t.qualified_name.clone()))
        .collect();
    out.sort();
    out
}

const NULLABLE_CSPROJ: &str = "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><TargetFramework>net8.0</TargetFramework><Nullable>enable</Nullable></PropertyGroup></Project>\n";
const CSPROJ: &str = "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup></Project>\n";

/// G28: `this.M()` calls what the bare `M()` calls, the same target with
/// the same evidence; `base.M()` too when the caller's type does not
/// declare `M` itself, and the base's `M` when it does. A type that has no
/// such member around a `this.` call names nothing, though another type
/// declares one, and a `using static` type's method is no `this.` member.
#[test]
fn g28_this_and_base_calls_link_what_the_bare_call_links() {
    let project = Project::new()
        .file(
            "src/Cart.cs",
            "namespace Shop\n{\n    public class Basket\n    {\n        public virtual void X() {}\n        public void Y() {}\n    }\n\n    public class Cart : Basket\n    {\n        public void Add(int item) {}\n        public void Helper() {}\n\n        public void ThisHelper() { this.Helper(); }\n        public void BareHelper() { Helper(); }\n        public void ThisAdd() { this.Add(1); }\n        public void BareAdd() { Add(1); }\n        public void BaseY() { base.Y(); }\n        public void ThisY() { this.Y(); }\n        public void BareY() { Y(); }\n        public override void X() { base.X(); }\n    }\n\n    public class Lonely\n    {\n        public void Go() { this.Helper(); }\n    }\n\n    public class Elsewhere\n    {\n        public void Helper() {}\n    }\n}\n",
        )
        .file(
            "src/Tools.cs",
            "namespace Shop;\n\npublic static class Tools\n{\n    public static void Ping() {}\n}\n",
        )
        .file(
            "src/Pinger.cs",
            "using static Shop.Tools;\n\nnamespace Shop;\n\npublic class Pinger\n{\n    public void Bare() { Ping(); }\n    public void ThisPing() { this.Ping(); }\n}\n",
        )
        .index();
    let graph = project.graph();
    let mut checks = Checks::new(graph);
    for (written, bare, want) in [
        ("ThisHelper", "BareHelper", "Shop::Cart::Helper"),
        ("ThisAdd", "BareAdd", "Shop::Cart::Add"),
        ("BaseY", "BareY", "Shop::Basket::Y"),
        ("ThisY", "BareY", "Shop::Basket::Y"),
    ] {
        let qualified = |name: &str| format!("Shop::Cart::{name}");
        checks.eq(
            &format!("{written} links what {bare} links"),
            links(graph, &qualified(written), "calls"),
            links(graph, &qualified(bare), "calls"),
        );
        checks.eq(
            &format!("{written} calls {want}"),
            targets(graph, &qualified(written), "calls"),
            vec![want.to_string()],
        );
    }
    checks.eq(
        "base.X() in the override calls the base's X",
        targets(graph, "Shop::Cart::X", "calls"),
        vec!["Shop::Basket::X".to_string()],
    );
    checks.eq(
        "this.Helper() in a type with no Helper calls nothing",
        targets(graph, "Shop::Lonely::Go", "calls"),
        Vec::new(),
    );
    checks.eq(
        "the bare Ping() is the using static type's",
        targets(graph, "Shop::Pinger::Bare", "calls"),
        vec!["Shop::Tools::Ping".to_string()],
    );
    checks.eq(
        "this.Ping() is no using static type's",
        targets(graph, "Shop::Pinger::ThisPing", "calls"),
        Vec::new(),
    );
    checks.finish();
}

const NULL_CONDITIONAL: &str = "public class Mailer\n{\n    public void Send(string to) { }\n}\n\npublic class Queue\n{\n    public void Send(string to) { }\n}\n\npublic class Consumer\n{\n    private readonly Mailer _mailer = new Mailer();\n    private Mailer? _maybe;\n    private Mailer? Maybe { get; set; }\n\n    public void Plain() { _mailer.Send(\"a\"); }\n    public void NullConditional() { _maybe?.Send(\"b\"); }\n    public void NullForgiving() { _maybe!.Send(\"c\"); }\n    public void ThisNullConditional() { this._maybe?.Send(\"d\"); }\n    public void Property() { Maybe?.Send(\"e\"); }\n    public void Parameter(Mailer? m) { m?.Send(\"f\"); }\n    public void Wrapped()\n    {\n        _maybe\n            ?.Send(\"g\");\n    }\n}\n";

/// Upstream #3387: `_maybe?.Send(…)` and its kin link Mailer's `Send`, never
/// Queue's. (Wrapped's receiver sits alone on the line above `?.Send(…)`. It
/// links no better than the same call written with a plain `.`: the chain
/// keeps its line break.)
#[test]
fn pr3387_null_conditional_calls_link_the_receiver_types_method() {
    let project = Project::new()
        .file("App.csproj", NULLABLE_CSPROJ)
        .file("Consumer.cs", NULL_CONDITIONAL)
        .index();
    let graph = project.graph();
    let mut checks = Checks::new(graph);
    checks.eq(
        "calls into Send",
        edges_into(graph, "calls", "Consumer.cs", "Send", "Consumer.cs"),
        [
            "NullConditional -> Mailer::Send",
            "NullForgiving -> Mailer::Send",
            "Parameter -> Mailer::Send",
            "Plain -> Mailer::Send",
            "Property -> Mailer::Send",
            "ThisNullConditional -> Mailer::Send",
        ]
        .map(String::from)
        .to_vec(),
    );
    checks.finish();
}

const METHOD_GROUPS: &str = "using System;\nusing System.Threading.Tasks;\n\nnamespace App;\n\npublic class Worker\n{\n    public string Name { get; set; } = \"\";\n    public void Run() { }\n    public static void Tick() { }\n}\n\npublic class Runner\n{\n    public void Run() { }\n}\n\npublic class Consumer\n{\n    private readonly Worker _worker = new Worker();\n\n    public Task MethodGroupArgument()\n    {\n        var worker = new Worker();\n        return Task.Run(worker.Run);\n    }\n\n    public Action MethodGroupAssignment()\n    {\n        var worker = new Worker();\n        Action later = worker.Run;\n        return later;\n    }\n\n    public void Field() { Task.Run(this._worker.Run); }\n\n    public void Static() { Task.Run(Worker.Tick); }\n\n    public string Property(Worker w) { var name = w.Name; return name; }\n\n    public void Keyword(string s) { Func<string> f = s.Trim; }\n}\n";

/// `<method> -> <target>` for every `references` edge out of a method of
/// `App::Consumer` into a method, sorted (upstream `references`).
fn method_references(graph: &Graph, owner: &str) -> Vec<String> {
    let prefix = format!("{owner}::");
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "references")
        .filter_map(|edge| {
            let source = graph.node(&edge.source)?;
            let target = graph.node(&edge.target)?;
            (source.kind == "method"
                && source.qualified_name.starts_with(&prefix)
                && target.kind == "method")
                .then(|| format!("{} -> {}", source.name, target.qualified_name))
        })
        .collect();
    out.sort();
    out
}

/// Upstream #3391: `worker.Run` links Worker's `Run`, never Runner's, and a
/// property read or a string's method links nothing.
#[test]
fn pr3391_method_groups_link_the_method_of_the_receivers_type() {
    let project = Project::new()
        .file("App.csproj", CSPROJ)
        .file("Consumer.cs", METHOD_GROUPS)
        .index();
    let graph = project.graph();
    let mut checks = Checks::new(graph);
    checks.eq(
        "method references",
        method_references(graph, "App::Consumer"),
        [
            "Field -> App::Worker::Run",
            "MethodGroupArgument -> App::Worker::Run",
            "MethodGroupAssignment -> App::Worker::Run",
            "Static -> App::Worker::Tick",
        ]
        .map(String::from)
        .to_vec(),
    );
    checks.finish();
}

/// A method group is a method of the type its receiver is declared with or
/// names, or nothing, though the project declares a method of its name: a
/// keyword-typed receiver's (`s.Trim` beside a project `Trim`), an untyped
/// receiver's (`runner.Run`, which names the `Runner` it is no declaration
/// of), and a property read's (`w.Name` beside a project method `Name`).
#[test]
fn pr3391_a_method_group_links_only_through_its_receivers_type() {
    let project = Project::new()
        .file("App.csproj", CSPROJ)
        .file(
            "src/Types.cs",
            "namespace App;\n\npublic class Worker\n{\n    public string Name { get; set; } = \"\";\n    public void Run() { }\n}\n\npublic class Runner\n{\n    public void Run() { }\n    public string Trim() => \"\";\n    public string Name() => \"\";\n}\n",
        )
        .file(
            "src/Consumer.cs",
            "using System;\n\nnamespace App.C;\n\npublic class Consumer\n{\n    public void Keyword(string s) { Func<string> f = s.Trim; }\n    public void Untyped() { Action a = runner.Run; }\n    public string Property(App.Worker w) { var name = w.Name; return name; }\n}\n",
        )
        .index();
    let graph = project.graph();
    let mut checks = Checks::new(graph);
    checks.eq(
        "method references",
        method_references(graph, "App.C::Consumer"),
        Vec::new(),
    );
    checks.finish();
}

const CALL_RESULT_MAIL: &str = "namespace App;\n\npublic interface IMailer\n{\n    void Send(string to);\n}\n\npublic class Mailer : IMailer\n{\n    public void Send(string to) { }\n}\n\npublic class Queue\n{\n    public void Send(string to) { }\n}\n\npublic static class Factory\n{\n    public static Mailer Create() => new Mailer();\n}\n\npublic class Other\n{\n    public Queue GetMailer() => new Queue();\n}\n";
const CALL_RESULT_CONSUMER: &str = "using static App.Factory;\n\nnamespace App;\n\npublic class BaseConsumer\n{\n    protected Mailer Make() => new Mailer();\n}\n\npublic class Consumer : BaseConsumer\n{\n    private readonly Mailer _mailer = new Mailer();\n\n    private Mailer GetMailer() => _mailer;\n\n    private IMailer Pick() => _mailer;\n\n    private T Get<T>() where T : new() => new T();\n\n    public void Chained() { GetMailer().Send(\"c\"); }\n\n    public void ThisChained() { this.GetMailer().Send(\"d\"); }\n\n    public void Inherited() { Make().Send(\"e\"); }\n\n    public void BaseChained() { base.Make().Send(\"f\"); }\n\n    public void StaticUsing() { Create().Send(\"g\"); }\n\n    public void Interface() { Pick().Send(\"h\"); }\n\n    public void Generic() { Get<Mailer>().Send(\"j\"); }\n}\n\npublic class Unrelated\n{\n    public void Elsewhere() { GetMailer().Send(\"k\"); }\n}\n";

/// Upstream #3388: `GetMailer().Send(…)` and its kin link the returned
/// type's `Send`; a generic method's type parameter, or a method of a type
/// the call is not in, links nothing.
#[test]
fn pr3388_calls_on_a_bare_call_link_the_declared_return_types_method() {
    let project = Project::new()
        .file("App.csproj", NULLABLE_CSPROJ)
        .file("Mail.cs", CALL_RESULT_MAIL)
        .file("Consumer.cs", CALL_RESULT_CONSUMER)
        .index();
    let graph = project.graph();
    let mut checks = Checks::new(graph);
    let sends = edges_into(graph, "calls", "Mail.cs", "Send", "Consumer.cs");
    checks.eq(
        "calls into Send",
        sends.clone(),
        [
            "BaseChained -> App::Mailer::Send",
            "Chained -> App::Mailer::Send",
            "Inherited -> App::Mailer::Send",
            "Interface -> App::IMailer::Send",
            "StaticUsing -> App::Mailer::Send",
            "ThisChained -> App::Mailer::Send",
        ]
        .map(String::from)
        .to_vec(),
    );
    checks.eq(
        "nothing for Generic or Elsewhere",
        sends
            .iter()
            .filter(|edge| edge.starts_with("Generic ") || edge.starts_with("Elsewhere "))
            .cloned()
            .collect::<Vec<_>>(),
        Vec::new(),
    );
    checks.finish();
}

/// A bare call whose methods in reach declare different return types (the
/// caller's own `GetMailer` hides its base's, which returns a `Queue`), or
/// a keyword type (`string Label()`), types nothing: no `Send` and no
/// project `Trim` is called on it.
#[test]
fn pr3388_a_bare_call_whose_methods_disagree_types_nothing() {
    let project = Project::new()
        .file("App.csproj", NULLABLE_CSPROJ)
        .file(
            "Mail.cs",
            "namespace App;\n\npublic class Mailer\n{\n    public void Send(string to) { }\n}\n\npublic class Queue\n{\n    public void Send(string to) { }\n}\n\npublic class Text\n{\n    public void Trim() { }\n}\n",
        )
        .file(
            "Base.cs",
            "namespace App;\n\npublic class BaseConsumer\n{\n    protected Queue GetMailer() => new Queue();\n}\n",
        )
        .file(
            "Mixed.cs",
            "namespace App;\n\npublic class Mixed : BaseConsumer\n{\n    private new Mailer GetMailer() => new Mailer();\n\n    private string Label() => \"\";\n\n    public void Differing() { GetMailer().Send(\"a\"); }\n\n    public void ThisDiffering() { this.GetMailer().Send(\"b\"); }\n\n    public void Keyword() { Label().Trim(); }\n}\n",
        )
        .index();
    let graph = project.graph();
    let mut checks = Checks::new(graph);
    checks.eq(
        "calls into Send",
        edges_into(graph, "calls", "Mail.cs", "Send", "Mixed.cs"),
        Vec::new(),
    );
    checks.eq(
        "calls into Trim",
        edges_into(graph, "calls", "Mail.cs", "Trim", "Mixed.cs"),
        Vec::new(),
    );
    checks.finish();
}

/// C# looks a member up from the type it starts at outward and takes the
/// nearest type declaring it, wherever the declarations sit in the file:
/// `base.Append()` in `Leaf` calls `Middle`'s override, not `Root`'s
/// virtual it overrides, declared nearer the call, and an interface the
/// class also lists (`IAppend`) is no `base`; `this.Append()` in a type
/// that does not declare it calls its nearest base's, and `this.` in an
/// inner type never names an outer type's method.
#[test]
fn g28_this_and_base_calls_take_the_nearest_declaring_type() {
    let project = Project::new()
        .file(
            "src/Nodes.cs",
            "namespace Tree\n{\n    public class Middle : Root\n    {\n        public override void Append() {}\n    }\n\n    public class Root\n    {\n        public virtual void Append() {}\n    }\n\n    public class Leaf : Middle\n    {\n        public override void Append() { base.Append(); }\n    }\n\n    public interface IAppend\n    {\n        void Append();\n    }\n\n    public class Doc : Middle, IAppend\n    {\n        public override void Append() { base.Append(); }\n    }\n\n    public class Walker : Middle\n    {\n        public void Go() { this.Append(); }\n\n        public void Help() {}\n\n        public class Step\n        {\n            public void Run() { this.Help(); }\n        }\n    }\n}\n",
        )
        .index();
    let graph = project.graph();
    let mut checks = Checks::new(graph);
    checks.eq(
        "base.Append() in Leaf",
        targets(graph, "Tree::Leaf::Append", "calls"),
        vec!["Tree::Middle::Append".to_string()],
    );
    checks.eq(
        "base.Append() in Doc",
        targets(graph, "Tree::Doc::Append", "calls"),
        vec!["Tree::Middle::Append".to_string()],
    );
    checks.eq(
        "this.Append() in Walker",
        targets(graph, "Tree::Walker::Go", "calls"),
        vec!["Tree::Middle::Append".to_string()],
    );
    checks.eq(
        "this.Help() in the inner Step",
        targets(graph, "Tree::Walker::Step::Run", "calls"),
        Vec::new(),
    );
    checks.finish();
}

/// A member a type declares as a property or field hides the methods of
/// that name its bases declare, so reading it (`v.Value`, `Item` hiding
/// `Token`'s `Value(key)` method) is no method group of theirs.
#[test]
fn pr3391_a_property_hiding_a_base_method_is_no_method_group() {
    let project = Project::new()
        .file("App.csproj", CSPROJ)
        .file(
            "src/Consumer.cs",
            "namespace App;\n\npublic class Token\n{\n    public string Value(object key) => \"\";\n    public void Run() { }\n}\n\npublic class Item : Token\n{\n    public new object Value { get; set; } = 1;\n    public object Runner { get; set; } = 1;\n}\n\npublic class Consumer\n{\n    public object Read(Item v) { var value = v.Value; return value; }\n    public object Group(Item v) { System.Action run = v.Run; return run; }\n}\n",
        )
        .index();
    let graph = project.graph();
    let mut checks = Checks::new(graph);
    checks.eq(
        "method references",
        method_references(graph, "App::Consumer"),
        vec!["Group -> App::Token::Run".to_string()],
    );
    checks.finish();
}

/// C# member lookup takes the nearest type declaring the name, whatever it
/// declares it as: a method a type declares hides the property of that
/// name its base declares (`w.Run2` is `Worker`'s own method group), and a
/// field, a constant or an event nearer the receiver hides its bases'
/// methods of the name (`l.Ping`, `l.Note`, `l.Fire`), though a base below
/// the receiver's type hides nothing (`m.Fire` on `Middle`).
#[test]
fn pr3391_the_nearest_declaring_type_decides_a_method_group() {
    let project = Project::new()
        .file("App.csproj", CSPROJ)
        .file(
            "src/Lookup.cs",
            "namespace App;\n\npublic class Root\n{\n    public void Ping() { }\n    public void Fire() { }\n    public void Note() { }\n}\n\npublic class Middle : Root\n{\n    public new int Ping = 1;\n    public new const int Note = 2;\n}\n\npublic class Leaf : Middle\n{\n    public new event System.Action Fire;\n}\n\npublic class Named\n{\n    public string Run2 { get; set; } = \"\";\n}\n\npublic class Worker : Named\n{\n    public new void Run2() { }\n}\n\npublic class Consumer\n{\n    public object Own(Worker w) { System.Action a = w.Run2; return a; }\n    public object Field(Leaf l) { System.Action a = l.Ping; return a; }\n    public object Event(Leaf l) { System.Action a = l.Fire; return a; }\n    public object Constant(Leaf l) { System.Action a = l.Note; return a; }\n    public object Below(Middle m) { System.Action a = m.Fire; return a; }\n}\n",
        )
        .index();
    let graph = project.graph();
    let mut checks = Checks::new(graph);
    checks.eq(
        "method references",
        method_references(graph, "App::Consumer"),
        ["Below -> App::Root::Fire", "Own -> App::Worker::Run2"]
            .map(String::from)
            .to_vec(),
    );
    checks.finish();
}

/// G28: in an interface's default method, `this.` is the interface, so
/// `this.Thing()` calls the interface's own `Thing`, as the bare `Thing()`
/// does.
#[test]
fn g28_this_in_an_interface_default_method_calls_its_own_method() {
    let project = Project::new()
        .file("App.csproj", CSPROJ)
        .file(
            "src/IThing.cs",
            "namespace App;\n\npublic interface IThing\n{\n    void Thing();\n\n    void Twice() { this.Thing(); }\n\n    void Once() { Thing(); }\n}\n",
        )
        .index();
    let graph = project.graph();
    let mut checks = Checks::new(graph);
    checks.eq(
        "this.Thing() in Twice",
        targets(graph, "App::IThing::Twice", "calls"),
        vec!["App::IThing::Thing".to_string()],
    );
    checks.eq(
        "Thing() in Once",
        targets(graph, "App::IThing::Once", "calls"),
        vec!["App::IThing::Thing".to_string()],
    );
    checks.finish();
}

/// G28: the nearest type declaring `M` counts its override of `M`, the
/// method a call through `this.` or `base.` runs, so `this.M()` and
/// `base.M()` call what the bare `M()` calls: `B5`'s override of `T`,
/// `P6`'s override of `object`'s `ToString`, `C2`'s override two levels
/// up, `B3`'s sealed override and `B7`'s override of an abstract `V`. Each
/// is the one overload of its name on the declaring type and its bases, so
/// it is linked as the one candidate it is.
#[test]
fn g28_this_and_base_calls_take_an_override_as_the_bare_call_does() {
    let project = Project::new()
        .file("App.csproj", CSPROJ)
        .file(
            "src/Overrides.cs",
            "namespace Ov;\n\npublic class A5\n{\n    public virtual void T() { }\n}\n\npublic class B5 : A5\n{\n    public override void T() { }\n\n    public void ViaThis() { this.T(); }\n\n    public void Bare() { T(); }\n}\n\npublic class P6\n{\n    public override string ToString() => \"\";\n\n    public string ViaThis() { return this.ToString(); }\n\n    public string Bare() { return ToString(); }\n}\n\npublic class A2\n{\n    public virtual void N() { }\n}\n\npublic class B2 : A2\n{\n}\n\npublic class C2 : B2\n{\n    public override void N() { }\n}\n\npublic class D2 : C2\n{\n    public void ViaBase() { base.N(); }\n\n    public void ViaThis() { this.N(); }\n\n    public void Bare() { N(); }\n}\n\npublic class A3\n{\n    public virtual void S() { }\n}\n\npublic class B3 : A3\n{\n    public sealed override void S() { }\n}\n\npublic class C3 : B3\n{\n    public void ViaBase() { base.S(); }\n\n    public void Bare() { S(); }\n}\n\npublic abstract class A7\n{\n    public abstract void V();\n}\n\npublic class B7 : A7\n{\n    public override void V() { }\n}\n\npublic class C7 : B7\n{\n    public void ViaBase() { base.V(); }\n\n    public void ViaThis() { this.V(); }\n\n    public void Bare() { V(); }\n}\n",
        )
        .index();
    let graph = project.graph();
    let mut checks = Checks::new(graph);
    for (written, bare, want) in [
        ("Ov::B5::ViaThis", "Ov::B5::Bare", "Ov::B5::T"),
        ("Ov::P6::ViaThis", "Ov::P6::Bare", "Ov::P6::ToString"),
        ("Ov::D2::ViaBase", "Ov::D2::Bare", "Ov::C2::N"),
        ("Ov::D2::ViaThis", "Ov::D2::Bare", "Ov::C2::N"),
        ("Ov::C3::ViaBase", "Ov::C3::Bare", "Ov::B3::S"),
        ("Ov::C7::ViaBase", "Ov::C7::Bare", "Ov::B7::V"),
        ("Ov::C7::ViaThis", "Ov::C7::Bare", "Ov::B7::V"),
    ] {
        checks.eq(
            &format!("{written} calls what {bare} calls"),
            targets(graph, written, "calls"),
            targets(graph, bare, "calls"),
        );
        checks.eq(
            &format!("{written} links"),
            links(graph, written, "calls"),
            vec![format!("{want} (exact-match 0.9)")],
        );
    }
    checks.finish();
}

/// G28: when the name has more than one overload on the declaring type and
/// its bases (`A1`'s `M(int)` and `M(string)` past `B1`'s override of
/// `M(int)`), or no overload of the declaring type takes the call's
/// argument count (`base.W(1, 2)`), the overload and its confidence are the
/// exact-name ranking's among the declaring type's methods: the one method
/// left is no proof of the overload, so it is not linked as a lone
/// candidate, nor scored as the one candidate of the call's own file and
/// type (`this.M("s")` in `B1`), since its bases' overloads are candidates
/// too.
#[test]
fn g28_several_overloads_leave_the_overload_to_the_exact_name_ranking() {
    let project = Project::new()
        .file("App.csproj", CSPROJ)
        .file(
            "src/Overloads.cs",
            "namespace Ol;\n\npublic class A1\n{\n    public virtual void M(int i) { }\n\n    public virtual void M(string s) { }\n}\n\npublic class B1 : A1\n{\n    public override void M(int i) { }\n\n    public void Own() { this.M(\"s\"); }\n}\n\npublic class C1 : B1\n{\n    public void ViaBase() { base.M(\"s\"); }\n\n    public void ViaThis() { this.M(\"s\"); }\n}\n\npublic class A8\n{\n    public virtual void W(int i) { }\n}\n\npublic class B8 : A8\n{\n    public override void W(int i) { }\n}\n\npublic class C8 : B8\n{\n    public void One() { base.W(1); }\n\n    public void Two() { base.W(1, 2); }\n}\n",
        )
        .index();
    let graph = project.graph();
    let mut checks = Checks::new(graph);
    for (caller, want) in [
        ("Ol::C1::ViaBase", "Ol::B1::M (exact-match 0.4)"),
        ("Ol::C1::ViaThis", "Ol::B1::M (exact-match 0.4)"),
        ("Ol::B1::Own", "Ol::B1::M (exact-match 0.4)"),
        ("Ol::C8::One", "Ol::B8::W (exact-match 0.9)"),
        ("Ol::C8::Two", "Ol::B8::W (exact-match 0.4)"),
    ] {
        checks.eq(
            caller,
            links(graph, caller, "calls"),
            vec![want.to_string()],
        );
    }
    checks.finish();
}

/// G28: a `this.` or `base.` call whose overload is in doubt is scored
/// among the overloads of the declaring type and its bases wherever they
/// are declared, never as the one candidate its own file settles: with
/// `A1x`'s `M(int)` and `M(string)` in another file than `B1x`'s override
/// of `M(int)`, `this.M("s")` in `B1x` itself; with `WBase`'s `W(int)` in
/// another file, `this.W(1, 2)` in `W2`, whose one `W` overrides it and
/// takes one argument; and `this.L(1, 2)` in `Lone`, whose one `L` takes
/// one argument and has no base.
#[test]
fn g28_overloads_in_doubt_in_other_files_leave_no_same_file_pick() {
    let project = Project::new()
        .file("App.csproj", CSPROJ)
        .file(
            "src/A1x.cs",
            "namespace Ox;\n\npublic class A1x\n{\n    public virtual void M(int i) { }\n\n    public virtual void M(string s) { }\n}\n\npublic class WBase\n{\n    public virtual void W(int i) { }\n}\n",
        )
        .file(
            "src/B1x.cs",
            "namespace Ox;\n\npublic class B1x : A1x\n{\n    public override void M(int i) { }\n\n    public void Own() { this.M(\"s\"); }\n}\n\npublic class C1x : B1x\n{\n    public void ViaThis() { this.M(\"s\"); }\n\n    public void ViaBase() { base.M(\"s\"); }\n}\n",
        )
        .file(
            "src/W2.cs",
            "namespace Ox;\n\npublic class W2 : WBase\n{\n    public override void W(int i) { }\n\n    public void One() { this.W(1); }\n\n    public void Two() { this.W(1, 2); }\n}\n\npublic class Lone\n{\n    public void L(int i) { }\n\n    public void Two() { this.L(1, 2); }\n}\n",
        )
        .index();
    let graph = project.graph();
    let mut checks = Checks::new(graph);
    for (caller, want) in [
        ("Ox::B1x::Own", "Ox::B1x::M (exact-match 0.4)"),
        ("Ox::C1x::ViaThis", "Ox::B1x::M (exact-match 0.4)"),
        ("Ox::C1x::ViaBase", "Ox::B1x::M (exact-match 0.4)"),
        ("Ox::W2::One", "Ox::W2::W (exact-match 0.9)"),
        ("Ox::W2::Two", "Ox::W2::W (exact-match 0.4)"),
        ("Ox::Lone::Two", "Ox::Lone::L (exact-match 0.4)"),
    ] {
        checks.eq(
            caller,
            links(graph, caller, "calls"),
            vec![want.to_string()],
        );
    }
    checks.finish();
}

/// An event hides its bases' methods of its name from a method group
/// wherever its declaration starts on its line: after another member
/// (`B`), inside a type body written on one line (`P`), and as a C# 14
/// `partial` event (`Run`).
#[test]
fn pr3391_an_event_after_another_member_on_its_line_hides_a_base_method() {
    let project = Project::new()
        .file("App.csproj", CSPROJ)
        .file(
            "src/Events.cs",
            "namespace App;\n\npublic class Base\n{\n    public void A() { }\n    public void B() { }\n    public void P() { }\n    public void Run() { }\n}\n\npublic class Two : Base\n{\n    public new event System.Action A; public new event System.Action B;\n}\n\npublic class One : Base { public new event System.Action P; }\n\npublic partial class Part : Base\n{\n    public new partial event System.Action Run;\n}\n\npublic partial class Part\n{\n    public new partial event System.Action Run { add { } remove { } }\n}\n\npublic class Consumer\n{\n    public object First(Two t) { System.Action a = t.A; return a; }\n    public object Second(Two t) { System.Action a = t.B; return a; }\n    public object OneLine(One o) { System.Action a = o.P; return a; }\n    public object Partial(Part p) { System.Action a = p.Run; return a; }\n}\n",
        )
        .index();
    let graph = project.graph();
    let mut checks = Checks::new(graph);
    checks.eq(
        "method references",
        method_references(graph, "App::Consumer"),
        Vec::new(),
    );
    checks.finish();
}

/// C# member lookup on a class reads the class and its base classes: an
/// explicit interface implementation (`int IA.Level`, `void IFoo.Value()`)
/// is no member of the class by its name, and an interface the class
/// lists is no base whose members hide (`IP`'s default property `Run`).
/// Of namesake types in two namespaces, the one the file sees is the
/// receiver's.
#[test]
fn pr3391_a_class_method_group_reads_the_class_and_its_base_classes() {
    let project = Project::new()
        .file("App.csproj", CSPROJ)
        .file(
            "src/Lookup.cs",
            "namespace App;\n\npublic interface IA\n{\n    int Level { get; }\n}\n\npublic class Ex : IA\n{\n    int IA.Level => 1;\n    public int Level() => 2;\n}\n\npublic interface IFoo\n{\n    void Value();\n}\n\npublic class BB\n{\n    public int Value { get; set; }\n}\n\npublic class Cx : BB, IFoo\n{\n    void IFoo.Value() { }\n}\n\npublic interface IP\n{\n    int Run => 1;\n}\n\npublic class Base\n{\n    public void Run() { }\n}\n\npublic class Cl : Base, IP\n{\n}\n\npublic class Consumer\n{\n    public object Explicit(Ex ex) { System.Func<int> f = ex.Level; return f; }\n    public object Hidden(Cx c) { System.Action a = c.Value; return a; }\n    public object Interface(Cl cl) { System.Action a = cl.Run; return a; }\n}\n",
        )
        .file(
            "src/Namesakes.cs",
            "namespace N1\n{\n    public class Holder\n    {\n        public int Value { get; set; }\n    }\n}\n\nnamespace N2\n{\n    public class Holder\n    {\n        public void Value() { }\n    }\n}\n",
        )
        .file(
            "src/Seen.cs",
            "using N2;\n\nnamespace App;\n\npublic class Seen\n{\n    public object Group(Holder h) { System.Action a = h.Value; return a; }\n}\n",
        )
        .index();
    let graph = project.graph();
    let mut checks = Checks::new(graph);
    checks.eq(
        "method references",
        method_references(graph, "App::Consumer"),
        ["Explicit -> App::Ex::Level", "Interface -> App::Base::Run"]
            .map(String::from)
            .to_vec(),
    );
    checks.eq(
        "the namesake the file sees",
        method_references(graph, "App::Seen"),
        vec!["Group -> N2::Holder::Value".to_string()],
    );
    checks.finish();
}

/// An explicit interface implementation (`void IFoo.Stop()`) is no member
/// of its class by its name: the method group `x.Stop`, the call
/// `x.Stop()` and `this.Stop()` on the class reach the `Stop` its base
/// class declares, also when the interface's name sorts before the base
/// class's (`Late : Zed, IFoo`), and `this.Stop()` in a class declaring
/// both reaches its public `Stop` alone.
#[test]
fn pr3391_an_explicit_interface_implementation_is_no_member_by_its_name() {
    let project = Project::new()
        .file("App.csproj", CSPROJ)
        .file(
            "src/Explicit.cs",
            "namespace Ex;\n\npublic interface IFoo\n{\n    void Stop();\n}\n\npublic class Base\n{\n    public void Stop() { }\n}\n\npublic class Explicit : Base, IFoo\n{\n    void IFoo.Stop() { }\n\n    public void Self() { this.Stop(); }\n}\n\npublic class Both : IFoo\n{\n    void IFoo.Stop() { }\n\n    public void Stop() { }\n\n    public void Self() { this.Stop(); }\n}\n\npublic class Zed\n{\n    public void Stop() { }\n}\n\npublic class Late : Zed, IFoo\n{\n    void IFoo.Stop() { }\n}\n\npublic class LateUser\n{\n    public object Group(Late l) { System.Action a = l.Stop; return a; }\n\n    public void Call(Late l) { l.Stop(); }\n}\n\npublic class User\n{\n    public object Group(Explicit x) { System.Action a = x.Stop; return a; }\n\n    public void Call(Explicit x) { x.Stop(); }\n}\n",
        )
        .index();
    let graph = project.graph();
    let mut checks = Checks::new(graph);
    checks.eq(
        "method references",
        method_references(graph, "Ex::User"),
        vec!["Group -> Ex::Base::Stop".to_string()],
    );
    for caller in ["Ex::User::Call", "Ex::Explicit::Self"] {
        checks.eq(
            caller,
            targets(graph, caller, "calls"),
            vec!["Ex::Base::Stop".to_string()],
        );
    }
    checks.eq(
        "past an explicit Stop the base class's, not the interface's",
        method_references(graph, "Ex::LateUser"),
        vec!["Group -> Ex::Zed::Stop".to_string()],
    );
    checks.eq(
        "a call past an explicit Stop",
        targets(graph, "Ex::LateUser::Call", "calls"),
        vec!["Ex::Zed::Stop".to_string()],
    );
    checks.eq(
        "this.Stop() beside an explicit Stop links the public one alone",
        links(graph, "Ex::Both::Self", "calls"),
        vec!["Ex::Both::Stop (exact-match 0.9)".to_string()],
    );
    checks.finish();
}

/// G28: in an interface's default method, `this.` is the interface, whose
/// base interfaces' members it reaches too: `this.Shared()` calls
/// `IBase`'s `Shared`, as the bare `Shared()` does.
#[test]
fn g28_this_in_an_interface_default_method_reaches_its_base_interfaces() {
    let project = Project::new()
        .file("App.csproj", CSPROJ)
        .file(
            "src/IThing.cs",
            "namespace App;\n\npublic interface IBase\n{\n    void Shared();\n}\n\npublic interface IThing : IBase\n{\n    void Def() { this.Shared(); }\n\n    void Bare() { Shared(); }\n}\n",
        )
        .index();
    let graph = project.graph();
    let mut checks = Checks::new(graph);
    checks.eq(
        "this.Shared() in Def",
        targets(graph, "App::IThing::Def", "calls"),
        vec!["App::IBase::Shared".to_string()],
    );
    checks.eq(
        "Shared() in Bare",
        targets(graph, "App::IThing::Bare", "calls"),
        vec!["App::IBase::Shared".to_string()],
    );
    checks.finish();
}
