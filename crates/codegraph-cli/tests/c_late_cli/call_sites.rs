//! Where a symbol is called from, and how far its impact is walked (upstream
//! `callers-call-sites.test.ts` and the safety-limit case of
//! `cli-definition-grouping.test.ts`):
//!
//! - `codegraph callers`, `codegraph_callers` and the `codegraph_node` trail
//!   list each caller once, at the lines its calls sit on (`src/report.ts:9,
//!   10`), the first ten in a list and three in the trail, and a symbol that
//!   calls itself among its own callers, marked as calling itself;
//!   `--json` gives each row its `lines` and `recursive` and keeps every edge;
//!   callees keep the callee's own line, where a call leads;
//! - `codegraph impact` and `codegraph_impact` stop at a safety budget of
//!   10,000 symbols and say the answer was cut; an answer under the budget
//!   carries no mark; `codegraph_impact` holds the merged walks of same-file
//!   overloads to the same budget, and the CLI merges them with no further
//!   cap.
//!
//! Every `codegraph` here runs with a private `HOME`, registries of its own,
//! no daemon and no watcher.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use codegraph_core::node_id::{file_node_id, generate_node_id, hash_content};
use codegraph_core::types::{Edge, EdgeKind, FileRecord, Language, Node, NodeKind};
use codegraph_store::Store;
use serde_json::{Value, json};

static NEXT_FIXTURE: AtomicU32 = AtomicU32::new(0);

/// More call sites than any list shows.
const BUSY: usize = 30;

/// Upstream's fixture: `build` calls `log` on lines 9 and 10, `walk` calls
/// itself on line 18, `factorial` on line 2, `tally` calls `factorial` twice
/// on line 6, and `busy` calls `log` on lines 4 through 33.
fn files() -> Vec<(&'static str, String)> {
    let report = [
        "export class Logger {",
        "  log(message: string): void {}",
        "}",
        "",
        "export class Report {",
        "  constructor(private readonly logger: Logger) {}",
        "",
        "  build(): void {",
        "    this.logger.log('start');",
        "    this.logger.log('end');",
        "  }",
        "}",
        "",
        "export class TreeNode {",
        "  children: TreeNode[] = [];",
        "",
        "  walk(): void {",
        "    this.walk();",
        "  }",
        "}",
        "",
    ]
    .join("\n");
    let once = [
        "import { Logger } from './report';",
        "",
        "export function once(logger: Logger): void {",
        "  logger.log('only');",
        "}",
        "",
    ]
    .join("\n");
    let math = [
        "export function factorial(n: number): number {",
        "  return n <= 1 ? 1 : n * factorial(n - 1);",
        "}",
        "",
        "export function tally(): number {",
        "  return factorial(3) + factorial(4);",
        "}",
        "",
    ]
    .join("\n");
    let mut busy = vec![
        "import { Logger } from './report';".to_string(),
        String::new(),
        "export function busy(logger: Logger): void {".to_string(),
    ];
    busy.extend((0..BUSY).map(|i| format!("  logger.log('{i}');")));
    busy.extend(["}".to_string(), String::new()]);
    vec![
        ("src/report.ts", report),
        ("src/once.ts", once),
        ("src/math.ts", math),
        ("src/busy.ts", busy.join("\n")),
    ]
}

struct Fixture {
    base: PathBuf,
    project: PathBuf,
}

