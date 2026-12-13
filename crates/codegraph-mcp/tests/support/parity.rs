//! Behavioral-parity harness.
//!
//! Runs one MCP request through the rmcp transport and returns the parsed
//! response `Value`, then structurally compares it against the GOLDEN response.
//! This is how "rmcp reproduces the golden" is PROVEN across the
//! [`GOLDEN_FIXTURES`] rather than asserted:
//! - [`run_rmcp_stdio`] drives the `CodeGraphHandler` over a `tokio::io::duplex`
//!   pair with a real rmcp client — exercising rmcp's REAL framing, NOT direct
//!   method calls.
//! - [`assert_parity`] applies the SAME structural comparison the golden suite
//!   uses (type/isError/sorted-text-lines for tool results; names+order+schema
//!   for tools/list; capabilities/serverInfo.name/instructions + negotiated
//!   protocolVersion for initialize). The BASELINE is the golden JSON itself.
//!
//! Included via `#[path]` by the parity tests; not a standalone test binary.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use codegraph_mcp::rmcp_handler::CodeGraphHandler;
use rmcp::ServiceExt;
use rmcp::model::{
    CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation,
    PaginatedRequestParams, ProtocolVersion,
};
use serde_json::{Value, json};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("workspace root")
}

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

/// Owns a temp project dir and removes it on drop.
pub struct TestProject {
    path: PathBuf,
}

impl Drop for TestProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

impl TestProject {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn from_path(path: PathBuf) -> Self {
        Self { path }
    }
}

/// Materialize the indexed mini project on disk (golden DB + fixture sources),
/// identical to `golden_mcp.rs::setup_mini_project`.
pub fn setup_mini_project() -> TestProject {
    let root = workspace_root();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let base = std::env::temp_dir().join(format!(
        "cg-mcp-parity-{}-{nanos}-{seq}",
        std::process::id()
    ));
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

/// Rewrite a fixture request's `projectPath` argument to the temp project.
pub fn rewrite_project(project: &Path, request: &mut Value) {
    if let Some(args) = request
        .get_mut("params")
        .and_then(|p| p.get_mut("arguments"))
        && let Some(obj) = args.as_object_mut()
        && obj.contains_key("projectPath")
    {
        obj.insert("projectPath".to_string(), json!(project.to_str().unwrap()));
    }
}

/// An rmcp client that requests protocolVersion 2024-11-05 (the golden's
/// initialize request), so negotiation lands on 2024-11-05 for parity.
pub fn golden_client() -> ClientConfig {
    client_named("golden")
}

/// [`golden_client`] under another `clientInfo.name`.
pub fn client_named(name: &str) -> ClientConfig {
    ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new(name, "0"),
    )
    .with_protocol_version(ProtocolVersion::V_2024_11_05)
}

/// The `clientInfo.name` an `initialize` request frame gives, if any.
fn client_name_of(request: &Value) -> Option<&str> {
    request["params"]["clientInfo"]["name"].as_str()
}

/// Run one JSON-RPC request frame through the NEW rmcp `CodeGraphHandler` over a
/// real `tokio::io::duplex` transport driven by an rmcp client — exercising
/// rmcp's REAL wire framing, NOT direct method calls. The client is named as
/// an `initialize` frame names it, and `golden` otherwise.
///
/// Returns a response `Value` shaped like the old server's `{result: ...}` /
/// `{error: ...}` envelope so [`assert_parity`] can compare the two.
pub fn run_rmcp_stdio(project: &Path, request: Value) -> Value {
    let client = client_name_of(&request).unwrap_or("golden").to_string();
    run_rmcp_stdio_as(project, &client, request)
}

/// [`run_rmcp_stdio`] with an rmcp client named `client`: the request is sent
/// once that client's `initialize` handshake is done.
pub fn run_rmcp_stdio_as(project: &Path, client: &str, mut request: Value) -> Value {
    rewrite_project(project, &mut request);
    let project = project.to_path_buf();
    let client = client_named(client);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async move { run_rmcp_stdio_async(&project, client, request).await })
}

