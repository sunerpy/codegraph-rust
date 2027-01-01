//! The module a Python import statement names.
//!
//! `import X` and the `X` of `from X import y` name a module or a package,
//! never a symbol: `from app import email` is no use of a variable named
//! `app` (upstream `python-from-import-module-name.test.ts`, `4f222a3d`
//! #2603), and `import time` is the standard library's module, not a project
//! function named `time` (upstream `python-import-module-target.test.ts`,
//! `ffaaf6f2` #3331). The module links the importing file to the module's
//! file, or to the package's `__init__.py` (upstream
//! `python-from-import-module-file.test.ts` and the assertions
//! `python-module-resolution.test.ts` gained, `23a80a84` #2823): a dotted
//! one, and a relative one (`from .models import User`, `from . import
//! views`). An undotted absolute module links the project root's module or
//! package of its name (`import config`, `from app import email`), and no
//! file below the root until the package roots say which file it is: a
//! path's suffix takes `tests/fixtures/json.py` for the standard library's
//! `json`; those upstream cases are ignored until then. A name a
//! from-import takes that is a submodule links the submodule's file, under
//! an alias too (`from pkg import module as mod_alias`), unless the package
//! binds that name itself.
//!
//! Each upstream case is a project of its own, as it is upstream, except
//! where one project holds several importers of the same modules.

use super::support::{Graph, Indexed, Project};

/// `kind:name@file` of every target of an `imports` edge out of `file`'s
/// file node or a function in it, sorted (upstream `importsOf`).
fn imports_of(graph: &Graph, file: &str) -> Vec<String> {
    let sources: Vec<&str> = graph
        .nodes
        .iter()
        .filter(|node| node.file_path == file && matches!(node.kind.as_str(), "file" | "function"))
        .map(|node| node.id.as_str())
        .collect();
    assert!(
        sources.iter().any(|id| *id == format!("file:{file}")),
        "{file} should be indexed\n{}",
        graph.report()
    );
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "imports" && sources.contains(&edge.source.as_str()))
        .filter_map(|edge| {
            let target = graph.node(&edge.target)?;
            Some(format!(
                "{}:{}@{}",
                target.kind, target.name, target.file_path
            ))
        })
        .collect();
    out.sort();
    out
}

fn index(files: &[(&str, &str)]) -> Indexed {
    let mut project = Project::new();
    for (path, source) in files {
        project = project.file(path, source);
    }
    project.index()
}

#[track_caller]
fn assert_imports(graph: &Graph, file: &str, want: &[&str]) {
    assert_eq!(imports_of(graph, file), want, "{file}\n{}", graph.report());
}

// ----- the module of a from-import is never a symbol (#2603) ---------------

const EMAIL_PKG: [(&str, &str); 2] = [
    ("app/__init__.py", ""),
    ("app/email.py", "def send():\n    return 1\n"),
];

/// Upstream "does not link a variable named like the package", both arms: a
/// variable `app` in the package, and one at the project root.
#[test]
fn pr2603_from_import_module_links_no_variable_named_like_the_package() {
    for extra in [
        ("app/main.py", "app = object()\n"),
        ("server.py", "app = object()\n"),
    ] {
        let mut files = EMAIL_PKG.to_vec();
        files.push(extra);
        files.push((
            "tests/test_email.py",
            "from app import email\n\n\ndef test_send():\n    email.send()\n",
        ));
        let project = index(&files);
        let out = imports_of(project.graph(), "tests/test_email.py");
        assert!(
            !out.iter().any(|edge| edge.starts_with("variable:")),
            "{extra:?}: {out:?}"
        );
        assert!(
            out.iter().any(|edge| edge == "file:email.py@app/email.py"),
            "{extra:?}: {out:?}"
        );
    }
}

/// Upstream "does not link a variable for a from-import": the statement
/// split after its module or after `from`, and one under `if
/// TYPE_CHECKING:`.
#[test]
fn pr2603_from_import_module_split_or_guarded_links_no_variable() {
    for code in [
        "from app \\\n    import email\n",
        "from \\\n    app import email\n",
        "from typing import TYPE_CHECKING\n\nif TYPE_CHECKING:\n    from app import email\n",
    ] {
        let mut files = EMAIL_PKG.to_vec();
        files.push(("app/main.py", "app = object()\n"));
        files.push(("tests/test_email.py", code));
        let project = index(&files);
        let out = imports_of(project.graph(), "tests/test_email.py");
        assert!(
            !out.iter().any(|edge| edge.starts_with("variable:")),
            "{code:?}: {out:?}"
        );
    }
}

/// Upstream "keeps an imported name that is a variable".
#[test]
fn pr2603_from_import_keeps_an_imported_variable() {
    let mut files = EMAIL_PKG.to_vec();
    files.push(("app/main.py", "app = object()\n"));
    files.push(("run.py", "from app.main import app\n"));
    let project = index(&files);
    let out = imports_of(project.graph(), "run.py");
    assert!(
        out.iter().any(|edge| edge == "variable:app@app/main.py"),
        "{out:?}"
    );
}

/// The research probe `b63-from-import-module-not-variable` and D's
/// `sk1-b63-module-ref-variable`: beside a FastAPI-style `app = FastAPI()`,
/// `from app import email` links the package and the submodule, and the
/// variable never.
#[test]
fn b63_from_import_module_links_the_package_not_the_variable() {
    let project = index(&[
        ("main.py", "class FastAPI:\n    pass\n\n\napp = FastAPI()\n"),
        ("app/__init__.py", ""),
        ("app/email.py", "def send(to):\n    return to\n"),
        (
            "notify.py",
            "from app import email\n\n\ndef go():\n    return email.send(1)\n",
        ),
    ]);
    assert_imports(
        project.graph(),
        "notify.py",
        &[
            "file:__init__.py@app/__init__.py",
            "file:email.py@app/email.py",
        ],
    );
}

