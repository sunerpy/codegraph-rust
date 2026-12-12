use std::collections::BTreeSet;

use codegraph_core::types::{Edge, EdgeKind, Language, Node, NodeKind};
use codegraph_graph::graph::{
    DefinitionGroups, Direction, GraphTraverser, TraversalOptions, find_all_definitions,
    group_definitions,
};
use codegraph_store::Store;

fn temp_db_path(test_name: &str) -> std::path::PathBuf {
    let mut path = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    path.push(format!(
        "codegraph-graph-traversal-{test_name}-{}-{nanos}.db",
        std::process::id()
    ));
    path
}

#[allow(clippy::too_many_arguments)]
fn node(
    id: &str,
    kind: NodeKind,
    name: &str,
    qualified_name: &str,
    file_path: &str,
    language: Language,
    start_line: i64,
    end_line: i64,
) -> Node {
    Node {
        id: id.to_string(),
        kind,
        name: name.to_string(),
        qualified_name: qualified_name.to_string(),
        file_path: file_path.to_string(),
        language,
        start_line,
        end_line,
        start_column: 0,
        end_column: 0,
        docstring: None,
        signature: None,
        visibility: None,
        is_exported: false,
        is_async: false,
        is_static: false,
        is_abstract: false,
        decorators: Vec::new(),
        type_parameters: Vec::new(),
        return_type: None,
        updated_at: 1,
    }
}

fn edge(source: &str, target: &str, kind: EdgeKind, line: Option<i64>, col: Option<i64>) -> Edge {
    Edge {
        id: None,
        source: source.to_string(),
        target: target.to_string(),
        kind,
        metadata: None,
        line,
        col,
        provenance: None,
    }
}

const APP_FILE: &str = "file:src/app.ts";
const MATH_FILE: &str = "file:src/math.ts";
const GREETER_FILE: &str = "file:tools/greeter.py";
const IMPORT: &str = "import:4ec14e7f870d20bf811e565c9993468c";
const RUN_DEMO: &str = "function:60629aa3876961b8bd3c07c43bbe6a37";
const ADD: &str = "function:cce15011e0125d59f6bef014ae79c04f";
const COUNTER: &str = "class:7ac92ae0dce4208dfad9148e025726c4";
const COUNTER_VALUE: &str = "method:89ae38f0afd5d9ed9a7eb3286a91a590";
const INCREMENT: &str = "method:f501ba98441869bd251c636e30d31e3d";
const GREETER: &str = "class:7ea38da25781893f519b36a80bfe6fb6";
const GREETER_INIT: &str = "method:d9785bc27131eb51e96712a75cf8b935";
const GREET: &str = "method:3c01f33894e563f457be2f29fffca19c";
const MAKE_GREETING: &str = "function:8a6f7270b7e9d62aee91dd9e70f126f3";

fn mini_nodes() -> Vec<Node> {
    use Language::{Python, TypeScript};
    use NodeKind::{Class, File, Function, Import, Method};
    vec![
        node(
            APP_FILE,
            File,
            "app.ts",
            "src/app.ts",
            "src/app.ts",
            TypeScript,
            1,
            10,
        ),
        node(
            IMPORT,
            Import,
            "./math",
            "./math",
            "src/app.ts",
            TypeScript,
            1,
            1,
        ),
        node(
            RUN_DEMO,
            Function,
            "runDemo",
            "runDemo",
            "src/app.ts",
            TypeScript,
            3,
            7,
        ),
        node(
            MATH_FILE,
            File,
            "math.ts",
            "src/math.ts",
            "src/math.ts",
            TypeScript,
            1,
            13,
        ),
        node(ADD, Function, "add", "add", "src/math.ts", TypeScript, 1, 3),
        node(
            COUNTER,
            Class,
            "Counter",
            "Counter",
            "src/math.ts",
            TypeScript,
            5,
            12,
        ),
        node(
            COUNTER_VALUE,
            Method,
            "value",
            "Counter::value",
            "src/math.ts",
            TypeScript,
            6,
            6,
        ),
        node(
            INCREMENT,
            Method,
            "increment",
            "Counter::increment",
            "src/math.ts",
            TypeScript,
            8,
            11,
        ),
        node(
            GREETER_FILE,
            File,
            "greeter.py",
            "tools/greeter.py",
            "tools/greeter.py",
            Python,
            1,
            12,
        ),
        node(
            GREETER,
            Class,
            "Greeter",
            "Greeter",
            "tools/greeter.py",
            Python,
            1,
            6,
        ),
        node(
            GREETER_INIT,
            Method,
            "__init__",
            "Greeter::__init__",
            "tools/greeter.py",
            Python,
            2,
            3,
        ),
        node(
            GREET,
            Method,
            "greet",
            "Greeter::greet",
            "tools/greeter.py",
            Python,
            5,
            6,
        ),
        node(
            MAKE_GREETING,
            Function,
            "make_greeting",
            "make_greeting",
            "tools/greeter.py",
            Python,
            9,
            11,
        ),
    ]
}

/// The resolved + contains edges byte-mirrored from `reference/golden/mini/edges.json`.
fn mini_edges() -> Vec<Edge> {
    use EdgeKind::{Calls, Contains, Imports, Instantiates};
    vec![
        edge(APP_FILE, RUN_DEMO, Calls, Some(9), Some(0)),
        edge(APP_FILE, IMPORT, Imports, Some(1), Some(0)),
        edge(MAKE_GREETING, GREET, Calls, Some(11), Some(11)),
        edge(MAKE_GREETING, GREETER, Instantiates, Some(10), Some(14)),
        edge(INCREMENT, ADD, Calls, Some(9), Some(17)),
        edge(APP_FILE, ADD, Imports, Some(1), Some(18)),
        edge(RUN_DEMO, COUNTER, Instantiates, Some(4), Some(18)),
        edge(RUN_DEMO, INCREMENT, Calls, Some(5), Some(2)),
        edge(RUN_DEMO, ADD, Calls, Some(5), Some(20)),
        edge(RUN_DEMO, INCREMENT, Calls, Some(6), Some(9)),
        edge(APP_FILE, COUNTER, Imports, Some(1), Some(9)),
        edge(COUNTER, COUNTER_VALUE, Contains, None, None),
        edge(COUNTER, INCREMENT, Contains, None, None),
        edge(GREETER, GREET, Contains, None, None),
        edge(GREETER, GREETER_INIT, Contains, None, None),
        edge(APP_FILE, RUN_DEMO, Contains, None, None),
        edge(APP_FILE, IMPORT, Contains, None, None),
        edge(MATH_FILE, COUNTER, Contains, None, None),
        edge(MATH_FILE, ADD, Contains, None, None),
        edge(GREETER_FILE, GREETER, Contains, None, None),
        edge(GREETER_FILE, MAKE_GREETING, Contains, None, None),
    ]
}

fn mini_store(test_name: &str) -> Store {
    let mut store = Store::open(&temp_db_path(test_name)).expect("open temp store");
    store.upsert_nodes(&mini_nodes()).expect("insert nodes");
    store.insert_edges(&mini_edges()).expect("insert edges");
    store
}

