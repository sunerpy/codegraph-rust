//! The scope a bare JS/TS call or a `this.m()` call is written in decides
//! what it means:
//!
//! - a call that is the body of a braceless `if`, `while`, `for` or `do` is a
//!   bare call (upstream `js-braceless-statement-call.test.ts`, `8beab37c`
//!   #2592);
//! - a parameter of any type (typed as a function, defaulted to one, after
//!   one, a parameter property) is the calling function's, and shadows the
//!   file's import of its name where it is in scope
//!   (`js-function-local-binding.test.ts`'s TypeScript half, `73f68e18`
//!   #2732; its lodash half is `pr2226_…` in `main.rs`);
//! - a declaration nested in the calling file's functions still takes a
//!   bare call to a name the file imports from a package
//!   (`out-of-repo-import-shadow.test.ts`, `428b3c48`), where no nearer
//!   parameter, `catch` parameter or `for` head rebinds the name (a
//!   parameter list right after a type argument list's `<`, after
//!   `extends` or, up to its first assigning `=`, after a `:` binds
//!   nothing);
//! - `this.m()` is the instance member, a local around the call shadows an
//!   import, and a member of an imported function is no call of it
//!   (`js-import-binding-scope.test.ts`, `34ce0f49` #3345);
//! - of the calling file's declarations of a name, a bare call reaches the
//!   ones whose block holds it and no nearer binding rebinds the name in,
//!   and a call after a spread is bare (`js-bare-call-scope.test.ts`,
//!   `a7fb6d89` #3352).
//!
//! Each upstream file is one fixture project here, its separate projects
//! put in their own directories (or, where they share a module, beside it).

use super::support::{EdgeRow, Graph, NodeRow, Project};

/// The one function or method of `file` named `name` (upstream
/// `callsFrom`'s `find`).
#[track_caller]
fn caller<'g>(graph: &'g Graph, file: &str, name: &str) -> &'g NodeRow {
    let found: Vec<&NodeRow> = graph
        .nodes
        .iter()
        .filter(|node| {
            node.file_path == file
                && node.name == name
                && matches!(node.kind.as_str(), "function" | "method")
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "one `{name}` in {file}: {found:?}\n{}",
        graph.report()
    );
    found[0]
}

/// The one function or method whose qualified name is `qualified`.
#[track_caller]
fn caller_qualified<'g>(graph: &'g Graph, qualified: &str) -> &'g NodeRow {
    let found: Vec<&NodeRow> = graph
        .nodes
        .iter()
        .filter(|node| {
            node.qualified_name == qualified && matches!(node.kind.as_str(), "function" | "method")
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "one `{qualified}`: {found:?}\n{}",
        graph.report()
    );
    found[0]
}

fn edges_out<'g>(graph: &'g Graph, from: &NodeRow, kind: &str) -> Vec<&'g EdgeRow> {
    graph
        .edges
        .iter()
        .filter(|edge| edge.source == from.id && edge.kind == kind)
        .collect()
}

/// `<file>:<qualified name>` of every `kind` edge out of `name` in `file`,
/// sorted (`js-function-local-binding`'s `callsFrom`).
#[track_caller]
fn targets_of(graph: &Graph, file: &str, name: &str, kind: &str) -> Vec<String> {
    let from = caller(graph, file, name);
    let mut out: Vec<String> = edges_out(graph, from, kind)
        .into_iter()
        .filter_map(|edge| graph.node(&edge.target))
        .map(|target| format!("{}:{}", target.file_path, target.qualified_name))
        .collect();
    out.sort();
    out
}

/// `<kind> <qualified name> (<file>:<line>)` of every call `qualified`
/// makes, sorted (`js-import-binding-scope`'s `callsFrom`).
#[track_caller]
fn calls_described(graph: &Graph, qualified: &str) -> Vec<String> {
    let from = caller_qualified(graph, qualified);
    let mut out: Vec<String> = edges_out(graph, from, "calls")
        .into_iter()
        .filter_map(|edge| graph.node(&edge.target))
        .map(|target| {
            format!(
                "{} {} ({}:{})",
                target.kind, target.qualified_name, target.file_path, target.start_line
            )
        })
        .collect();
    out.sort();
    out
}

/// `<file>:<name>:<line>` of every call `name` in `file` makes, sorted
/// (`out-of-repo-import-shadow`'s `callTargets`).
#[track_caller]
fn call_sites(graph: &Graph, file: &str, name: &str) -> Vec<String> {
    let from = caller(graph, file, name);
    let mut out: Vec<String> = edges_out(graph, from, "calls")
        .into_iter()
        .filter_map(|edge| graph.node(&edge.target))
        .map(|target| format!("{}:{}:{}", target.file_path, target.name, target.start_line))
        .collect();
    out.sort();
    out
}

/// `<line> -> <qualified name>@<file>:<line>` of every `calls` edge out of
/// `file`'s nodes, by line then text (`js-bare-call-scope`'s `callsIn`).
fn calls_in(graph: &Graph, file: &str) -> Vec<String> {
    let mut out: Vec<(i64, String)> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls")
        .filter_map(|edge| {
            let source = graph.node(&edge.source)?;
            let target = graph.node(&edge.target)?;
            (source.file_path == file).then(|| {
                let line = edge.line.unwrap_or(0);
                (
                    line,
                    format!(
                        "{line} -> {}@{}:{}",
                        target.qualified_name, target.file_path, target.start_line
                    ),
                )
            })
        })
        .collect();
    out.sort();
    out.into_iter().map(|(_, text)| text).collect()
}

// ---------------------------------------------------------------------------
// js-braceless-statement-call (#2592)

const CTX: &str = "export interface PaletteCtx {
  open: boolean;
  setOpen: (v: boolean) => void;
}
";

const DIALOG: &str = r#"import { useState } from "react";
export function Dialog(xs: number[]) {
  const [open, setOpen] = useState(false);
  function a(e: KeyboardEvent) {
    if (e.key === "Escape") setOpen(false);
  }
  function b() {
    setOpen(false);
  }
  function c(e: KeyboardEvent) {
    if (e.key === "Escape") { setOpen(false); }
  }
  function w() {
    while (xs.length > 99) setOpen(false);
  }
  function f() {
    for (const x of xs) setOpen(x > 0);
  }
  function g() {
    if (open) { setOpen(false); } else setOpen(true);
  }
  async function h(src: AsyncIterable<number>) {
    for await (const x of src) setOpen(x > 0);
  }
  function k(e: KeyboardEvent) {
    if (e.key === "Escape" && (open || xs.length)) setOpen(false);
  }
  function m(s: string) {
    if (xs.length > 0 &&
        open) setOpen(false);
    if (s === ")") setOpen(true);
    if (/\)/.test(s)) setOpen(false);
    if (`${s})` === s) setOpen(true);
    if (s === "(") setOpen(false);
  }
  function n() {
    do setOpen(false); while (open);
  }
  return [a, b, c, w, f, g, h, k, m, n];
}
"#;