impl Fixture {
    /// The project's directories, with nothing in them yet.
    fn empty() -> Self {
        let base = std::env::temp_dir().join(format!(
            "cg-call-sites-{}-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let project = base.join("project");
        fs::create_dir_all(base.join("home")).unwrap();
        fs::create_dir_all(&project).unwrap();
        Self { base, project }
    }

    /// Upstream's call-site fixture, initialized by the CLI.
    fn call_sites() -> Self {
        let fixture = Self::empty();
        for (relative, contents) in files() {
            let path = fixture.project.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
        }
        let init = fixture.run(&["init", fixture.path()]);
        assert!(init.status.success(), "init: {}", describe(&init));
        fixture
    }

    fn path(&self) -> &str {
        self.project.to_str().expect("a UTF-8 temp path")
    }

    /// `codegraph <args>` with the private home, registries of its own, no
    /// daemon and no watcher.
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_codegraph"))
            .args(args)
            .current_dir(&self.base)
            .env("HOME", self.base.join("home"))
            .env("USERPROFILE", self.base.join("home"))
            .env("XDG_CONFIG_HOME", self.base.join("xdg"))
            .env("HERMES_HOME", self.base.join("hermes"))
            .env("CODEGRAPH_MCP_REGISTRY_DIR", self.base.join("mcp-registry"))
            .env(
                "CODEGRAPH_HTTP_REGISTRY_DIR",
                self.base.join("http-registry"),
            )
            .env("CODEGRAPH_NO_DAEMON", "1")
            .env("CODEGRAPH_NO_WATCH", "1")
            .env("NO_COLOR", "1")
            .env_remove("CODEGRAPH_DIR")
            .env_remove("CODEGRAPH_DEBUG")
            .env_remove("CODEGRAPH_MCP_TOOLS")
            .env_remove("APP_CONFIG")
            .env_remove("RUST_LOG")
            .stdin(Stdio::null())
            .output()
            .expect("run the codegraph binary")
    }

    /// `codegraph <verb> -p <project> -- <symbol>`, which must succeed.
    #[track_caller]
    fn text(&self, verb: &str, symbol: &str) -> Output {
        let output = self.run(&[verb, "-p", self.path(), "--", symbol]);
        assert!(
            output.status.success(),
            "{verb} {symbol}: {}",
            describe(&output)
        );
        output
    }

    /// The standard output of [`Self::text`].
    #[track_caller]
    fn stdout(&self, verb: &str, symbol: &str) -> String {
        String::from_utf8(self.text(verb, symbol).stdout).expect("UTF-8 output")
    }

    /// `codegraph <verb> --json -p <project> -- <symbol>`, which must succeed.
    #[track_caller]
    fn json(&self, verb: &str, symbol: &str) -> Value {
        let output = self.run(&[verb, "--json", "-p", self.path(), "--", symbol]);
        assert!(
            output.status.success(),
            "{verb} {symbol}: {}",
            describe(&output)
        );
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("{verb} {symbol}: {error}: {}", describe(&output)))
    }

    /// The MCP engine's answer to `tool` with `args`, in process.
    fn mcp(&self, tool: &str, args: Value) -> String {
        let engine = codegraph_mcp::CodeGraphEngine::open(&self.project).expect("open the engine");
        let result = engine.execute(tool, &args);
        result
            .content
            .iter()
            .map(|content| content.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn describe(output: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// The row of `rows` named `name`.
#[track_caller]
fn row<'a>(rows: &'a Value, name: &str) -> &'a Value {
    rows.as_array()
        .expect("an array of rows")
        .iter()
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("no row named {name} in {rows}"))
}

/// The trail line of a `codegraph_node` answer that starts with `lead`, or `""`.
fn trail_line<'a>(text: &'a str, lead: &str) -> &'a str {
    text.lines()
        .find(|line| line.starts_with(lead))
        .unwrap_or_default()
}

#[test]
fn callers_prints_each_caller_at_the_lines_it_calls_from() {
    let fixture = Fixture::call_sites();
    let text = fixture.stdout("callers", "Logger.log");
    assert!(
        text.contains("method      build\n  src/report.ts:9, 10\n"),
        "{text}"
    );
    assert!(
        text.contains("function    once\n  src/once.ts:4\n"),
        "{text}"
    );
    assert_eq!(text.matches("build").count(), 1, "{text}");
    // One busy caller stays one row: its first ten sites, then a count.
    assert!(
        text.contains(
            "function    busy\n  src/busy.ts:4, 5, 6, 7, 8, 9, 10, 11, 12, 13, +20 more\n"
        ),
        "{text}"
    );
    // The bare name reads the same.
    assert!(
        fixture
            .stdout("callers", "log")
            .contains("method      build\n  src/report.ts:9, 10\n")
    );
}

