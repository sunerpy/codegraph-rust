//! An attribute on self or cls is an actual value, while an unbound bare
//! name can be the language builtin. Upstream #3350 and #3357.
use super::support::{Graph, Project};

#[track_caller]
fn check(files: &[(&str, &str)], caller: &str, expected: &[&str]) {
    let mut project = Project::new();
    for (path, src) in files {
        project = project.file(path, src);
    }
    let p = project.index();
    let graph = p.graph();
    let from: Vec<_> = graph
        .nodes
        .iter()
        .filter(|n| matches!(n.kind.as_str(), "method" | "function") && n.name == caller)
        .collect();
    assert_eq!(from.len(), 1, "{caller}\n{}", graph.report());
    let mut calls: Vec<_> = graph
        .edges
        .iter()
        .filter(|e| e.source == from[0].id && e.kind == "calls")
        .map(|e| {
            let n = graph.node(&e.target).unwrap();
            format!("{}@{}", n.qualified_name, n.file_path)
        })
        .collect();
    calls.sort();
    assert_eq!(calls, expected, "{caller}\n{}", graph.report());
}

#[test]
fn pr3350_an_attribute_can_name_a_different_project_function() {
    check(
        &[
            ("other.py", "def callback():\n    pass\n"),
            ("tools.py", "def helper():\n    pass\n"),
            (
                "main.py",
                "from tools import helper\nclass Worker:\n    def setup(self):\n        self.callback = helper\n    def deliver(self):\n        self.callback()\n",
            ),
        ],
        "deliver",
        &["helper@tools.py"],
    );
    check(
        &[
            (
                "other.py",
                "def callback():\n    pass\ndef helper():\n    pass\n",
            ),
            (
                "main.py",
                "class Worker:\n    def setup(self, helper):\n        self.callback = helper\n    def deliver(self):\n        self.callback()\n",
            ),
        ],
        "deliver",
        &[],
    );
    check(
        &[(
            "main.py",
            "def helper(): pass\ndef second(): pass\nclass Worker:\n    def setup(self):\n        self.callback = helper\n        self.callback = second\n    def deliver(self):\n        self.callback()\n",
        )],
        "deliver",
        &[],
    );
}

#[test]
fn pr3350_a_class_binding_does_not_escape_its_class() {
    check(
        &[
            ("other.py", "class Other:\n    def send(self): pass\n"),
            (
                "main.py",
                "class Worker:\n    def setup(self):\n        self.send = None\nclass Free:\n    def deliver(self):\n        self.send()\n",
            ),
        ],
        "deliver",
        &["Other::send@other.py"],
    );
}

#[test]
fn pr3350_a_keyword_argument_is_not_a_class_binding() {
    check(
        &[
            ("other.py", "class Other:\n    def send(self): pass\n"),
            (
                "main.py",
                "class Worker:\n    def setup(self):\n        config(\n            send=None,\n        )\n    def deliver(self):\n        self.send()\n",
            ),
        ],
        "deliver",
        &["Other::send@other.py"],
    );
}

#[test]
fn pr3350_a_parameter_is_not_an_outside_function() {
    check(
        &[
            (
                "pkg/cli.py",
                r#"class ScriptInfo:
    def __init__(self, create_app=None):
        self.create_app = create_app

    def load_app(self):
        if self.create_app is not None:
            return self.create_app()
        return None
"#,
            ),
            (
                "examples/factory.py",
                r#"def create_app():
    return object()
"#,
            ),
        ],
        "load_app",
        &[],
    );
}

#[test]
fn pr3350_an_instance_is_not_an_outside_callable() {
    check(
        &[
            (
                "other/features.py",
                r#"def out(x):
    return x
"#,
            ),
            (
                "scripts/export.py",
                r#"games = []
out = (games.copy())
"#,
            ),
            (
                "lab/model.py",
                r#"class Layer:
    def __call__(self, x):
        return x

class MLP:
    def __init__(self):
        self.out = Layer()
    def forward(self, x):
        return self.out(x)
"#,
            ),
        ],
        "forward",
        &[],
    );
}

