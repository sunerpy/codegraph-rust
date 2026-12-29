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
