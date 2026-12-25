//! Golden-fixture conformance tests for the MCP server (Task 22, DR6).
//!
//! Each fixture in `reference/golden/mcp/*.json` is a `{request, response}` pair
//! captured LIVE from the upstream built server
//! (`upstream bin/codegraph.js serve --mcp`) against the indexed
//! mini corpus. We drive the Rust [`McpServer`] over an in-memory stdio pipe
//! with the SAME request frame and assert Tier-2 structural equality with
//! the upstream response (identical input schemas; equal output structure;
//! text-formatting/ordering diffs documented in `KNOWN_DIFFS.md`).

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use codegraph_mcp::{ExploreSettings, McpServer};
use serde_json::{Value, json};

#[path = "support/parity.rs"]
mod parity;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Serializes every test that is sensitive to the PROCESS-GLOBAL
/// `CODEGRAPH_MCP_TOOLS` env var (read in `schemas.rs`). cargo runs tests
/// multi-threaded in ONE process, so the allowlist test's `set_var` would
/// otherwise race the default-surface readers (which assert the 4-tool
/// surface) and intermittently observe the 2-tool allowlist instead. Every
/// such test acquires this SHARED lock for the env-set→read window.
static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Acquire [`ENV_LOCK`], recovering from poisoning so one failing test does not
/// cascade-poison the rest of the suite.
fn lock_env() -> MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("workspace root")
}

// Retry on Windows ERROR_SHARING_VIOLATION (raw OS error 32): a still-open SQLite
// handle or an AV scanner can briefly lock the destination. raw_os_error() == 32
// never occurs on Unix, so the first attempt always succeeds there (byte-identical).
fn copy_with_retry(src: &Path, dst: &Path) {
    for attempt in 0..10 {
        match fs::copy(src, dst) {
            Ok(_) => return,
            Err(err) if err.raw_os_error() == Some(32) && attempt < 9 => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(err) => panic!("copy {} -> {}: {err:?}", src.display(), dst.display()),
        }
    }
}

/// Owns a temp project dir and removes it on drop (workspace convention is
/// `std::env::temp_dir()` + a unique subdir; there is no `tempdir` crate).
struct TestProject {
    path: PathBuf,
}

impl Drop for TestProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

impl TestProject {
    fn path(&self) -> &Path {
        &self.path
    }
}

/// Materialize the indexed mini project on disk: the golden DB at
/// `<root>/.codegraph/codegraph.db` plus the fixture source files (so the
/// file-mode + explore source readers can read them, exactly like the live
/// capture).
fn setup_mini_project() -> TestProject {
    let root = workspace_root();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let base =
        std::env::temp_dir().join(format!("cg-mcp-test-{}-{nanos}-{seq}", std::process::id()));
    fs::create_dir_all(base.join(".codegraph")).unwrap();
    copy_with_retry(
        &root.join("reference/golden/mini/colby.db"),
        &base.join(".codegraph").join("codegraph.db"),
    );
    let paths = codegraph_core::IndexPaths::resolve(&base, None).unwrap();
    codegraph_store::test_support::finalize_current_test_fixture(&paths).unwrap();

    let fixtures = root.join("crates/codegraph-bench/fixtures/mini");
    for rel in ["src/app.ts", "src/math.ts", "tools/greeter.py"] {
        let dst = base.join(rel);
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        copy_with_retry(&fixtures.join(rel), &dst);
    }
    TestProject { path: base }
}

/// Run a single JSON-RPC request frame through the server and return its
/// response. The `projectPath` in the frame is rewritten to the temp project.
fn roundtrip(project: &Path, request: Value) -> Value {
    roundtrip_with(project, request, None)
}

/// [`roundtrip`] with the one-symbol explore answer off: a test that pins the
/// ranked answer (its blast radius, boundaries, ranking or windows) with a
/// query naming one symbol keeps it with this. A one-name query still reaches
/// the ranked answer when the name has more than three definitions, or none.
fn roundtrip_ranked(project: &Path, request: Value) -> Value {
    roundtrip_with(
        project,
        request,
        Some(ExploreSettings { one_symbol: false }),
    )
}

fn roundtrip_with(project: &Path, mut request: Value, explore: Option<ExploreSettings>) -> Value {
    if let Some(args) = request
        .get_mut("params")
        .and_then(|p| p.get_mut("arguments"))
        && let Some(obj) = args.as_object_mut()
        && obj.contains_key("projectPath")
    {
        obj.insert("projectPath".to_string(), json!(project.to_str().unwrap()));
    }
    let frame = serde_json::to_string(&request).unwrap();
    let input = format!("{frame}\n");
    let mut output = Vec::new();
    let mut server = McpServer::new(Some(project.to_path_buf()));
    if let Some(settings) = explore {
        server = server.with_explore_settings(settings);
    }
    server
        .run_until_adoption(Cursor::new(input.into_bytes()), &mut output)
        .expect("server run");
    let text = String::from_utf8(output).expect("utf8 output");
    let line = text.lines().next().expect("one response line");
    serde_json::from_str(line).expect("response json")
}

fn load_golden(name: &str) -> (Value, Value) {
    let path = workspace_root()
        .join("reference/golden/mcp")
        .join(format!("{name}.json"));
    let raw = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {name}: {e}"));
    let entry: Value = serde_json::from_str(&raw).expect("golden json");
    (entry["request"].clone(), entry["response"].clone())
}

/// Tier-2 structural equality on a tool-call `result`: the `content[0].type`
/// and the `isError` flag must match; the text body must have the SAME set of
/// lines (ordering of peer lines is a documented text-formatting diff). Each
/// `#### <file> — <symbols>` explore header normalizes its comma-separated
/// symbol list so a header's internal symbol order is treated as a documented
/// diff too (see KNOWN_DIFFS.md).
fn assert_tool_result_structural(golden: &Value, actual: &Value, ctx: &str) {
    let g = &golden["content"][0];
    let a = &actual["content"][0];
    assert_eq!(g["type"], a["type"], "{ctx}: content type mismatch");
    assert_eq!(
        golden.get("isError").cloned().unwrap_or(Value::Null),
        actual.get("isError").cloned().unwrap_or(Value::Null),
        "{ctx}: isError mismatch"
    );
    let gt = g["text"].as_str().unwrap_or("");
    let at = a["text"].as_str().unwrap_or("");
    let normalize = |t: &str| -> Vec<String> {
        let mut lines: Vec<String> = t
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| normalize_header_line(l.to_string()))
            .collect();
        lines.sort();
        lines
    };
    assert_eq!(
        normalize(gt),
        normalize(at),
        "{ctx}: text line-set differs\nGOLDEN:\n{gt}\n\nACTUAL:\n{at}"
    );
}

/// For an explore `#### <file> — sym1, sym2, …` header, sort the symbol list so
/// the header's internal symbol ordering is a documented text-formatting diff.
fn normalize_header_line(line: String) -> String {
    if let Some((head, syms)) = line.split_once(" — ")
        && head.starts_with("#### ")
    {
        let mut parts: Vec<&str> = syms.split(", ").collect();
        parts.sort_unstable();
        return format!("{head} — {}", parts.join(", "));
    }
    line
}

#[test]
fn initialize_matches_golden() {
    initialize_case("initialize");
}

/// An OpenCode client's `initialize` answer: the instructions name every tool
/// the way OpenCode lists them, byte for byte as the golden pins them.
#[test]
fn initialize_opencode_matches_golden() {
    initialize_case("initialize_opencode");
    let (req, golden_resp) = load_golden("initialize_opencode");
    assert_eq!(req["params"]["clientInfo"]["name"], json!("opencode"));
    let (_, plain) = load_golden("initialize");
    parity::assert_opencode_instructions(
        plain["result"]["instructions"].as_str().unwrap(),
        golden_resp["result"]["instructions"].as_str().unwrap(),
        "initialize_opencode.json",
    );
}

/// The hand-rolled server's answer to the request of the `initialize`-shaped
/// golden fixture `name`, against that fixture's response.
fn initialize_case(name: &str) {
    let project = setup_mini_project();
    let (req, golden_resp) = load_golden(name);
    let resp = roundtrip(project.path(), req);
    let g = &golden_resp["result"];
    let a = &resp["result"];
    assert_eq!(
        g["protocolVersion"], a["protocolVersion"],
        "protocolVersion"
    );
    assert_eq!(g["capabilities"], a["capabilities"], "capabilities");
    // serverInfo.name stays byte-stable; serverInfo.version is DYNAMIC — it must
    // equal the running crate version (`CARGO_PKG_VERSION`, see server.rs:29), so
    // a release-please bump never staleness-fails this golden. The golden's
    // `version` field is informational only and is not enforced here.
    assert_eq!(
        g["serverInfo"]["name"], a["serverInfo"]["name"],
        "serverInfo.name"
    );
    assert_eq!(
        a["serverInfo"]["version"],
        json!(env!("CARGO_PKG_VERSION")),
        "serverInfo.version must equal the running crate version"
    );
    // The title and the icon hosts may show in place of the name.
    parity::assert_server_brand(&a["serverInfo"], name);
    for field in ["title", "icons"] {
        assert_eq!(
            g["serverInfo"][field], a["serverInfo"][field],
            "serverInfo.{field} must equal the golden's"
        );
    }
    assert_eq!(
        g["instructions"], a["instructions"],
        "instructions must be byte-identical to the golden"
    );
}

#[test]
fn tools_list_matches_upstream_names_and_schemas() {
    let _env = lock_env();
    let project = setup_mini_project();
    let (req, golden_resp) = load_golden("tools_list");
    let resp = roundtrip(project.path(), req);
    let golden_tools = golden_resp["result"]["tools"].as_array().unwrap();
    let actual_tools = resp["result"]["tools"].as_array().unwrap();

    // the upstream v1.0.1 trims the default surface to 4 tools (f9fcc2cd:
    // DEFAULT_MCP_TOOLS = explore/node/search/callers). The other 4 stay
    // callable but unlisted; CODEGRAPH_MCP_TOOLS re-enables them.
    assert_eq!(actual_tools.len(), 4, "default surface is 4 tools");
    assert_eq!(golden_tools.len(), 4, "golden has 4 tools");

    let gnames: Vec<&str> = golden_tools
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    let anames: Vec<&str> = actual_tools
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(anames, gnames, "tool names + order match the golden");

    // Input schemas must be byte-identical (Tier-2 requires identical schemas).
    for (g, a) in golden_tools.iter().zip(actual_tools.iter()) {
        assert_eq!(
            g["inputSchema"], a["inputSchema"],
            "inputSchema for {} must match the golden",
            g["name"]
        );
        // readOnlyHint annotations (a79fa51) are part of the tool surface: the
        // golden fixture pins them so a divergence between source and fixture
        // fails here, keeping the annotations update load-bearing.
        assert_eq!(
            g["annotations"], a["annotations"],
            "annotations for {} must match the golden",
            g["name"]
        );
    }
}

#[test]
fn tools_list_exposed_with_required_project_path_when_workspace_not_indexed() {
    // Unindexed workspace (no .codegraph/codegraph.db) STILL serves the full
    // tool surface (#94 / colby #964, PR#966 — reverses c450fd95). Each tool's
    // inputSchema.required gains "projectPath" (#993, PR#1007) so a roots-less
    // client's agent supplies it per call instead of seeing 0 tools.
    let base = std::env::temp_dir().join(format!(
        "cg-mcp-noidx-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&base).unwrap();
    let resp = roundtrip(
        &base,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
    );
    let _ = fs::remove_dir_all(&base);
    let tools = resp["result"]["tools"]
        .as_array()
        .expect("tools is an array");
    assert_eq!(
        tools.len(),
        4,
        "unindexed workspace must still expose the 4-tool default surface"
    );
    for tool in tools {
        let required = tool["inputSchema"]["required"]
            .as_array()
            .unwrap_or_else(|| panic!("tool {} has a required array", tool["name"]));
        assert!(
            required.iter().any(|v| v == "projectPath"),
            "tool {} must mark projectPath required when unindexed",
            tool["name"]
        );
    }
}

#[test]
fn default_project_indexed_serves_full_tools_list_after_initialize() {
    // Regression for the `serve --mcp` (no --path) bug: the installer launches
    // the server with the agent's project root as cwd and no projectPath, so the
    // CLI must default the project to that indexed root. With a Some(indexed)
    // default_project, the initialize->tools/list handshake must expose 4 tools.
    let _env = lock_env();
    let project = index_fixture(&[(
        "src/app.ts",
        "export function greet(name: string): string {\n  return `hi ${name}`;\n}\n",
    )]);
    let frames = format!(
        "{}\n{}\n",
        serde_json::to_string(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}))
            .unwrap(),
        serde_json::to_string(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}))
            .unwrap(),
    );
    let mut output = Vec::new();
    let mut server = McpServer::new(Some(project.path().to_path_buf()));
    server
        .run_until_adoption(Cursor::new(frames.into_bytes()), &mut output)
        .expect("server run");
    let text = String::from_utf8(output).expect("utf8 output");
    let tools_line = text.lines().nth(1).expect("tools/list response line");
    let resp: Value = serde_json::from_str(tools_line).expect("response json");
    let tools = resp["result"]["tools"]
        .as_array()
        .expect("tools is an array");
    assert_eq!(
        tools.len(),
        4,
        "indexed default project must serve the 4-tool default surface"
    );
    for tool in tools {
        let has_pp = tool["inputSchema"]["required"]
            .as_array()
            .map(|r| r.iter().any(|v| v == "projectPath"))
            .unwrap_or(false);
        assert!(
            !has_pp,
            "indexed default keeps projectPath OPTIONAL for {} (byte-identical to golden)",
            tool["name"]
        );
    }
}

#[test]
fn default_project_unindexed_serves_tools_with_required_project_path() {
    // The non-bailing cwd default still starts the server for an unindexed root;
    // it now serves the full tool surface with projectPath marked required
    // (#94 / colby #964/#993 — reverses the golden-pinned c450fd95 empty list).
    let base = std::env::temp_dir().join(format!(
        "cg-mcp-default-noidx-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&base).unwrap();
    let mut output = Vec::new();
    let mut server = McpServer::new(Some(base.clone()));
    server
        .run_until_adoption(
            Cursor::new(
                format!(
                    "{}\n",
                    serde_json::to_string(
                        &json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}})
                    )
                    .unwrap()
                )
                .into_bytes(),
            ),
            &mut output,
        )
        .expect("server run");
    let _ = fs::remove_dir_all(&base);
    let text = String::from_utf8(output).expect("utf8 output");
    let line = text.lines().next().expect("one response line");
    let resp: Value = serde_json::from_str(line).expect("response json");
    let tools = resp["result"]["tools"]
        .as_array()
        .expect("tools is an array");
    assert_eq!(
        tools.len(),
        4,
        "unindexed default project must still expose the 4-tool default surface"
    );
    for tool in tools {
        let required = tool["inputSchema"]["required"]
            .as_array()
            .unwrap_or_else(|| panic!("tool {} has a required array", tool["name"]));
        assert!(
            required.iter().any(|v| v == "projectPath"),
            "tool {} must mark projectPath required when default project unindexed",
            tool["name"]
        );
    }
}