#[test]
fn pr3350_a_tuple_binds_each_attribute() {
    check(
        &[
            (
                "harness/runner.py",
                r#"def run(*args):
    return args
"#,
            ),
            (
                "tests/test_git.py",
                r#"import unittest


def _git_repo(path):
    return path, print


class GitTest(unittest.TestCase):
    def setUp(self):
        self.repo, self.run = _git_repo("x")

    def test_add(self):
        self.run("git", "add", "-A")
"#,
            ),
        ],
        "test_add",
        &[],
    );
}

#[test]
fn pr3350_a_bound_attribute_is_not_an_unrelated_method() {
    check(
        &[
            (
                "a/handlers.py",
                r#"class Other:
    def callback(self):
        pass
"#,
            ),
            (
                "b/svc.py",
                r#"class Svc:
    def __init__(self, callback):
        self.callback = callback

    def fire(self):
        self.callback()
"#,
            ),
        ],
        "fire",
        &[],
    );
}

#[test]
fn pr3350_a_class_assignment_binds_on_cls() {
    check(
        &[
            (
                "other/hooks.py",
                r#"def factory():
    return 1
"#,
            ),
            (
                "app.py",
                r#"class Builder:
    factory = None

    @classmethod
    def build(cls):
        return cls.factory()
"#,
            ),
        ],
        "build",
        &[],
    );
}

#[test]
fn pr3350_own_and_inherited_methods() {
    check(
        &[
            (
                "base.py",
                r#"class Base:
    def helper(self):
        return 1
"#,
            ),
            (
                "child.py",
                r#"from base import Base


class Child(Base):
    def save(self):
        return 1

    def run(self):
        self.save()
        return self.helper()
"#,
            ),
            (
                "other.py",
                r#"def helper():
    return 2


def save():
    return 3
"#,
            ),
        ],
        "run",
        &["Base::helper@base.py", "Child::save@child.py"],
    );
}

#[test]
fn pr3350_a_subclass_override_beats_a_fallback() {
    check(
        &[
            (
                "mixin.py",
                r#"class ListMixin:
    def __init__(self):
        if not hasattr(self, "_set_single"):
            self._set_single = self._set_single_rebuild

    def _set_single_rebuild(self, i, v):
        return None

    def __setitem__(self, i, v):
        self._set_single(i, v)
"#,
            ),
            (
                "line.py",
                r#"from mixin import ListMixin


class LineString(ListMixin):
    def _set_single(self, i, v):
        return None
"#,
            ),
        ],
        "__setitem__",
        &["LineString::_set_single@line.py"],
    );
}

#[test]
fn pr3350_an_unbound_mixin_call_can_find_a_concrete_class() {
    check(
        &[
            (
                "views.py",
                r#"class ListView:
    def get_queryset(self):
        return []
"#,
            ),
            (
                "mixins.py",
                r#"class FilterMixin:
    def filtered(self):
        return self.get_queryset()
"#,
            ),
        ],
        "filtered",
        &["ListView::get_queryset@views.py"],
    );
}

#[test]
fn pr3350_assignments_can_preserve_a_name() {
    check(
        &[
            (
                "tools.py",
                r#"def helper():
    return 1


def _cmp(a, b):
    return a == b
"#,
            ),
            (
                "svc.py",
                r#"from tools import helper, _cmp


class Svc:
    _cmp = staticmethod(_cmp)

    def __init__(self):
        self.helper = helper

    def go(self):
        self.helper()
        return self._cmp(1, 2)
"#,
            ),
        ],
        "go",
        &["_cmp@tools.py", "helper@tools.py"],
    );
}

#[test]
fn pr3350_a_local_function_and_a_class_kept_in_a_field() {
    check(
        &[
            (
                "graphs.py",
                r#"class Graph:
    pass
"#,
            ),
            (
                "cmp.py",
                r#"import graphs


def _is_comparable_to(a, b):
    return True


class Holder:
    def __init__(self):
        self.Graph = graphs.Graph

    def eq(self, other):
        self.Graph()
        return self._is_comparable_to(other)
"#,
            ),
        ],
        "eq",
        &["_is_comparable_to@cmp.py"],
    );
}

