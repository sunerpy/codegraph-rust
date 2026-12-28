//! How a JS-family import's module path names a project file, through the
//! real pipeline: a Vue, Svelte or Astro component's import and a scoped
//! package a `tsconfig` path maps (`4f3eaf33` #2528), a Vue project's `@/`
//! and `~/` imports (`986de95c` #2633), a `baseUrl` with no `paths`, the
//! importing app's own config and a rooted specifier (`de3eb71d` #2649,
//! `aa016926` #2740, `a38a1ec0` #3028), a JavaScript file importing a
//! TypeScript module (`bf6995e9` #2674), a workspace member's path spelled
//! with a trailing slash or a `.` segment (`8651990a` #2792), and `paths`
//! tried in the order the config declares them, and a side-effect import of
//! a module that exports nothing. Ports the upstream test
//! files at `461a5d87`; their `resolveImportPath` unit cases over a stub
//! context are each rebuilt as a project whose config is the stub's map.

use super::support::{Graph, Project, assert_edge, assert_no_edge, assert_unresolved};

/// The distinct `imports` edges from the nodes of `file` to file nodes, as
/// `target path by resolvedBy`, sorted.
fn module_links(graph: &Graph, file: &str) -> Vec<String> {
    let mut links: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "imports")
        .filter(|edge| {
            graph
                .node(&edge.source)
                .is_some_and(|n| n.file_path == file)
        })
        .filter_map(|edge| {
            let target = graph.node(&edge.target)?;
            (target.kind == "file").then(|| {
                format!(
                    "{} by {}",
                    target.file_path,
                    edge.resolved_by().unwrap_or("?")
                )
            })
        })
        .collect();
    links.sort();
    links.dedup();
    links
}

/// The distinct files the `imports` edges of `file`'s nodes reach.
fn module_files(graph: &Graph, file: &str) -> Vec<String> {
    let mut files: Vec<String> = module_links(graph, file)
        .into_iter()
        .map(|link| link.split(" by ").next().unwrap_or_default().to_string())
        .collect();
    files.dedup();
    files
}

/// The targets of the `calls` edges leaving the nodes `source` matches, as
/// `name @ file`, sorted.
#[track_caller]
fn callees_of(graph: &Graph, source: &str) -> Vec<String> {
    let sources: Vec<&str> = graph
        .nodes_matching(source)
        .into_iter()
        .map(|node| node.id.as_str())
        .collect();
    assert!(
        !sources.is_empty(),
        "`{source}` matches no node\n{}",
        graph.report()
    );
    let mut callees: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls" && sources.contains(&edge.source.as_str()))
        .filter_map(|edge| graph.node(&edge.target))
        .map(|node| format!("{} @ {}", node.name, node.file_path))
        .collect();
    callees.sort();
    callees
}

// ----- 4f3eaf33 (#2528): sfc-alias-module-imports.test.ts -----------------

/// "from a Vue, Svelte or Astro component, by relative path": each
/// component's import statement links the component to the module's file,
/// as a script's does.
#[test]
fn pr2528_a_components_import_links_the_module_file() {
    let project = Project::new()
        .file("package.json", "{\"name\":\"app\"}")
        .file(
            "src/lib/util.ts",
            "export function format(s: string) { return s; }\n",
        )
        .file(
            "src/components/Card.vue",
            "<script setup lang=\"ts\">\nimport { format } from '../lib/util';\nconst title = format('x');\n</script>\n<template><div>{{ title }}</div></template>\n",
        )
        .file(
            "src/components/Badge.svelte",
            "<script lang=\"ts\">\n  import { format } from '../lib/util';\n  const label = format('y');\n</script>\n<span>{label}</span>\n",
        )
        .file(
            "src/pages/index.astro",
            "---\nimport { format } from '../lib/util';\nconst heading = format('z');\n---\n<h1>{heading}</h1>\n",
        )
        .index();
    let graph = project.graph();
    for component in [
        "src/components/Card.vue",
        "src/components/Badge.svelte",
        "src/pages/index.astro",
    ] {
        assert_eq!(
            module_links(graph, component),
            ["src/lib/util.ts by import"],
            "{component}\n{}",
            graph.report()
        );
    }
}

/// "for a scoped package a tsconfig path maps to a project file": the
/// import of `@acme/common` links the file the path names; the outside
/// package `@testing-library/react` links nothing, not even a project file
/// named like its last segment.
#[test]
fn pr2528_a_scoped_package_a_tsconfig_path_maps_links_the_module_file() {
    let project = Project::new()
        .file("package.json", "{\"name\":\"app\"}")
        .file(
            "tsconfig.json",
            "{\"compilerOptions\":{\"baseUrl\":\".\",\"paths\":{\"@acme/common\":[\"./packages/common/src/index.ts\"]}}}",
        )
        .file("packages/common/src/index.ts", "export * from './debounce';\n")
        .file(
            "packages/common/src/debounce.ts",
            "export function debounce(fn: () => void) { return fn; }\n",
        )
        // A namesake of the outside package's last segment.
        .file("src/react.ts", "export function render() { return 1; }\n")
        .file(
            "apps/web/src/search.ts",
            "import { debounce } from '@acme/common';\nimport { render } from '@testing-library/react';\nexport const useTesting = render;\nexport const run = debounce(() => {});\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        module_files(graph, "apps/web/src/search.ts"),
        ["packages/common/src/index.ts"],
        "{}",
        graph.report()
    );
    assert_no_edge!(project, "file:apps/web/src/search.ts" => imports => "file:src/react.ts");
    assert_no_edge!(project, "file:apps/web/src/search.ts" => imports => "function render");
}