fn id_set<I: IntoIterator<Item = String>>(ids: I) -> BTreeSet<String> {
    ids.into_iter().collect()
}

#[test]
fn callers_returns_incoming_call_reference_import_sources() {
    let store = mini_store("callers");
    let traverser = GraphTraverser::new(&store);

    let callers = traverser.get_callers(ADD, 1).expect("callers");
    let got = id_set(callers.iter().map(|c| c.node.id.clone()));

    // RUN_DEMO + INCREMENT call add; APP_FILE imports add.
    let want = id_set([RUN_DEMO, INCREMENT, APP_FILE].map(str::to_string));
    assert_eq!(got, want, "callers(add) mismatch");
}

#[test]
fn callees_returns_outgoing_call_reference_import_targets() {
    let store = mini_store("callees");
    let traverser = GraphTraverser::new(&store);

    let callees = traverser.get_callees(RUN_DEMO, 1).expect("callees");
    let got = id_set(callees.iter().map(|c| c.node.id.clone()));

    // runDemo calls increment (x2, deduped) and add, and instantiates Counter:
    // class instantiation is a caller/callee edge (upstream #774/#804).
    let want = id_set([INCREMENT, ADD, COUNTER].map(str::to_string));
    assert_eq!(got, want, "callees(runDemo) mismatch");
}

#[test]
fn impact_depth_2_matches_upstream_transitive_set() {
    let store = mini_store("impact");
    let traverser = GraphTraverser::new(&store);

    let impact = traverser.get_impact_radius(ADD, 2).expect("impact");
    let got = id_set(impact.nodes.keys().cloned());

    // Upstream trace: add -> {increment, app.ts, runDemo} at depth 1; their
    // dependents (runDemo<-app.ts, increment<-runDemo) are already in the set.
    let want = id_set([ADD, INCREMENT, APP_FILE, RUN_DEMO].map(str::to_string));
    assert_eq!(got, want, "impact(add, depth=2) mismatch");
}

#[test]
fn impact_on_container_pulls_children_then_their_dependents() {
    let store = mini_store("impact-container");
    let traverser = GraphTraverser::new(&store);

    // Counter is a container: its `contains` children (value, increment) join
    // the set at the same depth, then increment's dependents (runDemo) follow.
    let impact = traverser.get_impact_radius(COUNTER, 2).expect("impact");
    let got = id_set(impact.nodes.keys().cloned());

    let want = id_set([COUNTER, COUNTER_VALUE, INCREMENT, RUN_DEMO, APP_FILE].map(str::to_string));
    assert_eq!(got, want, "impact(Counter, depth=2) mismatch");
}

#[test]
fn node_name_ambiguity_returns_all_overloads() {
    let mut store = Store::open(&temp_db_path("ambiguity")).expect("open store");
    // Two distinct definitions sharing the bare name `execute`.
    let overloads = vec![
        node(
            "method:execute_a",
            NodeKind::Method,
            "execute",
            "ServiceA::execute",
            "src/a.ts",
            Language::TypeScript,
            10,
            20,
        ),
        node(
            "method:execute_b",
            NodeKind::Method,
            "execute",
            "ServiceB::execute",
            "src/b.ts",
            Language::TypeScript,
            30,
            40,
        ),
    ];
    store.upsert_nodes(&overloads).expect("insert overloads");

    let found = find_all_definitions(&store, "execute").expect("find_all_definitions");
    let got = id_set(found.iter().map(|n| n.id.clone()));
    let want = id_set(["method:execute_a", "method:execute_b"].map(str::to_string));
    assert_eq!(got, want, "ambiguous name must return all overloads");
}

#[test]
fn definition_groups_keep_overloads_together_and_disclose_filter_fallback() {
    let nodes = vec![
        node(
            "method:a1",
            NodeKind::Method,
            "run",
            "Service::run",
            "src/a.ts",
            Language::TypeScript,
            10,
            12,
        ),
        node(
            "method:a2",
            NodeKind::Method,
            "run",
            "Service::run",
            "src/a.ts",
            Language::TypeScript,
            20,
            22,
        ),
        node(
            "method:b",
            NodeKind::Method,
            "run",
            "Other::run",
            "vendor/b.ts",
            Language::TypeScript,
            30,
            32,
        ),
    ];

    let all = group_definitions(&nodes, None);
    assert!(!all.filtered_out);
    assert_eq!(all.groups.len(), 2);
    assert_eq!(all.groups[0].len(), 2, "same-definition overloads group");
    assert_eq!(all.groups[1].len(), 1);

    let narrowed = group_definitions(&nodes, Some("a.ts"));
    assert!(!narrowed.filtered_out);
    assert_eq!(narrowed.groups.len(), 1);
    assert_eq!(narrowed.groups[0].len(), 2);

    let windows = group_definitions(&nodes, Some(".\\vendor\\b.ts"));
    assert!(!windows.filtered_out);
    assert_eq!(windows.groups.len(), 1);
    assert_eq!(windows.groups[0][0].id, "method:b");

    let fallback = group_definitions(&nodes, Some("missing.ts"));
    assert!(fallback.filtered_out);
    assert_eq!(
        fallback.groups.len(),
        2,
        "no-match filter keeps all definitions"
    );

    let unaligned = group_definitions(&nodes, Some("b.ts"));
    assert!(!unaligned.filtered_out);
    assert_eq!(unaligned.groups[0][0].id, "method:b");
    let unaligned_miss = group_definitions(&nodes, Some("my_b.ts"));
    assert!(unaligned_miss.filtered_out);
}

/// `src/a\u{000A}b.ts` is how text output prints `src/a<LF>b.ts`; with its
/// `\` read as a separator it names `src/a/u{000A}b.ts`.
#[test]
fn a_printed_file_filter_keeps_the_definitions_of_both_its_readings() {
    let target = |id: &str, file: &str| {
        let kind = NodeKind::Function;
        node(
            id,
            kind,
            "target",
            "target",
            file,
            Language::TypeScript,
            1,
            3,
        )
    };
    let real = target("function:real", "src/a\nb.ts");
    let other = target("function:other", "src/a/u{000A}b.ts");
    let third = target("function:third", "src/c.ts");
    let heads = |groups: &DefinitionGroups| {
        assert!(!groups.filtered_out);
        groups
            .groups
            .iter()
            .map(|group| group[0].id.clone())
            .collect::<Vec<_>>()
    };
    let printed = "src/a\\u{000A}b.ts";
    let all = [real.clone(), other.clone(), third.clone()];
    let both = group_definitions(&all, Some(printed));
    assert_eq!(heads(&both), ["function:real", "function:other"]);
    let alone = group_definitions(&[real, third.clone()], Some(printed));
    assert_eq!(heads(&alone), ["function:real"]);
    let separated = group_definitions(&[other, third], Some(printed));
    assert_eq!(heads(&separated), ["function:other"]);
    let plain = group_definitions(&all, Some("src/a/u{000A}b.ts"));
    assert_eq!(heads(&plain), ["function:other"]);
}

