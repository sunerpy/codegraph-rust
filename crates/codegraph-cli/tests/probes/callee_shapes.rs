//! What a call's callee writes, and what code an initializer or a
//! parameter's default runs, decide which node a call or a function value
//! belongs to:
//!
//! - `await f<T>(x)` calls `f`, and a call to a name a package exports links
//!   nothing in the project (`extraction.test.ts`, `8afb970a` #2586);
//! - a callee that names nothing records no reference, and one wrapped in
//!   parentheses, `!` or a cast is the plain call, so a parameter it names
//!   shadows a namesake (`call-receiver-no-fabrication.test.ts`, `ae0fc631`
//!   #2742);
//! - a call or `new` in a TS/JS parameter's default is the function's, and a
//!   Python default stays its own (`param-default-calls.test.ts`,
//!   `d82a4adc` #2802);
//! - a function value in an initializer walked under the symbol it declares
//!   is referenced once, by that symbol (`function-ref.test.ts`, `51be28d1`
//!   #2743), and a TS class property's or a Rust `static`'s initializer is
//!   walked under it (`9181dd1e` #1802).
//!
//! Upstream's extraction-only assertions are `codegraph-extract`'s walker
//! unit tests; the ones here index a project.

use super::support::{Graph, NodeRow, Project};

/// The one node of `file` named `name` that can make a call.
#[track_caller]
fn caller<'g>(graph: &'g Graph, file: &str, name: &str) -> &'g NodeRow {
    let found: Vec<&NodeRow> = graph
        .nodes
        .iter()
        .filter(|node| node.file_path == file && node.name == name && node.kind != "file")
        .collect();
    assert_eq!(
        found.len(),
        1,
        "one `{name}` in {file}: {found:?}\n{}",
        graph.report()
    );
    found[0]
}

/// The names of the nodes `calls` edges reach from `name` in `file`, sorted.
fn callees(graph: &Graph, file: &str, name: &str) -> Vec<String> {
    let from = caller(graph, file, name);
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.source == from.id && edge.kind == "calls")
        .filter_map(|edge| graph.node(&edge.target))
        .map(|target| target.name.clone())
        .collect();
    out.sort();
    out
}

/// The names of the nodes whose `calls` edges reach `name` in `file`,
/// sorted (upstream `getIncomingEdges(…).filter(calls)`).
fn callers(graph: &Graph, file: &str, name: &str) -> Vec<String> {
    let target = caller(graph, file, name);
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.target == target.id && edge.kind == "calls")
        .filter_map(|edge| graph.node(&edge.source))
        .map(|source| source.name.clone())
        .collect();
    out.sort();
    out
}

/// The names of the sources of every function-value `references` edge into
/// a node named `name`, sorted (upstream `sourceNames(fnRefEdgesInto(…))`).
fn fn_ref_sources(graph: &Graph, name: &str) -> Vec<String> {
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "references" && edge.metadata["fnRef"] == true)
        .filter(|edge| graph.node(&edge.target).is_some_and(|t| t.name == name))
        .filter_map(|edge| graph.node(&edge.source))
        .map(|source| source.name.clone())
        .collect();
    out.sort();
    out
}