// ----- the module of `import X` is never a symbol (#3331) ------------------

const CLOCK: &str = "def time():\n    return 0\n";

/// Upstream "the issue's repro": `import time` links no project function
/// named `time`, and nothing else reaches that function.
#[test]
fn pr3331_import_time_links_no_project_function() {
    let project = index(&[
        ("clock.py", CLOCK),
        (
            "use.py",
            "import time\n\ndef wait():\n    time.sleep(0.1)\n    return time.monotonic()\n",
        ),
    ]);
    let graph = project.graph();
    assert_imports(graph, "use.py", &[]);
    let time = graph.nodes_named("function", "time");
    assert_eq!(time.len(), 1, "{}", graph.report());
    let incoming: Vec<&str> = graph
        .edges
        .iter()
        .filter(|edge| edge.target == time[0].id && edge.kind != "contains")
        .map(|edge| edge.kind.as_str())
        .collect();
    assert_eq!(incoming, Vec::<&str>::new(), "{}", graph.report());
}

/// Upstream "nor does `import %s`" for `json`, `copy`, `random` and
/// `logging`, the four importers in one project.
#[test]
fn pr3331_import_of_a_library_module_links_no_project_function() {
    let modules = ["json", "copy", "random", "logging"];
    let helpers: String = modules
        .iter()
        .map(|name| format!("def {name}():\n    return 0\n\n\n"))
        .collect();
    let users: Vec<(String, String)> = modules
        .iter()
        .map(|name| {
            (
                format!("use_{name}.py"),
                format!("import {name}\n\n\ndef go():\n    return {name}.x()\n"),
            )
        })
        .collect();
    let mut files: Vec<(&str, &str)> = vec![("helpers.py", helpers.as_str())];
    files.extend(
        users
            .iter()
            .map(|(path, code)| (path.as_str(), code.as_str())),
    );
    let project = index(&files);
    for (path, _) in &users {
        assert_imports(project.graph(), path, &[]);
    }
}

/// Upstream "nor does an import statement written %s": aliased, the second
/// of a list, after a semicolon, inside a function, after a compound
/// statement's `:`, and continued from the line above, the six importers in
/// one project.
#[test]
fn pr3331_import_statement_forms_link_no_project_function() {
    let forms = [
        ("use_aliased.py", "import time as t\n"),
        ("use_list.py", "import os, time\n"),
        ("use_semicolon.py", "x = 1; import time\n"),
        (
            "use_function.py",
            "def wait():\n    import time\n    return time.monotonic()\n",
        ),
        ("use_compound.py", "if True: import time\n"),
        ("use_continued.py", "import os, \\\n    time\n"),
    ];
    let mut files = vec![("clock.py", CLOCK)];
    files.extend(forms);
    let project = index(&files);
    for (path, _) in forms {
        let out = imports_of(project.graph(), path);
        assert!(
            !out.iter().any(|edge| edge.starts_with("function:")),
            "{path}: {out:?}\n{}",
            project.graph().report()
        );
    }
}

/// Upstream "still links an import of a project module to its file".
#[test]
fn pr3331_import_of_a_project_module_links_its_file() {
    let project = index(&[
        ("clock.py", CLOCK),
        ("pkg/__init__.py", ""),
        ("pkg/timing.py", "def time():\n    return 0\n"),
        (
            "use.py",
            "import pkg.timing\n\n\ndef go():\n    return pkg.timing.time()\n",
        ),
    ]);
    let out = imports_of(project.graph(), "use.py");
    assert!(
        out.iter()
            .any(|edge| edge == "file:timing.py@pkg/timing.py"),
        "{out:?}"
    );
    assert!(
        !out.iter().any(|edge| edge.starts_with("function:")),
        "{out:?}"
    );
}

/// Upstream "keeps the function a from-import takes by that name".
#[test]
fn pr3331_from_import_keeps_the_function_it_takes() {
    let project = index(&[
        ("clock.py", CLOCK),
        (
            "use.py",
            "from clock import time\n\n\ndef go():\n    return time()\n",
        ),
    ]);
    let out = imports_of(project.graph(), "use.py");
    assert!(
        out.iter().any(|edge| edge == "function:time@clock.py"),
        "{out:?}"
    );
}

// ----- the module of a from-import links its file (#2823) ------------------

const LOADER: &str = "class Registry:\n    def get(self, k):\n        return k\n\n\ndef load_registry():\n    return Registry()\n";

/// Upstream "links a top-level module at the project root, as `import
/// loader` does".
#[test]
fn pr2823_from_import_links_a_root_module() {
    let project = index(&[
        ("loader.py", LOADER),
        (
            "packs.py",
            "from loader import Registry, load_registry\n\n\ndef use():\n    return load_registry()\n",
        ),
        (
            "plain.py",
            "import loader\n\n\ndef use():\n    return loader.load_registry()\n",
        ),
    ]);
    let graph = project.graph();
    assert_imports(
        graph,
        "packs.py",
        &[
            "class:Registry@loader.py",
            "file:loader.py@loader.py",
            "function:load_registry@loader.py",
        ],
    );
    assert_imports(graph, "plain.py", &["file:loader.py@loader.py"]);
}

/// Upstream "links a top-level package to its __init__.py, as a dotted
/// from-import links its package".
#[test]
fn pr2823_from_import_links_a_top_level_package() {
    let project = index(&[
        ("pkg/__init__.py", "def helper():\n    return 1\n"),
        ("pkg/sub/__init__.py", "def deep():\n    return 2\n"),
        (
            "app.py",
            "from pkg import helper\nfrom pkg.sub import deep\n",
        ),
    ]);
    assert_imports(
        project.graph(),
        "app.py",
        &[
            "file:__init__.py@pkg/__init__.py",
            "file:__init__.py@pkg/sub/__init__.py",
            "function:deep@pkg/sub/__init__.py",
            "function:helper@pkg/__init__.py",
        ],
    );
}

