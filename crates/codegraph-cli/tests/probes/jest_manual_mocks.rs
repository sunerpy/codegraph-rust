//! A Jest or Vitest manual mock under `__mocks__/` stands in for a module only
//! while a test runs (upstream `jest-manual-mocks.test.ts`, `e69546e4` #2790,
//! as `461a5d87` has it). Production code means what it would mean were the
//! mocks not indexed: an `import { formatLabel } from 'acme-shared'` the
//! resolver cannot follow falls back to name matching, and the mock beside
//! the code must not be the namesake it picks; nor may a type reference, a
//! construction, an `extends`, a rendered `<Chart />`, a Vue template tag or
//! an event-bus handler mean a mock's declaration. Test code, another mock
//! and a file importing the mock by its own path still reach it. Jest's
//! `moduleNameMapper` and automock act only while Jest runs, so a config
//! mapping the package to the mock changes nothing for production code.
//!
//! Upstream's sixth test, the in-process sync case, is the `sync_convergence`
//! matrix's `typescript_manual_mock_*` cases.

use super::support::{Graph, Project};

const MOCK: &str = "packages/api/__mocks__/acme-shared.tsx";
const REAL: &str = "packages/common/utils.tsx";

/// Upstream's `FILES`, in its order.
const FILES: &[(&str, &str)] = &[
    (
        "package.json",
        r#"{"name":"acme-monorepo","private":true,"workspaces":["packages/*"]}"#,
    ),
    (
        "jest.config.js",
        "module.exports = { moduleNameMapper: { '^acme-shared$': '<rootDir>/packages/api/__mocks__/acme-shared.tsx' }, automock: true };\n",
    ),
    (
        "packages/common/package.json",
        r#"{"name":"acme-shared","version":"1.0.0"}"#,
    ),
    (
        REAL,
        "export function formatLabel(name: string): string { return name.trim(); }
export function isAdmin(role: string): boolean { return role === 'admin'; }
export interface Label { text: string }
export class Client { send(): number { return 1; } }
export class BaseStore { load(): number { return 1; } }
export function Chart() { return null; }
",
    ),
    (
        "packages/api/package.json",
        r#"{"name":"acme-api","dependencies":{"acme-shared":"workspace:*","react":"^18.0.0"}}"#,
    ),
    (
        MOCK,
        "export function formatLabel(name: string): string { return 'mock'; }
export function isAdmin(role: string): boolean { return true; }
export interface Label { text: string; mocked: true }
export class Client { send(): number { return 0; } }
export class BaseStore { load(): number { return 0; } }
export function Chart() { return null; }
export function resetMocks(): void {}
",
    ),
    (
        "packages/api/__mocks__/helpers.ts",
        "export function mockHelper() { return resetMocks(); }\n",
    ),
    (
        "packages/api/src/handler.tsx",
        "import { formatLabel, isAdmin, Client, BaseStore, Chart } from 'acme-shared';
import type { Label } from 'acme-shared';

export function handleRequest(name: string, role: string): string {
  if (!isAdmin(role)) return 'forbidden';
  return formatLabel(name);
}
export function label(l: Label): string { return l.text; }
export function send() { return new Client().send(); }
export class Store extends BaseStore {}
export function View() { return <Chart />; }
",
    ),
    (
        "packages/api/src/handler.test.ts",
        "export function setUp(): void { resetMocks(); }\n",
    ),
    (
        "packages/api/jest.setup.ts",
        "import { resetMocks } from './__mocks__/acme-shared';\nresetMocks();\n",
    ),
    // An event bus the modules share: production code emits; production
    // code registers `handleReady`, which a mock declares too, and a test
    // registers the mock's `onSavedMock`.
    (
        "packages/api/src/bus.ts",
        "import { EventEmitter } from 'events';
export const bus = new EventEmitter();
export function start() {
  bus.emit('ready');
  bus.emit('saved');
}
",
    ),
    (
        "packages/api/src/wire.ts",
        "import { bus } from './bus';
import { handleReady } from './handlers';
export function wire() {
  bus.on('ready', handleReady);
}
",
    ),
    (
        "packages/api/src/handlers.ts",
        "export function handleReady(): void {}\n",
    ),
    (
        "packages/api/__mocks__/handlers.ts",
        "export function handleReady(): void {}\nexport function onSavedMock(): void {}\n",
    ),
    (
        "packages/api/src/bus.test.ts",
        "import { bus } from './bus';
import { onSavedMock } from '../__mocks__/handlers';
export function listen() {
  bus.on('saved', onSavedMock);
}
",
    ),
    // A mock beside one of the app's own modules: an unimported call never
    // means the mock.
    (
        "packages/web/package.json",
        r#"{"name":"web","dependencies":{"vue":"^3.0.0"}}"#,
    ),
    (
        "packages/web/src/api.ts",
        "export function fetchUser(id: string) { return id; }\n",
    ),
    (
        "packages/web/src/__mocks__/api.ts",
        "export function fetchUser(id: string) { return 'mock-' + id; }\nexport function onlyMock() { return 2; }\n",
    ),
    (
        "packages/web/src/page.ts",
        "import { fetchUser } from './api';
export function page() { return fetchUser('1'); }
export function guess() { return onlyMock(); }
",
    ),
    (
        "packages/web/src/components/Badge.vue",
        "<template><span /></template>\n",
    ),
    (
        "packages/web/src/components/__mocks__/Badge.vue",
        "<template><i /></template>\n",
    ),
    // Only a mock declares `Pill`: the template's `<Pill />` is a component
    // from elsewhere.
    (
        "packages/web/src/components/__mocks__/Pill.vue",
        "<template><i /></template>\n",
    ),
    // `__mocks__/` sorts before `avatar/`: a pick by order alone would take
    // the mock.
    (
        "packages/web/src/components/__mocks__/Avatar.vue",
        "<template><i /></template>\n",
    ),
    (
        "packages/web/src/components/avatar/Avatar.vue",
        "<template><img /></template>\n",
    ),
    (
        "packages/web/src/components/Card.vue",
        "<template><div><Badge /><Pill /><Avatar /></div></template>\n",
    ),
];

