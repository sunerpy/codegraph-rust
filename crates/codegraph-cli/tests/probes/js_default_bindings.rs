//! What a default import an export clause hands on binds (G24's default
//! walk), through the real pipeline. A module's default is a binding only
//! when it is the module's own top-level declaration: an object's method, a
//! function nested in another, a TypeScript namespace member, an import
//! binding, an interface, a type alias or a destructured binding of the
//! name is none, and the name handed on stays unresolved. The statement
//! form (`export default X`), the clause form (`export { X as default }`)
//! and the CommonJS binding (`module.exports = X`) read the same rule. An
//! `export *` never forwards a default (ES modules). A single-file
//! component's re-exports are read by its path, not by the language of
//! whoever asks first, and its default is its component. The shapes come
//! from the follow-up check of the default walk (`B/PR-JSMOD1/fu/f1`,
//! `fu/f2`).

use std::ffi::OsStr;

use super::support::{Graph, Project};

/// The `calls` and `instantiates` edges of the nodes named `caller`, as
/// `kind file:qualified@line`, sorted.
fn called_by(graph: &Graph, caller: &str) -> Vec<String> {
    let mut targets: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls" || edge.kind == "instantiates")
        .filter(|edge| {
            graph
                .node(&edge.source)
                .is_some_and(|node| node.name == caller)
        })
        .filter_map(|edge| graph.node(&edge.target))
        .map(|node| {
            format!(
                "{} {}:{}@{}",
                node.kind, node.file_path, node.qualified_name, node.start_line
            )
        })
        .collect();
    targets.sort();
    targets.dedup();
    targets
}

/// `module` at `src/{dir}/useToken.ts`, default imported by
/// `src/{dir}/internal.ts` and handed on renamed (ant-design's `export {
/// useToken as useInternalToken }`), and `src/{dir}/app.ts`'s `app_{dir}`
/// calling the renamed name, which no declaration has: only the module's
/// default can answer it.
fn handed_on(project: Project, dir: &str, module: &str) -> Project {
    project
        .file(&format!("src/{dir}/useToken.ts"), module)
        .file(
            &format!("src/{dir}/internal.ts"),
            "import useToken from './useToken';\nexport { useToken as useInternalToken };\n",
        )
        .file(
            &format!("src/{dir}/app.ts"),
            &format!(
                "import {{ useInternalToken }} from './internal';\nexport function app_{dir}() {{\n  return useInternalToken();\n}}\n"
            ),
        )
        .file(
            &format!("src/{dir}/real.ts"),
            "export function real() {\n  return 2;\n}\n",
        )
}

/// Asserts that `app_{dir}` calls nothing and keeps its call of the renamed
/// name unresolved.
#[track_caller]
fn assert_hands_on_nothing(graph: &Graph, dir: &str) {
    let caller = format!("app_{dir}");
    assert_eq!(
        called_by(graph, &caller),
        Vec::<String>::new(),
        "{dir}: the renamed default binds nothing\n{}",
        graph.report()
    );
    graph.assert_unresolved(&format!("function {caller}"), "calls", "useInternalToken");
}

/// Modules whose default names no top-level declaration of the module.
const NO_TOP_LEVEL: [(&str, &str); 12] = [
    (
        "only_member",
        "export const api = { useToken: function () { return 0; } };\n",
    ),
    (
        "only_nested",
        "export function outer() {\n  function useToken() { return 0; }\n  return useToken();\n}\n",
    ),
    (
        "imp_member",
        "export const api = { real: function () { return 0; } };\nimport { real } from './real';\n",
    ),
    (
        "iface_member",
        "export const api = { useToken: function () { return 0; } };\ninterface useToken { x: number }\n",
    ),
    (
        "type_nested",
        "export function outer() {\n  function useToken() { return 0; }\n  return useToken();\n}\ntype useToken = number;\n",
    ),
    (
        "destr_member",
        "export const api = { useToken: function () { return 0; } };\nconst { useToken } = makeHooks();\nfunction makeHooks(): any { return {}; }\n",
    ),
    (
        "ns_only",
        "namespace api { export function useToken() { return 0; } }\n",
    ),
    (
        "ns_nested",
        "namespace a {\n  export namespace b { export function useToken() { return 0; } }\n}\n",
    ),
    (
        "module_kw",
        "module api { export function useToken() { return 0; } }\n",
    ),
    (
        "ns_dotted",
        "export namespace a.b { export function useToken() { return 0; } }\n",
    ),
    (
        "declare_module",
        "declare module 'x' {\n  export function useToken() { return 0; }\n}\n",
    ),
    (
        "declare_global",
        "declare global {\n  function useToken() { return 0; }\n}\n",
    ),
];

/// The name each [`NO_TOP_LEVEL`] module's default names.
fn default_name(dir: &str) -> &'static str {
    if dir == "imp_member" {
        "real"
    } else {
        "useToken"
    }
}

/// `export default X`, where the module has no top-level declaration of
/// `X`: only an object's method, a nested function, an import binding (with
/// an object's method of its name), an interface or a type alias beside a
/// member, a destructured binding or a member of a namespace or module
/// block (nested, dotted, `module`, `declare module`, `declare global`).
/// None is the module's default, so the name handed on binds nothing
/// (upstream's `moduleBindingsFirst` would take the member). Where the
/// module also declares `X` at its top level, after a namespace member, an
/// object's method, a nested function or a `declare module` block's
/// function of the name, that declaration is the default; so is a function
/// declared with overload signatures, one binding.
#[test]
fn a_statement_default_is_only_a_top_level_declaration_of_its_name() {
    let mut project = Project::new();
    for (dir, module) in NO_TOP_LEVEL {
        project = handed_on(
            project,
            dir,
            &format!("{module}export default {};\n", default_name(dir)),
        );
    }
    project = handed_on(
        project,
        "ns_first",
        "namespace api { export function useToken() { return 0; } }\nfunction useToken() { return 1; }\nexport default useToken;\n",
    );
    project = handed_on(
        project,
        "member_first",
        "export const api = { useToken: function () { return 0; } };\nfunction useToken() { return 1; }\nexport default useToken;\n",
    );
    project = handed_on(
        project,
        "overload",
        "export function useToken(a: string): string;\nexport function useToken(a: number): number;\nexport function useToken(a: any) { return a; }\nexport default useToken;\n",
    );
    project = handed_on(
        project,
        "after_module",
        "declare module 'x' {\n  export function useToken() { return 0; }\n}\nfunction useToken() { return 1; }\nexport default useToken;\n",
    );
    project = handed_on(
        project,
        "nested_first",
        "export function outer() {\n  function useToken() { return 0; }\n  return useToken();\n}\nconst useToken = () => outer();\nexport default useToken;\n",
    );
    let indexed = project.index();
    let graph = indexed.graph();
    for (dir, _) in NO_TOP_LEVEL {
        assert_hands_on_nothing(graph, dir);
    }
    for (dir, line) in [
        ("ns_first", 2),
        ("member_first", 2),
        ("nested_first", 5),
        ("overload", 3),
        ("after_module", 4),
    ] {
        assert_eq!(
            called_by(graph, &format!("app_{dir}")),
            [format!("function src/{dir}/useToken.ts:useToken@{line}")],
            "{dir}: the top-level declaration is the default\n{}",
            graph.report()
        );
    }
}

