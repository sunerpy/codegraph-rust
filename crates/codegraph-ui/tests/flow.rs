//! `GET /api/flow` against a real index — a port of upstream
//! `__tests__/ui-flow-api.test.ts` (`v1.6.1`). The pure parsing and label
//! cases live beside them in `src/api/flow.rs`.

mod support;

use std::collections::HashSet;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use codegraph_graph::flow_boundary::continuations_from;
use codegraph_graph::named_symbol_flow::{NamedSymbolFlowOptions, resolve_named_symbol_flow};
use serde_json::Value;
use support::{Project, Viewer, encode};

fn fixture() -> Project {
    Project::indexed(&[
        // A five-hop chain: bootstrap -> handleRequest -> loadRow -> readRow -> toRow.
        (
            "src/main.ts",
            "import { handleRequest } from './server/handler';

export function bootstrap(): string {
  const banner = 'ready';
  return handleRequest(banner);
}
",
        ),
        (
            "src/server/handler.ts",
            "import { loadRow } from '../db/rows';

export function handleRequest(id: string): string {
  const trimmed = id.trim();
  return loadRow(trimmed);
}

export function orphanHandler(): string {
  return 'nobody calls me';
}
",
        ),
        (
            "src/db/rows.ts",
            "export function loadRow(id: string): string {
  return readRow(id);
}

function readRow(id: string): string {
  return toRow(id);
}

function toRow(id: string): string {
  return id.toUpperCase();
}
",
        ),
        // Two `describeRow` definitions, one in a test file.
        (
            "src/db/describe.ts",
            "import { loadRow } from './rows';

export function describeRow(id: string): string {
  return loadRow(id);
}
",
        ),
        (
            "__tests__/rows.test.ts",
            "export function describeRow(id: string): string {\n  return id;\n}\n",
        ),
        // A registry whose call target is a string key: one literal key, one
        // runtime value.
        (
            "src/router/table.ts",
            "type Handler = (payload: string) => string;

const routerTable: Record<string, Handler> = {};

export function register(key: string, fn: Handler): void {
  routerTable[key] = fn;
}

export function routeSave(payload: string): string {
  return routerTable['save'](payload);
}

export function routeAny(name: string, payload: string): string {
  return routerTable[name](payload);
}

export function beginWork(name: string, payload: string): string {
  return routeAny(name, payload);
}
",
        ),
        (
            "src/router/handlers.ts",
            "import { register } from './table';

export function onSave(payload: string): string {
  return payload;
}

register('save', onSave);
",
        ),
        // A Go interface with one implementation.
        (
            "go/clock.go",
            "package clock

type Clock interface {
\tNow() string
}

type SystemClock struct{}

func (SystemClock) Now() string {
\treturn stamp()
}

func stamp() string {
\treturn \"now\"
}

func Tick(c Clock) string {
\treturn c.Now()
}
",
        ),
    ])
}

async fn flow(viewer: &Viewer, query: &str, expected: StatusCode) -> Value {
    let reply = viewer.get(&format!("/api/flow{query}")).await;
    assert_eq!(
        reply.header("content-type"),
        Some("application/json; charset=utf-8")
    );
    assert_eq!(reply.status, expected, "{query}: {}", reply.text());
    reply.json()
}

fn names(flow: &Value) -> Vec<String> {
    flow["hops"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["node"]["name"].as_str().unwrap().to_string())
        .collect()
}

fn ids(flow: &Value) -> Vec<String> {
    flow["hops"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["node"]["id"].as_str().unwrap().to_string())
        .collect()
}

/* --------------------------------------------------- a directed question -- */

#[tokio::test]
async fn returns_the_whole_chain_one_hop_per_card() {
    let project = fixture();
    let payload = flow(
        &project.viewer(),
        "?from=bootstrap&to=toRow",
        StatusCode::OK,
    )
    .await;
    assert_eq!(payload["query"]["kind"], "directed");
    assert_eq!(payload["query"]["from"], "bootstrap");
    assert_eq!(payload["query"]["to"], "toRow");
    assert!(payload["reason"].is_null());
    assert_eq!(payload["flows"].as_array().unwrap().len(), 1);
    assert_eq!(
        names(&payload["flows"][0]),
        ["bootstrap", "handleRequest", "loadRow", "readRow", "toRow"]
    );
    assert_eq!(payload["flows"][0]["label"], "bootstrap → toRow");
}