async fn run_rmcp_stdio_async(project: &Path, client: ClientConfig, request: Value) -> Value {
    let (client_io, server_io) = tokio::io::duplex(1024 * 1024);

    let handler = CodeGraphHandler::new(Some(project.to_path_buf()));
    let server_task = tokio::spawn(async move {
        let running = handler.serve(server_io).await?;
        running.waiting().await?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    });

    // rmcp NEGOTIATES protocolVersion against the client's request; a default
    // `()` client requests LATEST and would negotiate to LATEST. `golden_client`
    // requests 2024-11-05 (what the golden initialize sends), so it negotiates to
    // 2024-11-05 — parity with the hand-rolled server.
    let client = client
        .serve(client_io)
        .await
        .expect("rmcp client handshake");

    let method = request["method"].as_str().unwrap_or("");
    let id = request.get("id").cloned().unwrap_or(Value::Null);

    let response = match method {
        "initialize" => {
            let info = client.peer_info().expect("server info negotiated");
            let result = serde_json::to_value(&*info).expect("serialize server info");
            json!({ "jsonrpc": "2.0", "id": id, "result": result })
        }
        "tools/list" => {
            let listed = client
                .list_tools(Some(PaginatedRequestParams::default()))
                .await
                .expect("list_tools");
            let result = serde_json::to_value(&listed).expect("serialize tools list");
            json!({ "jsonrpc": "2.0", "id": id, "result": result })
        }
        "tools/call" => {
            let params = &request["params"];
            let name = params["name"].as_str().unwrap_or("").to_string();
            let arguments = params.get("arguments").and_then(Value::as_object).cloned();
            let mut call = CallToolRequestParams::new(name);
            if let Some(map) = arguments {
                call = call.with_arguments(map);
            }
            match client.call_tool(call).await {
                Ok(result) => {
                    let result = serde_json::to_value(&result).expect("serialize tool result");
                    json!({ "jsonrpc": "2.0", "id": id, "result": result })
                }
                Err(err) => {
                    // rmcp surfaces a McpError; re-shape into the JSON-RPC error
                    // envelope the golden fixtures use for unknown-tool.
                    let (code, message) = error_code_message(&err);
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": code, "message": message },
                    })
                }
            }
        }
        other => panic!("parity harness does not drive method {other:?}"),
    };

    let _ = client.cancel().await;
    let _ = server_task.await;
    response
}

/// Extract the JSON-RPC error code + message from an rmcp service error, so an
/// unknown-tool `-32602` maps back to the golden error envelope.
fn error_code_message(err: &rmcp::ServiceError) -> (i64, String) {
    match err {
        rmcp::ServiceError::McpError(data) => (i64::from(data.code.0), data.message.to_string()),
        other => (-32603, other.to_string()),
    }
}

// === Structural parity assertions (reused from golden_mcp.rs) ================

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

fn normalized_lines(t: &str) -> Vec<String> {
    let mut lines: Vec<String> = t
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| normalize_header_line(l.to_string()))
        .collect();
    lines.sort();
    lines
}

/// Assert an `initialize` answer's `serverInfo` names the server for hosts:
/// title `CodeGraph` and exactly one icon, an embedded SVG with only `src` and
/// `mimeType`. `sizes` stays off: an SDK that typed it as a string fails the
/// whole handshake on the array form the spec settled on.
pub fn assert_server_brand(server_info: &Value, ctx: &str) {
    assert_eq!(
        server_info["title"],
        json!("CodeGraph"),
        "{ctx}: serverInfo.title"
    );
    let icons = server_info["icons"]
        .as_array()
        .unwrap_or_else(|| panic!("{ctx}: serverInfo.icons must be an array: {server_info}"));
    assert_eq!(icons.len(), 1, "{ctx}: exactly one icon: {server_info}");
    let icon = icons[0].as_object().expect("icon object");
    let mut keys: Vec<&str> = icon.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["mimeType", "src"], "{ctx}: icon keys");
    assert_eq!(
        icon["mimeType"],
        json!("image/svg+xml"),
        "{ctx}: icon mimeType"
    );
    let src = icon["src"].as_str().expect("icon src string");
    assert!(
        src.starts_with("data:image/svg+xml;base64,"),
        "{ctx}: icon src must be an embedded SVG: {src}"
    );
}

/// The `codegraph_status` line `line` with the values that follow the build
/// made placeholders: the engine that built the index and the one running.
/// The golden mini index records the CodeGraph version that captured it, but
/// the extraction version is the running one, so a release-please bump or an
/// extraction-version move would otherwise fail the golden;
/// [`assert_status_versions`] checks the values themselves.
pub fn normalize_status_versions(line: &str) -> String {
    for label in ["**Index built with:** ", "**Running CodeGraph:** "] {
        if line.starts_with(label) {
            return format!("{label}<version>");
        }
    }
    line.to_string()
}