/// Upstream "finds the module from the package roots, as in a src layout".
#[test]
#[ignore = "B-F13-ROOTS: the package roots a pyproject.toml declares"]
fn pr2823_from_import_finds_the_module_from_the_package_roots() {
    let project = index(&[
        ("pyproject.toml", "[project]\nname = \"app\"\n"),
        ("src/app/__init__.py", "def helper():\n    return 1\n"),
        (
            "tests/test_app.py",
            "from app import helper\n\n\ndef test_helper():\n    assert helper() == 1\n",
        ),
    ]);
    assert_imports(
        project.graph(),
        "tests/test_app.py",
        &[
            "file:__init__.py@src/app/__init__.py",
            "function:helper@src/app/__init__.py",
        ],
    );
}

/// Upstream "links a module named on a continuation line of the statement".
#[test]
fn pr2823_from_import_links_a_module_named_on_a_continuation_line() {
    let project = index(&[
        ("loader.py", LOADER),
        ("packs.py", "from \\\n    loader import Registry\n"),
    ]);
    assert_imports(
        project.graph(),
        "packs.py",
        &["class:Registry@loader.py", "file:loader.py@loader.py"],
    );
}

/// Upstream "links nothing for a module from outside the project, even one
/// a nested file is named like".
#[test]
#[ignore = "B-F13-ROOTS: a module found from the package roots, not by its path's suffix"]
fn pr2823_outside_module_links_nothing_beside_a_nested_namesake() {
    let project = index(&[
        ("tests/fixtures/requests.py", "class Session:\n    pass\n"),
        (
            "client.py",
            "from requests import Session\nimport requests\n",
        ),
    ]);
    assert_imports(project.graph(), "client.py", &[]);
}

/// Upstream "keeps a submodule the statement imports by name".
#[test]
fn pr2823_from_import_keeps_a_submodule_it_imports_by_name() {
    let project = index(&[
        ("pkg/__init__.py", ""),
        ("pkg/loader.py", LOADER),
        ("app.py", "from pkg import loader\n"),
    ]);
    assert_imports(
        project.graph(),
        "app.py",
        &[
            "file:__init__.py@pkg/__init__.py",
            "file:loader.py@pkg/loader.py",
        ],
    );
}

/// Upstream "links the module once it is added, on sync as on a fresh
/// index".
#[test]
fn pr2823_sync_links_a_module_added_later() {
    let mut project = index(&[("packs.py", "from loader import Registry\n")]);
    assert_imports(project.graph(), "packs.py", &[]);
    project.write("loader.py", LOADER);
    let synced = imports_of(project.sync(), "packs.py");
    let fresh = index(&[
        ("packs.py", "from loader import Registry\n"),
        ("loader.py", LOADER),
    ]);
    assert_eq!(synced, imports_of(fresh.graph(), "packs.py"));
    assert_eq!(
        synced,
        ["class:Registry@loader.py", "file:loader.py@loader.py"]
    );
}

// ----- `python-module-resolution.test.ts`, the module edges #2823 added ----

/// `targets(file, file, 'imports')` there: `name@file` of each target.
fn named_imports(graph: &Graph, file: &str) -> Vec<String> {
    imports_of(graph, file)
        .into_iter()
        .map(|edge| {
            edge.split_once(':')
                .map_or(edge.clone(), |(_, rest)| rest.to_string())
        })
        .collect()
}

/// "never binds a name imported from %s to a same-named project symbol
/// (#2566)", its four arms: the importer of `analysis` links
/// `analysis.py` itself beside its `summary`. The half about the name
/// `analysis.py` imports from outside (no edge, no cycle) is #2566's.
#[test]
fn pr2823_from_import_module_beside_the_name_it_takes() {
    for (import_line, name, decl) in [
        (
            "from scipy import stats",
            "stats",
            "stats = summary([1, 2, 3])\n",
        ),
        (
            "from scipy import stats",
            "stats",
            "def stats():\n    return 1\n",
        ),
        ("from os import path", "path", "path = summary([1])\n"),
        ("from scipy import stats as st", "st", "st = summary([1])\n"),
    ] {
        let analysis = format!(
            "{import_line}\n\n\ndef summary(values):\n    return {name}.describe(values)\n"
        );
        let report = format!("from analysis import summary\n\n{decl}");
        let project = index(&[
            ("analysis.py", analysis.as_str()),
            ("report.py", report.as_str()),
        ]);
        assert_eq!(
            named_imports(project.graph(), "report.py"),
            ["analysis.py@analysis.py", "summary@analysis.py"],
            "{import_line}\n{}",
            project.graph().report()
        );
    }
}