/// A side-effect import binds no name, so only the scoped package's path
/// reading links it: `import '@acme/polyfills'` links the file the tsconfig
/// path names, as upstream's `isJsPathSpecifier` (#2528) reads it; the
/// outside package `@testing-library/jest-dom` links nothing.
#[test]
fn pr2528_a_side_effect_import_of_a_mapped_scoped_package_links_the_module_file() {
    let project = Project::new()
        .file("package.json", "{\"name\":\"app\"}")
        .file(
            "tsconfig.json",
            "{\"compilerOptions\":{\"baseUrl\":\".\",\"paths\":{\"@acme/polyfills\":[\"./packages/polyfills/src/index.ts\"]}}}",
        )
        .file("packages/polyfills/src/index.ts", "export const ready = true;\n")
        // A namesake of the outside package's last segment.
        .file("src/jest-dom.ts", "export const dom = 1;\n")
        .file(
            "apps/web/src/main.ts",
            "import '@acme/polyfills';\nimport '@testing-library/jest-dom';\nexport const start = 1;\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        module_files(graph, "apps/web/src/main.ts"),
        ["packages/polyfills/src/index.ts"],
        "{}",
        graph.report()
    );
    assert_no_edge!(project, "file:apps/web/src/main.ts" => imports => "file:src/jest-dom.ts");
}

// ----- a module that imports and exports nothing ------------------------------

/// A module that only imports and runs code exports nothing, and a side-effect
/// import of it still links its file, spelled with the `.js` a TypeScript
/// ES module writes or without an extension: the module path names the file,
/// whatever the file declares (upstream checks a module with no export only
/// when a name is matched, `isVisibleAcrossFiles` at `461a5d87`).
#[test]
fn a_side_effect_import_of_a_module_with_no_export_links_its_file() {
    let project = Project::new()
        .file("src/other.ts", "export function zzz() { return 1; }\n")
        .file(
            "src/sealed.ts",
            "import { zzz } from './other.js';\nfunction f() { zzz(); }\nf();\n",
        )
        .file(
            "src/setup.ts",
            "import { zzz } from './other';\nzzz();\n",
        )
        .file("src/open.ts", "export const q = 1;\n")
        .file(
            "src/main.ts",
            "import './sealed.js';\nimport './setup';\nimport './open.js';\nexport const started = true;\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        module_links(graph, "src/main.ts"),
        [
            "src/open.ts by import",
            "src/sealed.ts by import",
            "src/setup.ts by import",
        ],
        "{}",
        graph.report()
    );
}

/// The file a side-effect import links still keeps its bindings from other
/// files: `hidden()` and `listed()` called by name from the importing file,
/// or from a file that imports nothing, take no edge to the module's
/// functions. `listed` is handed out through a returned object literal,
/// which makes a top-level binding of a module that exports something
/// reachable, so only the rule for a module with no export keeps it.
#[test]
fn a_module_with_no_export_keeps_its_bindings_from_a_name_match() {
    let project = Project::new()
        .file("src/other.ts", "export function zzz() { return 1; }\n")
        .file(
            "src/sealed.ts",
            "import { zzz } from './other';\nfunction hidden() { return zzz(); }\nfunction listed() { return 2; }\nfunction make() { return { listed }; }\nhidden();\nmake();\n",
        )
        .file(
            "src/main.ts",
            "import './sealed';\nexport function run() { return hidden() + listed(); }\n",
        )
        .file(
            "src/elsewhere.ts",
            "export function call() { return hidden() + listed(); }\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        module_files(graph, "src/main.ts"),
        ["src/sealed.ts"],
        "{}",
        graph.report()
    );
    for function in ["function run", "function call"] {
        assert_no_edge!(project, function => calls => "function hidden");
        assert_no_edge!(project, function => calls => "function listed");
    }
    assert_unresolved!(project, "function run" => calls => "hidden");
    assert_unresolved!(project, "function run" => calls => "listed");
}

/// A namespace import and a default import of a module with no export link
/// its file too, as the same imports of a module that exports something do:
/// the import resolver reads the module from the statement, whatever the
/// file declares (upstream `resolveModuleImportToFile` at `461a5d87`, whose
/// file answer returns before any visibility check). A name read through
/// such a binding is still matched by name, which keeps the module's own
/// functions out of reach: `nsSealed.used()` reaches no `used`.
#[test]
fn a_namespace_or_default_import_of_a_module_with_no_export_links_its_file() {
    let project = Project::new()
        .file("src/dep.ts", "export const q = 1;\n")
        .file(
            "src/open.ts",
            "import { q } from './dep';\nexport function used() { return q; }\n",
        )
        .file(
            "src/sealed.ts",
            "import { q } from './dep';\nfunction used() { return q; }\nused();\n",
        )
        .file(
            "src/main.ts",
            "import * as nsOpen from './open';\nimport * as nsSealed from './sealed';\nimport defOpen from './open';\nimport defSealed from './sealed';\nexport function run() { return [nsOpen.used(), nsSealed.used(), defOpen, defSealed]; }\n",
        )
        .index();
    let graph = project.graph();
    for binding in ["nsOpen", "nsSealed", "defOpen", "defSealed"] {
        assert!(
            graph
                .unresolved_matching("file:src/main.ts", "imports", binding)
                .is_empty(),
            "the binding {binding} links its module's file\n{}",
            graph.report()
        );
    }
    // Each statement links the file twice: its module path and its binding.
    let file_edges = |module: &str| {
        graph
            .edges
            .iter()
            .filter(|edge| {
                edge.kind == "imports"
                    && edge.source == "file:src/main.ts"
                    && edge.target == format!("file:{module}")
            })
            .count()
    };
    assert_eq!(
        (file_edges("src/open.ts"), file_edges("src/sealed.ts")),
        (4, 4),
        "{}",
        graph.report()
    );
    assert_no_edge!(project, "function run" => calls => "function used @src/sealed.ts");
    assert_unresolved!(project, "function run" => calls => "nsSealed.used");
}

