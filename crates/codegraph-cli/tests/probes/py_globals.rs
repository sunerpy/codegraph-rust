//! Python module-level assignments and the calls made through module-level
//! instances.
//!
//! What a module-level assignment's right-hand side calls, builds and passes
//! is the assigned name's (upstream `extraction.test.ts` "walks a
//! module-level assignment initializer scoped to the name (#693 for
//! Python)", `9181dd1e`): `handler = make_handler()` calls `make_handler`
//! from the variable `handler`, not from the file. A call through a
//! module-level instance of the same file, `_svc.delete(obj)` after `_svc =
//! SceneService()`, reaches the method its class has or inherits (upstream
//! `python-module-global-receiver-call.test.ts`, `e4856506` #2608). Each
//! upstream case is a project of its own here, as it is upstream: a class
//! hierarchy is walked by name, so two cases' namesake classes in one tree
//! would answer for each other.
//!
//! Where upstream falls back to name matching (the member is an attribute, a
//! property, or one of two candidate classes lacks it), the port's receiver
//! words decide instead (KNOWN_DIFFS "Receiver words", KEEP-RUST): those
//! probes assert only that neither the class nor its getter is taken.

use super::support::{Graph, Project};

/// `<qualified name>@<file>` of every `calls` edge out of `node`, and
/// `instantiates <qualified name>@<file>` of every `instantiates` one,
/// sorted (upstream `calls`).
fn outgoing(graph: &Graph, node: &str) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| {
            edge.source == node && matches!(edge.kind.as_str(), "calls" | "instantiates")
        })
        .filter_map(|edge| {
            let target = graph.node(&edge.target)?;
            let prefix = if edge.kind == "calls" {
                String::new()
            } else {
                format!("{} ", edge.kind)
            };
            Some(format!(
                "{prefix}{}@{}",
                target.qualified_name, target.file_path
            ))
        })
        .collect();
    out.sort();
    out
}

/// The id of the one node of `kind` named `name`.
#[track_caller]
fn id_of(graph: &Graph, kind: &str, name: &str) -> String {
    let found = graph.nodes_named(kind, name);
    assert_eq!(found.len(), 1, "{kind} {name}\n{}", graph.report());
    found[0].id.clone()
}

/// Index `files` and return what the function `from` calls and builds
/// (upstream `calls`).
#[track_caller]
fn calls(files: &[(&str, &str)], from: &str) -> Vec<String> {
    let mut project = Project::new();
    for (path, source) in files {
        project = project.file(path, source);
    }
    let project = project.index();
    let graph = project.graph();
    outgoing(graph, &id_of(graph, "function", from))
}

const BASE: &str = "class GenericCRUDService:\n    def delete(self, obj):\n        return obj\n";
const OTHER: &str = "class Unrelated:\n    def delete(self, obj):\n        return None\n\n    def purge(self):\n        return None\n";

fn svc(body: &str) -> String {
    format!(
        "from base import GenericCRUDService\n\n\nclass SceneService(GenericCRUDService):\n    def purge(self):\n        return 1\n\n\n_svc = SceneService()\n\n\n{body}\n"
    )
}

// ----- the assigned name owns its initializer (#693) -----------------------

/// The research probe `x09-module-assignment-call-owner`: a factory call a
/// module makes at import time is the variable's.
#[test]
fn pr693_python_module_assignment_call_is_the_variables() {
    let project = Project::new()
        .file("factory.py", "def make_handler():\n    return 1\n")
        .file(
            "mod.py",
            "from factory import make_handler\n\nhandler = make_handler()\n\n\ndef use():\n    return handler\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        outgoing(graph, &id_of(graph, "variable", "handler")),
        ["make_handler@factory.py"]
    );
    assert_eq!(outgoing(graph, "file:mod.py"), Vec::<String>::new());
}

/// The research probe `x09-variants`: a call, an annotated construction and
/// a same-file call each belong to their variable; a bare call at module
/// level stays the file's; and so does a call on the right of a target that
/// mints no node (a tuple, an attribute, a subscript). A lambda's body is
/// the variable's. A class attribute's call is the class's, and a function
/// body's assignment is the function's.
#[test]
fn pr693_python_module_assignment_variants() {
    let project = Project::new()
        .file(
            "factory.py",
            "def make_handler():\n    return 1\n\n\nclass Registry:\n    pass\n",
        )
        .file(
            "mod.py",
            "from factory import make_handler, Registry\n\n\ndef local_make():\n    return 2\n\n\nhandler = make_handler()\nregistry: Registry = Registry()\nlocal = local_make()\nmake_handler()\nlazy = lambda: local_make()\nfirst, second = local_make(), make_handler()\nregistry.extra = local_make()\n\n\nclass Holder:\n    ATTR = local_make()\n\n\ndef use():\n    inner = local_make()\n    return inner\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        outgoing(graph, &id_of(graph, "variable", "handler")),
        ["make_handler@factory.py"]
    );
    assert_eq!(
        outgoing(graph, &id_of(graph, "variable", "registry")),
        ["instantiates Registry@factory.py"]
    );
    assert_eq!(
        outgoing(graph, &id_of(graph, "variable", "local")),
        ["local_make@mod.py"]
    );
    assert_eq!(
        outgoing(graph, &id_of(graph, "variable", "lazy")),
        ["local_make@mod.py"]
    );
    assert_eq!(
        outgoing(graph, "file:mod.py"),
        [
            "local_make@mod.py",
            "local_make@mod.py",
            "make_handler@factory.py",
            "make_handler@factory.py"
        ]
    );
    assert!(graph.nodes_named("variable", "first").is_empty());
    assert!(graph.nodes_named("variable", "inner").is_empty());
    assert_eq!(
        outgoing(graph, &id_of(graph, "class", "Holder")),
        ["local_make@mod.py"]
    );
    assert_eq!(
        outgoing(graph, &id_of(graph, "function", "use")),
        ["local_make@mod.py"]
    );
}

