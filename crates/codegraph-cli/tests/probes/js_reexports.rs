//! What a JS/TS re-export (`export … from './x'`) records and binds, through
//! the real pipeline: an `imports` reference for each name it passes on
//! (G22) and an import of the module it names (`041db101` #2526), each name
//! resolved through that module (`951d575e` #2685), the `type` modifiers and
//! the `export type *` form (`9dc3bc3a` #1955, `cf3e6bc5` #2837, `23eb3929`
//! #2844), and a module namespace handed on by name (`bff60e89` #3353,
//! G24's third shape) or a binding re-exported under another name (G24's
//! second shape), a default import's binding among them, which is what its
//! module's `export default` statement declares or names. Ports the upstream test files at `461a5d87`; the G22 and
//! G24 cases are written after the 2026-10-22 audit's probes, and the
//! `export *` of a module that exports nothing after TypeScript's codefix
//! barrel.

use super::support::{Graph, Project, assert_edge, assert_no_edge};

/// The distinct `imports` edges from `file`'s nodes, as `kind name@path`,
/// sorted.
fn import_targets(graph: &Graph, file: &str) -> Vec<String> {
    let mut targets: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "imports")
        .filter(|edge| {
            graph
                .node(&edge.source)
                .is_some_and(|n| n.file_path == file)
        })
        .filter_map(|edge| graph.node(&edge.target))
        .map(|node| format!("{} {}@{}", node.kind, node.name, node.file_path))
        .collect();
    targets.sort();
    targets.dedup();
    targets
}

/// The `calls` edges of the function named `name`, as `kind qualified
/// (file:line)`, sorted (upstream's `callsFrom`).
#[track_caller]
fn calls_from(graph: &Graph, name: &str) -> Vec<String> {
    let from = graph.nodes_named("function", name);
    assert_eq!(from.len(), 1, "one function {name}\n{}", graph.report());
    let mut calls: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls" && edge.source == from[0].id)
        .filter_map(|edge| graph.node(&edge.target))
        .map(|node| {
            format!(
                "{} {} ({}:{})",
                node.kind, node.qualified_name, node.file_path, node.start_line
            )
        })
        .collect();
    calls.sort();
    calls
}

/// The `import` nodes of `file`, as `name@line`, in line order.
fn import_nodes(graph: &Graph, file: &str) -> Vec<String> {
    let mut nodes: Vec<(i64, String)> = graph
        .nodes
        .iter()
        .filter(|node| node.kind == "import" && node.file_path == file)
        .map(|node| {
            (
                node.start_line,
                format!("{}@{}", node.name, node.start_line),
            )
        })
        .collect();
    nodes.sort();
    nodes.into_iter().map(|(_, node)| node).collect()
}

/// `file`'s stored extraction errors, empty when it has none.
fn errors_of(graph: &Graph, file: &str) -> Vec<String> {
    let record = graph
        .files
        .iter()
        .find(|record| record.path == file)
        .unwrap_or_else(|| panic!("{file} is stored\n{}", graph.report()));
    match &record.errors {
        serde_json::Value::Array(errors) => errors
            .iter()
            .map(|error| error.as_str().unwrap_or_default().to_string())
            .collect(),
        _ => Vec::new(),
    }
}

// ----- G22 and 041db101 (#2526) ---------------------------------------------

/// G22: a barrel's `export { Button } from './Button'` records an `imports`
/// reference for `Button`, the name the module declares, which links the
/// barrel to it, and a renamed one links the original. B 11
/// (`extraction.test.ts`, "a re-export imports its source module"): each
/// re-export statement is an import node named by its module, with a
/// module reference that links the barrel to the module's file.
#[test]
fn g22_pr2526_a_reexport_imports_each_name_and_its_module() {
    let project = Project::new()
        .file("package.json", "{\"name\":\"app\"}")
        .file(
            "src/components/Button.ts",
            "export function Button() { return 1; }\n",
        )
        .file(
            "src/components/Icon.ts",
            "export function BaseIcon() { return 2; }\n",
        )
        .file("src/components/star.ts", "export const star = 1;\n")
        .file("src/components/space.ts", "export const space = 1;\n")
        .file(
            "src/components/index.ts",
            "export { Button } from './Button';\nexport { BaseIcon as Icon } from './Icon';\nexport * from './star';\nexport * as ns from './space';\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        import_nodes(graph, "src/components/index.ts"),
        ["./Button@1", "./Icon@2", "./star@3", "./space@4"],
        "{}",
        graph.report()
    );
    assert_eq!(
        import_targets(graph, "src/components/index.ts"),
        [
            "file Button.ts@src/components/Button.ts",
            "file Icon.ts@src/components/Icon.ts",
            "file space.ts@src/components/space.ts",
            "file star.ts@src/components/star.ts",
            "function BaseIcon@src/components/Icon.ts",
            "function Button@src/components/Button.ts",
        ],
        "{}",
        graph.report()
    );
    // A barrel of re-exports parsed whole has no collapse warning.
    assert_eq!(
        errors_of(graph, "src/components/index.ts"),
        Vec::<String>::new()
    );
}

