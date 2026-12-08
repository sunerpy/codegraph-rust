//! What the MCP session tests of this target share: a scratch directory, an
//! indexed copy of the mini fixture, a `codegraph serve` process driven one
//! JSON-RPC line at a time, and the daemon a test runs for a project.
//!
//! Every wait is bounded, stderr goes to a file (a pipe the test drained late
//! could park the child), and a process a test started is killed and reaped
//! when its handle drops.

#![allow(dead_code)]

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// How long a test waits for something a working server does at once.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(20);

pub fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codegraph"))
}

/// A temporary directory, removed on drop.
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "cg-sess-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// The directory `name` inside, created.
    pub fn dir(&self, name: &str) -> PathBuf {
        let dir = self.0.join(name);
        fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `codegraph` publishing in this scratch's registries, with none of the
/// caller's session settings.
pub fn command(scratch: &Scratch) -> Command {
    let mut command = Command::new(bin());
    command
        .env(
            "CODEGRAPH_MCP_REGISTRY_DIR",
            scratch.path().join("mcp-registry"),
        )
        .env(
            "CODEGRAPH_HTTP_REGISTRY_DIR",
            scratch.path().join("http-registry"),
        )
        .env_remove("CODEGRAPH_NO_DAEMON")
        .env_remove("CODEGRAPH_NO_WATCH")
        .env_remove("CODEGRAPH_DIR")
        .env_remove("CODEGRAPH_DAEMON_INTERNAL")
        .env_remove("CODEGRAPH_TEST_PEER_IDENTITY")
        .env_remove("RUST_LOG");
    command
}

/// A copy of the mini fixture at `<scratch>/<name>`, indexed by `codegraph init`.
pub fn indexed_mini(scratch: &Scratch, name: &str) -> PathBuf {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../codegraph-bench/fixtures/mini")
        .canonicalize()
        .unwrap();
    let project = scratch.path().join(name);
    copy_tree(&fixture, &project);
    let output = command(scratch)
        .arg("init")
        .arg(&project)
        .env("CODEGRAPH_NO_DAEMON", "1")
        .stdin(Stdio::null())
        .output()
        .expect("run codegraph init");
    assert!(
        output.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    project.canonicalize().unwrap()
}

fn copy_tree(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let to = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &to);
        } else {
            fs::copy(entry.path(), &to).unwrap();
        }
    }
}

/// `initialize` params of a client named `client`.
pub fn initialize_params(client: &str) -> Value {
    json!({
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": { "name": client, "version": "0" }
    })
}

/// Wait until `child` exits, at most `within`.
pub fn exit_within(child: &mut Child, within: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + within;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// One `codegraph serve --mcp` process: requests in, every stdout line kept.
pub struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    reader: Option<JoinHandle<()>>,
    /// The reply id after which the reader stops and closes stdout's read end.
    close_after: Arc<Mutex<Option<Value>>>,
    stderr_log: PathBuf,
    /// Every JSON line read from stdout so far, in order.
    seen: Vec<Value>,
    /// Logs shown with stderr when a check fails, such as a daemon's.
    also_show: Vec<PathBuf>,
}