/// Upstream's four projects in one: the case 3 class is `Runner`, so its
/// `run` is no namesake of case 4's `Svc::run`. The `probe/` pair is the
/// `c55efeef` probe of the plan (`b59-braceless`), a braceless body and a
/// `do` body calling another file's methods' names.
fn braceless_project() -> super::support::Indexed {
    Project::new()
        .file("src/ctx.ts", CTX)
        .file("src/Dialog.tsx", DIALOG)
        .file(
            "util.ts",
            "export function helper() { return 1; }
export function use(open: boolean) {
  if (open) helper();
}
",
        )
        .file(
            "paren/svc.ts",
            "export class Runner {
  run() { return 1; }
}
export function make(): Runner { return new Runner(); }
export function use() {
  return (make()).run();
}
",
        )
        .file(
            "recv/svc.ts",
            "export class Svc {
  setOpen(v: boolean) { return v; }
  run() { return 1; }
}
export function use(svc: Svc, open: boolean) {
  if (open) svc.setOpen(false);
  while (open) svc.run();
}
",
        )
        .file(
            "probe/k.ts",
            "export function onKey(open: boolean) {
  if (open) setOpen(false);
  do close(); while (0);
}
",
        )
        .file(
            "probe/store.ts",
            "export class Store { setOpen(v: boolean) { return v } close() { return 1 } }\n",
        )
        // A parenthesized callee's `(` follows no keyword.
        .file(
            "probe/paren.ts",
            "export function viaParen(setOpen: (v: boolean) => void, x: boolean) {\n  if (x) (setOpen)(x);\n}\n",
        )
        .index()
}

#[test]
fn pr2592_a_braceless_body_call_is_bare() {
    let project = braceless_project();
    let graph = project.graph();
    for name in ["a", "b", "c", "w", "f", "g", "h", "k", "m", "n"] {
        let targets = targets_of(graph, "src/Dialog.tsx", name, "calls");
        assert!(
            !targets
                .iter()
                .any(|t| t == "src/ctx.ts:PaletteCtx::setOpen"),
            "{name}: {targets:?}"
        );
    }
    // The plan's `c55efeef` probe: neither body reaches a method.
    assert_eq!(
        targets_of(graph, "probe/k.ts", "onKey", "calls"),
        Vec::<String>::new()
    );
    // Nor does a parenthesized callee become anything.
    assert_eq!(
        targets_of(graph, "probe/paren.ts", "viaParen", "calls"),
        Vec::<String>::new()
    );

    // A bare call after a braceless header still reaches its own target.
    assert_eq!(
        targets_of(graph, "util.ts", "use", "calls"),
        ["util.ts:helper"]
    );
    // A parenthesized receiver is not a header.
    assert!(
        targets_of(graph, "paren/svc.ts", "use", "calls")
            .iter()
            .any(|t| t == "paren/svc.ts:make"),
        "{}",
        graph.report()
    );
    // A call on a receiver after a braceless header keeps its receiver.
    assert_eq!(
        targets_of(graph, "recv/svc.ts", "use", "calls"),
        ["recv/svc.ts:Svc::run", "recv/svc.ts:Svc::setOpen"]
    );
}

// ---------------------------------------------------------------------------
// js-function-local-binding, TypeScript half (#2732)

fn local_binding_project() -> super::support::Indexed {
    Project::new()
        .file(
            "src/sdk.ts",
            "export function isAvailable(format: string): boolean { return format.length > 0; }\n",
        )
        .file(
            "src/strings.ts",
            "export function compare(a: number, b: number): number { return a - b; }\n",
        )
        .file(
            "src/use.ts",
            "import { isAvailable } from './sdk';
export function check(format: string): boolean {
  return isAvailable(format);
}
export function pick(formats: string[], isAvailable: (f: string) => boolean): string[] {
  return formats.filter((f) => isAvailable(f));
}
export function pickDefault(formats: string[], isAvailable = (f: string) => f.length > 0): string[] {
  return formats.filter((f) => isAvailable(f));
}
",
        )
        .file(
            "src/sort.ts",
            "export const compareAll = (items: number[], compare: (a: number, b: number) => number) =>
  items.sort((a, b) => compare(a, b));
export function later(cb: () => void, options: Map<string, number>, compare: unknown): void {
  cb();
  (compare as (a: number, b: number) => number)(options.size, 0);
}
export class Sorter {
  constructor(private readonly compare: (a: number, b: number) => number) {
    compare(1, 2);
  }
}
",
        )
        .file(
            "src/other.ts",
            "export function sortAll(items: number[]): number[] {
  return items.sort((a, b) => compare(a, b));
}
",
        )
        .file(
            "src/state.ts",
            "export function syncState(obs: object): object { return obs; }\n",
        )
        .file(
            "src/sync.ts",
            "import { syncState } from './state';
export function syncObservable(obs$: object): object {
  const syncState$ = syncState(obs$);
  return syncState$;
}
export function syncLater(items: object[]): object {
  items.forEach((syncState) => console.log(syncState));
  return syncState(items);
}
export function syncInside(items: object[]): void {
  items.forEach((syncState: (o: object) => object) => {
    syncState(items);
  });
}
",
        )
        // No import: `syncState$` binds no `syncState`, so the call is
        // the other file's function.
        .file(
            "src/poll.ts",
            "export function poll(obs$: object): object {\n  const syncState$ = obs$;\n  return syncState(syncState$);\n}\n",
        )
        .file(
            "src/paths.ts",
            "export function resolve(...parts: string[]): string { return parts.join(\"/\"); }\n",
        )
        // No semicolons after the arrow in fmtAll, as a project formatted
        // without them writes it.
        .file(
            "src/run.ts",
            "import { resolve } from './paths';
export function run(file: string): Promise<void> {
  return new Promise((resolve) => {
    resolve(file);
  });
}
export function runThen(file: string): string {
  new Promise<void>((resolve) => setTimeout(resolve, 0));
  return resolve(file, 'out');
}
export function fmtAll(items: string[]): string {
  const fmt = (resolve: string) => resolve.trim()
  return resolve(fmt(items[0]))
}
export function eachInLoop(files: string[]): void {
  for (const resolve of [String]) resolve(files[0]);
}
export function eachAfterLoop(files: string[]): string {
  for (const resolve of [String]) String(resolve);
  return resolve(files[1]);
}
export function bare(): Promise<void> {
  return new Promise<void>(resolve => {
    resolve();
  });
}
export function bareThen(file: string): string {
  new Promise<void>(resolve => setTimeout(resolve, 0));
  return resolve(file);
}
export function nested(file: string): string {
  function resolve(p: string): string { return p; }
  return resolve(file);
}
",
        )
        .file(
            "src/widget.ts",
            "export class Widget {}\nexport type Size = { width: number };\n",
        )
        // A return type's name is no lone arrow parameter, and a value never
        // hides a type.
        .file(
            "src/build.ts",
            "import { Widget, type Size } from './widget';
export const buildWidget = (name: string): Widget => {
  return new Widget();
};
export function measure(Size: number): number {
  const size: Size = { width: Size };
  return size.width;
}
",
        )
        // The object type a function returns is no body: withShape's own
        // one still holds its parameter.
        .file(
            "src/shape.ts",
            "import { compare } from './strings';
export function withShape(compare: (a: number, b: number) => number): { sorted: number[]; size: number } {
  return { sorted: [compare(1, 2)], size: 1 };
}
export function plain(a: number, b: number): number {
  return compare(a, b);
}
",
        )
        .file(
            "src/biometrics.ts",
            "export default class OsBiometrics {
  constructor(readonly name: string) {}
}
",
        )
        // describeBiometrics binds the name too, so the file's bindings
        // alone don't settle init's.
        .file(
            "src/service.ts",
            "export class BiometricsService {
  private service: object | undefined;
  init(platform: string): void {
    if (platform === 'darwin') {
      const OsBiometrics = require('./biometrics').default;
      this.service = new OsBiometrics('mac');
    }
  }
}
export function describeBiometrics(OsBiometrics: unknown): string {
  return String(OsBiometrics);
}
",
        )
        // An anonymous IIFE's calls are the file's own: only the file's view
        // of its bindings sees the parameter, after a function-typed one.
        .file(
            "src/iife.ts",
            "((done: () => void, compare: (a: number, b: number) => number) => {
  compare(1, 2);
  done();
})(() => {}, (a, b) => a - b);
",
        )
        // The plan's `c55efeef` probe (`b76-fn-typed-param`): a function-typed
        // parameter first, and one after a destructured parameter.
        .file(
            "src/check.ts",
            "export function check(isAvailable: (f: string) => boolean, n: number) {
  return isAvailable('x')
}
export function sorter(opts: { a: number }, compare: (a: number, b: number) => number) {
  return compare(1, 2)
}
",
        )
        .index()
}