#[test]
fn no_default_project_exposes_tools_with_required_project_path() {
    // Issue #94 (通义灵码/Lingma): a roots-less client launches `serve --mcp`
    // with no `-p` and no default project ever resolves (McpServer::new(None)).
    // The always-expose forward-port (colby #964) means tools/list STILL lists
    // the 4-tool default surface; the projectPath-required forward-port (colby
    // #993) marks projectPath required in each schema so the agent supplies it.
    let _env = lock_env();
    let mut output = Vec::new();
    let mut server = McpServer::new(None);
    let frames = format!(
        "{}\n{}\n",
        serde_json::to_string(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}))
            .unwrap(),
        serde_json::to_string(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}))
            .unwrap(),
    );
    server
        .run_until_adoption(Cursor::new(frames.into_bytes()), &mut output)
        .expect("server run");
    let text = String::from_utf8(output).expect("utf8 output");
    let tools_line = text.lines().nth(1).expect("tools/list response line");
    let resp: Value = serde_json::from_str(tools_line).expect("response json");
    let tools = resp["result"]["tools"]
        .as_array()
        .expect("tools is an array");
    assert_eq!(
        tools.len(),
        4,
        "no-default project must still expose the 4-tool default surface (#94 / colby #964)"
    );
    for tool in tools {
        let required = tool["inputSchema"]["required"]
            .as_array()
            .unwrap_or_else(|| panic!("tool {} has a required array", tool["name"]));
        assert!(
            required.iter().any(|v| v == "projectPath"),
            "tool {} must mark projectPath required when no default project (#94 / colby #993)",
            tool["name"]
        );
    }
}

#[test]
fn zed_bare_serve_adopts_roots_and_resolves_tool_call() {
    // GIVEN a bare `serve --mcp` (no --path) launched from an UNINDEXED cwd —
    // the Zed case: the cwd-derived default is Some(cwd) but has no index.
    // WHEN the client advertises `capabilities.roots`, later reports an INDEXED
    // workspace via roots/list, then calls a tool with NO projectPath —
    // THEN the server adopts the indexed root and the tool call resolves against
    // it with a NON-EMPTY, non-error result.
    let _env = lock_env();
    let indexed = setup_mini_project();
    let unindexed_cwd = std::env::temp_dir().join(format!(
        "cg-mcp-zed-cwd-{}-{}",
        std::process::id(),
        TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&unindexed_cwd).unwrap();
    let _cwd_guard = TestProject {
        path: unindexed_cwd.clone(),
    };

    let mut server =
        McpServer::new_with_cwd(Some(unindexed_cwd.clone()), Some(unindexed_cwd.clone()));

    let init = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "capabilities": { "roots": { "listChanged": true } } }
    }))
    .unwrap();
    let mut init_out = Vec::new();
    server
        .run_until_adoption(Cursor::new(format!("{init}\n").into_bytes()), &mut init_out)
        .expect("initialize run");
    let init_lines: Vec<Value> = String::from_utf8(init_out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        init_lines.len(),
        2,
        "initialize must also request roots/list"
    );
    assert_eq!(init_lines[1]["method"], json!("roots/list"));

    let roots_response = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": "codegraph-roots-list-1",
        "result": { "roots": [
            { "uri": format!("file://{}", indexed.path().display()), "name": "proj" }
        ] }
    }))
    .unwrap();
    let mut roots_out = Vec::new();
    server
        .run_until_adoption(
            Cursor::new(format!("{roots_response}\n").into_bytes()),
            &mut roots_out,
        )
        .expect("roots/list response run");
    assert!(roots_out.is_empty(), "a JSON-RPC response yields no reply");
    assert_eq!(
        server.default_project(),
        Some(indexed.path()),
        "the indexed workspace root must be adopted as the default project"
    );

    let call = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": { "name": "codegraph_search", "arguments": { "query": "add" } }
    }))
    .unwrap();
    let mut call_out = Vec::new();
    server
        .run_until_adoption(Cursor::new(format!("{call}\n").into_bytes()), &mut call_out)
        .expect("tools/call run");
    let call_resp: Value =
        serde_json::from_str(String::from_utf8(call_out).unwrap().lines().next().unwrap()).unwrap();
    let text = call_resp["result"]["content"][0]["text"]
        .as_str()
        .expect("tool content text");
    assert_ne!(
        call_resp["result"]["isError"],
        json!(true),
        "adopted-root tool call must not error: {text}"
    );
    assert!(
        !text.contains("No indexed project resolved"),
        "must not fall through to the no-project error: {text}"
    );
    assert!(
        text.contains("add"),
        "search against the adopted indexed root must return results: {text}"
    );
}

#[test]
fn tools_list_honors_codegraph_mcp_tools_allowlist() {
    // CODEGRAPH_MCP_TOOLS replaces the default surface with exactly the named
    // tools — any of the 8 (tools.ts:711-740). Serialized via the shared
    // ENV_LOCK to avoid env-var races with the default-surface readers in the
    // same process.
    let _env = lock_env();

    let project = setup_mini_project();
    // SAFETY: single-threaded test section guarded by ENV_LOCK; remove_var runs
    // before any assertion that could panic, so a failed assert never leaks the
    // var to other tests.
    unsafe { std::env::set_var("CODEGRAPH_MCP_TOOLS", "impact,files") };
    let resp = roundtrip(
        project.path(),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
    );
    unsafe { std::env::remove_var("CODEGRAPH_MCP_TOOLS") };

    let names: Vec<&str> = resp["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec!["codegraph_impact", "codegraph_files"],
        "allowlist exposes exactly the named tools (in definition order)"
    );
}

/// `initialize` as a client named `client` sends it, at the golden's version.
fn initialize_as(client: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2024-11-05", "capabilities": {},
        "clientInfo": {"name": client, "version": "0"}}})
}

/// The hand-rolled server's `initialize` and `tools/list` results for a
/// session a client named `client` opens.
fn hand_rolled_handshake(project: &Path, client: &str) -> (Value, Value) {
    let frames: String = [
        initialize_as(client),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
    ]
    .iter()
    .map(|frame| format!("{frame}\n"))
    .collect();
    let mut output = Vec::new();
    McpServer::new(Some(project.to_path_buf()))
        .run_until_adoption(Cursor::new(frames.into_bytes()), &mut output)
        .expect("server run");
    let replies: Vec<Value> = String::from_utf8(output)
        .expect("utf8 output")
        .lines()
        .map(|line| serde_json::from_str(line).expect("response json"))
        .collect();
    let result_of = |id: i64| -> Value {
        replies
            .iter()
            .find(|reply| reply["id"] == json!(id))
            .unwrap_or_else(|| panic!("no reply to {id}: {replies:?}"))["result"]
            .clone()
    };
    (result_of(1), result_of(2))
}

/// OpenCode lists a direct MCP tool as `<server key>_<tool>`, so under the key
/// `codegraph install` writes its model sees `codegraph_codegraph_explore`. An
/// OpenCode client reads every tool name that way, in the instructions and in
/// the tool descriptions, with one sentence for another server key; each tool
/// keeps its name, and the rest of the text is the plain one.
#[test]
fn an_opencode_client_reads_the_tool_names_the_way_opencode_lists_them() {
    let _env = lock_env();
    let project = setup_mini_project();
    let plain_instructions = codegraph_mcp::initialize_result()["instructions"]
        .as_str()
        .expect("plain instructions")
        .to_string();
    let plain_tools = codegraph_mcp::schemas::visible_tool_definitions();
    for client in parity::OPENCODE_CLIENT_NAMES {
        let (initialize, tools) = hand_rolled_handshake(project.path(), client);
        let ctx = format!("hand-rolled server, clientInfo.name {client:?}");
        parity::assert_opencode_instructions(
            &plain_instructions,
            initialize["instructions"].as_str().expect("instructions"),
            &ctx,
        );
        parity::assert_opencode_tools(&plain_tools, &tools["tools"], &ctx);
    }
}

/// Every other client reads the golden handshake: the instructions byte for
/// byte, and the tools with their golden schemas and descriptions.
#[test]
fn other_clients_read_the_golden_handshake() {
    let _env = lock_env();
    let project = setup_mini_project();
    let (_, golden_initialize) = load_golden("initialize");
    let (_, golden_tools) = load_golden("tools_list");
    for client in parity::OTHER_CLIENT_NAMES {
        let (initialize, tools) = hand_rolled_handshake(project.path(), client);
        assert_eq!(
            initialize["instructions"], golden_initialize["result"]["instructions"],
            "{client}: instructions"
        );
        assert_eq!(
            tools["tools"],
            codegraph_mcp::schemas::visible_tool_definitions(),
            "{client}: tools"
        );
        for (golden, actual) in golden_tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .zip(tools["tools"].as_array().unwrap())
        {
            for field in ["name", "description", "inputSchema"] {
                assert_eq!(golden[field], actual[field], "{client}: {field}");
            }
        }
    }
}

#[test]
fn search_matches_golden() {
    run_tool_case("codegraph_search");
}

#[test]
fn callers_matches_golden() {
    run_tool_case("codegraph_callers");
}

#[test]
fn callees_matches_golden() {
    run_tool_case("codegraph_callees");
}

#[test]
fn impact_matches_golden() {
    run_tool_case("codegraph_impact");
}

#[test]
fn node_symbol_mode_matches_golden() {
    run_tool_case("codegraph_node");
}

#[test]
fn node_file_mode_matches_golden() {
    run_tool_case("codegraph_node_1");
}

#[test]
fn status_matches_golden() {
    // Status text differs only in `Database size` MB (the upstream checkpointed its
    // WAL; our copy carries a slightly larger on-disk file). Compare every line
    // EXCEPT the size line, which is a documented text-formatting diff. The two
    // version lines compare with their values made placeholders, and those values
    // are checked against the running crate and extraction version instead.
    let project = setup_mini_project();
    let (req, golden_resp) = load_golden("codegraph_status");
    let resp = roundtrip(project.path(), req);
    let golden_text = golden_resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let actual_text = resp["result"]["content"][0]["text"].as_str().unwrap();
    let strip_size = |t: &str| -> Vec<String> {
        t.lines()
            .filter(|l| !l.starts_with("**Database size:**"))
            .map(parity::normalize_status_versions)
            .collect()
    };
    let g = strip_size(golden_text);
    let a = strip_size(actual_text);
    assert_eq!(
        g, a,
        "status text (excluding DB size) must match the golden"
    );
    parity::assert_status_versions(golden_text, actual_text, "codegraph_status.json");
    assert!(
        resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("**Database size:**"),
        "status still renders a Database size line"
    );
}

/// Change the mini project's database through the store, holding the index
/// lease the way a writer does, and fold the write back into the database so
/// no `-wal`/`-shm` stays beside it.
fn write_store(project: &Path, write: impl FnOnce(&codegraph_store::Store)) {
    let paths = codegraph_core::IndexPaths::resolve(project, None).unwrap();
    let _lease = codegraph_store::IndexLease::acquire_exclusive_existing(
        &paths,
        std::time::Instant::now() + std::time::Duration::from_secs(10),
        || false,
    )
    .expect("hold the index lease");
    let store = codegraph_store::Store::open(&paths.current_db()).expect("open the database");
    write(&store);
    store.restore_default_pragmas().expect("checkpoint");
}

/// The mini project's `project_metadata` value for `key`, read the way a
/// reader opens the index.
fn stored_metadata(project: &Path, key: &str) -> Option<String> {
    let paths = codegraph_core::IndexPaths::resolve(project, None).unwrap();
    let store = codegraph_store::Store::open_for_read(
        &paths,
        std::time::Instant::now() + std::time::Duration::from_secs(10),
        || false,
    )
    .expect("open the index for a read");
    store.get_project_metadata(key).expect("read metadata")
}

fn status_text(project: &Path) -> String {
    let (req, _) = load_golden("codegraph_status");
    let resp = roundtrip(project, req);
    assert_ne!(resp["result"]["isError"], json!(true), "{resp}");
    resp["result"]["content"][0]["text"]
        .as_str()
        .expect("status text")
        .to_string()
}

/// The status lines from `**Backend:**` on, up to and including
/// `**Journal mode:**`.
fn backend_to_journal(text: &str) -> Vec<String> {
    text.lines()
        .skip_while(|line| !line.starts_with("**Backend:**"))
        .skip(1)
        .take_while(|line| !line.starts_with("**Journal mode:**"))
        .map(str::to_string)
        .collect()
}

/// A file the index could not read is stored as indexing records one: the
/// size no file has, no nodes, and the one `read failed: <kind>` error. The
/// row is written through the store, so no platform's permissions are needed.
#[test]
fn status_counts_a_file_the_index_could_not_read() {
    let project = setup_mini_project();
    write_store(project.path(), |store| {
        let unread = codegraph_extract::engine::read_failure_result(
            codegraph_core::source_file::ReadFailure {
                kind: std::io::ErrorKind::PermissionDenied,
                raw_os_error: None,
            },
        );
        store
            .upsert_file(&codegraph_core::types::FileRecord {
                path: "src/locked.ts".to_string(),
                content_hash: String::new(),
                language: codegraph_core::types::Language::TypeScript,
                size: codegraph_core::source_file::UNREADABLE_SIZE,
                modified_at: codegraph_core::source_file::UNREADABLE_MODIFIED_AT,
                indexed_at: 1,
                node_count: 0,
                errors: unread.errors,
                generated: false,
            })
            .expect("store the unreadable file's row");
    });

    let text = status_text(project.path());
    assert!(
        text.lines().any(|line| line
            .contains("1 file could not be read, so its symbols are missing: src/locked.ts")),
        "{text}"
    );
}

/// The Lua rows [`status_names_no_language_whose_only_file_it_could_not_read`]
/// and [`status_names_a_language_whose_readable_file_yielded_no_symbol`] store:
/// one the index could not read, and, with `with_an_empty_one`, one it read
/// that yielded only its file node.
fn store_lua_rows(store: &codegraph_store::Store, with_an_empty_one: bool) {
    let unread =
        codegraph_extract::engine::read_failure_result(codegraph_core::source_file::ReadFailure {
            kind: std::io::ErrorKind::PermissionDenied,
            raw_os_error: None,
        });
    let locked = codegraph_core::types::FileRecord {
        path: "tools/locked.lua".to_string(),
        content_hash: String::new(),
        language: codegraph_core::types::Language::Lua,
        size: codegraph_core::source_file::UNREADABLE_SIZE,
        modified_at: codegraph_core::source_file::UNREADABLE_MODIFIED_AT,
        indexed_at: 1,
        node_count: 0,
        errors: unread.errors,
        generated: false,
    };
    store
        .upsert_file(&locked)
        .expect("store the unreadable file's row");
    if with_an_empty_one {
        store
            .upsert_file(&codegraph_core::types::FileRecord {
                path: "tools/x.lua".to_string(),
                content_hash: "0".repeat(64),
                size: 38,
                modified_at: 1,
                node_count: 1,
                errors: Vec::new(),
                ..locked
            })
            .expect("store the empty file's row");
    }
}

/// A language whose only file the index could not read is not one that yielded
/// no symbols; its row still counts the file.
#[test]
fn status_names_no_language_whose_only_file_it_could_not_read() {
    let project = setup_mini_project();
    write_store(project.path(), |store| store_lua_rows(store, false));

    let text = status_text(project.path());
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.contains(&"- lua: 1 (0 with symbols)"), "{text}");
    assert!(
        !lines
            .iter()
            .any(|line| line.starts_with("**No symbols from:**")),
        "{text}"
    );
    assert!(
        text.contains("1 file could not be read, so its symbols are missing: tools/locked.lua"),
        "{text}"
    );
}