/// The files of [`FILES`] that import a mock by its own path.
const IMPORT_A_MOCK_BY_PATH: [&str; 2] =
    ["packages/api/jest.setup.ts", "packages/api/src/bus.test.ts"];

fn project(files: &[(&str, &str)]) -> Project {
    files
        .iter()
        .fold(Project::named("acme"), |project, (path, text)| {
            project.file(path, text)
        })
}

/// `kind name@file` of every edge but `contains` leaving the nodes of
/// `file` (upstream `edgesFrom`), in the graph's edge order.
fn edges_from(graph: &Graph, file: &str) -> Vec<String> {
    graph
        .edges
        .iter()
        .filter(|edge| edge.kind != "contains")
        .filter(|edge| {
            graph
                .node(&edge.source)
                .is_some_and(|source| source.file_path == file)
        })
        .filter_map(|edge| {
            let target = graph.node(&edge.target)?;
            Some(format!(
                "{} {}@{}",
                edge.kind, target.name, target.file_path
            ))
        })
        .collect()
}

/// [`edges_from`] with each edge's metadata, sorted: what a production file's
/// edges must keep whether or not the mocks are there.
fn edges_with_metadata_from(graph: &Graph, file: &str) -> Vec<String> {
    let mut edges: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind != "contains")
        .filter(|edge| {
            graph
                .node(&edge.source)
                .is_some_and(|source| source.file_path == file)
        })
        .map(|edge| {
            format!(
                "{} -[{}]-> {} {} at {:?}:{:?}",
                graph.describe(&edge.source),
                edge.kind,
                graph.describe(&edge.target),
                edge.metadata,
                edge.line,
                edge.col
            )
        })
        .collect();
    edges.sort();
    edges
}

#[track_caller]
fn assert_contains(edges: &[String], wanted: &str, graph: &Graph) {
    assert!(
        edges.iter().any(|edge| edge == wanted),
        "expected `{wanted}` in {edges:#?}\n{}",
        graph.report()
    );
}

#[track_caller]
fn assert_lacks(edges: &[String], unwanted: &str, graph: &Graph) {
    assert!(
        edges.iter().all(|edge| edge != unwanted),
        "expected no `{unwanted}` in {edges:#?}\n{}",
        graph.report()
    );
}

/// "is never what production code means by name: the issue's calls and
/// imports reach the package".
#[test]
fn pr2790_production_calls_and_imports_reach_the_package_not_the_mock() {
    let indexed = project(FILES).index();
    let graph = indexed.graph();
    let edges = edges_from(graph, "packages/api/src/handler.tsx");
    let into_mock: Vec<&String> = edges
        .iter()
        .filter(|edge| edge.ends_with(&format!("@{MOCK}")))
        .collect();
    assert!(
        into_mock.is_empty(),
        "production code links into the mock: {into_mock:#?}\n{}",
        graph.report()
    );
    // What the name means without the mock: the workspace package's own
    // function.
    for wanted in [
        format!("calls formatLabel@{REAL}"),
        format!("calls isAdmin@{REAL}"),
        format!("imports formatLabel@{REAL}"),
        format!("imports isAdmin@{REAL}"),
    ] {
        assert_contains(&edges, &wanted, graph);
    }
}