/// "from P import N: the package attribute before the submodule", the
/// package's own edge in its three cases; which of the attribute and the
/// submodule the name takes is the package roots' rule.
#[test]
fn pr2823_from_import_of_a_package_links_its_init() {
    let attribute = index(&[
        ("pkg/__init__.py", "def f():\n    return 0\n"),
        ("pkg/f.py", "X = 1\n"),
        ("main.py", "from pkg import f\n\n\ndef main():\n    f()\n"),
    ]);
    assert!(
        named_imports(attribute.graph(), "main.py")
            .contains(&"__init__.py@pkg/__init__.py".to_string()),
        "{}",
        attribute.graph().report()
    );
    let reexport = index(&[
        ("pkg/__init__.py", "from .impl import thing\n"),
        ("pkg/impl.py", "def thing():\n    return 1\n"),
        ("pkg/thing/__init__.py", ""),
        (
            "main.py",
            "from pkg import thing\n\n\ndef main():\n    thing()\n",
        ),
    ]);
    assert!(
        named_imports(reexport.graph(), "main.py")
            .contains(&"__init__.py@pkg/__init__.py".to_string()),
        "{}",
        reexport.graph().report()
    );
    let submodule = index(&[
        ("pkg/__init__.py", "X = 1\n"),
        ("pkg/f.py", "def g():\n    return 1\n"),
        ("main.py", "from pkg import f\n\n\ndef main():\n    f.g()\n"),
    ]);
    assert_eq!(
        named_imports(submodule.graph(), "main.py"),
        ["__init__.py@pkg/__init__.py", "f.py@pkg/f.py"],
        "{}",
        submodule.graph().report()
    );
    assert!(
        submodule
            .graph()
            .edges_matching("function main", "calls", "function g @pkg/f.py")
            .len()
            == 1,
        "{}",
        submodule.graph().report()
    );
}

// ----- relative modules and aliased submodules (G23) -----------------------

/// A relative from-import's module is a file of the importer's package:
/// `.models` beside it, `..` the package above, `.` its own package's
/// `__init__.py`.
#[test]
fn g23_relative_from_import_links_its_module_file() {
    let project = index(&[
        ("pkg/__init__.py", "from .models import User\n"),
        ("pkg/models.py", "class User:\n    pass\n"),
        (
            "pkg/sub/__init__.py",
            "from .. import models\nfrom ..models import User\n",
        ),
        ("pkg/sub/leaf.py", "from . import helpers\n"),
        ("pkg/sub/helpers.py", "def h():\n    return 1\n"),
    ]);
    let graph = project.graph();
    assert_imports(
        graph,
        "pkg/__init__.py",
        &["class:User@pkg/models.py", "file:models.py@pkg/models.py"],
    );
    assert_imports(
        graph,
        "pkg/sub/__init__.py",
        &[
            "class:User@pkg/models.py",
            "file:__init__.py@pkg/__init__.py",
            "file:models.py@pkg/models.py",
            "file:models.py@pkg/models.py",
        ],
    );
    assert_imports(
        graph,
        "pkg/sub/leaf.py",
        &[
            "file:__init__.py@pkg/sub/__init__.py",
            "file:helpers.py@pkg/sub/helpers.py",
        ],
    );
}

/// `.` is the importer's package, never a module beside the package's
/// folder: `pkg.py` next to `pkg/` is another module.
#[test]
fn g23_dot_is_the_package_not_a_module_named_like_its_folder() {
    let project = index(&[
        ("pkg.py", "def helper():\n    return 0\n"),
        ("pkg/__init__.py", "def helper():\n    return 1\n"),
        ("pkg/main.py", "from . import helper\n"),
    ]);
    assert_imports(
        project.graph(),
        "pkg/main.py",
        &[
            "file:__init__.py@pkg/__init__.py",
            "function:helper@pkg/__init__.py",
        ],
    );
}

/// A submodule a from-import takes under an alias links the submodule's
/// file, as it does unaliased, and the statement's module its package.
#[test]
fn g23_aliased_submodule_links_the_submodule() {
    let project = index(&[
        ("pkg/__init__.py", ""),
        ("pkg/module.py", "def m():\n    return 1\n"),
        ("pkg/helpers.py", "def h1():\n    return 1\n"),
        (
            "pkg/main.py",
            "from . import helpers as h\n\n\ndef go():\n    return h.h1()\n",
        ),
        ("aliases.py", "from pkg import module as mod_alias\n"),
    ]);
    let graph = project.graph();
    assert_imports(
        graph,
        "aliases.py",
        &[
            "file:__init__.py@pkg/__init__.py",
            "file:module.py@pkg/module.py",
        ],
    );
    assert_imports(
        graph,
        "pkg/main.py",
        &[
            "file:__init__.py@pkg/__init__.py",
            "file:helpers.py@pkg/helpers.py",
        ],
    );
}

/// A module and a package of one name: the module answers, as the names the
/// statement imports bind it (the sync matrix's W7-27b cases).
#[test]
fn g23_module_answers_before_a_same_named_package() {
    let project = index(&[
        ("pkg/__init__.py", ""),
        ("pkg/util.py", "def helper():\n    return 2\n"),
        ("pkg/util/__init__.py", "def helper():\n    return 1\n"),
        ("pkg/main.py", "from .util import helper\n"),
        ("app.py", "from pkg.util import helper\n"),
    ]);
    let graph = project.graph();
    assert_imports(
        graph,
        "pkg/main.py",
        &["file:util.py@pkg/util.py", "function:helper@pkg/util.py"],
    );
    assert_imports(
        graph,
        "app.py",
        &["file:util.py@pkg/util.py", "function:helper@pkg/util.py"],
    );
}

// ----- what the package binds before a submodule (#1921) -----------------

/// `imports_of(file)` holds `want` and not `never`.
#[track_caller]
fn assert_takes(graph: &Graph, file: &str, want: &str, never: &str) {
    let out = imports_of(graph, file);
    assert!(
        out.iter().any(|edge| edge == want) && !out.iter().any(|edge| edge == never),
        "{file}: want {want}, never {never}: {out:?}\n{}",
        graph.report()
    );
}