/// A file of the same language the index read, and which yielded no symbol,
/// still names the language.
#[test]
fn status_names_a_language_whose_readable_file_yielded_no_symbol() {
    let project = setup_mini_project();
    write_store(project.path(), |store| store_lua_rows(store, true));

    let text = status_text(project.path());
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.contains(&"- lua: 2 (0 with symbols)"), "{text}");
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("**No symbols from:** lua —")),
        "{text}"
    );
}

/// Between the backend and the journal mode, status names the CodeGraph and
/// extraction version that built the index, the ones running, and whether a
/// re-index is recommended: upstream `handleStatus`'s three lines.
#[test]
fn status_names_the_version_that_built_the_index_and_the_one_running() {
    let project = setup_mini_project();
    let built_with = stored_metadata(project.path(), "indexed_with_version")
        .expect("the mini index records the version that built it");
    let ev = codegraph_store::CURRENT_EXTRACTION_VERSION;

    let text = status_text(project.path());
    assert_eq!(
        backend_to_journal(&text),
        [
            format!("**Index built with:** CodeGraph v{built_with} (extraction {ev})"),
            format!(
                "**Running CodeGraph:** v{} (extraction {ev})",
                env!("CARGO_PKG_VERSION")
            ),
            "**Re-index recommended:** no".to_string(),
        ],
        "{text}"
    );
}

#[test]
fn status_names_an_index_whose_builder_did_not_record_its_version() {
    let project = setup_mini_project();
    write_store(project.path(), |store| {
        store
            .delete_project_metadata("indexed_with_version")
            .expect("drop the recorded version");
    });
    let ev = codegraph_store::CURRENT_EXTRACTION_VERSION;

    let text = status_text(project.path());
    assert_eq!(
        backend_to_journal(&text).first().map(String::as_str),
        Some(
            format!("**Index built with:** an earlier CodeGraph version (extraction {ev})")
                .as_str()
        ),
        "{text}"
    );
}

#[test]
fn files_tree_matches_golden() {
    run_tool_case("codegraph_files");
}

#[test]
fn files_flat_matches_golden() {
    run_tool_case("codegraph_files_1");
}

#[test]
fn files_grouped_matches_golden() {
    run_tool_case("codegraph_files_2");
}

#[test]
fn explore_matches_golden_structural() {
    let project = setup_mini_project();
    let (req, golden_resp) = load_golden("codegraph_explore");
    let resp = roundtrip(project.path(), req);
    let gt = golden_resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let at = resp["result"]["content"][0]["text"].as_str().unwrap();

    // Compare the line-SET (peer ordering + header symbol order are documented
    // diffs). Everything else — the summary, the section headers, the
    // blast-radius entries, and every verbatim source line — must match.
    let normalize = |t: &str| -> Vec<String> {
        let mut lines: Vec<String> = t
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| normalize_header_line(l.to_string()))
            .collect();
        lines.sort();
        lines
    };
    assert_eq!(
        normalize(gt),
        normalize(at),
        "explore text must match the golden\nGOLDEN:\n{gt}\n\nACTUAL:\n{at}"
    );

    // The verbatim source section must be byte-identical (modulo file-header
    // symbol order): assert each numbered source line appears identically.
    for src_line in gt.lines().filter(|l| l.contains('\t')) {
        assert!(
            at.contains(src_line),
            "explore source line missing from Rust output: {src_line:?}"
        );
    }
}

/// A query that names one symbol gets that symbol's own answer (upstream
/// #3407): `add`'s definition, then every line that depends on it with the
/// symbol it sits in and the line's text. Rust's own output, so the whole
/// text is compared.
#[test]
fn explore_one_symbol_matches_golden() {
    let project = setup_mini_project();
    let (req, golden_resp) = load_golden("codegraph_explore_one_symbol");
    let resp = roundtrip(project.path(), req);
    assert_eq!(resp, golden_resp);
}

/// The same query with the one-symbol answer off is the ranked answer, by the
/// settings the server was given, not the environment.
#[test]
fn explore_one_symbol_answer_follows_the_servers_settings() {
    let project = setup_mini_project();
    let (req, golden_resp) = load_golden("codegraph_explore_one_symbol");
    let one_symbol = golden_resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let resp = roundtrip_ranked(project.path(), req);
    let ranked = resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(ranked.starts_with("## Exploration: add\n"), "{ranked}");
    assert!(!ranked.contains("— defined at"), "{ranked}");
    assert_ne!(ranked, one_symbol);
}

fn run_tool_case(name: &str) {
    let project = setup_mini_project();
    let (req, golden_resp) = load_golden(name);
    let resp = roundtrip(project.path(), req);
    assert_tool_result_structural(&golden_resp["result"], &resp["result"], name);
}

#[test]
fn unknown_tool_returns_jsonrpc_error_not_crash() {
    let project = setup_mini_project();
    let (req, golden_resp) = load_golden("error_unknown_tool");
    let resp = roundtrip(project.path(), req);
    // the upstream: JSON-RPC error -32602 "Unknown tool: <name>" (session.ts:217-225).
    assert_eq!(
        resp["error"]["code"], golden_resp["error"]["code"],
        "unknown tool error code must be -32602"
    );
    assert_eq!(resp["error"]["code"], json!(-32602));
    assert_eq!(
        resp["error"]["message"], golden_resp["error"]["message"],
        "unknown tool error message must match the golden"
    );
    assert!(resp["result"].is_null(), "no result on a JSON-RPC error");
}

#[test]
fn missing_required_arg_returns_tool_iserror() {
    let project = setup_mini_project();
    let (req, golden_resp) = load_golden("error_missing_arg");
    let resp = roundtrip(project.path(), req);
    // the upstream: a missing required arg is a TOOL error (isError:true content),
    // not a JSON-RPC protocol error.
    assert_eq!(resp["result"]["isError"], json!(true));
    assert_eq!(
        resp["result"]["content"][0]["text"], golden_resp["result"]["content"][0]["text"],
        "missing-arg error text must match the golden"
    );
}

/// A tool whose handler panics answers that call with the rmcp handler's
/// error (`tests/rmcp_l3.rs`), and the same hand-rolled server then answers
/// the next call as usual. `__panic__` is the `test-hooks` seam.
#[test]
fn hand_rolled_server_answers_a_panicking_tool_with_an_error_and_serves_on() {
    let project = setup_mini_project();
    let call = |id: u64, name: &str| {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": {} }
        })
    };
    let input = format!(
        "{}\n{}\n",
        call(1, "__panic__"),
        call(2, "codegraph_status")
    );
    let mut output = Vec::new();
    let mut server = McpServer::new(Some(project.path().to_path_buf()));
    server
        .run_until_adoption(Cursor::new(input.into_bytes()), &mut output)
        .expect("server run");
    let text = String::from_utf8(output).expect("utf8 output");
    let responses: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("response json"))
        .collect();
    assert_eq!(responses.len(), 2, "one answer per call:\n{text}");
    assert_eq!(responses[0]["id"], json!(1));
    assert_eq!(responses[0]["result"]["isError"], json!(true), "{text}");
    assert_eq!(
        responses[0]["result"]["content"][0]["text"],
        json!("Error: tool handler panicked")
    );
    assert_eq!(responses[1]["id"], json!(2));
    assert_ne!(responses[1]["result"]["isError"], json!(true), "{text}");
    let status = responses[1]["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(status.starts_with("## CodeGraph Status"), "{status}");
}

/// Build a minimal indexed project at `<root>/.codegraph/codegraph.db` from
/// in-test source files. Mirrors the CLI index order (`main.rs:683`): ALL nodes
/// upsert before ANY edge, files last. Enough to drive explore; no resolution.
fn index_fixture(files: &[(&str, &str)]) -> TestProject {
    use codegraph_core::node_id::hash_content;
    use codegraph_core::types::FileRecord;
    use codegraph_extract::engine::{detect_language, extract_file};
    use codegraph_store::Store;

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let base =
        std::env::temp_dir().join(format!("cg-mcp-dyn-{}-{nanos}-{seq}", std::process::id()));
    for (rel, src) in files {
        let dst = base.join(rel);
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        fs::write(&dst, src).unwrap();
    }
    let mut store = Store::open(&base.join(".codegraph").join("codegraph.db")).unwrap();
    let mut all_edges = Vec::new();
    for (rel, src) in files {
        let metadata = fs::metadata(base.join(rel)).unwrap();
        let modified_at = metadata
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let result = extract_file(&base, rel).unwrap();
        store.upsert_nodes(&result.nodes).unwrap();
        all_edges.extend(result.edges);
        store
            .upsert_file(&FileRecord {
                path: (*rel).to_string(),
                content_hash: hash_content(src),
                language: detect_language(rel),
                size: metadata.len() as i64,
                modified_at,
                indexed_at: 0,
                node_count: result.nodes.len() as i64,
                errors: Vec::new(),
                generated: false,
            })
            .unwrap();
    }
    store.insert_edges(&all_edges).unwrap();
    drop(store);
    let paths = codegraph_core::IndexPaths::resolve(&base, None).unwrap();
    codegraph_store::test_support::finalize_current_test_fixture(&paths).unwrap();
    TestProject { path: base }
}

/// Regression: a fixture with a runtime-dispatch site surfaces the
/// "Dynamic boundaries" section in `codegraph_explore` with the upstream's exact
/// label and snippet (`tools.ts:1744`, `dynamic-boundaries.ts`). The mini
/// corpus has no dispatch sites, so this is the only fixture that exercises it.
#[test]
fn explore_surfaces_dynamic_boundary_section() {
    let project = index_fixture(&[(
        "src/dispatch.ts",
        "export function dispatch(action: { type: string }) {\n  return handlers['save'](action);\n}\n",
    )]);
    let resp = roundtrip_ranked(
        project.path(),
        json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": {
                "name": "codegraph_explore",
                "arguments": { "query": "dispatch", "projectPath": "/placeholder" }
            }
        }),
    );
    let text = resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("## Dynamic boundaries (the static path ends at runtime dispatch)"),
        "explore output missing Dynamic boundaries header:\n{text}"
    );
    assert!(
        text.contains(
            "- `dispatch` (src/dispatch.ts:2) — computed member call: `return handlers['save'](action);`"
        ),
        "explore output missing the boundary note with the golden label/snippet:\n{text}"
    );
    assert!(
        text.contains("> These sites choose their call target at runtime"),
        "explore output missing the boundary footer:\n{text}"
    );
}

/// Upstream #3018: `codegraph_search` shows a `path:` match at limit 1
/// instead of "No results found" when more than one symbol outside the filter
/// ranks ahead of it, and still answers "No results found" when nothing
/// passes the filter.
#[test]
fn search_path_filter_finds_its_match_at_limit_one() {
    let mut noise: Vec<String> = (0..120)
        .map(|i| format!("export function authenticate{i}(): number {{ return {i}; }}"))
        .collect();
    noise.push("export function authenticate(): void {}".to_string());
    let noise = noise.join("\n") + "\n";
    let project = index_fixture(&[
        ("aaa/noise.ts", noise.as_str()),
        (
            "product/handler.ts",
            "export function authenticateUserHandler(): void {}\nexport function zzNeedleHandler(): void {}\n",
        ),
    ]);
    let search = |query: &str| {
        let resp = roundtrip(
            project.path(),
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "codegraph_search",
                    "arguments": { "query": query, "limit": 1, "projectPath": "/placeholder" }
                }
            }),
        );
        assert_ne!(resp["result"]["isError"], json!(true), "{resp}");
        resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let found = search("authenticate path:product/");
    assert!(found.contains("authenticateUserHandler"), "{found}");
    let absent = search("authenticate path:absent/");
    assert!(absent.contains("No results found"), "{absent}");
}

/// Write `files` under a fresh temp project and return its root.
fn write_fixture_tree(files: &[(&str, &str)]) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let base =
        std::env::temp_dir().join(format!("cg-mcp-res-{}-{nanos}-{seq}", std::process::id()));
    for (rel, src) in files {
        let dst = base.join(rel);
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        fs::write(&dst, src).unwrap();
    }
    base
}

/// [`index_fixture`] plus the resolver, so a call into another file has its
/// edge.
fn index_resolved_fixture(files: &[(&str, &str)]) -> TestProject {
    let project = TestProject {
        path: write_fixture_tree(files),
    };
    let rels: Vec<&str> = files.iter().map(|(rel, _)| *rel).collect();
    index_resolved_tree(project.path(), &rels);
    project
}

/// Index the files `rels` names under `base`, as they are on disk, and resolve
/// the references between them. A file without a language is left out.
fn index_resolved_tree(base: &Path, rels: &[&str]) {
    use codegraph_core::node_id::hash_content;
    use codegraph_core::types::{FileRecord, Language};
    use codegraph_extract::engine::{detect_language, extract_file};
    use codegraph_resolve::{ReferenceResolver, StoreResolutionContext};
    use codegraph_store::Store;

    let mut store = Store::open(&base.join(".codegraph").join("codegraph.db")).unwrap();
    let mut indexed = Vec::new();
    for rel in rels {
        if detect_language(rel) == Language::Unknown {
            continue;
        }
        let source = fs::read_to_string(base.join(rel)).unwrap();
        let metadata = fs::metadata(base.join(rel)).unwrap();
        let modified_at = metadata
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let result = extract_file(base, rel).unwrap();
        store
            .upsert_file(&FileRecord {
                path: (*rel).to_string(),
                content_hash: hash_content(&source),
                language: detect_language(rel),
                size: metadata.len() as i64,
                modified_at,
                indexed_at: 0,
                node_count: result.nodes.len() as i64,
                errors: Vec::new(),
                generated: false,
            })
            .unwrap();
        store.upsert_nodes(&result.nodes).unwrap();
        store.insert_edges(&result.edges).unwrap();
        store
            .insert_unresolved_refs(&result.unresolved_references)
            .unwrap();
        indexed.push((*rel).to_string());
    }
    let mut resolver = ReferenceResolver::new(base.to_string_lossy().to_string());
    resolver.initialize(&StoreResolutionContext::new(&store, base.to_string_lossy()));
    resolver
        .extract_and_persist_frameworks(&mut store, &indexed)
        .unwrap();
    resolver.run_post_extract(&mut store).unwrap();
    resolver.resolve_and_persist(&mut store).unwrap();
    drop(store);
    let paths = codegraph_core::IndexPaths::resolve(base, None).unwrap();
    codegraph_store::test_support::finalize_current_test_fixture(&paths).unwrap();
}

/// The blast-radius entry `explore` prints for `name`, or `""`.
fn blast_radius_line(text: &str, name: &str) -> String {
    let lead = format!("- `{name}`");
    text.lines()
        .find(|line| line.starts_with(&lead))
        .unwrap_or_default()
        .to_string()
}

const RUST_UNIT_TESTS_CARGO: &str =
    "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