#[tokio::test]
async fn opens_each_card_at_the_line_that_calls_the_next_one() {
    let project = fixture();
    let payload = flow(
        &project.viewer(),
        "?from=bootstrap&to=toRow",
        StatusCode::OK,
    )
    .await;
    let hops = payload["flows"][0]["hops"].as_array().unwrap();
    for i in 0..hops.len() - 1 {
        let reference = &hops[i]["callRef"];
        assert!(!reference.is_null(), "hop {i} has a call site");
        assert_eq!(reference["name"], hops[i + 1]["node"]["name"]);
        assert_eq!(reference["targetId"], hops[i + 1]["node"]["id"]);
        assert_eq!(reference["backwards"], false);
        let line = reference["line"].as_i64().unwrap();
        let from = hops[i]["source"]["from"].as_i64().unwrap();
        assert!(line >= from && line <= hops[i]["source"]["to"].as_i64().unwrap());
        let text = hops[i]["source"]["lines"][(line - from) as usize]
            .as_str()
            .unwrap();
        assert!(
            text.contains(hops[i + 1]["node"]["name"].as_str().unwrap()),
            "{text}"
        );
    }
    let last = hops.last().unwrap();
    assert!(last["callRef"].is_null());
    let line = last["node"]["line"].as_i64().unwrap();
    assert!(last["source"]["from"].as_i64().unwrap() <= line);
    assert!(last["source"]["to"].as_i64().unwrap() >= line);
}

#[tokio::test]
async fn carries_the_edge_on_every_hop_but_the_first_with_its_line() {
    let project = fixture();
    let payload = flow(
        &project.viewer(),
        "?from=bootstrap&to=toRow",
        StatusCode::OK,
    )
    .await;
    let hops = payload["flows"][0]["hops"].as_array().unwrap();
    assert!(hops[0]["edge"].is_null());
    for i in 1..hops.len() {
        let edge = &hops[i]["edge"];
        assert_eq!(edge["kind"], "calls");
        assert_eq!(edge["label"], "calls");
        assert_eq!(edge["upward"], false);
        assert_eq!(edge["synthesized"], false);
        assert_eq!(edge["line"], hops[i - 1]["callRef"]["line"]);
    }
}

#[tokio::test]
async fn highlights_each_card_with_real_source_never_a_drifted_slice() {
    let project = fixture();
    let payload = flow(
        &project.viewer(),
        "?from=bootstrap&to=toRow",
        StatusCode::OK,
    )
    .await;
    for hop in payload["flows"][0]["hops"].as_array().unwrap() {
        let source = &hop["source"];
        assert_eq!(source["drift"], false);
        let lines = source["lines"].as_array().unwrap();
        assert!(!lines.is_empty());
        assert_eq!(
            lines.len() as i64,
            source["to"].as_i64().unwrap() - source["from"].as_i64().unwrap() + 1
        );
        assert_eq!(
            source["highlight"]["lines"].as_array().unwrap().len(),
            lines.len()
        );
    }
}

#[tokio::test]
async fn answers_not_connected_as_an_ordinary_answer_with_a_reason() {
    let project = fixture();
    let payload = flow(
        &project.viewer(),
        "?from=bootstrap&to=orphanHandler",
        StatusCode::OK,
    )
    .await;
    assert_eq!(payload["flows"], serde_json::json!([]));
    let reason = payload["reason"].as_str().unwrap();
    assert!(
        reason.contains("No chain of calls reaches orphanHandler"),
        "{reason}"
    );
    assert!(reason.contains("dynamic dispatch"));
    assert_eq!(payload["unresolved"], serde_json::json!([]));
}

#[tokio::test]
async fn says_which_names_matched_nothing_rather_than_blaming_the_path() {
    let project = fixture();
    let payload = flow(
        &project.viewer(),
        "?from=bootstrap&to=thisNameIsNotHere",
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        payload["unresolved"],
        serde_json::json!(["thisNameIsNotHere"])
    );
    assert!(
        payload["reason"]
            .as_str()
            .unwrap()
            .contains("thisNameIsNotHere names nothing")
    );
}