/// The value of the status line that starts with `label`.
fn status_value<'a>(text: &'a str, label: &str, ctx: &str) -> &'a str {
    text.lines()
        .find_map(|line| line.strip_prefix(label))
        .unwrap_or_else(|| panic!("{ctx}: no `{label}` line:\n{text}"))
}

/// Assert the two version lines [`normalize_status_versions`] hides: the
/// index was built by the CodeGraph version the golden names, at the running
/// extraction version, and the running engine is this crate's version
/// (`CARGO_PKG_VERSION`, as `serverInfo.version` is) at that extraction
/// version.
pub fn assert_status_versions(golden: &str, actual: &str, ctx: &str) {
    let ev = codegraph_store::CURRENT_EXTRACTION_VERSION;
    let built = status_value(golden, "**Index built with:** ", ctx);
    let (built_by, _) = built
        .rsplit_once(" (extraction ")
        .unwrap_or_else(|| panic!("{ctx}: the golden's build line names its extraction: {built}"));
    assert_eq!(
        status_value(actual, "**Index built with:** ", ctx),
        format!("{built_by} (extraction {ev})"),
        "{ctx}: the build line names the golden index's builder at the running extraction version"
    );
    assert_eq!(
        status_value(actual, "**Running CodeGraph:** ", ctx),
        format!("v{} (extraction {ev})", env!("CARGO_PKG_VERSION")),
        "{ctx}: the running line names this crate's version and extraction version"
    );
}

/// Assert two response `Value`s are structurally equal for the given fixture,
/// using the SAME comparison `golden_mcp.rs` applies:
/// - initialize: negotiated protocolVersion + capabilities + serverInfo.name +
///   instructions match, the new response carries the server's title and icon
///   ([`assert_server_brand`]), and both equal the golden's.
/// - tools/list: tool names + order + inputSchema value-equality.
/// - tool results: content[0].type + isError + sorted non-empty text line-set.
/// - errors: error.code + error.message.
pub fn assert_parity(fixture: &str, old: &Value, new: &Value, ctx: &str) {
    // Error envelope (unknown tool).
    if !old["error"].is_null() || !new["error"].is_null() {
        assert_eq!(
            old["error"]["code"], new["error"]["code"],
            "{ctx}: error.code mismatch"
        );
        assert_eq!(
            old["error"]["message"], new["error"]["message"],
            "{ctx}: error.message mismatch"
        );
        return;
    }

    let old_result = &old["result"];
    let new_result = &new["result"];

    match fixture {
        "initialize" | "initialize_opencode" => {
            assert_eq!(
                old_result["protocolVersion"], new_result["protocolVersion"],
                "{ctx}: protocolVersion (negotiated) mismatch"
            );
            assert_eq!(
                old_result["capabilities"], new_result["capabilities"],
                "{ctx}: capabilities mismatch"
            );
            assert_eq!(
                old_result["serverInfo"]["name"], new_result["serverInfo"]["name"],
                "{ctx}: serverInfo.name mismatch"
            );
            assert_server_brand(&new_result["serverInfo"], ctx);
            for field in ["title", "icons"] {
                assert_eq!(
                    old_result["serverInfo"][field], new_result["serverInfo"][field],
                    "{ctx}: serverInfo.{field} mismatch"
                );
            }
            assert_eq!(
                old_result["instructions"], new_result["instructions"],
                "{ctx}: instructions must be byte-identical"
            );
        }
        "tools_list" => {
            let old_tools = old_result["tools"].as_array().expect("old tools array");
            let new_tools = new_result["tools"].as_array().expect("new tools array");
            let onames: Vec<&str> = old_tools
                .iter()
                .map(|t| t["name"].as_str().unwrap())
                .collect();
            let nnames: Vec<&str> = new_tools
                .iter()
                .map(|t| t["name"].as_str().unwrap())
                .collect();
            assert_eq!(onames, nnames, "{ctx}: tool names + order mismatch");
            for (o, n) in old_tools.iter().zip(new_tools.iter()) {
                assert_eq!(
                    o["inputSchema"], n["inputSchema"],
                    "{ctx}: inputSchema for {} mismatch",
                    o["name"]
                );
            }
        }
        _ => {
            // Tool-call result: structural line-set equality.
            let o = &old_result["content"][0];
            let n = &new_result["content"][0];
            assert_eq!(o["type"], n["type"], "{ctx}: content type mismatch");
            // Normalize isError: the hand-rolled ToolResult omits it on success
            // (None), while rmcp's CallToolResult::success sets Some(false) — both
            // mean "not an error". Only `true` is a real error signal.
            let is_err = |r: &Value| -> bool { r.get("isError") == Some(&json!(true)) };
            assert_eq!(
                is_err(old_result),
                is_err(new_result),
                "{ctx}: isError mismatch"
            );
            let ot = o["text"].as_str().unwrap_or("");
            let nt = n["text"].as_str().unwrap_or("");
            // Status has a documented DB-size diff; compare excluding that line,
            // with the version values made placeholders and checked apart.
            let (ol, nl) = if fixture == "codegraph_status" {
                assert_status_versions(ot, nt, ctx);
                let strip = |t: &str| -> Vec<String> {
                    let mut v: Vec<String> = t
                        .lines()
                        .filter(|l| !l.trim().is_empty())
                        .filter(|l| !l.starts_with("**Database size:**"))
                        .map(normalize_status_versions)
                        .collect();
                    v.sort();
                    v
                };
                (strip(ot), strip(nt))
            } else if fixture == "codegraph_explore" {
                let strip = |t: &str| -> Vec<String> {
                    let mut v: Vec<String> = t
                        .lines()
                        .filter(|l| !l.trim().is_empty())
                        .map(|l| normalize_header_line(l.to_string()))
                        .collect();
                    v.sort();
                    v
                };
                (strip(ot), strip(nt))
            } else {
                (normalized_lines(ot), normalized_lines(nt))
            };
            assert_eq!(
                ol, nl,
                "{ctx}: text line-set differs\nOLD:\n{ot}\n\nNEW:\n{nt}"
            );
        }
    }
}