#[test]
fn cyclic_graph_terminates_and_does_not_hang() {
    let mut store = Store::open(&temp_db_path("cycle")).expect("open store");
    let a = node(
        "function:cycle_a",
        NodeKind::Function,
        "a",
        "a",
        "src/c.ts",
        Language::TypeScript,
        1,
        2,
    );
    let b = node(
        "function:cycle_b",
        NodeKind::Function,
        "b",
        "b",
        "src/c.ts",
        Language::TypeScript,
        3,
        4,
    );
    store.upsert_nodes(&[a, b]).expect("insert cycle nodes");
    // A -> B -> A call cycle.
    store
        .insert_edges(&[
            edge(
                "function:cycle_a",
                "function:cycle_b",
                EdgeKind::Calls,
                Some(1),
                Some(0),
            ),
            edge(
                "function:cycle_b",
                "function:cycle_a",
                EdgeKind::Calls,
                Some(3),
                Some(0),
            ),
        ])
        .expect("insert cycle edges");

    let traverser = GraphTraverser::new(&store);
    let start = std::time::Instant::now();

    // High depths that would diverge without a visited set.
    let callers = traverser
        .get_callers("function:cycle_a", 1000)
        .expect("callers");
    let callees = traverser
        .get_callees("function:cycle_a", 1000)
        .expect("callees");
    let impact = traverser
        .get_impact_radius("function:cycle_a", 1000)
        .expect("impact");
    let bfs = traverser
        .traverse_bfs("function:cycle_a", &TraversalOptions::default())
        .expect("bfs");
    let dfs = traverser
        .traverse_dfs(
            "function:cycle_a",
            &TraversalOptions {
                direction: Direction::Outgoing,
                ..TraversalOptions::default()
            },
        )
        .expect("dfs");

    let elapsed = start.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "cyclic traversal must terminate quickly, took {elapsed:?}"
    );

    // Bounded result sets: only the two cycle nodes can ever appear.
    assert!(callers.len() <= 2, "callers bounded on cycle");
    assert!(callees.len() <= 2, "callees bounded on cycle");
    assert!(impact.nodes.len() <= 2, "impact bounded on cycle");
    assert_eq!(
        id_set(bfs.nodes.keys().cloned()),
        id_set(["function:cycle_a", "function:cycle_b"].map(str::to_string)),
        "bfs visits both cycle nodes exactly once"
    );
    assert_eq!(
        id_set(dfs.nodes.keys().cloned()),
        id_set(["function:cycle_a", "function:cycle_b"].map(str::to_string)),
        "dfs visits both cycle nodes exactly once"
    );
}

#[test]
fn bfs_outgoing_from_file_discovers_contained_structure_first() {
    let store = mini_store("bfs");
    let traverser = GraphTraverser::new(&store);

    let graph = traverser
        .traverse_bfs(MATH_FILE, &TraversalOptions::default())
        .expect("bfs");

    // math.ts contains add + Counter; Counter contains value + increment.
    assert!(graph.nodes.contains_key(ADD));
    assert!(graph.nodes.contains_key(COUNTER));
    assert!(graph.nodes.contains_key(INCREMENT));
    assert!(graph.nodes.contains_key(COUNTER_VALUE));
}

#[test]
fn ancestors_and_children_follow_contains_edges() {
    let store = mini_store("ancestors");
    let traverser = GraphTraverser::new(&store);

    let ancestors = traverser.get_ancestors(INCREMENT).expect("ancestors");
    let ancestor_ids: Vec<&str> = ancestors.iter().map(|n| n.id.as_str()).collect();
    // increment is contained by Counter, which is contained by math.ts.
    assert_eq!(ancestor_ids, vec![COUNTER, MATH_FILE]);

    let children = traverser.get_children(COUNTER).expect("children");
    let child_ids = id_set(children.iter().map(|n| n.id.clone()));
    assert_eq!(
        child_ids,
        id_set([COUNTER_VALUE, INCREMENT].map(str::to_string))
    );
}

#[test]
fn missing_start_node_returns_empty_subgraph() {
    let store = mini_store("missing");
    let traverser = GraphTraverser::new(&store);

    let graph = traverser
        .traverse_bfs("function:does_not_exist", &TraversalOptions::default())
        .expect("bfs");
    assert!(graph.nodes.is_empty());
    assert!(graph.edges.is_empty());
    assert!(graph.roots.is_empty());
}

#[test]
fn find_path_returns_shortest_outgoing_path() {
    let store = mini_store("path");
    let traverser = GraphTraverser::new(&store);

    let path = traverser
        .find_path(RUN_DEMO, ADD, &[EdgeKind::Calls])
        .expect("find_path")
        .expect("path exists");
    assert_eq!(path.first().unwrap().node.id, RUN_DEMO);
    assert_eq!(path.last().unwrap().node.id, ADD);
}

fn file_record(path: &str) -> codegraph_core::types::FileRecord {
    codegraph_core::types::FileRecord {
        path: path.to_string(),
        content_hash: "h".to_string(),
        language: Language::TypeScript,
        size: 1,
        modified_at: 1,
        indexed_at: 1,
        node_count: 1,
        errors: Vec::new(),
        generated: false,
    }
}

fn cycle_node(id: &str, name: &str, file_path: &str) -> Node {
    node(
        id,
        NodeKind::Function,
        name,
        name,
        file_path,
        Language::TypeScript,
        1,
        2,
    )
}

#[test]
fn find_circular_dependencies_reports_cross_file_cycle() {
    let mut store = Store::open(&temp_db_path("circ-cycle")).expect("open store");
    for f in ["src/a.ts", "src/b.ts"] {
        store.upsert_file(&file_record(f)).expect("insert file");
    }
    store
        .upsert_nodes(&[
            cycle_node("function:fa", "a", "src/a.ts"),
            cycle_node("function:fb", "b", "src/b.ts"),
        ])
        .expect("insert nodes");
    store
        .insert_edges(&[
            edge(
                "function:fa",
                "function:fb",
                EdgeKind::Calls,
                Some(1),
                Some(0),
            ),
            edge(
                "function:fb",
                "function:fa",
                EdgeKind::Calls,
                Some(1),
                Some(0),
            ),
        ])
        .expect("insert edges");

    let traverser = GraphTraverser::new(&store);
    let cycles = traverser.find_circular_dependencies().expect("cycles");

    assert_eq!(cycles.len(), 1, "exactly one cycle");
    // Files iterate sorted: a.ts first → a→b→(a in stack) → cycle [a, b].
    assert_eq!(
        cycles[0],
        vec!["src/a.ts".to_string(), "src/b.ts".to_string()]
    );
}

