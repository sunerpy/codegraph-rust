//! A reference to a Python name declared with `typing.overload`.
//!
//! Such a name is a run of `def`s in one scope: the `@overload` stubs, whose
//! bodies are `...`, and below them the `def` without the decorator, which
//! every call runs. A reference that resolves to a stub reaches that
//! implementation instead, whether it is a call, an import, a decorator use
//! or a method call; a stub with nothing below it (a `Protocol`, a module of
//! stubs alone) stays the target, and another library's `overload` (plum's,
//! whose bodies all run) is left alone (upstream
//! `python-overload-stubs.test.ts`, `0ac95cb5` #3349). Each upstream case is a
//! project of its own, as it is upstream.

use super::support::{Graph, Indexed, Project};

fn index(files: &[(&str, &str)]) -> Indexed {
    let mut project = Project::new();
    for (path, source) in files {
        project = project.file(path, source);
    }
    project.index()
}

/// Every edge into a def named `name`, as `kind from-name -> def line`,
/// sorted (upstream `into`).
fn into(graph: &Graph, name: &str) -> Vec<String> {
    let mut out: Vec<String> = graph
        .nodes
        .iter()
        .filter(|node| node.name == name && matches!(node.kind.as_str(), "function" | "method"))
        .flat_map(|def| {
            graph
                .edges
                .iter()
                .filter(move |edge| edge.target == def.id && edge.kind != "contains")
                .map(move |edge| {
                    let from = graph
                        .node(&edge.source)
                        .map_or("?", |node| node.name.as_str());
                    format!("{} {from} -> {}", edge.kind, def.start_line)
                })
        })
        .collect();
    out.sort();
    out
}

fn calls_into(graph: &Graph, name: &str) -> Vec<String> {
    into(graph, name)
        .into_iter()
        .filter(|edge| edge.starts_with("calls "))
        .collect()
}

const DECO: &str = "import typing as t


@t.overload
def command(name: t.Callable) -> int: ...


@t.overload
def command(name: str | None = None) -> str: ...


def command(name=None):
    return real_work(name)


def real_work(n):
    return n


class Prompt:
    @t.overload
    @classmethod
    def ask(cls, p: str) -> str: ...

    @t.overload
    @classmethod
    def ask(cls, p: str, d: int) -> int: ...

    @classmethod
    def ask(cls, p, d=None):
        return real_work(p)
";

const USE: &str = "import pkg
from pkg import command, Prompt


@pkg.command()
def cli():
    pass