pub fn load_golden(name: &str) -> (Value, Value) {
    let path = workspace_root()
        .join("reference/golden/mcp")
        .join(format!("{name}.json"));
    let raw = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {name}: {e}"));
    let entry: Value = serde_json::from_str(&raw).expect("golden json");
    (entry["request"].clone(), entry["response"].clone())
}

/// The golden MCP fixtures every serve path must reach parity with (L2
/// invariant set).
pub const GOLDEN_FIXTURES: [&str; 17] = [
    "initialize",
    "initialize_opencode",
    "tools_list",
    "codegraph_search",
    "codegraph_callers",
    "codegraph_callees",
    "codegraph_impact",
    "codegraph_node",
    "codegraph_node_1",
    "codegraph_status",
    "codegraph_files",
    "codegraph_files_1",
    "codegraph_files_2",
    "codegraph_explore",
    "codegraph_explore_one_symbol",
    "error_unknown_tool",
    "error_missing_arg",
];

// === What an OpenCode client reads ===========================================

/// The sentence an OpenCode client reads under the instructions' title,
/// upstream's `OPENCODE_SERVER_KEY_NOTE` (#3403).
pub const OPENCODE_KEY_NOTE: &str = "In OpenCode each tool's name starts with this server's key, so the tool names below begin with `codegraph_codegraph_`; if the server is registered under another key, that key replaces the first `codegraph_`.";

/// `clientInfo.name`s that are OpenCode's: the match ignores case and the
/// spaces around the name.
pub const OPENCODE_CLIENT_NAMES: [&str; 3] = ["opencode", "OpenCode", " opencode "];

/// `clientInfo.name`s that are not OpenCode's, the golden's among them: these
/// clients read the tool names as the tools are named.
pub const OTHER_CLIENT_NAMES: [&str; 4] = ["golden", "claude-code", "opencodex", "open code"];

/// A byte that can continue an identifier.
fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Each tool name written whole in `text`, not inside a longer identifier:
/// `codegraph_explore` in "call `codegraph_explore`", but not in
/// `codegraph_codegraph_explore`.
pub fn whole_tool_names(text: &str) -> Vec<&'static str> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    for name in codegraph_mcp::schemas::TOOL_NAMES {
        for (at, _) in text.match_indices(name) {
            let before = at.checked_sub(1).map(|index| bytes[index]);
            let after = bytes.get(at + name.len()).copied();
            if !before.is_some_and(is_name_byte) && !after.is_some_and(is_name_byte) {
                found.push(name);
            }
        }
    }
    found
}