// ----- 986de95c (#2633): vue-module-imports.test.ts -----------------------

const VUE_PACKAGE: &str = "{\"name\":\"app\",\"dependencies\":{\"vue\":\"^3\"}}";

/// The upstream `PROJECT`: a Vue project whose tsconfig maps `@/`, `~/` and
/// a `#app/` alias that starts like one of Nuxt's virtual modules.
fn vue_project() -> Project {
    Project::new()
        .file("package.json", VUE_PACKAGE)
        .file(
            "tsconfig.json",
            "{\"compilerOptions\":{\"baseUrl\":\".\",\"paths\":{\"@/*\":[\"src/*\"],\"~/*\":[\"src/*\"],\"#app/*\":[\"client/*\"]}}}",
        )
        .file(
            "src/flags.ts",
            "import { REGISTERED_FLAGS } from '@/flags/registry';\nexport function flag(n: string) { return REGISTERED_FLAGS.get(n); }\n",
        )
        .file(
            "src/flags/registry.ts",
            "export const REGISTERED_FLAGS = new Map<string, boolean>();\n",
        )
        .file(
            "src/router.js",
            "import Layout from '@/layout';\nimport Foo from '@/components/Foo.vue';\nimport api from '@/api';\nexport const routes = [Layout, Foo, api];\n",
        )
        .file(
            "src/layout/index.vue",
            "<template><div><slot /></div></template>\n<script>\nexport default { name: \"Layout\" }\n</script>\n",
        )
        .file("src/components/Foo.vue", "<template><p>Foo</p></template>\n")
        .file(
            "src/api/index.js",
            "export default { get() { return 1; } };\n",
        )
        .file(
            "src/tilde.ts",
            "import { helper } from '~/utils/helper';\nexport const h = helper();\n",
        )
        .file(
            "src/utils/helper.ts",
            "export const flagged = 1;\nexport function helper() { return flagged; }\n",
        )
        .file(
            "src/components/Panel.vue",
            "<template><div>{{ names }}</div></template>\n<script setup lang=\"ts\">\nimport { COLUMNS } from '@/table';\nconst names = COLUMNS.map((c) => c.name);\n</script>\n",
        )
        .file("src/table.ts", "export const COLUMNS = [{ name: 'a' }];\n")
        .file(
            "src/elsewhere.ts",
            "import { where } from '#app/where';\nexport const w = where;\n",
        )
        .file("client/where.ts", "export const where = 'client';\n")
        .file(
            "src/virtual.ts",
            "import { useHead } from '#imports';\nexport const head = useHead;\n",
        )
}

/// "links the module's file, as without Vue" and "links the module the way
/// the import resolver does, wherever it can": each module path links the
/// module's file through the import resolver; only a script's `@/layout`,
/// a folder's `index.vue` that a Vue bundler alone finds, is the Vue
/// resolver's, and a Nuxt virtual module keeps naming the importing file.
#[test]
fn pr2633_a_vue_projects_module_imports_link_the_module_file() {
    let project = vue_project().index();
    let graph = project.graph();
    let expected: [(&str, &[&str]); 7] = [
        ("src/components/Panel.vue", &["src/table.ts by import"]),
        ("src/elsewhere.ts", &["client/where.ts by import"]),
        ("src/flags.ts", &["src/flags/registry.ts by import"]),
        (
            "src/router.js",
            &[
                "src/api/index.js by import",
                "src/components/Foo.vue by import",
                "src/layout/index.vue by framework",
            ],
        ),
        ("src/tilde.ts", &["src/utils/helper.ts by import"]),
        ("src/virtual.ts", &["src/virtual.ts by framework"]),
        ("src/table.ts", &[]),
    ];
    for (file, links) in expected {
        assert_eq!(
            module_links(graph, file),
            links,
            "{file}\n{}",
            graph.report()
        );
    }
}

// ----- de3eb71d (#2649): tsconfig-baseurl-imports.test.ts -----------------