/// B 11, "a barrel that only re-exports everything is a dependent of the
/// module": `export * from './foo'` alone links the barrel to `foo.ts`.
#[test]
fn pr2526_a_barrel_of_only_export_star_depends_on_its_module() {
    let project = Project::new()
        .file("src/foo.ts", "export function helper(): void {}\n")
        .file("src/index.ts", "export * from './foo';\n")
        .index();
    assert_edge!(project, "file:src/index.ts" => imports => "file:src/foo.ts", resolved_by = "import");
}

/// A barrel whose other line fails to parse still reports it: its
/// re-exports' import nodes are no symbols of its own (upstream's
/// `reExportImports`).
#[test]
fn pr2526_a_reexport_import_node_is_no_symbol_for_the_collapse_warning() {
    let project = Project::new()
        .file("src/foo.ts", "export function helper(): void {}\n")
        .file("src/index.ts", "export * from './foo';\nexport const = ;\n")
        .index();
    let errors = errors_of(project.graph(), "src/index.ts");
    assert!(
        errors
            .iter()
            .any(|error| error.contains("parse produced no symbols")),
        "{errors:?}\n{}",
        project.graph().report()
    );
}

/// A re-export's import node is never a name-match candidate (#965): a call
/// of `helper` in a file that imports nothing does not reach the import node
/// of a barrel's `export { helper } from 'helper'`, nor does the barrel's
/// own reference bind its statement.
#[test]
fn g22_a_reexport_import_node_is_never_a_name_match_candidate() {
    let project = Project::new()
        .file(
            "package.json",
            "{\"name\":\"app\",\"dependencies\":{\"helper\":\"^1\"}}",
        )
        .file("src/index.ts", "export { helper } from 'helper';\n")
        .file("src/use.ts", "export function use() { return helper(); }\n")
        .index();
    assert_no_edge!(project, "function use" => calls => "import helper");
    assert_no_edge!(project, "file:src/index.ts" => imports => "import helper");
}

// ----- 951d575e (#2685): named-reexport-module.test.ts ---------------------

const PACKAGE: &str =
    "{\"name\":\"app\",\"private\":true,\"dependencies\":{\"react\":\"^18\",\"lodash\":\"^4\"}}";

/// "passes on the module's own export, not a namesake elsewhere".
#[test]
fn pr2685_a_reexport_links_its_modules_own_export_not_a_namesake() {
    let project = Project::new()
        .file("package.json", PACKAGE)
        .file(
            "src/table/context/index.ts",
            "export { Provider, Lonely } from './context';\nexport { Provider as TableProvider } from './context';\n",
        )
        .file(
            "src/table/context/context.tsx",
            "export const Provider = 1;\nexport const Lonely = 2;\n",
        )
        .file(
            "src/grid/context.ts",
            "export const Provider = 3;\nexport const Lonely = 4;\n",
        )
        .index();
    assert_eq!(
        import_targets(project.graph(), "src/table/context/index.ts"),
        [
            "constant Lonely@src/table/context/context.tsx",
            "constant Provider@src/table/context/context.tsx",
            "file context.tsx@src/table/context/context.tsx",
        ],
        "{}",
        project.graph().report()
    );
}

/// "follows a module that passes the name on itself".
#[test]
fn pr2685_a_reexport_follows_a_module_that_passes_the_name_on() {
    let project = Project::new()
        .file("package.json", PACKAGE)
        .file("src/kit/index.ts", "export { Button } from './inner';\n")
        .file(
            "src/kit/inner.ts",
            "export { Button } from './button/button';\n",
        )
        .file(
            "src/kit/button/button.tsx",
            "export function Button() {\n  return null;\n}\n",
        )
        .file(
            "src/legacy/Button.tsx",
            "export function Button() {\n  return null;\n}\n",
        )
        .index();
    let graph = project.graph();
    for barrel in ["src/kit/index.ts", "src/kit/inner.ts"] {
        let symbols: Vec<String> = import_targets(graph, barrel)
            .into_iter()
            .filter(|target| !target.starts_with("file "))
            .collect();
        assert_eq!(
            symbols,
            ["function Button@src/kit/button/button.tsx"],
            "{barrel}\n{}",
            graph.report()
        );
    }
}

/// "leaves a name a package passes on to the package", and the plan's
/// negative: `export type { X } from 'vxe-table'` forwarding a declared
/// package's type links no project namesake.
#[test]
fn pr2685_a_name_a_package_passes_on_stays_the_packages() {
    let project = Project::new()
        .file(
            "package.json",
            "{\"name\":\"app\",\"private\":true,\"dependencies\":{\"react\":\"^18\",\"lodash\":\"^4\",\"vxe-table\":\"^4\"}}",
        )
        .file(
            "src/hooks/index.ts",
            "export { debounce } from 'lodash';\nexport { useCounter } from './counter';\nexport type { VxeTableProps } from 'vxe-table';\n",
        )
        .file(
            "src/hooks/counter.ts",
            "export function useCounter() {\n  return 0;\n}\n",
        )
        .file(
            "src/legacy/timing.ts",
            "export function debounce() {\n  return 0;\n}\nexport interface VxeTableProps { decoy: true }\n",
        )
        .index();
    let symbols: Vec<String> = import_targets(project.graph(), "src/hooks/index.ts")
        .into_iter()
        .filter(|target| !target.starts_with("file "))
        .collect();
    assert_eq!(
        symbols,
        ["function useCounter@src/hooks/counter.ts"],
        "{}",
        project.graph().report()
    );
}