/// Upstream `extraction.test.ts` (`8afb970a`, #2586): excalidraw's `await
/// get<SavedChats>(key, store)` from idb-keyval, beside a project class
/// whose static `get` the name alone would match, links nothing.
#[test]
fn an_awaited_generic_call_to_a_package_name_links_nothing_in_the_project() {
    let indexed = Project::new()
        .file(
            "package.json",
            r#"{"name":"app","dependencies":{"idb-keyval":"6.2.1"}}"#,
        )
        .file(
            "src/storage.ts",
            "import { get } from \"idb-keyval\";\nexport async function load() { return await get<string>(\"k\"); }\n",
        )
        .file(
            "src/cache.ts",
            "export class Cache {\n  static get = (s: string) => s;\n}\n",
        )
        .index();
    let graph = indexed.graph();
    assert_eq!(
        callees(graph, "src/storage.ts", "load"),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
}

/// The two files of upstream `call-receiver-no-fabrication.test.ts`'s
/// project (#1683): a member call on a call's result never degrades to a
/// same-named top-level function.
fn receiver_project() -> super::support::Indexed {
    Project::new()
        .file("py/__init__.py", "")
        .file(
            "py/collect.py",
            "def append(item):\n    return item\n\ndef get(key):\n    return key\n\ndef make():\n    return {}\n\n\
             def bucket(d, k, v):\n    d.setdefault(k, []).append(v)\n    return d.items().get(k)\n\n\
             def fresh():\n    return make().get(\"x\")\n",
        )
        .file(
            "js/collect.js",
            "function append(item) { return item; }\nfunction run() { return 1; }\nfunction make() { return {}; }\n\
             function bucket(d, k, v) { d.setdefault(k, []).append(v); make().run(); (0, make)().run(); }\n\
             module.exports = { append, run, make, bucket };\n",
        )
        .index()
}

/// Upstream `call-receiver-no-fabrication.test.ts`, its two project
/// tests (Python and JavaScript), and the wrapped-callee one (`ae0fc631`):
/// `(callback as F)(1)`, `callback!(2)` and `(callback)(3)` are calls of
/// the arrow's own parameter, so a generated interface's `callback`
/// property gets no caller.
#[test]
fn a_call_on_a_call_result_or_through_a_wrapper_fabricates_no_edge() {
    let indexed = receiver_project();
    let graph = indexed.graph();
    assert_eq!(
        callees(graph, "py/collect.py", "bucket"),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
    assert_eq!(
        callers(graph, "py/collect.py", "append"),
        Vec::<String>::new()
    );
    assert_eq!(callers(graph, "py/collect.py", "get"), Vec::<String>::new());
    assert_eq!(callees(graph, "py/collect.py", "fresh"), ["make"]);
    assert_eq!(
        callers(graph, "js/collect.js", "append"),
        Vec::<String>::new()
    );
    assert_eq!(callers(graph, "js/collect.js", "run"), Vec::<String>::new());
    assert_eq!(callees(graph, "js/collect.js", "bucket"), ["make"]);

    let wrapped = Project::new()
        .file(
            "schemas.ts",
            "export interface DTO {\n  callback?: string[] | null;\n}\n",
        )
        .file(
            "raf.test.ts",
            "import type { DTO } from './schemas';\n\
             describe('raf', () => {\n\
             \x20 beforeEach(() => {\n\
             \x20   jest.spyOn(window, 'requestAnimationFrame').mockImplementation((callback) => {\n\
             \x20     callback(0);\n\
             \x20     (callback as FrameRequestCallback)(1);\n\
             \x20     callback!(2);\n\
             \x20     (callback)(3);\n\
             \x20     return 0;\n\
             \x20   });\n\
             \x20 });\n\
             });\n\
             export const dto: DTO = {};",
        )
        .index();
    let graph = wrapped.graph();
    let property = graph
        .nodes
        .iter()
        .find(|node| node.name == "callback" && node.kind == "property")
        .unwrap_or_else(|| panic!("the DTO's callback property\n{}", graph.report()));
    let callers: Vec<&str> = graph
        .edges
        .iter()
        .filter(|edge| edge.target == property.id && edge.kind != "contains")
        .filter_map(|edge| graph.node(&edge.source))
        .map(|source| source.name.as_str())
        .collect();
    assert_eq!(callers, Vec::<&str>::new(), "{}", graph.report());
}

/// Upstream `param-default-calls.test.ts`'s project test (`d82a4adc`,
/// #2588, the issue's reproduction): `buildNote` has its callers from
/// defaults, and a Python default, which runs once when the `def` does, is
/// not the function's call.
#[test]
fn a_parameter_default_gives_its_callee_a_caller_and_a_python_default_none() {
    let indexed = Project::new()
        .file("package.json", r#"{"name":"app"}"#)
        .file(
            "src/f.ts",
            "export function buildNote() { return { id: 1 }; }\n\
             export function renderWithNote(note = buildNote()) {\n  return note.id;\n}\n\
             export const arrow = (note = buildNote()) => note.id;\n\
             export class K { m(note = buildNote()) { return note.id; } }\n\
             export function destr({ n } = buildNote() as any) { return n; }\n\
             export function inBody() { const note = buildNote(); return note.id; }\n",
        )
        .file(
            "tool/ctl.py",
            "def build():\n    return 1\n\n\ndef uses_default(x=build()):\n    return x\n\n\ndef in_body():\n    return build()\n",
        )
        .index();
    let graph = indexed.graph();
    assert_eq!(
        callers(graph, "src/f.ts", "buildNote"),
        ["arrow", "destr", "inBody", "m", "renderWithNote"],
        "{}",
        graph.report()
    );
    assert_eq!(callers(graph, "tool/ctl.py", "build"), ["in_body"]);
}

/// Upstream `function-ref.test.ts`'s "INITIALIZER WALKS" (`51be28d1`,
/// #2743): each function here is referenced only from an initializer, and
/// only by the symbol that initializer declares. A module-level call
/// argument is the file's, as before, and so is a Rust `static`'s own
/// value (`static CB: fn() = handler`), which the declaration scan reads.
#[test]
fn a_function_in_an_initializer_is_referenced_once_by_what_it_declares() {
    let indexed = Project::new()
        .file(
            "app.ts",
            "export function tsHome() {}\nexport function tsAbout() {}\nexport function tsClick() {}\n\
             export function tsBoot() {}\nfunction register(fn: () => void) {}\n\
             const routes = { tsHome, about: tsAbout, list: [tsHome] };\n\
             const api = { load() {}, tsAbout };\nexport class Widget {\n  static handlers = { click: tsClick };\n}\n\
             register(tsBoot);",
        )
        .file(
            "views.py",
            "def py_home():\n    pass\n\nHANDLERS = {\"home\": py_home}\nROUTES = [py_home]",
        )
        .file(
            "handlers.go",
            "package main\n\nfunc goHome() {}\n\nvar handlers = map[string]func(){\"home\": goHome}",
        )
        .file(
            "lib.rs",
            "fn rust_home() {}\nstatic HANDLERS: &[fn()] = &[rust_home];\nfn rust_cb() {}\nstatic CB: fn() = rust_cb;",
        )
        .file(
            "Registry.java",
            "class Registry {\n  static void javaHome() {}\n  static final java.util.List<Runnable> TABLE = java.util.List.of(Registry::javaHome);\n}",
        )
        .file(
            "handlers.kt",
            "fun ktHome() {}\nval ktHandlers = listOf(::ktHome)\nclass KtWidget {\n    val hooks = listOf(::ktHome)\n}",
        )
        .index();
    let graph = indexed.graph();
    assert_eq!(
        fn_ref_sources(graph, "tsHome"),
        ["routes"],
        "{}",
        graph.report()
    );
    assert_eq!(fn_ref_sources(graph, "tsAbout"), ["api", "routes"]);
    assert_eq!(fn_ref_sources(graph, "tsClick"), ["handlers"]);
    // A call argument at module scope is the file's, as before.
    assert_eq!(fn_ref_sources(graph, "tsBoot"), ["app.ts"]);
    assert_eq!(fn_ref_sources(graph, "py_home"), ["HANDLERS", "ROUTES"]);
    assert_eq!(fn_ref_sources(graph, "goHome"), ["handlers"]);
    assert_eq!(fn_ref_sources(graph, "rust_home"), ["HANDLERS"]);
    // The declaration's own value, which no initializer walk takes.
    assert_eq!(fn_ref_sources(graph, "rust_cb"), ["lib.rs"]);
    assert_eq!(fn_ref_sources(graph, "javaHome"), ["TABLE"]);
    assert_eq!(fn_ref_sources(graph, "ktHome"), ["hooks", "ktHandlers"]);
}

/// The shapes of #1802 that made no edge (`9181dd1e`; the research probe
/// p3): a TS class property's `value = load()` is the property's call, and
/// a Rust `static`'s lazily built value calls what its closure calls, from
/// the `static`.
#[test]
fn a_class_property_or_static_initializer_calls_from_what_it_declares() {
    let indexed = Project::new()
        .file(
            "app.ts",
            "export function load(): number { return 1; }\nexport class Box {\n  value = load();\n}\nexport const top = load();\n",
        )
        .file(
            "lib.rs",
            "fn compute() -> i32 { 1 }\nstatic TOP: std::sync::LazyLock<i32> = std::sync::LazyLock::new(|| compute());\n",
        )
        .index();
    let graph = indexed.graph();
    assert_eq!(
        callers(graph, "app.ts", "load"),
        ["top", "value"],
        "{}",
        graph.report()
    );
    assert_eq!(callers(graph, "lib.rs", "compute"), ["TOP"]);
}