/// Upstream "from P import N: the package attribute before the submodule"
/// (`6fe9dc12` #1921), the name each import takes: what the package's
/// `__init__.py` defines (absolute and relative), re-exports, or assigns,
/// bound as itself or under an alias, before a submodule or subpackage of
/// that name, as CPython's `_handle_fromlist` reads the package's attribute
/// first.
#[test]
fn pr1921_from_import_takes_the_package_attribute_before_the_submodule() {
    let project = index(&[
        ("pkg/__init__.py", "def f():\n    return 0\n"),
        ("pkg/f.py", "X = 1\n"),
        ("pkg/sub/__init__.py", "def f():\n    return 0\n"),
        ("pkg/sub/f.py", "X = 1\n"),
        ("pkg/a/__init__.py", ""),
        (
            "pkg/a/m.py",
            "from ..sub import f\n\n\ndef main():\n    f()\n",
        ),
        ("rx/__init__.py", "from .impl import thing\n"),
        ("rx/impl.py", "def thing():\n    return 1\n"),
        ("rx/thing/__init__.py", ""),
        ("foo/__init__.py", "from .bar import bar\n"),
        ("foo/bar.py", "def bar():\n    return 1\n"),
        ("lib/__init__.py", ""),
        ("lib/sub/__init__.py", "mod = 5\n"),
        ("lib/sub/mod.py", "Y = 1\n"),
        ("main.py", "from pkg import f\n\n\ndef main():\n    f()\n"),
        ("alias.py", "from pkg import f as g\n"),
        ("reexport.py", "from rx import thing\n"),
        ("bar_alias.py", "from foo import bar as b\n"),
        ("mod_alias.py", "from lib.sub import mod as mm\n"),
    ]);
    let graph = project.graph();
    assert_takes(
        graph,
        "main.py",
        "function:f@pkg/__init__.py",
        "file:f.py@pkg/f.py",
    );
    assert_takes(
        graph,
        "alias.py",
        "function:f@pkg/__init__.py",
        "file:f.py@pkg/f.py",
    );
    assert_takes(
        graph,
        "pkg/a/m.py",
        "function:f@pkg/sub/__init__.py",
        "file:f.py@pkg/sub/f.py",
    );
    assert_takes(
        graph,
        "reexport.py",
        "function:thing@rx/impl.py",
        "file:__init__.py@rx/thing/__init__.py",
    );
    assert_takes(
        graph,
        "bar_alias.py",
        "function:bar@foo/bar.py",
        "file:bar.py@foo/bar.py",
    );
    assert_takes(
        graph,
        "mod_alias.py",
        "variable:mod@lib/sub/__init__.py",
        "file:mod.py@lib/sub/mod.py",
    );
}

/// Upstream "still binds the submodule when the package does not bind the
/// name", and a package that imports the submodule itself (`from . import
/// f`, `import dotted.f`, which binds `dotted`), whose attribute is the
/// submodule.
#[test]
fn pr1921_from_import_takes_the_submodule_the_package_does_not_rebind() {
    let project = index(&[
        ("pkg/__init__.py", "X = 1\n"),
        ("pkg/f.py", "def g():\n    return 1\n"),
        ("own/__init__.py", "from . import f\n"),
        ("own/f.py", "def g():\n    return 1\n"),
        ("dotted/__init__.py", "import dotted.f\n"),
        ("dotted/f.py", "def g():\n    return 1\n"),
        ("main.py", "from pkg import f\n\n\ndef main():\n    f.g()\n"),
        ("own_user.py", "from own import f as h\n"),
        ("dotted_user.py", "from dotted import f\n"),
    ]);
    let graph = project.graph();
    assert_takes(
        graph,
        "main.py",
        "file:f.py@pkg/f.py",
        "variable:X@pkg/__init__.py",
    );
    assert_eq!(
        graph
            .edges_matching("function main", "calls", "function g @pkg/f.py")
            .len(),
        1,
        "{}",
        graph.report()
    );
    assert_takes(
        graph,
        "own_user.py",
        "file:f.py@own/f.py",
        "function:g@own/f.py",
    );
    assert_takes(
        graph,
        "dotted_user.py",
        "file:f.py@dotted/f.py",
        "function:g@dotted/f.py",
    );
}

/// A package that imports its own submodules by its absolute name (redash's
/// `from redash import settings` in `redash/__init__.py`, `from redash.cli
/// import users` in `redash/cli/__init__.py`, a package below a folder that
/// is no package), whose attributes are those submodules: an importer, the
/// package itself included, takes the submodule, never a namesake elsewhere.
#[test]
fn pr1921_from_import_takes_the_submodule_the_package_imports_by_its_name() {
    let project = index(&[
        ("app/__init__.py", "from app import settings\n"),
        ("app/settings/__init__.py", "DEBUG = 1\n"),
        ("app/conf.py", "settings = object()\n"),
        (
            "app/cli/__init__.py",
            "from app.cli import (\n    users,\n)\n",
        ),
        ("app/cli/users.py", "def add():\n    return 1\n"),
        ("site/web/__init__.py", "from web import views\n"),
        ("site/web/views.py", "def index():\n    return 1\n"),
        ("run.py", "from app import settings\n"),
        ("site/serve.py", "from web import views\n"),
    ]);
    let graph = project.graph();
    assert_takes(
        graph,
        "run.py",
        "file:__init__.py@app/settings/__init__.py",
        "variable:settings@app/conf.py",
    );
    assert_takes(
        graph,
        "app/cli/__init__.py",
        "file:users.py@app/cli/users.py",
        "function:add@app/cli/users.py",
    );
    assert_takes(
        graph,
        "site/serve.py",
        "file:views.py@site/web/views.py",
        "function:index@site/web/views.py",
    );
}