#[test]
fn find_circular_dependencies_acyclic_is_empty() {
    let mut store = Store::open(&temp_db_path("circ-acyclic")).expect("open store");
    for f in ["src/a.ts", "src/b.ts"] {
        store.upsert_file(&file_record(f)).expect("insert file");
    }
    store
        .upsert_nodes(&[
            cycle_node("function:fa", "a", "src/a.ts"),
            cycle_node("function:fb", "b", "src/b.ts"),
        ])
        .expect("insert nodes");
    store
        .insert_edges(&[edge(
            "function:fa",
            "function:fb",
            EdgeKind::Calls,
            Some(1),
            Some(0),
        )])
        .expect("insert edges");

    let traverser = GraphTraverser::new(&store);
    let cycles = traverser.find_circular_dependencies().expect("cycles");
    assert!(cycles.is_empty(), "acyclic graph has no cycles");
}

// ---------------------------------------------------------------------------
// Round 2 — graph-traversal completeness / dedup / bounds (upstream #1086-1090)
// ---------------------------------------------------------------------------

fn r2_node(id: &str, name: &str) -> Node {
    node(
        id,
        NodeKind::Function,
        name,
        name,
        "src/r2.ts",
        Language::TypeScript,
        1,
        2,
    )
}

/// Count the edges in a subgraph whose (source, target, kind) matches.
fn count_edges(edges: &[Edge], source: &str, target: &str, kind: EdgeKind) -> usize {
    edges
        .iter()
        .filter(|e| e.source == source && e.target == target && e.kind == kind)
        .count()
}

/// #1086 — impact must record a direct dependency edge between two nodes even
/// when the source node was ALREADY reached through another path.
///
/// Graph (edges are INCOMING dependents; impact walks callers of `target`):
///     A --Calls--> target        (A depends on target — direct)
///     A --Calls--> B             (A depends on B)
///     B --Calls--> target        (B depends on target — direct)
/// Walking impact of `target`: incoming = {A, B}. Suppose B is visited first and
/// pulls in A (A depends on B). When the outer loop then reaches the A->target
/// edge, A is already in the subgraph, so the OLD code dropped the A->target
/// edge. Both direct edges (A->target AND B->target) must appear.
#[test]
fn impact_keeps_direct_edge_to_already_reached_node() {
    let mut store = Store::open(&temp_db_path("r2-impact-direct")).expect("open store");
    store
        .upsert_nodes(&[
            r2_node("function:target", "target"),
            r2_node("function:a", "a"),
            r2_node("function:b", "b"),
        ])
        .expect("insert nodes");
    store
        .insert_edges(&[
            edge(
                "function:a",
                "function:target",
                EdgeKind::Calls,
                Some(1),
                Some(0),
            ),
            edge(
                "function:b",
                "function:target",
                EdgeKind::Calls,
                Some(2),
                Some(0),
            ),
            edge(
                "function:a",
                "function:b",
                EdgeKind::Calls,
                Some(3),
                Some(0),
            ),
        ])
        .expect("insert edges");

    let traverser = GraphTraverser::new(&store);
    let impact = traverser
        .get_impact_radius("function:target", 5)
        .expect("impact");

    // Both A and B are in the subgraph.
    let got = id_set(impact.nodes.keys().cloned());
    let want = id_set(["function:target", "function:a", "function:b"].map(str::to_string));
    assert_eq!(got, want, "impact node set");

    // Both DIRECT dependency edges onto `target` must be present, regardless of
    // visit order — this is the #1086 regression.
    assert_eq!(
        count_edges(
            &impact.edges,
            "function:a",
            "function:target",
            EdgeKind::Calls
        ),
        1,
        "A->target direct edge dropped (edges: {:?})",
        impact.edges
    );
    assert_eq!(
        count_edges(
            &impact.edges,
            "function:b",
            "function:target",
            EdgeKind::Calls
        ),
        1,
        "B->target direct edge dropped (edges: {:?})",
        impact.edges
    );
    // The A->B edge is also recorded exactly once.
    assert_eq!(
        count_edges(&impact.edges, "function:a", "function:b", EdgeKind::Calls),
        1,
        "A->B edge count (edges: {:?})",
        impact.edges
    );
}

/// #1087 — callers must surface BOTH edges when a caller connects to the target
/// by two DIFFERENT edge kinds (Calls AND References). Collapsing by node-id
/// silently drops the second relationship.
#[test]
fn callers_keep_multiple_edge_kinds_between_same_pair() {
    let mut store = Store::open(&temp_db_path("r2-callers-multikind")).expect("open store");
    store
        .upsert_nodes(&[
            r2_node("function:callee", "callee"),
            r2_node("function:caller", "caller"),
        ])
        .expect("insert nodes");
    // Same (caller -> callee) pair via BOTH Calls and References.
    store
        .insert_edges(&[
            edge(
                "function:caller",
                "function:callee",
                EdgeKind::Calls,
                Some(1),
                Some(0),
            ),
            edge(
                "function:caller",
                "function:callee",
                EdgeKind::References,
                Some(2),
                Some(0),
            ),
        ])
        .expect("insert edges");

    let traverser = GraphTraverser::new(&store);
    let callers = traverser
        .get_callers("function:callee", 3)
        .expect("callers");

    // The caller node appears once per distinct edge kind — TWO NodeEdges.
    let calls = callers
        .iter()
        .filter(|c| c.node.id == "function:caller" && c.edge.kind == EdgeKind::Calls)
        .count();
    let refs = callers
        .iter()
        .filter(|c| c.node.id == "function:caller" && c.edge.kind == EdgeKind::References)
        .count();
    assert_eq!(calls, 1, "Calls edge missing (callers: {callers:?})");
    assert_eq!(
        refs, 1,
        "References edge dropped — #1087 (callers: {callers:?})"
    );
    assert_eq!(callers.len(), 2, "exactly two multi-kind caller edges");
}

/// A navigation (`navigate('/login')` resolved to the `/login` route, F1) is
/// a caller/callee edge both ways, as upstream's traversal lists it.
#[test]
fn a_navigation_is_a_caller_and_callee_edge() {
    let mut store = Store::open(&temp_db_path("navigates")).expect("open store");
    let mut route = r2_node("route:login", "/login");
    route.kind = NodeKind::Route;
    store
        .upsert_nodes(&[r2_node("function:logout", "logout"), route])
        .expect("insert nodes");
    store
        .insert_edges(&[edge(
            "function:logout",
            "route:login",
            EdgeKind::Navigates,
            Some(3),
            Some(4),
        )])
        .expect("insert edges");

    let traverser = GraphTraverser::new(&store);
    let callers = traverser.get_callers("route:login", 1).expect("callers");
    assert_eq!(
        callers
            .iter()
            .map(|c| (c.node.id.as_str(), c.edge.kind))
            .collect::<Vec<_>>(),
        [("function:logout", EdgeKind::Navigates)]
    );
    let callees = traverser
        .get_callees("function:logout", 1)
        .expect("callees");
    assert_eq!(
        callees
            .iter()
            .map(|c| (c.node.id.as_str(), c.edge.kind))
            .collect::<Vec<_>>(),
        [("route:login", EdgeKind::Navigates)]
    );
}