// ----- 9dc3bc3a (#1955): ts-type-modifier-imports.test.ts, the project -----

/// "a type imported with a `type` modifier resolves to its declaration":
/// `$` and non-ASCII names bind to the file they are imported from, `import
/// { type Cfg }` reaches `lib/cfg.ts`, and `import type { Cfg }` through a
/// type-only barrel does too, past a decoy name matching would pick.
#[test]
fn pr1955_a_type_imported_with_a_type_modifier_resolves_to_its_declaration() {
    let dollar =
        "export function $fetch() {}\nexport function user$() {}\nexport function café() {}\n";
    let project = Project::new()
        .file(
            "app/cfg-local.ts",
            "export interface Cfg { local: number }\n",
        )
        .file("lib/cfg.ts", "export interface Cfg { real: number }\n")
        .file("lib/index.ts", "export type { Cfg } from './cfg';\n")
        .file(
            "app/inline.ts",
            "import { type Cfg } from '../lib/cfg';\nexport function inline(c: Cfg) { return c; }\n",
        )
        .file(
            "app/barrel.ts",
            "import type { Cfg } from '../lib';\nexport function barrel(c: Cfg) { return c; }\n",
        )
        .file("fx/a.ts", dollar)
        .file("fx/b.ts", dollar)
        .file(
            "fx/main.ts",
            "import { $fetch, user$, café } from './b';\nexport function main() { $fetch(); user$(); café(); }\n",
        )
        .index();
    assert_eq!(
        calls_from(project.graph(), "main"),
        [
            "function $fetch (fx/b.ts:1)",
            "function café (fx/b.ts:3)",
            "function user$ (fx/b.ts:2)",
        ],
        "{}",
        project.graph().report()
    );
    for function in ["inline", "barrel"] {
        assert_edge!(project, &format!("function {function}") => references => "interface Cfg @lib/cfg.ts");
        assert_no_edge!(project, &format!("function {function}") => references => "interface Cfg @app/cfg-local.ts");
    }
}

// ----- cf3e6bc5 (#2837) and 23eb3929 (#2844): ts-export-type-star.test.ts --

/// The issue's barrel, plus the namespace form.
const TYPE_STAR_BARREL: &str = "export { FooClient, FooApiError, type FooClientOptions } from \"./client.js\";\nexport { DAYS_OF_WEEK } from \"./types.js\";\nexport type * from \"./types.js\";\nexport type * as Shapes from \"./shapes.js\";\n";

/// "indexing a barrel with `export type *`": the barrel is stored without a
/// parse error, each re-export's import node keeps its statement as
/// written, `type` included, and a name imported through the barrel reaches
/// the file that declares it, `Schedule` through `export type * from` only.
#[test]
fn pr2837_pr2844_a_barrel_with_export_type_star_parses_and_binds() {
    let project = Project::new()
        .file(
            "packages/sdk/src/client.ts",
            "export interface FooClientOptions { baseUrl: string }\nexport class FooApiError extends Error {}\nexport class FooClient {\n  constructor(private opts: FooClientOptions) {}\n  get(path: string) { return this.opts.baseUrl + path; }\n}\n",
        )
        .file(
            "packages/sdk/src/types.ts",
            "export const DAYS_OF_WEEK = ['mon', 'tue'];\nexport type Schedule = { day: string };\n",
        )
        .file(
            "packages/sdk/src/shapes.ts",
            "export interface Circle { radius: number }\n",
        )
        .file("packages/sdk/src/index.ts", TYPE_STAR_BARREL)
        // Same names, declared where nothing re-exports them.
        .file(
            "app/shapes.ts",
            "export interface FooClientOptions { decoy: true }\nexport type Schedule = { decoy: true };\n",
        )
        .file(
            "app/main.ts",
            "import { FooClient, type FooClientOptions } from \"../packages/sdk/src/index.js\";\nimport type { Schedule } from \"../packages/sdk/src/index.js\";\nexport function run(o: FooClientOptions, s: Schedule) {\n  return new FooClient(o).get(s.day);\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        errors_of(graph, "packages/sdk/src/index.ts"),
        Vec::<String>::new()
    );
    let mut signatures: Vec<(i64, String)> = graph
        .nodes
        .iter()
        .filter(|node| node.kind == "import" && node.file_path == "packages/sdk/src/index.ts")
        .map(|node| (node.start_line, node.signature.clone().unwrap_or_default()))
        .collect();
    signatures.sort();
    assert_eq!(
        signatures
            .into_iter()
            .map(|(_, signature)| signature)
            .collect::<Vec<_>>(),
        TYPE_STAR_BARREL.lines().collect::<Vec<_>>(),
        "{}",
        graph.report()
    );
    let symbols: Vec<String> = import_targets(graph, "app/main.ts")
        .into_iter()
        .filter(|target| !target.starts_with("file "))
        .map(|target| {
            target
                .split_once(' ')
                .map(|(_, rest)| rest.to_string())
                .unwrap_or_default()
        })
        .collect();
    assert_eq!(
        symbols,
        [
            "FooClient@packages/sdk/src/client.ts",
            "FooClientOptions@packages/sdk/src/client.ts",
            "Schedule@packages/sdk/src/types.ts",
        ],
        "{}",
        graph.report()
    );
}

