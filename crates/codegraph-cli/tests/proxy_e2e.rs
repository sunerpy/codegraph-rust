//! End-to-end test for T7: the local-handshake proxy.
//!
//! Spawns the REAL detached daemon into a temp indexed project (reusing the T2
//! spawn helper + `CARGO_BIN_EXE_codegraph`), then drives `run_proxy` over
//! in-memory pipes with an `initialize` -> `tools/list` -> `tools/call`
//! JSON-RPC sequence and asserts:
//!   (a) `initialize` + `tools/list` are answered LOCALLY (match this build's
//!       static constants),
//!   (b) the daemon hello line NEVER leaks into the host-facing output,
//!   (c) the `tools/call` (codegraph_search) round-trips a real result from the
//!       daemon,
//!   (d) `run_proxy` EXITS on host_in EOF (the whole drive is wrapped in a
//!       watchdog timeout so a hang fails loudly).

#![cfg(unix)]

use std::fs;
use std::io::{BufRead, BufReader, Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use codegraph_daemon::{
    ProxyOutcome, current_ppid, daemon_socket_path, is_process_alive, run_proxy,
    spawn_detached_daemon, unlock_project,
};
use interprocess::local_socket::traits::Stream as _;
use interprocess::local_socket::{GenericFilePath, Stream, ToFsName};
use serde_json::{Value, json};

#[path = "common/process.rs"]
mod process;
use process::process_is_gone_or_zombie;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codegraph"))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("codegraph-cli is under crates/")
        .to_path_buf()
}

fn mini_fixture() -> PathBuf {
    workspace_root().join("crates/codegraph-bench/fixtures/mini")
}

fn copy_tree(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_tree(&from, &to);
        } else {
            fs::copy(&from, &to).unwrap();
        }
    }
}

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "codegraph-proxy-e2e-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn indexed_project(label: &str) -> (TestDir, PathBuf) {
    let dir = TestDir::new(label);
    let project = dir.path().join("mini");
    copy_tree(&mini_fixture(), &project);
    let status = Command::new(bin())
        .args(["init", project.to_str().unwrap()])
        .status()
        .expect("run codegraph init");
    assert!(status.success(), "init failed for {}", project.display());
    (dir, project)
}

fn read_pid_from_hello(socket: &Path) -> Option<u32> {
    let name = socket.to_fs_name::<GenericFilePath>().ok()?;
    let stream = Stream::connect(name).ok()?;
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let value: Value = serde_json::from_str(line.trim()).ok()?;
    value.get("pid").and_then(Value::as_u64).map(|p| p as u32)
}

fn poll_for_daemon_pid(socket: &Path, timeout: Duration) -> Option<u32> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if socket.exists()
            && let Some(pid) = read_pid_from_hello(socket)
        {
            return Some(pid);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    None
}

fn kill_pid(pid: u32) {
    let _ = Command::new("kill").arg("-9").arg(pid.to_string()).status();
}

fn wait_until_gone(pid: u32, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if process_is_gone_or_zombie(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A `Write` sink backed by a shared buffer the test can inspect after
/// `run_proxy` consumes its `W` by value.
#[derive(Clone)]
struct SharedSink(Arc<Mutex<Vec<u8>>>);

impl Write for SharedSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Drive `run_proxy` on a worker thread with the three framed requests, bounded
/// by a hard timeout so a hang fails the test instead of wedging CI.
fn run_proxy_oneshot(
    socket: &Path,
    project: &Path,
    requests: &str,
    timeout: Duration,
) -> (ProxyOutcome, Vec<String>) {
    let buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink = SharedSink(Arc::clone(&buf));
    let host_in = Cursor::new(requests.to_string().into_bytes());
    let socket = socket.to_path_buf();
    let identity = codegraph_core::IndexPaths::resolve(project, None)
        .expect("resolve the project's identity")
        .project_identity()
        .to_string();
    let ppid = current_ppid();

    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let outcome = run_proxy(&socket, &identity, Some(ppid), host_in, sink);
        let _ = tx.send(outcome);
    });

    let outcome = rx
        .recv_timeout(timeout)
        .expect("run_proxy must exit on host_in EOF within the timeout (no hang)")
        .expect("run_proxy returned an error");
    handle.join().expect("proxy thread joins");

    let raw = buf.lock().unwrap().clone();
    let text = String::from_utf8(raw).expect("host output is utf8");
    let lines = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect();
    (outcome, lines)
}