/// A named flow rides a navigation as it rides a call (upstream
/// `FLOW_EDGE_KINDS`), and a flow's boundary continues through one
/// (`CONTINUATION_KINDS`).
#[test]
fn a_flow_and_its_boundary_ride_a_navigation() {
    let mut store = Store::open(&temp_db_path("navigates-flow")).expect("open store");
    let submit = r2_node("function:submit", "submitForm");
    let open = r2_node("function:open", "openSettings");
    let mut screen = r2_node("component:settings", "SettingsScreen");
    screen.kind = NodeKind::Component;
    store
        .upsert_nodes(&[submit, open.clone(), screen])
        .expect("insert nodes");
    store
        .insert_edges(&[
            edge(
                "function:submit",
                "function:open",
                EdgeKind::Calls,
                Some(2),
                Some(2),
            ),
            edge(
                "function:open",
                "component:settings",
                EdgeKind::Navigates,
                Some(5),
                Some(2),
            ),
        ])
        .expect("insert edges");

    let flow = codegraph_graph::named_symbol_flow::resolve_named_symbol_flow(
        &store,
        "submitForm SettingsScreen",
        &codegraph_graph::named_symbol_flow::NamedSymbolFlowOptions::default(),
    );
    let steps: Vec<&str> = flow
        .chains
        .first()
        .map(|chain| chain.steps.iter().map(|s| s.node.id.as_str()).collect())
        .unwrap_or_default();
    assert_eq!(
        steps,
        ["function:submit", "function:open", "component:settings"]
    );

    let continuations = codegraph_graph::flow_boundary::continuations_from(
        &store,
        &open,
        &std::collections::HashSet::new(),
    )
    .expect("continuations");
    assert_eq!(
        continuations
            .resolved
            .iter()
            .map(|c| c.node.id.as_str())
            .collect::<Vec<_>>(),
        ["component:settings"]
    );
}

/// #1087 (mirror) — callees must likewise keep multi-kind edges to the same pair.
#[test]
fn callees_keep_multiple_edge_kinds_between_same_pair() {
    let mut store = Store::open(&temp_db_path("r2-callees-multikind")).expect("open store");
    store
        .upsert_nodes(&[
            r2_node("function:caller", "caller"),
            r2_node("function:callee", "callee"),
        ])
        .expect("insert nodes");
    store
        .insert_edges(&[
            edge(
                "function:caller",
                "function:callee",
                EdgeKind::Calls,
                Some(1),
                Some(0),
            ),
            edge(
                "function:caller",
                "function:callee",
                EdgeKind::References,
                Some(2),
                Some(0),
            ),
        ])
        .expect("insert edges");

    let traverser = GraphTraverser::new(&store);
    let callees = traverser
        .get_callees("function:caller", 3)
        .expect("callees");

    let calls = callees
        .iter()
        .filter(|c| c.node.id == "function:callee" && c.edge.kind == EdgeKind::Calls)
        .count();
    let refs = callees
        .iter()
        .filter(|c| c.node.id == "function:callee" && c.edge.kind == EdgeKind::References)
        .count();
    assert_eq!(calls, 1, "Calls edge missing (callees: {callees:?})");
    assert_eq!(
        refs, 1,
        "References edge dropped — #1087 (callees: {callees:?})"
    );
    assert_eq!(callees.len(), 2, "exactly two multi-kind callee edges");
}

/// #1087/#1088 (transitive) — a multi-kind pair at depth 1 keeps BOTH edges AND
/// the deeper caller is still recursed into (exercising the recursion branch),
/// while a same-kind repeat at depth 2 collapses. Guards that the per-frame
/// `(node, kind)` dedup does not leak across recursion levels.
#[test]
fn callers_multikind_recurse_into_transitive_caller() {
    let mut store = Store::open(&temp_db_path("r2-callers-transitive")).expect("open store");
    store
        .upsert_nodes(&[
            r2_node("function:leaf", "leaf"),
            r2_node("function:mid", "mid"),
            r2_node("function:top", "top"),
        ])
        .expect("insert nodes");
    store
        .insert_edges(&[
            edge(
                "function:mid",
                "function:leaf",
                EdgeKind::Calls,
                Some(1),
                Some(0),
            ),
            edge(
                "function:mid",
                "function:leaf",
                EdgeKind::References,
                Some(2),
                Some(0),
            ),
            edge(
                "function:top",
                "function:mid",
                EdgeKind::Calls,
                Some(3),
                Some(0),
            ),
        ])
        .expect("insert edges");

    let traverser = GraphTraverser::new(&store);
    let callers = traverser.get_callers("function:leaf", 5).expect("callers");

    let mid_calls = callers
        .iter()
        .filter(|c| c.node.id == "function:mid" && c.edge.kind == EdgeKind::Calls)
        .count();
    let mid_refs = callers
        .iter()
        .filter(|c| c.node.id == "function:mid" && c.edge.kind == EdgeKind::References)
        .count();
    let top = callers
        .iter()
        .filter(|c| c.node.id == "function:top")
        .count();
    assert_eq!(mid_calls, 1, "mid Calls edge (callers: {callers:?})");
    assert_eq!(
        mid_refs, 1,
        "mid References edge kept (callers: {callers:?})"
    );
    assert_eq!(
        top, 1,
        "transitive top caller reached (callers: {callers:?})"
    );
}

/// #1087/#1088 (mirror, transitive) — callees recurse into the deeper callee
/// after keeping a multi-kind pair at depth 1.
#[test]
fn callees_multikind_recurse_into_transitive_callee() {
    let mut store = Store::open(&temp_db_path("r2-callees-transitive")).expect("open store");
    store
        .upsert_nodes(&[
            r2_node("function:top", "top"),
            r2_node("function:mid", "mid"),
            r2_node("function:leaf", "leaf"),
        ])
        .expect("insert nodes");
    store
        .insert_edges(&[
            edge(
                "function:top",
                "function:mid",
                EdgeKind::Calls,
                Some(1),
                Some(0),
            ),
            edge(
                "function:top",
                "function:mid",
                EdgeKind::References,
                Some(2),
                Some(0),
            ),
            edge(
                "function:mid",
                "function:leaf",
                EdgeKind::Calls,
                Some(3),
                Some(0),
            ),
        ])
        .expect("insert edges");

    let traverser = GraphTraverser::new(&store);
    let callees = traverser.get_callees("function:top", 5).expect("callees");

    let mid_calls = callees
        .iter()
        .filter(|c| c.node.id == "function:mid" && c.edge.kind == EdgeKind::Calls)
        .count();
    let mid_refs = callees
        .iter()
        .filter(|c| c.node.id == "function:mid" && c.edge.kind == EdgeKind::References)
        .count();
    let leaf = callees
        .iter()
        .filter(|c| c.node.id == "function:leaf")
        .count();
    assert_eq!(mid_calls, 1, "mid Calls edge (callees: {callees:?})");
    assert_eq!(
        mid_refs, 1,
        "mid References edge kept (callees: {callees:?})"
    );
    assert_eq!(
        leaf, 1,
        "transitive leaf callee reached (callees: {callees:?})"
    );
}