/// The berry shape: two admin apps beside each other, each with its own
/// `jsconfig.json` that sets only `baseUrl`.
fn berry() -> Project {
    Project::new()
        .file(
            "package.json",
            "{\"name\":\"admin-templates\",\"private\":true}",
        )
        .file(
            "vite/package.json",
            "{\"name\":\"vite-app\",\"dependencies\":{\"react\":\"^18\",\"react-router-dom\":\"^6\",\"lodash\":\"^4\"}}",
        )
        .file(
            "vite/jsconfig.json",
            "{\"compilerOptions\":{\"baseUrl\":\"src\",\"jsx\":\"react-jsx\"}}",
        )
        .file(
            "vite/src/routes/index.jsx",
            "import { createBrowserRouter } from 'react-router-dom';\nimport MainRoutes from './MainRoutes';\n\nconst router = createBrowserRouter([MainRoutes]);\n\nexport default router;\n",
        )
        .file(
            "vite/src/routes/MainRoutes.jsx",
            "import { lazy } from 'react';\n\nimport MainLayout from 'layout/MainLayout';\nimport Loadable from 'ui-component/Loadable';\n\nconst DashboardDefault = Loadable(lazy(() => import('views/dashboard/Default')));\n\nconst MainRoutes = {\n  path: '/',\n  element: <MainLayout />,\n  children: [\n    {\n      path: 'dashboard',\n      element: <DashboardDefault />\n    }\n  ]\n};\n\nexport default MainRoutes;\n",
        )
        .file(
            "vite/src/layout/MainLayout/index.jsx",
            "export default function MainLayout() {\n  return <main />;\n}\n",
        )
        .file(
            "vite/src/ui-component/Loadable.jsx",
            "export default function Loadable(Component) {\n  return (props) => <Component {...props} />;\n}\n",
        )
        .file(
            "vite/src/views/dashboard/Default/index.jsx",
            "import { formatDate } from 'utils/format';\n\nexport default function Dashboard() {\n  return <section>{formatDate(new Date())}</section>;\n}\n",
        )
        .file(
            "vite/src/utils/format.js",
            "export function formatDate(d) {\n  return String(d);\n}\n",
        )
        // A one-segment specifier, and a binding named like another module.
        .file(
            "vite/src/config.js",
            "export const DEFAULT_THEME_MODE = 'system';\nexport const themes = ['light', 'dark'];\n",
        )
        .file(
            "vite/src/themes/index.jsx",
            "export default function ThemeCustomization({ children }) {\n  return children;\n}\n",
        )
        .file(
            "vite/src/layout/Customization/index.jsx",
            "import { DEFAULT_THEME_MODE, themes } from 'config';\n\nexport default function Customization() {\n  return themes.includes(DEFAULT_THEME_MODE);\n}\n",
        )
        // A folder named like a dependency, and a file named like a Node built-in.
        .file(
            "vite/src/lodash/index.js",
            "export function debounce(fn) {\n  return fn;\n}\n",
        )
        .file("vite/src/events.js", "export class EventEmitter {}\n")
        .file(
            "vite/src/hooks/useSearch.js",
            "import { debounce } from 'lodash';\nimport { EventEmitter } from 'events';\n\nexport function useSearch() {\n  return debounce(() => new EventEmitter());\n}\n",
        )
        .file(
            "vite/src/components/BasePanel.js",
            "export default class BasePanel {}\n",
        )
        .file(
            "vite/src/components/Panel.js",
            "import BasePanel from 'components/BasePanel';\n\nexport class Panel extends BasePanel {}\n",
        )
        .file(
            "remix/package.json",
            "{\"name\":\"remix-app\",\"dependencies\":{\"react\":\"^18\"}}",
        )
        .file("remix/jsconfig.json", "{\"compilerOptions\":{\"baseUrl\":\"app\"}}")
        .file(
            "remix/app/utils/format.js",
            "export function formatDate(d) {\n  return d.toISOString();\n}\n",
        )
        .file(
            "remix/app/routes/index.jsx",
            "import { formatDate } from 'utils/format';\n\nexport default function Index() {\n  return formatDate(new Date());\n}\n",
        )
}

/// "two admin apps with their own baseUrl": an import written from the
/// importing app's `baseUrl` links the file it names (an `index.jsx`, a
/// one-segment module), a binding named like another module is the binding,
/// each app calls its own function, a declared package and a Node built-in
/// keep out of same-named project files, and a class extending a base
/// imported this way keeps its `extends` edge.
#[test]
fn pr2649_an_import_written_from_the_apps_own_base_url_links_the_file() {
    let project = berry().index();
    let graph = project.graph();
    assert_eq!(
        module_files(graph, "vite/src/routes/MainRoutes.jsx"),
        [
            "vite/src/layout/MainLayout/index.jsx",
            "vite/src/ui-component/Loadable.jsx",
        ],
        "{}",
        graph.report()
    );
    assert_eq!(
        module_files(graph, "vite/src/layout/Customization/index.jsx"),
        ["vite/src/config.js"],
        "{}",
        graph.report()
    );
    assert_edge!(project, "file:vite/src/layout/Customization/index.jsx" => imports => "constant themes @vite/src/config.js");
    assert_eq!(
        callees_of(graph, "function Dashboard"),
        ["formatDate @ vite/src/utils/format.js"],
        "{}",
        graph.report()
    );
    assert_eq!(
        callees_of(graph, "function Index"),
        ["formatDate @ remix/app/utils/format.js"],
        "{}",
        graph.report()
    );
    assert_eq!(
        module_files(graph, "vite/src/hooks/useSearch.js"),
        Vec::<String>::new()
    );
    assert_no_edge!(project, "function useSearch" => calls => "function debounce @vite/src/lodash/index.js");
    assert_edge!(project, "class Panel" => extends => "class BasePanel @vite/src/components/BasePanel.js");
}

/// What the route named `name` renders (`layout` false) or renders inside
/// (`layout` true), as `name@path`, sorted (upstream's `routeLinks`).
fn route_links(graph: &Graph, name: &str, layout: bool) -> Vec<String> {
    let routes: Vec<&str> = graph
        .nodes
        .iter()
        .filter(|node| node.kind == "route" && node.name == name)
        .map(|node| node.id.as_str())
        .collect();
    let mut links: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "references" && routes.contains(&edge.source.as_str()))
        .filter(|edge| {
            (edge
                .metadata
                .get("layout")
                .and_then(serde_json::Value::as_bool)
                == Some(true))
                == layout
        })
        .filter_map(|edge| graph.node(&edge.target))
        .map(|node| format!("{}@{}", node.name, node.file_path))
        .collect();
    links.sort();
    links
}

/// "renders a lazily loaded page and the layout around it": the route
/// table `createBrowserRouter([MainRoutes])` reads renders the page its
/// `lazy(() => import('views/dashboard/Default'))` loads from the app's
/// `baseUrl` at `/dashboard`, inside the `MainLayout` imported the same
/// way.
#[test]
fn pr2649_a_lazily_loaded_page_renders_inside_the_layout_around_it() {
    let project = berry().index();
    let graph = project.graph();
    assert_eq!(
        route_links(graph, "/dashboard", false),
        ["Dashboard@vite/src/views/dashboard/Default/index.jsx"],
        "{}",
        graph.report()
    );
    assert_eq!(
        route_links(graph, "/dashboard", true),
        ["MainLayout@vite/src/layout/MainLayout/index.jsx"],
        "{}",
        graph.report()
    );
}