#[test]
fn proxy_local_handshake_and_forwarded_tool_call() {
    let (_dir, project) = indexed_project("handshake");
    let socket = daemon_socket_path(&project).expect("resolve the v2 rendezvous socket identity");

    spawn_detached_daemon(&bin(), &project, false).expect("spawn detached daemon");
    let pid =
        poll_for_daemon_pid(&socket, Duration::from_millis(3000)).expect("daemon up with hello");
    assert!(is_process_alive(pid), "daemon pid {pid} alive");

    // initialize (id 1) -> tools/list (id 2) -> tools/call codegraph_search (id 3).
    let requests = format!(
        "{}\n{}\n{}\n",
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"e2e-test","version":"0"}}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
               "params":{"name":"codegraph_search","arguments":{"query":"add"}}}),
    );

    let (outcome, lines) = run_proxy_oneshot(&socket, &project, &requests, Duration::from_secs(20));
    assert_eq!(
        outcome,
        ProxyOutcome::Proxied,
        "proxy should report Proxied"
    );

    // (b) the daemon hello line must never appear in host output.
    for line in &lines {
        assert!(
            !line.contains("\"socketPath\""),
            "daemon hello leaked into host output: {line}"
        );
        let v: Value = serde_json::from_str(line).expect("each host line is JSON-RPC");
        // The hello carries `codegraph` + `pid` at top level with no jsonrpc id;
        // a real JSON-RPC reply always has an `id`.
        assert!(
            v.get("id").is_some(),
            "non-JSON-RPC line (hello?) leaked: {line}"
        );
    }

    let by_id = |want: i64| -> Value {
        lines
            .iter()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .find(|v| v.get("id").and_then(Value::as_i64) == Some(want))
            .unwrap_or_else(|| panic!("no response for id {want}: {lines:?}"))
    };

    // (a) initialize answered LOCALLY == this build's static constant.
    let init_resp = by_id(1);
    assert_eq!(
        init_resp["result"],
        codegraph_mcp::initialize_result(),
        "initialize must be answered locally from the static constant"
    );

    // (a) tools/list answered LOCALLY == this build's static visible tools.
    let list_resp = by_id(2);
    assert_eq!(
        list_resp["result"]["tools"],
        codegraph_mcp::schemas::visible_tool_definitions(),
        "tools/list must be answered locally from the static definitions"
    );

    // The suppressed daemon initialize reply must NOT produce a SECOND id:1.
    let id1_count = lines
        .iter()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|v| v.get("id").and_then(Value::as_i64) == Some(1))
        .count();
    assert_eq!(
        id1_count, 1,
        "the forwarded initialize reply must be suppressed"
    );

    // (c) the tools/call round-trips a real result from the daemon.
    let call_resp = by_id(3);
    assert!(
        call_resp.get("result").is_some(),
        "tools/call must return a result forwarded from the daemon: {call_resp}"
    );
    let content = &call_resp["result"]["content"];
    assert!(
        content.is_array(),
        "forwarded tools/call result has MCP content: {call_resp}"
    );

    // TEARDOWN.
    kill_pid(pid);
    wait_until_gone(pid, Duration::from_secs(5));
    unlock_project(&project);
}