const DECLARE_MODULE: &str = "declare module \"sdk\" {\n  export type * from \"./types\";\n  export function connect(): void;\n}\n";

/// The non-file nodes of `file`, as `kind name`, sorted.
fn nodes_of(graph: &Graph, file: &str) -> Vec<String> {
    let mut nodes: Vec<String> = graph
        .nodes
        .iter()
        .filter(|node| node.file_path == file && node.kind != "file")
        .map(|node| format!("{} {}", node.kind, node.name))
        .collect();
    nodes.sort();
    nodes
}

/// "in a declaration file's declare module body": `export type *` there
/// parses too, and reads as an import of its module.
#[test]
fn pr2837_export_type_star_in_a_declare_module_body_parses() {
    let project = Project::new()
        .file("typings/sdk.d.ts", DECLARE_MODULE)
        .index();
    let graph = project.graph();
    assert_eq!(errors_of(graph, "typings/sdk.d.ts"), Vec::<String>::new());
    assert!(
        nodes_of(graph, "typings/sdk.d.ts").contains(&"import ./types".to_string()),
        "{}",
        graph.report()
    );
}

/// The same upstream test's `function connect`, the bodiless function of
/// an ambient module body, which upstream extracts since #2718.
#[test]
#[ignore = "B-JS4: a bodiless function declared in an ambient module body is extracted with #2718's port"]
fn pr2837_a_bodiless_function_in_a_declare_module_body_is_a_function() {
    let project = Project::new()
        .file("typings/sdk.d.ts", DECLARE_MODULE)
        .index();
    assert_eq!(
        nodes_of(project.graph(), "typings/sdk.d.ts"),
        ["function connect", "import ./types"],
        "{}",
        project.graph().report()
    );
}

// ----- bff60e89 (#3353): js-namespace-reexports.test.ts --------------------

/// The upstream `SCHEMAS`: a module whose namespace `index.ts` hands on by
/// name (zod's `import * as z …; export { z }`), `index2.ts` the same for
/// the module itself, `index3.ts` by `export * as ns3`, and `outer.ts`
/// passing `z` on again.
fn schemas(project: Project) -> Project {
    project
        .file(
            "schemas.ts",
            "export interface ZodString { ipv4(): this; nope(): this; }\nexport function ipv4(): ZodString { return null as any; }\n",
        )
        .file("external.ts", "export * from \"./schemas.js\";\n")
        .file(
            "index.ts",
            "import * as z from \"./external.js\";\nexport { z };\n",
        )
        .file(
            "index2.ts",
            "import * as ns from \"./schemas.js\";\nexport { ns };\n",
        )
        .file("index3.ts", "export * as ns3 from \"./schemas.js\";\n")
        .file("outer.ts", "export { z } from \"./index.js\";\n")
}

/// "is the module, as a namespace import of it is" (#2951; G24's third
/// shape is `fd`, `ns3.ipv4()` through `export * as ns3`).
#[test]
fn pr3353_a_module_namespace_imported_by_name_is_the_module() {
    let project = schemas(Project::new())
        .file(
            "b.ts",
            "import * as z from \"./external.js\";\nexport function fb() { z.ipv4(); }\n",
        )
        .file(
            "a.ts",
            "import { z } from \"./index.js\";\nexport function fa() { z.ipv4(); }\n",
        )
        .file(
            "c.ts",
            "import { ns } from \"./index2.js\";\nexport function fc() { ns.ipv4(); }\n",
        )
        .file(
            "d.ts",
            "import { ns3 } from \"./index3.js\";\nexport function fd() { ns3.ipv4(); }\n",
        )
        .file(
            "e.ts",
            "import { z } from \"./outer.js\";\nexport function fe() { z.ipv4(); }\n",
        )
        .index();
    for function in ["fb", "fa", "fc", "fd", "fe"] {
        assert_eq!(
            calls_from(project.graph(), function),
            ["function ipv4 (schemas.ts:2)"],
            "{function}\n{}",
            project.graph().report()
        );
    }
}

/// "links no method of another type to a member the module does not
/// export".
#[test]
fn pr3353_a_member_the_module_lacks_links_nothing() {
    let project = schemas(Project::new())
        .file(
            "a.ts",
            "import { z } from \"./index.js\";\nexport function fa() { z.nope(); }\n",
        )
        .index();
    assert_eq!(
        calls_from(project.graph(), "fa"),
        Vec::<String>::new(),
        "{}",
        project.graph().report()
    );
}

