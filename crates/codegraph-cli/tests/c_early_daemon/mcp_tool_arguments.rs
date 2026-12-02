//! A `tools/call` whose `arguments` is not an object is answered with invalid
//! params by every server a host reaches, and runs no tool (upstream #2981,
//! fd57eaaa).
//!
//! rmcp read the arguments into an object before the handler saw the call, so
//! a string, number, boolean or array, and `""` too, came back from the stdio
//! server as "method not found" (`-32601`, message `tools/call`). This drives
//! the real servers: a direct stdio session, (Unix) a session proxied to the
//! project's daemon, whose own session answers the forwarded call, and the
//! streamable-HTTP server. Missing, `null`, `""` and `{}` arguments mean none.
//! The handler-level cases are in `crates/codegraph-mcp/tests/rmcp_tool_arguments.rs`.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::session_harness::{ANSWER_WITHIN, Scratch, Session, command, indexed_mini};

const INVALID_PARAMS: i64 = -32602;
const NOT_AN_OBJECT: &str = "tools/call arguments must be an object";

/// Arguments that are not an object, with the tool each is sent to.
fn malformed() -> Vec<(&'static str, Value)> {
    vec![
        ("codegraph_explore", json!("alpha")),
        ("codegraph_explore", json!(42)),
        ("codegraph_status", json!(true)),
        ("codegraph_status", json!([1])),
        ("codegraph_explore", json!([{ "query": "q" }])),
    ]
}

fn is_invalid_params(reply: &Value) -> bool {
    reply["error"]["code"] == json!(INVALID_PARAMS)
        && reply["error"]["message"] == json!(NOT_AN_OBJECT)
        && reply.get("result").is_none()
}

fn is_tool_result(reply: &Value) -> bool {
    reply["result"]["content"].is_array() && reply["result"]["isError"] != json!(true)
}

/// The malformed calls get invalid params; `""`, `null`, no arguments and an
/// object still run their tool. Every call is made before any is judged, so a
/// failure lists all the wrong answers.
fn check(mut call: impl FnMut(i64, &str, Option<Value>) -> Value) {
    let mut wrong = Vec::new();
    for (id, (tool, arguments)) in (10_i64..).zip(malformed()) {
        let reply = call(id, tool, Some(arguments.clone()));
        if !is_invalid_params(&reply) {
            wrong.push(format!(
                "{tool} with {arguments} (want {INVALID_PARAMS}): {reply}"
            ));
        }
    }
    let empty = [Some(json!("")), Some(Value::Null), Some(json!({})), None];
    for (id, arguments) in (20_i64..).zip(empty) {
        let label = arguments
            .as_ref()
            .map_or_else(|| "no arguments".to_string(), Value::to_string);
        let reply = call(id, "codegraph_status", arguments);
        if !is_tool_result(&reply) {
            wrong.push(format!(
                "codegraph_status with {label} (want a result): {reply}"
            ));
        }
    }
    let reply = call(30, "codegraph_search", Some(json!({ "query": "add" })));
    if !is_tool_result(&reply) {
        wrong.push(format!(
            "codegraph_search with an object (want a result): {reply}"
        ));
    }
    assert!(wrong.is_empty(), "wrong answers:\n{}", wrong.join("\n"));
}

fn session_for(scratch: &Scratch, project: &Path, no_daemon: bool, label: &str) -> Session {
    let mut command = command(scratch);
    command
        .args(["serve", "--mcp", "--path"])
        .arg(project)
        .env("RUST_LOG", "codegraph=debug");
    if no_daemon {
        command.env("CODEGRAPH_NO_DAEMON", "1");
    }
    Session::start(command, scratch, label)
}

#[test]
fn a_direct_session_answers_non_object_arguments_with_invalid_params() {
    let scratch = Scratch::new("args-direct");
    let project = indexed_mini(&scratch, "mini");
    let mut session = session_for(&scratch, &project, true, "direct");
    session.handshake();
    check(|id, tool, arguments| session.call(id, tool, arguments));
    assert!(session.finish().success());
}

#[cfg(unix)]
#[test]
fn a_proxied_session_gets_the_same_answers_from_the_daemon() {
    let scratch = Scratch::new("args-proxy");
    let project = indexed_mini(&scratch, "mini");
    let _daemon = crate::session_harness::ProjectDaemon::start(&project, &scratch);
    let mut session = session_for(&scratch, &project, false, "proxied");
    session.handshake();
    check(|id, tool, arguments| session.call(id, tool, arguments));
    let stderr = session.stderr();
    assert!(
        stderr.contains("attaching to existing daemon (warm)")
            && !stderr.contains("falling back to direct"),
        "the session was not proxied to the daemon:\n{stderr}"
    );
    assert!(session.finish().success());
}

/// `serve --http` pinned to a project, on a free loopback port.
struct HttpServer {
    child: Child,
    addr: String,
    log: PathBuf,
}

impl HttpServer {
    fn start(scratch: &Scratch, project: &Path) -> Self {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let addr = format!("127.0.0.1:{port}");
        let log = scratch.path().join("http.stderr.log");
        let child = command(scratch)
            .args(["serve", "--http", "--path"])
            .arg(project)
            .args(["--http-addr", &addr])
            .env("CODEGRAPH_NO_DAEMON", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .expect("spawn serve --http");
        let mut server = Self { child, addr, log };
        let deadline = Instant::now() + ANSWER_WITHIN;
        while TcpStream::connect(&server.addr).is_err() {
            assert!(
                server.child.try_wait().unwrap().is_none(),
                "serve --http exited:\n{}",
                server.stderr()
            );
            assert!(
                Instant::now() < deadline,
                "serve --http did not listen within {ANSWER_WITHIN:?}:\n{}",
                server.stderr()
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        server
    }

    fn stderr(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// POST one JSON-RPC request to `/mcp`; the JSON body of the answer.
    fn call(&self, id: i64, tool: &str, arguments: Option<Value>) -> Value {
        let mut params = json!({ "name": tool });
        if let Some(arguments) = arguments {
            params["arguments"] = arguments;
        }
        let body = json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params })
            .to_string();
        let mut stream = TcpStream::connect(&self.addr).unwrap();
        stream.set_read_timeout(Some(ANSWER_WITHIN)).unwrap();
        write!(
            stream,
            "POST /mcp HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\n\
             Accept: application/json, text/event-stream\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            self.addr,
            body.len()
        )
        .unwrap();
        let mut response = String::new();
        let _ = stream.read_to_string(&mut response);
        // A one-chunk body, chunked or not, is the text from its first `{` to
        // its last `}`.
        let json = response
            .find('{')
            .zip(response.rfind('}'))
            .and_then(|(start, end)| serde_json::from_str(&response[start..=end]).ok());
        json.unwrap_or_else(|| panic!("no JSON body in the answer to id {id}:\n{response}"))
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn the_http_server_answers_non_object_arguments_with_invalid_params() {
    let scratch = Scratch::new("args-http");
    let project = indexed_mini(&scratch, "mini");
    let server = HttpServer::start(&scratch, &project);
    check(|id, tool, arguments| server.call(id, tool, arguments));
    assert!(!server.stderr().contains("panicked"), "{}", server.stderr());
}
