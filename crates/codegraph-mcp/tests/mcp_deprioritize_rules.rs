//! A deprioritize rule that globset cannot compile leaves every tool call
//! answering, over rmcp and over the hand-written server: each request opens
//! an engine of its own, and the engine loads the project's rules.
//!
//! The engine reads the rules from the project's `config.toml` unless
//! `APP_CONFIG` names another file, and finds the index through
//! `CODEGRAPH_DIR`; both come from the environment of the process that opens
//! the engine, and a developer's shell may set either. A test that changed
//! its own environment would race the other threads of the process, so the
//! one test here runs this test binary again, as a child process whose
//! environment holds neither, and the child opens the engines.

#[path = "support/parity.rs"]
mod parity;

use std::io::Cursor;
use std::path::Path;
use std::process::Command;

use codegraph_mcp::McpServer;
use serde_json::{Value, json};

/// Set to `1` in the child's environment: run the case itself.
const CHILD: &str = "CODEGRAPH_TEST_DEPRIO_CHILD";

/// The one test of this binary, which the child runs.
const TEST_NAME: &str = "a_rule_globset_cannot_compile_leaves_status_answering";

/// What the child prints once both servers have answered.
const CHILD_DONE: &str =
    "deprioritize child: codegraph_status answered over rmcp and the hand-written server";

#[test]
fn a_rule_globset_cannot_compile_leaves_status_answering() {
    if std::env::var(CHILD).as_deref() == Ok("1") {
        child();
        return;
    }
    let output = Command::new(std::env::current_exe().expect("the path of this test binary"))
        .args([TEST_NAME, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .env_remove("APP_CONFIG")
        .env_remove("CODEGRAPH_DIR")
        .output()
        .expect("run this test binary as a child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains(CHILD_DONE),
        "the child run failed ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
}

/// The mini project with one rule globset cannot compile, asked for
/// `codegraph_status` over rmcp and over the hand-written server.
fn child() {
    let project = parity::setup_mini_project();
    let paths = codegraph_core::IndexPaths::resolve(project.path(), None)
        .expect("the project's index paths");
    // Braces nested 90 deep that hold two elements and a comma on every level:
    // the glob parses, and its regex nests too deeply to compile.
    let rule = format!("{}a{}", "{a,b".repeat(90), "}".repeat(90));
    std::fs::write(
        paths.config_toml(),
        format!(
            "[app]\nname = \"deprioritize-rules\"\n\n[indexing]\ndeprioritize = [\"{rule}\"]\n"
        ),
    )
    .expect("write the project's config.toml");

    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": "codegraph_status", "arguments": {} }
    });
    assert_status(
        "rmcp",
        &parity::run_rmcp_stdio(project.path(), request.clone()),
    );
    assert_status(
        "the hand-written server",
        &roundtrip(project.path(), &request),
    );
    println!("{CHILD_DONE}");
}

/// One JSON-RPC frame through the hand-written server over in-memory stdio,
/// as `golden_mcp.rs` drives it.
fn roundtrip(project: &Path, request: &Value) -> Value {
    let input = format!("{}\n", serde_json::to_string(request).unwrap());
    let mut output = Vec::new();
    let mut server = McpServer::new(Some(project.to_path_buf()));
    server
        .run_until_adoption(Cursor::new(input.into_bytes()), &mut output)
        .expect("server run");
    let text = String::from_utf8(output).expect("utf8 output");
    let line = text.lines().next().expect("one response line");
    serde_json::from_str(line).expect("response json")
}

#[track_caller]
fn assert_status(server: &str, response: &Value) {
    let result = &response["result"];
    assert_ne!(result["isError"], json!(true), "{server}: {response}");
    let status = result["content"][0]["text"].as_str().unwrap_or_default();
    assert!(
        status.starts_with("## CodeGraph Status"),
        "{server}: {response}"
    );
}