/// The package binds a name only where its attribute is found, as upstream's
/// `pythonPackageBinds` asks `findExportedSymbol`: a from-import of a module
/// outside the project (`from django.conf import settings`), a re-export
/// whose module defines no such name, a plain `import logging` (no
/// re-export), one inside `try` / `except`, and a re-export of a submodule
/// of another package (`from .core import utils`) bind nothing, so the
/// submodule of that name answers, never a namesake elsewhere; a class the
/// package defines still answers before its submodule. Each statement's
/// module links the package once.
#[test]
fn pr1921_from_import_takes_the_submodule_where_the_package_binding_finds_nothing() {
    let project = index(&[
        ("outside/__init__.py", "from django.conf import settings\n"),
        ("outside/settings.py", "DEBUG = 1\n"),
        ("other/__init__.py", ""),
        ("other/conf.py", "settings = {}\n"),
        ("missing/__init__.py", "from .impl import name\n"),
        ("missing/impl.py", "def other():\n    return 0\n"),
        ("missing/name.py", "def n():\n    return 0\n"),
        ("lib/__init__.py", ""),
        ("lib/x.py", "def name():\n    return 0\n"),
        ("plain/__init__.py", "import logging\nimport yaml\n"),
        ("plain/logging.py", "def log():\n    return 0\n"),
        ("plain/yaml.py", "def load():\n    return 0\n"),
        (
            "guarded/__init__.py",
            "try:\n    import simplejson as json\nexcept ImportError:\n    import json\n\n\nclass Thing:\n    pass\n",
        ),
        ("guarded/json.py", "def j():\n    return 0\n"),
        ("guarded/Thing.py", "def t():\n    return 0\n"),
        ("deep/__init__.py", "from .core import utils\n"),
        ("deep/core/__init__.py", ""),
        ("deep/core/utils.py", "def cu():\n    return 0\n"),
        ("deep/utils.py", "def pu():\n    return 0\n"),
        ("n1.py", "from outside import settings\n"),
        ("n1_alias.py", "from outside import settings as s\n"),
        ("n3.py", "from missing import name\n"),
        (
            "n2.py",
            "from plain import logging\nfrom plain import yaml\n",
        ),
        (
            "n6.py",
            "from guarded import json\nfrom guarded import Thing\n",
        ),
        ("n7.py", "from deep import utils\n"),
    ]);
    let graph = project.graph();
    for file in ["n1.py", "n1_alias.py"] {
        assert_takes(
            graph,
            file,
            "file:settings.py@outside/settings.py",
            "variable:settings@other/conf.py",
        );
    }
    assert_takes(
        graph,
        "n3.py",
        "file:name.py@missing/name.py",
        "function:name@lib/x.py",
    );
    assert_imports(
        graph,
        "n2.py",
        &[
            "file:__init__.py@plain/__init__.py",
            "file:__init__.py@plain/__init__.py",
            "file:logging.py@plain/logging.py",
            "file:yaml.py@plain/yaml.py",
        ],
    );
    assert_imports(
        graph,
        "n6.py",
        &[
            "class:Thing@guarded/__init__.py",
            "file:__init__.py@guarded/__init__.py",
            "file:__init__.py@guarded/__init__.py",
            "file:json.py@guarded/json.py",
        ],
    );
    assert_imports(
        graph,
        "n7.py",
        &[
            "file:__init__.py@deep/__init__.py",
            "file:utils.py@deep/utils.py",
        ],
    );
}

/// Only a package's `__init__.py` binds a name before a submodule, as
/// upstream's `pythonPackageBinds` asks: where the module `X.py` answers
/// `from X import name` beside the package folder `X/`, what `X.py`
/// defines is no attribute of the package, and the submodule `X/name.py`
/// answers, under an alias too.
#[test]
fn pr1921_a_module_beside_the_package_folder_binds_no_submodule_name() {
    let project = index(&[
        ("X.py", "def name():\n    return 0\n"),
        ("X/__init__.py", ""),
        ("X/name.py", "def inner():\n    return 0\n"),
        ("main.py", "from X import name\n"),
        ("alias.py", "from X import name as nm\n"),
    ]);
    let graph = project.graph();
    for file in ["main.py", "alias.py"] {
        assert_takes(graph, file, "file:name.py@X/name.py", "function:name@X.py");
    }
}

/// A star import in a package's `__init__.py` binds no name before a
/// submodule of that name (upstream's `pythonStarAllows` binds what `from m
/// import *` binds; docs/upstream-sync/KNOWN_DIFFS.md): `from pkg import
/// name` beside `pkg/name.py` takes the submodule, as itself and under an
/// alias, whether the star source's `__all__` leaves the name out (f1) or
/// lists it, the name starts with `_` (f2), or two star sources hold it and
/// the first one's `__all__` leaves it out (g1).
#[test]
fn pr1921_a_package_star_import_binds_no_name_before_its_submodule() {
    let project = index(&[
        ("listed/__init__.py", "from .core import *\n"),
        (
            "listed/core.py",
            "__all__ = [\"a\"]\n\n\ndef a():\n    return 0\n\n\ndef helpers():\n    return 0\n",
        ),
        ("listed/a.py", "X = 1\n"),
        ("listed/helpers.py", "def hh():\n    return 0\n"),
        ("under/__init__.py", "from .core import *\n"),
        (
            "under/core.py",
            "def a():\n    return 0\n\n\ndef _private():\n    return 0\n",
        ),
        ("under/_private.py", "def pp():\n    return 0\n"),
        ("two/__init__.py", "from .a import *\nfrom .b import *\n"),
        (
            "two/a.py",
            "__all__ = [\"x\"]\n\n\ndef x():\n    return 0\n\n\ndef name():\n    return 0\n",
        ),
        ("two/b.py", "def name():\n    return 0\n"),
        ("two/name.py", "def n():\n    return 0\n"),
        ("f1.py", "from listed import helpers\n"),
        ("f1_alias.py", "from listed import helpers as hp\n"),
        ("f1_listed.py", "from listed import a\n"),
        ("f2.py", "from under import _private\n"),
        ("f2_alias.py", "from under import _private as pv\n"),
        ("g1.py", "from two import name\n"),
        ("g1_alias.py", "from two import name as nm\n"),
    ]);
    let graph = project.graph();
    let expected: [(&[&str], &str, &[&str]); 4] = [
        (
            &["f1.py", "f1_alias.py"],
            "file:helpers.py@listed/helpers.py",
            &["function:helpers@listed/core.py"],
        ),
        (
            &["f1_listed.py"],
            "file:a.py@listed/a.py",
            &["function:a@listed/core.py"],
        ),
        (
            &["f2.py", "f2_alias.py"],
            "file:_private.py@under/_private.py",
            &["function:_private@under/core.py"],
        ),
        (
            &["g1.py", "g1_alias.py"],
            "file:name.py@two/name.py",
            &["function:name@two/a.py", "function:name@two/b.py"],
        ),
    ];
    for (files, want, never) in expected {
        for file in files {
            for avoided in never {
                assert_takes(graph, file, want, avoided);
            }
        }
    }
}