/// "a root catch-all "*" beside a folder named like a dependency": the
/// project's own module resolves, the dependency stays the dependency.
#[test]
fn pr2649_a_root_catch_all_maps_the_projects_module_and_not_a_dependency() {
    let project = Project::new()
        .file(
            "package.json",
            "{\"name\":\"star-app\",\"dependencies\":{\"axios\":\"^1\",\"react\":\"^18\"}}",
        )
        .file(
            "jsconfig.json",
            "{\"compilerOptions\":{\"paths\":{\"*\":[\"./src/*\"]}}}",
        )
        .file(
            "src/axios/index.js",
            "import axios from 'axios';\n\nconst instance = axios.create({ baseURL: '/api' });\n\nexport default instance;\n",
        )
        .file(
            "src/components/Button.jsx",
            "export default function Button() {\n  return <button />;\n}\n",
        )
        .file(
            "src/App.jsx",
            "import axios from 'axios';\nimport Button from 'components/Button';\n\nexport default function App() {\n  axios.get('/users');\n  return <Button />;\n}\n",
        )
        .index();
    assert_eq!(
        module_files(project.graph(), "src/App.jsx"),
        ["src/components/Button.jsx"],
        "{}",
        project.graph().report()
    );
}

/// "never binds a declared package to a same-named project folder": under a
/// root `"baseUrl": "src"`, `lodash` reaches `src/lodash/index.js` only
/// when no manifest declares the package.
#[test]
fn pr2649_a_declared_package_never_binds_a_same_named_project_folder() {
    let tree = |manifest: &str| {
        Project::new()
            .file("package.json", manifest)
            .file("jsconfig.json", "{\"compilerOptions\":{\"baseUrl\":\"src\"}}")
            .file(
                "src/lodash/index.js",
                "export function debounce(fn) {\n  return fn;\n}\n",
            )
            .file(
                "src/hooks/useSearch.js",
                "import { debounce } from 'lodash';\nexport function useSearch() {\n  return debounce(() => 1);\n}\n",
            )
            .index()
    };
    let declared = tree("{\"name\":\"app\",\"dependencies\":{\"lodash\":\"^4\"}}");
    assert_eq!(
        module_files(declared.graph(), "src/hooks/useSearch.js"),
        Vec::<String>::new(),
        "{}",
        declared.graph().report()
    );
    let undeclared = tree("{\"name\":\"app\"}");
    assert_eq!(
        module_files(undeclared.graph(), "src/hooks/useSearch.js"),
        ["src/lodash/index.js"],
        "{}",
        undeclared.graph().report()
    );
    assert_edge!(undeclared, "function useSearch" => calls => "function debounce @src/lodash/index.js", resolved_by = "import");
}

/// "lets a declared package reach a declaration file the project keeps for
/// it, never a module" (cord-field's `"*": ["./typings/*"]`), and "leaves a
/// specifier that names no project file unresolved".
#[test]
fn pr2649_a_declared_package_reaches_only_a_declaration_file_the_project_keeps() {
    let project = Project::new()
        .file(
            "package.json",
            "{\"name\":\"app\",\"dependencies\":{\"legacy-widgets\":\"^1\",\"axios\":\"^1\",\"react\":\"^18\"}}",
        )
        .file(
            "tsconfig.json",
            "{\"compilerOptions\":{\"baseUrl\":\"src\",\"paths\":{\"*\":[\"./typings/*\"]}}}",
        )
        .file(
            "src/typings/legacy-widgets.d.ts",
            "export declare function mount(): void;\n",
        )
        .file(
            "src/axios/index.ts",
            "export function get(): number { return 1; }\n",
        )
        .file(
            "src/scenes/Page.tsx",
            "import { mount } from 'legacy-widgets';\nimport { get } from 'axios';\nimport { useState } from 'react';\nimport 'virtual:pwa-register';\nexport function Page() { mount(); get(); return useState(0); }\n",
        )
        .index();
    assert_eq!(
        module_files(project.graph(), "src/scenes/Page.tsx"),
        ["src/typings/legacy-widgets.d.ts"],
        "{}",
        project.graph().report()
    );
}

/// "binds only a file the index holds, not a folder or node_modules on
/// disk", and "does not read bare specifiers from a config with paths but
/// no baseUrl".
#[test]
fn pr2649_only_an_indexed_file_binds_and_paths_alone_read_no_bare_specifier() {
    let project = Project::new()
        .file("package.json", "{\"name\":\"app\"}")
        .file(
            "tsconfig.json",
            "{\"compilerOptions\":{\"paths\":{\"@/*\":[\"./src/*\"]}}}",
        )
        .file(
            "lib/jsconfig.json",
            "{\"compilerOptions\":{\"baseUrl\":\".\",\"paths\":{\"*\":[\"src/*\",\"node_modules/*\"]}}}",
        )
        .file("lib/node_modules/history/index.js", "export const h = 1;\n")
        .file("lib/src/assets/logo.js", "export const logo = 1;\n")
        .file(
            "lib/src/App.jsx",
            "import { h } from 'history';\nimport 'assets';\nexport const a = h;\n",
        )
        .file(
            "components/Button.jsx",
            "export default function Button() { return 1; }\n",
        )
        .file(
            "src/components/Button.jsx",
            "export default function Button() { return 2; }\n",
        )
        .file(
            "src/App.jsx",
            "import Plain from 'components/Button';\nimport Aliased from '@/components/Button';\nexport const both = [Plain, Aliased];\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        module_files(graph, "lib/src/App.jsx"),
        Vec::<String>::new(),
        "{}",
        graph.report()
    );
    assert_eq!(
        module_files(graph, "src/App.jsx"),
        ["src/components/Button.jsx"],
        "{}",
        graph.report()
    );
}