#[tokio::test]
async fn walks_past_an_overload_in_a_test_file_and_reports_the_ambiguity() {
    let project = fixture();
    let payload = flow(
        &project.viewer(),
        "?from=describeRow&to=toRow",
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        names(&payload["flows"][0]),
        ["describeRow", "loadRow", "readRow", "toRow"]
    );
    let ambiguity = payload["ambiguous"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["token"] == "describeRow")
        .expect("the describeRow ambiguity");
    assert_eq!(ambiguity["chosen"]["file"], "src/db/describe.ts");
    assert!(
        ambiguity["others"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["file"] == "__tests__/rows.test.ts")
    );
}

/* -------------------------------------------------- where the graph stops -- */

#[tokio::test]
async fn caps_a_keyed_dispatch_with_its_form_its_key_and_a_candidate_target() {
    let project = fixture();
    let payload = flow(
        &project.viewer(),
        "?from=routeSave&to=onSave",
        StatusCode::OK,
    )
    .await;
    assert!(
        payload["reason"]
            .as_str()
            .unwrap()
            .contains("No chain of calls reaches onSave")
    );
    let flow = &payload["flows"][0];
    assert_eq!(flow["partial"], true);
    assert_eq!(names(flow), ["routeSave"]);
    assert_eq!(flow["label"], "routeSave → stops here");
    let boundary = &flow["boundary"];
    assert_eq!(boundary["node"]["name"], "routeSave");
    let site = &boundary["sites"][0];
    assert_eq!(site["form"], "computed-call");
    assert_eq!(site["label"], "computed member call");
    assert_eq!(site["key"], "save");
    assert!(site["line"].as_i64().unwrap() > boundary["node"]["line"].as_i64().unwrap());
    let candidate = site["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["display"] == "onSave")
        .unwrap_or_else(|| panic!("onSave among {}", site["candidates"]));
    // The reader named it, so the cap says so rather than presenting it as new.
    assert_eq!(candidate["named"], true);
    assert!(
        boundary["missed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "onSave")
    );
}

#[tokio::test]
async fn opens_the_card_at_the_dispatch_line_with_real_source_around_it() {
    let project = fixture();
    let payload = flow(
        &project.viewer(),
        "?from=routeSave&to=onSave",
        StatusCode::OK,
    )
    .await;
    let flow = &payload["flows"][0];
    let line = flow["boundary"]["sites"][0]["line"].as_i64().unwrap();
    let source = &flow["hops"][0]["source"];
    assert_eq!(source["drift"], false);
    assert!(source["from"].as_i64().unwrap() <= line && source["to"].as_i64().unwrap() >= line);
    let text: Vec<&str> = source["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap())
        .collect();
    assert!(text.join("\n").contains("routerTable['save']"));
}

#[tokio::test]
async fn claims_no_candidates_when_the_key_is_a_runtime_value() {
    let project = fixture();
    let payload = flow(
        &project.viewer(),
        "?from=routeAny&to=onSave",
        StatusCode::OK,
    )
    .await;
    let site = &payload["flows"][0]["boundary"]["sites"][0];
    assert_eq!(site["form"], "computed-call");
    assert!(site["key"].is_null());
    assert_eq!(site["candidates"], serde_json::json!([]));
    assert!(site["candidateNote"].is_null());
}

#[tokio::test]
async fn caps_a_chain_that_connects_but_never_reaches_everything_it_was_asked_about() {
    let project = fixture();
    let payload = flow(
        &project.viewer(),
        "?symbols=beginWork,routeAny,onSave",
        StatusCode::OK,
    )
    .await;
    let flow = &payload["flows"][0];
    assert_eq!(flow["partial"], false);
    assert_eq!(names(flow), ["beginWork", "routeAny"]);
    assert_eq!(flow["boundary"]["node"]["name"], "routeAny");
    assert_eq!(flow["boundary"]["sites"][0]["form"], "computed-call");
    let missed: Vec<&str> = flow["boundary"]["missed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    assert_eq!(missed, ["onSave"]);
    let last = &flow["hops"].as_array().unwrap().last().unwrap()["source"];
    let stop = flow["boundary"]["sites"][0]["line"].as_i64().unwrap();
    assert!(last["from"].as_i64().unwrap() <= stop && last["to"].as_i64().unwrap() >= stop);
}

#[tokio::test]
async fn never_caps_a_flow_that_reaches_what_it_was_asked_for() {
    let project = fixture();
    let payload = flow(
        &project.viewer(),
        "?from=bootstrap&to=toRow",
        StatusCode::OK,
    )
    .await;
    assert!(payload["flows"][0]["boundary"].is_null());
    assert_eq!(payload["flows"][0]["partial"], false);
}

#[tokio::test]
async fn stays_silent_when_nothing_connects_and_no_dispatch_site_explains_it() {
    let project = fixture();
    let payload = flow(
        &project.viewer(),
        "?from=bootstrap&to=orphanHandler",
        StatusCode::OK,
    )
    .await;
    assert_eq!(payload["flows"], serde_json::json!([]));
}

#[tokio::test]
async fn counts_the_calls_the_path_did_not_need_and_lists_them() {
    let project = fixture();
    let payload = flow(
        &project.viewer(),
        "?symbols=beginWork,routeAny,onSave",
        StatusCode::OK,
    )
    .await;
    let boundary = &payload["flows"][0]["boundary"];
    for list in [&boundary["further"], &boundary["uncertain"]] {
        assert_eq!(
            list["shown"].as_u64().unwrap() as usize,
            list["items"].as_array().unwrap().len()
        );
        assert!(list["total"].as_u64() >= list["shown"].as_u64());
    }
}

/* -------------------------------------- the end cap and explore agree ----- */

#[tokio::test]
async fn names_the_same_site_the_same_key_and_the_same_candidate() {
    let project = fixture();
    let payload = flow(
        &project.viewer(),
        "?from=routeSave&to=onSave",
        StatusCode::OK,
    )
    .await;
    let site = payload["flows"][0]["boundary"]["sites"][0].clone();
    let root = project.root().to_path_buf();
    let text = tokio::task::spawn_blocking(move || {
        let engine = codegraph_mcp::CodeGraphEngine::open(&root).expect("engine");
        let result = engine.execute(
            "codegraph_explore",
            &serde_json::json!({ "query": "routeSave onSave" }),
        );
        result.content[0].text.clone()
    })
    .await
    .unwrap();
    // Both name the same dispatch site, key and candidate, so the strip and
    // the MCP answer side by side never disagree about where a path ends.
    assert!(text.contains("Dynamic boundaries"), "{text}");
    assert!(text.contains(site["label"].as_str().unwrap()));
    assert!(
        text.contains(&format!("src/router/table.ts:{}", site["line"])),
        "{text}"
    );
    assert!(text.contains(&format!(
        "candidates for key `{}`",
        site["key"].as_str().unwrap()
    )));
    for candidate in site["candidates"].as_array().unwrap() {
        assert!(text.contains(candidate["display"].as_str().unwrap()));
    }
}

#[tokio::test]
async fn splits_a_symbols_outgoing_calls_into_the_sure_and_the_unfollowed() {
    let project = fixture();
    let paths = codegraph_core::IndexPaths::resolve(project.root(), None).unwrap();
    let store = codegraph_store::Store::open_for_read(
        &paths,
        Instant::now() + Duration::from_secs(30),
        || false,
    )
    .expect("read the index");
    let node = store.nodes_by_name("handleRequest").unwrap().remove(0);
    let all = continuations_from(&store, &node, &HashSet::new()).unwrap();
    assert!(all.resolved.iter().any(|c| c.node.name == "loadRow"));
    assert!(
        all.uncertain
            .iter()
            .all(|c| c.confidence.unwrap_or(1.0) < 0.6)
    );
    let target = all.resolved[0].node.id.clone();
    let rest = continuations_from(&store, &node, &[target.clone()].into_iter().collect()).unwrap();
    assert!(!rest.resolved.iter().any(|c| c.node.id == target));
}

/* ------------------------------------------------------- a synthesized hop -- */

#[tokio::test]
async fn draws_the_interface_bridge_as_a_dashed_hop_that_names_its_mechanism() {
    // Upstream's case of the same name: Go's implicit satisfaction gives the
    // synthesis stage an `implements` edge (W7-15b), its interface pass the
    // `interface-impl` call the strip draws as a dashed `via …` hop.
    let project = fixture();
    let payload = flow(&project.viewer(), "?from=Tick&to=stamp", StatusCode::OK).await;
    let flows = payload["flows"].as_array().expect("flows");
    assert!(!flows.is_empty(), "{payload}");
    let path = names(&flows[0]);
    assert_eq!(path.first().map(String::as_str), Some("Tick"), "{payload}");
    assert_eq!(path.last().map(String::as_str), Some("stamp"), "{payload}");
    let synthesized: Vec<&Value> = flows[0]["hops"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|hop| hop["edge"]["synthesized"] == true)
        .collect();
    assert!(!synthesized.is_empty(), "{payload}");
    for hop in synthesized {
        assert_eq!(hop["edge"]["provenance"], "heuristic", "{hop}");
        let label = hop["edge"]["label"].as_str().unwrap();
        assert!(label.starts_with("via "), "{label}");
        assert_ne!(label, "calls");
    }
}

/* ---------------------------------------------------------- explore parity -- */

#[tokio::test]
async fn answers_a_symbols_question_with_the_chain_the_explore_search_finds() {
    let project = fixture();
    let payload = flow(
        &project.viewer(),
        "?symbols=bootstrap,loadRow,toRow",
        StatusCode::OK,
    )
    .await;
    assert_eq!(payload["query"]["kind"], "symbols");
    assert!(!payload["flows"].as_array().unwrap().is_empty());
    // The endpoint has no path finder of its own: the engine's answers the same.
    let paths = codegraph_core::IndexPaths::resolve(project.root(), None).unwrap();
    let store = codegraph_store::Store::open_for_read(
        &paths,
        Instant::now() + Duration::from_secs(30),
        || false,
    )
    .expect("read the index");
    let engine = resolve_named_symbol_flow(
        &store,
        "bootstrap,loadRow,toRow",
        &NamedSymbolFlowOptions::default(),
    );
    let steps: Vec<String> = engine.chains[0]
        .steps
        .iter()
        .map(|s| s.node.id.clone())
        .collect();
    assert_eq!(steps, ids(&payload["flows"][0]));
}

/* --------------------------------------------------- a trail read as a flow -- */

#[tokio::test]
async fn draws_the_hops_it_was_given_finding_the_edge_that_already_joins_them() {
    let project = fixture();
    let viewer = project.viewer();
    let forward = flow(&viewer, "?from=bootstrap&to=toRow", StatusCode::OK).await;
    let hop_ids = ids(&forward["flows"][0]);
    let query: Vec<String> = hop_ids
        .iter()
        .enumerate()
        .map(|(i, id)| {
            format!(
                "hop={}",
                encode(&format!("{}{id}", if i == 0 { 's' } else { 'd' }))
            )
        })
        .collect();
    let payload = flow(&viewer, &format!("?{}", query.join("&")), StatusCode::OK).await;
    assert_eq!(payload["query"]["kind"], "trail");
    assert_eq!(ids(&payload["flows"][0]), hop_ids);
    assert_eq!(payload["flows"][0]["hops"][1]["edge"]["kind"], "calls");
    assert_eq!(payload["flows"][0]["hops"][1]["edge"]["upward"], false);
}

#[tokio::test]
async fn reads_a_trail_walked_backwards_as_caller_hops_opened_at_the_calling_line() {
    let project = fixture();
    let viewer = project.viewer();
    let forward = flow(&viewer, "?from=bootstrap&to=toRow", StatusCode::OK).await;
    let mut hop_ids = ids(&forward["flows"][0]);
    hop_ids.reverse();
    let query: Vec<String> = hop_ids
        .iter()
        .enumerate()
        .map(|(i, id)| {
            format!(
                "hop={}",
                encode(&format!("{}{id}", if i == 0 { 's' } else { 'u' }))
            )
        })
        .collect();
    let payload = flow(&viewer, &format!("?{}", query.join("&")), StatusCode::OK).await;
    let hops = payload["flows"][0]["hops"].as_array().unwrap();
    assert_eq!(ids(&payload["flows"][0]), hop_ids);
    for i in 1..hops.len() {
        assert_eq!(hops[i]["edge"]["upward"], true);
        assert_eq!(hops[i]["edge"]["label"], "called by");
        assert_eq!(hops[i]["callRef"]["backwards"], true);
        assert_eq!(hops[i]["callRef"]["name"], hops[i - 1]["node"]["name"]);
        assert_eq!(hops[i]["callRef"]["line"], hops[i]["edge"]["line"]);
    }
    assert!(hops[0]["callRef"].is_null());
}

#[tokio::test]
async fn says_so_when_the_ids_on_a_trail_are_no_longer_in_the_index() {
    let project = fixture();
    let payload = flow(
        &project.viewer(),
        "?hop=smethod%3Agone&hop=dmethod%3Aalso-gone",
        StatusCode::OK,
    )
    .await;
    assert_eq!(payload["flows"], serde_json::json!([]));
    assert_eq!(
        payload["unresolved"],
        serde_json::json!(["method:gone", "method:also-gone"])
    );
    assert!(
        payload["reason"]
            .as_str()
            .unwrap()
            .contains("still in the index")
    );
}

/* ---------------------------------------------------------------- refusals -- */

#[tokio::test]
async fn answers_json_not_text_when_the_question_is_malformed() {
    let project = fixture();
    let payload = flow(&project.viewer(), "", StatusCode::BAD_REQUEST).await;
    assert_eq!(payload["code"], "bad-request");
    assert!(
        payload["error"]
            .as_str()
            .unwrap()
            .contains("No flow was asked for")
    );
    assert!(payload["hint"].as_str().unwrap().contains("?from="));
}

#[tokio::test]
async fn caps_the_number_of_trail_hops_it_will_read_at_what_the_trail_store_saves_1976() {
    let project = fixture();
    let viewer = project.viewer();
    let hops = |n: usize| {
        (0..n)
            .map(|i| format!("hop=s{i}xx"))
            .collect::<Vec<_>>()
            .join("&")
    };
    assert_eq!(
        viewer.get(&format!("/api/flow?{}", hops(64))).await.status,
        StatusCode::OK
    );
    let payload = flow(&viewer, &format!("?{}", hops(65)), StatusCode::BAD_REQUEST).await;
    assert_eq!(payload["code"], "bad-request");
    assert!(
        payload["error"]
            .as_str()
            .unwrap()
            .contains("longer than this endpoint reads (64)")
    );
}

#[tokio::test]
async fn is_listed_on_the_api_index() {
    let project = fixture();
    let index = project.viewer().json("/api").await;
    let entry = index["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["path"] == "/api/flow")
        .expect("/api/flow listed");
    let params = entry["params"].as_array().unwrap();
    assert!(params.contains(&Value::from("from")) && params.contains(&Value::from("hop")));
}

/* ------------------------------ a directed Flow's ends are exact names -- */

/// Upstream #2262: a directed Flow names its two ends as the viewer's links
/// write them, a symbol's own name, which the free-text filter dropped: a
/// two-letter name, a Ruby predicate and bang method, an Objective-C selector.
fn exact_names_fixture() -> Project {
    Project::indexed(&[
        (
            "src/check.ts",
            "export function ok(): number {\n  return go();\n}\n\nexport function go(): number {\n  return 1;\n}\n",
        ),
        (
            "app/models/order.rb",
            "class Order\n  def save!\n    raise ArgumentError unless valid?\n  end\n\n  def valid?\n    true\n  end\nend\n",
        ),
        (
            "src/Panel.m",
            "@implementation Panel\n- (instancetype)initWithFrame:(CGRect)frame {\n  [self layoutPanel];\n  return self;\n}\n\n- (void)layoutPanel {\n}\n@end\n",
        ),
    ])
}

#[tokio::test]
async fn a_directed_flow_reaches_names_the_free_text_filter_drops() {
    let project = exact_names_fixture();
    let viewer = project.viewer();
    for (from, to) in [
        ("ok", "go"),
        ("save!", "valid?"),
        ("initWithFrame:", "layoutPanel"),
    ] {
        let payload = flow(
            &viewer,
            &format!("?from={}&to={}", encode(from), encode(to)),
            StatusCode::OK,
        )
        .await;
        let flows = payload["flows"].as_array().unwrap();
        assert!(!flows.is_empty(), "{from} -> {to}: {payload:#}");
        assert_eq!(names(&flows[0]), [from, to], "{from} -> {to}");
    }
}

/* ------------------ a named Flow goes through the symbols the query names -- */

/// Upstream #2453: two routes of one length to a node were settled by the
/// order the index lists callees in, so a Flow could pass a symbol nobody
/// named while the named one called the next symbol just as directly.
/// Upstream met it through an interface method's implementations, whose
/// dispatch edges come with the synthesis stage (W7); any two routes of one
/// length are settled the same way. Each case is asked naming one route and
/// then the other, so it fails whichever is listed first.
fn rival_routes_fixture() -> Project {
    Project::indexed(&[
        (
            "src/store.ts",
            "export function persist(): number {\n  return viaMemory() + viaDisk();\n}\n\nexport function viaMemory(): number {\n  return writeEntry();\n}\n\nexport function viaDisk(): number {\n  return writeEntry();\n}\n\nexport function writeEntry(): number {\n  return 1;\n}\n",
        ),
        (
            "src/cache.ts",
            "export function expire(): void {\n  toMemory();\n  toDisk();\n}\n\nexport function toMemory(): void {\n  dropFromMemory();\n}\n\nexport function toDisk(): void {\n  dropFromDisk();\n}\n\nexport function dropFromMemory(): void {}\n\nexport function dropFromDisk(): void {}\n",
        ),
    ])
}

/// The lead chain of a named Flow, each step as `qualifiedName@file`.
fn lead_chain(project: &Project, query: &str) -> Vec<String> {
    let paths = codegraph_core::IndexPaths::resolve(project.root(), None).unwrap();
    let store = codegraph_store::Store::open_for_read(
        &paths,
        Instant::now() + Duration::from_secs(30),
        || false,
    )
    .expect("read the index");
    let flow = resolve_named_symbol_flow(&store, query, &NamedSymbolFlowOptions::default());
    flow.chains
        .first()
        .map(|chain| {
            chain
                .steps
                .iter()
                .map(|s| format!("{}@{}", s.node.qualified_name, s.node.file_path))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_named_flow_takes_the_route_through_the_symbol_the_query_names() {
    let project = rival_routes_fixture();
    assert_eq!(
        lead_chain(&project, "persist viaMemory writeEntry"),
        [
            "persist@src/store.ts",
            "viaMemory@src/store.ts",
            "writeEntry@src/store.ts",
        ]
    );
    assert_eq!(
        lead_chain(&project, "persist viaDisk writeEntry"),
        [
            "persist@src/store.ts",
            "viaDisk@src/store.ts",
            "writeEntry@src/store.ts",
        ]
    );
}

#[test]
fn of_two_equally_deep_ends_the_one_reached_through_more_named_symbols() {
    let project = rival_routes_fixture();
    assert_eq!(
        lead_chain(&project, "expire toMemory dropFromMemory dropFromDisk"),
        [
            "expire@src/cache.ts",
            "toMemory@src/cache.ts",
            "dropFromMemory@src/cache.ts",
        ]
    );
    assert_eq!(
        lead_chain(&project, "expire toDisk dropFromMemory dropFromDisk"),
        [
            "expire@src/cache.ts",
            "toDisk@src/cache.ts",
            "dropFromDisk@src/cache.ts",
        ]
    );
}

/// Upstream `__tests__/flow-named-longer-route.test.ts`'s project (#2970).
fn longer_route_fixture() -> Project {
    Project::indexed(&[
        (
            "src/a.ts",
            "export function entry() { mid1(); mid2(); }\nexport function mid1() { deep(); }\nexport function mid2() { leaf(); }\nexport function deep() { leaf(); }\nexport function leaf() { return 1; }\n",
        ),
        (
            "src/cycle.ts",
            "export function ping(n: number): number { return n > 0 ? pong(n - 1) : done(); }\nexport function pong(n: number): number { return ping(n); }\nexport function done(): number { return 0; }\n",
        ),
    ])
}

/// #2970: `leaf` is reached first through the unnamed `mid2`; the longer
/// route through the named `deep` still reaches it, in the viewer's
/// `symbols` Flow as in explore's.
#[tokio::test]
async fn a_symbols_flow_keeps_a_named_symbol_a_shorter_route_reaches_first() {
    let project = longer_route_fixture();
    assert_eq!(
        lead_chain(&project, "entry deep leaf"),
        [
            "entry@src/a.ts",
            "mid1@src/a.ts",
            "deep@src/a.ts",
            "leaf@src/a.ts",
        ]
    );
    let payload = flow(
        &project.viewer(),
        "?symbols=entry,deep,leaf",
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        names(&payload["flows"][0]),
        ["entry", "mid1", "deep", "leaf"]
    );
}

/// #2970: a route never passes a node twice, so no chain of a cycle among
/// named symbols repeats one, however many chains are asked for.
#[test]
fn no_symbols_flow_goes_round_a_cycle() {
    let project = longer_route_fixture();
    let paths = codegraph_core::IndexPaths::resolve(project.root(), None).unwrap();
    let store = codegraph_store::Store::open_for_read(
        &paths,
        Instant::now() + Duration::from_secs(30),
        || false,
    )
    .expect("read the index");
    let flow = resolve_named_symbol_flow(
        &store,
        "ping pong done",
        &NamedSymbolFlowOptions {
            max_chains: Some(3),
            ..NamedSymbolFlowOptions::default()
        },
    );
    let lead: Vec<&str> = flow.chains[0]
        .steps
        .iter()
        .map(|s| s.node.name.as_str())
        .collect();
    assert_eq!(lead, ["pong", "ping", "done"]);
    for chain in &flow.chains {
        let ids: HashSet<&str> = chain.steps.iter().map(|s| s.node.id.as_str()).collect();
        assert_eq!(ids.len(), chain.steps.len());
    }
}

/// Upstream `__tests__/cjk-query-tokens.test.ts`'s chain (#1262) and a cycle
/// of Chinese names.
fn chinese_names_fixture() -> Project {
    Project::indexed(&[
        (
            "src/zh/a.ts",
            "import { 中间 } from './b';\nexport function 入口(): number {\n  return 中间() + 1;\n}\n",
        ),
        (
            "src/zh/b.ts",
            "import { 末端 } from './c';\nexport function 中间(): number {\n  return 末端() * 2;\n}\n",
        ),
        (
            "src/zh/c.ts",
            "export function 末端(): number {\n  return 42;\n}\n",
        ),
        (
            "src/zh/cycle.ts",
            "export function 甲方(n: number): number { return n > 0 ? 乙方(n - 1) : 丙方(); }\nexport function 乙方(n: number): number { return 甲方(n); }\nexport function 丙方(): number { return 0; }\n",
        ),
    ])
}

/// The viewer's `symbols` Flow reads Han names as explore's Flow does: it
/// joins 入口 to 末端 through 中间, passes no symbol of a cycle twice, and
/// splits the query at an ASCII comma only, so `入口，末端` names nothing.
#[tokio::test]
async fn a_symbols_flow_reads_chinese_names() {
    let project = chinese_names_fixture();
    let viewer = project.viewer();

    let payload = flow(
        &viewer,
        &format!("?symbols={}", encode("入口,末端")),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        payload["query"]["symbols"],
        serde_json::json!(["入口", "末端"])
    );
    assert_eq!(names(&payload["flows"][0]), ["入口", "中间", "末端"]);

    let payload = flow(
        &viewer,
        &format!("?symbols={}", encode("甲方,乙方,丙方")),
        StatusCode::OK,
    )
    .await;
    let flows = payload["flows"].as_array().unwrap();
    assert_eq!(names(&flows[0]), ["乙方", "甲方", "丙方"]);
    for chain in flows {
        let hops = ids(chain);
        let distinct: HashSet<&String> = hops.iter().collect();
        assert_eq!(distinct.len(), hops.len(), "{chain}");
    }

    let payload = flow(
        &viewer,
        &format!("?symbols={}", encode("入口，末端")),
        StatusCode::OK,
    )
    .await;
    assert_eq!(payload["query"]["symbols"], serde_json::json!([]));
    assert!(payload["flows"].as_array().unwrap().is_empty());
    assert_eq!(
        payload["reason"],
        "Name at least two symbols: a flow is a path between them."
    );
}