/// #1086 (transitive) — impact recurses into a NEWLY-added source while still
/// recording the direct edge onto an ALREADY-reached one, exercising both arms
/// of the `already_present` guard.
#[test]
fn impact_recurses_new_source_and_keeps_edge_to_reached() {
    let mut store = Store::open(&temp_db_path("r2-impact-transitive")).expect("open store");
    store
        .upsert_nodes(&[
            r2_node("function:target", "target"),
            r2_node("function:a", "a"),
            r2_node("function:c", "c"),
        ])
        .expect("insert nodes");
    // a depends on target; c depends on a (new, recursed) and on target (direct).
    store
        .insert_edges(&[
            edge(
                "function:a",
                "function:target",
                EdgeKind::Calls,
                Some(1),
                Some(0),
            ),
            edge(
                "function:c",
                "function:a",
                EdgeKind::Calls,
                Some(2),
                Some(0),
            ),
            edge(
                "function:c",
                "function:target",
                EdgeKind::Calls,
                Some(3),
                Some(0),
            ),
        ])
        .expect("insert edges");

    let traverser = GraphTraverser::new(&store);
    let impact = traverser
        .get_impact_radius("function:target", 5)
        .expect("impact");

    let got = id_set(impact.nodes.keys().cloned());
    let want = id_set(["function:target", "function:a", "function:c"].map(str::to_string));
    assert_eq!(got, want, "impact node set");
    assert_eq!(
        count_edges(
            &impact.edges,
            "function:c",
            "function:target",
            EdgeKind::Calls
        ),
        1,
        "c->target direct edge kept (edges: {:?})",
        impact.edges
    );
    assert_eq!(
        count_edges(&impact.edges, "function:c", "function:a", EdgeKind::Calls),
        1,
        "c->a edge recorded (edges: {:?})",
        impact.edges
    );
}

/// #1089/#1090 — the returned subgraph node count must NEVER exceed
/// `options.limit`, even on a high-fan-out symbol whose neighbors are added in a
/// single batch. Bound must be enforced per-insertion, deterministically.
#[test]
fn bfs_respects_hard_limit_on_high_fan_out() {
    let mut store = Store::open(&temp_db_path("r2-bfs-limit")).expect("open store");
    let mut nodes = vec![r2_node("function:hub", "hub")];
    let mut edges = Vec::new();
    // 20 leaves, all reached in one batch from the hub.
    for i in 0..20 {
        let id = format!("function:leaf{i}");
        nodes.push(r2_node(&id, &format!("leaf{i}")));
        edges.push(edge(
            "function:hub",
            &id,
            EdgeKind::Calls,
            Some(i as i64 + 1),
            Some(0),
        ));
    }
    store.upsert_nodes(&nodes).expect("insert nodes");
    store.insert_edges(&edges).expect("insert edges");

    let traverser = GraphTraverser::new(&store);
    let opts = TraversalOptions {
        direction: Direction::Outgoing,
        limit: 5,
        ..TraversalOptions::default()
    };
    let bfs = traverser.traverse_bfs("function:hub", &opts).expect("bfs");
    assert!(
        bfs.nodes.len() <= 5,
        "BFS returned {} nodes, exceeds limit 5 — #1089/#1090",
        bfs.nodes.len()
    );

    // Determinism: same options → identical node ordering across runs.
    let bfs2 = traverser.traverse_bfs("function:hub", &opts).expect("bfs2");
    assert_eq!(
        bfs.node_order, bfs2.node_order,
        "BFS ordering must be stable"
    );

    let dfs = traverser.traverse_dfs("function:hub", &opts).expect("dfs");
    assert!(
        dfs.nodes.len() <= 5,
        "DFS returned {} nodes, exceeds limit 5 — #1089/#1090",
        dfs.nodes.len()
    );
}

/// #1088 (LOCK) — a caller reached via TWO call sites of the SAME edge kind is
/// counted ONCE (node-id `visited` dedup). This pins the existing behaviour so a
/// future refactor of the #1087 fix cannot silently reintroduce double-counting.
#[test]
fn callers_dedup_same_kind_multiple_sites_counted_once() {
    let mut store = Store::open(&temp_db_path("r2-callers-dedup")).expect("open store");
    store
        .upsert_nodes(&[
            r2_node("function:callee", "callee"),
            r2_node("function:caller", "caller"),
        ])
        .expect("insert nodes");
    // Same caller calls callee at TWO different lines — same Calls kind.
    store
        .insert_edges(&[
            edge(
                "function:caller",
                "function:callee",
                EdgeKind::Calls,
                Some(1),
                Some(0),
            ),
            edge(
                "function:caller",
                "function:callee",
                EdgeKind::Calls,
                Some(2),
                Some(0),
            ),
        ])
        .expect("insert edges");

    let traverser = GraphTraverser::new(&store);
    let callers = traverser
        .get_callers("function:callee", 3)
        .expect("callers");

    // Exactly ONE NodeEdge for the caller — two same-kind call sites collapse.
    let count = callers
        .iter()
        .filter(|c| c.node.id == "function:caller")
        .count();
    assert_eq!(
        count, 1,
        "same-kind repeated call site must dedup to one — #1088 (callers: {callers:?})"
    );
}

// ---- shallowest-depth expansion (#1974) -------------------------------------

/// A store over function nodes `ids` and `calls` edges `(source, target)` in
/// insertion order — the order the traversal reads them back.
fn depth_store(test_name: &str, ids: &[&str], calls: &[(&str, &str)]) -> Store {
    let mut store = Store::open(&temp_db_path(test_name)).expect("open store");
    let nodes = ids
        .iter()
        .enumerate()
        .map(|(line, id)| {
            node(
                &format!("function:{id}"),
                NodeKind::Function,
                id,
                id,
                "src/depth.ts",
                Language::TypeScript,
                line as i64 + 1,
                line as i64 + 1,
            )
        })
        .collect::<Vec<_>>();
    store.upsert_nodes(&nodes).expect("insert nodes");
    let edges = calls
        .iter()
        .enumerate()
        .map(|(line, (source, target))| {
            edge(
                &format!("function:{source}"),
                &format!("function:{target}"),
                EdgeKind::Calls,
                Some(line as i64 + 1),
                Some(0),
            )
        })
        .collect::<Vec<_>>();
    store.insert_edges(&edges).expect("insert edges");
    store
}

fn names(rows: &[codegraph_graph::graph::NodeEdge]) -> Vec<String> {
    let mut names = rows
        .iter()
        .map(|row| row.node.name.clone())
        .collect::<Vec<_>>();
    names.sort();
    names
}

#[test]
fn impact_keeps_dependents_reached_first_through_a_longer_path() {
    // The issue's graph: a→t, b→a, b→t, c→b. Edge order sends the walk to b
    // through a first, before the direct b→t edge (upstream #1974).
    let store = depth_store(
        "impact-1974",
        &["t", "a", "b", "c"],
        &[("a", "t"), ("b", "a"), ("b", "t"), ("c", "b")],
    );
    let impact = GraphTraverser::new(&store)
        .get_impact_radius("function:t", 2)
        .expect("impact");
    assert_eq!(
        id_set(impact.nodes.keys().cloned()),
        id_set(["a", "b", "c", "t"].map(|id| format!("function:{id}")))
    );
    assert!(
        impact
            .edges
            .iter()
            .any(|edge| edge.source == "function:c" && edge.target == "function:b")
    );
    let keys = impact
        .edges
        .iter()
        .map(|edge| format!("{}>{}:{:?}", edge.source, edge.target, edge.line))
        .collect::<Vec<_>>();
    assert_eq!(
        keys.iter().collect::<BTreeSet<_>>().len(),
        keys.len(),
        "re-expansion must not record an edge twice: {keys:?}"
    );
}