/// The negative of the plan: a package the manifest declares, `react`,
/// never lands on `src/react.js` under `"baseUrl": "src"`, whichever of the
/// two configs a directory holds is read, `tsconfig.json` first.
#[test]
fn pr2649_a_declared_react_import_never_lands_on_a_project_react_file() {
    let project = Project::new()
        .file(
            "package.json",
            "{\"name\":\"app\",\"dependencies\":{\"react\":\"^18\"}}",
        )
        .file(
            "jsconfig.json",
            "{\"compilerOptions\":{\"baseUrl\":\"src\"}}",
        )
        .file("src/react.js", "export function useState() { return 1; }\n")
        .file(
            "src/App.jsx",
            "import { useState } from 'react';\nexport function App() { return useState(); }\n",
        )
        .index();
    assert_no_edge!(project, "file:src/App.jsx" => imports => "file:src/react.js");
    assert_no_edge!(project, "function App" => calls => "function useState");
}

/// Two configs in one directory: `tsconfig.json` is read before
/// `jsconfig.json`, whichever `baseUrl` each names, so the answer is the
/// configs' and not the order the directory lists them in.
#[test]
fn pr2649_a_directorys_tsconfig_is_read_before_its_jsconfig_in_either_layout() {
    for (tsconfig_base, jsconfig_base, expected) in [
        ("a", "b", "app/a/helpers.js"),
        ("b", "a", "app/b/helpers.js"),
    ] {
        let project = Project::new()
            .file("package.json", "{\"name\":\"root\"}")
            .file(
                "app/tsconfig.json",
                &format!("{{\"compilerOptions\":{{\"baseUrl\":\"{tsconfig_base}\"}}}}"),
            )
            .file(
                "app/jsconfig.json",
                &format!("{{\"compilerOptions\":{{\"baseUrl\":\"{jsconfig_base}\"}}}}"),
            )
            .file(
                "app/a/helpers.js",
                "export function util() { return 'a'; }\n",
            )
            .file(
                "app/b/helpers.js",
                "export function util() { return 'b'; }\n",
            )
            .file(
                "app/main.js",
                "import { util } from 'helpers';\nexport function main() { return util(); }\n",
            )
            .index();
        assert_eq!(
            module_files(project.graph(), "app/main.js"),
            [expected],
            "tsconfig {tsconfig_base}, jsconfig {jsconfig_base}\n{}",
            project.graph().report()
        );
    }
}

// ----- aa016926 (#2740): rooted imports through the app's own paths --------

/// The bigbluebutton shape: an app's own JSONC `tsconfig.json` maps a rooted
/// specifier through `"/*": ["*"]`.
fn bigbluebutton() -> Project {
    Project::new()
        .file(
            "package.json",
            "{\"name\":\"bigbluebutton\",\"private\":true}",
        )
        .file(
            "bigbluebutton-html5/package.json",
            "{\"name\":\"bbb-html5\",\"dependencies\":{\"react\":\"^18\",\"styled-components\":\"^5\"}}",
        )
        .file(
            "bigbluebutton-html5/tsconfig.json",
            "{\n  \"compilerOptions\": {\n    /* Module Resolution Options */\n    \"baseUrl\": \".\",\n    \"paths\": {\n      /* Support absolute /imports/* with a leading '/' */\n      \"/*\": [\"*\"]\n    }\n  }\n}\n",
        )
        .file(
            "bigbluebutton-html5/imports/ui/components/common/icon/component.jsx",
            "const Icon = ({ iconName }) => <i className={iconName} />;\nexport default Icon;\n",
        )
        .file(
            "bigbluebutton-html5/imports/utils/format.js",
            "export function formatTime(time) {\n  return String(time);\n}\n",
        )
        // A namesake that a name match takes.
        .file(
            "bigbluebutton-html5/imports/ui/components/audio/styles.js",
            "import styled from 'styled-components';\nconst Icon = styled.i``;\nexport default { Icon };\n",
        )
        .file(
            "bigbluebutton-html5/imports/ui/components/timer/component.jsx",
            "import Icon from '/imports/ui/components/common/icon/component';\nimport { formatTime } from '/imports/utils/format';\nexport default function Timer({ time }) {\n  return <Icon iconName={formatTime(time)} />;\n}\n",
        )
}

const BBB_ICON: &str = "bigbluebutton-html5/imports/ui/components/common/icon/component.jsx";
const BBB_TIMER: &str = "bigbluebutton-html5/imports/ui/components/timer/component.jsx";

/// "links the module a rooted import names", and "renders and calls what
/// the rooted import binds, not a namesake". The styled wrapper of the same
/// describe is a documented KEEP-RUST difference (KNOWN_DIFFS "JSX
/// render").
#[test]
fn pr2740_a_rooted_import_maps_through_the_apps_own_paths() {
    let project = bigbluebutton().index();
    let graph = project.graph();
    assert_eq!(
        module_files(graph, BBB_TIMER),
        [BBB_ICON, "bigbluebutton-html5/imports/utils/format.js"],
        "{}",
        graph.report()
    );
    assert_edge!(project, "function Timer" => calls => "function formatTime @bigbluebutton-html5/imports/utils/format.js", resolved_by = "import");
    // Nothing in the namesake's file: what the rooted import binds.
    let stray: Vec<String> = callees_of(graph, "function Timer")
        .into_iter()
        .filter(|callee| callee.ends_with("audio/styles.js"))
        .collect();
    assert_eq!(stray, Vec::<String>::new(), "{}", graph.report());
}