#[test]
fn pr2732_a_parameter_of_any_type_is_the_calling_functions() {
    let project = local_binding_project();
    let graph = project.graph();
    let none = Vec::<String>::new();
    let calls = |file: &str, name: &str| targets_of(graph, file, name, "calls");

    // A parameter typed as a function, or defaulted to one, calls what it
    // is given.
    assert_eq!(calls("src/use.ts", "pick"), none);
    assert_eq!(calls("src/use.ts", "pickDefault"), none);
    assert_eq!(calls("src/sort.ts", "compareAll"), none);
    // After earlier parameters with function and generic types, and as a
    // parameter property.
    assert_eq!(calls("src/sort.ts", "later"), none);
    assert_eq!(calls("src/sort.ts", "constructor"), none);
    // The plan's probe.
    assert_eq!(calls("src/check.ts", "check"), none);
    assert_eq!(calls("src/check.ts", "sorter"), none);

    // It shadows the file's import of the name, which a function binding
    // nothing still calls.
    assert_eq!(calls("src/use.ts", "check"), ["src/sdk.ts:isAvailable"]);

    // In code no function node holds, the parameter list the call sits in.
    let iife_calls: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls")
        .filter(|edge| {
            graph
                .node(&edge.source)
                .is_some_and(|source| source.file_path == "src/iife.ts")
        })
        .filter_map(|edge| graph.node(&edge.target))
        .map(|target| target.file_path.clone())
        .collect();
    assert!(
        !iife_calls.iter().any(|file| file == "src/strings.ts"),
        "{iife_calls:?}"
    );

    // A name no function binds is left to the matcher.
    assert_eq!(calls("src/other.ts", "sortAll"), ["src/strings.ts:compare"]);
}

#[test]
fn pr2732_a_parameter_shadows_an_import_only_inside_the_body_that_binds_it() {
    let project = local_binding_project();
    let graph = project.graph();
    let none = Vec::<String>::new();
    let calls = |file: &str, name: &str| targets_of(graph, file, name, "calls");

    assert_eq!(calls("src/sync.ts", "syncInside"), none);
    assert_eq!(calls("src/run.ts", "run"), none);
    assert_eq!(calls("src/run.ts", "eachInLoop"), none);
    assert_eq!(
        calls("src/sync.ts", "syncLater"),
        ["src/state.ts:syncState"]
    );
    assert_eq!(calls("src/run.ts", "runThen"), ["src/paths.ts:resolve"]);
    assert_eq!(
        calls("src/run.ts", "eachAfterLoop"),
        ["src/paths.ts:resolve"]
    );

    // An arrow's expression body ends at a line that starts the next
    // statement.
    assert!(
        calls("src/run.ts", "fmtAll")
            .iter()
            .any(|t| t == "src/paths.ts:resolve"),
        "{}",
        graph.report()
    );

    // A lone arrow parameter, a nested function and a body after an object
    // return type.
    assert_eq!(calls("src/run.ts", "bare"), none);
    assert_eq!(calls("src/run.ts", "bareThen"), ["src/paths.ts:resolve"]);
    assert!(
        !calls("src/run.ts", "nested")
            .iter()
            .any(|t| t == "src/paths.ts:resolve"),
        "{}",
        graph.report()
    );
    assert_eq!(calls("src/shape.ts", "withShape"), none);
    assert_eq!(calls("src/shape.ts", "plain"), ["src/strings.ts:compare"]);

    // No return type is a parameter, and no value hides a type.
    assert_eq!(
        targets_of(graph, "src/build.ts", "buildWidget", "instantiates"),
        ["src/widget.ts:Widget"]
    );
    assert!(
        targets_of(graph, "src/build.ts", "measure", "references")
            .iter()
            .any(|t| t == "src/widget.ts:Size"),
        "{}",
        graph.report()
    );

    // `syncState$` declares no `syncState`, and a required local is the
    // import.
    assert_eq!(
        calls("src/sync.ts", "syncObservable"),
        ["src/state.ts:syncState"]
    );
    assert_eq!(calls("src/poll.ts", "poll"), ["src/state.ts:syncState"]);
    assert_eq!(
        targets_of(graph, "src/service.ts", "init", "instantiates"),
        ["src/biometrics.ts:OsBiometrics"]
    );
}

// ---------------------------------------------------------------------------
// out-of-repo-import-shadow (`428b3c48`, originally #1715)