#[test]
fn callers_and_callees_report_every_node_within_the_depth_once() {
    let store = depth_store(
        "callers-1974",
        &["t", "a", "b", "c"],
        &[("a", "t"), ("b", "a"), ("b", "t"), ("c", "b")],
    );
    let traverser = GraphTraverser::new(&store);
    assert_eq!(
        names(&traverser.get_callers("function:t", 2).expect("callers")),
        vec!["a", "b", "c"]
    );
    // Mirror image: t→a, a→b, t→b, b→c.
    let store = depth_store(
        "callees-1974",
        &["t", "a", "b", "c"],
        &[("t", "a"), ("a", "b"), ("t", "b"), ("b", "c")],
    );
    assert_eq!(
        names(
            &GraphTraverser::new(&store)
                .get_callees("function:t", 2)
                .expect("callees")
        ),
        vec!["a", "b", "c"]
    );
}

#[test]
fn a_nearer_path_re_expands_a_node_first_expanded_deeper() {
    // t ← a ← b ← x ← d, and t ← x directly; the a-path reaches x at depth 3
    // first. With max depth 3, x is one hop from t, so its caller d (two hops)
    // must be found — the loss the shallowest-depth rule exists to prevent.
    let store = depth_store(
        "nearer-1974",
        &["t", "a", "b", "x", "d"],
        &[("a", "t"), ("b", "a"), ("x", "b"), ("x", "t"), ("d", "x")],
    );
    let traverser = GraphTraverser::new(&store);
    assert_eq!(
        names(&traverser.get_callers("function:t", 3).expect("callers")),
        vec!["a", "b", "d", "x"]
    );
    let impact = traverser
        .get_impact_radius("function:t", 3)
        .expect("impact");
    assert!(
        impact.nodes.contains_key("function:d"),
        "{:?}",
        impact.nodes.keys()
    );
}

// ---- call sites (#2909) ------------------------------------------------------

const LOG: &str = "method:log";
const BUILD: &str = "method:build";
const ONCE: &str = "function:once";
const WALK: &str = "method:walk";
const WIRE: &str = "function:wire";

/// Upstream `callers-call-sites.test.ts`, library half: `build` calls `log`
/// on lines 9 and 10, `once` on line 4, `wire` calls it on line 20 and passes
/// it on line 21, and `walk` calls itself on line 18.
fn call_site_store(test_name: &str) -> Store {
    let mut store = Store::open(&temp_db_path(test_name)).expect("open store");
    let at = |id: &str, kind: NodeKind, name: &str, line: i64| {
        node(
            id,
            kind,
            name,
            name,
            "src/report.ts",
            Language::TypeScript,
            line,
            line + 2,
        )
    };
    store
        .upsert_nodes(&[
            at(LOG, NodeKind::Method, "log", 2),
            at(BUILD, NodeKind::Method, "build", 8),
            at(ONCE, NodeKind::Function, "once", 3),
            at(WALK, NodeKind::Method, "walk", 17),
            at(WIRE, NodeKind::Function, "wire", 19),
        ])
        .expect("insert nodes");
    store
        .insert_edges(&[
            edge(BUILD, LOG, EdgeKind::Calls, Some(9), Some(4)),
            edge(BUILD, LOG, EdgeKind::Calls, Some(10), Some(4)),
            edge(ONCE, LOG, EdgeKind::Calls, Some(4), Some(2)),
            edge(WIRE, LOG, EdgeKind::Calls, Some(20), Some(2)),
            edge(WIRE, LOG, EdgeKind::References, Some(21), Some(8)),
            edge(WALK, WALK, EdgeKind::Calls, Some(18), Some(4)),
        ])
        .expect("insert edges");
    store
}