/// "nor a type it names, a class it constructs or extends, or a component
/// it renders".
#[test]
fn pr2790_production_types_constructions_extends_and_renders_skip_the_mock() {
    let indexed = project(FILES).index();
    let graph = indexed.graph();
    let edges = edges_from(graph, "packages/api/src/handler.tsx");
    for kind in [
        "references Label",
        "instantiates Client",
        "extends BaseStore",
        "calls Chart",
    ] {
        assert_lacks(&edges, &format!("{kind}@{MOCK}"), graph);
        assert_contains(&edges, &format!("{kind}@{REAL}"), graph);
    }
}

/// "nor a mock beside the app's own module, from a call or a Vue template".
#[test]
fn pr2790_a_mock_beside_the_apps_own_module_is_not_what_a_call_or_a_vue_template_means() {
    let indexed = project(FILES).index();
    let graph = indexed.graph();
    let page = edges_from(graph, "packages/web/src/page.ts");
    assert_lacks(
        &page,
        "calls onlyMock@packages/web/src/__mocks__/api.ts",
        graph,
    );
    assert_contains(&page, "calls fetchUser@packages/web/src/api.ts", graph);
    let card = edges_from(graph, "packages/web/src/components/Card.vue");
    assert_lacks(
        &card,
        "calls Badge@packages/web/src/components/__mocks__/Badge.vue",
        graph,
    );
    assert_lacks(
        &card,
        "calls Pill@packages/web/src/components/__mocks__/Pill.vue",
        graph,
    );
    assert_contains(
        &card,
        "calls Badge@packages/web/src/components/Badge.vue",
        graph,
    );
    assert_contains(
        &card,
        "calls Avatar@packages/web/src/components/avatar/Avatar.vue",
        graph,
    );
}

/// "nor a handler an event bus pairs with what production code emits".
#[test]
fn pr2790_an_event_bus_pairs_what_production_code_emits_with_no_mock_handler() {
    let indexed = project(FILES).index();
    let graph = indexed.graph();
    let edges = edges_from(graph, "packages/api/src/bus.ts");
    // Registered by production code: the handler it can mean.
    assert_contains(
        &edges,
        "calls handleReady@packages/api/src/handlers.ts",
        graph,
    );
    assert_lacks(
        &edges,
        "calls handleReady@packages/api/__mocks__/handlers.ts",
        graph,
    );
    // Registered by a test: what the test hands the bus, never what
    // production code calls.
    assert_lacks(
        &edges,
        "calls onSavedMock@packages/api/__mocks__/handlers.ts",
        graph,
    );
}

/// "is still reached from test code, from another mock, and through an
/// import of its own path".
#[test]
fn pr2790_test_code_another_mock_and_an_import_of_its_path_still_reach_the_mock() {
    let indexed = project(FILES).index();
    let graph = indexed.graph();
    let wanted = format!("calls resetMocks@{MOCK}");
    for file in [
        "packages/api/src/handler.test.ts",
        "packages/api/__mocks__/helpers.ts",
        "packages/api/jest.setup.ts",
    ] {
        assert_contains(&edges_from(graph, file), &wanted, graph);
    }
}

/// The import that names the mock's own path links its file: a setup file
/// is no test, yet the path it writes is the mock's.
#[test]
fn an_import_of_a_mocks_own_path_links_the_mock_file() {
    let indexed = project(FILES).index();
    let graph = indexed.graph();
    assert_contains(
        &edges_from(graph, "packages/api/jest.setup.ts"),
        &format!("imports acme-shared.tsx@{MOCK}"),
        graph,
    );
}