/// A module-level value whose comprehension or lambda binds a name the
/// module also binds (`svc = A()`) reads its own: `[svc.run() for svc in
/// items]`, the same over several lines, and `lambda svc: svc.run()` call
/// no `A::run`, while a value reading the module's `svc` does.
#[test]
fn pr693_python_module_comprehension_and_lambda_read_their_own_names() {
    let project = Project::new()
        .file(
            "svc.py",
            "class A:\n    def run(self):\n        return 1\n\n\nsvc = A()\nitems = []\nRESULTS = [svc.run() for svc in items]\nLATER = [\n    svc.run()\n    for svc in items\n]\nhandler = lambda svc: svc.run()\nfirst = svc.run()\n",
        )
        .file("other.py", "class Z:\n    def run(self):\n        return 2\n")
        .index();
    let graph = project.graph();
    for name in ["RESULTS", "LATER", "handler"] {
        let out = outgoing(graph, &id_of(graph, "variable", name));
        assert!(
            !out.contains(&"A::run@svc.py".to_string()),
            "{name}: {out:?}"
        );
    }
    assert_eq!(
        outgoing(graph, &id_of(graph, "variable", "first")),
        ["A::run@svc.py"]
    );
}

/// In a class body too, a comprehension's target or a lambda's parameter
/// is a name of its own: a module-level binding of the name above does not
/// type it, through the module's instance or otherwise. A plain read of the
/// global in a class body is the instance's.
#[test]
fn pr2608_python_class_body_comprehension_and_lambda_read_their_own_names() {
    let project = Project::new()
        .file(
            "svc.py",
            "class A:\n    def run(self):\n        return 1\n\n\nsvc = A()\nitems = []\n\n\nclass K:\n    R = [svc.run() for svc in items]\n\n\nclass L:\n    h = lambda svc: svc.run()\n\n\nclass M:\n    first = svc.run()\n",
        )
        .file("other.py", "class Z:\n    def run(self):\n        return 2\n")
        .index();
    let graph = project.graph();
    for name in ["K", "L"] {
        let out = outgoing(graph, &id_of(graph, "class", name));
        assert!(
            !out.contains(&"A::run@svc.py".to_string()),
            "{name}: {out:?}"
        );
    }
    assert!(
        outgoing(graph, &id_of(graph, "class", "M")).contains(&"A::run@svc.py".to_string()),
        "{}",
        graph.report()
    );
}

/// An assignment expression in a comprehension (`if (svc := B())`) binds
/// the name in the statement as its target does: the module's instance of
/// the name above does not type the call, at module level or in a class
/// body.
#[test]
fn pr693_python_comprehension_walrus_reads_its_own_name() {
    let project = Project::new()
        .file(
            "svc.py",
            "class A:\n    def run(self):\n        return 1\n\n\nclass B:\n    def run(self):\n        return 2\n\n\nsvc = A()\nR = [svc.run() for _ in [0] if (svc := B())]\n\n\nclass K:\n    R = [svc.run() for _ in [0] if (svc := B())]\n",
        )
        .file("other.py", "class Z:\n    def run(self):\n        return 3\n")
        .index();
    let graph = project.graph();
    for (kind, name) in [("variable", "R"), ("class", "K")] {
        let out = outgoing(graph, &id_of(graph, kind, name));
        assert!(
            !out.contains(&"A::run@svc.py".to_string()),
            "{name}: {out:?}"
        );
    }
}

// ----- a call through a module-level instance (#2608) ----------------------

/// Upstream "reaches an inherited method": the base's method, though another
/// class has one of the name.
#[test]
fn pr2608_python_global_call_reaches_an_inherited_method() {
    let svc = svc("def use(obj):\n    _svc.delete(obj)");
    assert_eq!(
        calls(
            &[("base.py", BASE), ("other.py", OTHER), ("svc.py", &svc)],
            "use"
        ),
        ["GenericCRUDService::delete@base.py"]
    );
}