const RUST_UNIT_TESTS_STORE: &str = concat!(
    "pub fn create_note() -> u32 { 1 }\n",
    "pub fn inline_target() -> u32 { 2 }\n",
    "pub fn prod_only_target() -> u32 { 3 }\n",
    "pub fn not_test_target() -> u32 { 4 }\n",
    "\n",
    "#[cfg(test)]\n",
    "mod tests;\n",
    "\n",
    "#[cfg(test)]\n",
    "mod inline_tests {\n",
    "    use super::*;\n",
    "    #[test]\n",
    "    fn checks_inline() { let n = inline_target(); assert_eq!(n, 2); }\n",
    "}\n",
    "\n",
    "#[cfg(not(test))]\n",
    "mod real {\n",
    "    use super::*;\n",
    "    pub fn uses_not_test() -> u32 { not_test_target() }\n",
    "}\n",
);

const RUST_UNIT_TESTS_STORE_TESTS: &str = concat!(
    "use super::*;\n",
    "#[test]\n",
    "fn checks_create_note() { let n = create_note(); assert_eq!(n, 1); }\n",
);

const RUST_UNIT_TESTS_API: &str = concat!(
    "use crate::store::{create_note, prod_only_target};\n",
    "pub fn handler() -> u32 { create_note() + prod_only_target() }\n",
);

/// Upstream `explore-blast-radius.test.ts`'s Rust project (#3265): a store
/// with an out-of-line `#[cfg(test)] mod tests;`, an inline
/// `#[cfg(test)] mod inline_tests`, a `#[cfg(not(test))] mod real`, and an
/// API module calling into it.
fn index_rust_unit_tests_fixture() -> TestProject {
    index_resolved_fixture(&[
        ("Cargo.toml", RUST_UNIT_TESTS_CARGO),
        ("src/lib.rs", "pub mod store;\npub mod api;\n"),
        ("src/store.rs", RUST_UNIT_TESTS_STORE),
        ("src/store/tests.rs", RUST_UNIT_TESTS_STORE_TESTS),
        ("src/api.rs", RUST_UNIT_TESTS_API),
    ])
}

/// Upstream #3265: a `tests.rs` that the parent's `#[cfg(test)] mod tests;`
/// loads is a test file in the blast radius, though its path is no test path.
#[test]
fn explore_blast_radius_counts_a_cfg_test_module_file_as_a_test() {
    let project = index_rust_unit_tests_fixture();
    let text = explore_text_ranked(project.path(), "create_note");
    let line = blast_radius_line(&text, "create_note");
    assert!(line.contains("in `src/api.rs`"), "{line}\n{text}");
    assert!(
        line.contains("tests: `src/store/tests.rs`"),
        "the #[cfg(test)] mod tests; file must read as a test: {line}\n{text}"
    );
}

/// Upstream #3265: a caller inside an inline `#[cfg(test)]` module is a test.
/// Callers are judged one by one, so the file counts as a test file while the
/// production code beside the module stays production code.
#[test]
fn explore_blast_radius_counts_an_inline_cfg_test_caller_as_a_test() {
    let project = index_rust_unit_tests_fixture();
    let text = explore_text_ranked(project.path(), "inline_target");
    let line = blast_radius_line(&text, "inline_target");
    assert!(
        line.contains("tests: `src/store.rs`"),
        "a caller inside #[cfg(test)] mod inline_tests must read as a test: {line}\n{text}"
    );
    assert!(!line.contains("no tests found"), "{line}");
}

/// Upstream #3265's negatives: a production caller and a caller inside a
/// `#[cfg(not(test))]` module are no tests.
#[test]
fn explore_blast_radius_keeps_production_and_cfg_not_test_callers_out_of_the_tests() {
    let project = index_rust_unit_tests_fixture();
    let prod = blast_radius_line(
        &explore_text_ranked(project.path(), "prod_only_target"),
        "prod_only_target",
    );
    assert!(prod.contains("in `src/api.rs`"), "{prod}");
    assert!(!prod.contains("tests:"), "{prod}");
    let not_test = blast_radius_line(
        &explore_text_ranked(project.path(), "not_test_target"),
        "not_test_target",
    );
    assert!(not_test.contains("in `src/store.rs`"), "{not_test}");
    assert!(!not_test.contains("tests:"), "{not_test}");
}

/// Upstream #3343: a Rust file named like no identifier is no module a parent
/// declares. Explore still answers, and the `tests.rs` beside it is a test.
/// A query naming one symbol gets its callers and its test sites apart
/// (upstream #3407); the ranked answer's blast radius, which a one-name query
/// still reaches when the name has several definitions, reads them the same
/// way.
#[test]
fn explore_blast_radius_reads_past_a_rust_file_named_like_no_identifier() {
    let project = index_resolved_fixture(&[
        ("Cargo.toml", RUST_UNIT_TESTS_CARGO),
        ("src/lib.rs", "pub mod store;\n"),
        (
            "src/store.rs",
            "pub fn create_note() -> u32 { 1 }\n\n#[cfg(test)]\nmod tests;\n",
        ),
        ("src/store/tests.rs", RUST_UNIT_TESTS_STORE_TESTS),
        (
            "src/store/odd(name.rs",
            "use crate::store::create_note;\npub fn odd_caller() -> u32 { create_note() }\n",
        ),
    ]);
    let answer = explore_text(project.path(), "create_note");
    assert!(
        answer
            .contains("**Called by** (1 site, 1 file)\n- `odd_caller` — `src/store/odd(name.rs:2`"),
        "{answer}"
    );
    assert!(
        answer.contains(
            "**In tests** (1 site, 1 file)\n- `src/store/tests.rs`: `checks_create_note` (3)"
        ),
        "{answer}"
    );
    let text = explore_text_ranked(project.path(), "create_note");
    let line = blast_radius_line(&text, "create_note");
    assert!(line.contains("`src/store/odd(name.rs`"), "{line}\n{text}");
    assert!(
        line.contains("tests: `src/store/tests.rs`"),
        "{line}\n{text}"
    );
}

/// Upstream #3265 in the indirect-test note: a caller two hops up inside a
/// `#[cfg(test)]` module file is the test the note reports.
#[test]
fn explore_indirect_test_note_counts_a_cfg_test_caller_two_hops_up() {
    let project = index_resolved_fixture(&[
        ("Cargo.toml", RUST_UNIT_TESTS_CARGO),
        ("src/lib.rs", "pub mod store;\npub mod api;\n"),
        (
            "src/store.rs",
            "pub fn deep_target() -> u32 { 5 }\n\n#[cfg(test)]\nmod tests;\n",
        ),
        (
            "src/api.rs",
            "use crate::store::deep_target;\npub fn wrapper() -> u32 { deep_target() }\n",
        ),
        (
            "src/store/tests.rs",
            "use crate::api::wrapper;\n#[test]\nfn checks_wrapper() { assert_eq!(wrapper(), 5); }\n",
        ),
    ]);
    let text = explore_text_ranked(project.path(), "deep_target");
    let line = blast_radius_line(&text, "deep_target");
    assert!(line.contains("in `src/api.rs`"), "{line}\n{text}");
    assert!(
        line.contains("; tested via callers: `src/store/tests.rs`"),
        "{line}\n{text}"
    );
}

/// The blast radius's tests are the engine's wide reading: a caller in a
/// project's examples counts as a test, as upstream's does.
#[test]
fn explore_blast_radius_counts_an_example_caller_as_a_test() {
    let project = index_resolved_fixture(&[
        (
            "src/util.ts",
            "export function formatDate(d: number): string { return String(d); }\n",
        ),
        (
            "src/app.ts",
            "import { formatDate } from './util';\nexport function render(): string { return formatDate(1); }\n",
        ),
        (
            "examples/basic/index.ts",
            "import { formatDate } from '../../src/util';\nexport function demo(): string { return formatDate(2); }\n",
        ),
    ]);
    let text = explore_text_ranked(project.path(), "formatDate");
    let line = blast_radius_line(&text, "formatDate");
    assert!(line.contains("in `src/app.ts`"), "{line}\n{text}");
    assert!(
        line.contains("tests: `examples/basic/index.ts`"),
        "{line}\n{text}"
    );
}

/// Pins the current state, not a goal. The engine's wide predicate has no
/// rule for a repo-root `__tests__/` folder or for a `.test.` name with two
/// extensions (`util.test.d.ts`), nor had upstream's `isTestPath` at
/// `5da4a41d`, so a function in either file is a production caller. The
/// narrow predicate the blast radius used earlier read both files as tests.
/// Each file's own node, which imports the target, still counts as a test, by
/// the `__tests__` or `test` segment of its qualified name. A change to
/// `is_test_path` updates this test.
#[test]
fn explore_blast_radius_reads_a_root_tests_folder_and_a_two_extension_test_name_as_production() {
    let project = index_resolved_fixture(&[
        (
            "src/util.ts",
            "export function formatDate(d: number): string { return String(d); }\n",
        ),
        (
            "src/app.ts",
            "import { formatDate } from './util';\nexport function render(): string { return formatDate(1); }\n",
        ),
        (
            "__tests__/helpers.ts",
            "import { formatDate } from '../src/util';\nexport function check(): string { return formatDate(2); }\n",
        ),
        (
            "src/util.test.d.ts",
            "import { formatDate } from './util';\nexport function probe(): string { return formatDate(3); }\n",
        ),
    ]);
    let text = explore_text_ranked(project.path(), "formatDate");
    let line = blast_radius_line(&text, "formatDate");
    let (callers, tests) = line.split_once("; tests: ").unwrap_or((&line, ""));
    for file in [
        "`src/app.ts`",
        "`__tests__/helpers.ts`",
        "`src/util.test.d.ts`",
    ] {
        assert!(callers.contains(file), "{file} as a caller: {line}\n{text}");
    }
    for file in ["`__tests__/helpers.ts`", "`src/util.test.d.ts`"] {
        assert!(tests.contains(file), "{file} as a test: {line}\n{text}");
    }
}

/// Guard: a caller file edited since the last sync is judged by its path
/// alone, and so is a file whose parent module file was edited: neither
/// drifted source is read for its `#[cfg(test)]` modules.
#[test]
fn explore_blast_radius_judges_a_drifted_caller_file_by_its_path() {
    let project = index_rust_unit_tests_fixture();
    let store = project.path().join("src/store.rs");
    fs::write(&store, format!("{RUST_UNIT_TESTS_STORE}// edited\n")).unwrap();
    let inline = blast_radius_line(
        &explore_text(project.path(), "inline_target"),
        "inline_target",
    );
    assert!(inline.contains("in `src/store.rs`"), "{inline}");
    assert!(!inline.contains("tests:"), "{inline}");
    let create = blast_radius_line(&explore_text(project.path(), "create_note"), "create_note");
    assert!(create.contains("`src/store/tests.rs`"), "{create}");
    assert!(!create.contains("tests:"), "{create}");
}

/// Guard: a parent module file that links outside the project is not read,
/// though its record matches what the link leads to, so the file it declares
/// under `#[cfg(test)]` stays a production caller.
#[cfg(unix)]
#[test]
fn explore_blast_radius_does_not_read_a_parent_module_outside_the_project() {
    struct Outside(PathBuf);
    impl Drop for Outside {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let project = TestProject {
        path: write_fixture_tree(&[
            ("Cargo.toml", RUST_UNIT_TESTS_CARGO),
            ("src/lib.rs", "pub mod store;\npub mod api;\n"),
            ("src/store/tests.rs", RUST_UNIT_TESTS_STORE_TESTS),
            ("src/api.rs", RUST_UNIT_TESTS_API),
        ]),
    };
    let outside = Outside(project.path().with_extension("outside"));
    fs::create_dir_all(&outside.0).unwrap();
    let target = outside.0.join("store.rs");
    fs::write(&target, RUST_UNIT_TESTS_STORE).unwrap();
    std::os::unix::fs::symlink(&target, project.path().join("src/store.rs")).unwrap();
    index_resolved_tree(
        project.path(),
        &[
            "src/lib.rs",
            "src/store.rs",
            "src/store/tests.rs",
            "src/api.rs",
        ],
    );
    let line = blast_radius_line(&explore_text(project.path(), "create_note"), "create_note");
    assert!(line.contains("`src/store/tests.rs`"), "{line}");
    assert!(!line.contains("tests:"), "{line}");
}

#[test]
fn check_tool_reports_no_cycles_on_acyclic_mini_corpus() {
    let project = setup_mini_project();
    let resp = roundtrip(
        project.path(),
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "codegraph_check",
                "arguments": { "projectPath": "/placeholder" }
            }
        }),
    );
    let text = resp["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        text, "No circular dependencies found",
        "acyclic mini corpus must report no cycles (no false positive)"
    );
    assert_ne!(
        resp["result"]["isError"],
        json!(true),
        "check tool must not error on a valid project"
    );
}

/// 2,400 files: 40 directories of 60, one exported function each. The
/// default `codegraph_files` answer, the tree, runs past the 45,000-byte
/// answer cap, and byte 44,976, where an answer is cut to leave room for the
/// closing note, falls inside a box-drawing `├` (with `module_dir_` for the
/// directories' names it fell between two characters).
fn index_wide_tree_fixture() -> TestProject {
    let files: Vec<(String, String)> = (1..=40)
        .flat_map(|dir| {
            (1..=60).map(move |file| {
                (
                    format!("src/mod_dir_{dir}/file_number_{file}.ts"),
                    format!(
                        "export function handler_{dir}_{file}(): number {{\n  return {file};\n}}\n"
                    ),
                )
            })
        })
        .collect();
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, src)| (path.as_str(), src.as_str()))
        .collect();
    index_fixture(&files)
}

fn default_files_request() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 81,
        "method": "tools/call",
        "params": {
            "name": "codegraph_files",
            "arguments": { "projectPath": "/placeholder" }
        }
    })
}

/// The tree answer of [`index_wide_tree_fixture`], cut at the cap: no error,
/// at most 45,000 bytes with the closing note, cut at a line break, so the
/// last line kept is a whole file line.
fn assert_cut_tree_answer(result: &Value, server: &str) {
    const NOTE: &str = "\n\n... (output truncated)";
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    assert_ne!(
        result["isError"],
        json!(true),
        "{server}: the files answer is an error: {text}"
    );
    let kept = text.strip_suffix(NOTE).unwrap_or_else(|| {
        panic!(
            "{server}: no truncation note on a {}-byte answer",
            text.len()
        )
    });
    assert!(
        text.len() <= 45_000 && kept.len() > 36_000,
        "{server}: {} bytes, {} kept",
        text.len(),
        kept.len()
    );
    assert!(
        kept.starts_with("## Project Structure (2400 files)\n"),
        "{server}: {}",
        kept.chars().take(80).collect::<String>()
    );
    assert!(
        kept.contains("├── "),
        "{server}: the answer is not the tree"
    );
    assert!(
        kept.ends_with(" (typescript, 2 symbols)"),
        "{server}: the cut is not at a line break: {:?}",
        kept.lines().last()
    );
}

#[test]
fn files_tree_past_the_answer_cap_is_cut_on_a_character_boundary() {
    let project = index_wide_tree_fixture();
    let resp = roundtrip(project.path(), default_files_request());
    assert_cut_tree_answer(&resp["result"], "hand-rolled server");
}

#[test]
fn files_tree_past_the_answer_cap_is_cut_on_a_character_boundary_over_rmcp() {
    let project = index_wide_tree_fixture();
    let resp = parity::run_rmcp_stdio(project.path(), default_files_request());
    assert_cut_tree_answer(&resp["result"], "rmcp");
}