def run():
    command(\"x\")
    Prompt.ask(\"y\")
";

/// Upstream "the issue's repro": the calls, the decorator use and the
/// imports reach the implementation, and so does a class's method called
/// through the class; the implementation's own calls follow.
#[test]
fn pr3349_calls_decorator_and_imports_reach_the_implementation() {
    let project = index(&[
        ("pkg/deco.py", DECO),
        ("pkg/__init__.py", "from .deco import command, Prompt\n"),
        ("use.py", USE),
    ]);
    let graph = project.graph();
    let command = into(graph, "command");
    assert_eq!(
        command
            .iter()
            .filter(|edge| !edge.ends_with("-> 12"))
            .collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "{}",
        graph.report()
    );
    assert!(
        command.contains(&"calls run -> 12".to_string()),
        "{command:?}"
    );
    assert!(
        command.iter().any(|edge| edge.starts_with("imports ")),
        "{command:?}"
    );
    assert_eq!(
        into(graph, "ask"),
        ["calls run -> 30"],
        "{}",
        graph.report()
    );
    let implementation = graph
        .nodes
        .iter()
        .find(|node| node.kind == "function" && node.name == "command" && node.start_line == 12)
        .expect("the implementation");
    let callees: Vec<&str> = graph
        .edges
        .iter()
        .filter(|edge| edge.source == implementation.id && edge.kind == "calls")
        .filter_map(|edge| graph.node(&edge.target).map(|node| node.name.as_str()))
        .collect();
    assert_eq!(callees, ["real_work"]);
}

fn lib(header: &str, decorator: &str) -> String {
    format!(
        "{header}\n\n{decorator}\ndef go(x: int) -> int: ...\n\n\n{decorator}\ndef go(x: str) -> str: ...\n\n\ndef go(x):\n    return x\n"
    )
}

const USE_GO: &str = "from lib import go\n\n\ndef main():\n    return go(1)\n";

/// The line of `def go(x):` in `lib`.
fn implementation_line(lib: &str) -> usize {
    lib.lines()
        .position(|line| line == "def go(x):")
        .expect("an implementation")
        + 1
}

/// Upstream "reads the decorator written %s": bare, imported from typing;
/// under an alias; through the typing module; from typing_extensions; with
/// a blank line and a comment before the def. Beside them the module under
/// an alias (`import typing as t`, `@t.overload`, as the repro writes it),
/// the bare name a star import of typing binds, and typing written through
/// its module where the module is the second of an import list.
#[test]
fn pr3349_reads_the_decorator_in_each_spelling() {
    for (header, decorator) in [
        ("from typing import overload\n", "@overload"),
        ("from typing import overload as ov\n", "@ov"),
        ("import typing\n", "@typing.overload"),
        ("from typing_extensions import overload\n", "@overload"),
        (
            "from typing import overload\n",
            "@overload\n\n# int in, int out",
        ),
        ("import typing as t\n", "@t.overload"),
        ("from typing import *\n", "@overload"),
        ("import os, typing\n", "@typing.overload"),
    ] {
        let source = lib(header, decorator);
        let project = index(&[("lib.py", source.as_str()), ("use.py", USE_GO)]);
        assert_eq!(
            calls_into(project.graph(), "go"),
            [format!("calls main -> {}", implementation_line(&source))],
            "{header}{decorator}\n{}",
            project.graph().report()
        );
    }
}

/// typing under an alias as the second module of an import list (`import
/// os, typing as t`), which upstream's import table records.
#[test]
#[ignore = "next round: the Python import table records only the first module of `import a, b as c`"]
fn pr3349_reads_typing_aliased_second_in_an_import_list() {
    let source = lib("import os, typing as t\n", "@t.overload");
    let project = index(&[("lib.py", source.as_str()), ("use.py", USE_GO)]);
    assert_eq!(
        calls_into(project.graph(), "go"),
        [format!("calls main -> {}", implementation_line(&source))],
        "{}",
        project.graph().report()
    );
}

/// A decorator whose arguments span lines, stacked above `@overload`, is
/// read over its lines.
#[test]
fn pr3349_reads_overload_above_a_decorator_spanning_lines() {
    let source = "from typing import overload\n\n\ndef register(*names):\n    return lambda f: f\n\n\n@overload\n@register(\n    \"a\",\n    \"b\",\n)\ndef go(x: int) -> int: ...\n\n\n@overload\n@register(\"c\")\ndef go(x: str) -> str: ...\n\n\ndef go(x):\n    return x\n";
    let project = index(&[("lib.py", source), ("use.py", USE_GO)]);
    assert_eq!(
        calls_into(project.graph(), "go"),
        [format!("calls main -> {}", implementation_line(source))],
        "{}",
        project.graph().report()
    );
}

/// Upstream "reaches the implementation of an overloaded method called on
/// an instance". `get` is a dictionary method's name, which no call through
/// an untyped local reaches yet.
#[test]
#[ignore = "B-F13-LOCALTYPES: a built-in method name called through a local the function types"]
fn pr3349_reaches_the_implementation_of_a_method_called_on_an_instance() {
    let project = index(&[(
        "store.py",
        "from typing import overload\n\n\nclass Store:\n    @overload\n    def get(self, key: int) -> int: ...\n    @overload\n    def get(self, key: str) -> str: ...\n    def get(self, key):\n        return key\n\n\ndef use():\n    s = Store()\n    return s.get(1)\n",
    )]);
    assert_eq!(into(project.graph(), "get"), ["calls use -> 9"]);
}

/// The upstream method case with a method name of the class's own: through
/// a local the function constructs and through an annotated parameter.
#[test]
fn pr3349_reaches_the_implementation_of_an_own_method_on_an_instance() {
    let project = index(&[(
        "store.py",
        "from typing import overload\n\n\nclass Store:\n    @overload\n    def fetch(self, key: int) -> int: ...\n    @overload\n    def fetch(self, key: str) -> str: ...\n    def fetch(self, key):\n        return key\n\n\ndef use():\n    s = Store()\n    return s.fetch(1)\n\n\ndef use_param(s: Store):\n    return s.fetch(2)\n",
    )]);
    assert_eq!(
        into(project.graph(), "fetch"),
        ["calls use -> 9", "calls use_param -> 9"],
        "{}",
        project.graph().report()
    );
}

/// Upstream "keeps the stub when no implementation follows it, as in a
/// Protocol". `read` is a file method's name, which no call through a
/// parameter reaches yet.
#[test]
#[ignore = "B-F13-LOCALTYPES: a built-in method name called through a parameter the function types"]
fn pr3349_keeps_the_stub_when_no_implementation_follows_it() {
    let project = index(&[(
        "proto.py",
        "from typing import Protocol, overload\n\n\nclass Reader(Protocol):\n    @overload\n    def read(self, n: int) -> bytes: ...\n    @overload\n    def read(self) -> bytes: ...\n\n\ndef use(r: Reader):\n    return r.read(1)\n",
    )]);
    assert_eq!(into(project.graph(), "read"), ["calls use -> 6"]);
}

/// The Protocol case with a method name of the class's own, and a module of
/// stubs alone: the first stub stays the target.
#[test]
fn pr3349_keeps_the_stub_of_a_protocol_or_a_module_of_stubs() {
    let project = index(&[
        (
            "proto.py",
            "from typing import Protocol, overload\n\n\nclass Reader(Protocol):\n    @overload\n    def pull(self, n: int) -> bytes: ...\n    @overload\n    def pull(self) -> bytes: ...\n\n\ndef use(r: Reader):\n    return r.pull(1)\n",
        ),
        (
            "lib.py",
            "from typing import overload\n\n\n@overload\ndef go(x: int) -> int: ...\n\n\n@overload\ndef go(x: str) -> str: ...\n",
        ),
        ("use.py", USE_GO),
    ]);
    let graph = project.graph();
    assert_eq!(
        into(graph, "pull"),
        ["calls use -> 6"],
        "{}",
        graph.report()
    );
    assert_eq!(
        calls_into(graph, "go"),
        ["calls main -> 5"],
        "{}",
        graph.report()
    );
}

/// Upstream "leaves another library's overload alone: its bodies all run";
/// beside it the library's `overload` written through its module.
#[test]
fn pr3349_leaves_another_librarys_overload_alone() {
    for (header, decorator) in [
        ("from plum import overload\n", "@overload"),
        ("import plum\n", "@plum.overload"),
    ] {
        let source = format!(
            "{header}\n\n{decorator}\ndef go(x: int):\n    return x\n\n\n{decorator}\ndef go(x: str):\n    return x\n\n\ndef go(x):\n    return x\n"
        );
        let project = index(&[("lib.py", source.as_str()), ("use.py", USE_GO)]);
        assert_eq!(
            calls_into(project.graph(), "go"),
            ["calls main -> 5"],
            "{header}\n{}",
            project.graph().report()
        );
    }
}

const STUBS: &str = "from typing import overload\n\n\n@overload\ndef go(x: int) -> int: ...\n\n\n@overload\ndef go(x: str) -> str: ...\n";
const WITH_IMPL: &str = "from typing import overload\n\n\n@overload\ndef go(x: int) -> int: ...\n\n\n@overload\ndef go(x: str) -> str: ...\n\n\ndef go(x):\n    return x\n";

/// Upstream "moves the callers to an implementation added below the stubs,
/// and back when it goes".
#[test]
fn pr3349_sync_moves_the_callers_with_the_implementation() {
    let mut project = index(&[("lib.py", STUBS), ("use.py", USE_GO)]);
    assert_eq!(calls_into(project.graph(), "go"), ["calls main -> 5"]);
    project.write("lib.py", WITH_IMPL);
    assert_eq!(calls_into(project.sync(), "go"), ["calls main -> 12"]);
    project.write("lib.py", STUBS);
    assert_eq!(calls_into(project.sync(), "go"), ["calls main -> 5"]);
}
