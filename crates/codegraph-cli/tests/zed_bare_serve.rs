//! Regression test for the Zed bare-serve roots-adoption race.
//!
//! A bare `codegraph serve --mcp` (NO `--path`) launched from an UNINDEXED cwd
//! must NOT self-index that cwd (the old `spawn_catch_up` -> `Store::open` race
//! created `.codegraph/` there, defeating roots adoption). It must instead
//! request `roots/list`, adopt the INDEXED workspace root the client reports,
//! and resolve a `tools/call` (with no `projectPath`) against it — NON-EMPTY.
//!
//! Asserts, end-to-end against the real binary:
//!   (a) the server proactively requests `roots/list` after initialize,
//!   (b) `codegraph_search` (no projectPath) returns a NON-EMPTY, non-error
//!       result resolved against the adopted root,
//!   (c) the unindexed cwd still has NO `.codegraph/` dir afterward.
//!
//! With automatic initialization switched on (`CODEGRAPH_MCP_AUTO_INIT=1`)
//! and the cwd an unindexed git repository root, the session still adopts an
//! indexed root its client reports and builds nothing in the cwd, and a call
//! about the cwd is told so; a client whose roots leave the cwd out is told
//! why the cwd was not indexed.

#![cfg(unix)]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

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

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "codegraph-zed-bare-{label}-{}-{}",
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

fn indexed_project(dir: &TestDir) -> PathBuf {
    let project = dir.path().join("mini");
    copy_tree(&mini_fixture(), &project);
    let status = Command::new(bin())
        .args(["init", project.to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run codegraph init");
    assert!(status.success(), "init failed for {}", project.display());
    project
}

fn read_one_json_line(reader: &mut impl BufRead, deadline: Instant) -> Option<Value> {
    loop {
        if Instant::now() > deadline {
            return None;
        }
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => return None,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                return serde_json::from_str(trimmed).ok();
            }
            Err(_) => return None,
        }
    }
}

#[test]
fn zed_bare_serve_adopts_roots_and_does_not_self_index_cwd() {
    // GIVEN a bare `serve --mcp` (no --path) from an UNINDEXED cwd, plus a
    // separate INDEXED project the client will report via roots/list.
    let unindexed = TestDir::new("unindexed-cwd");
    let indexed_home = TestDir::new("indexed-home");
    let indexed = indexed_project(&indexed_home);

    // Force foreground direct mode so we exercise serve_direct (the fixed path)
    // rather than spawning a daemon; disable the live watcher for hermeticity.
    let mut child = Command::new(bin())
        .args(["serve", "--mcp"])
        .current_dir(unindexed.path())
        .env("CODEGRAPH_NO_DAEMON", "1")
        .env("CODEGRAPH_NO_WATCH", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn serve --mcp");

    let mut stdin = child.stdin.take().expect("child stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("child stdout"));
    let deadline = Instant::now() + Duration::from_secs(20);

    // WHEN a spec-valid MCP client initializes advertising capabilities.roots.
    // rmcp enforces the full handshake (protocolVersion + clientInfo) and only
    // requests roots after the client sends `notifications/initialized`.
    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": { "roots": { "listChanged": true } },
            "clientInfo": { "name": "zed", "version": "1" }
        }
    });
    writeln!(stdin, "{init}").unwrap();
    stdin.flush().unwrap();

    // THEN the initialize result comes back first.
    let first = read_one_json_line(&mut stdout, deadline).expect("initialize result");
    assert_eq!(
        first["id"],
        json!(1),
        "first frame is the initialize result"
    );

    // The client completes the handshake; rmcp then requests roots/list.
    let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    writeln!(stdin, "{initialized}").unwrap();
    stdin.flush().unwrap();

    let roots_req = read_one_json_line(&mut stdout, deadline).expect("roots/list request");
    assert_eq!(
        roots_req["method"],
        json!("roots/list"),
        "server must proactively request roots/list for an unindexed cwd default"
    );

    // The client replies (echoing rmcp's own request id) with the INDEXED root.
    let roots_reply = json!({
        "jsonrpc": "2.0",
        "id": roots_req["id"],
        "result": { "roots": [
            { "uri": format!("file://{}", indexed.display()), "name": "proj" }
        ] }
    });
    writeln!(stdin, "{roots_reply}").unwrap();
    stdin.flush().unwrap();

    // codegraph_search WITHOUT projectPath must resolve against the adopted
    // root. rmcp's `on_initialized` adoption runs concurrently with request
    // handling, so the FIRST tools/call can race ahead of adoption; retry until
    // it resolves against the adopted root (or the deadline elapses).
    let mut call_id = 2u64;
    let call_resp = loop {
        assert!(Instant::now() < deadline, "tools/call never resolved");
        let call = json!({
            "jsonrpc": "2.0",
            "id": call_id,
            "method": "tools/call",
            "params": { "name": "codegraph_search", "arguments": { "query": "add" } }
        });
        writeln!(stdin, "{call}").unwrap();
        stdin.flush().unwrap();

        let frame = loop {
            let frame = read_one_json_line(&mut stdout, deadline).expect("tools/call response");
            if frame["id"] == json!(call_id) {
                break frame;
            }
        };
        let text = frame["result"]["content"][0]["text"].as_str().unwrap_or("");
        if frame["result"]["isError"] != json!(true)
            && !text.contains("No indexed project resolved")
        {
            break frame;
        }
        call_id += 1;
        std::thread::sleep(Duration::from_millis(150));
    };

    // Close stdin so the server loop sees EOF and exits.
    drop(stdin);
    let _ = child.wait();

    let text = call_resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("");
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

    // The core regression guard: the unindexed cwd was NEVER self-indexed.
    assert!(
        !unindexed.path().join(".codegraph").exists(),
        "bare serve from an unindexed cwd must NOT create .codegraph/ in it"
    );
}