#[test]
fn call_sites_keep_one_row_per_caller_with_every_site() {
    use codegraph_graph::graph::{CallSiteDirection, call_site_lines};
    let store = call_site_store("call-sites-rows");
    let traverser = GraphTraverser::new(&store);
    let rows = traverser
        .get_call_sites(LOG, CallSiteDirection::Callers)
        .expect("call sites");
    let summary: Vec<(&str, Vec<i64>, bool)> = rows
        .iter()
        .map(|row| {
            (
                row.node.id.as_str(),
                call_site_lines(&row.edges),
                row.recursive,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (BUILD, vec![9, 10], false),
            (ONCE, vec![4], false),
            (WIRE, vec![20, 21], false),
        ]
    );
    // A caller joined by two kinds is one row holding both edges.
    let wire = rows.iter().find(|row| row.node.id == WIRE).unwrap();
    let kinds: Vec<EdgeKind> = wire.edges.iter().map(|edge| edge.kind).collect();
    assert_eq!(kinds, [EdgeKind::Calls, EdgeKind::References]);

    // A symbol that calls itself is its own caller and callee, once.
    for direction in [CallSiteDirection::Callers, CallSiteDirection::Callees] {
        let rows = traverser
            .get_call_sites(WALK, direction)
            .expect("call sites");
        assert_eq!(rows.len(), 1, "{direction:?}");
        assert!(rows[0].recursive, "{direction:?}");
        assert_eq!(call_site_lines(&rows[0].edges), [18], "{direction:?}");
    }
}

/// `get_callers` and `get_callees` read as they did, and each call-site row is
/// the neighbour they report, in their order, with the edge they report first
/// for it (upstream's "leaves getCallers and getCallees as they were"). Rust's
/// `get_callers` lists a symbol that calls itself among its callers already,
/// so the recursive row is compared too.
#[test]
fn call_sites_list_neighbours_as_get_callers_and_get_callees_first_report_them() {
    use codegraph_graph::graph::CallSiteDirection;
    type Site = (String, String, String, EdgeKind, Option<i64>, Option<i64>);
    let site = |node: &str, edge: &Edge| -> Site {
        (
            node.to_string(),
            edge.source.clone(),
            edge.target.clone(),
            edge.kind,
            edge.line,
            edge.col,
        )
    };
    for (name, store, ids) in [
        (
            "mini",
            mini_store("call-sites-mini"),
            mini_nodes().into_iter().map(|n| n.id).collect::<Vec<_>>(),
        ),
        (
            "report",
            call_site_store("call-sites-report"),
            [LOG, BUILD, ONCE, WALK, WIRE].map(str::to_string).to_vec(),
        ),
    ] {
        let traverser = GraphTraverser::new(&store);
        for id in &ids {
            for direction in [CallSiteDirection::Callers, CallSiteDirection::Callees] {
                let before = match direction {
                    CallSiteDirection::Callers => traverser.get_callers(id, 1),
                    CallSiteDirection::Callees => traverser.get_callees(id, 1),
                }
                .expect("one hop");
                let mut seen = std::collections::HashSet::new();
                let before: Vec<Site> = before
                    .iter()
                    .filter(|entry| seen.insert(entry.node.id.clone()))
                    .map(|entry| site(&entry.node.id, &entry.edge))
                    .collect();
                let now: Vec<Site> = traverser
                    .get_call_sites(id, direction)
                    .expect("call sites")
                    .iter()
                    .map(|row| site(&row.node.id, &row.edges[0]))
                    .collect();
                assert_eq!(now, before, "{name} {id} {direction:?}");
            }
        }
    }
}

// ---- impact safety budget (#3125, #3248) -------------------------------------

fn budget(max_nodes: usize, max_edges: usize) -> codegraph_graph::graph::ImpactBudget {
    codegraph_graph::graph::ImpactBudget {
        max_nodes,
        max_edges,
    }
}

fn sorted_ids(subgraph: &codegraph_graph::graph::Subgraph) -> Vec<String> {
    let mut ids: Vec<String> = subgraph.nodes.keys().cloned().collect();
    ids.sort();
    ids
}

/// Upstream's "stops at node/edge budgets and marks truncation".
#[test]
fn impact_stops_at_its_node_and_edge_budgets_and_says_so() {
    let dependents = ["b", "c", "d", "e", "f"];
    let calls: Vec<(&str, &str)> = dependents.iter().map(|d| (*d, "a")).collect();
    let mut ids = vec!["a"];
    ids.extend(dependents);
    let store = depth_store("impact-budget", &ids, &calls);
    let traverser = GraphTraverser::new(&store);
    let sub = traverser
        .get_impact_radius_within("function:a", 2, budget(3, 2))
        .expect("impact");
    assert_eq!(sub.nodes.len(), 3);
    assert_eq!(sub.edges.len(), 2);
    assert!(sub.truncated);
    assert!(sub.edges.iter().all(|edge| {
        sub.nodes.contains_key(&edge.source) && sub.nodes.contains_key(&edge.target)
    }));
    let whole = traverser
        .get_impact_radius("function:a", 2)
        .expect("impact");
    assert_eq!(whole.nodes.len(), 6);
    assert!(!whole.truncated);
}

/// Upstream #3248's cases: K is a class that contains A, B calls A, C calls B.
/// The `contains` edge is dropped before the budget applies, so it neither
/// takes A's one edge slot nor marks the answer truncated; a second
/// dependent of A is over that budget, and says so.
#[test]
fn impact_budgets_after_dropping_contains_edges() {
    let mut store = Store::open(&temp_db_path("impact-budget-contains")).expect("open store");
    let at = |id: &str, kind: NodeKind, name: &str, line: i64| {
        node(
            id,
            kind,
            name,
            name,
            "src/k.ts",
            Language::TypeScript,
            line,
            line,
        )
    };
    store
        .upsert_nodes(&[
            at("function:A", NodeKind::Method, "A", 2),
            at("function:B", NodeKind::Function, "B", 5),
            at("function:C", NodeKind::Function, "C", 8),
            at("class:K", NodeKind::Class, "K", 1),
        ])
        .expect("insert nodes");
    store
        .insert_edges(&[
            edge("class:K", "function:A", EdgeKind::Contains, Some(1), None),
            edge(
                "function:B",
                "function:A",
                EdgeKind::Calls,
                Some(6),
                Some(2),
            ),
            edge(
                "function:C",
                "function:B",
                EdgeKind::Calls,
                Some(9),
                Some(2),
            ),
        ])
        .expect("insert edges");
    let traverser = GraphTraverser::new(&store);

    let whole = traverser
        .get_impact_radius("function:A", 3)
        .expect("impact");
    assert_eq!(
        sorted_ids(&whole),
        ["function:A", "function:B", "function:C"]
    );
    assert!(whole.edges.iter().all(|e| e.kind != EdgeKind::Contains));
    assert!(!whole.truncated);

    let tight = traverser
        .get_impact_radius_within("function:A", 1, budget(10_000, 1))
        .expect("impact");
    let edges: Vec<String> = tight
        .edges
        .iter()
        .map(|e| format!("{}>{}", e.source, e.target))
        .collect();
    assert_eq!(edges, ["function:B>function:A"]);
    assert!(!tight.truncated, "a dropped contains edge cut the answer");

    store
        .insert_edges(&[edge(
            "function:C",
            "function:A",
            EdgeKind::Calls,
            Some(10),
            Some(2),
        )])
        .expect("insert edge");
    let over = GraphTraverser::new(&store)
        .get_impact_radius_within("function:A", 1, budget(10_000, 1))
        .expect("impact");
    assert_eq!(over.edges.len(), 1);
    assert!(over.truncated);
}

/// Re-expanding a symbol from a nearer depth records nothing, so it spends
/// nothing: `t ← a ← b ← c` with `b → t` reaches `b` at depth 2 first, then
/// again at depth 1, and the whole answer (4 symbols, 4 edges) fits a budget
/// of exactly that.
#[test]
fn re_expanding_from_a_nearer_depth_spends_no_budget() {
    let store = depth_store(
        "impact-budget-reexpand",
        &["t", "a", "b", "c"],
        &[("a", "t"), ("b", "a"), ("b", "t"), ("c", "b")],
    );
    let traverser = GraphTraverser::new(&store);
    let whole = traverser
        .get_impact_radius("function:t", 3)
        .expect("impact");
    assert_eq!(whole.nodes.len(), 4);
    assert_eq!(whole.edges.len(), 4);
    let exact = traverser
        .get_impact_radius_within("function:t", 3, budget(4, 4))
        .expect("impact");
    assert_eq!(sorted_ids(&exact), sorted_ids(&whole));
    assert_eq!(exact.edges.len(), 4);
    assert!(!exact.truncated);
}

/// The cut depends on the graph, not on the order the store returns its
/// edges in: the same dependents inserted in two orders keep the same ones.
#[test]
fn a_cut_impact_keeps_the_same_dependents_whatever_the_insertion_order() {
    let ids = ["hub", "d1", "d2", "d3", "d4", "d5", "d6"];
    let forward: Vec<(&str, &str)> = ids[1..].iter().map(|d| (*d, "hub")).collect();
    let backward: Vec<(&str, &str)> = forward.iter().rev().copied().collect();
    let cut = |name: &str, calls: &[(&str, &str)]| {
        let store = depth_store(name, &ids, calls);
        let sub = GraphTraverser::new(&store)
            .get_impact_radius_within("function:hub", 2, budget(4, 50))
            .expect("impact");
        assert!(sub.truncated);
        (sub.node_order.clone(), sorted_ids(&sub))
    };
    let (forward_order, forward_ids) = cut("impact-budget-forward", &forward);
    let (backward_order, backward_ids) = cut("impact-budget-backward", &backward);
    assert_eq!(forward_ids, backward_ids);
    assert_eq!(forward_order, backward_order);
}