const FX_DEAF: &str =
    "export const DEAF = {\n  log: async () => undefined,\n  mark: async () => undefined,\n}\n";
const FX_MARK: &str = "export const mark = (entry: unknown): string => String(entry)\n";

/// "answers with a module's own export before an object's same-named
/// method" (#3233), in both orders of the `export *` lines.
#[test]
fn pr3353_an_export_star_barrel_answers_with_a_modules_own_export_first() {
    for barrel in [
        "export * from './deaf.js'\nexport * from './mark.js'\n",
        "export * from './mark.js'\nexport * from './deaf.js'\n",
    ] {
        let project = Project::new()
            .file("fx/deaf.ts", FX_DEAF)
            .file("fx/mark.ts", FX_MARK)
            .file("fx/index.ts", barrel)
            .file(
                "c.ts",
                "import { mark } from './fx'\nexport function useNamed() { return mark(1) }\n",
            )
            .file(
                "d.ts",
                "import * as NS from './fx'\nexport function useNs() { return NS.mark(1) }\n",
            )
            .index();
        for function in ["useNamed", "useNs"] {
            assert_eq!(
                calls_from(project.graph(), function),
                ["function mark (fx/mark.ts:1)"],
                "{function} with\n{barrel}\n{}",
                project.graph().report()
            );
        }
    }
}

/// "does so through `export * as default from` a barrel of itself". The
/// member read through the default binding is upstream #3162's: what the
/// module exports as `mark`, where it states no default.
#[test]
#[ignore = "B-JS3: a member read through a default binding is the module's export of that name (upstream #3162)"]
fn pr3353_an_export_star_barrel_answers_so_through_its_own_default_namespace() {
    let project = Project::new()
        .file("fx/deaf.ts", FX_DEAF)
        .file("fx/mark.ts", FX_MARK)
        .file(
            "fx/index.ts",
            "export * from './deaf.js'\nexport * from './mark.js'\nexport * as default from '.'\n",
        )
        .file(
            "e.ts",
            "import Fixtures from './fx'\nexport function useDefault() { return Fixtures.mark(1) }\n",
        )
        .index();
    assert_eq!(
        calls_from(project.graph(), "useDefault"),
        ["function mark (fx/mark.ts:1)"],
        "{}",
        project.graph().report()
    );
}

/// "still answers with a member when no module exports the name itself".
#[test]
fn pr3353_an_export_star_barrel_still_answers_with_a_member() {
    let project = Project::new()
        .file(
            "fx/deaf.ts",
            "export const DEAF = {\n  mark: async () => undefined,\n}\nexport const { mark } = DEAF\n",
        )
        .file("fx/log.ts", "export const log = (s: string): void => {}\n")
        .file(
            "fx/index.ts",
            "export * from './log.js'\nexport * from './deaf.js'\n",
        )
        .file(
            "c.ts",
            "import { mark } from './fx'\nexport function useNamed() { return mark(1) }\n",
        )
        .index();
    assert_eq!(
        calls_from(project.graph(), "useNamed"),
        ["function DEAF::mark (fx/deaf.ts:2)"],
        "{}",
        project.graph().report()
    );
}

// ----- G24's second shape ----------------------------------------------------

/// G24 (2026-10-22 audit): `import { Card } from './card'; export { Card as
/// AppCard };` hands an imported binding on under another name: `AppCard()`
/// through the barrel is `Card` in `card.ts`, past a namesake of either
/// name elsewhere.
#[test]
fn g24_a_binding_reexported_under_another_name_is_what_it_imports() {
    let project = Project::new()
        .file("src/card.ts", "export function Card() { return 1; }\n")
        .file(
            "src/other/card.ts",
            "export function Card() { return 2; }\n",
        )
        .file(
            "src/other/app.ts",
            "export function AppCard() { return 3; }\n",
        )
        .file(
            "src/index.ts",
            "import { Card } from './card';\nexport { Card as AppCard };\n",
        )
        .file(
            "src/main.ts",
            "import { AppCard } from './index';\nexport function main() { return AppCard(); }\n",
        )
        .index();
    assert_eq!(
        calls_from(project.graph(), "main"),
        ["function Card (src/card.ts:1)"],
        "{}",
        project.graph().report()
    );
}

// ----- G24 through a default import ------------------------------------------

/// The `calls` and `instantiates` edges of the function named `name`, as
/// `file:name` of each target, sorted (upstream's `consumed`).
#[track_caller]
fn consumed_by(graph: &Graph, name: &str) -> Vec<String> {
    let from = graph.nodes_named("function", name);
    assert_eq!(from.len(), 1, "one function {name}\n{}", graph.report());
    let mut targets: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| {
            (edge.kind == "calls" || edge.kind == "instantiates") && edge.source == from[0].id
        })
        .filter_map(|edge| graph.node(&edge.target))
        .map(|node| format!("{}:{}", node.file_path, node.name))
        .collect();
    targets.sort();
    targets.dedup();
    targets
}