fn edges(graph: &Graph) -> Vec<String> {
    let mut found: Vec<_> = graph
        .edges
        .iter()
        .filter(|e| {
            e.kind != "contains" && graph.node(&e.source).is_some_and(|n| n.file_path == "t.py")
        })
        .map(|e| {
            let n = graph.node(&e.target).unwrap();
            format!("{} {}@{}", e.kind, n.qualified_name, n.file_path)
        })
        .collect();
    found.sort();
    found
}

#[test]
fn pr3357_bare_exceptions() {
    let p = Project::new()
        .file(
            "other/far.py",
            r#"class TimeoutError(Exception):
    pass
class ValueError(Exception):
    pass
class KeyError(Exception):
    pass
"#,
        )
        .file(
            "t.py",
            r#"def run():
    raise TimeoutError("late")


def run2():
    raise ValueError("bad")


def run3():
    raise KeyError("k")


def run4():
    return TimeoutError("late")


class Bad(ValueError):
    pass
"#,
        )
        .index();
    let found = edges(p.graph());
    assert!(
        !found.iter().any(|e| e.contains("other/far.py")),
        "{found:?}"
    );
}

#[test]
fn pr3357_bare_functions() {
    let p = Project::new()
        .file(
            "other/tools.py",
            r#"def filter(rows, pred):
    return rows


def compile(src):
    return src


def sorted(rows):
    return rows


def format(x):
    return x
"#,
        )
        .file(
            "t.py",
            r#"def go(rows):
    a = list(filter(None, rows))
    b = compile("1", "<s>", "eval")
    c = sorted(rows)
    return format(a, "")
"#,
        )
        .index();
    let found = edges(p.graph());
    assert!(
        !found.iter().any(|e| e.contains("other/tools.py")),
        "{found:?}"
    );
}

#[test]
fn pr3357_an_imported_exception() {
    let p = Project::new()
        .file("other/__init__.py", r#""#)
        .file(
            "other/far.py",
            r#"class TimeoutError(Exception):
    pass
class ValueError(Exception):
    pass
class KeyError(Exception):
    pass
"#,
        )
        .file(
            "t.py",
            r#"from other.far import TimeoutError


def run():
    raise TimeoutError("late")
"#,
        )
        .index();
    let found = edges(p.graph());
    assert!(
        found
            .iter()
            .any(|e| e == "instantiates TimeoutError@other/far.py"),
        "{found:?}"
    );
}

#[test]
fn pr3357_a_local_exception() {
    let p = Project::new()
        .file(
            "other/far.py",
            r#"class TimeoutError(Exception):
    pass
class ValueError(Exception):
    pass
class KeyError(Exception):
    pass
"#,
        )
        .file(
            "t.py",
            r#"class TimeoutError(Exception):
    pass


def run():
    raise TimeoutError("late")
"#,
        )
        .index();
    let found = edges(p.graph());
    assert!(
        found.iter().any(|e| e == "instantiates TimeoutError@t.py"),
        "{found:?}"
    );
    assert!(
        !found.iter().any(|e| e.contains("other/far.py")),
        "{found:?}"
    );
}

#[test]
fn pr3357_a_possible_star_import() {
    let p = Project::new()
        .file("other/__init__.py", r#""#)
        .file(
            "other/far.py",
            r#"class TimeoutError(Exception):
    pass
class ValueError(Exception):
    pass
class KeyError(Exception):
    pass
"#,
        )
        .file(
            "t.py",
            r#"from other.far import *


def run():
    raise TimeoutError("late")
"#,
        )
        .index();
    let found = edges(p.graph());
    assert!(
        found
            .iter()
            .any(|e| e == "instantiates TimeoutError@other/far.py"),
        "{found:?}"
    );
}

#[test]
fn pr3357_an_instance_method() {
    let p = Project::new()
        .file(
            "t.py",
            r#"class Report:
    def format(self):
        return ""

    def render(self):
        return self.format()
"#,
        )
        .index();
    let found = edges(p.graph());
    assert!(
        found.iter().any(|e| e == "calls Report::format@t.py"),
        "{found:?}"
    );
}