#[test]
fn a_symbol_that_calls_itself_is_listed_among_its_callers_as_calling_itself() {
    let fixture = Fixture::call_sites();
    let walk = fixture.stdout("callers", "TreeNode.walk");
    assert!(
        walk.contains("method      walk (calls itself)\n  src/report.ts:18\n"),
        "{walk}"
    );
    let factorial = fixture.stdout("callers", "factorial");
    assert!(
        factorial.contains("function    factorial (calls itself)\n  src/math.ts:2\n"),
        "{factorial}"
    );
    // Two calls on one line are one site.
    assert!(
        factorial.contains("function    tally\n  src/math.ts:6\n"),
        "{factorial}"
    );
    // A callee keeps its own line: where a call leads.
    let tally = fixture.stdout("callees", "tally");
    assert!(
        tally.contains("function    factorial\n  src/math.ts:1\n"),
        "{tally}"
    );
    let callees = fixture.stdout("callees", "factorial");
    assert!(
        callees.contains("function    factorial (calls itself)\n  src/math.ts:1\n"),
        "{callees}"
    );
}

#[test]
fn callers_json_gives_each_row_its_lines_and_keeps_every_edge() {
    let fixture = Fixture::call_sites();
    let answer = fixture.json("callers", "Logger.log");
    let definition = &answer["definitions"][0];
    let busy = row(&definition["callers"], "busy");
    let all_busy_lines: Vec<i64> = (0..BUSY as i64).map(|i| 4 + i).collect();
    assert_eq!(busy["lines"], json!(all_busy_lines), "{busy}");
    assert_eq!(busy["recursive"], json!(false), "{busy}");
    let build = row(&answer["callers"], "build");
    assert_eq!(build["lines"], json!([9, 10]), "{build}");
    assert_eq!(build["recursive"], json!(false), "{build}");
    // Every edge stays: both of build's, all thirty of busy's.
    let edge_lines = |caller: &str| -> Vec<i64> {
        let id = row(&definition["callers"], caller)["id"].clone();
        definition["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|edge| edge["source"] == id)
            .map(|edge| edge["line"].as_i64().unwrap())
            .collect()
    };
    assert_eq!(edge_lines("build"), [9, 10], "{definition}");
    assert_eq!(edge_lines("busy"), all_busy_lines, "{definition}");

    let walk = fixture.json("callers", "TreeNode.walk");
    let rows = walk["callers"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{walk}");
    assert_eq!(rows[0]["name"], "walk", "{walk}");
    assert_eq!(rows[0]["lines"], json!([18]), "{walk}");
    assert_eq!(rows[0]["recursive"], json!(true), "{walk}");
}

/// The keys and values `callers --json` gave before rows had lines stay as
/// they were (hard invariant 7): the new fields are additions.
#[test]
fn callers_json_keeps_its_earlier_keys_and_values() {
    let fixture = Fixture::call_sites();
    let answer = fixture.json("callers", "Logger.log");
    for key in [
        "symbol",
        "targets",
        "ambiguous",
        "aggregation",
        "file",
        "filteredOut",
        "note",
        "definitions",
        "callers",
        "total",
        "limit",
        "truncated",
        "godotDynamic",
    ] {
        assert!(answer.get(key).is_some(), "no {key}: {answer}");
    }
    assert_eq!(answer["total"], json!(3), "{answer}");
    assert_eq!(answer["truncated"], json!(false), "{answer}");
    let build = row(&answer["callers"], "build");
    assert_eq!(build["filePath"], "src/report.ts", "{build}");
    assert_eq!(build["kind"], "method", "{build}");
    assert_eq!(build["startLine"], json!(8), "{build}");
    assert_eq!(build["relationships"], json!(["calls"]), "{build}");
    let definition = &answer["definitions"][0];
    assert_eq!(definition["total"], json!(3), "{definition}");
    assert_eq!(definition["limit"], json!(20), "{definition}");
    assert_eq!(definition["truncated"], json!(false), "{definition}");
    let busy = row(&definition["callers"], "busy");
    assert!(
        busy["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("function:"))
    );
    assert_eq!(busy["startLine"], json!(3), "{busy}");
    assert_eq!(busy["relationships"], json!(["calls"]), "{busy}");
}

#[test]
fn codegraph_callers_and_callees_list_every_site_and_a_recursive_call() {
    let fixture = Fixture::call_sites();
    let callers = fixture.mcp("codegraph_callers", json!({ "symbol": "Logger.log" }));
    for line in [
        "- build (method) - src/report.ts:9, 10",
        "- once (function) - src/once.ts:4",
        "- busy (function) - src/busy.ts:4, 5, 6, 7, 8, 9, 10, 11, 12, 13, +20 more",
    ] {
        assert!(callers.lines().any(|l| l == line), "{line}\n{callers}");
    }
    let factorial = fixture.mcp("codegraph_callers", json!({ "symbol": "factorial" }));
    assert!(
        factorial.contains("- factorial (function) - src/math.ts:2 — calls itself"),
        "{factorial}"
    );
    assert!(
        factorial.contains("- tally (function) - src/math.ts:6"),
        "{factorial}"
    );
    let callees = fixture.mcp("codegraph_callees", json!({ "symbol": "factorial" }));
    assert!(
        callees.contains("- factorial (function) - src/math.ts:1 — calls itself"),
        "{callees}"
    );
}

#[test]
fn the_node_trail_shows_callers_at_their_sites_three_at_most_and_a_recursion_once() {
    let fixture = Fixture::call_sites();
    let log = fixture.mcp(
        "codegraph_node",
        json!({ "symbol": "Logger.log", "includeCode": true }),
    );
    let called_by = trail_line(&log, "**Called by ←**");
    assert!(called_by.contains("build (src/report.ts:9, 10)"), "{log}");
    assert!(
        called_by.contains("busy (src/busy.ts:4, 5, 6, +27 more)"),
        "{log}"
    );
    assert!(called_by.contains("once (src/once.ts:4)"), "{log}");

    let factorial = fixture.mcp(
        "codegraph_node",
        json!({ "symbol": "factorial", "includeCode": true }),
    );
    let called_by = trail_line(&factorial, "**Called by ←**");
    assert!(
        called_by.contains("factorial (src/math.ts:2, calls itself)"),
        "{factorial}"
    );
    assert!(called_by.contains("tally (src/math.ts:6)"), "{factorial}");
    assert!(
        !trail_line(&factorial, "**Calls →**").contains("factorial"),
        "{factorial}"
    );
}

/// Callers of `hub` in the hub fixture.
const HUB_CALLERS: usize = 10_050;

/// The impact budget's node cap (D-05).
const IMPACT_MAX_NODES: u64 = 10_000;

fn plain_node(kind: NodeKind, name: &str, file: &str, line: i64, end_line: i64) -> Node {
    Node {
        id: generate_node_id(file, kind, name, line as u32),
        kind,
        name: name.to_string(),
        qualified_name: name.to_string(),
        file_path: file.to_string(),
        language: Language::TypeScript,
        start_line: line,
        end_line,
        start_column: 0,
        end_column: 0,
        docstring: None,
        signature: None,
        visibility: None,
        is_exported: true,
        is_async: false,
        is_static: false,
        is_abstract: false,
        decorators: Vec::new(),
        type_parameters: Vec::new(),
        return_type: None,
        updated_at: 1,
    }
}

fn plain_edge(source: &str, target: &str, kind: EdgeKind, line: Option<i64>) -> Edge {
    Edge {
        id: None,
        source: source.to_string(),
        target: target.to_string(),
        kind,
        metadata: None,
        line,
        col: line.map(|_| 2),
        provenance: None,
    }
}

/// Upstream's safety-limit fixture, written straight into the store so no
/// platform has to index a 10,051-function file: `hub.ts` declares `hub` on
/// line 1 and `caller<i>` on line `i + 2`, each calling `hub` once. The file
/// on disk matches what the index holds.
fn hub_fixture() -> Fixture {
    hubs_fixture("hub.ts", &["export function hub() {}"], HUB_CALLERS)
}

/// Callers of each `hub` in the overload fixture.
const OVERLOAD_CALLERS: usize = 6_000;

/// Two declarations of `hub` in one file, which every surface treats as one
/// definition with two roots: `overloads.ts` (a name no lookup of `hub`
/// matches) declares them on lines 1 and 2 and
/// `caller<i>` on line `i + 3`, the first 6,000 calling the first `hub` and
/// the rest the second. Each walk holds 6,001 symbols, under the budget; the
/// two together hold 12,002.
fn overload_hub_fixture() -> Fixture {
    hubs_fixture(OVERLOAD_FILE, &OVERLOAD_HEADS, OVERLOAD_CALLERS)
}

/// The file of the overload fixtures.
const OVERLOAD_FILE: &str = "overloads.ts";

/// The two `hub` declarations of the overload fixtures.
const OVERLOAD_HEADS: [&str; 2] = [
    "export function hub(): void;",
    "export function hub(a?: number): void {}",
];

/// `relative` with a `hub` declared on each line of `heads` and, after them,
/// `callers_each` functions `caller<i>` per `hub`, one a line, each calling
/// its `hub` once.
fn hubs_fixture(relative: &str, heads: &[&str], callers_each: usize) -> Fixture {
    let fixture = Fixture::empty();
    let callers = heads.len() * callers_each;
    let mut lines = heads
        .iter()
        .map(|head| head.to_string())
        .collect::<Vec<_>>();
    lines.extend((0..callers).map(|i| format!("export function caller{i}() {{ hub(); }}")));
    let file = file_node(relative, lines.len());
    let hubs = (1..=heads.len() as i64)
        .map(|line| plain_node(NodeKind::Function, "hub", relative, line, line))
        .collect::<Vec<_>>();
    let mut nodes = vec![file.clone()];
    nodes.extend(hubs.iter().cloned());
    let mut edges = hubs
        .iter()
        .map(|hub| plain_edge(&file.id, &hub.id, EdgeKind::Contains, None))
        .collect::<Vec<_>>();
    for i in 0..callers {
        let line = (heads.len() + 1 + i) as i64;
        let caller = plain_node(
            NodeKind::Function,
            &format!("caller{i}"),
            relative,
            line,
            line,
        );
        let hub = &hubs[i / callers_each];
        edges.push(plain_edge(&file.id, &caller.id, EdgeKind::Contains, None));
        edges.push(plain_edge(&caller.id, &hub.id, EdgeKind::Calls, Some(line)));
        nodes.push(caller);
    }
    write_fixture_index(
        &fixture.project,
        relative,
        &lines.join("\n"),
        &nodes,
        &edges,
    );
    fixture
}

/// `mid` functions calling each `hub` in the dense overload fixture.
const DENSE_MIDS: usize = 150;

/// `top` functions in the dense overload fixture, each calling every `mid`.
const DENSE_TOPS: usize = 200;

/// The two `hub` declarations again, each called by 150 `mid` functions of
/// its own, and 200 `top` functions that call all 300 `mid`s. Each walk at
/// depth 2 holds 351 symbols and 30,150 edges, under both budgets; the two
/// together hold 502 symbols and 60,300 distinct edges, past the
/// 50,000-edge budget.
fn dense_overload_fixture() -> Fixture {
    let fixture = Fixture::empty();
    let relative = OVERLOAD_FILE;
    let mids = 2 * DENSE_MIDS;
    let mut lines = OVERLOAD_HEADS.map(str::to_string).to_vec();
    lines.extend((0..mids).map(|j| format!("export function mid{j}() {{ hub(); }}")));
    let calls = (0..mids).map(|j| format!(" mid{j}();")).collect::<String>();
    lines.extend((0..DENSE_TOPS).map(|k| format!("export function top{k}() {{{calls} }}")));
    let function = |name: String, line: usize| {
        plain_node(
            NodeKind::Function,
            &name,
            relative,
            line as i64,
            line as i64,
        )
    };
    let hubs = [
        function("hub".to_string(), 1),
        function("hub".to_string(), 2),
    ];
    let mid_nodes = (0..mids)
        .map(|j| function(format!("mid{j}"), 3 + j))
        .collect::<Vec<_>>();
    let top_nodes = (0..DENSE_TOPS)
        .map(|k| function(format!("top{k}"), 3 + mids + k))
        .collect::<Vec<_>>();
    let mut edges = Vec::new();
    for (j, mid) in mid_nodes.iter().enumerate() {
        let hub = &hubs[j / DENSE_MIDS];
        edges.push(plain_edge(
            &mid.id,
            &hub.id,
            EdgeKind::Calls,
            Some(mid.start_line),
        ));
    }
    for top in &top_nodes {
        for mid in &mid_nodes {
            edges.push(plain_edge(
                &top.id,
                &mid.id,
                EdgeKind::Calls,
                Some(top.start_line),
            ));
        }
    }
    let file = file_node(relative, lines.len());
    edges.extend(
        hubs.iter()
            .chain(&mid_nodes)
            .chain(&top_nodes)
            .map(|node| plain_edge(&file.id, &node.id, EdgeKind::Contains, None)),
    );
    let mut nodes = vec![file];
    nodes.extend(hubs.into_iter().chain(mid_nodes).chain(top_nodes));
    write_fixture_index(
        &fixture.project,
        relative,
        &lines.join("\n"),
        &nodes,
        &edges,
    );
    fixture
}

/// The file node of `relative`, `lines` long.
fn file_node(relative: &str, lines: usize) -> Node {
    let mut node = plain_node(NodeKind::File, relative, relative, 1, lines as i64);
    node.id = file_node_id(relative);
    node
}

/// Writes `source` to `relative` and `nodes` and `edges` straight into the
/// project's store, so the file on disk matches what the index holds.
fn write_fixture_index(
    project: &Path,
    relative: &str,
    source: &str,
    nodes: &[Node],
    edges: &[Edge],
) {
    let path = project.join(relative);
    fs::write(&path, source).unwrap();
    fs::create_dir_all(project.join(".codegraph")).unwrap();
    let mut store = Store::open(&project.join(".codegraph").join("codegraph.db")).unwrap();
    let metadata = fs::metadata(&path).unwrap();
    store
        .upsert_file(&FileRecord {
            path: relative.to_string(),
            content_hash: hash_content(source),
            language: Language::TypeScript,
            size: metadata.len() as i64,
            modified_at: metadata
                .modified()
                .unwrap()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
            indexed_at: 0,
            node_count: nodes.len() as i64,
            errors: Vec::new(),
            generated: false,
        })
        .unwrap();
    store.upsert_nodes(nodes).unwrap();
    store.insert_edges(edges).unwrap();
    drop(store);
    let paths = codegraph_core::IndexPaths::resolve(project, None).unwrap();
    codegraph_store::test_support::finalize_current_test_fixture(&paths).unwrap();
}

#[test]
fn impact_stops_at_its_safety_budget_and_says_so() {
    let fixture = hub_fixture();
    let answer = fixture.json("impact", "hub");
    assert_eq!(answer["nodeCount"], json!(IMPACT_MAX_NODES), "nodeCount");
    assert_eq!(answer["truncated"], json!(true), "overall truncated");
    let definition = &answer["definitions"][0];
    assert_eq!(definition["nodeCount"], json!(IMPACT_MAX_NODES));
    assert_eq!(definition["truncated"], json!(true), "definition truncated");

    let text = fixture.text("impact", "hub");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&text.stdout),
        String::from_utf8_lossy(&text.stderr)
    )
    .to_lowercase();
    assert!(said.contains("truncated at the safety limit"), "{said}");

    let mcp = fixture.mcp("codegraph_impact", json!({ "symbol": "hub" }));
    assert!(mcp.contains("(truncated at safety limit)"), "{mcp}");
    assert!(mcp.contains("affects 10000 symbols"), "{mcp}");
}

/// The cut is the same every time: the same graph gives the same answer.
#[test]
fn a_cut_impact_answer_is_the_same_on_every_run() {
    let fixture = hub_fixture();
    let run = || {
        let output = fixture.run(&["impact", "--json", "-p", fixture.path(), "--", "hub"]);
        assert!(output.status.success(), "{}", describe(&output));
        output.stdout
    };
    let first = run();
    assert!(first == run(), "two runs of impact on one index differ");
    let mcp = || fixture.mcp("codegraph_impact", json!({ "symbol": "hub" }));
    assert_eq!(mcp(), mcp());
}

/// An answer the budget did not cut carries no mark.
#[test]
fn an_impact_answer_under_the_budget_carries_no_truncation_mark() {
    let fixture = Fixture::call_sites();
    let answer = fixture.json("impact", "Logger.log");
    assert!(answer.get("truncated").is_none(), "{answer}");
    for definition in answer["definitions"].as_array().unwrap() {
        assert!(definition.get("truncated").is_none(), "{definition}");
    }
    let text = fixture.text("impact", "Logger.log");
    assert!(
        !String::from_utf8_lossy(&text.stderr).contains("truncated"),
        "{}",
        describe(&text)
    );
    let mcp = fixture.mcp("codegraph_impact", json!({ "symbol": "Logger.log" }));
    assert!(!mcp.contains("truncated"), "{mcp}");
}

/// The first line of an answer, which says how many symbols it affects and
/// whether it was cut.
fn header(answer: &str) -> &str {
    answer.lines().next().unwrap_or_default()
}

/// Same-file overloads are one definition whose walks merge into one
/// answer; `codegraph_impact` holds the merged answer to the symbol budget
/// too, though each walk alone stays under it (upstream `handleImpact`).
#[test]
fn codegraph_impact_holds_merged_same_file_overloads_to_the_symbol_budget() {
    let fixture = overload_hub_fixture();
    let mcp = fixture.mcp("codegraph_impact", json!({ "symbol": "hub" }));
    assert!(
        header(&mcp).contains(&format!("affects {IMPACT_MAX_NODES} symbols")),
        "{}",
        header(&mcp)
    );
    assert!(
        header(&mcp).contains("(truncated at safety limit)"),
        "{}",
        header(&mcp)
    );
}

/// The merged answer is held to the edge budget the same way: 502 symbols
/// fit, the 60,300 edges between them do not.
#[test]
fn codegraph_impact_holds_merged_same_file_overloads_to_the_edge_budget() {
    let fixture = dense_overload_fixture();
    let mcp = fixture.mcp("codegraph_impact", json!({ "symbol": "hub" }));
    let symbols = 2 + 2 * DENSE_MIDS + DENSE_TOPS;
    assert!(
        header(&mcp).contains(&format!("affects {symbols} symbols")),
        "{}",
        header(&mcp)
    );
    assert!(
        header(&mcp).contains("(truncated at safety limit)"),
        "{}",
        header(&mcp)
    );
}

/// The CLI merges the overloads' walks with no further cap, as colby's CLI
/// does: each walk stays under the budget, so nothing is marked cut.
#[test]
fn cli_impact_merges_same_file_overloads_without_a_further_cap() {
    let fixture = overload_hub_fixture();
    let answer = fixture.json("impact", "hub");
    let symbols = json!(2 * OVERLOAD_CALLERS as u64 + 2);
    assert_eq!(answer["definitions"].as_array().map(Vec::len), Some(1));
    assert_eq!(answer["nodeCount"], symbols, "nodeCount");
    assert_eq!(answer["definitions"][0]["nodeCount"], symbols);
    assert!(answer.get("truncated").is_none(), "overall truncated");
    assert!(
        answer["definitions"][0].get("truncated").is_none(),
        "definition truncated"
    );
}