/// ant-design's `theme/internal.ts` and `form/Form.tsx`: a module default
/// imports a hook and hands it on by an export clause, `import useToken
/// from './useToken'; export { useToken };`. The hook through the clause is
/// the function the module's `export default function useToken()` writes,
/// not the first function it exports above it (`getComputedToken`,
/// `toNamePathStr`), as a default import of it binds what the module's
/// `export default` statement declares (upstream `statedDefaultExport`,
/// #2432 at `461a5d87`).
#[test]
fn g24_a_default_import_handed_on_by_clause_is_the_declared_default() {
    let project = Project::new()
        .file(
            "src/theme/useToken.ts",
            "export const getComputedToken = (seed: number) => seed + 1;\n\nexport default function useToken(): [number] {\n  return [getComputedToken(1)];\n}\n",
        )
        .file(
            "src/theme/internal.ts",
            "import useToken from './useToken';\nexport { useToken };\n",
        )
        .file(
            "src/form/hooks/useForm.ts",
            "export function toNamePathStr(name: string) {\n  return name;\n}\n\nexport default function useForm() {\n  return toNamePathStr('a');\n}\n",
        )
        .file(
            "src/form/hooks/useWatch.ts",
            "export function watchName() {\n  return 'w';\n}\n\nexport default function useWatch() {\n  return watchName();\n}\n",
        )
        .file(
            "src/form/types.ts",
            "export interface FormInstance {\n  submit(): void;\n}\n",
        )
        .file(
            "src/form/Form.tsx",
            "import useForm from './hooks/useForm';\nimport useWatch from './hooks/useWatch';\nimport type { FormInstance } from './types';\nexport { type FormInstance, useForm, useWatch };\n",
        )
        .file(
            "src/use.ts",
            "import { useToken } from './theme/internal';\nimport { useForm, useWatch } from './form/Form';\nexport function consume() {\n  useToken();\n  useForm();\n  useWatch();\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        consumed_by(graph, "consume"),
        [
            "src/form/hooks/useForm.ts:useForm",
            "src/form/hooks/useWatch.ts:useWatch",
            "src/theme/useToken.ts:useToken",
        ],
        "{}",
        graph.report()
    );
    for wrong in [
        "getComputedToken @src/theme/useToken.ts",
        "function toNamePathStr",
        "function watchName",
    ] {
        graph.assert_no_edge("file:src/use.ts", "imports", wrong);
    }
}

/// Upstream's `default-export-declaration` shapes, each module default
/// imported by `src/lib/index.ts` and handed on by one export clause: the
/// declaration an `export default` statement writes, `async`, a generator
/// on the next line, a class and an abstract class, or the binding it names
/// (`export default Banner`), past an exported function above it. An
/// anonymous default (a function or an arrow function) and an expression
/// default (`export default wrap(Card)`) name no declaration, and the name
/// through the clause binds none of the module's exports, as a fresh name
/// it is.
#[test]
fn g24_a_default_import_handed_on_by_clause_binds_what_the_statement_names() {
    let project = Project::new()
        .file(
            "src/lib/handler.ts",
            "export function listVans() {\n  return [];\n}\n\nexport default async function handler(req: unknown) {\n  return listVans();\n}\n",
        )
        .file(
            "src/lib/store.ts",
            "export function createStore() {\n  return {};\n}\n\nexport default class Store {\n  read() {\n    return 1;\n  }\n}\n",
        )
        .file(
            "src/lib/stream.js",
            "export function emit() {\n  return 1;\n}\n\nexport default\nfunction* stream() {\n  yield emit();\n}\n",
        )
        .file(
            "src/lib/repository.ts",
            "export function connect(): string {\n  return 'db';\n}\n\nexport default abstract class Repository {\n  abstract find(id: string): unknown;\n\n  describe(): string {\n    return connect();\n  }\n}\n",
        )
        .file(
            "src/lib/banner.ts",
            "export function strip() {\n  return 1;\n}\n\nfunction Banner() {\n  return strip();\n}\n\nexport default Banner;\n",
        )
        .file(
            "src/lib/anonymous.js",
            "export function helper() {\n  return 1;\n}\n\nexport default function () {\n  return helper();\n}\n",
        )
        .file(
            "src/lib/arrow.js",
            "export function useThing() {\n  return 1;\n}\n\nexport default () => useThing();\n",
        )
        .file(
            "src/lib/memo.ts",
            "export function wrap<T>(value: T): T {\n  return value;\n}\n\nfunction Card() {\n  return 1;\n}\n\nexport default wrap(Card);\n",
        )
        .file(
            "src/lib/index.ts",
            "import handler from './handler';\nimport Store from './store';\nimport stream from './stream';\nimport Repository from './repository';\nimport Banner from './banner';\nimport runAnonymous from './anonymous';\nimport Arrow from './arrow';\nimport Memo from './memo';\nexport { handler, Store, stream, Repository, Banner, runAnonymous, Arrow, Memo };\n",
        )
        .file(
            "src/use.ts",
            "import { handler, Store, stream, Repository, Banner, runAnonymous, Arrow, Memo } from './lib';\nexport function consume() {\n  handler({});\n  new Store();\n  stream();\n  Banner();\n  runAnonymous();\n  Arrow();\n  Memo();\n}\nexport class Users extends Repository {\n  find(id: string) {\n    return id;\n  }\n}\n",
        )
        .index();
    let graph = project.graph();
    let targets = consumed_by(graph, "consume");
    for right in [
        "src/lib/handler.ts:handler",
        "src/lib/store.ts:Store",
        "src/lib/stream.js:stream",
        "src/lib/banner.ts:Banner",
    ] {
        assert!(
            targets.iter().any(|target| target == right),
            "consume reaches {right}: {targets:?}\n{}",
            graph.report()
        );
    }
    for wrong in [
        "src/lib/handler.ts:listVans",
        "src/lib/store.ts:createStore",
        "src/lib/stream.js:emit",
        "src/lib/banner.ts:strip",
        "src/lib/anonymous.js:helper",
        "src/lib/arrow.js:useThing",
        "src/lib/memo.ts:wrap",
        "src/lib/memo.ts:Card",
    ] {
        assert!(
            !targets.iter().any(|target| target == wrong),
            "consume does not reach {wrong}: {targets:?}\n{}",
            graph.report()
        );
    }
    graph.assert_edge(
        "class Users",
        "extends",
        "class Repository @src/lib/repository.ts",
        None,
    );
}