/// What an MCP tool answer holds at most, its notices included, when
/// `CODEGRAPH_MCP_MAX_OUTPUT_BYTES` is not set: less than the 47,964 bytes
/// of a first text block that Codex CLI and Zuno pass on without cutting it in
/// the middle.
const ANSWER_CAP: usize = 45_000;

/// What a cut answer ends with.
const TRUNCATION_NOTE: &str = "\n\n... (output truncated)";

/// What a staleness notice starts with.
const STALENESS_NOTICE: &str =
    "⚠️ Some files referenced below were edited since the last index sync";

/// A `tools/call` of `name` with `arguments`, about the test's project.
fn tool_request(name: &str, mut arguments: Value) -> Value {
    arguments["projectPath"] = json!("/placeholder");
    json!({
        "jsonrpc": "2.0",
        "id": 45,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments }
    })
}

/// The responses of the hand-rolled server and of the rmcp handler to
/// `request`.
fn both_responses(project: &Path, request: &Value) -> [(&'static str, Value); 2] {
    [
        ("hand-rolled server", roundtrip(project, request.clone())),
        ("rmcp", parity::run_rmcp_stdio(project, request.clone())),
    ]
}

/// The text of `response`, a tool answer that is not an error.
fn answer_text(response: &Value, server: &str) -> String {
    let result = &response["result"];
    let text = result["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| {
            panic!(
                "{server}: no answer text in {}",
                glimpse(&response.to_string())
            )
        })
        .to_string();
    assert_ne!(
        result["isError"],
        json!(true),
        "{server}: the answer is an error: {}",
        glimpse(&text)
    );
    text
}

/// The first and last 200 characters of `text`, for a failure message.
fn glimpse(text: &str) -> String {
    let chars = text.chars().count();
    if chars <= 400 {
        return text.to_string();
    }
    let head = text.chars().take(200).collect::<String>();
    let tail = text.chars().skip(chars - 200).collect::<String>();
    format!("{head} [… {} bytes in all …] {tail}", text.len())
}