/// With no submodule of the name, a package's star import still re-exports
/// what its source holds through the generic import loop, as itself and
/// under an alias, a name `__all__` leaves out too (upstream leaves that
/// one unresolved): only the package binding reads no star import.
#[test]
fn a_package_star_import_still_reexports_through_the_import_loop() {
    let project = index(&[
        ("listed/__init__.py", "from .core import *\n"),
        (
            "listed/core.py",
            "__all__ = [\"a\"]\n\n\ndef a():\n    return 0\n\n\ndef unlisted():\n    return 0\n",
        ),
        ("plain.py", "from listed import a\n"),
        ("aliased.py", "from listed import a as aa\n"),
        ("plain_unlisted.py", "from listed import unlisted\n"),
        ("aliased_unlisted.py", "from listed import unlisted as ul\n"),
    ]);
    for (file, name) in [
        ("plain.py", "a"),
        ("aliased.py", "a"),
        ("plain_unlisted.py", "unlisted"),
        ("aliased_unlisted.py", "unlisted"),
    ] {
        assert_imports(
            project.graph(),
            file,
            &[
                "file:__init__.py@listed/__init__.py",
                &format!("function:{name}@listed/core.py"),
            ],
        );
    }
}

/// A name a from-import binds under an alias is what the module binds as
/// the name imported, or the submodule of that name, and nothing else: where
/// the module holds neither (a package with no such submodule yet, a module
/// outside the project, a module that defines no such name), the alias
/// links nothing, never a namesake of the alias or of the name elsewhere.
#[test]
fn an_aliased_from_import_name_links_no_namesake() {
    let project = index(&[
        ("pkg/__init__.py", ""),
        ("pkg/impl.py", "def other():\n    return 0\n"),
        ("lib/__init__.py", ""),
        ("lib/sub/__init__.py", ""),
        (
            "names.py",
            "def h():\n    return 0\n\n\ndef helpers():\n    return 0\n\n\ndef tt():\n    return 0\n\n\ndef thing():\n    return 0\n\n\ndef S():\n    return 0\n\n\ndef Session():\n    return 0\n\n\ndef nm():\n    return 0\n\n\ndef name():\n    return 0\n",
        ),
        ("pkg/u.py", "from . import helpers as h\n"),
        ("w.py", "from lib.sub import thing as tt\n"),
        ("out.py", "from requests import Session as S\n"),
        ("pkg/v.py", "from .impl import name as nm\n"),
    ]);
    let graph = project.graph();
    assert_imports(graph, "pkg/u.py", &["file:__init__.py@pkg/__init__.py"]);
    assert_imports(graph, "w.py", &["file:__init__.py@lib/sub/__init__.py"]);
    assert_imports(graph, "out.py", &[]);
    assert_imports(graph, "pkg/v.py", &["file:impl.py@pkg/impl.py"]);
}

/// A fallback that defines an aliased name again when the import fails
/// (`try: from ujson import dumps as fast_dumps` / `except ImportError: def
/// fast_dumps`): the statement's alias, whose module is outside the project,
/// links nothing, but a call of the name is the call it always was, to the
/// file's own def, which only the name matcher finds.
#[test]
fn an_aliased_name_the_file_defines_again_keeps_its_calls() {
    let project = index(&[
        ("names.py", "def fast_dumps(obj):\n    return 1\n"),
        (
            "codec.py",
            "try:\n    from ujson import dumps as fast_dumps\nexcept ImportError:\n    def fast_dumps(obj):\n        return str(obj)\n\n\ndef encode(obj):\n    return fast_dumps(obj)\n",
        ),
    ]);
    let graph = project.graph();
    assert_imports(graph, "codec.py", &[]);
    assert_eq!(
        graph
            .edges_matching("function encode", "calls", "function fast_dumps @codec.py")
            .len(),
        1,
        "{}",
        graph.report()
    );
}

// ----- an undotted module at the project root -------------------------------