/// Upstream's six projects, each in its own directory under one manifest
/// that declares both packages.
fn import_shadow_project() -> super::support::Indexed {
    Project::new()
        .file(
            "package.json",
            "{\"name\":\"app\",\"dependencies\":{\"external-resolver\":\"^1.0.0\"},\"devDependencies\":{\"supertest\":\"^6\"}}\n",
        )
        .file("c1/plugin.ts", "export function resolve() { return 'plugin'; }")
        .file(
            "c1/config.ts",
            "import { resolve } from 'node:path';\nexport function configure() {\n  function resolve() { return 'local'; }\n  return resolve();\n}\n",
        )
        .file("c2/plugin.ts", "export function resolve() { return 'plugin'; }")
        .file(
            "c2/config.ts",
            "import { resolve } from 'node:path';\nexport function a() {\n  function resolve() { return 'local'; }\n  return resolve();\n}\nexport function b() {\n  return resolve('src');\n}\n",
        )
        .file(
            "c3/config.ts",
            "import { resolve } from 'node:path';\nexport function outer() {\n  function mid() { function resolve() { return 1; } return resolve(); }\n  return resolve('x') + mid();\n}\n",
        )
        .file(
            "c4/config.ts",
            "import { resolve } from 'node:path';\nexport function configure() {\n  function resolve() { return 'local'; }\n  function inner() { return resolve(); }\n  return inner();\n}\n",
        )
        .file("c5/plugin.ts", "export function resolve() { return 'plugin'; }")
        .file(
            "c5/config.ts",
            "import { resolve } from 'external-resolver';\nexport function configure() { return resolve('src'); }\n",
        )
        .file(
            "c6/app.js",
            "var request = require('supertest');\nfunction run(app) { return request(app); }\nmodule.exports = run;\n",
        )
        .index()
}

#[test]
fn n46_a_nested_declaration_takes_a_call_to_a_name_imported_from_a_package() {
    let project = import_shadow_project();
    let graph = project.graph();
    let none = Vec::<String>::new();

    // Shadowed by a declaration in an inner scope of the calling file.
    assert_eq!(
        call_sites(graph, "c1/config.ts", "configure"),
        ["c1/config.ts:resolve:3"]
    );
    // Not shadowed by a declaration nested in a sibling function.
    assert_eq!(call_sites(graph, "c2/config.ts", "b"), none);
    // Not shadowed by a declaration nested a level below the call.
    let outer: Vec<String> = call_sites(graph, "c3/config.ts", "outer")
        .into_iter()
        .filter(|t| t.contains(":resolve:"))
        .collect();
    assert_eq!(outer, none);
    // Shadowed in a function nested inside the declaring one.
    assert_eq!(
        call_sites(graph, "c4/config.ts", "inner"),
        ["c4/config.ts:resolve:3"]
    );
    // No other file's symbol of the name.
    assert_eq!(call_sites(graph, "c5/config.ts", "configure"), none);
    // Not shadowed by its own top-level require binding.
    assert_eq!(call_sites(graph, "c6/app.js", "run"), none);
}

/// A callback's local of the imported name, its own call and a call after
/// the callback.
const IN_CALLBACK: &str = "import { resolve } from 'node:path';\nexport function inCallback(xs: string[]) {\n  xs.forEach(() => {\n    const resolve = (p: string) => p;\n    resolve('in');\n  });\n  return resolve('out');\n}\n";

/// Beyond upstream: the one nested declaration of a name the file imports
/// from a package takes the bare calls its scope holds and no other: a
/// callback's `const`, an `if` block's function, a named function
/// expression (whose name binds only inside it) and an object literal's
/// method, and in a file too large for the scope readers none.
fn nested_scope_project() -> super::support::Indexed {
    let pad: String = (0..9950)
        .map(|_| format!("// {}\n", "x".repeat(97)))
        .collect();
    let big = format!("{IN_CALLBACK}{pad}");
    assert!(
        big.len() > 1_000_000 && big.len() < 1_048_576,
        "{}",
        big.len()
    );
    Project::new()
        .file("s1/callback.ts", IN_CALLBACK)
        .file(
            "s2/block.ts",
            "import { resolve } from 'node:path';\nexport function laterBlock(x: boolean) {\n  if (x) {\n    function resolve() { return 'local'; }\n    resolve();\n  }\n  return resolve('b');\n}\n",
        )
        .file(
            "s3/expr.ts",
            "import { resolve } from 'node:path';\ndeclare function run(f: (n: number) => number): void;\nexport function a(file: string) {\n  run(function resolve(n: number): number { return n > 0 ? resolve(n - 1) : 0; });\n  return resolve(file);\n}\n",
        )
        .file(
            "s4/object.ts",
            "import { resolve } from 'node:path';\nexport function viaObject(p: string) {\n  const api = { resolve(q: string): string { return q; } };\n  const first = resolve(p);\n  return first + api.resolve(p);\n}\n",
        )
        .file("s5/big.ts", &big)
        .index()
}

/// The `calls` edges [`calls_in`] lists out of `file` into a `resolve`.
fn resolve_calls(graph: &Graph, file: &str) -> Vec<String> {
    calls_in(graph, file)
        .into_iter()
        .filter(|call| call.contains("resolve@"))
        .collect()
}

#[test]
fn n46_a_nested_declaration_takes_the_calls_its_scope_holds() {
    let project = nested_scope_project();
    let graph = project.graph();
    let none = Vec::<String>::new();
    // The callback's `const` holds through the callback only.
    assert_eq!(
        resolve_calls(graph, "s1/callback.ts"),
        ["5 -> inCallback::resolve@s1/callback.ts:4"]
    );
    // A function declared in a block, through the block only.
    assert_eq!(
        resolve_calls(graph, "s2/block.ts"),
        ["5 -> laterBlock::resolve@s2/block.ts:4"]
    );
    // A named function expression's name, inside the expression only.
    assert_eq!(
        resolve_calls(graph, "s3/expr.ts"),
        ["4 -> a::resolve@s3/expr.ts:4"]
    );
    // An object literal's method binds no name.
    let bare: Vec<String> = calls_in(graph, "s4/object.ts")
        .into_iter()
        .filter(|call| call.starts_with("4 -> "))
        .collect();
    assert_eq!(bare, none);
    // A file the scope readers don't read keeps the package's name.
    assert_eq!(resolve_calls(graph, "s5/big.ts"), none);
}