impl Session {
    /// Start `command` (`codegraph serve --mcp ...`) with piped stdin and
    /// stdout; stderr goes to `<scratch>/<label>.stderr.log`.
    pub fn start(mut command: Command, scratch: &Scratch, label: &str) -> Self {
        let stderr_log = scratch.path().join(format!("{label}.stderr.log"));
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(File::create(&stderr_log).unwrap());
        let mut child = command.spawn().expect("spawn codegraph serve");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let close_after = Arc::new(Mutex::new(None::<Value>));
        let target = Arc::clone(&close_after);
        let (tx, lines) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut stdout = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                if !matches!(stdout.read_line(&mut line), Ok(n) if n > 0) {
                    return;
                }
                let reply_id = serde_json::from_str::<Value>(line.trim())
                    .ok()
                    .filter(|value| value.get("method").is_none())
                    .and_then(|value| value.get("id").cloned());
                let last = reply_id.is_some() && *target.lock().unwrap() == reply_id;
                // Returning drops `stdout`: its read end closes here.
                if tx.send(line).is_err() || last {
                    return;
                }
            }
        });
        Self {
            child,
            stdin,
            lines,
            reader: Some(reader),
            close_after,
            stderr_log,
            seen: Vec::new(),
            also_show: Vec::new(),
        }
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr_log).unwrap_or_default()
    }

    /// Show the log at `path` with stderr when a reply check fails.
    pub fn also_show(&mut self, path: PathBuf) {
        self.also_show.push(path);
    }

    /// Stderr, then each log named by [`Session::also_show`].
    fn report(&self) -> String {
        let mut report = self.stderr();
        for path in &self.also_show {
            let log = fs::read_to_string(path).unwrap_or_default();
            report.push_str(&format!("\n--- {}:\n{log}", path.display()));
        }
        report
    }

    pub fn running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// Write one line; a session that already exited is reported by the read
    /// that follows.
    pub fn send(&mut self, value: &Value) {
        if let Some(stdin) = self.stdin.as_mut() {
            let _ = writeln!(stdin, "{value}").and_then(|()| stdin.flush());
        }
    }

    pub fn request(&mut self, id: i64, method: &str, params: Value) {
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
    }

    pub fn notify(&mut self, method: &str) {
        self.send(&json!({ "jsonrpc": "2.0", "method": method }));
    }

    /// `tools/call` of `name` with `arguments` (`None`: no `arguments` key).
    pub fn call(&mut self, id: i64, name: &str, arguments: Option<Value>) -> Value {
        let mut params = json!({ "name": name });
        if let Some(arguments) = arguments {
            params["arguments"] = arguments;
        }
        self.request(id, "tools/call", params);
        self.reply(id)
    }

    /// `initialize` with id 1, then `notifications/initialized`.
    pub fn handshake(&mut self) {
        self.request(1, "initialize", initialize_params("session-test"));
        let reply = self.reply(1);
        assert_eq!(
            reply["result"]["serverInfo"]["name"], "codegraph",
            "{reply}"
        );
        self.notify("notifications/initialized");
    }

    /// The reply to request `id`. Panics, with the exit status and stderr,
    /// when the session closes stdout first or none comes within
    /// [`ANSWER_WITHIN`].
    pub fn reply(&mut self, id: i64) -> Value {
        self.next_line_where(&format!("the reply to id {id}"), |value| {
            value.get("method").is_none() && value.get("id").and_then(Value::as_i64) == Some(id)
        })
    }

    /// The server's next request for `method`, such as `roots/list`.
    pub fn server_request(&mut self, method: &str) -> Value {
        self.next_line_where(&format!("a {method} request"), |value| {
            value["method"] == method && value.get("id").is_some()
        })
    }

    fn next_line_where(&mut self, what: &str, wanted: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + ANSWER_WITHIN;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = match self.lines.recv_timeout(left) {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => {
                    // Close stdin so a session stuck on a dead request loop
                    // ends and writes why to stderr.
                    drop(self.stdin.take());
                    let status = exit_within(&mut self.child, Duration::from_secs(5));
                    panic!(
                        "no {what} within {ANSWER_WITHIN:?}; after stdin EOF the exit status \
                         is {status:?}; stderr:\n{}",
                        self.report()
                    )
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let status = exit_within(&mut self.child, Duration::from_secs(5));
                    panic!(
                        "the session closed stdout before {what} (exit status: {status:?}); \
                         stderr:\n{}",
                        self.report()
                    )
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            // Every stdout line must be JSON-RPC.
            let value: Value = serde_json::from_str(line.trim())
                .unwrap_or_else(|_| panic!("non-JSON line on the session's stdout: {line:?}"));
            assert_eq!(value["jsonrpc"], "2.0", "not JSON-RPC: {line}");
            self.seen.push(value.clone());
            if wanted(&value) {
                return value;
            }
        }
    }

    /// How many replies to `id` were read so far.
    pub fn replies_to(&self, id: i64) -> usize {
        self.seen
            .iter()
            .filter(|value| {
                value.get("method").is_none() && value.get("id").and_then(Value::as_i64) == Some(id)
            })
            .count()
    }

    /// Stop reading stdout right after the reply to `id` arrives, and close
    /// the read end, as a host that stops reading its server would.
    pub fn close_stdout_after(&mut self, id: i64) {
        *self.close_after.lock().unwrap() = Some(json!(id));
    }

    /// Wait for the reader to close stdout's read end after that reply.
    pub fn wait_stdout_closed(&mut self) {
        let reader = self.reader.take().expect("the stdout reader runs");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !reader.is_finished() {
            assert!(
                Instant::now() < deadline,
                "the stdout reader did not stop after its last reply"
            );
            thread::sleep(Duration::from_millis(10));
        }
        reader.join().unwrap();
    }

    pub fn exit_within(&mut self, within: Duration) -> Option<ExitStatus> {
        exit_within(&mut self.child, within)
    }

    /// Every line the session writes to stdout from here until it closes it,
    /// each checked to be JSON-RPC. Call it once the session exited; panics
    /// when stdout stays open for [`ANSWER_WITHIN`].
    pub fn rest(&mut self) -> Vec<Value> {
        let deadline = Instant::now() + ANSWER_WITHIN;
        let mut rest = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = match self.lines.recv_timeout(left) {
                Ok(line) => line,
                Err(RecvTimeoutError::Disconnected) => return rest,
                Err(RecvTimeoutError::Timeout) => panic!(
                    "the session's stdout stayed open {ANSWER_WITHIN:?}; stderr:\n{}",
                    self.report()
                ),
            };
            if line.trim().is_empty() {
                continue;
            }
            let value: Value = serde_json::from_str(line.trim())
                .unwrap_or_else(|_| panic!("non-JSON line on the session's stdout: {line:?}"));
            assert_eq!(value["jsonrpc"], "2.0", "not JSON-RPC: {line}");
            self.seen.push(value.clone());
            rest.push(value);
        }
    }

    /// Close stdin and return the exit status; panics when the session does
    /// not exit within [`ANSWER_WITHIN`].
    pub fn finish(mut self) -> ExitStatus {
        drop(self.stdin.take());
        self.exit_within(ANSWER_WITHIN).unwrap_or_else(|| {
            panic!(
                "the session did not exit after stdin EOF; stderr:\n{}",
                self.stderr()
            )
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

pub fn project_identity(project: &Path) -> String {
    codegraph_core::IndexPaths::resolve(project, None)
        .unwrap()
        .project_identity()
        .to_string()
}

/// The live process `daemon.pid` names for `project`.
pub fn daemon_pid(project: &Path) -> Option<u32> {
    let raw = fs::read_to_string(codegraph_daemon::daemon_pid_path(project).ok()?).ok()?;
    codegraph_daemon::decode_lock_info(&raw)
        .map(|info| info.pid)
        .filter(|&pid| pid > 0 && codegraph_daemon::is_process_alive(pid))
}

/// The pid holding the project's writer slot. Read it only while some
/// process holds the slot: a read that finds it free locks it for a moment.
pub fn writer_holder(project: &Path) -> Option<u32> {
    codegraph_daemon::read_writer_lock(project).map(|info| info.pid)
}

/// This user's daemon for a project, run in the foreground as the test's
/// child, so the test kills and reaps it.
pub struct ProjectDaemon {
    child: Child,
    log: PathBuf,
}

impl ProjectDaemon {
    /// Start it; ready once its record names it and its rendezvous accepts.
    pub fn start(project: &Path, scratch: &Scratch) -> Self {
        let mut daemon = Self::spawn(project, scratch, |_| {});
        daemon.wait_ready(project);
        daemon
    }

    /// Start it with `configure` applied to its command, without waiting for
    /// it to come up ([`ProjectDaemon::wait_ready`]).
    pub fn spawn(project: &Path, scratch: &Scratch, configure: impl FnOnce(&mut Command)) -> Self {
        let log = scratch.path().join("daemon.log");
        let mut command = command(scratch);
        command
            .args(["serve", "--mcp", "--path"])
            .arg(project)
            .env("CODEGRAPH_DAEMON_INTERNAL", "1")
            .env("CODEGRAPH_NO_WATCH", "1")
            .env("CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS", "120000")
            .env("CODEGRAPH_STARTUP_HANDSHAKE_TIMEOUT_MS", "120000")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(File::create(&log).unwrap());
        configure(&mut command);
        Self {
            child: command.spawn().expect("spawn the daemon"),
            log,
        }
    }

    /// Wait until its record names it and its rendezvous accepts.
    pub fn wait_ready(&mut self, project: &Path) {
        let deadline = Instant::now() + ANSWER_WITHIN;
        loop {
            if daemon_pid(project) == Some(self.pid())
                && codegraph_daemon::recorded_socket_path(project)
                    .is_ok_and(|socket| codegraph_daemon::rendezvous_accepts(&socket))
            {
                return;
            }
            assert!(self.running(), "the daemon exited; log:\n{}", self.log());
            assert!(
                Instant::now() < deadline,
                "the daemon did not come up within {ANSWER_WITHIN:?}; log:\n{}",
                self.log()
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    /// Kill it, as a crash or a task manager would, and reap it.
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Wait until it exits, at most `within`.
    pub fn exit_within(&mut self, within: Duration) -> Option<ExitStatus> {
        exit_within(&mut self.child, within)
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    pub fn log(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }
}

impl Drop for ProjectDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