/// `text` with the tool names an OpenCode client reads put back the way the
/// tools are named. The plain texts never write `codegraph_codegraph_`, so
/// this undoes the rewrite exactly.
fn without_opencode_names(text: &str) -> String {
    text.replace("codegraph_codegraph_", "codegraph_")
}

/// Assert `opencode` is the `plain` instructions as an OpenCode client reads
/// them: every tool named `codegraph_codegraph_<tool>`, none named the plain
/// way, [`OPENCODE_KEY_NOTE`] on its own paragraph under the title, and
/// nothing else changed, so the `codegraph` CLI commands read as they do for
/// every other client.
pub fn assert_opencode_instructions(plain: &str, opencode: &str, ctx: &str) {
    assert!(
        opencode.contains("codegraph_codegraph_explore"),
        "{ctx}: an OpenCode client must read codegraph_codegraph_explore:\n{opencode}"
    );
    assert_eq!(
        whole_tool_names(opencode),
        Vec::<&str>::new(),
        "{ctx}: no tool may be named the way other clients list it:\n{opencode}"
    );
    let (title, rest) = opencode
        .split_once('\n')
        .unwrap_or_else(|| panic!("{ctx}: instructions without a title line: {opencode}"));
    let rest = rest
        .strip_prefix(&format!("\n{OPENCODE_KEY_NOTE}\n"))
        .unwrap_or_else(|| {
            panic!("{ctx}: the server key note must follow the title line:\n{opencode}")
        });
    assert_eq!(
        without_opencode_names(&format!("{title}\n{rest}")),
        plain,
        "{ctx}: only the tool names and the note may differ from the plain instructions"
    );
    assert_eq!(
        opencode.matches("codegraph init").count(),
        plain.matches("codegraph init").count(),
        "{ctx}: the codegraph CLI commands stay as they are"
    );
}

/// Every description of a `tools/list` tool: the tool's and its parameters'.
fn descriptions_mut(tool: &mut Value) -> Vec<&mut Value> {
    let mut found = Vec::new();
    let Some(tool) = tool.as_object_mut() else {
        return found;
    };
    for (key, value) in tool.iter_mut() {
        match key.as_str() {
            "description" => found.push(value),
            "inputSchema" => {
                if let Some(properties) = value.get_mut("properties").and_then(Value::as_object_mut)
                {
                    for property in properties.values_mut() {
                        if let Some(description) = property.get_mut("description") {
                            found.push(description);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    found
}

/// Assert `opencode` is the `plain` `tools/list` tools as an OpenCode client
/// reads them: the same tools in the same order under the same names, every
/// description naming the tools `codegraph_codegraph_<tool>`, and nothing but
/// those names changed.
pub fn assert_opencode_tools(plain: &Value, opencode: &Value, ctx: &str) {
    let plain = plain.as_array().expect("plain tools array");
    let opencode = opencode.as_array().expect("OpenCode tools array");
    let names = |tools: &[Value]| -> Vec<String> {
        tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(
        names(opencode),
        names(plain),
        "{ctx}: each tool keeps its name; OpenCode adds the prefix itself"
    );
    let mut renamed = 0;
    for (plain_tool, opencode_tool) in plain.iter().zip(opencode) {
        let mut undone = opencode_tool.clone();
        for description in descriptions_mut(&mut undone) {
            let text = description.as_str().expect("a description is a string");
            assert_eq!(
                whole_tool_names(text),
                Vec::<&str>::new(),
                "{ctx}: {} names a tool the way other clients list it: {text}",
                plain_tool["name"]
            );
            if text.contains("codegraph_codegraph_") {
                renamed += 1;
            }
            *description = Value::String(without_opencode_names(text));
        }
        assert_eq!(
            &undone, plain_tool,
            "{ctx}: {} differs beyond the tool names in its descriptions",
            plain_tool["name"]
        );
    }
    assert!(
        renamed > 0,
        "{ctx}: the listed descriptions name tools, so an OpenCode client must read them renamed"
    );
}