/// Upstream "reaches the class's own method".
#[test]
fn pr2608_python_global_call_reaches_the_classs_own_method() {
    let svc = svc("def use():\n    _svc.purge()");
    assert_eq!(
        calls(
            &[("base.py", BASE), ("other.py", OTHER), ("svc.py", &svc)],
            "use"
        ),
        ["SceneService::purge@svc.py"]
    );
}

/// Upstream "does not use the global where a local of the same name shadows
/// it": a parameter named like the global.
#[test]
fn pr2608_python_global_call_is_shadowed_by_a_parameter() {
    let svc = svc("def use(_svc):\n    _svc.purge()");
    let out = calls(
        &[("base.py", BASE), ("other.py", OTHER), ("svc.py", &svc)],
        "use",
    );
    assert!(
        !out.contains(&"SceneService::purge@svc.py".to_string()),
        "{out:?}"
    );
}

/// Upstream "falls back to name matching, never the class or its getter":
/// where the global's class has the member as an instance attribute, a class
/// attribute or a property, gets it from a base outside the project, or is
/// one of two classes the global may hold, the global types nothing. Upstream
/// then links the project's one other `handler` by name; the port's receiver
/// words take none (KEEP-RUST). Either way neither the class nor its getter
/// is the call's.
#[test]
fn pr2608_python_global_call_never_takes_the_class_or_its_getter() {
    const OTHER_HANDLER: &str = "class Unrelated:\n    def handler(self):\n        return None\n";
    for (label, code, own) in [
        (
            "an instance attribute",
            "class SceneService:\n    def __init__(self, h):\n        self.handler = h\n\n\n_svc = SceneService(print)\n\n\ndef use():\n    _svc.handler()\n",
            "SceneService",
        ),
        (
            "a class attribute",
            "class SceneService:\n    handler = None\n\n\n_svc = SceneService()\n\n\ndef use():\n    _svc.handler()\n",
            "SceneService",
        ),
        (
            "a property",
            "class SceneService:\n    @property\n    def handler(self):\n        return len\n\n\n_svc = SceneService()\n\n\ndef use():\n    _svc.handler()\n",
            "SceneService",
        ),
        (
            "a base class from outside the project",
            "from thirdparty import Session\n\n\nclass SceneService(Session):\n    pass\n\n\n_svc = SceneService()\n\n\ndef use():\n    _svc.handler()\n",
            "SceneService",
        ),
        (
            "one of two candidate classes lacking it",
            "class A:\n    def handler(self):\n        return 1\n\n\nclass B:\n    pass\n\n\nif X:\n    _svc = A()\nelse:\n    _svc = B()\n\n\ndef use():\n    _svc.handler()\n",
            "A",
        ),
    ] {
        let out = calls(&[("other.py", OTHER_HANDLER), ("svc.py", code)], "use");
        assert!(
            out.iter()
                .all(|target| !target.starts_with(&format!("{own}@"))
                    && !target.starts_with(&format!("{own}::"))),
            "{label}: {out:?}"
        );
    }
}

/// Upstream "lets a nested class shadow the global": a class the calling
/// function declares under the global's name is what the call goes through.
#[test]
fn pr2608_python_global_call_is_shadowed_by_a_nested_class() {
    let code = "class A:\n    def run(self):\n        return 1\n\n\n_svc = A()\n\n\ndef use():\n    class _svc:\n        def run(self):\n            return 2\n\n    _svc.run()\n";
    assert_eq!(
        calls(
            &[
                (
                    "other.py",
                    "class Z:\n    def run(self):\n        return 3\n"
                ),
                ("svc.py", code)
            ],
            "use"
        ),
        ["use::_svc::run@svc.py"]
    );
}

/// Upstream "keeps the name-matched edge through" a multi-line base list, a
/// subscripted base, and a member-like line in another method: the global's
/// class gets `run` from its base, or has it itself though a keyword argument
/// in another method's body spells `run=`.
#[test]
fn pr2608_python_global_call_reaches_a_method_through_a_multiline_base_list() {
    let code = "class Base:\n    def run(self):\n        return 1\n\n\nclass A(\n    Base,\n):\n    pass\n\n\n_svc = A()\n\n\ndef use():\n    _svc.run()\n";
    assert_eq!(calls(&[("svc.py", code)], "use"), ["Base::run@svc.py"]);
}

#[test]
fn pr2608_python_global_call_reaches_a_method_through_a_subscripted_base() {
    let code = "from typing import Generic, TypeVar\n\nT = TypeVar(\"T\")\n\n\nclass Base(Generic[T]):\n    def run(self):\n        return 1\n\n\nclass A(Base[int]):\n    pass\n\n\n_svc = A()\n\n\ndef use():\n    _svc.run()\n";
    assert_eq!(calls(&[("svc.py", code)], "use"), ["Base::run@svc.py"]);
}

#[test]
fn pr2608_python_global_call_reaches_a_method_past_a_member_like_line() {
    let code = "class A:\n    def run(self):\n        return 1\n\n    def other(self):\n        return dict(\n            run=1,\n        )\n\n\n_svc = A()\n\n\ndef use():\n    _svc.run()\n";
    assert_eq!(calls(&[("svc.py", code)], "use"), ["A::run@svc.py"]);
}