/// Beyond upstream: a binding of the name nearer the call than a nested
/// declaration, which no node holds (an arrow's parameter, a lone arrow
/// parameter, a `catch` clause's parameter, a `for` head's `const`, `let`
/// or `var`), takes the call from it; the same bindings out of the call's
/// scope, or around the declaration, leave it the call. `nb/blocks.test.ts`
/// is the same without an import, among several declarations of a name.
fn nearer_binding_project() -> super::support::Indexed {
    Project::new()
        .file("nb/globals.d.ts", GLOBALS)
        .file(
            "nb/plugin.ts",
            "export function resolve() { return 'plugin'; }\n",
        )
        .file(
            "nb/inner.ts",
            "import { resolve } from 'node:path';
export function n1() {
  const resolve = (p: string) => p;
  return new Promise((resolve) => {
    resolve(1);
  });
}
export function n1b() {
  function resolve(p: string) { return p; }
  return new Promise<number>(resolve => {
    resolve(2);
  });
}
export function n3() {
  const resolve = (p: string) => p;
  try {
    return 1;
  } catch (resolve) {
    return resolve();
  }
}
export function n4b() {
  const resolve = (p: string) => p;
  for (const resolve of fns) {
    resolve();
  }
}
export function n17(a: boolean) {
  if (a) {
    function resolve() { return 1; }
    resolve();
  } else {
    return resolve('n17');
  }
  return 0;
}
export function n21() {
  function resolve() { return 1; }
  {
    const resolve = () => 5;
    resolve();
  }
}
export function n22() {
  const resolve = (p: string) => p;
  const run = function (resolve: () => void) {
    resolve();
  };
  return run;
}
",
        )
        .file(
            "nb/heads.ts",
            "import { resolve } from 'node:path';
export function forLet(fns: Array<() => void>) {
  const resolve = (p: string) => p;
  for (let resolve = fns[0]; resolve; resolve = fns[1]) resolve();
}
export function forIn(o: { list: number[] }) {
  const resolve = (p: string) => p;
  o.list.forEach(() => {
    for (var resolve in o) {
      resolve();
    }
  });
}
export function walk() {
  const resolve = (p: string) => p;
  return new Promise((resolve) => {
    [1].forEach((resolve) => {});
    resolve(3);
  });
}
",
        )
        .file(
            "nb/kept.ts",
            "import { resolve } from 'node:path';
export function arrowAfter() {
  const resolve = (p: string) => p;
  const done = new Promise((resolve) => {});
  return [done, resolve('after')];
}
export function loneAfter() {
  function resolve(p: string) { return p; }
  const done = new Promise<void>(resolve => {});
  return [done, resolve('after')];
}
export function catchFinally() {
  const resolve = (p: string) => p;
  try {
    return 1;
  } catch (resolve) {
    return 0;
  } finally {
    resolve('finally');
  }
}
export function forAfter(fns: Array<() => void>) {
  const resolve = (p: string) => p;
  for (const resolve of fns) {}
  return resolve('after');
}
export function nearer() {
  return new Promise((resolve) => {
    function inner() {
      function resolve(p: string) { return p; }
      return resolve('in');
    }
    return inner();
  });
}
",
        )
        .file(
            "nb/blocks.test.ts",
            "function setup(): number { return 0; }
describe('first', () => {
  function setup(): number { return 1; }
  it('param', () => { [1].forEach((setup) => { setup(); }); });
  it('lone', () => { [1].forEach(setup => setup()); });
  it('catch', () => {
    try {
      setup();
    } catch (setup) {
      setup();
    }
  });
  it('for', () => { for (const setup of [() => 1]) setup(); });
  it('plain', () => { setup(); });
});
describe('second', () => {
  function setup(): number { return 2; }
});
",
        )
        .index()
}

#[test]
fn n46_a_nearer_binding_takes_the_call_from_a_nested_declaration() {
    let project = nearer_binding_project();
    let graph = project.graph();
    let none = Vec::<String>::new();
    // An arrow's parameter (n1), a lone arrow parameter (n1b), a `catch`
    // parameter (n3) and a `for` head's `const` (n4b) take the call from
    // the declaration around them, and no other `resolve` gets it; a block
    // around the call (n17, n21) and a function's parameter (n22) as before.
    assert_eq!(
        resolve_calls(graph, "nb/inner.ts"),
        [
            "31 -> n17::resolve@nb/inner.ts:30",
            "41 -> n21::resolve@nb/inner.ts:40"
        ]
    );
    // A `for` head's `let` (a braceless body) and `var`, and an arrow's
    // parameter around a sibling callback's that has closed.
    assert_eq!(resolve_calls(graph, "nb/heads.ts"), none);
    // Out of their scope (after the arrow, in `finally`, after the loop),
    // and around the declaration (nearer), they leave it the call.
    assert_eq!(
        resolve_calls(graph, "nb/kept.ts"),
        [
            "5 -> arrowAfter::resolve@nb/kept.ts:3",
            "10 -> loneAfter::resolve@nb/kept.ts:8",
            "19 -> catchFinally::resolve@nb/kept.ts:13",
            "25 -> forAfter::resolve@nb/kept.ts:23",
            "31 -> nearer::inner::resolve@nb/kept.ts:30"
        ]
    );
}

/// Beyond upstream: a function type's parameter list right after a `:`, a
/// type argument list's `<` or `extends` binds nothing past it, so a
/// call written past it (in an annotation's initializer, in the call a type
/// argument is of, in the generic arrow a constraint is of) still reaches
/// the declaration, and a type alias's ends with its line; an arrow after a
/// `:` that is no annotation's (an object property's, a conditional's
/// branch) still rebinds the name, and so does an arrow whose body assigns.
/// `tp/typed.test.ts` is the same without an import, among several
/// declarations of a name.
fn type_position_project() -> super::support::Indexed {
    Project::new()
        .file(
            "package.json",
            "{\"name\":\"app\",\"dependencies\":{\"external-resolver\":\"^1.0.0\"}}\n",
        )
        .file(
            "tp/globals.d.ts",
            &format!("{GLOBALS}declare function wrap<T>(f: T): T;\ndeclare let last: unknown;\n"),
        )
        .file(
            "tp/typed.ts",
            "import { resolve } from 'node:path';
export function annotated() {
  const resolve = (p: string) => p;
  const run: (resolve: number) => void = wrap(() => { resolve('typed'); });
  return run;
}
export function field() {
  function resolve(p: string) { return p; }
  return new (class {
    handler: (resolve: number) => void = wrap(() => { resolve('field'); });
  })();
}
export function typeArgument() {
  const resolve = (p: string) => p;
  return wrap<(resolve: number) => void>(() => { resolve('argument'); });
}
export function noSemicolons() {
  function resolve(p: string) { return p }
  const run: (resolve: number) => void = wrap(() => {
    resolve('asi')
  })
  return run
}
export function constraint() {
  const resolve = (p: string) => p;
  return wrap(<T extends (resolve: number) => void>(f: T) => { resolve('constraint'); return f; });
}
export function alias() {
  const resolve = (p: string) => p;
  type Fn = (resolve: number) => void
  return resolve('alias')
}
export function stillBound(c: boolean, last: unknown) {
  const resolve = (p: string) => p;
  wrap({ f: (resolve: () => void) => resolve() });
  wrap(c ? 0 : (resolve: () => void) => resolve());
  [1].forEach((resolve) => last = resolve());
  wrap({ g: (resolve: () => void) => { last = resolve(); } });
}
",
        )
        .file(
            "tp/typed.test.ts",
            "describe('first', () => {
  function setup(): number { return 1; }
  const run: (setup: number) => void = wrap(() => { setup(); });
  const field = new (class {
    handler: (setup: number) => void = wrap(() => { setup(); });
  })();
  const cb = wrap<(setup: number) => void>(() => { setup(); });
  const asi: (setup: number) => void = wrap(() => {
    setup()
  })
  const typed = wrap(<T extends (setup: number) => void>(f: T) => { setup(); return f; });
  type Fn = (setup: number) => void
  setup()
  wrap({ f: (setup: () => void) => setup() });
  wrap(asi ? 0 : (setup: () => void) => setup());
  [1].forEach((setup) => last = setup());
  wrap({ g: (setup: () => void) => { last = setup(); } });
  it('uses', () => { run(1); cb(1); asi(1); field; typed; });
});
describe('second', () => {
  function setup(): number { return 2; }
});
",
        )
        .index()
}