/// `count` source lines of 40 bytes, joined by line breaks with none after
/// the last: a constant first, so the file has a symbol, then comments.
fn forty_byte_lines(count: usize) -> String {
    (1..=count)
        .map(|n| {
            let mut line = if n == 1 {
                "export const first_value = 1; //".to_string()
            } else {
                format!("// line {n:05} of a long file ")
            };
            while line.len() < 40 {
                line.push('.');
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One file of 800 exported functions with long names: a search for all of
/// them, or their export, is far longer than the answer cap.
fn index_many_functions_fixture() -> TestProject {
    let source = (1..=800)
        .map(|n| {
            format!(
                "export function handler_with_a_long_descriptive_name_{n:04}(first: number, second: string): number {{\n  return first + second.length;\n}}\n"
            )
        })
        .collect::<String>();
    index_fixture(&[("src/handlers.ts", source.as_str())])
}

#[test]
fn a_long_search_answer_with_a_sync_notice_stays_under_the_answer_cap() {
    let project = index_many_functions_fixture();
    let _disabled = codegraph_watch::register_watch_health_for_tests(
        project.path(),
        codegraph_watch::WatchHealth::Disabled {
            reason: "the test stopped the watcher".to_string(),
        },
    );
    let request = tool_request(
        "codegraph_search",
        json!({ "query": "handler_with_a_long_descriptive_name", "limit": 800 }),
    );
    for (server, response) in both_responses(project.path(), &request) {
        let text = answer_text(&response, server);
        assert!(
            text.starts_with("⚠️ CodeGraph auto-sync is DISABLED"),
            "{server}: no sync notice: {}",
            glimpse(&text)
        );
        assert!(
            text.len() <= ANSWER_CAP,
            "{server}: {} bytes: {}",
            text.len(),
            glimpse(&text)
        );
        assert!(
            text.ends_with(TRUNCATION_NOTE),
            "{server}: {}",
            glimpse(&text)
        );
    }
}

#[test]
fn a_drifted_symbol_answer_with_its_staleness_notice_stays_under_the_answer_cap() {
    let body = (1..=1_500)
        .map(|n| format!("  const value_{n:05} = {n}; // padding the body out"))
        .collect::<Vec<_>>()
        .join("\n");
    let source = format!("export function long_body(): number {{\n{body}\n  return 0;\n}}\n");
    let project = index_fixture(&[("src/body.ts", source.as_str())]);
    fs::write(
        project.path().join("src/body.ts"),
        format!("{source}// edited after the index was built\n"),
    )
    .unwrap();
    let request = tool_request(
        "codegraph_node",
        json!({ "symbol": "long_body", "includeCode": true }),
    );
    for (server, response) in both_responses(project.path(), &request) {
        let text = answer_text(&response, server);
        assert!(
            text.starts_with(STALENESS_NOTICE),
            "{server}: no staleness notice: {}",
            glimpse(&text)
        );
        assert!(
            text.len() <= ANSWER_CAP,
            "{server}: {} bytes: {}",
            text.len(),
            glimpse(&text)
        );
        assert!(
            text.ends_with(TRUNCATION_NOTE),
            "{server}: {}",
            glimpse(&text)
        );
    }
}

/// The page hint of a file read that stops at line `end` of `total`.
fn page_hint(start: usize, end: usize, total: usize) -> String {
    format!(
        "(lines {start}–{end} of {total} — pass `offset`/`limit` for another range, or `codegraph_node <symbol>` for one symbol in full)"
    )
}

/// The last line number a file read `text` shows, checked to be the whole
/// line of `source` it numbers.
fn last_whole_line(text: &str, source: &str, server: &str) -> usize {
    let (page, _) = text
        .rsplit_once("\n\n")
        .unwrap_or_else(|| panic!("{server}: no page hint: {}", glimpse(text)));
    let last = page.lines().last().unwrap_or_default();
    let (number, line) = last
        .split_once('\t')
        .unwrap_or_else(|| panic!("{server}: the last line is not numbered: {last:?}"));
    let number = number.parse::<usize>().unwrap();
    assert_eq!(
        Some(line),
        source.split('\n').nth(number - 1),
        "{server}: line {number} is not whole"
    );
    number
}

#[test]
fn a_file_read_past_the_answer_cap_stops_at_a_whole_line_with_its_page_hint() {
    let source = forty_byte_lines(2_500);
    let project = index_fixture(&[("src/long.ts", source.as_str())]);
    let request = tool_request("codegraph_node", json!({ "file": "src/long.ts" }));
    for (server, response) in both_responses(project.path(), &request) {
        let text = answer_text(&response, server);
        assert!(
            text.len() <= ANSWER_CAP,
            "{server}: {} bytes: {}",
            text.len(),
            glimpse(&text)
        );
        let end = last_whole_line(&text, &source, server);
        assert!(end > 900 && end < 2_000, "{server}: stopped at line {end}");
        assert!(
            text.ends_with(&format!("\n\n{}", page_hint(1, end, 2_500))),
            "{server}: {}",
            glimpse(&text)
        );
    }
}

#[test]
fn a_file_read_with_a_staleness_notice_keeps_its_page_hint_under_the_answer_cap() {
    let source = forty_byte_lines(2_500);
    let project = index_fixture(&[("src/long.ts", source.as_str())]);
    // A line two bytes longer: the file's size no longer matches its record.
    let edited = source.replacen("// line 00002 of", "// line 00002 (2) of", 1);
    assert_ne!(edited, source);
    fs::write(project.path().join("src/long.ts"), &edited).unwrap();
    let request = tool_request("codegraph_node", json!({ "file": "src/long.ts" }));
    for (server, response) in both_responses(project.path(), &request) {
        let text = answer_text(&response, server);
        assert!(
            text.starts_with(STALENESS_NOTICE),
            "{server}: no staleness notice: {}",
            glimpse(&text)
        );
        assert!(
            text.len() <= ANSWER_CAP,
            "{server}: {} bytes: {}",
            text.len(),
            glimpse(&text)
        );
        let end = last_whole_line(&text, &edited, server);
        assert!(
            text.ends_with(&format!("\n\n{}", page_hint(1, end, 2_500))),
            "{server}: the page hint is not last: {}",
            glimpse(&text)
        );
    }
}

#[test]
fn a_file_read_whose_first_line_is_past_the_answer_cap_says_so() {
    let source = format!(
        "export const big = \"{}\";\nexport const small = 1;\n",
        "x".repeat(50_000)
    );
    let project = index_fixture(&[("src/big.ts", source.as_str())]);
    let request = tool_request("codegraph_node", json!({ "file": "src/big.ts" }));
    for (server, response) in both_responses(project.path(), &request) {
        let text = answer_text(&response, server);
        assert!(
            text.len() <= ANSWER_CAP,
            "{server}: {} bytes: {}",
            text.len(),
            glimpse(&text)
        );
        assert!(
            text.ends_with(
                "\n\n(line 1 alone is 50022 bytes, more than fits this server's 45000-byte answer limit — read src/big.ts directly, or ask codegraph_node for one symbol in it)"
            ),
            "{server}: {}",
            glimpse(&text)
        );
        assert!(!text.contains("xxxxxxxx"), "{server}: part of line 1 shown");
    }
}

#[test]
fn an_export_past_the_answer_cap_stays_whole() {
    let project = index_many_functions_fixture();
    let request = tool_request("codegraph_export", json!({}));
    for (server, response) in both_responses(project.path(), &request) {
        let text = answer_text(&response, server);
        assert!(text.len() > ANSWER_CAP, "{server}: {} bytes", text.len());
        let graph: Value = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{server}: the export is not whole JSON: {e}"));
        let nodes = graph["nodes"].as_array().map_or(0, Vec::len);
        assert!(nodes > 800, "{server}: {nodes} nodes");
    }
}

/// The response of `server` to `request`, sent as it is.
fn roundtrip_on(mut server: McpServer, request: &Value) -> Value {
    let input = format!("{}\n", serde_json::to_string(request).unwrap());
    let mut output = Vec::new();
    server
        .run_until_adoption(Cursor::new(input.into_bytes()), &mut output)
        .expect("server run");
    let text = String::from_utf8(output).expect("utf8 output");
    serde_json::from_str(text.lines().next().expect("one response line")).expect("response json")
}

#[test]
fn an_answer_naming_a_long_project_path_stays_under_the_answer_cap() {
    let project = setup_mini_project();
    let long = std::env::temp_dir().join("p".repeat(60_000));
    let request = json!({
        "jsonrpc": "2.0",
        "id": 46,
        "method": "tools/call",
        "params": {
            "name": "codegraph_search",
            "arguments": { "query": "add", "projectPath": long.to_str().unwrap() }
        }
    });
    let unpinned = roundtrip_on(McpServer::new(Some(project.path().to_path_buf())), &request);
    let pinned = roundtrip_on(
        McpServer::new(Some(project.path().to_path_buf()))
            .pinned_by_path(Some(project.path().to_path_buf())),
        &request,
    );
    for (server, response) in [("unpinned", unpinned), ("pinned", pinned)] {
        let result = &response["result"];
        let text = result["content"][0]["text"].as_str().unwrap_or_default();
        assert_eq!(
            result["isError"],
            json!(true),
            "{server}: {}",
            glimpse(text)
        );
        assert!(
            text.contains("pppppppp"),
            "{server}: the path is not named: {}",
            glimpse(text)
        );
        assert!(
            text.len() <= ANSWER_CAP,
            "{server}: {} bytes: {}",
            text.len(),
            glimpse(text)
        );
    }
}

/// Synthesize a `.ts` file with `count` exported functions, each `body_lines`
/// lines long, so a single file blows past the <150-tier per-file cap (3800
/// chars) and the 13000-char total budget — forcing clustering + whole-method
/// drop.
fn big_ts_file(count: usize, body_lines: usize) -> String {
    let mut src = String::new();
    for i in 0..count {
        src.push_str(&format!(
            "export function handler{i}(x: number): number {{\n"
        ));
        for j in 0..body_lines {
            src.push_str(&format!(
                "  const v{j} = x + {i} * {j}; // padding line to inflate the body size\n"
            ));
        }
        src.push_str(&format!("  return handler{i}_done(x);\n}}\n\n"));
    }
    src
}

/// Regression: the size-adaptive output budget (`explore_budget.rs`, ports
/// `getExploreOutputBudget`/`tools.ts:160-258`). A tiny project (<150 files)
/// gets the tight 13000-char cap, gates OFF the Relationships / budget-note /
/// completeness / "Not shown above" meta-sections, and NEVER slices a method
/// mid-body: an oversize file is clustered into whole-method windows with a
/// `... (gap) ...` marker, and any file that doesn't fit the total cap is
/// dropped whole.
#[test]
fn explore_tiny_tier_budget_drops_whole_methods_not_mid_method() {
    let project = index_fixture(&[
        ("src/big.ts", &big_ts_file(40, 12)),
        ("src/extra.ts", &big_ts_file(30, 12)),
    ]);
    let resp = roundtrip(
        project.path(),
        json!({
            "jsonrpc": "2.0",
            "id": 51,
            "method": "tools/call",
            "params": {
                "name": "codegraph_explore",
                "arguments": { "query": "handler0 handler1", "projectPath": "/placeholder" }
            }
        }),
    );
    let text = resp["result"]["content"][0]["text"].as_str().unwrap();

    // Tiny tier: total output stays under the hard ceiling (min(13000*1.5, 25000)).
    assert!(
        text.len() <= 19_500,
        "tiny-tier output must respect the 13000-char budget ceiling, got {} chars",
        text.len()
    );

    // Tiny tier gates these meta-sections OFF (`tools.ts:172-190`).
    assert!(
        !text.contains("### Relationships"),
        "tiny tier must not emit Relationships:\n{text}"
    );
    assert!(
        !text.contains("Explore budget:"),
        "tiny tier must not emit the budget note:\n{text}"
    );
    assert!(
        !text.contains("Complete source for"),
        "tiny tier must not emit the completeness signal:\n{text}"
    );

    // Whole-method-drop invariant: the oversize file is windowed by complete
    // method bodies with a gap marker — never sliced mid-method. The query named
    // handler0/handler1, so their clusters win the per-file budget and MUST each
    // show their full body (closing `return handlerN_done(x);`). Methods beyond
    // the budget are dropped WHOLE, leaving a `... (gap) ...` marker. A trailing
    // signature line can appear as context padding (the upstream's 3-line pad,
    // `tools.ts:2780-2788`) — that's context, not a mid-method slice — so we
    // assert on the NAMED methods that are fully selected.
    assert!(
        text.contains("... (gap) ..."),
        "oversize tiny-tier file must drop whole clusters with a gap marker:\n{text}"
    );
    for n in [0usize, 1usize] {
        assert!(
            text.contains(&format!("export function handler{n}(")),
            "named method handler{n} must be shown:\n{text}"
        );
        assert!(
            text.contains(&format!("return handler{n}_done(x);")),
            "named method handler{n} shown without its full body (mid-method slice):\n{text}"
        );
    }
}

/// The Tier 5 `src/god.ts` shape (plan §2.1): two header comments, a blank, then
/// `hugeHandler` whose body is `pad_count` padding lines long, then
/// `blank_count` blank lines, then a 4-line `processPayroll`.
///
/// `blank_count` is LOAD-BEARING and decides which defect the fixture exhibits.
/// With `gap_threshold` 7 at the tiny tier:
/// * `god_ts_file(600, 8)` — `hugeHandler` 4..606, `processPayroll` at 615, gap
///   `615 - 606 = 9 > 7` ⇒ **TWO** clusters (the §2.1 split variant).
/// * `god_ts_file(606, 3)` — `hugeHandler` 4..612, `processPayroll` at 616, gap
///   `616 - 612 = 4 <= 7` ⇒ **ONE** merged cluster (the §2.1.1 merge variant),
///   with the named `processPayroll` in the file's last 1% so no later-cluster
///   path can rescue it.
fn god_ts_file(pad_count: usize, blank_count: usize) -> String {
    let mut src = String::from("// header line 1\n// header line 2\n\n");
    src.push_str("export function hugeHandler(x: number): number {\n");
    for j in 0..pad_count {
        src.push_str(&format!(
            "  // padding line {j} inside hugeHandler keeping the body enormous\n"
        ));
    }
    src.push_str("  return x;\n}\n");
    for _ in 0..blank_count {
        src.push('\n');
    }
    src.push_str(
        "export function processPayroll(hours: number): number {\n  const rate = 42;\n  return hours * rate;\n}\n",
    );
    src
}

/// The five one-function filler files that keep a Tier 5 6-file fixture at the
/// tiny tier (plan §2.1).
fn greek_fillers() -> Vec<(String, String)> {
    ["alpha", "beta", "gamma", "delta", "epsilon"]
        .iter()
        .map(|n| {
            (
                format!("src/{n}.ts"),
                format!("export function {n}Fn(): number {{\n  return 1;\n}}\n"),
            )
        })
        .collect()
}

fn index_god_fixture(pad_count: usize, blank_count: usize) -> TestProject {
    let god = god_ts_file(pad_count, blank_count);
    let fillers = greek_fillers();
    let mut files: Vec<(&str, &str)> = vec![("src/god.ts", god.as_str())];
    for (rel, src) in &fillers {
        files.push((rel.as_str(), src.as_str()));
    }
    index_fixture(&files)
}

fn explore_text(project: &Path, query: &str) -> String {
    explore_text_with(project, query, roundtrip)
}

/// [`explore_text`] with the one-symbol answer off ([`roundtrip_ranked`]).
fn explore_text_ranked(project: &Path, query: &str) -> String {
    explore_text_with(project, query, roundtrip_ranked)
}

fn explore_text_with(project: &Path, query: &str, roundtrip: fn(&Path, Value) -> Value) -> String {
    let resp = roundtrip(
        project,
        json!({
            "jsonrpc": "2.0",
            "id": 71,
            "method": "tools/call",
            "params": {
                "name": "codegraph_explore",
                "arguments": { "query": query, "projectPath": "/placeholder" }
            }
        }),
    );
    resp["result"]["content"][0]["text"]
        .as_str()
        .expect("explore must return text")
        .to_string()
}

fn section_count(text: &str) -> usize {
    text.lines().filter(|l| l.starts_with("#### ")).count()
}

/// Tier 5 item 13 half A (CG-30). Given a query whose ONLY match is a symbol
/// whose body is 13x the per-file cap, When explore renders, Then the file's
/// top-ranked cluster is WINDOWED to a ceiling instead of accepted whole and
/// then dropped whole by the total-output admission test.
///
/// Before the fix the whole 617-byte response carried ZERO `#### ` sections and
/// zero lines of source, while `codegraph query hugeHandler` found the symbol
/// fine — 4.7% of a 13,000-char budget spent, and no signal about which file was
/// lost (`includeAdditionalFiles` is gated off at the tiny tier).
#[test]
fn explore_single_oversize_match_still_returns_source() {
    let project = index_god_fixture(600, 8);
    let text = explore_text_ranked(project.path(), "hugeHandler");

    assert!(
        text.contains("#### src/god.ts"),
        "the single oversize match must still produce a file section (was ZERO sections):\n{text}"
    );
    assert!(
        text.contains("export function hugeHandler"),
        "the named definition line must render:\n{text}"
    );
    // Bounded, not merely present: the response stays under the tiny tier's
    // hard ceiling min(13000 * 1.5, 25000).
    assert!(
        text.len() <= 19_500,
        "windowed output must respect the tiny-tier ceiling, got {} chars",
        text.len()
    );
    assert!(
        text.len() > 1_000,
        "a windowed section must actually deliver source, got {} chars:\n{text}",
        text.len()
    );
    // Whole-LINE windowing: every emitted numbered line must be byte-identical
    // to the file line it claims, so nothing was sliced mid-line.
    let src = god_ts_file(600, 8);
    let file_lines: Vec<&str> = src.split('\n').collect();
    let mut emitted = 0usize;
    for line in text.lines() {
        let Some((num, body)) = line.split_once('\t') else {
            continue;
        };
        let Ok(n) = num.parse::<usize>() else {
            continue;
        };
        assert_eq!(
            file_lines[n - 1],
            body,
            "line {n} was sliced mid-line:\n{text}"
        );
        emitted += 1;
    }
    assert!(emitted > 0, "no numbered source lines emitted:\n{text}");
}

/// Tier 5 item 13 half B (CG-36). Given a query naming TWO symbols in one file
/// that land in separate clusters, and the second-ranked cluster is far bigger
/// than the room left, When explore renders, Then that cluster is SHRUNK into
/// the remainder instead of skipped whole.
///
/// Before the fix the 848-byte response rendered only `processPayroll` — the
/// denser cluster wins the density tie-break, takes the first-cluster accept,
/// and `hugeHandler`'s ~42 KB cluster is then whole-or-nothing. The file header
/// read `processPayroll(function)` alone, so the agent had no signal that the
/// other symbol it named even existed in that file.
#[test]
fn explore_named_later_cluster_is_shrunk_not_dropped() {
    let project = index_god_fixture(600, 8);
    let text = explore_text(project.path(), "hugeHandler processPayroll");

    assert!(
        text.contains("export function processPayroll"),
        "the denser named cluster must still render:\n{text}"
    );
    assert!(
        text.contains("export function hugeHandler"),
        "the later named cluster must be shrunk in, not dropped whole:\n{text}"
    );
    // The header is built from the CHOSEN clusters' symbols, so a fix that
    // renders the body but leaves the header fed from the old chosen set would
    // still mislabel the file exactly as before.
    let header = text
        .lines()
        .find(|l| l.starts_with("#### src/god.ts"))
        .unwrap_or_else(|| panic!("no src/god.ts section:\n{text}"));
    assert!(
        header.contains("hugeHandler"),
        "the file header must LIST the shrunk-in symbol, got {header:?}"
    );
}

/// Tier 5 item 12 (CG-38), cluster-tail half. Given ONE oversize cluster whose
/// explicitly named `processPayroll` sits in the file's last 1%, When explore
/// renders, Then a window covering that definition is allocated — a head window
/// alone reaches only ~L100.
///
/// The MERGE shape is required here, not the split shape: with a single cluster,
/// item 13's later-cluster shrink never executes, so this cannot be closed by
/// Group 2 and stays RED for item 12's own reason. On the split shape the same
/// assertion is made green by item 13 and would prove nothing.
#[test]
fn explore_named_definition_line_always_renders() {
    let project = index_god_fixture(606, 3);
    let text = explore_text(project.path(), "hugeHandler processPayroll");

    assert!(
        text.contains("#### src/god.ts"),
        "a section must exist (was 632 bytes, ZERO sections):\n{text}"
    );
    assert!(
        text.contains("export function processPayroll"),
        "the named TAIL definition must render, not just the head window:\n{text}"
    );
    assert!(
        text.contains("export function hugeHandler"),
        "the head focus must not be displaced by the tail one:\n{text}"
    );
    // Still ONE cluster: if a future edit widened the blank-line gap past
    // `gap_threshold`, this fixture would silently become the split shape and the
    // assertion above would be satisfied by item 13's shrink instead.
    assert_eq!(
        section_count(&text),
        1,
        "the merge-shape gap invariant no longer holds:\n{text}"
    );
}

/// The Tier 5 escape-A fixture (plan §2.1.2): two files that BOTH clear both
/// whole-file gates, so `render_explore_file` returns a COMPLETE section before
/// any ceiling, focus, or window code exists — and the caller then drops the
/// second one whole.
///
/// `src/aHogOne.ts` (145 lines) wins rank #1 on `sym_count` 9-vs-1 and consumes
/// the headroom; `src/zTarget.ts` (37 lines) owns the named
/// `reconcileTargetZulu` at L36 of 37, so a head-only window cannot rescue it.
/// Both files must stay INSIDE both gates: push either past one and escape A
/// silently becomes escape B, which the clustering ceiling already fixes.
fn index_escape_a_fixture() -> TestProject {
    let pad = |tag: &str, i: usize| {
        let head = format!("  // pad {i} for {tag} ");
        format!("{head}{}", "-".repeat(65 - head.len()))
    };
    let mut hog = String::from("export class HogLedgerOne {\n");
    for i in 0..135 {
        hog.push_str(&pad("One", i));
        hog.push('\n');
    }
    for k in 0..8 {
        hog.push_str(&format!(
            "  hogOneStep{k}(v: number): number {{ return v + {k}; }}\n"
        ));
    }
    hog.push_str("}\n");
    let mut tgt = String::from("export class TargetLedgerZulu {\n");
    for i in 0..32 {
        tgt.push_str(&pad("Zulu", i));
        tgt.push('\n');
    }
    for k in 0..2 {
        tgt.push_str(&format!(
            "  helperTargetZulu{k}(v: number): number {{ return v + {k}; }}\n"
        ));
    }
    tgt.push_str("  reconcileTargetZulu(v: number): number { return v + 99; }\n}\n");
    let fillers = greek_fillers();
    let mut files: Vec<(&str, &str)> = vec![
        ("src/aHogOne.ts", hog.as_str()),
        ("src/zTarget.ts", tgt.as_str()),
    ];
    for (rel, src) in fillers.iter().take(4) {
        files.push((rel.as_str(), src.as_str()));
    }
    index_fixture(&files)
}

/// Tier 5 item 12 (CG-38), WHOLE-FILE half. Given a focus-owning file that is
/// whole-file-eligible but UNAFFORDABLE behind a bigger rank-#1 file, When
/// explore renders, Then it falls through to the clustering path and emits a
/// window carrying the named definition — instead of returning a complete
/// section the caller then discards whole.
///
/// This is a SECOND red for item 12 because the cluster-tail fixture cannot
/// reach it: that file is 619 lines and clusters, while both files here return at
/// the whole-file branch before any focus code runs. The two item-12 fixtures sit
/// on disjoint branches by construction.
#[test]
fn explore_named_definition_survives_the_whole_file_branch() {
    let project = index_escape_a_fixture();
    let text = explore_text(project.path(), "HogLedgerOne reconcileTargetZulu");

    assert!(
        text.contains("#### src/zTarget.ts"),
        "the focus owner was absent entirely (10,616 bytes, ONE section):\n{text}"
    );
    assert!(
        text.contains("reconcileTargetZulu(v: number)"),
        "the explicitly named definition must render:\n{text}"
    );
    // The response must GAIN a section, not trade one: a fix that admits the
    // focus owner by evicting the rank-#1 hog is not the fix.
    assert!(
        text.contains("#### src/aHogOne.ts"),
        "the budget hog must not be evicted to make room:\n{text}"
    );
    assert_eq!(section_count(&text), 2, "expected both sections:\n{text}");
    // The tier's STATED budget, not merely the 19,500 hard ceiling.
    assert!(
        text.len() <= 13_000,
        "response must fit max_output_chars, got {} chars",
        text.len()
    );
    assert!(
        !text.contains("output truncated to budget"),
        "the hard-ceiling cut must stay unfired:\n{text}"
    );
}

/// A >=500-file project: `filler_count` one-function files plus `ledgers`
/// `Ledger*` classes of `methods` one-line methods each. The fillers only buy the
/// tier; the `Ledger*` files are what the query selects.
fn index_ledger_fixture(filler_count: usize, ledgers: usize, methods: usize) -> TestProject {
    const NAMES: [&str; 12] = [
        "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel", "India",
        "Juliet", "Kilo", "Lima",
    ];
    let mut owned: Vec<(String, String)> = Vec::new();
    for i in 1..=filler_count {
        owned.push((
            format!("src/filler{i}.ts"),
            format!("export function filler{i}(x: number): number {{\n  return x + {i};\n}}\n"),
        ));
    }
    for name in NAMES.iter().take(ledgers) {
        let mut src = format!("export class Ledger{name} {{\n");
        for k in 1..=methods {
            src.push_str(&format!(
                "  entry{k}(x: number): number {{ return x + {k}; }}\n"
            ));
        }
        src.push_str("}\n");
        owned.push((format!("src/ledger_{name}.ts"), src));
    }
    let files: Vec<(&str, &str)> = owned
        .iter()
        .map(|(rel, src)| (rel.as_str(), src.as_str()))
        .collect();
    index_fixture(&files)
}

/// Tier 5 item 15 (CG-26/31), pointer-list half. Given a >=500-file project whose
/// candidate files each contribute ~120 subgraph nodes, so one uncapped pointer
/// line runs to ~1,700 bytes, When explore renders, Then it delivers the same
/// number of source sections as a control query over the same three files.
///
/// Before the fix the epilogue — charged NOTHING by the accountant — pushed the
/// response past the hard ceiling, and the cut then discarded a fully rendered,
/// already-charged 6.4 KB section: 2 sections against the control's 3, and
/// 13,442 of a 24,000 budget delivered. The control is asserted at 3 rather than
/// compared loosely, so the criterion cannot pass with the fixture absent.
#[test]
fn explore_epilogue_never_costs_a_rendered_section() {
    let project = index_ledger_fixture(512, 12, 120);
    let text = explore_text(project.path(), "Ledger");
    let control = explore_text(project.path(), "LedgerAlpha LedgerBravo LedgerCharlie");

    assert_eq!(
        section_count(&control),
        3,
        "control must deliver 3 sections:\n{control}"
    );
    assert_eq!(
        section_count(&text),
        section_count(&control),
        "the epilogue cost a rendered section (was 2 vs 3):\n{text}"
    );
    assert!(
        text.len() <= 24_000,
        "response must fit its STATED budget, got {} chars",
        text.len()
    );
    assert!(
        !text.contains("output truncated to budget"),
        "the hard-ceiling cut must no longer fire:\n{text}"
    );
    assert!(
        text.contains(&format!(
            "Complete source for {} files",
            section_count(&text)
        )),
        "the completeness signal must survive with a TRUE count:\n{text}"
    );
}

/// The Tier 5 accounting fixture (plan §2.3(d)): 515 fillers plus ten
/// `ledger{Name}.ts` of 108 lines / ~7.0 KB — one class, 102 padding comments of
/// exactly 65 chars, and only FOUR methods.
///
/// Four constraints hold simultaneously and the band between the middle two is
/// at most 1,000 bytes wide by construction: believed cost <= 24,000 so three
/// files are admitted, real cost > 24,000 so the overrun is observable, real cost
/// <= 25,000 so the hard-ceiling cut stays unfired and cannot mask it, and only 5
/// subgraph nodes per file so the 6-symbol pointer cap is a verified NO-OP —
/// which is what attributes the failure to the accounting rather than the cap.
fn index_accounting_fixture() -> TestProject {
    const NAMES: [&str; 10] = [
        "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel", "India", "Juliet",
    ];
    let mut owned: Vec<(String, String)> = Vec::new();
    for i in 0..515 {
        owned.push((
            format!("src/filler{i}.ts"),
            format!("export function wobble{i}(): number {{\n  return {i};\n}}\n"),
        ));
    }
    for name in NAMES {
        let mut src = format!("export class Ledger{name} {{\n");
        for i in 0..102 {
            let head = format!("  // pad {i} for {name} ");
            src.push_str(&format!("{head}{}\n", "-".repeat(65 - head.len())));
        }
        for k in 0..4 {
            src.push_str(&format!(
                "  reconcileLedger{name}Segment{k}(v: number): number {{ return v + {k}; }}\n"
            ));
        }
        src.push_str("}\n");
        owned.push((format!("src/ledger{name}.ts"), src));
    }
    let files: Vec<(&str, &str)> = owned
        .iter()
        .map(|(rel, src)| (rel.as_str(), src.as_str()))
        .collect();
    index_fixture(&files)
}

/// Tier 5 item 15 (CG-26/31), ACCOUNTING half. Given a >=500-file project whose
/// three admitted sections leave the accountant believing it is inside budget,
/// When explore renders, Then the response fits its own `max_output_chars` —
/// without shedding a section to get there.
///
/// Before the fix it over-delivered 720 bytes past its stated 24,000: each
/// section was charged a phantom flat +200 while the epilogue's 1,600 bytes were
/// charged NOTHING, and here the under-charge dominates. Every pointer line on
/// this fixture carries exactly 5 pairs, so the 6-symbol cap changes nothing and
/// the failure is attributable to the accounting alone. The 3-section assertion
/// is the half that blocks the one plausible lazy fix — shedding source to fit.
#[test]
fn explore_output_respects_its_stated_budget() {
    let project = index_accounting_fixture();
    let text = explore_text(project.path(), "Ledger");

    assert!(
        text.len() <= 24_000,
        "response must respect its OWN stated budget, got {} chars",
        text.len()
    );
    assert_eq!(
        section_count(&text),
        3,
        "must not have got there by dropping source:\n{text}"
    );
    assert!(
        !text.contains("output truncated to budget"),
        "the hard-ceiling cut must stay unfired, so the overrun is unmasked:\n{text}"
    );
    assert!(
        text.contains("Complete source for 3 files"),
        "the completeness signal must be present with a TRUE count:\n{text}"
    );
    // The exclusion must still be STATED however few pointer lines fit: five
    // candidates are excluded here, so the lines listed and the tail's count add
    // up to five. The leftover held no 166-byte line until #2077 shortened the
    // completeness note, and holds one since; the count is what must not drift.
    let listed = text
        .lines()
        .filter(|l| l.starts_with("- src/ledger"))
        .count();
    let counted = text
        .lines()
        .find_map(|l| {
            l.strip_prefix("- ... and ")
                .and_then(|rest| rest.strip_suffix(" more files"))
                .and_then(|n| n.parse::<usize>().ok())
        })
        .unwrap_or(0);
    assert_eq!(
        listed + counted,
        5,
        "every excluded file must be listed or counted:\n{text}"
    );
}

/// The Tier 5 ambient-damping fixture (plan §2.2): four hand-written ambient
/// shims that nothing imports, plus the real implementation.
///
/// Every declaration name must start with `Upload`: FTS matches `upload` inside
/// `UploadOptions`, and a prefixed variant (`GUploadOptions`) silently deletes the
/// reproduction — the shims never become roots, never reach tier 2, and the
/// inversion disappears.
fn index_ambient_shim_fixture() -> TestProject {
    const SHIMS: [(&str, &str); 4] = [
        (
            "globals",
            "Options Result Handle Session Chunk Meta Policy Target Cursor Token Limits Retry",
        ),
        (
            "vendor",
            "Alpha Beta Gamma Delta Epsilon Zeta Eta Theta Iota Kappa Lambda Mu",
        ),
        (
            "platform",
            "One Two Three Four Five Six Seven Eight Nine Ten Eleven Twelve",
        ),
        (
            "env",
            "Nu Xi Omicron Pi Rho Sigma Tau Upsilon Phi Chi Psi Omega",
        ),
    ];
    let mut owned: Vec<(String, String)> = Vec::new();
    for (stem, suffixes) in SHIMS {
        let mut src = String::from(
            "// ambient shim - hand written, declarations only, nothing depends on it\n",
        );
        for suf in suffixes.split_whitespace() {
            src.push_str(&format!(
                "export interface Upload{suf} {{\n  uploadId: string;\n}}\n"
            ));
        }
        owned.push((format!("src/types/{stem}.d.ts"), src));
    }
    owned.push((
        "src/upload.ts".to_string(),
        "import { readChunk } from './chunker';\nexport function uploadFile(path: string): number {\n  const c = readChunk(path);\n  return c + 1;\n}\n".to_string(),
    ));
    owned.push((
        "src/chunker.ts".to_string(),
        "export function readChunk(p: string): number {\n  return p.length;\n}\n".to_string(),
    ));
    let files: Vec<(&str, &str)> = owned
        .iter()
        .map(|(rel, src)| (rel.as_str(), src.as_str()))
        .collect();
    index_fixture(&files)
}

/// Tier 5 item 14 (CG-28). Given a flow query, When explore ranks the files, Then
/// the implementation outranks an ambient shim that nothing depends on — while the
/// delivered SET and every section length stay exactly as they were.
///
/// Item 14 mutates `finalize`'s ordering key and nothing else, so the assertions
/// are in that dimension: ORDER changes, set and sizes do not. There is
/// deliberately no share assertion — at this fixture's scale nothing is dropped
/// and nothing is resized, so the ambient share is invariant at ~72.5% in all six
/// orderings and any threshold on it would fail identically before and after.
/// `unchanged set` is also what rejects the laziest wrong fix: dropping `.d.ts`
/// from the file order scores a 0% share and would sail through one.
#[test]
fn explore_damps_ambient_shim_below_implementation() {
    let project = index_ambient_shim_fixture();
    let text = explore_text(project.path(), "how does upload work");

    let order: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("#### "))
        .filter_map(|l| l.split_whitespace().nth(1))
        .collect();
    // Measured on this harness pre-fix: `["src/types/globals.d.ts",
    // "src/upload.ts"]`. It is TWO files rather than the three a fully-resolved
    // index delivers, because `index_fixture` runs no cross-file resolution and
    // `chunker.ts` is therefore never reached — which changes the delivered set but
    // not the inversion this test measures. WHICH shim FTS puts first is a search
    // detail, so the shim is matched by suffix rather than by name.
    assert_eq!(
        order.len(),
        2,
        "the delivered SET moved; damping must reorder, not drop: {order:?}"
    );
    assert_eq!(
        order[0], "src/upload.ts",
        "the implementation must be rank #1 (was the ambient shim): {order:?}"
    );
    let shim = order
        .iter()
        .position(|f| f.ends_with(".d.ts"))
        .unwrap_or_else(|| panic!("the shim must still be DELIVERED, only damped: {order:?}"));
    let impl_pos = order.iter().position(|f| *f == "src/upload.ts").unwrap();
    assert!(impl_pos < shim, "the shim still outranks it: {order:?}");
    assert!(
        text.contains("export function uploadFile"),
        "no-regression: the implementation must still be delivered:\n{text}"
    );
}

/// Tier 5 item 14 (CG-28), EXEMPTION. Given a query that NAMES a type the shim
/// declares, When explore ranks the files, Then the shim keeps rank #1 — asking
/// for a type is not the flow query damping exists to fix.
///
/// This passes before the fix too, and is labelled a no-regression check rather
/// than a detection: it is what catches OVER-damping.
#[test]
fn explore_named_type_query_exempts_the_ambient_file() {
    let project = index_ambient_shim_fixture();
    let text = explore_text_ranked(project.path(), "UploadOptions");

    let first = text
        .lines()
        .find(|l| l.starts_with("#### "))
        .unwrap_or_else(|| panic!("no section rendered:\n{text}"));
    assert!(
        first.contains(".d.ts"),
        "a query naming the type must keep the shim first, got {first:?}"
    );
}

/// Regression: at a tier that ENABLES `includeAdditionalFiles` (>=5000 files),
/// a file dropped for the total budget surfaces in the trailing "Not shown
/// above" list so the agent can request it (`tools.ts:2910-2927`). We can't
/// cheaply index 5000 files, so this asserts the gating constant directly via
/// the budget function — the wiring (excluded_files → list) is covered by the
/// tiny-tier test proving the list is ABSENT when the flag is off.
#[test]
fn explore_additional_files_list_gated_by_tier() {
    use codegraph_mcp::explore_budget::get_explore_output_budget;
    assert!(
        !get_explore_output_budget(3).include_additional_files,
        "tiny tier must gate the additional-files list off"
    );
    assert!(
        get_explore_output_budget(6000).include_additional_files,
        ">=5000 tier must enable the additional-files list"
    );
}

/// The mini callers of `add`, row by row, each at the line its call sits on:
/// `runDemo` calls `add` on line 5, `increment` on line 9, and `app.ts`
/// imports it on line 1. The golden compares line sets, so the order of the
/// rows is pinned here; the `codegraph_node` trail of `Counter` names
/// `runDemo` at line 4, where it instantiates `Counter`.
#[test]
fn callers_rows_keep_their_order_at_their_call_sites() {
    let project = setup_mini_project();
    let text = |name: &str| {
        let (request, _) = load_golden(name);
        let response = roundtrip(project.path(), request);
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(
        text("codegraph_callers"),
        "## Callers of add (3 found)\n\n- runDemo (function) - src/app.ts:5\n- increment (method) - src/math.ts:9\n- app.ts (file) - src/app.ts:1"
    );
    let node = text("codegraph_node");
    assert!(
        node.ends_with("**Called by ←** app.ts (src/app.ts:1), runDemo (src/app.ts:4)"),
        "{node}"
    );
}

/// Upstream `node-overload-spread.test.ts`: 400 TypeScript `num` methods
/// under an early-sorting folder, one more in another top-level folder, and
/// the only Python `num` in a late one.
fn index_spread_fixture() -> TestProject {
    let mut files: Vec<(String, String)> = (0..40)
        .map(|f| {
            let classes = (0..10)
                .map(|c| {
                    format!(
                        "export class C{f}_{c} {{\n  num(v: number): string {{\n    return v.toFixed({c});\n  }}\n}}\n"
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            (format!("aaa_client/m{f:02}.ts"), classes)
        })
        .collect();
    files.push((
        "bbb_lib/helper.ts".to_string(),
        "export function num(v: number): number {\n  return Math.round(v);\n}\n".to_string(),
    ));
    files.push((
        "zzz_server/format.py".to_string(),
        "def num(value):\n    return round(value, 2)\n".to_string(),
    ));
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, source)| (path.as_str(), source.as_str()))
        .collect();
    index_fixture(&files)
}

/// The text of `codegraph_node` with `arguments`, which must not be an error.
fn node_text(project: &Path, mut arguments: Value) -> String {
    arguments["projectPath"] = json!("/placeholder");
    let response = roundtrip(
        project,
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": { "name": "codegraph_node", "arguments": arguments }
        }),
    );
    assert_ne!(response["result"]["isError"], json!(true), "{response}");
    response["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string()
}

/// The `- \`num\` (<kind>) — <path:line>` list lines of a node answer, each
/// without the ` · id: <id>` its line ends with, as every definition of a
/// name defined more than once names its id.
fn listed_definitions(text: &str) -> Vec<&str> {
    text.lines()
        .filter_map(|line| line.strip_prefix("- `num` ("))
        .filter_map(|rest| rest.split_once(") — ").map(|(_, at)| at))
        .map(|at| at.split_once(" · id: ").map_or(at, |(at, _)| at))
        .collect()
}

#[test]
fn a_multi_definition_node_answer_renders_the_only_python_body_beside_the_overloads_that_fit() {
    let project = index_spread_fixture();
    let text = node_text(
        project.path(),
        json!({ "symbol": "num", "includeCode": true }),
    );
    assert!(text.contains("**402 definitions named \"num\"**"), "{text}");
    assert!(
        text.contains("Returning 17 in full; 385 more listed below"),
        "{text}"
    );
    assert!(
        text.contains("**Location:** zzz_server/format.py:1"),
        "{text}"
    );
    assert!(text.contains("def num(value):"), "{text}");
    // The same sixteen TypeScript bodies as before still render, in index
    // order.
    let bodies: Vec<&str> = text
        .lines()
        .filter_map(|line| line.strip_prefix("**Location:** "))
        .filter(|at| at.starts_with("aaa_client/"))
        .collect();
    let expected: Vec<String> = (0..10)
        .map(|c| format!("aaa_client/m00.ts:{}", 2 + 6 * c))
        .chain((0..6).map(|c| format!("aaa_client/m01.ts:{}", 2 + 6 * c)))
        .collect();
    assert_eq!(bodies, expected, "{text}");
    assert!(!text.contains("(output truncated)"), "{text}");
}

#[test]
fn a_multi_definition_node_answer_gives_another_folder_an_early_line_and_names_the_rest() {
    let project = index_spread_fixture();
    let text = node_text(
        project.path(),
        json!({ "symbol": "num", "includeCode": true }),
    );
    let other = text
        .split_once("**Other definitions**")
        .map(|(_, rest)| rest)
        .unwrap_or_else(|| panic!("no list of other definitions:\n{text}"));
    let listed = listed_definitions(other);
    assert_eq!(listed.len(), 20, "{text}");
    assert!(listed.contains(&"bbb_lib/helper.ts:1"), "{text}");
    assert!(
        text.lines()
            .any(|line| line == "- … +365 more: 365 typescript in aaa_client/"),
        "{text}"
    );
}

#[test]
fn a_multi_definition_node_list_keeps_every_language_and_folder_in_twenty_lines() {
    let project = index_spread_fixture();
    let text = node_text(project.path(), json!({ "symbol": "num" }));
    let listed = listed_definitions(&text);
    assert!(listed.len() <= 20, "{} lines:\n{text}", listed.len());
    assert!(
        text.contains("- `num` (function) — zzz_server/format.py:1"),
        "{text}"
    );
    assert!(
        text.contains("- `num` (function) — bbb_lib/helper.ts:1"),
        "{text}"
    );
    assert!(
        text.lines().any(|line| line.starts_with("- … +")
            && line.ends_with(" typescript in aaa_client/")
            && line.contains(" more: ")),
        "{text}"
    );
    assert!(!text.contains("(output truncated)"), "{text}");
}

/// A set that fits every cap reads exactly as it did before the caps:
/// every definition in index order, nothing listed (upstream's "fits every
/// cap" case). Each definition's title and line name its node id, as the
/// name is defined more than once.
#[test]
fn a_multi_definition_node_answer_that_fits_every_cap_reads_as_before_with_ids() {
    let project = index_fixture(&[
        (
            "a/x.ts",
            "export function num(v: number): string {\n  return String(v);\n}\n",
        ),
        ("b/y.py", "def num(value):\n    return str(value)\n"),
        (
            "c/z.ts",
            "export function num(v: number): number {\n  return v;\n}\n",
        ),
    ]);
    let x = function_id("a/x.ts", "num", 1);
    let y = function_id("b/y.py", "num", 1);
    let z = function_id("c/z.ts", "num", 1);
    let with_code = node_text(
        project.path(),
        json!({ "symbol": "num", "includeCode": true }),
    );
    assert_eq!(
        with_code,
        format!(
            "**3 definitions named \"num\"**\nReturning 3 in full — pick the one you need (no Read required).\n\n## num (function) · id: {x}\n\n**Location:** a/x.ts:1\n**Signature:** `(v: number): string`\n\n```typescript\n1\texport function num(v: number): string {{\n2\t  return String(v);\n3\t}}\n```\n\n---\n\n## num (function) · id: {y}\n\n**Location:** b/y.py:1\n**Signature:** `(value)`\n\n```python\n1\tdef num(value):\n2\t    return str(value)\n```\n\n---\n\n## num (function) · id: {z}\n\n**Location:** c/z.ts:1\n**Signature:** `(v: number): number`\n\n```typescript\n1\texport function num(v: number): number {{\n2\t  return v;\n3\t}}\n```\n"
        )
    );
    let list = node_text(project.path(), json!({ "symbol": "num" }));
    assert_eq!(
        list,
        format!(
            "**3 definitions named \"num\"**\n\nRe-query with `includeCode: true` to get every body in one call — no need to pick one first.\n\n- `num` (function) — a/x.ts:1 · id: {x}\n- `num` (function) — b/y.py:1 · id: {y}\n- `num` (function) — c/z.ts:1 · id: {z}"
        )
    );
}

/// The node id of the `kind` symbol `name` declared at `line` of `file`, by
/// the formula every index computes it with.
fn node_id(file: &str, kind: codegraph_core::types::NodeKind, name: &str, line: u32) -> String {
    codegraph_core::node_id::generate_node_id(file, kind, name, line)
}

/// [`node_id`] of a function.
fn function_id(file: &str, name: &str, line: u32) -> String {
    node_id(file, codegraph_core::types::NodeKind::Function, name, line)
}

/// The answer texts of the hand-rolled server and of the rmcp handler to a
/// call of `tool` with `arguments`, neither an error.
fn both_texts(project: &Path, tool: &str, arguments: Value) -> [(&'static str, String); 2] {
    both_responses(project, &tool_request(tool, arguments))
        .map(|(server, response)| (server, answer_text(&response, server)))
}

/// Two TypeScript files that each define a function `run`, and a third that
/// defines `only_here`, the one symbol of its name.
fn index_two_runs_fixture() -> TestProject {
    index_fixture(&[
        (
            "src/a.ts",
            "export function run(): number {\n  return 1;\n}\n",
        ),
        (
            "src/b.ts",
            "export function run(): number {\n  return 2;\n}\n",
        ),
        (
            "src/only.ts",
            "export function only_here(): number {\n  return 3;\n}\n",
        ),
    ])
}

#[test]
fn a_search_answer_names_the_node_id_of_each_same_named_function() {
    let project = index_two_runs_fixture();
    let a = function_id("src/a.ts", "run", 1);
    let b = function_id("src/b.ts", "run", 1);
    for (server, text) in both_texts(
        project.path(),
        "codegraph_search",
        json!({ "query": "run" }),
    ) {
        for (id, file) in [(&a, "src/a.ts"), (&b, "src/b.ts")] {
            assert!(
                text.contains(&format!("### run (function) · id: {id}\n{file}:1\n")),
                "{server}: no id for the `run` of {file}:\n{text}"
            );
        }
    }
    for (server, text) in both_texts(
        project.path(),
        "codegraph_search",
        json!({ "query": "only_here" }),
    ) {
        assert!(
            text.contains("### only_here (function)\nsrc/only.ts:1\n"),
            "{server}: a name defined once names no id:\n{text}"
        );
        assert!(!text.contains(" · id: "), "{server}:\n{text}");
    }
}

#[test]
fn the_one_line_of_a_name_defined_twice_names_its_id() {
    let project = index_two_runs_fixture();
    let b = function_id("src/b.ts", "run", 1);
    for (server, text) in both_texts(
        project.path(),
        "codegraph_search",
        json!({ "query": "run", "limit": 1 }),
    ) {
        let heading = text
            .lines()
            .find(|line| line.starts_with("### run (function)"))
            .unwrap_or_else(|| panic!("{server}: no `run` line:\n{text}"));
        let (_, id) = heading
            .split_once(" · id: ")
            .unwrap_or_else(|| panic!("{server}: the only `run` line names no id:\n{text}"));
        assert!(
            [function_id("src/a.ts", "run", 1), b.clone()].contains(&id.to_string()),
            "{server}: {heading}"
        );
    }
    for (server, text) in both_texts(
        project.path(),
        "codegraph_node",
        json!({ "symbol": "run", "file": "src/b.ts" }),
    ) {
        assert!(
            text.starts_with(&format!(
                "## run (function) · id: {b}\n\n**Location:** src/b.ts:1\n"
            )),
            "{server}:\n{text}"
        );
    }
}

#[test]
fn a_name_shown_twice_in_one_answer_names_both_ids_though_defined_once() {
    // `import run` makes an import node named `run`; the function is the
    // name's only definition.
    let project = index_fixture(&[
        ("src/a.py", "def run():\n    return 1\n"),
        (
            "src/b.py",
            "import run\n\n\ndef main():\n    return run.run()\n",
        ),
    ]);
    let function = function_id("src/a.py", "run", 1);
    let import = node_id(
        "src/b.py",
        codegraph_core::types::NodeKind::Import,
        "run",
        1,
    );
    for (server, text) in both_texts(
        project.path(),
        "codegraph_search",
        json!({ "query": "run" }),
    ) {
        assert!(
            text.contains(&format!(
                "### run (function) · id: {function}\nsrc/a.py:1\n"
            )),
            "{server}:\n{text}"
        );
        assert!(
            text.contains(&format!("### run (import) · id: {import}\nsrc/b.py:1\n")),
            "{server}:\n{text}"
        );
        assert_eq!(text.matches(" · id: ").count(), 2, "{server}:\n{text}");
    }
}

/// A parameter node `run` beside `src/a.py`'s function, the kind of node a
/// framework resolver may add.
fn add_parameter_named_run(project: &Path) {
    let paths = codegraph_core::IndexPaths::resolve(project, None).unwrap();
    let _lease = codegraph_store::IndexLease::acquire_exclusive_existing(
        &paths,
        std::time::Instant::now() + std::time::Duration::from_secs(10),
        || false,
    )
    .expect("hold the index lease");
    let mut store = codegraph_store::Store::open(&paths.current_db()).expect("open the database");
    store
        .upsert_nodes(&[codegraph_core::types::Node {
            id: node_id(
                "src/c.py",
                codegraph_core::types::NodeKind::Parameter,
                "run",
                1,
            ),
            kind: codegraph_core::types::NodeKind::Parameter,
            name: "run".to_string(),
            qualified_name: "go::run".to_string(),
            file_path: "src/c.py".to_string(),
            language: codegraph_core::types::Language::Python,
            start_line: 1,
            end_line: 1,
            start_column: 7,
            end_column: 10,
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
            updated_at: 0,
        }])
        .expect("add the parameter node");
    store.restore_default_pragmas().expect("checkpoint");
}

#[test]
fn import_and_parameter_nodes_of_a_name_leave_its_one_function_without_an_id() {
    let with_import = index_fixture(&[
        ("src/a.py", "def run():\n    return 1\n"),
        ("src/b.py", "import run\n"),
    ]);
    let with_parameter = index_fixture(&[
        ("src/a.py", "def run():\n    return 1\n"),
        ("src/c.py", "def go(run):\n    return run\n"),
    ]);
    add_parameter_named_run(with_parameter.path());
    for (label, project) in [
        ("an import", &with_import),
        ("a parameter", &with_parameter),
    ] {
        for (server, text) in both_texts(
            project.path(),
            "codegraph_search",
            json!({ "query": "run", "kind": "function" }),
        ) {
            assert!(
                text.contains("### run (function)\nsrc/a.py:1\n"),
                "{label}, {server}:\n{text}"
            );
            assert!(!text.contains(" · id: "), "{label}, {server}:\n{text}");
        }
        for (server, text) in both_texts(
            project.path(),
            "codegraph_node",
            json!({ "symbol": "run", "file": "src/a.py" }),
        ) {
            assert!(
                text.starts_with("## run (function)\n\n**Location:** src/a.py:1\n"),
                "{label}, {server}:\n{text}"
            );
        }
    }
}

#[test]
fn a_symbol_map_and_an_impact_answer_name_the_ids_of_same_named_methods() {
    let project = index_fixture(&[(
        "src/two.ts",
        "export class First {\n  run(): number {\n    return 1;\n  }\n}\n\nexport class Second {\n  run(): number {\n    return 2;\n  }\n}\n",
    )]);
    let method = |line| {
        node_id(
            "src/two.ts",
            codegraph_core::types::NodeKind::Method,
            "run",
            line,
        )
    };
    let (first, second) = (method(2), method(8));
    for (server, text) in both_texts(
        project.path(),
        "codegraph_node",
        json!({ "file": "src/two.ts", "symbolsOnly": true }),
    ) {
        for (id, line) in [(&first, 2), (&second, 8)] {
            assert!(
                text.lines().any(|l| l.starts_with("- `run` (method)")
                    && l.ends_with(&format!(" — :{line} · id: {id}"))),
                "{server}: no id for the `run` at line {line}:\n{text}"
            );
        }
        assert!(
            text.lines()
                .any(|l| l.starts_with("- `First` (class)") && l.ends_with(" — :1")),
            "{server}: `First` names no id:\n{text}"
        );
    }
    for (server, text) in both_texts(
        project.path(),
        "codegraph_impact",
        json!({ "symbol": "run" }),
    ) {
        for (id, line) in [(&first, 2), (&second, 8)] {
            assert!(
                text.contains(&format!("run:{line} (id: {id})")),
                "{server}: no id for the `run` at line {line}:\n{text}"
            );
        }
    }
}

#[test]
fn an_explore_answer_names_no_node_id() {
    let project = index_two_runs_fixture();
    for (server, text) in both_texts(
        project.path(),
        "codegraph_explore",
        json!({ "query": "run" }),
    ) {
        assert!(text.contains("run"), "{server}:\n{text}");
        assert!(!text.contains(" · id: "), "{server}:\n{text}");
        assert!(!text.contains("(id: "), "{server}:\n{text}");
    }
}

/// The result of one `codegraph_files` call on `project`.
fn files_result(project: &Path, mut arguments: Value) -> Value {
    arguments["projectPath"] = json!("/placeholder");
    let response = roundtrip(
        project,
        json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": { "name": "codegraph_files", "arguments": arguments }
        }),
    );
    response["result"].clone()
}

/// A monorepo indexed from its sources, with its manifests written beside
/// them: two members that name a package, a folder none names, and a root
/// `package.json` that names nothing (upstream `owning-package.test.ts`).
fn index_monorepo_fixture() -> TestProject {
    let project = index_fixture(&[
        (
            "apps/api/src/handler.ts",
            "export function handler() { return 1; }\n",
        ),
        (
            "apps/web/src/view.ts",
            "export function view() { return 2; }\n",
        ),
        ("scripts/tool.ts", "export function tool() { return 3; }\n"),
    ]);
    for (rel, manifest) in [
        ("package.json", "{\"private\":true}"),
        ("apps/api/package.json", "{\"name\":\"@acme/api\"}"),
        ("apps/web/package.json", "{\"name\":\"@acme/web\"}"),
    ] {
        fs::write(project.path().join(rel), manifest).unwrap();
    }
    project
}

#[test]
fn files_format_package_sections_the_files_by_package_the_unowned_last() {
    let project = index_monorepo_fixture();
    let result = files_result(
        project.path(),
        json!({ "format": "package", "includeMetadata": false }),
    );
    assert_ne!(result["isError"], json!(true), "{result}");
    assert_eq!(
        result["content"][0]["text"],
        json!(
            [
                "## Files by Package (3 files, 2 packages)",
                "",
                "### @acme/api in apps/api (1 file)",
                "- apps/api/src/handler.ts",
                "",
                "### @acme/web in apps/web (1 file)",
                "- apps/web/src/view.ts",
                "",
                "### no owning package (1 file)",
                "- scripts/tool.ts",
                "",
            ]
            .join("\n")
        ),
        "{result}"
    );
}

#[test]
fn files_format_package_shows_metadata_and_finds_the_manifest_above_a_path_filter() {
    let project = index_monorepo_fixture();
    let result = files_result(
        project.path(),
        json!({ "format": "package", "path": "apps/api/src" }),
    );
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    assert!(
        text.starts_with(
            "## Files by Package (1 file, 1 package)\n\n### @acme/api in apps/api (1 file)\n- apps/api/src/handler.ts (typescript, "
        ),
        "{result}"
    );
    assert!(!text.contains("no owning package"), "{result}");
}

#[test]
fn files_with_an_unknown_format_is_an_error_naming_the_formats() {
    let project = index_monorepo_fixture();
    let result = files_result(project.path(), json!({ "format": "bogus" }));
    assert_eq!(result["isError"], json!(true), "{result}");
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    assert!(
        text.contains("\"bogus\"") && text.contains("tree, flat, grouped, package"),
        "{result}"
    );
}

/// An empty format, like an absent or null one, asks for the tree, as colby's
/// `args.format || 'tree'` does.
#[test]
fn files_with_an_empty_or_null_format_lists_the_tree() {
    let project = index_monorepo_fixture();
    let tree = files_result(project.path(), json!({ "includeMetadata": false }));
    assert_ne!(tree["isError"], json!(true), "{tree}");
    assert!(
        tree["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .starts_with("## Project Structure (3 files)"),
        "{tree}"
    );
    for format in [Value::Null, json!("")] {
        let result = files_result(
            project.path(),
            json!({ "format": format, "includeMetadata": false }),
        );
        assert_ne!(result["isError"], json!(true), "format {format}: {result}");
        assert_eq!(result["content"], tree["content"], "format {format}");
    }
}

#[test]
fn files_with_a_format_that_is_no_known_name_is_an_error() {
    let project = index_monorepo_fixture();
    for format in [json!(7), json!(false), json!("bogus")] {
        let result = files_result(project.path(), json!({ "format": format }));
        assert_eq!(result["isError"], json!(true), "format {format}: {result}");
        assert_eq!(
            result["content"][0]["text"],
            json!(format!(
                "Error: Unknown format {format}: use one of tree, flat, grouped, package."
            )),
            "format {format}"
        );
    }
}

#[test]
fn node_file_view_marks_a_test_file_in_its_header() {
    let project = index_fixture(&[
        ("src/app.ts", "export function app() { return 1; }\n"),
        (
            "src/app.test.ts",
            "import { app } from \"./app\";\napp();\n",
        ),
    ]);
    for symbols_only in [true, false] {
        let test = node_text(
            project.path(),
            json!({ "file": "src/app.test.ts", "symbolsOnly": symbols_only }),
        );
        assert!(
            test.starts_with("**src/app.test.ts** · test file — "),
            "symbolsOnly {symbols_only}:\n{test}"
        );
        let source = node_text(
            project.path(),
            json!({ "file": "src/app.ts", "symbolsOnly": symbols_only }),
        );
        assert!(
            source.starts_with("**src/app.ts** — ") && !source.contains("test file"),
            "symbolsOnly {symbols_only}:\n{source}"
        );
    }
}
