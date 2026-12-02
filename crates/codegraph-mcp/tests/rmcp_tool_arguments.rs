//! A `tools/call` whose `arguments` is not an object is a malformed request:
//! the server answers it with invalid params and runs no tool (upstream
//! #2981, fd57eaaa).
//!
//! rmcp read the arguments into an object before the handler saw the call,
//! so a string, number, boolean or array came back as "method not found"
//! (`-32601`, message `tools/call`), and so did `""`, which a client sends
//! for no arguments. The hand-rolled server (a session at a root too broad
//! for live services) handed any value on to the tool.
//!
//! Missing, `null`, `""` and `{}` arguments mean none; any other value is
//! answered like `reference/golden/mcp/error_non_object_arguments.json`. The
//! cases run through an rmcp session over an in-memory stream (a daemon's
//! session), the blocking session adapter (an adopted project's session) and
//! the hand-rolled server.

#[path = "support/parity.rs"]
mod parity;

use std::io::{BufRead, BufReader, Cursor, Write};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use codegraph_mcp::McpServer;
use parity::{setup_mini_project, workspace_root};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

/// How long a test waits for a reply a working server gives at once.
const WITHIN: Duration = Duration::from_secs(20);

/// The golden fixture's request and response.
fn golden() -> (Value, Value) {
    let path = workspace_root().join("reference/golden/mcp/error_non_object_arguments.json");
    let entry: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    (entry["request"].clone(), entry["response"].clone())
}

fn call(id: i64, tool: &str, arguments: Option<Value>) -> Value {
    let mut params = json!({ "name": tool });
    if let Some(arguments) = arguments {
        params["arguments"] = arguments;
    }
    json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params })
}

fn initialize() -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": { "name": "tool-arguments", "version": "0" }
    }})
}

fn initialized() -> Value {
    json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
}

/// Each request, and whether it must be refused as invalid params (`true`)
/// or run its tool (`false`).
fn cases() -> Vec<(Value, bool)> {
    let mut cases = vec![(golden().0, true)];
    let malformed = [
        ("codegraph_explore", json!("alpha")),
        ("codegraph_explore", json!(42)),
        ("codegraph_explore", json!(true)),
        ("codegraph_explore", json!([1])),
        ("codegraph_explore", json!([{ "query": "q" }])),
        ("codegraph_status", json!([1])),
        ("codegraph_status", json!(42)),
        ("codegraph_status", json!(true)),
    ];
    for (id, (tool, arguments)) in (20_i64..).zip(malformed) {
        cases.push((call(id, tool, Some(arguments)), true));
    }
    let empty = [Some(json!("")), Some(Value::Null), Some(json!({})), None];
    for (id, arguments) in (40_i64..).zip(empty) {
        cases.push((call(id, "codegraph_status", arguments), false));
    }
    let search = call(50, "codegraph_search", Some(json!({ "query": "add" })));
    cases.push((search, false));
    cases
}

/// Check every reply against its case; panic listing each wrong one.
fn judge(server: &str, cases: &[(Value, bool)], replies: &[Value]) {
    let (_, golden_response) = golden();
    let mut wrong = Vec::new();
    for ((request, refused), reply) in cases.iter().zip(replies) {
        let right = if *refused {
            reply["id"] == request["id"]
                && reply["error"]["code"] == golden_response["error"]["code"]
                && reply["error"]["message"] == golden_response["error"]["message"]
                && reply.get("result").is_none()
        } else {
            reply["result"]["content"].is_array() && reply["result"]["isError"] != json!(true)
        };
        if !right {
            let want = if *refused {
                "invalid params"
            } else {
                "a tool result"
            };
            wrong.push(format!("{} (want {want}): {reply}", request["params"]));
        }
    }
    assert!(
        wrong.is_empty(),
        "{server} answered {} of {} calls wrongly:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
}

fn is_reply_to(value: &Value, id: &Value) -> bool {
    value.get("method").is_none() && value.get("id") == Some(id)
}

/// One reply per request, through an rmcp session over an in-memory stream,
/// each request sent once the reply to the one before it has arrived.
fn over_rmcp_session(project: &Path, requests: Vec<Value>) -> Vec<Value> {
    let project = project.to_path_buf();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async move {
        let (client, server) = tokio::io::duplex(1 << 20);
        let served = tokio::spawn(codegraph_mcp::rmcp_session::serve_session_rmcp_async(
            server, project,
        ));
        let (read, mut write) = tokio::io::split(client);
        let mut lines = tokio::io::BufReader::new(read).lines();
        let mut replies = Vec::new();
        for request in std::iter::once(initialize()).chain(requests) {
            write
                .write_all(format!("{request}\n").as_bytes())
                .await
                .unwrap();
            write.flush().await.unwrap();
            loop {
                let line = tokio::time::timeout(WITHIN, lines.next_line())
                    .await
                    .unwrap_or_else(|_| panic!("no reply to {request} within {WITHIN:?}"))
                    .unwrap()
                    .unwrap_or_else(|| panic!("the session ended before replying to {request}"));
                let value: Value = serde_json::from_str(&line).unwrap();
                if is_reply_to(&value, &request["id"]) {
                    replies.push(value);
                    break;
                }
            }
            if request["method"] == "initialize" {
                let notification = format!("{}\n", initialized());
                write.write_all(notification.as_bytes()).await.unwrap();
            }
        }
        drop(write);
        drop(lines);
        let _ = tokio::time::timeout(WITHIN, served).await;
        replies.split_off(1)
    })
}