#[test]
fn n46_a_function_types_parameter_takes_no_call_from_a_nested_declaration() {
    let project = type_position_project();
    let graph = project.graph();
    // An annotation's function type (a `const`'s, a class field's, written
    // without semicolons), a type argument's and a constraint's leave the
    // nested declaration the call, and a type alias's ends with its line;
    // an object property's arrow, a conditional's, an arrow whose body
    // assigns and one whose block does keep theirs.
    assert_eq!(
        resolve_calls(graph, "tp/typed.ts"),
        [
            "4 -> annotated::resolve@tp/typed.ts:3",
            "10 -> field::resolve@tp/typed.ts:8",
            "15 -> typeArgument::resolve@tp/typed.ts:14",
            "20 -> noSemicolons::resolve@tp/typed.ts:18",
            "26 -> constraint::resolve@tp/typed.ts:25",
            "31 -> alias::resolve@tp/typed.ts:29"
        ]
    );
}

// ---------------------------------------------------------------------------
// js-import-binding-scope (#3345)

const STREAMING: &str = "export interface StreamApi { onAbort(f: () => void): void; write(s: string): void; }\nexport function stream(c: unknown, cb: (s: StreamApi) => Promise<void>): Response { return null as any; }\n";

/// Upstream's five projects in three directories: the three `stream`
/// projects share their `streaming.ts`, the two `skipString` ones their
/// `lib.ts`.
fn import_scope_project() -> super::support::Indexed {
    Project::new()
        .file(
            "this/lib.ts",
            "export function findAll(q: string): string[] { return [q]; }\nexport const getFactor = (w: number): number => w;\n",
        )
        .file(
            "this/tools.ts",
            "import { findAll, getFactor } from './lib';\nexport class Tools {\n  run(q: string) { return this.findAll(q); }\n  private findAll(q: string): string[] { return findAll(q).concat('own'); }\n  size(w: number) { return this.getFactor(w); }\n  private getFactor = (w: number): number => getFactor(w) * 2;\n}\n",
        )
        .file("stream/streaming.ts", STREAMING)
        .file(
            "stream/callback.ts",
            "import { stream } from './streaming';\nexport function handlerA(c: unknown) {\n  return stream(c, async (stream) => {\n    stream.onAbort(() => {});\n    stream.write('x');\n  });\n}\n",
        )
        .file(
            "stream/locals.ts",
            "import { stream } from './streaming';\nexport function handlerC(stream: { onAbort(f: () => void): void }) {\n  stream.onAbort(() => {});\n}\nexport function localConst() {\n  const stream = { onAbort(f: () => void) {} };\n  stream.onAbort(() => {});\n}\n",
        )
        .file(
            "stream/members.ts",
            "import { stream } from './streaming';\nexport function asAny() {\n  (stream as any).onAbort();\n}\nexport function viaCall(c: unknown) {\n  return stream.call(undefined, c, async () => {});\n}\nexport function direct(c: unknown) {\n  return stream(c, async () => {});\n}\n",
        )
        // A typed callback parameter named like an imported object is the
        // receiver its type gives, never the object's member.
        .file(
            "client/api.ts",
            "export const api = {\n  fetchUser(): number { return 1; },\n};\n",
        )
        .file(
            "client/client.ts",
            "export class Client {\n  fetchUser(): number { return 2; }\n}\n",
        )
        .file(
            "client/use.ts",
            "import { api } from './api';\nimport { Client } from './client';\nexport function directApi() {\n  return api.fetchUser();\n}\nexport function viaParam(run: (f: (api: Client) => number) => number) {\n  return run((api: Client) => api.fetchUser());\n}\n",
        )
        // A namespace merged with an imported function declares its
        // members (vscode's `observableFromEvent.batchEventsGlobally`).
        .file(
            "merged/obs.ts",
            "export function observe(): number { return 1; }\nexport namespace observe {\n  export function batch(): number { return 2; }\n}\n",
        )
        .file(
            "merged/use.ts",
            "import { observe } from './obs';\nexport function runBatch() {\n  return observe.batch();\n}\n",
        )
        .file(
            "shadow/lib.ts",
            "export function skipString(j: number): number { return j + 1; }\n",
        )
        .file(
            "shadow/use.ts",
            "import { skipString } from './lib';\nexport function scanA(s: string) {\n  const skipString = (j: number): number => j + 2;\n  return skipString(0);\n}\nexport function scanB(s: string) {\n  function skipString(j: number): number { return j + 3; }\n  return skipString(0);\n}\nexport function scanC(s: string) { return skipString(0); }\nexport function scanD(s: string) {\n  const skipString = (j: number): number => j + 2;\n  const skipValue = (j: number): number => skipString(j);\n  return skipValue(0);\n}\nexport function scanE(s: string) {\n  function skipString(j: number): number { return j + 3; }\n  const skipValue = (j: number): number => skipString(j);\n  return skipValue(0);\n}\n",
        )
        .file(
            "shadow/outside.ts",
            "import { skipString } from './lib';\nexport function outer() {\n  function inner() { const skipString = (j: number) => j; return skipString(1); }\n  return skipString(0) + inner();\n}\n",
        )
        .index()
}