/// Upstream "keeps a recursive call through the global": a method calling
/// itself through the module's instance of its class.
#[test]
fn pr2608_python_global_call_keeps_a_recursive_call() {
    let project = Project::new()
        .file(
            "svc.py",
            "class A:\n    def run(self, n):\n        if n:\n            _svc.run(n - 1)\n\n\n_svc = A()\n",
        )
        .file("other.py", "class Z:\n    def run(self, n):\n        return n\n")
        .index();
    let graph = project.graph();
    let run = graph
        .nodes
        .iter()
        .find(|node| node.kind == "method" && node.qualified_name == "A::run")
        .expect("A::run");
    assert_eq!(outgoing(graph, &run.id), ["A::run@svc.py"]);
}

/// Upstream "is not shadowed by a class nested in a helper function": a
/// class declared in another function nested in the caller is that
/// function's, not the caller's.
#[test]
fn pr2608_python_global_call_is_not_shadowed_by_a_helpers_nested_class() {
    let code = "class A:\n    def run(self):\n        return 1\n\n\n_svc = A()\n\n\ndef use():\n    def helper():\n        class _svc:\n            def run(self):\n                return 2\n\n        return _svc\n\n    _svc.run()\n";
    assert_eq!(
        calls(
            &[
                (
                    "other.py",
                    "class Z:\n    def run(self):\n        return 3\n"
                ),
                ("svc.py", code)
            ],
            "use"
        ),
        ["A::run@svc.py"]
    );
}

// ----- the base a class's own file binds -----------------------------------

/// Three modules each declare a `Service` with `other`, a `Child(Service)`,
/// a module instance of it and a function calling `other` through the
/// instance: each call is its own module's `Service::other`, the base the
/// class's own file declares, never a namesake another module declares.
#[test]
fn pr2608_python_global_call_takes_the_base_its_class_file_declares() {
    let modules: Vec<(String, String)> = (0..3)
        .map(|index| {
            (
                format!("m{index}.py"),
                format!(
                    "class Service:\n    def other(self):\n        return {index}\n\n\nclass Child(Service):\n    pass\n\n\nsvc = Child()\n\n\ndef f{index}():\n    svc.other()\n"
                ),
            )
        })
        .collect();
    let mut project = Project::new();
    for (path, source) in &modules {
        project = project.file(path, source);
    }
    let project = project.index();
    let graph = project.graph();
    for index in 0..3 {
        assert_eq!(
            outgoing(graph, &id_of(graph, "function", &format!("f{index}"))),
            [format!("Service::other@m{index}.py")],
            "f{index}"
        );
    }
}

/// A base the class's file imports is the imported module's class, though
/// another module declares a namesake; a base nothing in the class's file
/// binds, while two modules declare its name, types no call through the
/// instance: neither namesake's method is the call's.
#[test]
fn pr2608_python_global_call_takes_the_base_its_class_file_imports() {
    const ABASE: &str = "class Base:\n    def m(self):\n        return 1\n";
    const ZBASE: &str = "class Base:\n    def m(self):\n        return 2\n";
    const SVC: &str = "from child import Child\n\nsvc = Child()\n\n\ndef use():\n    svc.m()\n";
    assert_eq!(
        calls(
            &[
                ("abase.py", ABASE),
                ("zbase.py", ZBASE),
                (
                    "child.py",
                    "from zbase import Base\n\n\nclass Child(Base):\n    pass\n"
                ),
                ("svc.py", SVC),
            ],
            "use"
        ),
        ["Base::m@zbase.py"]
    );
    let out = calls(
        &[
            ("abase.py", ABASE),
            ("zbase.py", ZBASE),
            ("child.py", "class Child(Base):\n    pass\n"),
            ("svc.py", SVC),
        ],
        "use",
    );
    assert!(
        !out.contains(&"Base::m@abase.py".to_string())
            && !out.contains(&"Base::m@zbase.py".to_string()),
        "{out:?}"
    );
}

/// A supertype on the way that sets the member as an attribute (`m = None`
/// on `Mid`, between the instance's class and `Base`) leaves the call
/// through the instance untyped: no edge to `Base::m` above it.
#[test]
fn pr2608_python_global_call_stops_at_an_attribute_a_supertype_sets() {
    let code = "class Base:\n    def m(self):\n        return 1\n\n\nclass Mid(Base):\n    m = None\n\n\nclass A(Mid):\n    pass\n\n\n_svc = A()\n\n\ndef use():\n    _svc.m()\n";
    let out = calls(
        &[
            ("svc.py", code),
            ("other.py", "class Z:\n    def m(self):\n        return 2\n"),
        ],
        "use",
    );
    assert!(!out.contains(&"Base::m@svc.py".to_string()), "{out:?}");
}