/// The same defaults handed on under other names, as ant-design's
/// `export { useToken as useInternalToken }` does: no declaration has the
/// name an importer of the clause writes, so only what each module's
/// `export default` statement declares or names can answer it, the
/// declaration (an async function, a generator on the next line, a class,
/// an abstract class) or the binding (`export default Banner`), and an
/// anonymous or expression default answers nothing.
#[test]
fn g24_a_default_import_renamed_by_the_clause_is_what_the_statement_names() {
    let project = Project::new()
        .file(
            "src/lib/handler.ts",
            "export function listVans() {\n  return [];\n}\n\nexport default async function handler(req: unknown) {\n  return listVans();\n}\n",
        )
        .file(
            "src/lib/store.ts",
            "export function createStore() {\n  return {};\n}\n\nexport default class Store {\n  read() {\n    return 1;\n  }\n}\n",
        )
        .file(
            "src/lib/stream.js",
            "export function emit() {\n  return 1;\n}\n\nexport default\nfunction* stream() {\n  yield emit();\n}\n",
        )
        .file(
            "src/lib/repository.ts",
            "export function connect(): string {\n  return 'db';\n}\n\nexport default abstract class Repository {\n  abstract find(id: string): unknown;\n}\n",
        )
        .file(
            "src/lib/banner.ts",
            "export function strip() {\n  return 1;\n}\n\nfunction Banner() {\n  return strip();\n}\n\nexport default Banner;\n",
        )
        .file(
            "src/lib/anonymous.js",
            "export function helper() {\n  return 1;\n}\n\nexport default function () {\n  return helper();\n}\n",
        )
        .file(
            "src/lib/memo.ts",
            "export function wrap<T>(value: T): T {\n  return value;\n}\n\nfunction Card() {\n  return 1;\n}\n\nexport default wrap(Card);\n",
        )
        .file(
            "src/lib/index.ts",
            "import handler from './handler';\nimport Store from './store';\nimport stream from './stream';\nimport Repository from './repository';\nimport Banner from './banner';\nimport anonymous from './anonymous';\nimport memo from './memo';\nexport {\n  handler as useHandler,\n  Store as AppStore,\n  stream as streamOf,\n  Repository as BaseRepository,\n  Banner as AppBanner,\n  anonymous as runAnonymous,\n  memo as Memo,\n};\n",
        )
        .file(
            "src/use.ts",
            "import { useHandler, AppStore, streamOf, BaseRepository, AppBanner, runAnonymous, Memo } from './lib';\nexport function consume() {\n  useHandler({});\n  new AppStore();\n  streamOf();\n  AppBanner();\n  runAnonymous();\n  Memo();\n}\nexport class Users extends BaseRepository {\n  find(id: string) {\n    return id;\n  }\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        consumed_by(graph, "consume"),
        [
            "src/lib/banner.ts:Banner",
            "src/lib/handler.ts:handler",
            "src/lib/store.ts:Store",
            "src/lib/stream.js:stream",
        ],
        "{}",
        graph.report()
    );
    graph.assert_edge(
        "class Users",
        "extends",
        "class Repository @src/lib/repository.ts",
        None,
    );
    graph.assert_unresolved("function consume", "calls", "runAnonymous");
    graph.assert_unresolved("function consume", "calls", "Memo");
}