#[test]
fn pr3345_this_m_is_the_instance_member_not_the_import() {
    let project = import_scope_project();
    let graph = project.graph();
    assert_eq!(
        calls_described(graph, "Tools::run"),
        ["method Tools::findAll (this/tools.ts:4)"]
    );
    assert_eq!(
        calls_described(graph, "Tools::size"),
        ["method Tools::getFactor (this/tools.ts:6)"]
    );
    // The wrappers' own bare calls still mean the import.
    assert_eq!(
        calls_described(graph, "Tools::findAll"),
        ["function findAll (this/lib.ts:1)"]
    );
}

#[test]
fn pr3345_x_m_reads_x_where_it_is_written() {
    let project = import_scope_project();
    let graph = project.graph();
    let stream_fn = "function stream (stream/streaming.ts:2)";
    // A callback parameter named like the import is the parameter.
    assert_eq!(
        calls_described(graph, "handlerA"),
        [
            stream_fn,
            "method StreamApi::onAbort (stream/streaming.ts:1)",
            "method StreamApi::write (stream/streaming.ts:1)",
        ]
    );
    // A parameter or a local named like the import never links to the
    // imported function.
    assert!(
        !calls_described(graph, "handlerC")
            .iter()
            .any(|t| t == stream_fn),
        "{}",
        graph.report()
    );
    let local: Vec<String> = calls_described(graph, "localConst")
        .into_iter()
        .filter(|t| t.contains("streaming.ts"))
        .collect();
    assert_eq!(local, Vec::<String>::new());
    // No member of an imported function is the function, but call and
    // apply still call it.
    assert_eq!(calls_described(graph, "asAny"), Vec::<String>::new());
    assert_eq!(calls_described(graph, "viaCall"), [stream_fn]);
    assert_eq!(calls_described(graph, "direct"), [stream_fn]);
    // An imported object's member is called through the import, but not
    // through a parameter of the name.
    assert_eq!(
        calls_described(graph, "directApi"),
        ["function api::fetchUser (client/api.ts:2)"]
    );
    assert!(
        !calls_described(graph, "viaParam")
            .iter()
            .any(|t| t.contains("client/api.ts")),
        "{}",
        graph.report()
    );
    // A namespace merged with the function declares the member (indexed
    // under its own name).
    assert_eq!(
        calls_described(graph, "runBatch"),
        ["function batch (merged/obs.ts:3)"]
    );
}

#[test]
fn pr3345_a_local_around_the_call_shadows_a_project_import() {
    let project = import_scope_project();
    let graph = project.graph();
    assert_eq!(
        calls_described(graph, "scanA"),
        ["function scanA::skipString (shadow/use.ts:3)"]
    );
    assert_eq!(
        calls_described(graph, "scanB"),
        ["function scanB::skipString (shadow/use.ts:7)"]
    );
    assert_eq!(
        calls_described(graph, "scanC"),
        ["function skipString (shadow/lib.ts:1)"]
    );
    assert_eq!(
        calls_described(graph, "scanD::skipValue"),
        ["function scanD::skipString (shadow/use.ts:12)"]
    );
    assert_eq!(
        calls_described(graph, "scanE::skipValue"),
        ["function scanE::skipString (shadow/use.ts:17)"]
    );
    // A call outside the shadowing function keeps the import.
    let outer: Vec<String> = calls_described(graph, "outer")
        .into_iter()
        .filter(|t| t.contains("skipString"))
        .collect();
    assert_eq!(outer, ["function skipString (shadow/lib.ts:1)"]);
}

/// Beyond upstream's fixture, as upstream's `typeMemberIn` reads it: a
/// namespace merges with the function of its name at the file's top level,
/// and its members are what is written directly in it.
fn merged_namespace_project() -> super::support::Indexed {
    Project::new()
        .file(
            "deep/obs.ts",
            "export function observe(): number { return 1; }\nexport namespace observe {\n  export function batch(): number { return 2; }\n  export namespace inner {\n    export function deep(): number { return 3; }\n  }\n  export class Box {\n    open(): number { return 4; }\n  }\n}\n",
        )
        .file(
            "deep/use.ts",
            "import { observe } from './obs';\nexport function runBatch() {\n  return observe.batch();\n}\nexport function runDeep() {\n  return observe.deep();\n}\nexport function runOpen() {\n  return observe.open();\n}\n",
        )
        .file(
            "outer/obs.ts",
            "export function observe(): number { return 1; }\nexport namespace Outer {\n  export namespace observe {\n    export function batch(): number { return 2; }\n  }\n}\n",
        )
        .file(
            "outer/use.ts",
            "import { observe } from './obs';\nexport function runOuterBatch() {\n  return observe.batch();\n}\n",
        )
        .index()
}

#[test]
fn pr3345_a_namespace_merges_with_an_imported_function_at_the_top_level_only() {
    let project = merged_namespace_project();
    let graph = project.graph();
    let none = Vec::<String>::new();
    assert_eq!(
        calls_described(graph, "runBatch"),
        ["function batch (deep/obs.ts:3)"]
    );
    // A nested namespace's member and a class's method are no member of
    // the merged namespace.
    assert_eq!(calls_described(graph, "runDeep"), none);
    assert_eq!(calls_described(graph, "runOpen"), none);
    // A namespace of the function's name inside another merges with none.
    assert_eq!(calls_described(graph, "runOuterBatch"), none);
}

// ---------------------------------------------------------------------------
// js-bare-call-scope (#3352)

const GLOBALS: &str = "declare function describe(name: string, fn: () => void): void;\ndeclare function it(name: string, fn: () => void): void;\n";

/// Upstream's `PAD`: twenty comment lines.
fn pad() -> String {
    (3..23).map(|i| format!("  // pad {i}\n")).collect()
}