/// The switch and the first call's wait an MCP host sets to opt in to
/// automatic initialization of the session's launch folder. The wait is long
/// enough for a build started by mistake to finish inside the call.
const AUTO_INIT: [(&str, &str); 2] = [
    ("CODEGRAPH_MCP_AUTO_INIT", "1"),
    ("CODEGRAPH_MCP_AUTO_INIT_WAIT_MS", "30000"),
];

/// What a refused automatic initialization says before the consent sentence.
const DID_NOT_RUN: &str = "Automatic initialization did not run: ";

/// The sentence every not-indexed answer ends with.
const ASK_BEFORE_INIT: &str = "If the project has no CodeGraph index yet, tell the user so, offer to run `codegraph init .` in the project directory, and do not run it without the user's consent.";

/// An unindexed copy of the mini fixture at `dir/name` with one more function,
/// `symbol`, at the root of a synthetic git checkout.
fn git_root_copy(dir: &TestDir, name: &str, symbol: &str) -> PathBuf {
    let project = dir.path().join(name);
    copy_tree(&mini_fixture(), &project);
    fs::write(
        project.join("src").join(format!("{symbol}.ts")),
        format!("export function {symbol}(): number {{\n  return 1;\n}}\n"),
    )
    .unwrap();
    fs::create_dir_all(project.join(".git/objects")).unwrap();
    fs::create_dir_all(project.join(".git/refs")).unwrap();
    fs::write(project.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    project
}

fn init_project(project: &Path) {
    let status = Command::new(bin())
        .args(["init", project.to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run codegraph init");
    assert!(status.success(), "init failed for {}", project.display());
}

/// A direct `serve --mcp` session started in `cwd` with automatic
/// initialization on, whose client declares roots and answers the server's
/// `roots/list` with `roots`. Every stdout line read must be JSON-RPC.
struct RootsClient {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
}

impl RootsClient {
    fn start(cwd: &Path, state: &Path, roots: &[&Path]) -> Self {
        let mut child = Command::new(bin())
            .args(["serve", "--mcp"])
            .current_dir(cwd)
            .envs(AUTO_INIT)
            .env("CODEGRAPH_NO_DAEMON", "1")
            .env("CODEGRAPH_NO_WATCH", "1")
            .env("CODEGRAPH_MCP_REGISTRY_DIR", state.join("mcp-registry"))
            .env("CODEGRAPH_HTTP_REGISTRY_DIR", state.join("http-registry"))
            .env_remove("CODEGRAPH_DIR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn serve --mcp");
        let stdout = child.stdout.take().expect("child stdout");
        let (lines_tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if lines_tx.send(line).is_err() {
                    return;
                }
            }
        });
        let mut client = Self {
            stdin: child.stdin.take(),
            child,
            lines,
        };
        client.send(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "roots": { "listChanged": true } },
                "clientInfo": { "name": "zed", "version": "1" }
            }
        }));
        let first = client.next();
        assert_eq!(
            first["id"],
            json!(1),
            "first frame is the initialize result"
        );
        client.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        let request = client.next();
        assert_eq!(request["method"], json!("roots/list"), "{request}");
        let listed: Vec<Value> = roots
            .iter()
            .map(|root| json!({ "uri": format!("file://{}", root.display()), "name": "root" }))
            .collect();
        client.send(&json!({
            "jsonrpc": "2.0",
            "id": request["id"],
            "result": { "roots": listed }
        }));
        client
    }

    fn send(&mut self, frame: &Value) {
        let stdin = self.stdin.as_mut().expect("child stdin");
        writeln!(stdin, "{frame}").unwrap();
        stdin.flush().unwrap();
    }

    /// The next stdout line; the deadline is a deadlock guard only.
    fn next(&mut self) -> Value {
        loop {
            let line = self
                .lines
                .recv_timeout(Duration::from_secs(60))
                .expect("a JSON-RPC line before the deadlock guard");
            if let Some(value) = json_rpc_line(&line) {
                return value;
            }
        }
    }

    /// `codegraph_search` with `arguments` and its reply.
    fn search(&mut self, id: u64, arguments: Value) -> Value {
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": "codegraph_search", "arguments": arguments }
        }));
        loop {
            let frame = self.next();
            if frame.get("method").is_none() && frame["id"] == json!(id) {
                return frame;
            }
        }
    }

    /// Close stdin, wait for the exit, and check every line written after the
    /// last one read; stdout closes with the session.
    fn finish(mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(60);
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "serve --mcp did not exit after stdin EOF"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "serve --mcp exited with {status:?}");
        loop {
            match self.lines.recv_timeout(Duration::from_secs(10)) {
                Ok(line) => {
                    json_rpc_line(&line);
                }
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    panic!("stdout stayed open after the session exited")
                }
            }
        }
    }
}