/// A global whose first module-level binding sits in a `__main__` block,
/// a factory's value there, and which a function declaring it `global`
/// builds: the bindings outside that block type it, so the call through it
/// reaches the class's method, however the block's value reads.
#[test]
fn pr2608_python_global_call_reads_the_bindings_outside_a_main_block() {
    let code = "class A:\n    def run(self):\n        return 1\n\n\ndef make():\n    return None\n\n\ndef init():\n    global _svc\n    _svc = A()\n\n\ndef use():\n    _svc.run()\n\n\nif __name__ == \"__main__\":\n    _svc = make()\n";
    assert_eq!(
        calls(
            &[
                ("svc.py", code),
                (
                    "other.py",
                    "class Z:\n    def run(self):\n        return 2\n"
                ),
            ],
            "use"
        ),
        ["A::run@svc.py"]
    );
}

/// The nearest supertype declaring the member answers for those above it
/// (`Mid::m` over `Base::m`); two bases declaring different ones leave the
/// call untyped, as which one Python's method order takes is not read.
#[test]
fn pr2608_python_global_call_takes_the_nearest_override_and_no_rival_base() {
    let files = [
        (
            "svc.py",
            "class Base:\n    def m(self):\n        return 1\n\n\nclass Mid(Base):\n    def m(self):\n        return 2\n\n\nclass A(Mid):\n    pass\n\n\nclass Left:\n    def n(self):\n        return 3\n\n\nclass Right:\n    def n(self):\n        return 4\n\n\nclass B(Left, Right):\n    pass\n\n\n_a = A()\n_b = B()\n\n\ndef use():\n    _a.m()\n\n\ndef pick():\n    _b.n()\n",
        ),
        (
            "other.py",
            "class Z:\n    def m(self):\n        return 5\n\n    def n(self):\n        return 6\n",
        ),
    ];
    assert_eq!(calls(&files, "use"), ["Mid::m@svc.py"]);
    let out = calls(&files, "pick");
    assert!(
        !out.contains(&"Left::n@svc.py".to_string())
            && !out.contains(&"Right::n@svc.py".to_string()),
        "{out:?}"
    );
}

/// A base written `module.Name` whose module an import binds outside the
/// project (`from django.db import models`, `class Child(models.Model)`) is
/// a supertype from outside: the call through an instance takes nothing
/// from the project's one class of the name. Where the import binds a
/// project module (`from pkg import models`, `import base`), the dotted base
/// is that module's class, namesakes elsewhere or not.
#[test]
fn pr2608_python_global_call_reads_a_dotted_base_through_its_import() {
    const SVC: &str = "from child import Child\n\nsvc = Child()\n\n\ndef f():\n    svc.save()\n";
    let out = calls(
        &[
            (
                "base.py",
                "class Model:\n    def save(self):\n        return 1\n",
            ),
            (
                "child.py",
                "from django.db import models\n\n\nclass Child(models.Model):\n    pass\n",
            ),
            ("svc.py", SVC),
        ],
        "f",
    );
    assert!(!out.contains(&"Model::save@base.py".to_string()), "{out:?}");
    for others in [
        &[][..],
        &[(
            "zother.py",
            "class Model:\n    def save(self):\n        return 3\n",
        )][..],
    ] {
        let mut files = vec![
            ("pkg/__init__.py", ""),
            (
                "pkg/models.py",
                "class Model:\n    def save(self):\n        return 2\n",
            ),
            (
                "child.py",
                "from pkg import models\n\n\nclass Child(models.Model):\n    pass\n",
            ),
            ("svc.py", SVC),
        ];
        files.extend_from_slice(others);
        assert_eq!(
            calls(&files, "f"),
            ["Model::save@pkg/models.py"],
            "{others:?}"
        );
    }
    assert_eq!(
        calls(
            &[
                (
                    "base.py",
                    "class Model:\n    def save(self):\n        return 1\n"
                ),
                (
                    "child.py",
                    "import base\n\n\nclass Child(base.Model):\n    pass\n"
                ),
                ("svc.py", SVC),
            ],
            "f"
        ),
        ["Model::save@base.py"]
    );
}