/// Upstream's five projects in one, sharing one `globals.d.ts`.
fn bare_scope_project() -> super::support::Indexed {
    let pad = pad();
    let a = format!(
        "describe('first', () => {{\n  function setup(): number {{ return 1; }}\n{pad}  it('uses first', () => {{ setup(); }});\n}});\ndescribe('second', () => {{\n  function setup(): number {{ return 2; }}\n  it('uses second', () => {{ setup(); }});\n}});\n"
    );
    let b = format!(
        "describe('first', () => {{\n  const setup = (): number => 1;\n{pad}  it('uses first', () => {{ setup(); }});\n}});\ndescribe('second', () => {{\n  const setup = (): number => 2;\n  it('uses second', () => {{ setup(); }});\n}});\n"
    );
    Project::new()
        .file("globals.d.ts", GLOBALS)
        .file("a.test.ts", &a)
        .file("b.test.ts", &b)
        .file(
            "c.test.ts",
            "function setup(): number { return 0; }\ndescribe('inner', () => {\n  function setup(): number { return 1; }\n  it('uses inner', () => { setup(); });\n});\ndescribe('outer', () => {\n  it('uses top', () => { setup(); });\n});\n",
        )
        // The blocks in the other order: the second block's helper is
        // declared below its call, the first block's right above it.
        .file(
            "d.test.ts",
            &format!(
                "describe('first', () => {{\n  it('uses first', () => {{ setup(); }});\n  function setup(): number {{ return 1; }}\n}});\ndescribe('second', () => {{\n  it('uses second', () => {{ setup(); }});\n{pad}  function setup(): number {{ return 2; }}\n}});\n"
            ),
        )
        // A `var` holds through its function, not its block; a named
        // function expression and a declaration whose keyword the reader
        // finds on no node's line stay candidates.
        .file(
            "e.test.ts",
            "declare const ready: boolean;\ndescribe('vars', () => {\n  if (ready) {\n    var load = (): number => 1;\n  }\n  it('loads', () => { load(); });\n});\ndescribe('other', () => {\n  const load = (): number => 2;\n  it('loads too', () => { load(); });\n});\ndescribe('expr', () => {\n  const run = function setup(): number { return 1; };\n});\ndescribe('expr2', () => {\n  function setup(): number { return 2; }\n});\ndescribe('caller', () => {\n  it('calls', () => { setup(); });\n});\ndescribe('split', () => {\n  const\n    wire = (): number => 1;\n});\ndescribe('split2', () => {\n  const wire = (): number => 2;\n});\nit('wires', () => { wire(); });\n",
        )
        .file(
            "auth.ts",
            "export function register(email: string): Promise<void> { return Promise.resolve(); }\n",
        )
        .file(
            "use.tsx",
            "import { useForm } from 'react-hook-form';
declare function f(...a: unknown[]): void;
export function objSpread() {
  const { register } = useForm();
  const props = { ...register('email') };
  return props;
}
export function jsxSpread() {
  const { register } = useForm();
  return <input {...register('email')} />;
}
export function jsxSpreadNested() {
  const { register } = useForm();
  return <form><input {...register('email')} /></form>;
}
export function aliased() {
  const { reg: register } = useForm();
  return <input {...register('email')} />;
}
export function arraySpread() {
  const { register } = useForm();
  return [...register('x')];
}
export function argSpread() {
  const { register } = useForm();
  f(...register('x'));
}
",
        )
        .file(
            "props.ts",
            "export function makeProps(): object { return {}; }\n",
        )
        .file(
            "use.ts",
            "import { makeProps } from './props';\nfunction local(): object { return {}; }\nexport function build() {\n  return { ...makeProps(), ...local() };\n}\n",
        )
        .index()
}

fn setup_calls(graph: &Graph, file: &str) -> Vec<String> {
    calls_in(graph, file)
        .into_iter()
        .filter(|call| call.contains("setup"))
        .collect()
}

#[test]
fn pr3352_a_call_reaches_the_function_its_own_block_declares() {
    let project = bare_scope_project();
    let graph = project.graph();
    assert_eq!(
        setup_calls(graph, "a.test.ts"),
        ["23 -> setup@a.test.ts:2", "27 -> setup@a.test.ts:26"]
    );
    // Arrow-function helpers alike.
    assert_eq!(
        setup_calls(graph, "b.test.ts"),
        ["23 -> setup@b.test.ts:2", "27 -> setup@b.test.ts:26"]
    );
    // A top-level function for a call outside the block that hides it.
    assert_eq!(
        setup_calls(graph, "c.test.ts"),
        ["4 -> setup@c.test.ts:3", "7 -> setup@c.test.ts:1"]
    );
    // The other order: a function declared below its call in its block.
    assert_eq!(
        setup_calls(graph, "d.test.ts"),
        ["2 -> setup@d.test.ts:3", "6 -> setup@d.test.ts:27"]
    );
}

#[test]
fn pr3352_a_var_an_expression_and_an_unread_declaration_stay_candidates() {
    let project = bare_scope_project();
    let graph = project.graph();
    let calls = calls_in(graph, "e.test.ts");
    // The `var` holds where its block does not; with the block's `const`
    // beside it, the nearer one is taken.
    assert!(
        calls.contains(&"6 -> load@e.test.ts:4".to_string()),
        "{calls:?}"
    );
    assert!(
        calls.contains(&"10 -> load@e.test.ts:9".to_string()),
        "{calls:?}"
    );
    // A named function expression is still a candidate outside its block,
    // a declaration out of scope is not.
    assert!(
        calls.contains(&"19 -> setup@e.test.ts:13".to_string()),
        "{calls:?}"
    );
    // `const` on one line and its name on the next: the reader finds no
    // declaration on the node's line, and the node stays a candidate.
    assert!(
        calls.contains(&"28 -> wire@e.test.ts:23".to_string()),
        "{calls:?}"
    );
}

#[test]
fn pr3352_a_call_after_a_spread_is_bare() {
    let project = bare_scope_project();
    let graph = project.graph();
    let into_auth: Vec<String> = calls_in(graph, "use.tsx")
        .into_iter()
        .filter(|call| call.contains("auth.ts"))
        .collect();
    assert_eq!(into_auth, Vec::<String>::new());
    // A spread call of an imported or a local function still links.
    assert_eq!(
        calls_in(graph, "use.ts"),
        ["4 -> local@use.ts:2", "4 -> makeProps@props.ts:1"]
    );
}

#[test]
fn pr3352_a_nearer_binding_takes_the_call_from_the_files_declarations() {
    let project = nearer_binding_project();
    let graph = project.graph();
    // Of the file's three `setup` functions, the block's takes the calls
    // in `try` and in the plain callback; an arrow's parameter, a lone
    // arrow parameter, a `catch` parameter and a `for` head's `const`
    // nearer the call take theirs from all three.
    assert_eq!(
        setup_calls(graph, "nb/blocks.test.ts"),
        [
            "8 -> setup@nb/blocks.test.ts:3",
            "14 -> setup@nb/blocks.test.ts:3"
        ]
    );
}

#[test]
fn pr3352_a_function_types_parameter_takes_no_call_from_the_files_declarations() {
    let project = type_position_project();
    let graph = project.graph();
    // The block's `setup` takes the calls past an annotation's, a type
    // argument's, a constraint's and a type alias's function type; the
    // arrows after a `:`, the one whose body assigns and the one whose
    // block does take theirs from all three.
    assert_eq!(
        setup_calls(graph, "tp/typed.test.ts"),
        [
            "3 -> setup@tp/typed.test.ts:2",
            "5 -> setup@tp/typed.test.ts:2",
            "7 -> setup@tp/typed.test.ts:2",
            "9 -> setup@tp/typed.test.ts:2",
            "11 -> setup@tp/typed.test.ts:2",
            "13 -> setup@tp/typed.test.ts:2"
        ]
    );
}