/// A module that names its default by an export clause, `export { useToken
/// as default }`, states it as an `export default useToken` statement
/// does: the renamed name through a barrel's clause is that function, not
/// the function the module exports above it.
#[test]
fn g24_a_clause_default_handed_on_renamed_is_what_the_clause_exports() {
    let project = Project::new()
        .file(
            "src/theme/useToken.ts",
            "export function getComputedToken() {\n  return 1;\n}\n\nfunction useToken() {\n  return getComputedToken();\n}\n\nexport { useToken as default };\n",
        )
        .file(
            "src/theme/internal.ts",
            "import useToken from './useToken';\nexport { useToken as useInternalToken };\n",
        )
        .file(
            "src/app.ts",
            "import { useInternalToken } from './theme/internal';\nexport function App() {\n  useInternalToken();\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        consumed_by(graph, "App"),
        ["src/theme/useToken.ts:useToken"],
        "{}",
        graph.report()
    );
    graph.assert_no_edge(
        "file:src/app.ts",
        "imports",
        "function getComputedToken @src/theme/useToken.ts",
    );
}

/// The binding a module's export clause names as its default is the
/// module's own, as the binding an `export default useToken` statement
/// names is: a method of an exported object (`api.useToken`) or a function
/// nested in an exported function that shares the name and comes first in
/// the file is a member of something else, not the default handed on.
#[test]
fn g24_a_clause_default_is_the_modules_own_binding_before_a_member_of_its_name() {
    let project = Project::new()
        .file(
            "src/member/useToken.ts",
            "export const api = { useToken: function () { return 0; } };\nfunction useToken() {\n  return 1;\n}\nexport { useToken as default };\n",
        )
        .file(
            "src/member/internal.ts",
            "import useToken from './useToken';\nexport { useToken as useMemberToken };\n",
        )
        .file(
            "src/nested/useToken.ts",
            "export function getComputedToken() {\n  function useToken() {\n    return 0;\n  }\n  return useToken();\n}\nfunction useToken() {\n  return getComputedToken();\n}\nexport { useToken as default };\n",
        )
        .file(
            "src/nested/internal.ts",
            "import useToken from './useToken';\nexport { useToken as useNestedToken };\n",
        )
        .file(
            "src/app.ts",
            "import { useMemberToken } from './member/internal';\nimport { useNestedToken } from './nested/internal';\nexport function MemberApp() {\n  useMemberToken();\n}\nexport function NestedApp() {\n  useNestedToken();\n}\n",
        )
        .index();
    let graph = project.graph();
    let called_by = |caller: &str| {
        let mut targets: Vec<String> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == "calls")
            .filter(|edge| graph.node(&edge.source).is_some_and(|n| n.name == caller))
            .filter_map(|edge| graph.node(&edge.target))
            .map(|node| format!("{}:{}", node.file_path, node.qualified_name))
            .collect();
        targets.sort();
        targets
    };
    assert_eq!(
        [called_by("MemberApp"), called_by("NestedApp")],
        [
            ["src/member/useToken.ts:useToken"],
            ["src/nested/useToken.ts:useToken"]
        ],
        "{}",
        graph.report()
    );
    graph.assert_no_edge(
        "function MemberApp",
        "calls",
        "function api::useToken @src/member/useToken.ts",
    );
    graph.assert_no_edge(
        "function NestedApp",
        "calls",
        "function getComputedToken::useToken @src/nested/useToken.ts",
    );
}

/// A single-file component is its own default export: `import Card from
/// './Card.vue'; export { Card };` hands the component on.
#[test]
fn g24_a_component_handed_on_by_clause_is_the_component() {
    let project = Project::new()
        .file(
            "src/components/Card.vue",
            "<template><div>{{ title }}</div></template>\n<script setup lang=\"ts\">\nconst title = 'card';\n</script>\n",
        )
        .file(
            "src/components/index.ts",
            "import Card from './Card.vue';\nexport { Card };\n",
        )
        .file(
            "src/main.ts",
            "import { Card } from './components';\nexport function mount() {\n  return Card;\n}\n",
        )
        .index();
    let graph = project.graph();
    graph.assert_edge(
        "file:src/main.ts",
        "imports",
        "component src/components/Card.vue::Card",
        Some("import"),
    );
}

// ----- a module that imports and exports nothing ------------------------------

/// TypeScript's codefix barrel: `export * from './fixA'` names a module that
/// only imports and runs code (`registerCodeFix({ … })`) and exports
/// nothing. The barrel still imports it, as it imports a module that exports
/// something: the module path names the file, whatever the file declares
/// (upstream checks a module with no export only when a name is matched,
/// `isVisibleAcrossFiles` at `461a5d87`).
#[test]
fn an_export_star_of_a_module_with_no_export_imports_its_file() {
    let project = Project::new()
        .file(
            "src/reg.ts",
            "export function registerCodeFix(fix: { name: string }) { return fix; }\n",
        )
        .file(
            "src/fixA.ts",
            "import { registerCodeFix } from './reg';\nregisterCodeFix({ name: 'a' });\n",
        )
        .file(
            "src/barrel.ts",
            "export * from './reg';\nexport * from './fixA';\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        import_targets(graph, "src/barrel.ts"),
        ["file fixA.ts@src/fixA.ts", "file reg.ts@src/reg.ts"],
        "{}",
        graph.report()
    );
}
