//! Python import scopes, receiver shadowing and binding order (#2607, #3377,
//! #3046, #2606, #3358 and #3194). Exercise the full CLI indexer.
use super::support::{Graph, Project};

#[track_caller]
fn calls(graph: &Graph, file: &str, from: &str) -> Vec<String> {
    let sources: Vec<_> = graph
        .nodes
        .iter()
        .filter(|n| {
            n.file_path == file
                && n.qualified_name == from
                && matches!(n.kind.as_str(), "function" | "method")
        })
        .collect();
    assert_eq!(sources.len(), 1, "{file} {from}\n{}", graph.report());
    let mut out: Vec<_> = graph
        .edges
        .iter()
        .filter(|e| e.kind == "calls" && e.source == sources[0].id)
        .map(|e| {
            let node = graph.node(&e.target).unwrap();
            format!("{}@{}", node.qualified_name, node.file_path)
        })
        .collect();
    out.sort();
    out
}

#[test]
fn pr2607_an_indented_import_binds_only_in_its_own_function() {
    let p = Project::new()
        .file("pkg/__init__.py", "")
        .file("pkg/corpus.py", "def corpus_pass(root):\n    return root\n")
        .file("pkg/third.py", "def corpus_pass(root):\n    return root\n")
        .file(
            "top.py",
            "import pkg.corpus as CP\ndef check():\n    return CP.corpus_pass(1)\n",
        )
        .file(
            "use.py",
            r#"def check():
    import pkg.corpus as CP
    return CP.corpus_pass(1)

class T:
    def check(self):
        import pkg.corpus as CP
        return CP.corpus_pass(2)

def block():
    if True:
        import pkg.corpus as CP
    return CP.corpus_pass(3)

def tab():
	import pkg.corpus as CP
	return CP.corpus_pass(4)

def other():
    import pkg.third as CP
    return CP.corpus_pass(5)

def shadow(CP):
    return CP.corpus_pass(6)
"#,
        )
        .index();
    let g = p.graph();
    for name in ["check", "T::check", "block", "tab"] {
        assert_eq!(
            calls(g, "use.py", name),
            ["corpus_pass@pkg/corpus.py"],
            "{name}\n{}",
            g.report()
        );
    }
    assert_eq!(calls(g, "top.py", "check"), ["corpus_pass@pkg/corpus.py"]);
    assert_eq!(calls(g, "use.py", "other"), ["corpus_pass@pkg/third.py"]);
    assert!(calls(g, "use.py", "shadow").is_empty());
}

#[test]
fn pr2607_a_module_value_and_a_local_alias_can_share_a_name() {
    let p=Project::new()
        .file("pkg/__init__.py","")
        .file("pkg/corpus.py","def corpus_pass(root):\n    return root\n")
        .file("cp.py","class C:\n    def corpus_pass(self, r):\n        return r\n\nCP = C()\n")
        .file("use.py","from cp import CP\ndef b():\n    return CP.corpus_pass(2)\n\ndef a():\n    import pkg.corpus as CP\n    return CP.corpus_pass(1)\n")
        .index();
    assert_eq!(
        calls(p.graph(), "use.py", "a"),
        ["corpus_pass@pkg/corpus.py"]
    );
    assert_eq!(calls(p.graph(), "use.py", "b"), ["C::corpus_pass@cp.py"]);
}

#[test]
fn pr2607_an_undotted_local_alias_cannot_guess_a_module_by_suffix() {
    let p=Project::new()
        .file("backends/__init__.py","")
        .file("backends/jinja2.py","def from_string(x):\n    return x\n")
        .file("use.py","def f():\n    try:\n        import jinja2 as j\n    except ImportError:\n        return None\n    return j.from_string('x')\n")
        .index();
    assert!(
        calls(p.graph(), "use.py", "f").is_empty(),
        "{}",
        p.graph().report()
    );
}