/// Production code's edges, metadata included, are the ones an index of the
/// same tree without the mocks (and the files importing a mock by its path)
/// holds: the mocks change nothing production code means.
#[test]
fn production_edges_equal_those_of_the_tree_without_its_mocks() {
    let with_mocks = project(FILES).index();
    let mockless: Vec<(&str, &str)> = FILES
        .iter()
        .copied()
        .filter(|(path, _)| !path.contains("/__mocks__/") && !IMPORT_A_MOCK_BY_PATH.contains(path))
        .collect();
    let without_mocks = project(&mockless).index();
    let production: Vec<&str> = mockless
        .iter()
        .map(|(path, _)| *path)
        .filter(|path| !path.contains(".test."))
        .collect();
    let mut differ = Vec::new();
    for file in &production {
        let expected = edges_with_metadata_from(without_mocks.graph(), file);
        let actual = edges_with_metadata_from(with_mocks.graph(), file);
        if expected != actual {
            differ.push(format!(
                "{file}:\n  without mocks {expected:#?}\n  with mocks {actual:#?}"
            ));
        }
    }
    assert!(
        differ.is_empty(),
        "production edges differ with the mocks indexed:\n{}\n{}",
        differ.join("\n"),
        with_mocks.graph().report()
    );
}

/// Two fresh indexes of the tree agree row for row: which declaration a
/// view hides never depends on the order the namesakes come in.
#[test]
fn two_fresh_indexes_of_a_tree_with_mocks_agree() {
    let first = project(FILES).index();
    let second = project(FILES).index();
    assert_eq!(first.graph().report(), second.graph().report());
}

/// A React Native app whose native module sends two events production code
/// listens for by a handler's name: `onReadyMock`, which only a mock
/// declares, and `onSaved`, which a mock re-declares beside the module's
/// own. `__mocks__/` sorts before `handlers.ts`, so a pick by order alone
/// would take the mock.
const RN_FILES: &[(&str, &str)] = &[
    (
        "package.json",
        r#"{"name":"rn-app","dependencies":{"react-native":"^0.74.0"}}"#,
    ),
    (
        "ios/Native.swift",
        "class Native: RCTEventEmitter {
  func ready() {
    sendEvent(withName: \"evReady\", body: nil)
  }
  func saved() {
    sendEvent(withName: \"evSaved\", body: nil)
  }
}
",
    ),
    (
        "src/__mocks__/handlers.ts",
        "export function onReadyMock(e: unknown) { return e; }\nexport function onSaved(e: unknown) { return e; }\n",
    ),
    (
        "src/handlers.ts",
        "export function onSaved(e: unknown) { return e; }\n",
    ),
    (
        "src/listen.ts",
        "export function named(emitter: any) {
  emitter.on('evReady', onReadyMock);
  emitter.on('evSaved', onSaved);
}
",
    ),
];

/// `source -> target@file (event)` of every `rn-event-channel` edge, sorted.
fn rn_event_channel(graph: &Graph) -> Vec<String> {
    let mut rows: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| {
            edge.metadata
                .get("synthesizedBy")
                .and_then(|by| by.as_str())
                == Some("rn-event-channel")
        })
        .filter_map(|edge| {
            let source = graph.node(&edge.source)?;
            let target = graph.node(&edge.target)?;
            let event = edge
                .metadata
                .get("event")
                .and_then(|event| event.as_str())?;
            Some(format!(
                "{} -> {}@{} ({event})",
                source.qualified_name, target.name, target.file_path
            ))
        })
        .collect();
    rows.sort();
    rows
}

/// The React Native event channel reads a handler name production code
/// registers as if no mock were indexed (KEEP-RUST, KNOWN_DIFFS "Jest and
/// Vitest manual mocks"): a name only a mock declares falls back to the
/// enclosing function, as a name no callable has does, and a name a mock
/// re-declares means the module's own handler. Upstream's channel names the
/// mock and its merge drops the edge.
#[test]
fn the_react_native_event_channel_reads_a_production_handler_name_as_if_no_mock_were_indexed() {
    let with_mocks = project(RN_FILES).index();
    let graph = with_mocks.graph();
    assert_eq!(
        rn_event_channel(graph),
        [
            "Native::ready -> named@src/listen.ts (evReady)",
            "Native::saved -> onSaved@src/handlers.ts (evSaved)",
        ],
        "{}",
        graph.report()
    );
    let mockless: Vec<(&str, &str)> = RN_FILES
        .iter()
        .copied()
        .filter(|(path, _)| !path.contains("/__mocks__/"))
        .collect();
    let without_mocks = project(&mockless).index();
    assert_eq!(
        rn_event_channel(graph),
        rn_event_channel(without_mocks.graph()),
        "{}",
        without_mocks.graph().report()
    );
    for (file, _) in &mockless {
        assert_eq!(
            edges_with_metadata_from(graph, file),
            edges_with_metadata_from(without_mocks.graph(), file),
            "{file}\n{}",
            graph.report()
        );
    }
}