/// Send `requests` to a direct `serve --mcp` session (no daemon) of `project`
/// and return its reply to each request with an id, in the order sent.
fn direct_replies(project: &Path, registry: &Path, requests: &[Value]) -> Vec<Value> {
    use std::process::Stdio;

    struct Killed(std::process::Child);
    impl Drop for Killed {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let mut child = Killed(
        Command::new(bin())
            .args(["serve", "--mcp", "--path", project.to_str().unwrap()])
            .env("CODEGRAPH_NO_DAEMON", "1")
            .env("CODEGRAPH_NO_WATCH", "1")
            .env("CODEGRAPH_MCP_REGISTRY_DIR", registry)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn a direct serve --mcp"),
    );
    let mut stdin = child.0.stdin.take().expect("child stdin");
    let stdout = child.0.stdout.take().expect("child stdout");
    let (tx, rx) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { return };
            let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if tx.send(value).is_err() {
                return;
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut replies = Vec::new();
    for request in requests {
        writeln!(stdin, "{request}").unwrap();
        stdin.flush().unwrap();
        let Some(id) = request.get("id") else {
            continue;
        };
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let reply = rx
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("no direct reply to {request}"));
            if reply.get("method").is_none() && reply.get("id") == Some(id) {
                replies.push(reply);
                break;
            }
        }
    }
    drop(stdin);
    replies
}

/// An OpenCode client gets the same `initialize` and `tools/list` through the
/// proxy as from a direct session, and in both they name the tools the way
/// OpenCode lists them (`codegraph_codegraph_explore`): the `tools/list` the
/// proxy answers itself and the one it forwards to the daemon, whose session
/// knows the client from the `initialize` the proxy primed it with.
#[test]
fn an_opencode_client_reads_the_same_handshake_through_the_proxy_as_direct() {
    let (dir, project) = indexed_project("opencode");
    let direct_project = dir.path().join("mini-direct");
    copy_tree(&mini_fixture(), &direct_project);
    let status = Command::new(bin())
        .args(["init", direct_project.to_str().unwrap()])
        .stdout(std::process::Stdio::null())
        .status()
        .expect("run codegraph init");
    assert!(status.success(), "init {}", direct_project.display());
    let registry = dir.path().join("mcp-registry");
    fs::create_dir_all(&registry).unwrap();

    let requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "opencode", "version": "1.4.0"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {
            "_meta": {"io.modelcontextprotocol/protocolVersion": "2025-06-18"}}}),
    ];
    let direct = direct_replies(&direct_project, &registry, &requests);

    let socket = daemon_socket_path(&project).expect("resolve the v2 rendezvous socket identity");
    spawn_detached_daemon(&bin(), &project, false).expect("spawn detached daemon");
    let pid =
        poll_for_daemon_pid(&socket, Duration::from_millis(3000)).expect("daemon up with hello");
    let framed: String = requests
        .iter()
        .map(|request| format!("{request}\n"))
        .collect();
    let (outcome, lines) = run_proxy_oneshot(&socket, &project, &framed, Duration::from_secs(20));
    kill_pid(pid);
    wait_until_gone(pid, Duration::from_secs(5));
    unlock_project(&project);
    assert_eq!(outcome, ProxyOutcome::Proxied);

    let proxied: Vec<Value> = [1, 2, 3]
        .iter()
        .map(|id| {
            lines
                .iter()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .find(|reply| reply["id"] == json!(id))
                .unwrap_or_else(|| panic!("no proxied reply to {id}: {lines:?}"))
        })
        .collect();
    for (proxied, direct) in proxied.iter().zip(&direct) {
        assert_eq!(
            serde_json::to_string(&proxied["result"]).unwrap(),
            serde_json::to_string(&direct["result"]).unwrap(),
            "reply {} through the proxy and direct",
            direct["id"]
        );
    }

    let instructions = direct[0]["result"]["instructions"].as_str().unwrap();
    assert!(
        instructions.contains("codegraph_codegraph_explore"),
        "{instructions}"
    );
    for reply in &direct[1..] {
        let search = reply["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "codegraph_search")
            .expect("search is listed");
        assert!(
            search["description"]
                .as_str()
                .unwrap()
                .contains("codegraph_codegraph_explore"),
            "{search}"
        );
    }
}