/// The clause form, `export { X as default }`, reads the same rule: a
/// function declared with overload signatures is one binding.
#[test]
fn a_clause_default_is_only_a_top_level_declaration_of_its_name() {
    let mut project = Project::new();
    for (dir, module) in NO_TOP_LEVEL {
        project = handed_on(
            project,
            dir,
            &format!("{module}export {{ {} as default }};\n", default_name(dir)),
        );
    }
    project = handed_on(
        project,
        "ns_first",
        "namespace api { export function useToken() { return 0; } }\nfunction useToken() { return 1; }\nexport { useToken as default };\n",
    );
    project = handed_on(
        project,
        "overload",
        "export function useToken(a: string): string;\nexport function useToken(a: number): number;\nexport function useToken(a: any) { return a; }\nexport { useToken as default };\n",
    );
    let indexed = project.index();
    let graph = indexed.graph();
    for (dir, _) in NO_TOP_LEVEL {
        assert_hands_on_nothing(graph, dir);
    }
    for (dir, line) in [("ns_first", 2), ("overload", 3)] {
        assert_eq!(
            called_by(graph, &format!("app_{dir}")),
            [format!("function src/{dir}/useToken.ts:useToken@{line}")],
            "{dir}\n{}",
            graph.report()
        );
    }
}