/// `import a.b` binds `a`, so a dotted base under that root
/// (`logging.Handler` after `import logging.handlers`, `os.Model` after
/// `import os.path`, `a.b.Handler` after `import a.b.c`) is read through
/// the import like any other: it reaches no project class, and the call
/// through an instance takes nothing from the project's one class of the
/// last name. A dotted base the import's module prefixes
/// (`events.handler.Handler` after `import events.handler`) is still that
/// module's class.
#[test]
fn pr2608_python_global_call_reads_a_dotted_base_under_the_root_a_dotted_import_binds() {
    let instance = |head: &str, class: &str, base: &str, function: &str, call: &str| {
        format!(
            "{head}\n\n\nclass {class}({base}):\n    pass\n\n\n_i = {class}()\n\n\ndef {function}(record):\n    _i.{call}\n"
        )
    };
    let handle = "handle(record)";
    let log = instance(
        "import logging.handlers",
        "AppHandler",
        "logging.Handler",
        "emit",
        handle,
    );
    let model = instance("import os.path", "C5", "os.Model", "store", "save()");
    let deep = instance("import a.b.c", "D", "a.b.Handler", "go", handle);
    let own = instance(
        "import events.handler",
        "Own",
        "events.handler.Handler",
        "relay",
        handle,
    );
    let project = Project::new()
        .file("events/__init__.py", "")
        .file(
            "events/handler.py",
            "class Handler:\n    def handle(self, record):\n        return record\n",
        )
        .file(
            "base.py",
            "class Model:\n    def save(self):\n        return 1\n",
        )
        .file("app/log.py", &log)
        .file("app/model.py", &model)
        .file("app/deep.py", &deep)
        .file("app/own.py", &own)
        .index();
    let graph = project.graph();
    let calls_of = |function: &str| outgoing(graph, &id_of(graph, "function", function));
    assert!(
        calls_of("relay").contains(&"Handler::handle@events/handler.py".to_string()),
        "{:?}",
        calls_of("relay")
    );
    for function in ["emit", "store", "go"] {
        let out = calls_of(function);
        assert!(
            !out.contains(&"Handler::handle@events/handler.py".to_string())
                && !out.contains(&"Model::save@base.py".to_string()),
            "{function}: {out:?}"
        );
    }
}

/// `import a.b as c` binds only `c`, and `from a import b` only `b`: neither
/// binds `a`. A dotted base under `a` (`logging.Handler` after `import
/// logging.handlers as y`, after `import logging.handlers as handlers`,
/// whose import mapping reads like that of `import logging.handlers`, or
/// after `from logging import handlers`) has a root no import of its file
/// binds, so it is read by its last name, as any base under such a root is:
/// the call through an instance takes the project's one `Handler`. Python
/// itself finds `logging` unbound there (`NameError` when the class
/// statement runs); what is pinned is the last-name reading of a root no
/// import binds, not a class Python would reach.
#[test]
fn pr2608_python_global_call_takes_the_namesake_under_a_root_no_import_binds() {
    const HANDLE: &str = "Handler::handle@events/handler.py";
    let heads = [
        "import logging.handlers as y",
        "import logging.handlers as handlers",
        "from logging import handlers",
    ];
    let mut project = Project::new().file("events/__init__.py", "").file(
        "events/handler.py",
        "class Handler:\n    def handle(self, record):\n        return record\n",
    );
    for (at, head) in heads.iter().enumerate() {
        project = project.file(
            &format!("app/m{at}.py"),
            &format!(
                "{head}\n\n\nclass A{at}(logging.Handler):\n    pass\n\n\n_h = A{at}()\n\n\ndef go{at}(record):\n    _h.handle(record)\n"
            ),
        );
    }
    let project = project.index();
    let graph = project.graph();
    let unlinked: Vec<String> = heads
        .iter()
        .enumerate()
        .filter_map(|(at, head)| {
            let out = outgoing(graph, &id_of(graph, "function", &format!("go{at}")));
            (!out.contains(&HANDLE.to_string())).then(|| format!("{head:?}: {out:?}"))
        })
        .collect();
    assert!(unlinked.is_empty(), "{unlinked:#?}");
}

/// `import a.b` binds `a` and no other root, so a dotted base under another
/// root is not read through it. `handlers.Handler` after `import os.path`,
/// `import events.handler` and `handlers = events.handler` is the class of
/// the module `handlers` names, the project's one `Handler`: read by its
/// last name, the base reaches it, and the call through an instance takes
/// its method. A base under a root nothing binds (`compat.Handler` after
/// `import os.path`) is read by its last name as well and takes the same
/// class.
#[test]
fn pr2608_python_global_call_reads_a_dotted_base_outside_the_root_a_dotted_import_binds() {
    const HANDLE: &str = "Handler::handle@events/handler.py";
    let cases = [
        (
            "import os.path\nimport events.handler\n\nhandlers = events.handler",
            "handlers.Handler",
        ),
        ("import os.path", "compat.Handler"),
    ];
    let mut project = Project::new().file("events/__init__.py", "").file(
        "events/handler.py",
        "class Handler:\n    def handle(self, record):\n        return record\n",
    );
    for (at, (head, base)) in cases.iter().enumerate() {
        project = project.file(
            &format!("app/m{at}.py"),
            &format!(
                "{head}\n\n\nclass A{at}({base}):\n    pass\n\n\n_h = A{at}()\n\n\ndef go{at}(record):\n    _h.handle(record)\n"
            ),
        );
    }
    let project = project.index();
    let graph = project.graph();
    let unlinked: Vec<String> = cases
        .iter()
        .enumerate()
        .filter_map(|(at, (head, base))| {
            let out = outgoing(graph, &id_of(graph, "function", &format!("go{at}")));
            (!out.contains(&HANDLE.to_string())).then(|| format!("{head:?} / {base}: {out:?}"))
        })
        .collect();
    assert!(unlinked.is_empty(), "{unlinked:#?}");
}