impl Drop for RootsClient {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// One stdout line as JSON; every non-empty line must be JSON-RPC.
fn json_rpc_line(line: &str) -> Option<Value> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let value: Value = serde_json::from_str(trimmed)
        .unwrap_or_else(|_| panic!("a stdout line is not JSON: {line:?}"));
    assert_eq!(value["jsonrpc"], json!("2.0"), "not JSON-RPC: {line}");
    Some(value)
}

fn reply_text(reply: &Value) -> &str {
    reply["result"]["content"][0]["text"].as_str().unwrap_or("")
}

/// With automatic initialization on, a session started in an unindexed git
/// root still adopts the indexed root its client reports, and builds nothing
/// in the folder it started in; a call about that folder hears why.
#[test]
fn zed_bare_serve_with_auto_init_adopts_the_clients_indexed_root() {
    let launch_home = TestDir::new("auto-launch");
    let indexed_home = TestDir::new("auto-indexed");
    let launch = git_root_copy(&launch_home, "launch", "zqlaunchroot");
    let indexed = git_root_copy(&indexed_home, "proj", "zqadoptedroot");
    init_project(&indexed);
    let mut client = RootsClient::start(&launch, launch_home.path(), &[&indexed]);

    // As in the test above, a call can race ahead of the adoption; retry it.
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut id = 2;
    let text = loop {
        let reply = client.search(id, json!({ "query": "zqadoptedroot" }));
        let text = reply_text(&reply).to_string();
        if reply["result"]["isError"] != json!(true)
            && !text.contains("No indexed project resolved")
        {
            break text;
        }
        assert!(
            Instant::now() < deadline,
            "the client's root was never adopted: {text}"
        );
        std::thread::sleep(Duration::from_millis(150));
        id += 1;
    };
    // A call about the launch folder hears why it has no index.
    let named = client.search(
        id + 1,
        json!({ "query": "zqlaunchroot", "projectPath": launch.to_str().unwrap() }),
    );
    client.finish();

    assert!(
        text.contains("### zqadoptedroot ("),
        "the answer comes from the adopted root: {text}"
    );
    let named_text = reply_text(&named);
    assert!(
        named["result"]["isError"] == json!(true)
            && named_text.contains(&format!(
                "{DID_NOT_RUN}this session adopted the indexed workspace root the client reported, "
            ))
            && named_text.ends_with(ASK_BEFORE_INIT),
        "a call about the launch folder says the client's root was adopted and still asks for \
         consent: {named}"
    );
    assert!(
        !launch.join(".codegraph").exists(),
        "a client that reports an indexed root keeps the launch folder unindexed"
    );
}

/// With automatic initialization on, a client whose roots leave out the
/// launch folder gets told why it did not run, with the consent sentence last,
/// and no folder is indexed.
#[test]
fn zed_bare_serve_with_auto_init_refuses_when_the_client_roots_leave_out_the_launch_root() {
    let launch_home = TestDir::new("auto-roots-launch");
    let other_home = TestDir::new("auto-roots-other");
    let launch = git_root_copy(&launch_home, "launch", "zqlaunchroot");
    let other = git_root_copy(&other_home, "other", "zqotherroot");
    let mut client = RootsClient::start(&launch, launch_home.path(), &[&other]);

    let bare = client.search(2, json!({ "query": "zqlaunchroot" }));
    let explicit = client.search(
        3,
        json!({ "query": "zqlaunchroot", "projectPath": launch.to_str().unwrap() }),
    );
    client.finish();

    for reply in [&bare, &explicit] {
        let text = reply_text(reply);
        assert!(
            text.contains(DID_NOT_RUN) && text.ends_with(ASK_BEFORE_INIT),
            "the answer says why automatic initialization did not run and still asks for \
             consent: {text}"
        );
    }
    assert!(
        !launch.join(".codegraph").exists(),
        "the launch folder was indexed"
    );
    assert!(
        !other.join(".codegraph").exists(),
        "the client's root was indexed"
    );
}