/// The same through the blocking adapter, over OS pipes.
fn over_blocking_session(project: &Path, requests: Vec<Value>) -> Vec<Value> {
    let (session_in, mut to_session) = std::io::pipe().unwrap();
    let (from_session, session_out) = std::io::pipe().unwrap();
    let project = project.to_path_buf();
    let (done_tx, done) = mpsc::channel();
    std::thread::spawn(move || {
        let served = codegraph_mcp::rmcp_session::serve_session_rmcp(
            BufReader::new(session_in),
            session_out,
            project,
        );
        let _ = done_tx.send(served.map_err(|error| format!("{error:#}")));
    });
    let (line_tx, lines) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(from_session).lines() {
            let Ok(line) = line else { return };
            if line_tx.send(line).is_err() {
                return;
            }
        }
    });
    let mut replies = Vec::new();
    for request in std::iter::once(initialize()).chain(requests) {
        writeln!(to_session, "{request}").unwrap();
        to_session.flush().unwrap();
        loop {
            let line = lines.recv_timeout(WITHIN).unwrap_or_else(|_| {
                panic!(
                    "no reply to {request} within {WITHIN:?}; session: {:?}",
                    done.try_recv()
                )
            });
            let value: Value = serde_json::from_str(&line).unwrap();
            if is_reply_to(&value, &request["id"]) {
                replies.push(value);
                break;
            }
        }
        if request["method"] == "initialize" {
            writeln!(to_session, "{}", initialized()).unwrap();
        }
    }
    drop(to_session);
    let _ = done.recv_timeout(WITHIN);
    replies.split_off(1)
}

/// The same through the hand-rolled server's loop.
fn over_hand_rolled(project: &Path, requests: Vec<Value>) -> Vec<Value> {
    let input: String = [initialize(), initialized()]
        .into_iter()
        .chain(requests.iter().cloned())
        .map(|line| format!("{line}\n"))
        .collect();
    let mut out = Vec::new();
    let _ended = McpServer::new(Some(project.to_path_buf()))
        .run_until_adoption(Cursor::new(input.into_bytes()), &mut out)
        .unwrap();
    let written: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    requests
        .iter()
        .map(|request| {
            written
                .iter()
                .find(|value| is_reply_to(value, &request["id"]))
                .cloned()
                .unwrap_or_else(|| panic!("no reply to {request}"))
        })
        .collect()
}

fn requests(cases: &[(Value, bool)]) -> Vec<Value> {
    cases.iter().map(|(request, _)| request.clone()).collect()
}

#[test]
fn an_rmcp_session_answers_non_object_arguments_with_invalid_params() {
    let project = setup_mini_project();
    let cases = cases();
    let replies = over_rmcp_session(project.path(), requests(&cases));
    judge("the rmcp session", &cases, &replies);
}

#[test]
fn the_blocking_session_adapter_answers_non_object_arguments_with_invalid_params() {
    let project = setup_mini_project();
    let cases = cases();
    let replies = over_blocking_session(project.path(), requests(&cases));
    judge("the blocking session adapter", &cases, &replies);
}

#[test]
fn the_hand_rolled_server_answers_non_object_arguments_with_invalid_params() {
    let project = setup_mini_project();
    let cases = cases();
    let replies = over_hand_rolled(project.path(), requests(&cases));
    judge("the hand-rolled server", &cases, &replies);
}

/// `""` means no arguments: through an rmcp session each such call gets the
/// answer of the same call without `arguments`, byte for byte but the id,
/// shaped the same way for the peer (no `resultType` for one that negotiated
/// a version before 2026-07-28). The tools give the same answer twice: a file
/// listing, a tool error and an unknown tool.
#[test]
fn an_rmcp_session_answers_empty_string_arguments_as_none() {
    let project = setup_mini_project();
    let tools = [
        "codegraph_files",
        "codegraph_search",
        "codegraph_not_a_tool",
    ];
    let mut requests = Vec::new();
    for (id, tool) in (60_i64..).step_by(2).zip(tools) {
        requests.push(call(id, tool, None));
        requests.push(call(id + 1, tool, Some(json!(""))));
    }
    let replies = over_rmcp_session(project.path(), requests);
    for (tool, pair) in tools.iter().zip(replies.chunks(2)) {
        let [without, empty] = pair else {
            panic!("two replies per tool: {pair:?}")
        };
        let mut empty = empty.clone();
        empty["id"] = without["id"].clone();
        assert_eq!(&empty, without, "{tool}: \"\" answered unlike no arguments");
    }
    assert!(
        replies[0]["result"].get("resultType").is_none(),
        "the session negotiated 2025-06-18: {}",
        replies[0]
    );
}