#[test]
fn pr3377_a_from_import_does_not_escape_its_wrapper() {
    let p=Project::new().file("pkg/__init__.py","")
        .file("pkg/core.py","def reverts(raw):\n    return [raw]\n")
        .file("t.py",r#"def reverts(raw):
    from pkg.core import reverts
    return reverts(raw)

def test_one():
    return reverts(1)

def test_two():
    return [reverts(x) for x in (1, 2)]
"#)
        .file("module.py","from pkg.core import reverts\ndef helper():\n    from pkg.core import reverts\n    return reverts(0)\n\ndef caller():\n    return reverts(1)\n")
        .file("guard.py","try:\n    from pkg.core import reverts\nexcept ImportError:\n    reverts = None\n\ndef caller():\n    return reverts(1)\n")
        .file("global.py","reverts = None\ndef setup():\n    global reverts\n    from pkg.core import reverts\n\ndef caller():\n    return reverts(1)\n")
        .index();
    let g = p.graph();
    assert_eq!(calls(g, "t.py", "reverts"), ["reverts@pkg/core.py"]);
    for name in ["test_one", "test_two"] {
        assert_eq!(calls(g, "t.py", name), ["reverts@t.py"]);
    }
    assert_eq!(calls(g, "module.py", "helper"), ["reverts@pkg/core.py"]);
    for file in ["module.py", "guard.py", "global.py"] {
        assert_eq!(
            calls(g, file, "caller"),
            ["reverts@pkg/core.py"],
            "{file}\n{}",
            g.report()
        );
    }
}

#[test]
fn pr3046_a_receiver_belongs_to_the_nearest_binding() {
    const SHADOW: &str = r#"from pkg import other


def real():
    other.update({"b": 2})
    return other.persist(1)


def by_param(other):
    other.update({"a": 1})
    return other.persist(2)


def by_with(path):
    with open(path, "w") as other:
        return other.persist(3)


def by_assign():
    other = {}
    other.update({"c": 3})


def by_for(items):
    for other in items:
        other.persist(4)


def by_except():
    try:
        pass
    except OSError as other:
        return other.persist(5)


def by_lambda():
    return lambda other: other.persist(6)


def by_comprehension(items):
    return [other.persist(7) for other in items]


def by_walrus(load):
    if (other := load()):
        return other.persist(8)


def by_closure(other):
    def inner():
        return other.persist(9)
    return inner


def by_capture(v):
    match v:
        case other:
            return other.persist(10)


def by_local_import():
    from pkg import third as other
    return other.get(11)


def keyword_argument(run):
    run(
        other=1,
    )
    return other.persist(12)


def in_a_string():
    print("with x as other", "other = 1")  # other = 2
    return other.persist(13)


def comprehension_of_others(items):
    return [x for x in other.persist(items)]


def lambda_beside(run):
    return run(lambda other: 1, other.persist(14))


def declared_global():
    global other
    return other.persist(15)


def keyword_pattern(v):
    match v:
        case Point(other=1):
            return other.persist(16)


def same_module_again():
    from pkg import other
    return other.get(17)
"#;
    const LEAK: &str = r#"import pkg.other as other


def local_third():
    from pkg import third as other
    return other.get(1)


def untouched():
    return other.get(2)
"#;
    for eol in ["\n", "\r\n"] {
        let p=Project::new()
            .file("pyproject.toml","[project]\nname = 'pkg'\n")
            .file("src/pkg/__init__.py","")
            .file("src/pkg/other.py","def update(x=None):\n    return x\n\ndef persist(x=None):\n    return x\n\ndef get(key=None):\n    return key\n")
            .file("src/pkg/third.py","def get(key=None):\n    return key\n")
            .file("tests/shadow.py",&SHADOW.replace('\n',eol))
            .file("tests/leak.py",&LEAK.replace('\n',eol)).index();
        let project_calls = |file: &str, name: &str| {
            calls(p.graph(), file, name)
                .into_iter()
                .filter(|s| s.contains("@src/"))
                .collect::<Vec<_>>()
        };
        let shadow = |name: &str| project_calls("tests/shadow.py", name);
        assert_eq!(
            shadow("real"),
            ["persist@src/pkg/other.py", "update@src/pkg/other.py"]
        );
        for name in [
            "by_param",
            "by_with",
            "by_assign",
            "by_for",
            "by_except",
            "by_lambda",
            "by_comprehension",
            "by_walrus",
            "by_closure::inner",
            "by_capture",
        ] {
            assert!(shadow(name).is_empty(), "{name} {:?} {eol:?}", shadow(name));
        }
        assert_eq!(shadow("by_local_import"), ["get@src/pkg/third.py"]);
        assert_eq!(
            project_calls("tests/leak.py", "local_third"),
            ["get@src/pkg/third.py"]
        );
        assert_eq!(
            project_calls("tests/leak.py", "untouched"),
            ["get@src/pkg/other.py"]
        );
        for name in [
            "keyword_argument",
            "in_a_string",
            "comprehension_of_others",
            "lambda_beside",
            "declared_global",
            "keyword_pattern",
        ] {
            assert_eq!(shadow(name), ["persist@src/pkg/other.py"], "{name} {eol:?}");
        }
        assert_eq!(shadow("same_module_again"), ["get@src/pkg/other.py"]);
    }
}

#[test]
fn pr3046_a_siblings_loop_or_assignment_cannot_hide_the_module() {
    let p=Project::new().file("pkg/__init__.py","")
        .file("pkg/other.py","def persist(x):\n    return x\n")
        .file("main.py","from pkg import other\ndef real():\n    return other.persist(1)\n\ndef by_for(items):\n    for other in items:\n        other.persist(4)\n\ndef by_assign():\n    other = {}\n    return other.persist(2)\n").index();
    assert_eq!(
        calls(p.graph(), "main.py", "real"),
        ["persist@pkg/other.py"]
    );
    for name in ["by_for", "by_assign"] {
        assert!(calls(p.graph(), "main.py", name).is_empty());
    }
}

#[test]
fn pr2606_an_import_is_authoritative_until_the_module_rebinds_it() {
    // A shared receiver word makes the method a candidate under the Rust
    // receiver rule. With the upstream name Fake the negative would pass
    // even with the import removed.
    for (prefix, yes) in [
        ("", true),
        ("def imported():\n    import subprocess\n", true),
        ("import subprocess\n", false),
        ("import subprocess\nsubprocess = Subprocess()\n", true),
        (
            "import subprocess\nsubprocess, other = Subprocess(), 1\n",
            true,
        ),
        (
            "import subprocess\ndef init():\n    global subprocess\n    subprocess = Subprocess()\n",
            true,
        ),
        (
            "import subprocess\nfor subprocess in [Subprocess()]:\n    pass\n",
            true,
        ),
    ] {
        let code = format!(
            "{prefix}\ndef use():\n    return subprocess.run('x')\n\nclass Subprocess:\n    def run(self, name):\n        return name\n"
        );
        let p = Project::new().file("app.py", &code).index();
        let want = if yes {
            vec!["Subprocess::run@app.py"]
        } else {
            vec![]
        };
        assert_eq!(
            calls(p.graph(), "app.py", "use"),
            want,
            "{prefix}\n{}",
            p.graph().report()
        );
    }
}

#[test]
fn pr2606_local_and_aliased_outside_imports_override_receiver_words() {
    let p = Project::new()
        .file(
            "app.py",
            r#"import subprocess as sp

def use():
    import subprocess
    subprocess.run("x")
    sp.run("x")

def instance():
    f = Subprocess()
    return f.run("x")

class Subprocess:
    def run(self, name):
        return name

class SpTool:
    def run(self, name):
        return name
"#,
        )
        .index();
    assert!(
        calls(p.graph(), "app.py", "use").is_empty(),
        "{}",
        p.graph().report()
    );
    assert_eq!(
        calls(p.graph(), "app.py", "instance"),
        ["Subprocess::run@app.py"]
    );
}

#[test]
fn pr2606_a_fallback_class_supersedes_an_outside_import() {
    let p=Project::new().file("app.py","try:\n    from fastlib import subprocess\nexcept ImportError:\n    class subprocess:\n        @staticmethod\n        def run(name):\n            return name\n\ndef use():\n    return subprocess.run('x')\n").index();
    assert_eq!(
        calls(p.graph(), "app.py", "use"),
        ["subprocess::run@app.py"]
    );
}

#[test]
fn pr2606_an_imported_project_module_keeps_its_call() {
    let p=Project::new().file("__init__.py","")
        .file("tasks.py","class Runner:\n    def go(self, x):\n        return x\n\nrunner = Runner()\ndef run(name):\n    return name\n")
        .file("app.py","from mypkg.tasks import runner\nimport tasks\ndef use():\n    tasks.run('x')\n    return runner.go(1)\n")
        .file("other.py","class Other:\n    def go(self, x):\n        return None\n").index();
    assert_eq!(
        calls(p.graph(), "app.py", "use"),
        ["Runner::go@tasks.py", "run@tasks.py"]
    );
}

#[test]
fn pr3358_a_local_binding_hides_even_a_same_file_module_function() {
    let p = Project::new()
        .file(
            "t.py",
            r#"import re
def flat(html):
    return html.strip()
def test_one(plain):
    flat = lambda h: re.sub(r"\s+", " ", h)
    return flat(plain)
def test_attr(x, plain):
    flat = x.upper
    return flat(plain)
def test_param(flat, plain):
    return flat(plain)
def test_loop(fs, plain):
    for flat in fs:
        flat(plain)
def control(plain):
    return flat(plain)
"#,
        )
        .index();
    for name in ["test_one", "test_attr", "test_param", "test_loop"] {
        assert!(
            calls(p.graph(), "t.py", name).is_empty(),
            "{name}\n{}",
            p.graph().report()
        );
    }
    assert_eq!(calls(p.graph(), "t.py", "control"), ["flat@t.py"]);
}

#[test]
fn pr3358_an_outer_parameter_or_local_hides_a_function_in_another_file() {
    let p = Project::new()
        .file("other/far.py", "def evaluate(path):\n    return path\n")
        .file(
            "t.py",
            r#"def closure(make):
    evaluate = make()
    def inner(path):
        return evaluate(path)
    return inner
def param_closure(evaluate):
    def inner(path):
        return evaluate(path)
    return inner
def two_up(make):
    evaluate = make()
    def mid():
        def inner(path):
            return evaluate(path)
        return inner
    return mid
"#,
        )
        .index();
    for name in [
        "closure::inner",
        "param_closure::inner",
        "two_up::mid::inner",
    ] {
        assert!(
            calls(p.graph(), "t.py", name).is_empty(),
            "{name}\n{}",
            p.graph().report()
        );
    }
}

#[test]
fn pr3358_a_comprehension_or_lambda_binds_only_its_own_body() {
    for text in [
        "return [p(0) for p in polys]",
        "return [\n        p(0)\n        for p in polys\n    ]",
        "return sum(p(0) for p in polys)",
        "return {i: p(0) for i, p in enumerate(polys)}",
        "f = lambda p: p(0)\n    return f(polys)",
    ] {
        let p = Project::new()
            .file("other/far.py", "p = object()\n")
            .file("t.py", &format!("def comp(polys):\n    {text}\n"))
            .index();
        assert!(
            calls(p.graph(), "t.py", "comp")
                .iter()
                .all(|c| !c.ends_with("@other/far.py")),
            "{text}\n{}",
            p.graph().report()
        );
    }
}

#[test]
fn pr3358_class_attributes_module_writes_and_keyword_arguments_do_not_bind_the_caller() {
    let p = Project::new()
        .file(
            "m.py",
            r#"def wrap(f):
    return f
def callback(x):
    return x
def register(name, handler, callback=None):
    return name
def setup(handler):
    return register("evt",
                    handler, callback=callback)
def fire():
    return callback(1)
def handler(evt):
    return evt
handler = wrap(handler)
def go():
    return handler(1)
def helper():
    return 1
class C:
    helper = 1
    def m(self):
        return helper()
"#,
        )
        .index();
    for (name, want) in [
        ("fire", "callback@m.py"),
        ("go", "handler@m.py"),
        ("C::m", "helper@m.py"),
    ] {
        assert_eq!(calls(p.graph(), "m.py", name), [want]);
    }
}

#[test]
fn pr3358_a_fixture_and_a_nested_definition_still_link() {
    let p = Project::new()
        .file(
            "test_x.py",
            r#"import pytest
@pytest.fixture
def flat():
    return lambda h: h

def test_fixture(flat):
    return flat("x")

def outer():
    def helper():
        return 1
    return helper()

def helper():
    return 2
"#,
        )
        .index();
    assert_eq!(
        calls(p.graph(), "test_x.py", "test_fixture"),
        ["flat@test_x.py"]
    );
    assert_eq!(
        calls(p.graph(), "test_x.py", "outer"),
        ["outer::helper@test_x.py"]
    );
}

#[test]
fn pr3194_binding_order_and_keyword_continuations() {
    for arguments in ["Fan, through=\"Invitation\"", "1, Fan=3"] {
        let source = format!(
            r#"def wrap(fn):
    return fn

def outer(flag):
    def view():
        return 1
    before = wrap(view)
    view = wrap(view)
    after = wrap(view)
    return before, after

def related():
    def Fan():
        return 1
    first = wrap(
        {arguments}
    )
    second = wrap(Fan)
    return first, second
"#
        );
        let p = Project::new().file("views.py", &source).index();
        let g = p.graph();
        // The extractor only emits the first function_ref per caller and
        // name. Ask the same resolver directly in both orders, as upstream
        // does, so the later reads, including the RHS, are tested as well.
        let paths = codegraph_core::IndexPaths::resolve(p.root(), None).unwrap();
        let store = codegraph_store::Store::open_for_read(
            &paths,
            std::time::Instant::now() + std::time::Duration::from_secs(30),
            || false,
        )
        .unwrap();
        for order in [[7, 8, 9], [9, 8, 7]] {
            let ctx =
                codegraph_resolve::StoreResolutionContext::new(&store, p.root().to_string_lossy());
            let target = |caller: &str, name: &str, line: i64| {
                let r = codegraph_resolve::types::RefView {
                    row_id: None,
                    from_node_id: g.nodes_named("function", caller)[0].id.clone(),
                    reference_name: name.to_owned(),
                    reference_kind: codegraph_core::types::EdgeKind::References,
                    line,
                    column: 13,
                    file_path: "views.py".into(),
                    language: codegraph_core::types::Language::Python,
                    is_function_ref: true,
                    reference_subkind: None,
                };
                codegraph_resolve::name_matcher::match_function_ref(&r, &ctx)
                    .map(|r| g.node(&r.target_node_id).unwrap().qualified_name.as_str())
            };
            for line in order {
                assert_eq!(
                    target("outer", "view", line),
                    (line <= 8).then_some("outer::view"),
                    "{order:?}, line {line}"
                );
            }
            if arguments.starts_with("Fan") {
                assert_eq!(target("related", "Fan", 16), Some("related::Fan"));
            }
            assert_eq!(target("related", "Fan", 18), Some("related::Fan"));
        }
        assert_eq!(
            g.edges_matching("function related", "references", "function related::Fan")[0].line,
            Some(if arguments.starts_with("Fan") { 16 } else { 18 })
        );
        assert_eq!(
            g.edges_matching("function outer", "references", "function outer::view")[0].line,
            Some(7)
        );
    }
}

#[test]
fn pr3377_a_function_import_is_no_package_reexport() {
    let p = Project::new()
        .file(
            "pkg/__init__.py",
            "def prepare():\n    from .api import execute\n    execute()\n",
        )
        .file("pkg/api.py", "def execute():\n    return 1\n")
        .file(
            "main.py",
            "import pkg\ndef caller():\n    return pkg.execute()\n",
        )
        .index();
    assert_eq!(
        calls(p.graph(), "pkg/__init__.py", "prepare"),
        ["execute@pkg/api.py"]
    );
    assert!(
        calls(p.graph(), "main.py", "caller").is_empty(),
        "{}",
        p.graph().report()
    );
}

#[test]
fn pr3046_common_method_names_still_reach_a_visible_project_module() {
    let p = Project::new().file("pkg/__init__.py","")
        .file("pkg/api.py", "def get(key):\n    return key\n")
        .file("main.py", "from pkg import api\ndef real():\n    return api.get('key')\ndef fake(api):\n    return api.get('key')\n")
        .index();
    assert_eq!(calls(p.graph(), "main.py", "real"), ["get@pkg/api.py"]);
    assert!(calls(p.graph(), "main.py", "fake").is_empty());
}

/// A class suite executes top to bottom. On the assignment's entire RHS,
/// including continuation lines, the name still denotes the outer module.
/// A later class-body expression reads the attribute, a method the module.
#[test]
fn pr3046_a_class_attribute_binds_after_its_whole_initializer() {
    let p = Project::new()
        .file("ui/__init__.py", "")
        .file(
            "ui/layout.py",
            "class Layout: pass\nclass Row: pass\nclass Column: pass\nclass Hidden: pass\n",
        )
        .file(
            "ui/actions.py",
            "class AddObject: pass\nclass CopyContent: pass\n",
        )
        .file(
            "views.py",
            r#"from ui import layout, actions

class ConfigRevisionView:
    first = layout.Column()
    layout = layout.Layout(
        layout.Row(
            layout.Column()
        )
    )
    hidden = layout.Hidden()
    actions = (actions.AddObject(), actions.CopyContent())
    def build(self):
        return layout.Hidden()
"#,
        )
        .index();
    let g = p.graph();
    for (target, lines) in [
        ("class Layout @ui/layout.py", &[5][..]),
        ("class Row @ui/layout.py", &[6][..]),
        ("class Column @ui/layout.py", &[4, 7][..]),
        ("class AddObject @ui/actions.py", &[11][..]),
        ("class CopyContent @ui/actions.py", &[11][..]),
        ("class Hidden @ui/layout.py", &[][..]),
    ] {
        let mut got: Vec<_> = g
            .edges_matching("class ConfigRevisionView", "instantiates", target)
            .iter()
            .map(|edge| edge.line.unwrap())
            .collect();
        got.sort();
        assert_eq!(got, lines, "{target}\n{}", g.report());
    }
    assert_eq!(
        g.edges_matching(
            "method ConfigRevisionView::build",
            "instantiates",
            "class Hidden @ui/layout.py"
        )
        .len(),
        1
    );
}

#[test]
fn pr3377_an_inline_function_keeps_its_import_without_lending_it() {
    let p = Project::new()
        .file("dep.py", "def trigger(): return 1\n")
        .file("use.py", "def name(): return 42\ndef local(): from dep import trigger as name; name()\ndef outer(): name()\n")
        .index();
    assert_eq!(calls(p.graph(), "use.py", "local"), ["trigger@dep.py"]);
    assert_eq!(calls(p.graph(), "use.py", "outer"), ["name@use.py"]);
}

#[test]
fn pr3357_inline_exception_imports_count_as_bindings() {
    for (decl, import) in [
        ("TimeoutError", "TimeoutError"),
        ("MyError", "MyError as TimeoutError"),
    ] {
        let p = Project::new()
            .file("models.py", &format!("class {decl}(Exception): pass\n"))
            .file(
                "use.py",
                &format!("def run(): from models import {import}; raise TimeoutError()\n"),
            )
            .index();
        let g = p.graph();
        assert_eq!(
            g.edges_matching(
                "function run",
                "instantiates",
                &format!("class {decl} @models.py")
            )
            .len(),
            1,
            "{}",
            g.report()
        );
    }
}

#[test]
fn pr3377_a_class_import_binds_only_from_its_statement_on() {
    let p = Project::new()
        .file("dep.py", "def trigger(): return 1\n")
        .file("other.py", "def trigger(): return 2\n")
        .file("use.py", "from dep import trigger\nclass C:\n    value = trigger()\n    from other import trigger\n    after = trigger()\n")
        .index();
    let g = p.graph();
    for (line, target) in [
        (3, "function trigger @dep.py"),
        (5, "function trigger @other.py"),
    ] {
        assert_eq!(
            g.edges_matching("class C", "calls", target)
                .iter()
                .map(|e| e.line.unwrap())
                .collect::<Vec<_>>(),
            [line],
            "{}",
            g.report()
        );
    }
}

#[test]
fn pr2606_module_rebinding_keeps_the_rhs_then_hides_the_import() {
    let p = Project::new()
        .file("dep.py", "def trigger(): return 1\n")
        .file(
            "use.py",
            "import dep as trigger\ntrigger = trigger.trigger()\nafter = trigger.trigger()\n",
        )
        .index();
    let g = p.graph();
    let lines: Vec<_> = g
        .edges
        .iter()
        .filter(|e| {
            e.kind == "calls"
                && g.node(&e.target)
                    .is_some_and(|t| t.file_path == "dep.py" && t.name == "trigger")
        })
        .map(|e| e.line.unwrap())
        .collect();
    assert_eq!(lines, [2], "{}", g.report());
}

#[test]
fn pr2291_global_constructor_uses_the_assigning_functions_import() {
    let p = Project::new()
        .file("a.py", "class Store:\n    def fetch(self): pass\n")
        .file("b.py", "class Store:\n    def fetch(self): pass\n")
        .file("settings.py", "conn = None\n\ndef setup():\n    global conn\n    from a import Store\n    conn = Store()\n\ndef other():\n    from b import Store\n    return Store()\n")
        .file("consumer.py", "from settings import conn\n\ndef read(pool):\n    pool.submit(conn.fetch)\n\ndef other_consumer(pool):\n    pool.submit(conn.fetch)\n\ndef late(pool):\n    pool.submit(conn.fetch)\n")
        .index();
    let g = p.graph();
    // In settings.py these lines coincide with setup, a blank line
    // and other. All three callers must see the constructor in setup.
    for name in ["function read", "function other_consumer", "function late"] {
        assert_eq!(
            g.edges_matching(name, "references", "method Store::fetch @a.py")
                .len(),
            1,
            "{}",
            g.report()
        );
        assert!(
            g.edges_matching(name, "references", "method Store::fetch @b.py")
                .is_empty()
        );
    }
}