/// A base whose name (or dotted root) an import binds is read through that
/// import however the import is written: a later module of a comma list, a
/// statement after `;`, an import indented under `try:`, `if` or a `def`,
/// one on a one-line compound statement, a backslash continuation, a
/// from-import after another on the same line. The call through an instance
/// takes nothing from the project's one class of the last name. Which module
/// such an import reaches is not read, so a project class bound only that
/// way gives nothing either (fail closed). An import read as before (a
/// from-import under `try:` or `if`, a parenthesized list, the first module
/// of a comma list) still reaches the project class, and a class of the same
/// file (`Outer.Inner`) is still that class.
#[test]
fn pr2608_python_global_call_takes_no_namesake_for_a_base_any_import_binds() {
    const HANDLE: &str = "Handler::handle@events/handler.py";
    let outside: [(&str, &str); 14] = [
        ("import os, logging.handlers", "logging.Handler"),
        ("import os; import logging.handlers", "logging.Handler"),
        (
            "try:\n    import logging.handlers\nexcept ImportError:\n    pass",
            "logging.Handler",
        ),
        (
            "import sys\nif sys.version_info >= (3, 8):\n    import logging.handlers",
            "logging.Handler",
        ),
        (
            "def setup():\n    import logging.handlers\n    return logging",
            "logging.Handler",
        ),
        ("if True: import logging.handlers", "logging.Handler"),
        ("import os, \\\n    logging.handlers", "logging.Handler"),
        ("import os, compat.log as logging", "logging.Handler"),
        (
            "from os import path; from compat import logging",
            "logging.Handler",
        ),
        (
            "from compat import path, \\\n    logging",
            "logging.Handler",
        ),
        (
            "from logging import Formatter; from logging import Handler",
            "Handler",
        ),
        ("from logging import Formatter, \\\n    Handler", "Handler"),
        ("import os, thirdparty.handler as Handler", "Handler"),
        (
            "if True:\n    import thirdparty.handler as Handler",
            "Handler",
        ),
    ];
    let unread_project: [(&str, &str); 3] = [
        ("import os, events.handler", "events.handler.Handler"),
        (
            "try:\n    import events.handler\nexcept ImportError:\n    pass",
            "events.handler.Handler",
        ),
        (
            "from os import path; from events.handler import Handler",
            "Handler",
        ),
    ];
    let read_project: [(&str, &str); 3] = [
        (
            "try:\n    from events.handler import Handler\nexcept ImportError:\n    pass",
            "Handler",
        ),
        (
            "from events.handler import (\n    handle_all,\n    Handler,\n)",
            "Handler",
        ),
        ("import events.handler, os", "events.handler.Handler"),
    ];
    let module = |head: &str, base: &str, at: usize| {
        format!(
            "{head}\n\n\nclass A{at}({base}):\n    pass\n\n\n_h = A{at}()\n\n\ndef go{at}(record):\n    _h.handle(record)\n"
        )
    };
    let cases: Vec<(&str, &str)> = outside
        .iter()
        .chain(&unread_project)
        .chain(&read_project)
        .copied()
        .collect();
    let mut project = Project::new().file("events/__init__.py", "").file(
        "events/handler.py",
        "def handle_all():\n    return 0\n\n\nclass Handler:\n    def handle(self, record):\n        return record\n",
    );
    for (at, (head, base)) in cases.iter().enumerate() {
        project = project.file(&format!("app/m{at}.py"), &module(head, base, at));
    }
    project = project.file(
        "app/nested.py",
        "import os, sys\n\n\nclass Outer:\n    class Inner:\n        def handle(self, record):\n            return record\n\n\nclass N(Outer.Inner):\n    pass\n\n\n_n = N()\n\n\ndef nested(record):\n    _n.handle(record)\n",
    );
    let project = project.index();
    let graph = project.graph();
    let calls_of = |function: &str| outgoing(graph, &id_of(graph, "function", function));
    let read_from = outside.len() + unread_project.len();
    for (at, (head, base)) in cases.iter().enumerate().skip(read_from) {
        let out = calls_of(&format!("go{at}"));
        assert!(
            out.contains(&HANDLE.to_string()),
            "{head:?} / {base}: {out:?}"
        );
    }
    assert_eq!(calls_of("nested"), ["Outer::Inner::handle@app/nested.py"]);
    let namesakes: Vec<String> = cases
        .iter()
        .enumerate()
        .take(read_from)
        .filter(|(at, _)| calls_of(&format!("go{at}")).contains(&HANDLE.to_string()))
        .map(|(_, (head, base))| format!("{head:?} / {base}"))
        .collect();
    assert!(namesakes.is_empty(), "{namesakes:#?}");
}

// ----- negatives -----------------------------------------------------------