/// A flat layout, the importers beside the modules at the project root: an
/// undotted `import X`, aliased or not, and the module of `from X import
/// …`, with or without an `import X` beside it, link the root's `X.py` or
/// `X/__init__.py`, but a module's import of its own name links nothing,
/// and `affected` lists the importer of a changed module.
#[test]
fn undotted_modules_at_the_project_root_link_their_files() {
    let project = index(&[
        ("config.py", "def load():\n    return 1\n"),
        ("utils/__init__.py", "def slug(x):\n    return x\n"),
        ("app/__init__.py", ""),
        ("app/email.py", "def send():\n    return 1\n"),
        (
            "main.py",
            "import config\nimport utils\n\n\ndef run():\n    return config.load(), utils.slug(1)\n",
        ),
        ("alias.py", "import app as application\n"),
        ("both.py", "import app\nfrom app import email\n"),
        (
            "only_from.py",
            "from app import email\nfrom config import load\n",
        ),
        ("selfish.py", "import selfish\n"),
    ]);
    let graph = project.graph();
    assert_imports(
        graph,
        "main.py",
        &[
            "file:__init__.py@utils/__init__.py",
            "file:config.py@config.py",
        ],
    );
    assert_imports(graph, "alias.py", &["file:__init__.py@app/__init__.py"]);
    assert_imports(
        graph,
        "both.py",
        &[
            "file:__init__.py@app/__init__.py",
            "file:__init__.py@app/__init__.py",
            "file:email.py@app/email.py",
        ],
    );
    assert_imports(
        graph,
        "only_from.py",
        &[
            "file:__init__.py@app/__init__.py",
            "file:config.py@config.py",
            "file:email.py@app/email.py",
            "function:load@config.py",
        ],
    );
    assert_imports(graph, "selfish.py", &[]);
    let root = project.root().to_str().expect("a UTF-8 root");
    let out = super::support::codegraph(project.root(), ["affected", "config.py", "-p", root]);
    let affected: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("affected prints JSON");
    let files: Vec<&str> = affected["affectedFiles"]
        .as_array()
        .expect("affectedFiles")
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(
        files.contains(&"main.py") && files.contains(&"only_from.py"),
        "{files:?}"
    );
}

// ----- what links nothing ---------------------------------------------------

/// The module of a from-import that no project file is links no project
/// symbol of its name, a variable or a function: `from requests import
/// Session` beside `requests = object()`, `from tqdm import tqdm` beside a
/// `def tqdm`.
#[test]
fn b63_from_import_of_an_outside_module_links_no_namesake() {
    let project = index(&[
        (
            "settings.py",
            "requests = object()\n\n\ndef tqdm():\n    return 0\n",
        ),
        ("client.py", "from requests import Session\n"),
        ("progress.py", "from tqdm import trange\n"),
    ]);
    let graph = project.graph();
    assert_imports(graph, "client.py", &[]);
    assert_imports(graph, "progress.py", &[]);
    graph.assert_unresolved("file:client.py", "imports", "requests");
    graph.assert_unresolved("file:progress.py", "imports", "tqdm");
}

/// An undotted module of the standard library links no module of its name
/// a package of the project holds: `from datetime import date` beside
/// `utils/datetime.py`. Which file an undotted module is waits for the
/// package roots; until then it stays unresolved.
#[test]
fn an_undotted_from_import_links_no_package_module_of_its_name() {
    let project = index(&[
        ("utils/__init__.py", ""),
        ("utils/datetime.py", "def parse(text):\n    return text\n"),
        (
            "dates.py",
            "from datetime import date\n\n\ndef today():\n    return date.today()\n",
        ),
    ]);
    let graph = project.graph();
    assert_imports(graph, "dates.py", &[]);
    graph.assert_unresolved("file:dates.py", "imports", "datetime");
}

/// `import json` links no test fixture named `json.py`.
#[test]
fn an_undotted_import_links_no_fixture_named_like_it() {
    let project = index(&[
        (
            "tests/fixtures/json.py",
            "def load_fixture():\n    return {}\n",
        ),
        (
            "codec.py",
            "import json\n\n\ndef encode(value):\n    return json.dumps(value)\n",
        ),
    ]);
    let graph = project.graph();
    assert_imports(graph, "codec.py", &[]);
    graph.assert_unresolved("file:codec.py", "imports", "json");
}

/// The project's own package `users`, in a folder below the repository's
/// root that is no package (netbox's `netbox/`), links no deeper module
/// named `users.py`, aliased or not.
#[test]
fn an_undotted_package_import_links_no_deeper_module_of_its_name() {
    let project = index(&[
        ("site/users/__init__.py", "VERSION = 1\n"),
        ("site/users/api/__init__.py", ""),
        ("site/users/api/x/__init__.py", ""),
        (
            "site/users/api/x/users.py",
            "class UserSerializer:\n    pass\n",
        ),
        (
            "site/main.py",
            "import users\nimport users as accounts\n\n\ndef version():\n    return users.VERSION\n",
        ),
    ]);
    let graph = project.graph();
    assert_imports(graph, "site/main.py", &[]);
    graph.assert_unresolved("file:site/main.py", "imports", "users");
}

/// A module from outside the project links nothing; a relative module above
/// the project root names nothing; a function's own `import time` beside a
/// project `def time` links no function; a from-import's name keeps its
/// function.
#[test]
fn python_module_references_that_link_nothing() {
    let project = index(&[
        ("clock.py", CLOCK),
        (
            "client.py",
            "from requests import Session\nimport requests\n",
        ),
        ("top.py", "from .. import x\nfrom ..up import y\n"),
        ("a/deep.py", "from ... import z\nfrom ...up import w\n"),
        (
            "local.py",
            "def wait():\n    import time\n    from time import monotonic\n    return monotonic()\n",
        ),
    ]);
    let graph = project.graph();
    assert_imports(graph, "client.py", &[]);
    graph.assert_unresolved("file:client.py", "imports", "requests");
    assert_imports(graph, "top.py", &[]);
    graph.assert_unresolved("file:top.py", "imports", "..");
    graph.assert_unresolved("file:top.py", "imports", "..up");
    assert_imports(graph, "a/deep.py", &[]);
    graph.assert_unresolved("file:a/deep.py", "imports", "...");
    graph.assert_unresolved("file:a/deep.py", "imports", "...up");
    assert_imports(graph, "local.py", &[]);
    let time = graph.nodes_named("function", "time");
    assert!(
        graph
            .edges
            .iter()
            .all(|edge| edge.target != time[0].id || edge.kind == "contains"),
        "{}",
        graph.report()
    );
}