/// The CommonJS form, `module.exports = X`, in JavaScript: an object's
/// method of the name is no default; a top-level function after it is.
#[test]
fn a_commonjs_default_handed_on_is_only_a_top_level_declaration_of_its_name() {
    let project = Project::new()
        .file(
            "src/only/m.js",
            "const api = { useToken: function () { return 0; } };\nexports.api = api;\nmodule.exports = useToken;\n",
        )
        .file(
            "src/own/m.js",
            "const api = { useToken: function () { return 0; } };\nfunction useToken() {\n  return 1;\n}\nmodule.exports = useToken;\n",
        );
    let project = ["only", "own"].into_iter().fold(project, |project, dir| {
        project
            .file(
                &format!("src/{dir}/barrel.js"),
                "import useToken from './m';\nexport { useToken as useCjsToken };\n",
            )
            .file(
                &format!("src/{dir}/app.js"),
                &format!(
                    "import {{ useCjsToken }} from './barrel';\nexport function app_{dir}() {{\n  return useCjsToken();\n}}\n"
                ),
            )
    });
    let indexed = project.index();
    let graph = indexed.graph();
    assert_eq!(
        called_by(graph, "app_only"),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
    graph.assert_unresolved("function app_only", "calls", "useCjsToken");
    assert_eq!(
        called_by(graph, "app_own"),
        ["function src/own/m.js:useToken@2"],
        "{}",
        graph.report()
    );
}

/// An `export *` forwards no default (ES modules): a module that states no
/// default of its own and forwards a module that does hands on nothing as
/// its default, whether it also exports a function or only the `export *`.
/// A module that states its default, by clause or by statement, beside an
/// `export *` hands on its own; so does one whose clause default has a
/// nested function and an object's method of its name, beside an `export
/// *` of a module with a default of its own.
#[test]
fn an_export_star_forwards_no_default_to_a_name_handed_on() {
    let modules = [
        (
            "none",
            "export function f() { return 0; }\nexport * from './other';\n",
        ),
        ("only_star", "export * from './other';\n"),
        (
            "clause",
            "function hidden() { return 0; }\nexport { hidden as default };\nexport * from './other';\n",
        ),
        (
            "stmt",
            "function hidden() { return 0; }\nexport default hidden;\nexport * from './other';\n",
        ),
        (
            "nested",
            "export const o = { hidden() { return 0; } };\nfunction hidden() { return 0; }\nexport function outer() {\n  function hidden() { return -0; }\n  return hidden();\n}\nexport { hidden as default };\nexport * from './other';\n",
        ),
    ];
    let mut project = Project::new();
    for (dir, module) in modules {
        project = project
            .file(&format!("src/{dir}/m.ts"), module)
            .file(
                &format!("src/{dir}/other.ts"),
                "function other() { return 3; }\nexport default other;\n",
            )
            .file(
                &format!("src/{dir}/barrel.ts"),
                "import d from './m';\nexport { d as given };\n",
            )
            .file(
                &format!("src/{dir}/app.ts"),
                &format!(
                    "import {{ given }} from './barrel';\nexport function app_{dir}() {{\n  return given();\n}}\n"
                ),
            );
    }
    let indexed = project.index();
    let graph = indexed.graph();
    for dir in ["none", "only_star"] {
        assert_eq!(
            called_by(graph, &format!("app_{dir}")),
            Vec::<String>::new(),
            "{dir}\n{}",
            graph.report()
        );
        graph.assert_unresolved(&format!("function app_{dir}"), "calls", "given");
    }
    for (dir, line) in [("clause", 1), ("stmt", 1), ("nested", 2)] {
        assert_eq!(
            called_by(graph, &format!("app_{dir}")),
            [format!("function src/{dir}/m.ts:hidden@{line}")],
            "{dir}\n{}",
            graph.report()
        );
    }
}

const VUE_HEAD: &str = "<script lang=\"ts\">\nimport { defineComponent } from 'vue';\n";

/// Single-file components read by TypeScript and by component importers:
/// the default a barrel hands on renamed, by clause (`export { Inner as
/// default }`) and by statement (`export default Inner`); the clause form
/// imported by default directly; a component library's `export { default
/// as Tok } from './Tok.vue'`; a Vue `<script>`'s, a Svelte module
/// script's and an Astro frontmatter's `export { helper as util }`.
fn components() -> Project {
    let clause = format!(
        "{VUE_HEAD}const Inner = defineComponent({{ name: 'Inner' }});\nexport {{ Inner as default }};\n</script>\n<template><div/></template>\n"
    );
    let statement = format!(
        "{VUE_HEAD}const Inner = defineComponent({{ name: 'Inner' }});\nexport default Inner;\n</script>\n<template><div/></template>\n"
    );
    let barrel = "import useToken from './Tok.vue';\nexport { useToken as useInternalToken };\n";
    Project::new()
        .file("src/f2c/Tok.vue", &clause)
        .file("src/f2c/internal.ts", barrel)
        .file(
            "src/f2c/app.ts",
            "import { useInternalToken } from './internal';\nexport function app_f2c() {\n  return useInternalToken();\n}\n",
        )
        .file("src/f2s/Tok.vue", &statement)
        .file("src/f2s/internal.ts", barrel)
        .file(
            "src/f2s/app.ts",
            "import { useInternalToken } from './internal';\nexport function app_f2s() {\n  return useInternalToken();\n}\n",
        )
        .file("src/direct/Tok.vue", &clause)
        .file(
            "src/direct/app.ts",
            "import Tok from './Tok.vue';\nexport function app_direct() {\n  return Tok();\n}\n",
        )
        .file("src/fwd/Tok.vue", &statement)
        .file(
            "src/fwd/index.ts",
            "export { default as Tok } from './Tok.vue';\n",
        )
        .file(
            "src/fwd/app.ts",
            "import { Tok } from './index';\nexport function app_fwd() {\n  return Tok();\n}\n",
        )
        .file(
            "src/fwd/Parent.vue",
            &format!(
                "{VUE_HEAD}import Tok from './Tok.vue';\nexport function use_fwd() {{ return Tok(); }}\n</script>\n<template><Tok/></template>\n"
            ),
        )
        .file(
            "src/mbase/Tok.vue",
            "<script lang=\"ts\">\nfunction helper() { return 1; }\nexport { helper as util };\n</script>\n",
        )
        .file(
            "src/mbase/a.ts",
            "import { util } from './Tok.vue';\nexport function f_base() {\n  return util();\n}\n",
        )
        .file(
            "src/mbase/B.vue",
            "<script lang=\"ts\">\nimport { util } from './Tok.vue';\nexport function g_base() { return util(); }\n</script>\n",
        )
        .file(
            "src/mrev/Tok.vue",
            "<script lang=\"ts\">\nimport { ref } from 'vue';\nfunction helper() { return ref(1); }\nexport { helper as util };\n</script>\n",
        )
        .file(
            "src/mrev/a.ts",
            "import { util } from './Tok.vue';\nexport function f_rev() {\n  return util();\n}\n",
        )
        .file(
            "src/sv/Card.svelte",
            "<script context=\"module\" lang=\"ts\">\nfunction helper() { return 1; }\nexport { helper as util };\n</script>\n<div/>\n",
        )
        .file(
            "src/sv/router.ts",
            "import { util } from './Card.svelte';\nexport function route_sv() {\n  return util();\n}\n",
        )
        .file(
            "src/sv/Parent.svelte",
            "<script lang=\"ts\">\nimport { util } from './Card.svelte';\nexport function use_sv() { return util(); }\n</script>\n<div/>\n",
        )
        .file("src/astro/h.ts", "export function helper() {\n  return 1;\n}\n")
        .file(
            "src/astro/Layout.astro",
            "---\nimport { helper } from './h';\nexport { helper as util };\n---\n<div/>\n",
        )
        .file(
            "src/astro/use.ts",
            "import { util } from './Layout.astro';\nexport function use_astro() {\n  return util();\n}\n",
        )
}

/// What each caller of [`components`] reaches.
const COMPONENT_TARGETS: [(&str, &str); 11] = [
    (
        "app_f2c",
        "component src/f2c/Tok.vue:src/f2c/Tok.vue::Tok@1",
    ),
    (
        "app_f2s",
        "component src/f2s/Tok.vue:src/f2s/Tok.vue::Tok@1",
    ),
    (
        "app_direct",
        "component src/direct/Tok.vue:src/direct/Tok.vue::Tok@1",
    ),
    (
        "app_fwd",
        "component src/fwd/Tok.vue:src/fwd/Tok.vue::Tok@1",
    ),
    (
        "use_fwd",
        "component src/fwd/Tok.vue:src/fwd/Tok.vue::Tok@1",
    ),
    ("f_base", "function src/mbase/Tok.vue:helper@2"),
    ("g_base", "function src/mbase/Tok.vue:helper@2"),
    ("f_rev", "function src/mrev/Tok.vue:helper@3"),
    ("route_sv", "function src/sv/Card.svelte:helper@2"),
    ("use_sv", "function src/sv/Card.svelte:helper@2"),
    ("use_astro", "function src/astro/h.ts:helper@1"),
];

/// The callers of `expected` whose targets differ, with what they reach.
fn mismatches(graph: &Graph, expected: &[(&str, &str)]) -> Vec<String> {
    expected
        .iter()
        .filter_map(|&(caller, target)| {
            let found = called_by(graph, caller);
            (found != [target]).then(|| format!("{caller}: {found:?}, want [{target}]"))
        })
        .collect()
}

/// A component's default is its component, whichever way its script names
/// a binding as the default and whoever reads it, and its `export { a as b
/// }` binds for a TypeScript and a component importer alike: with one
/// resolver thread, where the first reader decided the file's re-exports
/// for the whole run, and with the default pool.
#[test]
fn a_component_files_exports_read_the_same_for_every_importer() {
    let one = OsStr::new("1");
    let (single, _) = components().index_with_env(&[("RAYON_NUM_THREADS", one)]);
    let pooled = components().index();
    let wrong = [
        ("one thread", single.graph()),
        ("default threads", pooled.graph()),
    ]
    .map(|(threads, graph)| (threads, mismatches(graph, &COMPONENT_TARGETS)));
    assert!(
        wrong.iter().all(|(_, wrong)| wrong.is_empty()),
        "{wrong:#?}\n{}",
        single.graph().report()
    );
}

/// A Vue component whose script names `Inner` as its default, by clause
/// (`export { Inner as default }`) or by statement (`export default
/// Inner`), default imported by a barrel and handed on renamed: the name
/// through the barrel is the component, as a default import of the file
/// is (upstream's `esmDefaultExport` answers a component file's component),
/// with one resolver thread and with the default pool. The project is the
/// follow-up check's fixture as written: in it one thread once reached
/// `constant Inner` every time.
#[test]
fn a_component_default_handed_on_by_clause_is_the_component() {
    for (form, default) in [
        ("clause", "export { Inner as default };"),
        ("statement", "export default Inner;"),
    ] {
        let project = || {
            Project::new()
                .file(
                    "src/theme/Tok.vue",
                    &format!(
                        "{VUE_HEAD}const Inner = defineComponent({{ name: 'Inner' }});\n{default}\n</script>\n<template><div/></template>\n"
                    ),
                )
                .file(
                    "src/theme/internal.ts",
                    "import useToken from './Tok.vue';\nexport { useToken as useInternalToken };\n",
                )
                .file(
                    "src/app.ts",
                    "import { useInternalToken } from './theme/internal';\nexport function App() { return useInternalToken(); }\n",
                )
        };
        let one = OsStr::new("1");
        let (single, _) = project().index_with_env(&[("RAYON_NUM_THREADS", one)]);
        let pooled = project().index();
        for (threads, graph) in [
            ("one thread", single.graph()),
            ("default threads", pooled.graph()),
        ] {
            assert_eq!(
                called_by(graph, "App"),
                ["component src/theme/Tok.vue:src/theme/Tok.vue::Tok@1"],
                "{form}, {threads}\n{}",
                graph.report()
            );
        }
    }
}

/// Modules whose default names a declaration that binds the name only
/// inside a function or a statement block, or only a function expression's
/// own name: a function declared in an immediately invoked function, in a
/// test's callback or a wrapper's function, in an `if`, a bare, a `try`, a
/// labelled or a `case` block, a block's `const`, a function expression's
/// name (`export const x = function useToken() {}`, on one line or two, or
/// in parentheses); and the same beside an import of the name, where the
/// program runs and its default is the import's binding.
const NOT_AT_MODULE_SCOPE: [(&str, &str); 17] = [
    (
        "iife",
        "(function () {\n  function useToken() { return 0; }\n  useToken();\n})();\n",
    ),
    (
        "arrow_iife",
        "(() => {\n  function useToken() { return 0; }\n  useToken();\n})();\n",
    ),
    (
        "callback",
        "describe('x', () => {\n  function useToken() { return 0; }\n  useToken();\n});\n",
    ),
    (
        "fn_callback",
        "wrap(function () {\n  function useToken() { return 0; }\n  useToken();\n});\nfunction wrap(f: () => void) { f(); }\n",
    ),
    (
        "if_block",
        "if (Math.random() > 1) {\n  function useToken() { return 0; }\n}\n",
    ),
    ("bare_block", "{\n  function useToken() { return 0; }\n}\n"),
    (
        "try_block",
        "try {\n  function useToken() { return 0; }\n} catch (e) {}\n",
    ),
    (
        "label_block",
        "lbl: {\n  function useToken() { return 0; }\n}\n",
    ),
    (
        "switch_case",
        "switch (1) {\n  case 1: {\n    function useToken() { return 0; }\n  }\n}\n",
    ),
    (
        "block_const",
        "if (Math.random() > 1) {\n  const useToken = () => 0;\n}\n",
    ),
    (
        "fnexpr_name",
        "export const x = function useToken() { return 0; };\n",
    ),
    (
        "fnexpr_next_line",
        "export const x =\n  function useToken() { return 0; };\n",
    ),
    ("paren_fnexpr", "(function useToken() { return 0; });\n"),
    (
        "imp_iife",
        "import useToken from './real';\n(function () {\n  function useToken() { return 0; }\n  useToken();\n})();\n",
    ),
    (
        "imp_callback",
        "import { real as useToken } from './real';\ndescribe('x', () => {\n  function useToken() { return 0; }\n  useToken();\n});\n",
    ),
    (
        "imp_fnexpr",
        "import useToken from './real';\nexport const x = function useToken() { return 0; };\n",
    ),
    (
        "imp_block",
        "import useToken from './real';\nif (Math.random() > 1) {\n  function useToken() { return 0; }\n}\n",
    ),
];

/// Modules that declare their default's name at module scope beside or
/// among such declarations, with the name, the kind and the line of the
/// declaration: a `var` in a block (hoisted to the module), a generator, a
/// `const` with a type (a generic one with commas in its type arguments, as
/// ant-design's `GenerateStyle<TokenWithCommonCls<AliasToken>, CSSObject>`,
/// and one over lines), an `async` function after an immediately invoked
/// one, an `abstract` class after a function expression of the name, and
/// RTK Query's destructured hook.
const AT_MODULE_SCOPE: [(&str, &str, &str, &str, u32); 8] = [
    (
        "var_in_block",
        "if (Math.random() < 2) {\n  var useToken = () => 0;\n}\n",
        "useToken",
        "function",
        2,
    ),
    (
        "generator",
        "export function* useToken() { yield 0; }\n",
        "useToken",
        "function",
        1,
    ),
    (
        "typed_const",
        "export const useToken: () => number = () => 0;\n",
        "useToken",
        "function",
        1,
    ),
    (
        "generic_typed_const",
        "type Wrap<A, B> = (a: A) => B;\nexport const useToken: Wrap<Map<string, number>, string> = (token) => String(token);\n",
        "useToken",
        "function",
        2,
    ),
    (
        "multiline_typed_const",
        "export const useToken: Record<\n  string,\n  number\n> =\n  () => 0;\n",
        "useToken",
        "function",
        5,
    ),
    (
        "after_iife",
        "(function () {\n  function useToken() { return 0; }\n})();\nexport async function useToken() { return 1; }\n",
        "useToken",
        "function",
        4,
    ),
    (
        "after_fnexpr",
        "export const x = function useToken() { return 0; };\nexport abstract class useToken { run() { return 1; } }\n",
        "useToken",
        "class",
        2,
    ),
    (
        "rtk",
        "import { createApi } from '@reduxjs/toolkit/query/react';\nexport const api = createApi({ endpoints: () => ({}) });\nexport const { useGetTokenQuery } = api;\n",
        "useGetTokenQuery",
        "function",
        3,
    ),
];

/// `export default useToken` and `export { useToken as default }` where the
/// module's only declarations of the name bind it inside a function or a
/// block, or name a function expression ([`NOT_AT_MODULE_SCOPE`]): none is
/// a binding of the module, so the name handed on binds nothing. Where the
/// module declares the name at module scope ([`AT_MODULE_SCOPE`]), that
/// declaration is the default.
#[test]
fn a_default_bound_only_inside_a_function_or_a_block_is_no_module_binding() {
    for (form, tail) in [
        ("statement", "export default NAME;\n"),
        ("clause", "export { NAME as default };\n"),
    ] {
        let mut project = Project::new();
        for (dir, module) in NOT_AT_MODULE_SCOPE {
            project = handed_on(
                project,
                dir,
                &format!("{module}{}", tail.replace("NAME", "useToken")),
            );
        }
        for (dir, module, name, _, _) in AT_MODULE_SCOPE {
            project = handed_on(
                project,
                dir,
                &format!("{module}{}", tail.replace("NAME", name)),
            );
        }
        let indexed = project.index();
        let graph = indexed.graph();
        let wrong: Vec<String> = NOT_AT_MODULE_SCOPE
            .iter()
            .filter_map(|&(dir, _)| {
                let found = called_by(graph, &format!("app_{dir}"));
                (!found.is_empty()).then(|| format!("{dir}: {found:?}"))
            })
            .chain(
                AT_MODULE_SCOPE
                    .iter()
                    .filter_map(|&(dir, _, name, kind, line)| {
                        let found = called_by(graph, &format!("app_{dir}"));
                        let want = format!("{kind} src/{dir}/useToken.ts:{name}@{line}");
                        (found != [want.clone()])
                            .then(|| format!("{dir}: {found:?}, want [{want}]"))
                    }),
            )
            .collect();
        assert!(wrong.is_empty(), "{form}: {wrong:#?}\n{}", graph.report());
        for (dir, _) in NOT_AT_MODULE_SCOPE {
            graph.assert_unresolved(&format!("function app_{dir}"), "calls", "useInternalToken");
        }
    }
}

/// `module.exports = useToken` in JavaScript binds the name where the
/// statement is written, read as sloppy code: a function declared in an
/// immediately invoked function or a callback, a function expression's own
/// name and a block's `const` bind nothing for a statement outside them; a
/// function in an `if` block does (Annex B hoists it), as does a function
/// beside the statement inside an immediately invoked function (UMD), and
/// a top-level function for a statement inside an `if`. A module whose
/// immediately invoked function never closes for the reader (a division
/// read as a regular expression hides its `}`) binds nothing, and neither
/// does one that declares the name twice at the top (two functions, or a
/// `var` in a statement block after a conditional's arrow and a function).
#[test]
fn a_commonjs_default_handed_on_binds_where_module_exports_is_written() {
    let modules = [
        (
            "iife_out",
            "(function () {\n  function useToken() { return 0; }\n  useToken();\n})();\nmodule.exports = useToken;\n",
            None,
        ),
        (
            "callback_out",
            "describe('x', function () {\n  function useToken() { return 0; }\n});\nmodule.exports = useToken;\n",
            None,
        ),
        (
            "fnexpr",
            "var x = function useToken() { return 0; };\nmodule.exports = useToken;\n",
            None,
        ),
        (
            "block_const",
            "if (true) {\n  const useToken = () => 0;\n}\nmodule.exports = useToken;\n",
            None,
        ),
        (
            "if_sloppy",
            "if (true) {\n  function useToken() { return 0; }\n}\nmodule.exports = useToken;\n",
            Some(2),
        ),
        (
            "umd_in",
            "(function () {\n  function useToken() { return 0; }\n  module.exports = useToken;\n})();\n",
            Some(2),
        ),
        (
            "exports_in_if",
            "function useToken() { return 0; }\nif (typeof module === 'object') {\n  module.exports = useToken;\n}\n",
            Some(1),
        ),
        (
            "iife_unclosed",
            "(function () {\n  function useToken() { return 0; }\n  return (a + b) / 2 })(); const y = (c + d) / 4\nmodule.exports = useToken;\n",
            None,
        ),
        (
            "two_functions",
            "function useToken() { return 0; }\nfunction useToken() { return 1; }\nmodule.exports = useToken;\n",
            None,
        ),
        (
            "conditional_arrow_after_a_call",
            "const pick = flag ? f() : () => {\n  return 1;\n}\n{\n  var useToken = () => 0;\n}\nfunction useToken() { return 1; }\nmodule.exports = useToken;\n",
            None,
        ),
        (
            "conditional_arrow_after_a_group",
            "const pick = flag ? (a) : (b) => {\n  return b;\n}\n{\n  var useToken = () => 0;\n}\nfunction useToken() { return 1; }\nmodule.exports = useToken;\n",
            None,
        ),
    ];
    let mut project = Project::new();
    for (dir, module, _) in modules {
        project = project
            .file(&format!("src/{dir}/m.js"), module)
            .file(
                &format!("src/{dir}/barrel.js"),
                "import useToken from './m';\nexport { useToken as useCjsToken };\n",
            )
            .file(
                &format!("src/{dir}/app.js"),
                &format!(
                    "import {{ useCjsToken }} from './barrel';\nexport function app_{dir}() {{\n  return useCjsToken();\n}}\n"
                ),
            );
    }
    let indexed = project.index();
    let graph = indexed.graph();
    let wrong: Vec<String> = modules
        .iter()
        .filter_map(|&(dir, _, line)| {
            let found = called_by(graph, &format!("app_{dir}"));
            let want: Vec<String> = line
                .map(|line| format!("function src/{dir}/m.js:useToken@{line}"))
                .into_iter()
                .collect();
            (found != want).then(|| format!("{dir}: {found:?}, want {want:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}\n{}", graph.report());
}

/// Namespaces named by identifiers beyond ASCII words: TypeScript takes any
/// Unicode identifier, and an escape, as a name, dotted or not.
const NON_ASCII_NAMESPACES: [(&str, &str); 4] = [
    (
        "ns_cjk",
        "namespace 工具 {\n  export function useToken() { return 0; }\n}\n",
    ),
    (
        "ns_latin1",
        "namespace café {\n  export function useToken() { return 0; }\n}\n",
    ),
    (
        "ns_dotted_cjk",
        "namespace a.工具 {\n  export function useToken() { return 0; }\n}\n",
    ),
    (
        "ns_escape",
        "namespace \\u0061pi {\n  export function useToken() { return 0; }\n}\n",
    ),
];

/// A member of a namespace whatever its name is no binding of the module,
/// by statement and by clause: the name handed on binds nothing. A
/// top-level function after such a namespace is the default.
#[test]
fn a_default_inside_a_namespace_of_any_name_is_no_module_binding() {
    for (form, tail) in [
        ("statement", "export default useToken;\n"),
        ("clause", "export { useToken as default };\n"),
    ] {
        let mut project = Project::new();
        for (dir, module) in NON_ASCII_NAMESPACES {
            project = handed_on(project, dir, &format!("{module}{tail}"));
        }
        project = handed_on(
            project,
            "ns_cjk_first",
            &format!(
                "namespace 工具 {{\n  export function useToken() {{ return 0; }}\n}}\nfunction useToken() {{ return 1; }}\n{tail}"
            ),
        );
        let indexed = project.index();
        let graph = indexed.graph();
        let wrong: Vec<String> = NON_ASCII_NAMESPACES
            .iter()
            .filter_map(|&(dir, _)| {
                let found = called_by(graph, &format!("app_{dir}"));
                (!found.is_empty()).then(|| format!("{dir}: {found:?}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{form}: {wrong:#?}\n{}", graph.report());
        assert_eq!(
            called_by(graph, "app_ns_cjk_first"),
            ["function src/ns_cjk_first/useToken.ts:useToken@4"],
            "{form}\n{}",
            graph.report()
        );
    }
}

/// A script whose extension is written in capitals (`Comp.JSX`) is a
/// JavaScript-family file, as extraction reads it, not a single-file
/// component: its default is never the first component the React resolver
/// mints in it (`memo(…)`): imported by default directly or handed on by a
/// barrel, the default is what its `export default` names.
#[test]
fn an_upper_case_script_extension_is_no_component_file() {
    let project = Project::new()
        .file(
            "src/Comp.JSX",
            "import React, { memo } from 'react';\nexport const Other = memo(() => <div/>);\nconst Main = () => <span/>;\nexport default Main;\n",
        )
        .file(
            "src/app.jsx",
            "import Main from './Comp.JSX';\nexport function app_direct() {\n  return Main();\n}\n",
        )
        .file(
            "src/internal.js",
            "import Main from './Comp.JSX';\nexport { Main as Primary };\n",
        )
        .file(
            "src/use.jsx",
            "import { Primary } from './internal';\nexport function app_handed() {\n  return Primary();\n}\n",
        );
    let indexed = project.index();
    let graph = indexed.graph();
    assert_eq!(
        called_by(graph, "app_direct"),
        ["function src/Comp.JSX:Main@3"],
        "{}",
        graph.report()
    );
    assert_eq!(
        called_by(graph, "app_handed"),
        ["function src/Comp.JSX:Main@3"],
        "{}",
        graph.report()
    );
}

/// [`handed_on`] with the module written at `src/{dir}/useToken.{extension}`.
fn handed_on_ext(project: Project, dir: &str, extension: &str, module: &str) -> Project {
    project
        .file(&format!("src/{dir}/useToken.{extension}"), module)
        .file(
            &format!("src/{dir}/internal.ts"),
            "import useToken from './useToken';\nexport { useToken as useInternalToken };\n",
        )
        .file(
            &format!("src/{dir}/app.ts"),
            &format!(
                "import {{ useInternalToken }} from './internal';\nexport function app_{dir}() {{\n  return useInternalToken();\n}}\n"
            ),
        )
        .file(
            &format!("src/{dir}/real.ts"),
            "export function real() {\n  return 2;\n}\n",
        )
}

/// Modules whose default names a function or `var` declared inside another
/// function where the module's braces, as the declaration reader reads them,
/// do not show it: an apostrophe in a component's JSX text (`Don't`) or a
/// closing tag's `/` hides the braces after it on its line (in a named
/// component, in a callback whose result a constant holds, in an anonymous
/// function and in an object's method passed to a call), a division
/// followed by another `/` on its line reads as a regular expression, a
/// template nested in another hides a brace, and a function's object return
/// type made its body read as a statement block (a named function's, one
/// in an `if` block, a method's, an anonymous one's, a union's, a function
/// type's object result); and the same
/// beside an import of the name, where the program runs and its default is
/// the import's binding. With each module's extension.
const MISREAD_NESTED: [(&str, &str, &str); 20] = [
    (
        "jsx_apostrophe",
        "tsx",
        "export function App(props: any) {\n  const el = <p>Don't go <a onClick={() => {\n    props.go();\n  }}>here</a></p>;\n  function useToken() { return 0; }\n  return el;\n}\n",
    ),
    (
        "jsx_closing_tag",
        "tsx",
        "export function App(props: any) {\n  const el = <div><b>x</b> {props.c && (<i>y</i>\n  )}</div>;\n  function useToken() { return 0; }\n  return el;\n}\n",
    ),
    (
        "jsx_in_a_callback",
        "tsx",
        "export const items = list.map((s: string) => {\n  const el = <p>Don't go <a onClick={() => {\n  }}>{s}</a></p>;\n  function useToken() { return 0; }\n  return el;\n});\n",
    ),
    (
        "division",
        "ts",
        "export function outer(lo: number, hi: number, x: number) {\n  const mid = (lo + hi) / 2; if (mid > 0) { return x / 2 }\n  function useToken() { return 0 }\n  return useToken()\n}\n",
    ),
    (
        "anonymous_division",
        "ts",
        "run(function (lo: number, hi: number, x: number) {\n  const mid = (lo + hi) / 2; if (mid > 0) { return x / 2 }\n  function useToken() { return 0 }\n});\n",
    ),
    (
        "anonymous_jsx_apostrophe",
        "tsx",
        "wrap(function () {\n  const el = <p>Don't go <a onClick={() => {\n  }}>x</a></p>;\n  function useToken() { return 0; }\n  return el;\n});\n",
    ),
    (
        "object_method_jsx_apostrophe",
        "tsx",
        "register({\n  render() {\n    const el = <p>Don't go <a onClick={() => {\n    }}>x</a></p>;\n    function useToken() { return 0; }\n    return el;\n  }\n});\n",
    ),
    (
        "nested_template",
        "ts",
        "export function f(a: boolean) {\n  const s = `${a ? `}` : ''}`\n  function useToken() { return 0 }\n  return s\n}\n",
    ),
    (
        "object_return",
        "ts",
        "function f(): { a: number } {\n  var useToken = () => 0;\n  return { a: 1 };\n}\n",
    ),
    (
        "object_return_in_if",
        "ts",
        "if (Math.random() > 1) {\n  function f(): { a: number } {\n    var useToken = () => 0;\n    return { a: 1 };\n  }\n}\n",
    ),
    (
        "object_return_method",
        "ts",
        "class A {\n  m(): { a: number } {\n    var useToken = () => 0;\n    return { a: 1 };\n  }\n}\n",
    ),
    (
        "object_return_callback",
        "ts",
        "wrap(function (): { a: number } {\n  var useToken = () => 0;\n  return { a: 1 };\n});\n",
    ),
    (
        "object_return_union_iife",
        "ts",
        "(function (): { a: number } | { b: string } {\n  var useToken = () => 0;\n  return { a: 1 };\n})();\n",
    ),
    (
        "function_type_object_return",
        "ts",
        "wrap(function (): () => { a: number } {\n  var useToken = () => 0;\n  return () => ({ a: 1 });\n});\n",
    ),
    (
        "imp_jsx_apostrophe",
        "tsx",
        "import useToken from './real';\nexport function App(props: any) {\n  const el = <p>Don't go <a onClick={() => {\n    props.go();\n  }}>here</a></p>;\n  function useToken() { return 0; }\n  return el;\n}\n",
    ),
    (
        "imp_jsx_closing_tag",
        "tsx",
        "import useToken from './real';\nexport function App(props: any) {\n  const el = <div><b>x</b> {props.c && (<i>y</i>\n  )}</div>;\n  function useToken() { return 0; }\n  return el;\n}\n",
    ),
    (
        "imp_division",
        "ts",
        "import useToken from './real';\nexport function outer(lo: number, hi: number, x: number) {\n  const mid = (lo + hi) / 2; if (mid > 0) { return x / 2 }\n  function useToken() { return 0 }\n  return useToken()\n}\n",
    ),
    (
        "imp_object_return",
        "ts",
        "import useToken from './real';\nfunction f(): { a: number } {\n  var useToken = () => 0;\n  return { a: 1 };\n}\n",
    ),
    (
        "imp_object_return_callback",
        "ts",
        "import useToken from './real';\nwrap(function (): { a: number } {\n  var useToken = () => 0;\n  return { a: 1 };\n});\n",
    ),
    (
        "imp_function_type_object_return",
        "ts",
        "import useToken from './real';\nwrap(function (): () => { a: number } {\n  var useToken = () => 0;\n  return () => ({ a: 1 });\n});\n",
    ),
];

/// Modules that declare the name at module scope after such a nested
/// declaration of it, with the module-scope declaration's line where that
/// declaration is the default: where the braces the reader reads balance.
/// Where they don't (a `}` closes no block), no reading is trusted and the
/// default is nothing, the nested function anonymous or not.
const MISREAD_NESTED_BEFORE_THE_TOP: [(&str, &str, &str, Option<u32>); 3] = [
    (
        "object_return_before_the_top",
        "ts",
        "function f(): { a: number } {\n  var useToken = () => 1;\n  return { a: useToken() };\n}\nfunction useToken() { return 0; }\n",
        Some(5),
    ),
    (
        "jsx_before_the_top",
        "tsx",
        "export function App(props: any) {\n  const el = <p>Don't go <a onClick={() => {\n    props.go();\n  }}>here</a></p>;\n  function useToken() { return 1; }\n  return el;\n}\nexport function useToken() { return 0; }\n",
        None,
    ),
    (
        "anonymous_division_before_the_top",
        "ts",
        "run(function (lo: number, hi: number, x: number) {\n  const mid = (lo + hi) / 2; if (mid > 0) { return x / 2 }\n  function useToken() { return 0 }\n});\nfunction useToken() { return 1 }\n",
        None,
    ),
];

/// `export default useToken` and `export { useToken as default }` where the
/// module declares the name only inside a function whose braces the
/// declaration reader misreads ([`MISREAD_NESTED`]): extraction names such a
/// declaration by its function, or the braces the reader reads do not
/// balance, so none is a binding of the module and the name handed on binds
/// nothing; where a module-scope declaration follows one
/// ([`MISREAD_NESTED_BEFORE_THE_TOP`]), that declaration is the default
/// where the braces balance, and nothing is where they don't.
#[test]
fn a_default_nested_where_the_braces_misread_is_no_module_binding() {
    for (form, tail) in [
        ("statement", "export default useToken;\n"),
        ("clause", "export { useToken as default };\n"),
    ] {
        let mut project = Project::new();
        for (dir, extension, module) in MISREAD_NESTED {
            project = handed_on_ext(project, dir, extension, &format!("{module}{tail}"));
        }
        for (dir, extension, module, _) in MISREAD_NESTED_BEFORE_THE_TOP {
            project = handed_on_ext(project, dir, extension, &format!("{module}{tail}"));
        }
        let indexed = project.index();
        let graph = indexed.graph();
        let wrong: Vec<String> =
            MISREAD_NESTED
                .iter()
                .filter_map(|&(dir, _, _)| {
                    let found = called_by(graph, &format!("app_{dir}"));
                    (!found.is_empty()).then(|| format!("{dir}: {found:?}"))
                })
                .chain(MISREAD_NESTED_BEFORE_THE_TOP.iter().filter_map(
                    |&(dir, extension, _, line)| {
                        let found = called_by(graph, &format!("app_{dir}"));
                        let want: Vec<String> = line
                            .map(|line| {
                                format!("function src/{dir}/useToken.{extension}:useToken@{line}")
                            })
                            .into_iter()
                            .collect();
                        (found != want).then(|| format!("{dir}: {found:?}, want {want:?}"))
                    },
                ))
                .collect();
        assert!(wrong.is_empty(), "{form}: {wrong:#?}\n{}", graph.report());
        for (dir, _, _) in MISREAD_NESTED {
            graph.assert_unresolved(&format!("function app_{dir}"), "calls", "useInternalToken");
        }
    }
}

/// Modules whose default names a class with decorators, which extraction
/// starts the class's node at: on the class's line or the lines above it
/// (past a comment), a call's arguments with a brace in a string, after
/// `export`, before `abstract`, and one in parentheses; with the class's
/// line.
const DECORATED_CLASSES: [(&str, &str, u32); 7] = [
    (
        "decorator_call",
        "@Injectable()\nclass useToken { run() { return 0; } }\n",
        1,
    ),
    (
        "decorator_inline",
        "@dec class useToken { run() { return 0; } }\n",
        1,
    ),
    (
        "decorator_after_export",
        "export @dec class useToken { run() { return 0; } }\n",
        1,
    ),
    (
        "decorators_over_lines",
        "@a.b({ x: '{', y: [1] })\n@c\nclass useToken { run() { return 0; } }\n",
        1,
    ),
    (
        "decorator_before_abstract",
        "@dec abstract class useToken { run() { return 0; } }\n",
        1,
    ),
    (
        "decorator_before_a_comment",
        "@dec()\n// note\nclass useToken { run() { return 0; } }\n",
        1,
    ),
    (
        "decorator_in_parentheses",
        "@(foo.bar) class useToken { run() { return 0; } }\n",
        1,
    ),
];

/// `export default useToken` and `export { useToken as default }` where the
/// module's class of the name has decorators ([`DECORATED_CLASSES`]): the
/// class is the module's binding, and the name handed on instantiates it.
#[test]
fn a_decorated_class_is_a_module_binding() {
    for (form, tail) in [
        ("statement", "export default useToken;\n"),
        ("clause", "export { useToken as default };\n"),
    ] {
        let mut project = Project::new();
        for (dir, module, _) in DECORATED_CLASSES {
            project = handed_on(project, dir, &format!("{module}{tail}"));
        }
        let indexed = project.index();
        let graph = indexed.graph();
        let wrong: Vec<String> = DECORATED_CLASSES
            .iter()
            .filter_map(|&(dir, _, line)| {
                let found = called_by(graph, &format!("app_{dir}"));
                let want = format!("class src/{dir}/useToken.ts:useToken@{line}");
                (found != [want.clone()]).then(|| format!("{dir}: {found:?}, want [{want}]"))
            })
            .collect();
        assert!(wrong.is_empty(), "{form}: {wrong:#?}\n{}", graph.report());
    }
}

/// Modules written without semicolons whose function or class of the
/// default's name follows a line that ends with a type argument list's `>`
/// (a type alias's, a function type's return, `satisfies`, nested, over
/// lines, before `async`, in TSX): a statement ends there, so it is the
/// module's declaration. With each module's extension, the declaration's
/// kind and line.
const AFTER_TYPE_ARGUMENTS: [(&str, &str, &str, &str, u32); 8] = [
    (
        "type_arguments",
        "ts",
        "export type Props = Array<string>\nfunction useToken() { return 0 }\n",
        "function",
        2,
    ),
    (
        "promise_return",
        "ts",
        "type F = () => Promise<void>\nfunction useToken() { return 0 }\n",
        "function",
        2,
    ),
    (
        "satisfies_record",
        "ts",
        "export const cfg = { a: 1 } satisfies Record<string, number>\nfunction useToken() { return 0 }\n",
        "function",
        2,
    ),
    (
        "class_after_type_arguments",
        "ts",
        "type Fn = () => Promise<number>\nclass useToken { run() { return 0 } }\n",
        "class",
        2,
    ),
    (
        "nested_type_arguments",
        "ts",
        "type M = Map<string, Array<{ a: number; b: () => void }>>\nfunction useToken() { return 0 }\n",
        "function",
        2,
    ),
    (
        "type_arguments_over_lines",
        "ts",
        "type R = Record<\n  string,\n  number\n>\nfunction useToken() { return 0 }\n",
        "function",
        5,
    ),
    (
        "async_after_type_arguments",
        "ts",
        "type P = Array<string>\nasync function useToken() { return 0 }\n",
        "function",
        2,
    ),
    (
        "tsx_type_arguments",
        "tsx",
        "export type Props = Array<string>\nfunction useToken() { return 0 }\n",
        "function",
        2,
    ),
];

/// `export default useToken` and `export { useToken as default }` where the
/// module's declaration of the name follows a line ending in type arguments
/// with no semicolon ([`AFTER_TYPE_ARGUMENTS`]): that declaration is the
/// module's binding.
#[test]
fn a_declaration_after_a_line_of_type_arguments_is_a_module_binding() {
    for (form, tail) in [
        ("statement", "export default useToken;\n"),
        ("clause", "export { useToken as default };\n"),
    ] {
        let mut project = Project::new();
        for (dir, extension, module, _, _) in AFTER_TYPE_ARGUMENTS {
            project = handed_on_ext(project, dir, extension, &format!("{module}{tail}"));
        }
        let indexed = project.index();
        let graph = indexed.graph();
        let wrong: Vec<String> = AFTER_TYPE_ARGUMENTS
            .iter()
            .filter_map(|&(dir, extension, _, kind, line)| {
                let found = called_by(graph, &format!("app_{dir}"));
                let want = format!("{kind} src/{dir}/useToken.{extension}:useToken@{line}");
                (found != [want.clone()]).then(|| format!("{dir}: {found:?}, want [{want}]"))
            })
            .collect();
        assert!(wrong.is_empty(), "{form}: {wrong:#?}\n{}", graph.report());
    }
}

/// Modules whose function or class of the default's name is the body of an
/// anonymous arrow passed to a call, written on the line after the arrow's
/// `=>` with a type argument list before it (the arrow's return type, a
/// parameter's annotation, an async arrow's `Promise<…>`, in TSX too):
/// extraction names it bare, but it is an expression and no binding of the
/// module; and the same beside an import of the name. With each module's
/// extension.
const AN_ARROWS_BODY: [(&str, &str, &str); 6] = [
    (
        "arrow_return_type",
        "ts",
        "register((): Handler<Req> =>\n  function useToken() { return 0 }\n);\n",
    ),
    (
        "arrow_parameter_type",
        "ts",
        "register((x: Box<number>) =>\n  function useToken() { return 0 }\n);\n",
    ),
    (
        "arrow_parameter_type_tsx",
        "tsx",
        "register((x: Box<number>) =>\n  function useToken() { return 0 }\n);\n",
    ),
    (
        "async_arrow_return_type",
        "ts",
        "app.use(async (): Promise<Fn> =>\n  function useToken() { return 0 }\n);\n",
    ),
    (
        "arrow_returns_a_class",
        "ts",
        "register((Base: Ctor): Ctor<Base> =>\n  class useToken extends Base { run() { return 0 } }\n);\n",
    ),
    (
        "imp_arrow_return_type",
        "ts",
        "import useToken from './real';\nregister((): Handler<Req> =>\n  function useToken() { return 0 }\n);\n",
    ),
];

/// `export default useToken` and `export { useToken as default }` where the
/// module's function or class of the name is an arrow's body
/// ([`AN_ARROWS_BODY`]): the name handed on binds nothing; where a top-level
/// function of the name follows the arrow, that function is the default.
#[test]
fn a_function_an_arrow_returns_after_type_arguments_is_no_module_binding() {
    let before_the_top = "register((): Handler<Req> =>\n  function useToken() { return 0 }\n);\nfunction useToken() { return 1 }\n";
    for (form, tail) in [
        ("statement", "export default useToken;\n"),
        ("clause", "export { useToken as default };\n"),
    ] {
        let mut project = Project::new();
        for (dir, extension, module) in AN_ARROWS_BODY {
            project = handed_on_ext(project, dir, extension, &format!("{module}{tail}"));
        }
        project = handed_on(
            project,
            "arrow_before_the_top",
            &format!("{before_the_top}{tail}"),
        );
        let indexed = project.index();
        let graph = indexed.graph();
        let want = ["function src/arrow_before_the_top/useToken.ts:useToken@4".to_string()];
        let wrong: Vec<String> = AN_ARROWS_BODY
            .iter()
            .filter_map(|&(dir, _, _)| {
                let found = called_by(graph, &format!("app_{dir}"));
                (!found.is_empty()).then(|| format!("{dir}: {found:?}"))
            })
            .chain(
                Some(called_by(graph, "app_arrow_before_the_top"))
                    .filter(|found| found != &want)
                    .map(|found| format!("arrow_before_the_top: {found:?}, want {want:?}")),
            )
            .collect();
        assert!(wrong.is_empty(), "{form}: {wrong:#?}\n{}", graph.report());
        for (dir, _, _) in AN_ARROWS_BODY {
            graph.assert_unresolved(&format!("function app_{dir}"), "calls", "useInternalToken");
        }
    }
}

/// Modules that declare the default's name twice at module scope (two
/// functions in JavaScript, two `var`s, and a `var` in a statement block
/// after an arrow's body and a declaration after it: the arrow a
/// conditional's branch after a call or a parenthesized group, or one with
/// a parenthesized return type), whose default no place in the file
/// decides (the later one runs), with each module's extension.
const TWO_BINDINGS: [(&str, &str, &str); 5] = [
    (
        "two_functions",
        "js",
        "function useToken() { return 0; }\nfunction useToken() { return 1; }\n",
    ),
    (
        "two_vars",
        "ts",
        "var useToken = () => 0;\nvar useToken = () => 1;\n",
    ),
    (
        "conditional_arrow_after_a_call",
        "js",
        "const pick = flag ? f() : () => {\n  return 1;\n}\n{\n  var useToken = () => 0;\n}\nfunction useToken() { return 1; }\n",
    ),
    (
        "conditional_arrow_after_a_group",
        "js",
        "const pick = flag ? (a) : (b) => {\n  return b;\n}\n{\n  var useToken = () => 0;\n}\nfunction useToken() { return 1; }\n",
    ),
    (
        "arrow_with_a_parenthesized_return_type",
        "ts",
        "const g = (a: number): (() => void) => {\n  return () => {};\n}\n{\n  var useToken = () => 0;\n}\nvar useToken = () => 1;\n",
    ),
];

/// Modules whose one binding of the default's name extraction makes more
/// than a declaration of: a function or a class merged with a namespace or
/// an interface of its name, and a function declared with overload
/// signatures; with the binding's kind and line.
const ONE_BINDING_MERGED: [(&str, &str, &str, u32); 4] = [
    (
        "function_and_namespace",
        "function useToken() { return 0; }\nnamespace useToken { export const x = 1; }\n",
        "function",
        1,
    ),
    (
        "class_and_interface",
        "class useToken { run() { return 0; } }\ninterface useToken { x: number }\n",
        "class",
        1,
    ),
    (
        "class_and_namespace",
        "class useToken { run() { return 0; } }\nnamespace useToken { export const y = 1; }\n",
        "class",
        1,
    ),
    (
        "overloads",
        "export function useToken(a: string): string;\nexport function useToken(a: number): number;\nexport function useToken(a: any) { return a; }\n",
        "function",
        3,
    ),
];

/// `export default useToken` and `export { useToken as default }`: where
/// two declarations at module scope bind the name ([`TWO_BINDINGS`]), the
/// name handed on binds nothing, never the first by position; a binding
/// that merges declarations of the name or has overload signatures
/// ([`ONE_BINDING_MERGED`]) is one, and the default.
#[test]
fn a_default_two_declarations_bind_is_no_module_binding() {
    for (form, tail) in [
        ("statement", "export default useToken;\n"),
        ("clause", "export { useToken as default };\n"),
    ] {
        let mut project = Project::new();
        for (dir, extension, module) in TWO_BINDINGS {
            project = handed_on_ext(project, dir, extension, &format!("{module}{tail}"));
        }
        for (dir, module, _, _) in ONE_BINDING_MERGED {
            project = handed_on(project, dir, &format!("{module}{tail}"));
        }
        let indexed = project.index();
        let graph = indexed.graph();
        let wrong: Vec<String> = TWO_BINDINGS
            .iter()
            .filter_map(|&(dir, _, _)| {
                let found = called_by(graph, &format!("app_{dir}"));
                (!found.is_empty()).then(|| format!("{dir}: {found:?}"))
            })
            .chain(
                ONE_BINDING_MERGED
                    .iter()
                    .filter_map(|&(dir, _, kind, line)| {
                        let found = called_by(graph, &format!("app_{dir}"));
                        let want = format!("{kind} src/{dir}/useToken.ts:useToken@{line}");
                        (found != [want.clone()])
                            .then(|| format!("{dir}: {found:?}, want [{want}]"))
                    }),
            )
            .collect();
        assert!(wrong.is_empty(), "{form}: {wrong:#?}\n{}", graph.report());
        for (dir, _, _) in TWO_BINDINGS {
            graph.assert_unresolved(&format!("function app_{dir}"), "calls", "useInternalToken");
        }
    }
}