/// The research probe `b62-py-module-instance`, and the global's class
/// imported from another module.
#[test]
fn pr2608_python_global_call_reaches_an_imported_classs_method() {
    let project = Project::new()
        .file(
            "scene.py",
            "class SceneService:\n    def delete(self, obj):\n        return obj\n",
        )
        .file(
            "svc.py",
            "from scene import SceneService\n\n_svc = SceneService()\n\n\ndef remove(obj):\n    _svc.delete(obj)\n",
        )
        .file(
            "other.py",
            "class Other:\n    def delete(self, obj):\n        return None\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        outgoing(graph, &id_of(graph, "function", "remove")),
        ["SceneService::delete@scene.py"]
    );
}

/// A global bound to two classes that both have the method types nothing:
/// neither class's method is the call's.
#[test]
fn pr2608_python_global_bound_to_two_classes_types_no_call() {
    let code = "class A:\n    def run(self):\n        return 1\n\n\nclass B:\n    def run(self):\n        return 2\n\n\nif X:\n    _svc = A()\nelse:\n    _svc = B()\n\n\ndef use():\n    _svc.run()\n";
    let out = calls(&[("svc.py", code)], "use");
    assert!(
        !out.contains(&"A::run@svc.py".to_string()) && !out.contains(&"B::run@svc.py".to_string()),
        "{out:?}"
    );
}

/// A global some binding gives a value other than a constructor call (a
/// factory, `None` later rebound, an annotation over a factory) types no
/// call through it.
#[test]
fn pr2608_python_global_that_is_not_only_constructed_types_no_call() {
    for (label, binding) in [
        ("a factory", "_svc = make()\n"),
        (
            "None, rebound in a function",
            "_svc = None\n\n\ndef init():\n    global _svc\n    _svc = A()\n",
        ),
        ("an annotation over a factory", "_svc: A = make()\n"),
    ] {
        let code = format!(
            "class A:\n    def run(self):\n        return 1\n\n\ndef make():\n    return A()\n\n\n{binding}\n\ndef use():\n    _svc.run()\n"
        );
        let out = calls(&[("svc.py", &code)], "use");
        assert!(
            !out.contains(&"A::run@svc.py".to_string()),
            "{label}: {out:?}"
        );
    }
}

/// A local the caller assigns, a loop variable and a `with … as` target
/// named like the global are the caller's own.
#[test]
fn pr2608_python_global_call_is_shadowed_by_a_local_binding() {
    for (label, body) in [
        (
            "an assignment",
            "def use():\n    _svc = make()\n    _svc.run()\n",
        ),
        (
            "a loop",
            "def use(items):\n    for _svc in items:\n        _svc.run()\n",
        ),
        (
            "a with target",
            "def use(ctx):\n    with ctx as _svc:\n        _svc.run()\n",
        ),
    ] {
        let code = format!(
            "class A:\n    def run(self):\n        return 1\n\n\ndef make():\n    return None\n\n\n_svc = A()\n\n\n{body}"
        );
        let out = calls(&[("svc.py", &code)], "use");
        assert!(
            !out.contains(&"A::run@svc.py".to_string()),
            "{label}: {out:?}"
        );
    }
}

// ----- budgets ---------------------------------------------------------------

/// A module holding `globals` module-level instances of `A`, `g0` to
/// `g<globals - 1>`, and a function calling through the first.
fn many_instances(globals: usize) -> String {
    let mut code = String::from("class A:\n    def run(self):\n        return 1\n\n\n");
    for index in 0..globals {
        code.push_str(&format!("g{index} = A()\n"));
    }
    code.push_str("\n\ndef use():\n    g0.run()\n");
    code
}

/// Each module-level instance is read across its whole module once a pass,
/// so a module of 64 constructed globals types calls through them and one
/// of 65 types none: its calls are left to the strategies after this one, as
/// before.
#[test]
fn pr2608_python_global_calls_stop_past_64_constructed_globals_in_a_module() {
    assert_eq!(
        calls(&[("svc.py", &many_instances(64))], "use"),
        ["A::run@svc.py"]
    );
    assert_eq!(
        calls(&[("svc.py", &many_instances(65))], "use"),
        Vec::<String>::new()
    );
}

/// A test file that installs a double into the global binds only its own
/// references (upstream #2291 a), so the module's own call through the
/// global still reaches its class's method; a production module writing
/// another class into it leaves the call to the strategies after this one.
#[test]
fn pr2608_python_global_call_reads_production_writes_only() {
    let svc = "class A:\n    def run(self):\n        return 1\n\n\nsvc = A()\n\n\ndef use():\n    svc.run()\n";
    assert_eq!(
        calls(
            &[
                ("svc.py", svc),
                (
                    "tests/test_svc.py",
                    "import svc\n\n\nclass Fake:\n    def run(self):\n        return 0\n\n\ndef test_use():\n    svc.svc = Fake()\n    svc.use()\n",
                ),
            ],
            "use"
        ),
        ["A::run@svc.py"]
    );
    assert_eq!(
        calls(
            &[
                ("svc.py", svc),
                (
                    "reset.py",
                    "import svc\n\n\nclass Other:\n    def run(self):\n        return 0\n\n\ndef reset():\n    svc.svc = Other()\n",
                ),
            ],
            "use"
        ),
        Vec::<String>::new()
    );
}