/// "never reads a rooted specifier from baseUrl, and leaves a
/// protocol-relative one alone": a nested app's `baseUrl`-only config
/// reads neither `/imports/ui/icon` nor `//cdn.example.com/lib`.
#[test]
fn pr2740_a_rooted_or_protocol_relative_specifier_is_never_read_from_base_url() {
    let project = Project::new()
        .file("package.json", "{\"name\":\"root\"}")
        .file("app/jsconfig.json", "{\"compilerOptions\":{\"baseUrl\":\".\"}}")
        .file("app/imports/ui/icon.js", "export const icon = 1;\n")
        .file("app/cdn.example.com/lib.js", "export const lib = 1;\n")
        .file(
            "app/main.js",
            "import { icon } from '/imports/ui/icon';\nimport { lib } from '//cdn.example.com/lib';\nexport const both = [icon, lib];\n",
        )
        .index();
    assert_eq!(
        module_files(project.graph(), "app/main.js"),
        Vec::<String>::new(),
        "{}",
        project.graph().report()
    );
}

// ----- a38a1ec0 (#3028): dotdot-folder-names.test.ts, the baseUrl case ----

/// "reads a specifier from a baseUrl that is such a folder": `..generated`
/// is a folder of the project, not a path out of it.
#[test]
fn pr3028_a_base_url_folder_named_like_dotdot_generated_is_read() {
    let project = Project::new()
        .file("package.json", "{\"name\":\"app\"}")
        .file(
            "jsconfig.json",
            "{\"compilerOptions\":{\"baseUrl\":\"..generated\"}}",
        )
        .file(
            "..generated/client.ts",
            "export function makeClient() { return 1; }\n",
        )
        .file(
            "src/run.ts",
            "import { makeClient } from 'client';\nexport function run() { return makeClient(); }\n",
        )
        .index();
    assert_eq!(
        module_files(project.graph(), "src/run.ts"),
        ["..generated/client.ts"],
        "{}",
        project.graph().report()
    );
    assert_edge!(project, "function run" => calls => "function makeClient @..generated/client.ts", resolved_by = "import");
}

// ----- bf6995e9 (#2674): js-imports-ts-modules.test.ts ---------------------

/// "links the module the import names, without an extension": a `.jsx` and
/// a `.js` file importing `.tsx`, `.ts` and a folder's `index.ts`.
#[test]
fn pr2674_a_javascript_file_links_the_typescript_module_it_imports() {
    let project = Project::new()
        .file(
            "package.json",
            "{\"name\":\"social\",\"dependencies\":{\"react\":\"^18.2.0\"}}",
        )
        .file(
            "app/features/ui/components/audio_modal.tsx",
            "export default function AudioModal(props: { src: string }) {\n  return <audio src={props.src} />;\n}\n",
        )
        .file(
            "app/utils/time.ts",
            "export function formatTime(seconds: number): string {\n  return String(seconds);\n}\n",
        )
        .file(
            "app/store/index.ts",
            "export function configureStore(): object {\n  return {};\n}\n",
        )
        // A namesake that name matching would have to choose between.
        .file(
            "app/features/video/time.ts",
            "export function formatTime(seconds: number): string {\n  return seconds.toFixed(1);\n}\n",
        )
        .file(
            "app/features/ui/components/modal_root.jsx",
            "import Modal from './audio_modal';\nimport { formatTime } from '../../../utils/time';\n\nexport function ModalRoot(props) {\n  return <Modal src={formatTime(props.seconds)} />;\n}\n",
        )
        .file(
            "app/main.js",
            "import { configureStore } from './store';\n\nexport function start() {\n  return configureStore();\n}\n",
        )
        .index();
    let graph = project.graph();
    assert_eq!(
        module_links(graph, "app/features/ui/components/modal_root.jsx"),
        [
            "app/features/ui/components/audio_modal.tsx by import",
            "app/utils/time.ts by import",
        ],
        "{}",
        graph.report()
    );
    assert_eq!(
        module_links(graph, "app/main.js"),
        ["app/store/index.ts by import"],
        "{}",
        graph.report()
    );
    assert_edge!(project, "function ModalRoot" => calls => "function formatTime @app/utils/time.ts", resolved_by = "import");
    assert_edge!(project, "function start" => calls => "function configureStore @app/store/index.ts", resolved_by = "import");
}

/// "still links the JavaScript module when both exist".
#[test]
fn pr2674_a_javascript_module_beside_its_typescript_twin_keeps_its_importers() {
    let project = Project::new()
        .file("package.json", "{\"name\":\"tools\"}")
        .file(
            "lib/helpers.js",
            "export function slugify(text) {\n  return text.toLowerCase();\n}\n",
        )
        .file(
            "lib/helpers.ts",
            "export function slugify(text: string): string {\n  return text.toLowerCase();\n}\n",
        )
        .file(
            "lib/index.js",
            "import { slugify } from './helpers';\n\nexport function title(text) {\n  return slugify(text);\n}\n",
        )
        .index();
    assert_eq!(
        module_links(project.graph(), "lib/index.js"),
        ["lib/helpers.js by import"],
        "{}",
        project.graph().report()
    );
    assert_edge!(project, "function title" => calls => "function slugify @lib/helpers.js", resolved_by = "import");
}

// ----- 8651990a (#2792): import-path-spelling.test.ts ---------------------

const CHART: &str = "export default function ChartView() { return null; }\nexport function Legend() { return 1; }\n";

/// An app that imports and lazily loads `Chart` through `spec`.
fn chart_app(spec: &str) -> String {
    format!(
        "import {{ lazy }} from 'react';\nimport {{ Legend }} from '{spec}';\nconst Chart = lazy(() => import('{spec}'));\nexport function App() {{ Legend(); return <Chart />; }}\n"
    )
}

/// The upstream `FILES`: one module imported under each spelling, through
/// the `@/` and `src/` conventions, and a workspace member imported as
/// `@acme/ui/` and through a `.` segment.
fn import_spellings() -> super::support::Indexed {
    Project::new()
        .file(
            "package.json",
            "{\"name\":\"root\",\"private\":true,\"workspaces\":[\"packages/*\"],\"dependencies\":{\"react\":\"^18.0.0\"}}",
        )
        .file("src/widgets/Chart/index.tsx", CHART)
        .file("src/Plain.tsx", &chart_app("@/widgets/Chart"))
        .file("src/TrailingSlash.tsx", &chart_app("@/widgets/Chart/"))
        .file("src/DotSegment.tsx", &chart_app("src/widgets/./Chart"))
        .file("src/DoubleSlash.tsx", &chart_app("@/widgets//Chart"))
        .file("src/DotDot.tsx", &chart_app("@/other/../widgets/Chart"))
        .file("src/other/x.ts", "export const x = 1;\n")
        // A trailing slash names the folder, not the file beside it.
        .file(
            "src/cards/Card.tsx",
            "export function Legend() { return 2; }\n",
        )
        .file("src/cards/Card/index.tsx", CHART)
        .file("src/Folder.tsx", &chart_app("@/cards/Card/"))
        .file("packages/ui/package.json", "{\"name\":\"@acme/ui\"}")
        .file("packages/ui/index.tsx", CHART)
        .file(
            "packages/ui/widgets/legend.ts",
            "export function Legend() { return 3; }\n",
        )
        .file(
            "packages/app/package.json",
            "{\"name\":\"app\",\"dependencies\":{\"@acme/ui\":\"workspace:*\",\"react\":\"^18.0.0\"}}",
        )
        .file("packages/app/src/Member.tsx", &chart_app("@acme/ui/"))
        .file(
            "packages/app/src/MemberPath.ts",
            "import { Legend } from '@acme/ui/./widgets/legend';\nexport function show() { return Legend(); }\n",
        )
        .index()
}

/// What the plain spelling gives (upstream's `expectLinked`): the file
/// import, the lazily loaded component, and the named import by import.
#[track_caller]
fn expect_linked(graph: &Graph, file: &str, module: &str) {
    assert_eq!(
        module_files(graph, file),
        [module],
        "{file}\n{}",
        graph.report()
    );
    let callees = callees_of(graph, &format!("function App @{file}"));
    for wanted in [
        format!("ChartView @ {module}"),
        format!("Legend @ {module}"),
    ] {
        assert!(
            callees.contains(&wanted),
            "{file}: {wanted} in {callees:?}\n{}",
            graph.report()
        );
    }
    assert!(
        !callees.iter().any(|callee| callee.starts_with("Chart @")),
        "{file}: {callees:?}"
    );
}

/// "links like the plain spelling", "with a trailing slash", "with a `.`
/// segment, a doubled slash and a `..` segment", and "a trailing slash
/// names the folder, not a same-named file beside it".
#[test]
fn pr2792_an_import_spelled_with_a_trailing_slash_or_a_dot_segment_links_its_file() {
    let project = import_spellings();
    let graph = project.graph();
    for file in [
        "src/Plain.tsx",
        "src/TrailingSlash.tsx",
        "src/DotSegment.tsx",
        "src/DoubleSlash.tsx",
        "src/DotDot.tsx",
    ] {
        expect_linked(graph, file, "src/widgets/Chart/index.tsx");
    }
    expect_linked(graph, "src/Folder.tsx", "src/cards/Card/index.tsx");
    assert_no_edge!(project, "function App @src/Folder.tsx" => calls => "function Legend @src/cards/Card.tsx");
}

/// "through a workspace member": `@acme/ui/` names the member's folder, and
/// `@acme/ui/./widgets/legend` the file under it, as the plain spellings do.
#[test]
fn pr2792_a_workspace_members_path_spelled_with_a_trailing_slash_or_a_dot_links_its_file() {
    let project = import_spellings();
    let graph = project.graph();
    expect_linked(
        graph,
        "packages/app/src/Member.tsx",
        "packages/ui/index.tsx",
    );
    assert_eq!(
        module_files(graph, "packages/app/src/MemberPath.ts"),
        ["packages/ui/widgets/legend.ts"],
        "{}",
        graph.report()
    );
    assert_edge!(project, "function show" => calls => "function Legend @packages/ui/widgets/legend.ts", resolved_by = "import");
}

// ----- paths tried in declaration order -------------------------------------

/// Two `paths` patterns of the same prefix are tried in the order the
/// config declares them, as tsc tries them (`path-alias-overlap.test.ts`
/// case 2, at `461a5d87`): `@x/*/index` first catches `@x/button/index`,
/// and when `@x/*` is declared first it catches it, whichever key sorts
/// first by name.
#[test]
fn paths_of_one_prefix_are_tried_in_declaration_order() {
    for (paths, expected) in [
        (
            "{\"@x/*/index\":[\"widgets/*/index\"],\"@x/*\":[\"lib/*\"]}",
            "src/widgets/button/index.ts",
        ),
        (
            "{\"@x/*\":[\"lib/*\"],\"@x/*/index\":[\"widgets/*/index\"]}",
            "src/lib/button/index.ts",
        ),
    ] {
        let project = Project::new()
            .file("package.json", "{\"name\":\"app\"}")
            .file(
                "tsconfig.json",
                &format!("{{\"compilerOptions\":{{\"baseUrl\":\"./src\",\"paths\":{paths}}}}}"),
            )
            .file(
                "src/widgets/button/index.ts",
                "export function press(): number { return 1; }\n",
            )
            .file(
                "src/lib/button/index.ts",
                "export function press(): number { return 2; }\n",
            )
            .file(
                "src/main.ts",
                "import { press } from '@x/button/index';\nexport function go(): number { return press(); }\n",
            )
            .index();
        assert_eq!(
            module_files(project.graph(), "src/main.ts"),
            [expected],
            "paths {paths}\n{}",
            project.graph().report()
        );
    }
}
