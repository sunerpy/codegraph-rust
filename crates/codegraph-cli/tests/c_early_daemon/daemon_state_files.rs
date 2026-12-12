//! A project's daemon and writer slot stay with the live processes that own
//! them when the state files that name them change.
//!
//! A pull can replace any ignored file under `.codegraph/`, and the pid in a
//! record can be given to another program once its process is gone. Each test
//! changes a project's state files under a running daemon or session, or plants
//! a record naming a process that is not CodeGraph, and checks that:
//!
//! - a `writer.pid` replaced under a live writer leaves one writer, the one
//!   holding the file the path names now;
//! - a record naming a live process that is not CodeGraph is stale: a session
//!   starts a daemon that keeps the index live, and `unlock` clears it, while
//!   the record of a running daemon is left alone;
//! - a session's lease ends when its daemon dies, whatever the record names,
//!   also when the daemon could not publish its own record again;
//! - startup recovery never removes the SQLite sidecars of a database that a
//!   live daemon serves and another connection has open;
//! - a live daemon's search of its own project folds back the SQLite sidecars
//!   no connection holds, and leaves those an open connection holds; a direct
//!   session leaves both; while a connection in SQLite's exclusive locking
//!   mode holds the index, the daemon refuses at once and leaves it as it is;
//! - a daemon exits once its project is gone, and keeps running when the
//!   project comes back within the grace period;
//! - a daemon whose socket path names another entry exits at once and leaves
//!   that entry alone, and one whose socket stays missing for the grace period
//!   exits then; a record naming another daemon of the project makes the
//!   daemon step aside, and one naming a process that is no daemon gets the
//!   daemon's own record published over it;
//! - a `writer.pid` that is a link is replaced by a regular file and taken,
//!   and one that is a directory still stops the session;
//! - a writer whose `writer.pid` was deleted never creates it again, and gives
//!   the writer slot up once it has stayed missing for the grace period;
//! - `http stop` never signals a process that is not the registered server.
//!
//! A `test-hooks` build reads `CODEGRAPH_TEST_GONE_GRACE_MS`, the grace period
//! for state that went missing under a writer, so the tests need not wait out
//! the default. The tests signal no process by pid except daemons of this
//! build that they or their sessions started.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rstest::rstest;
use serde_json::{Value, json};

/// Upper bound for a daemon or session to come up, or a command to finish.
const READY_WITHIN: Duration = Duration::from_secs(20);
/// Upper bound for an edit to reach `codegraph_search`.
const EDIT_VISIBLE_WITHIN: Duration = Duration::from_secs(15);
/// Interval of every bounded wait.
const POLL: Duration = Duration::from_millis(50);
/// The symbol every project defines when it is indexed.
const SYMBOL: &str = "stateFilesInitialSymbol";
/// The test hook that shortens the grace period of state gone missing under a
/// writer (a deleted project, `writer.pid` or `daemon.pid`).
const GONE_GRACE_ENV: &str = "CODEGRAPH_TEST_GONE_GRACE_MS";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codegraph"))
}

struct TestDir(PathBuf);

impl TestDir {
    /// A fresh directory under the system temp dir, with a short path so the
    /// project's in-root socket path stays under the `AF_UNIX` limit.
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "cg-state-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_live_source(project: &Path, symbol: &str) {
    fs::write(
        project.join("src/live.ts"),
        format!("export function {symbol}(): number {{ return 1; }}\n"),
    )
    .unwrap();
}

/// A project defining [`SYMBOL`], indexed without a daemon.
fn indexed_project(dir: &TestDir) -> PathBuf {
    let project = dir.path().join("project");
    fs::create_dir_all(project.join("src")).unwrap();
    write_live_source(&project, SYMBOL);
    let output = Command::new(bin())
        .arg("init")
        .arg(&project)
        .env_remove("CODEGRAPH_DIR")
        .env("CODEGRAPH_NO_DAEMON", "1")
        .env(
            "CODEGRAPH_MCP_REGISTRY_DIR",
            dir.path().join("mcp-registry"),
        )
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

fn record_path(project: &Path) -> PathBuf {
    codegraph_daemon::daemon_pid_path(project).unwrap()
}

/// The pid the project's record names, alive or not.
fn recorded_pid(project: &Path) -> Option<u32> {
    let raw = fs::read_to_string(record_path(project)).ok()?;
    codegraph_daemon::decode_lock_info(&raw).map(|info| info.pid)
}

/// The pid the project's record names, when that process is alive.
fn daemon_pid(project: &Path) -> Option<u32> {
    recorded_pid(project).filter(|&pid| pid > 0 && codegraph_daemon::is_process_alive(pid))
}

/// The live process holding the project's writer slot.
#[cfg(unix)]
fn writer_pid(project: &Path) -> Option<u32> {
    codegraph_daemon::read_writer_lock(project).map(|info| info.pid)
}

/// Replace the project's record with `contents` the way a pull replaces an
/// ignored file: a complete file renamed over it.
fn plant_record(project: &Path, contents: &str) {
    let path = record_path(project);
    let staged = path.with_file_name("daemon.pid.pulled");
    fs::write(&staged, contents).unwrap();
    fs::rename(&staged, &path).unwrap();
}

/// A record naming `pid` at the project's default rendezvous, written long
/// ago, so no reader takes it for a daemon that is still starting.
fn record_naming(project: &Path, pid: u32) -> String {
    codegraph_daemon::encode_lock_info(&codegraph_daemon::DaemonLockInfo {
        pid,
        version: env!("CARGO_PKG_VERSION").to_string(),
        socket_path: codegraph_daemon::daemon_socket_path(project).unwrap(),
        started_at: 1,
    })
    .unwrap()
}

/// Whether `condition` holds within `within`, checked every [`POLL`].
fn poll_until(within: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(POLL);
    }
}

/// `codegraph <args>` with this test's registries.
fn codegraph(scratch: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(bin());
    command
        .args(args)
        .env_remove("CODEGRAPH_DIR")
        .env_remove(GONE_GRACE_ENV)
        .env("CODEGRAPH_MCP_REGISTRY_DIR", scratch.join("mcp-registry"))
        .env("CODEGRAPH_HTTP_REGISTRY_DIR", scratch.join("http-registry"));
    command
}

/// A command that ran to completion.
struct Ran {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

/// Run `command` to completion within [`READY_WITHIN`], its output in files
/// under `scratch`, so a full pipe never stalls it.
fn run_bounded(mut command: Command, scratch: &Path, label: &str) -> Ran {
    let stdout = scratch.join(format!("{label}.stdout.log"));
    let stderr = scratch.join(format!("{label}.stderr.log"));
    command
        .stdin(Stdio::null())
        .stdout(File::create(&stdout).unwrap())
        .stderr(File::create(&stderr).unwrap());
    let mut child = command
        .spawn()
        .unwrap_or_else(|error| panic!("spawn `{label}`: {error}"));
    let deadline = Instant::now() + READY_WITHIN;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "`{label}` did not finish within {READY_WITHIN:?}; stderr:\n{}",
                fs::read_to_string(&stderr).unwrap_or_default()
            );
        }
        thread::sleep(POLL);
    };
    Ran {
        status,
        stdout: fs::read_to_string(&stdout).unwrap_or_default(),
        stderr: fs::read_to_string(&stderr).unwrap_or_default(),
    }
}

/// A live process that is not CodeGraph, started by the test and stopped when
/// dropped.
struct Foreign(Child);

impl Foreign {
    fn start() -> Self {
        #[cfg(unix)]
        let mut command = {
            let mut command = Command::new("sleep");
            command.arg("300");
            command
        };
        #[cfg(windows)]
        let mut command = {
            let mut command = Command::new("ping");
            command.args(["-n", "300", "127.0.0.1"]);
            command
        };
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start a process that is not CodeGraph");
        Self(child)
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }

    fn running(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

impl Drop for Foreign {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Whether the project's record names `pid` and a daemon answers as `pid` at
/// the rendezvous the record names.
fn daemon_answers(project: &Path, pid: u32) -> bool {
    daemon_pid(project) == Some(pid)
        && codegraph_daemon::recorded_socket_path(project)
            .ok()
            .and_then(|socket| codegraph_daemon::attach_to_daemon(&socket).ok())
            .is_some_and(|client| client.hello["pid"].as_u64() == Some(u64::from(pid)))
}

/// The daemon the record names and that answers as itself, unless it is one
/// of `not`.
fn daemon_other_than(project: &Path, not: &[u32]) -> Option<u32> {
    daemon_pid(project).filter(|pid| !not.contains(pid) && daemon_answers(project, *pid))
}

/// Stop the daemon `pid` that serves `project` and wait for it to go: a drain
/// on its control channel first, then a terminate signal.
fn stop_daemon(project: &Path, pid: u32) {
    let identity = codegraph_core::IndexPaths::resolve(project, None)
        .unwrap()
        .project_identity()
        .to_string();
    let _ = codegraph_daemon::request_daemon_shutdown(project, &identity);
    let gone = || !codegraph_daemon::is_process_alive(pid);
    if !poll_until(Duration::from_secs(10), gone) {
        let _ = codegraph_daemon::terminate_pid(pid);
        assert!(
            poll_until(Duration::from_secs(10), gone),
            "the daemon {pid} did not stop"
        );
    }
}

/// A stdio `serve --mcp --path <project>` from this build. Its stdout is read
/// on a thread, so every wait for an answer is bounded.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr_log: PathBuf,
    next_id: i64,
}

impl Session {
    /// A session that attaches to the project's daemon or starts one.
    fn start(project: &Path, scratch: &Path, label: &str, envs: &[(&str, &str)]) -> Self {
        Self::spawn(project, scratch, label, &[], envs)
    }

    /// A direct session (`CODEGRAPH_NO_DAEMON=1`), which takes the project's
    /// writer slot itself and runs the watcher.
    fn start_direct(project: &Path, scratch: &Path, label: &str, envs: &[(&str, &str)]) -> Self {
        Self::spawn(
            project,
            scratch,
            label,
            &[("CODEGRAPH_NO_DAEMON", "1")],
            envs,
        )
    }

    fn spawn(
        project: &Path,
        scratch: &Path,
        label: &str,
        mode: &[(&str, &str)],
        envs: &[(&str, &str)],
    ) -> Self {
        let stderr_log = scratch.join(format!("{label}.stderr.log"));
        let mut command = codegraph(scratch, &["serve", "--mcp", "--path"]);
        command
            .arg(project)
            .env_remove("CODEGRAPH_NO_DAEMON")
            .env_remove("CODEGRAPH_NO_WATCH")
            .env_remove("CODEGRAPH_DAEMON_INTERNAL")
            .env("CODEGRAPH_WATCH_DEBOUNCE_MS", "100")
            .env("CODEGRAPH_DAEMON_RETRY_MS", "200")
            .env("CODEGRAPH_DAEMON_RETRY_MAX_MS", "1000")
            // A daemon this session starts inherits it: once the session is
            // gone, a daemon a failed test left behind exits soon.
            .env("CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS", "5000")
            .envs(mode.iter().copied())
            .envs(envs.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(File::create(&stderr_log).unwrap());
        let mut child = command.spawn().expect("spawn serve --mcp");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        Self {
            child,
            stdin,
            lines,
            stderr_log,
            next_id: 1,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        self.write(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        id
    }

    fn write(&mut self, value: Value) {
        let stdin = self.stdin.as_mut().unwrap();
        // A session that already exited is reported by the read that follows.
        let _ = writeln!(stdin, "{value}").and_then(|()| stdin.flush());
    }

    /// The answer to request `want` within [`READY_WITHIN`]. Every stdout line
    /// must be JSON-RPC.
    fn answer(&mut self, want: i64) -> Value {
        let deadline = Instant::now() + READY_WITHIN;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = match self.lines.recv_timeout(left) {
                Ok(line) => line,
                Err(mpsc::RecvTimeoutError::Timeout) => panic!(
                    "no answer to id {want} within {READY_WITHIN:?}; stderr:\n{}",
                    self.stderr()
                ),
                Err(mpsc::RecvTimeoutError::Disconnected) => panic!(
                    "the session closed stdout before answering id {want}; stderr:\n{}",
                    self.stderr()
                ),
            };
            if line.trim().is_empty() {
                continue;
            }
            let value: Value = serde_json::from_str(line.trim())
                .unwrap_or_else(|_| panic!("non-JSON line on the session's stdout: {line:?}"));
            assert_eq!(value["jsonrpc"], "2.0", "not JSON-RPC: {line}");
            // A request of the server's own, such as `roots/list`, is no answer.
            if value.get("method").is_none()
                && value.get("id").and_then(Value::as_i64) == Some(want)
            {
                return value;
            }
        }
    }

    /// `initialize` and `notifications/initialized`.
    fn handshake(&mut self) {
        let id = self.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "daemon-state-files", "version": "0" }
            }),
        );
        let response = self.answer(id);
        assert_eq!(
            response["result"]["serverInfo"]["name"], "codegraph",
            "{response}"
        );
        self.write(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    }

    /// What `codegraph_status` answers.
    #[cfg(unix)]
    fn status(&mut self) -> String {
        let id = self.request(
            "tools/call",
            json!({ "name": "codegraph_status", "arguments": {} }),
        );
        let response = self.answer(id);
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    fn search(&mut self, query: &str) -> String {
        let id = self.request(
            "tools/call",
            json!({ "name": "codegraph_search", "arguments": { "query": query } }),
        );
        let response = self.answer(id);
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    /// Search for `symbol` until the index has it, within [`EDIT_VISIBLE_WITHIN`].
    fn wait_for_symbol(&mut self, symbol: &str) {
        let deadline = Instant::now() + EDIT_VISIBLE_WITHIN;
        loop {
            let text = self.search(symbol);
            if text.contains(symbol) && text.contains("src/live.ts") {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "`{symbol}` was not searchable within {EDIT_VISIBLE_WITHIN:?}: {text}\nstderr:\n{}",
                self.stderr()
            );
            thread::sleep(Duration::from_millis(100));
        }
    }

    #[cfg(unix)]
    fn pid(&self) -> u32 {
        self.child.id()
    }

    #[cfg(unix)]
    fn running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// Whether the session exits on its own `within`.
    fn exits_within(&mut self, within: Duration) -> bool {
        poll_until(within, || self.child.try_wait().unwrap().is_some())
    }

    fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr_log).unwrap_or_default()
    }

    /// Close stdin and wait for the session to exit.
    fn close(mut self) {
        drop(self.stdin.take());
        assert!(
            self.exits_within(Duration::from_secs(15)),
            "the session did not exit after stdin EOF; stderr:\n{}",
            self.stderr()
        );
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

/// A daemon of this build for the project, run in the foreground and killed
/// when dropped. Its watcher runs unless `envs` turns it off.
struct Daemon {
    child: Child,
    log: PathBuf,
}

impl Daemon {
    /// `serve --mcp --path <project>` as a daemon, the way a session spawns it.
    fn command(project: &Path, scratch: &Path, envs: &[(&str, &str)]) -> Command {
        let mut command = codegraph(scratch, &["serve", "--mcp", "--path"]);
        command
            .arg(project)
            .env("CODEGRAPH_DAEMON_INTERNAL", "1")
            .env("CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS", "120000")
            .env("CODEGRAPH_STARTUP_HANDSHAKE_TIMEOUT_MS", "120000")
            .env("CODEGRAPH_WATCH_DEBOUNCE_MS", "100")
            .env_remove("CODEGRAPH_NO_DAEMON")
            .env_remove("CODEGRAPH_NO_WATCH")
            // Its log is read at the default level whatever the test run sets.
            .env_remove("RUST_LOG")
            .envs(envs.iter().copied());
        command
    }

    /// Start it and wait until its record names it and it answers.
    fn start(project: &Path, scratch: &Path, label: &str, envs: &[(&str, &str)]) -> Self {
        let log = scratch.join(format!("{label}.log"));
        let mut command = Self::command(project, scratch, envs);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(File::create(&log).unwrap());
        let mut daemon = Self {
            child: command.spawn().expect("spawn the daemon"),
            log,
        };
        let pid = daemon.pid();
        let deadline = Instant::now() + READY_WITHIN;
        while !daemon_answers(project, pid) {
            assert!(
                daemon.running(),
                "the daemon exited early; log:\n{}",
                daemon.log()
            );
            assert!(
                Instant::now() < deadline,
                "the daemon did not come up within {READY_WITHIN:?}; log:\n{}",
                daemon.log()
            );
            thread::sleep(POLL);
        }
        daemon
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    fn log(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// Whether it exits on its own `within`.
    #[cfg(unix)]
    fn exits_within(&mut self, within: Duration) -> bool {
        poll_until(within, || !self.running())
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Who holds the project's writer slot.
#[cfg(unix)]
#[derive(Clone, Copy, Debug)]
enum Writer {
    Daemon,
    DirectSession,
}

/// A running writer of the project, stopped when dropped.
#[cfg(unix)]
enum RunningWriter {
    Daemon(Daemon),
    Session(Session),
}

#[cfg(unix)]
impl RunningWriter {
    /// Start a writer of kind `writer` and wait until it holds the writer slot.
    fn start(writer: Writer, project: &Path, scratch: &Path, envs: &[(&str, &str)]) -> Self {
        let running = match writer {
            Writer::Daemon => Self::Daemon(Daemon::start(project, scratch, "writer-daemon", envs)),
            Writer::DirectSession => {
                let mut session = Session::start_direct(project, scratch, "writer-session", envs);
                session.handshake();
                Self::Session(session)
            }
        };
        let pid = running.pid();
        assert!(
            poll_until(READY_WITHIN, || writer_pid(project) == Some(pid)),
            "{writer:?} {pid} never held the writer slot; it is held by {:?}",
            writer_pid(project)
        );
        running
    }

    fn pid(&self) -> u32 {
        match self {
            Self::Daemon(daemon) => daemon.pid(),
            Self::Session(session) => session.pid(),
        }
    }

    fn running(&mut self) -> bool {
        match self {
            Self::Daemon(daemon) => daemon.running(),
            Self::Session(session) => session.running(),
        }
    }

    /// Its log: the daemon's, or the session's stderr.
    fn log(&self) -> String {
        match self {
            Self::Daemon(daemon) => daemon.log(),
            Self::Session(session) => session.stderr(),
        }
    }
}

/// An open handle on the file `writer.pid` names now, so the test can still
/// ask whether anyone holds that file's lock once the path names another.
#[cfg(unix)]
struct SlotFile(File);

#[cfg(unix)]
impl SlotFile {
    fn open(project: &Path) -> Self {
        let path = codegraph_daemon::writer_pid_path(project).unwrap();
        Self(File::open(&path).unwrap_or_else(|error| panic!("open {}: {error}", path.display())))
    }

    /// Whether another process holds this file's lock: one non-blocking try,
    /// released at once when it succeeds.
    fn held(&self) -> bool {
        match self.0.try_lock() {
            Ok(()) => {
                self.0.unlock().unwrap();
                false
            }
            Err(fs::TryLockError::WouldBlock) => true,
            Err(fs::TryLockError::Error(error)) => panic!("probe a writer.pid lock: {error}"),
        }
    }
}

/// Replace `writer.pid` with a new regular file, the way a pull replaces an
/// ignored file.
#[cfg(unix)]
fn replace_writer_pid(project: &Path) {
    let path = codegraph_daemon::writer_pid_path(project).unwrap();
    let staged = path.with_file_name("writer.pid.pulled");
    fs::write(&staged, b"").unwrap();
    fs::rename(&staged, &path).unwrap();
}

/// The pid of a process that has exited.
#[cfg(unix)]
fn dead_pid() -> u32 {
    let mut child = Command::new("true").spawn().expect("run true");
    let pid = child.id();
    child.wait().unwrap();
    pid
}

#[cfg(unix)]
fn signal(pid: u32, number: libc::c_int) {
    let target = libc::pid_t::try_from(pid).unwrap();
    // SAFETY: kill(2) takes plain integers and touches no memory of ours.
    let sent = unsafe { libc::kill(target, number) };
    assert_eq!(
        sent,
        0,
        "signal {number} to {pid}: {}",
        std::io::Error::last_os_error()
    );
}

/// Holds a process stopped (`SIGSTOP`) until dropped (`SIGCONT`).
#[cfg(unix)]
struct Paused(u32);

#[cfg(unix)]
impl Paused {
    fn stop(pid: u32) -> Self {
        signal(pid, libc::SIGSTOP);
        Self(pid)
    }
}

#[cfg(unix)]
impl Drop for Paused {
    fn drop(&mut self) {
        signal(self.0, libc::SIGCONT);
    }
}

/// The inode of the entry at `path`, if there is one.
#[cfg(unix)]
fn inode(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt as _;
    fs::symlink_metadata(path).ok().map(|entry| entry.ino())
}

/// How long two writers may each hold a lock after `writer.pid` was replaced.
#[cfg(unix)]
const ONE_WRITER_WITHIN: Duration = Duration::from_secs(10);

/// A live writer holds the slot when a pull replaces `writer.pid` with a new
/// file, and a direct session starts next. The kernel lock of the first
/// writer stays on the old file, so the session can lock the new one: two
/// watchers would then both write the index. Within 10 s exactly one of the
/// two files is locked, the one the path names: the first writer took the new
/// file over, or gave the slot up once it found the new file held.
#[cfg(unix)]
#[rstest]
#[case::daemon(Writer::Daemon)]
#[case::direct_session(Writer::DirectSession)]
fn one_writer_remains_after_writer_pid_is_replaced(#[case] first: Writer) {
    let dir = TestDir::new("replaced");
    let project = indexed_project(&dir);
    let mut writer = RunningWriter::start(first, &project, dir.path(), &[]);

    let old = SlotFile::open(&project);
    replace_writer_pid(&project);
    let new = SlotFile::open(&project);
    let second = Session::start_direct(&project, dir.path(), "second-session", &[]);

    assert!(
        poll_until(READY_WITHIN, || new.held()),
        "{first:?}: nobody locked the new writer.pid; second session stderr:\n{}",
        second.stderr()
    );
    let started = Instant::now();
    let one_left = poll_until(ONE_WRITER_WITHIN, || new.held() && !old.held());
    assert!(
        one_left,
        "{first:?}: {:?} after writer.pid was replaced, the old file is still locked \
         ({}) and the new one too ({}): two writers. First writer {} running: {}; its log:\n{}\n\
         second session stderr:\n{}",
        started.elapsed(),
        old.held(),
        new.held(),
        writer.pid(),
        writer.running(),
        writer.log(),
        second.stderr()
    );
}

/// Start a session on a project whose record names the live process `pid`,
/// which is not CodeGraph, and require a daemon to come up and keep the index
/// live.
fn assert_a_session_starts_a_daemon_despite_a_record_naming(pid: u32, label: &str) {
    let dir = TestDir::new(label);
    let project = indexed_project(&dir);
    plant_record(&project, &record_naming(&project, pid));
    let mut session = Session::start(&project, dir.path(), "session", &[]);
    session.handshake();

    let mut daemon = None;
    let up = poll_until(READY_WITHIN, || {
        daemon = daemon_other_than(&project, &[pid]);
        daemon.is_some()
    });
    assert!(
        up,
        "no daemon came up within {READY_WITHIN:?} while the record named pid {pid}, a \
         process that is not CodeGraph; the record names {:?}; session stderr:\n{}",
        recorded_pid(&project),
        session.stderr()
    );
    let edited = "stateFilesEditAfterForeignRecord";
    write_live_source(&project, edited);
    session.wait_for_symbol(edited);
    session.close();
    stop_daemon(&project, daemon.unwrap());
}

/// A record naming a live process that is not CodeGraph, as a pid given to
/// another program leaves it, does not leave the project without a daemon: a
/// session starts one, an edit is synced, and the process is never signalled.
#[test]
fn a_record_naming_a_live_foreign_process_does_not_stop_the_daemon() {
    let mut foreign = Foreign::start();
    assert_a_session_starts_a_daemon_despite_a_record_naming(foreign.pid(), "foreign");
    assert!(
        foreign.running(),
        "the process the record named was signalled"
    );
}

/// The same for pid 1, another user's process here: its executable cannot be
/// read, its command line can.
#[cfg(target_os = "linux")]
#[test]
fn a_record_naming_another_users_process_does_not_stop_the_daemon() {
    assert!(
        codegraph_daemon::is_process_alive(1),
        "pid 1 must exist for this test"
    );
    assert_a_session_starts_a_daemon_despite_a_record_naming(1, "pid-one");
}

/// How a record names its pid.
#[derive(Clone, Copy, Debug)]
enum RecordFormat {
    /// The plain pid of old releases.
    Legacy,
    Json,
}

fn unlock(project: &Path, scratch: &Path) -> Ran {
    let mut command = codegraph(scratch, &["unlock"]);
    command.arg(project);
    run_bounded(command, scratch, "unlock")
}

/// `unlock` clears a record naming a live process that is not CodeGraph, in
/// either format, and never signals the process.
#[rstest]
#[case::legacy(RecordFormat::Legacy)]
#[case::json(RecordFormat::Json)]
fn unlock_clears_a_record_naming_a_foreign_process(#[case] format: RecordFormat) {
    let dir = TestDir::new("unlock");
    let project = indexed_project(&dir);
    let mut foreign = Foreign::start();
    let contents = match format {
        RecordFormat::Legacy => format!("{}\n", foreign.pid()),
        RecordFormat::Json => record_naming(&project, foreign.pid()),
    };
    plant_record(&project, &contents);

    let ran = unlock(&project, dir.path());
    assert!(
        ran.status.success(),
        "{format:?}: unlock failed: {}\n{}",
        ran.stdout,
        ran.stderr
    );
    assert!(
        fs::symlink_metadata(record_path(&project)).is_err(),
        "{format:?}: unlock kept the record naming pid {}, which is not CodeGraph; stdout:\n{}",
        foreign.pid(),
        ran.stdout
    );
    assert!(
        !ran.stdout.contains("No lock file found"),
        "{format:?}: unlock cleared the record but said there was none: {}",
        ran.stdout
    );
    assert!(
        foreign.running(),
        "{format:?}: unlock signalled the process the record named"
    );
}

/// `unlock` leaves the record of a running daemon of this build alone.
#[test]
fn unlock_leaves_the_record_of_a_running_daemon() {
    let dir = TestDir::new("unlock-live");
    let project = indexed_project(&dir);
    let mut daemon = Daemon::start(
        &project,
        dir.path(),
        "daemon",
        &[("CODEGRAPH_NO_WATCH", "1")],
    );
    let before = fs::read(record_path(&project)).unwrap();

    let ran = unlock(&project, dir.path());
    assert!(
        ran.status.success(),
        "unlock failed: {}\n{}",
        ran.stdout,
        ran.stderr
    );
    assert_eq!(
        fs::read(record_path(&project)).ok(),
        Some(before),
        "unlock changed the record of the running daemon; stdout:\n{}",
        ran.stdout
    );
    assert!(daemon.running(), "unlock stopped the running daemon");
    assert!(
        daemon_answers(&project, daemon.pid()),
        "the daemon no longer answers after unlock; its log:\n{}",
        daemon.log()
    );
}

/// Upper bound for a session to have a daemon again after its daemon died.
#[cfg(unix)]
const RESTART_WITHIN: Duration = Duration::from_secs(10);

/// Whether a daemon can publish its own record over one a pull planted.
#[cfg(unix)]
#[derive(Clone, Copy, Debug)]
enum Republish {
    /// It can, and does once it sees that the record names a process that is
    /// no daemon of the project.
    Allowed,
    /// The index folder is read-only from the pull until the daemon dies, so
    /// the planted record stays: the lease can tell that its daemon died only
    /// from the daemon's own pid.
    Blocked,
}

/// Keeps a folder read-only until dropped, then gives it its mode back.
#[cfg(unix)]
struct ReadOnly {
    path: PathBuf,
    mode: u32,
}

#[cfg(unix)]
impl ReadOnly {
    /// `None` when this process writes into a read-only folder anyway (root).
    fn set(path: &Path) -> Option<Self> {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(path).unwrap().permissions().mode();
        fs::set_permissions(path, fs::Permissions::from_mode(0o555)).unwrap();
        let guard = Self {
            path: path.to_path_buf(),
            mode,
        };
        let probe = path.join("read-only.probe");
        if File::create(&probe).is_ok() {
            let _ = fs::remove_file(&probe);
            return None;
        }
        Some(guard)
    }
}

#[cfg(unix)]
impl Drop for ReadOnly {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(self.mode));
    }
}

/// A cold session keeps a lease on the daemon it started. A pull replaces the
/// record with one naming a live process that is not CodeGraph, the session
/// attaches to its daemon again, and then the daemon dies. The lease ends with
/// the daemon, whatever the record names: within 10 s the session has a new
/// daemon, and the next edit is synced. In the second case the daemon cannot
/// publish its own record again before it dies, so the record names the other
/// process all along.
#[cfg(unix)]
#[rstest]
#[case::republished(Republish::Allowed)]
#[case::record_kept(Republish::Blocked)]
fn a_lease_ends_when_its_daemon_dies_whatever_the_record_says(#[case] republish: Republish) {
    let dir = TestDir::new("lease");
    let project = indexed_project(&dir);
    let idle = Duration::from_secs(2);
    let idle_ms = idle.as_millis().to_string();
    let mut session = Session::start(
        &project,
        dir.path(),
        "session",
        &[("CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS", idle_ms.as_str())],
    );
    session.handshake();
    let mut first = None;
    assert!(
        poll_until(READY_WITHIN, || {
            first = daemon_other_than(&project, &[]);
            first.is_some()
        }),
        "the cold session started no daemon; stderr:\n{}",
        session.stderr()
    );
    let first = first.unwrap();
    // A daemon with no client exits after its two-second idle timeout, so one
    // still running three seconds on is held by the session's lease.
    let held = |when: &str, session: &Session| {
        assert!(
            !poll_until(Duration::from_secs(3), || {
                !codegraph_daemon::is_process_alive(first)
            }),
            "{when}: the daemon {first} exited although the session keeps a lease on it; \
             stderr:\n{}",
            session.stderr()
        );
    };
    held("after the cold start", &session);
    session.wait_for_symbol(SYMBOL);

    let mut foreign = Foreign::start();
    plant_record(&project, &record_naming(&project, foreign.pid()));
    let read_only = match republish {
        Republish::Allowed => None,
        Republish::Blocked => {
            let read_only = ReadOnly::set(record_path(&project).parent().unwrap());
            if read_only.is_none() {
                eprintln!(
                    "this process writes into read-only folders, so the daemon can still \
                     publish its record"
                );
            }
            read_only
        }
    };
    held("after the record was replaced", &session);
    if let Some(read_only) = read_only {
        assert_eq!(
            recorded_pid(&project),
            Some(foreign.pid()),
            "precondition: the daemon {first} could not publish its record over the planted one"
        );
        // A stopped daemon cannot publish its record once the folder is
        // writable again, and it dies stopped.
        signal(first, libc::SIGSTOP);
        drop(read_only);
    }
    signal(first, libc::SIGKILL);
    assert!(
        poll_until(READY_WITHIN, || !codegraph_daemon::is_process_alive(first)),
        "the killed daemon {first} is still alive"
    );

    let mut second = None;
    let restarted = poll_until(RESTART_WITHIN, || {
        second = daemon_other_than(&project, &[first, foreign.pid()]);
        second.is_some()
    });
    assert!(
        restarted,
        "{RESTART_WITHIN:?} after its daemon {first} died, the session has no daemon: the \
         record still names {:?} (the process that is not CodeGraph is {}); stderr:\n{}",
        recorded_pid(&project),
        foreign.pid(),
        session.stderr()
    );
    let edited = "stateFilesEditAfterLeaseLost";
    write_live_source(&project, edited);
    session.wait_for_symbol(edited);
    assert!(
        foreign.running(),
        "the process the record named was signalled"
    );
    session.close();
    stop_daemon(&project, second.unwrap());
}

/// What runs while the live daemon's record names a dead pid.
#[cfg(unix)]
#[derive(Clone, Copy, Debug)]
enum Starter {
    /// A second daemon started directly, as a session spawns one.
    SecondDaemon,
    /// `codegraph sync`, which shares the recovery with `index`.
    Sync,
}

/// The sidecar `suffix` of the database `db`.
fn sidecar(db: &Path, suffix: &str) -> PathBuf {
    let mut path = db.as_os_str().to_os_string();
    path.push(suffix);
    PathBuf::from(path)
}

/// A live daemon serves the project, and another connection has its database
/// open, with `-wal` and `-shm`. A pull replaces the record with one naming a
/// dead pid, and a second daemon starts, or `codegraph sync` runs, before the
/// live daemon publishes its record again: the test holds the daemon stopped
/// meanwhile, the way a busy daemon misses its republishing tick. Neither
/// removes the sidecars: `-shm` keeps its inode, afterwards the open
/// connection reads what the live daemon synced, and once it closes, after
/// the daemon's sync connection, no `-wal` or `-shm` is left and the session
/// finds the edit.
#[cfg(unix)]
#[rstest]
#[case::second_daemon(Starter::SecondDaemon)]
#[case::sync(Starter::Sync)]
fn startup_recovery_never_removes_sidecars_under_a_live_daemon(#[case] starter: Starter) {
    let dir = TestDir::new("sidecars");
    let project = indexed_project(&dir);
    let mut daemon = Daemon::start(&project, dir.path(), "daemon", &[]);
    let mut session = Session::start(&project, dir.path(), "session", &[]);
    session.handshake();
    session.wait_for_symbol(SYMBOL);

    let db = codegraph_core::IndexPaths::resolve(&project, None)
        .unwrap()
        .current_db();
    let reader = rusqlite::Connection::open(&db).unwrap();
    let nodes: i64 = reader
        .query_row("SELECT count(*) FROM nodes", [], |row| row.get(0))
        .unwrap();
    assert!(nodes > 0, "the index has no nodes");
    let shm = sidecar(&db, "-shm");
    let shm_inode = inode(&shm).expect("a connection that read the database keeps -shm");

    let ran = {
        let _paused = Paused::stop(daemon.pid());
        plant_record(&project, &record_naming(&project, dead_pid()));
        let command = match starter {
            Starter::SecondDaemon => Daemon::command(&project, dir.path(), &[]),
            Starter::Sync => {
                let mut command = codegraph(dir.path(), &["sync"]);
                command.arg(&project);
                command
            }
        };
        run_bounded(command, dir.path(), "starter")
    };
    assert_eq!(
        inode(&shm),
        Some(shm_inode),
        "{starter:?} removed or replaced -shm while the live daemon {} served and a \
         connection had the database open; it exited with {}:\n{}{}",
        daemon.pid(),
        ran.status,
        ran.stdout,
        ran.stderr
    );
    assert!(
        daemon.running(),
        "the live daemon exited; its log:\n{}",
        daemon.log()
    );
    assert!(
        poll_until(READY_WITHIN, || daemon_answers(&project, daemon.pid())),
        "the live daemon did not own its record again; it names {:?}",
        recorded_pid(&project)
    );

    // A query refuses an index whose `-wal` another connection keeps (the
    // read gate wants it free of sidecars), so the open connection reads the
    // sync first and closes before the session queries.
    let edited = "stateFilesEditAfterRecovery";
    write_live_source(&project, edited);
    let synced = poll_until(EDIT_VISIBLE_WITHIN, || {
        reader
            .query_row(
                "SELECT count(*) FROM nodes WHERE name = ?1",
                [edited],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
            > 0
    });
    assert!(
        synced,
        "the open connection does not read what the live daemon synced"
    );

    // The open connection closes after the daemon's sync connection, as the
    // last one. SQLite removes `-wal` and `-shm` only in a close that takes
    // the exclusive lock, and two connections that close at once each see the
    // other and leave both behind with no connection holding them. A sync
    // holds the exclusive index lease while its connection is open, and
    // closes that connection before it releases the lease: a shared lock on
    // the index lock file means the sync connection has closed, and while the
    // test holds it no sync opens another.
    let lock = File::open(
        codegraph_core::IndexPaths::resolve(&project, None)
            .unwrap()
            .permanent_lock(),
    )
    .unwrap();
    assert!(
        poll_until(EDIT_VISIBLE_WITHIN, || match lock.try_lock_shared() {
            Ok(()) => true,
            Err(fs::TryLockError::WouldBlock) => false,
            Err(fs::TryLockError::Error(error)) => panic!("probe the index lock: {error}"),
        }),
        "the live daemon held the index lease for {EDIT_VISIBLE_WITHIN:?} after its sync"
    );
    drop(reader);
    let left: Vec<String> = ["-wal", "-shm"]
        .into_iter()
        .map(|suffix| sidecar(&db, suffix))
        .filter(|path| path.exists())
        .map(|path| path.display().to_string())
        .collect();
    assert!(
        left.is_empty(),
        "the last connection to close left {left:?} behind"
    );
    lock.unlock().unwrap();
    session.wait_for_symbol(edited);
    session.close();
}

/// Read the database `db` through a read-only connection and close it as the
/// last one. A read-only connection cannot fold the log back, so its close
/// leaves `-wal` and `-shm` that no connection holds.
fn read_through_a_read_only_connection(db: &Path) {
    let reader =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let nodes: i64 = reader
        .query_row("SELECT count(*) FROM nodes", [], |row| row.get(0))
        .unwrap();
    assert!(nodes > 0, "the index has no nodes");
}

/// A read-only connection reads the database of a project a live daemon
/// serves and closes last, leaving `-wal` and `-shm` that no connection
/// holds. The daemon's next search of its own project answers: the daemon
/// folds them back into the index, and both are gone. Without that, every
/// read is refused until the next edit makes the daemon sync.
#[test]
fn a_live_daemon_folds_sidecars_no_connection_holds() {
    let dir = TestDir::new("orphan");
    let project = indexed_project(&dir);
    let mut daemon = Daemon::start(&project, dir.path(), "daemon", &[]);
    let mut session = Session::start(&project, dir.path(), "session", &[]);
    session.handshake();
    session.wait_for_symbol(SYMBOL);

    let db = codegraph_core::IndexPaths::resolve(&project, None)
        .unwrap()
        .current_db();
    read_through_a_read_only_connection(&db);
    let (wal, shm) = (sidecar(&db, "-wal"), sidecar(&db, "-shm"));
    assert!(
        wal.exists() && shm.exists(),
        "the read-only connection left no sidecars to fold: -wal {}, -shm {}",
        wal.exists(),
        shm.exists()
    );

    let answered = session.search(SYMBOL);
    assert!(
        answered.contains(SYMBOL) && answered.contains("src/live.ts"),
        "the live daemon refused its own project's search: {answered}\ndaemon log:\n{}",
        daemon.log()
    );
    assert!(
        !wal.exists() && !shm.exists(),
        "sidecars remain after the search: -wal {}, -shm {}",
        wal.exists(),
        shm.exists()
    );
    assert!(
        daemon.running(),
        "the live daemon exited; its log:\n{}",
        daemon.log()
    );
    session.close();
}

/// A connection that has read the database of a project a live daemon serves
/// holds its `-wal` and `-shm`. While it is open the daemon's search is
/// refused, both keep their inodes, and the connection still reads; once it
/// closes, the last connection, SQLite removes both and the search answers.
/// Unix only: it compares inodes.
#[cfg(unix)]
#[test]
fn a_live_daemon_leaves_sidecars_an_open_connection_holds() {
    let dir = TestDir::new("held");
    let project = indexed_project(&dir);
    let daemon = Daemon::start(&project, dir.path(), "daemon", &[]);
    let mut session = Session::start(&project, dir.path(), "session", &[]);
    session.handshake();
    session.wait_for_symbol(SYMBOL);

    let db = codegraph_core::IndexPaths::resolve(&project, None)
        .unwrap()
        .current_db();
    let holder = rusqlite::Connection::open(&db).unwrap();
    let nodes = |conn: &rusqlite::Connection| -> i64 {
        conn.query_row("SELECT count(*) FROM nodes", [], |row| row.get(0))
            .unwrap()
    };
    assert!(nodes(&holder) > 0, "the index has no nodes");
    let (wal, shm) = (sidecar(&db, "-wal"), sidecar(&db, "-shm"));
    let wal_inode = inode(&wal).expect("a connection that read the database keeps -wal");
    let shm_inode = inode(&shm).expect("a connection that read the database keeps -shm");

    let refused = session.search(SYMBOL);
    assert!(
        refused.contains("unexpected SQLite sidecar"),
        "the search did not refuse the sidecars an open connection holds: {refused}"
    );
    assert_eq!(inode(&wal), Some(wal_inode), "-wal was removed or replaced");
    assert_eq!(inode(&shm), Some(shm_inode), "-shm was removed or replaced");
    assert!(nodes(&holder) > 0, "the open connection no longer reads");

    drop(holder);
    assert!(
        !wal.exists() && !shm.exists(),
        "SQLite kept sidecars after the last connection closed: -wal {}, -shm {}",
        wal.exists(),
        shm.exists()
    );
    let answered = session.search(SYMBOL);
    assert!(
        answered.contains(SYMBOL) && answered.contains("src/live.ts"),
        "the search did not answer once the connection closed: {answered}\ndaemon log:\n{}",
        daemon.log()
    );
    session.close();
}

/// A direct session (`CODEGRAPH_NO_DAEMON=1`) is no daemon: after a read-only
/// connection leaves `-wal` and `-shm` that no connection holds, its search
/// is still refused and both stay.
#[test]
fn a_direct_session_leaves_sidecars_nobody_holds() {
    let dir = TestDir::new("direct");
    let project = indexed_project(&dir);
    let mut session = Session::start_direct(&project, dir.path(), "session", &[]);
    session.handshake();
    session.wait_for_symbol(SYMBOL);

    let db = codegraph_core::IndexPaths::resolve(&project, None)
        .unwrap()
        .current_db();
    read_through_a_read_only_connection(&db);
    let (wal, shm) = (sidecar(&db, "-wal"), sidecar(&db, "-shm"));
    assert!(
        wal.exists() && shm.exists(),
        "the read-only connection left no sidecars: -wal {}, -shm {}",
        wal.exists(),
        shm.exists()
    );

    let refused = session.search(SYMBOL);
    assert!(
        refused.contains("unexpected SQLite sidecar"),
        "the direct session answered over sidecars it does not fold: {refused}"
    );
    assert!(
        wal.exists() && shm.exists(),
        "the direct session removed sidecars: -wal {}, -shm {}",
        wal.exists(),
        shm.exists()
    );
    session.close();
}

/// How soon a live daemon answers a read it refuses while a connection in
/// SQLite's exclusive locking mode holds the index. The recovery that runs
/// first stops waiting for SQLite's locks when its 500 ms lease bound
/// (`codegraph_store::STALE_SIDECAR_RECOVERY_WAIT`) ends; two seconds leave
/// room for a loaded host and stay well below the five seconds SQLite's
/// ordinary lock wait takes.
const REFUSED_WITHIN: Duration = Duration::from_secs(2);

/// The length and modification time of the file at `path`, read without
/// opening it: closing any descriptor of the database in this process would
/// drop the locks a connection of this process holds on it.
fn unopened_state(path: &Path) -> Option<(u64, SystemTime)> {
    let metadata = fs::symlink_metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().unwrap()))
}

/// A connection in SQLite's exclusive locking mode that has read the
/// database of a project a live daemon serves keeps its `-wal` and its lock
/// until it closes, so every other connection's locks wait for it. The
/// daemon's search is refused within [`REFUSED_WITHIN`], as it is for any
/// open connection, the database and its `-wal` are left as they were, and
/// the daemon logs no failure. Once the connection closes, the search
/// answers.
#[test]
fn a_live_daemon_refuses_at_once_while_an_exclusive_connection_holds() {
    let dir = TestDir::new("exclusive");
    let project = indexed_project(&dir);
    let daemon = Daemon::start(&project, dir.path(), "daemon", &[]);
    let mut session = Session::start(&project, dir.path(), "session", &[]);
    session.handshake();
    session.wait_for_symbol(SYMBOL);

    let db = codegraph_core::IndexPaths::resolve(&project, None)
        .unwrap()
        .current_db();
    let holder = rusqlite::Connection::open(&db).unwrap();
    let mode: String = holder
        .query_row("PRAGMA locking_mode=EXCLUSIVE", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "exclusive", "SQLite kept the {mode} locking mode");
    let nodes: i64 = holder
        .query_row("SELECT count(*) FROM nodes", [], |row| row.get(0))
        .unwrap();
    assert!(nodes > 0, "the index has no nodes");
    let wal = sidecar(&db, "-wal");
    let held = (unopened_state(&db), unopened_state(&wal));
    assert!(held.1.is_some(), "the exclusive connection keeps no -wal");

    let asked = Instant::now();
    let refused = session.search(SYMBOL);
    let took = asked.elapsed();
    assert!(
        refused.contains("unexpected SQLite sidecar"),
        "the search did not refuse the sidecar an open connection holds: {refused}\n\
         daemon log:\n{}",
        daemon.log()
    );
    assert!(
        took < REFUSED_WITHIN,
        "the refused search took {took:?}, not under {REFUSED_WITHIN:?}; daemon log:\n{}",
        daemon.log()
    );
    assert_eq!(
        (unopened_state(&db), unopened_state(&wal)),
        held,
        "the database or its -wal changed under the open connection"
    );
    let log = daemon.log();
    assert!(
        !log.contains("could not fold") && !log.contains("failed to configure SQLite pragmas"),
        "the daemon logged a failure for a database another connection holds:\n{log}"
    );

    drop(holder);
    let answered = session.search(SYMBOL);
    assert!(
        answered.contains(SYMBOL) && answered.contains("src/live.ts"),
        "the search did not answer once the connection closed: {answered}\ndaemon log:\n{}",
        daemon.log()
    );
    session.close();
}

/// A daemon whose project folder is deleted exits once the project has stayed
/// gone for the grace period (one second here), long before its idle timeout.
///
/// The project goes away in one rename, and the moved folder is deleted only
/// once the daemon has exited. On every lifecycle tick the daemon writes its
/// record back at the project path when it is missing, and a recursive delete
/// empties `.codegraph/` before it removes the folder itself: a record written
/// in between fails that last step with `DirectoryNotEmpty`. A rename cannot
/// fail that way, and after it those writes find no folder. The daemon judges
/// the project by its path, so it sees the same as after a delete.
/// Unix only: on Windows the daemon's open files keep the folder from going.
#[cfg(unix)]
#[test]
fn a_daemon_leaves_once_its_project_is_gone() {
    let dir = TestDir::new("gone");
    let project = indexed_project(&dir);
    let mut daemon = Daemon::start(&project, dir.path(), "daemon", &[(GONE_GRACE_ENV, "1000")]);
    let gone = dir.path().join("project-gone");
    fs::rename(&project, &gone).unwrap();
    assert!(
        daemon.exits_within(Duration::from_secs(5)),
        "the daemon still runs 5 s after its project went away (grace 1 s); its log:\n{}",
        daemon.log()
    );
    fs::remove_dir_all(&gone).unwrap();
}

/// A project that comes back within the grace period, as a network share that
/// dropped out does, keeps its daemon running and answering.
#[cfg(unix)]
#[test]
fn a_daemon_stays_when_its_project_comes_back_within_the_grace() {
    let dir = TestDir::new("back");
    let project = indexed_project(&dir);
    let mut daemon = Daemon::start(&project, dir.path(), "daemon", &[(GONE_GRACE_ENV, "3000")]);
    let away = dir.path().join("project-away");
    fs::rename(&project, &away).unwrap();
    // Gone for a sixth of the grace period.
    thread::sleep(Duration::from_millis(500));
    fs::rename(&away, &project).unwrap();
    assert!(
        !daemon.exits_within(Duration::from_secs(9)),
        "the daemon exited although its project came back within the grace period; its \
         log:\n{}",
        daemon.log()
    );
    assert!(
        daemon_answers(&project, daemon.pid()),
        "the daemon no longer answers; its log:\n{}",
        daemon.log()
    );
}

/// Upper bound for a daemon to notice what was done to its socket or record:
/// a few lifecycle ticks, the two-second interval of its record probe, and
/// slack for a loaded runner.
#[cfg(unix)]
const NOTICE_WITHIN: Duration = Duration::from_secs(10);

/// The socket the project's daemon bound, as its record names it.
#[cfg(unix)]
fn bound_socket(project: &Path) -> PathBuf {
    codegraph_daemon::recorded_socket_path(project).unwrap()
}

/// A pull replaces the daemon's socket with a file. No client reaches the
/// daemon any more, so it drains and exits at once, well inside the minute of
/// grace set here, and leaves the file that took its socket's place alone.
#[cfg(unix)]
#[test]
fn a_daemon_whose_socket_is_replaced_leaves_the_replacement_alone() {
    let dir = TestDir::new("sock-replaced");
    let project = indexed_project(&dir);
    let mut daemon = Daemon::start(&project, dir.path(), "daemon", &[(GONE_GRACE_ENV, "60000")]);
    let socket = bound_socket(&project);
    let staged = socket.with_file_name("daemon.sock.pulled");
    fs::write(&staged, b"pulled").unwrap();
    fs::rename(&staged, &socket).unwrap();
    let planted = inode(&socket);
    assert!(
        daemon.exits_within(Duration::from_secs(5)),
        "the daemon still runs 5 s after a file replaced its socket {}; its log:\n{}",
        socket.display(),
        daemon.log()
    );
    assert_eq!(
        (inode(&socket), fs::read(&socket).ok()),
        (planted, Some(b"pulled".to_vec())),
        "the exiting daemon removed or changed the file that replaced its socket"
    );
}

/// A daemon whose socket was deleted cannot be reached; once the socket has
/// stayed missing for the grace period (one second here) the daemon exits.
#[cfg(unix)]
#[test]
fn a_daemon_leaves_once_its_socket_is_gone_for_the_grace() {
    let dir = TestDir::new("sock-gone");
    let project = indexed_project(&dir);
    let mut daemon = Daemon::start(&project, dir.path(), "daemon", &[(GONE_GRACE_ENV, "1000")]);
    fs::remove_file(bound_socket(&project)).unwrap();
    assert!(
        daemon.exits_within(Duration::from_secs(5)),
        "the daemon still runs 5 s after its socket was deleted (grace 1 s); its log:\n{}",
        daemon.log()
    );
}

/// A socket moved away and back within the grace period is the socket the
/// daemon bound: the daemon keeps running and answering.
#[cfg(unix)]
#[test]
fn a_daemon_stays_when_its_socket_comes_back_within_the_grace() {
    let dir = TestDir::new("sock-back");
    let project = indexed_project(&dir);
    let mut daemon = Daemon::start(&project, dir.path(), "daemon", &[(GONE_GRACE_ENV, "3000")]);
    let socket = bound_socket(&project);
    let away = socket.with_file_name("daemon.sock.away");
    fs::rename(&socket, &away).unwrap();
    thread::sleep(Duration::from_millis(500));
    fs::rename(&away, &socket).unwrap();
    assert!(
        !daemon.exits_within(Duration::from_secs(9)),
        "the daemon exited although its socket came back within the grace period; its log:\n{}",
        daemon.log()
    );
    assert!(
        daemon_answers(&project, daemon.pid()),
        "the daemon no longer answers; its log:\n{}",
        daemon.log()
    );
}

/// A listener at one of the project's rendezvous candidates that answers each
/// connection with the hello of a daemon of the project named `pid`, the way
/// another daemon of the project would. It removes its socket when dropped.
#[cfg(unix)]
struct OtherDaemon {
    socket: PathBuf,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    accept: Option<thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl OtherDaemon {
    fn start(project: &Path, socket: &Path, pid: u32) -> Self {
        use std::sync::atomic::Ordering;

        let identity = codegraph_core::IndexPaths::resolve(project, None)
            .unwrap()
            .project_identity()
            .to_string();
        let hello = json!({
            "codegraph": env!("CARGO_PKG_VERSION"),
            "pid": pid,
            "socketPath": socket.to_string_lossy(),
            "protocol": 1,
            "projectIdentity": identity,
        });
        let hello = format!("{hello}\n");
        let listener = std::os::unix::net::UnixListener::bind(socket)
            .unwrap_or_else(|error| panic!("bind {}: {error}", socket.display()));
        listener.set_nonblocking(true).unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let accept = {
            let stop = std::sync::Arc::clone(&stop);
            thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.write_all(hello.as_bytes());
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            })
        };
        Self {
            socket: socket.to_path_buf(),
            stop,
            accept: Some(accept),
        }
    }
}

#[cfg(unix)]
impl Drop for OtherDaemon {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
        let _ = fs::remove_file(&self.socket);
    }
}

/// Another daemon of the project answers at its other rendezvous candidate,
/// and the record names it. The running daemon steps aside for it: it drains
/// and exits, and leaves that daemon's record and socket alone.
#[cfg(unix)]
#[test]
fn a_daemon_steps_aside_for_another_daemon_its_record_names() {
    let dir = TestDir::new("other-daemon");
    let project = indexed_project(&dir);
    let mut daemon = Daemon::start(&project, dir.path(), "daemon", &[]);
    let own = bound_socket(&project);
    let elsewhere = codegraph_daemon::daemon_socket_candidates(&project)
        .unwrap()
        .into_iter()
        .find(|candidate| *candidate != own)
        .expect("the project has a second rendezvous candidate");
    let other_pid = std::process::id();
    let _other = OtherDaemon::start(&project, &elsewhere, other_pid);
    let record = codegraph_daemon::encode_lock_info(&codegraph_daemon::DaemonLockInfo {
        pid: other_pid,
        version: env!("CARGO_PKG_VERSION").to_string(),
        socket_path: elsewhere.clone(),
        started_at: 1,
    })
    .unwrap();
    plant_record(&project, &record);
    assert!(
        daemon.exits_within(NOTICE_WITHIN),
        "the daemon still runs {NOTICE_WITHIN:?} after its record came to name another daemon \
         of the project, {other_pid} at {}; its log:\n{}",
        elsewhere.display(),
        daemon.log()
    );
    assert_eq!(
        fs::read_to_string(record_path(&project)).ok(),
        Some(record),
        "the exiting daemon changed the record of the daemon it stepped aside for"
    );
    assert!(
        inode(&elsewhere).is_some(),
        "the exiting daemon removed the other daemon's socket"
    );
}

/// A pull replaces the record with one naming a live process that is no
/// daemon. The running daemon judges it: no other daemon of the project
/// answers, so it publishes its own record over it and keeps serving.
#[cfg(unix)]
#[test]
fn a_daemon_takes_its_record_back_from_a_process_that_is_no_daemon() {
    let dir = TestDir::new("record-back");
    let project = indexed_project(&dir);
    let mut daemon = Daemon::start(&project, dir.path(), "daemon", &[]);
    let mut foreign = Foreign::start();
    plant_record(&project, &record_naming(&project, foreign.pid()));
    assert!(
        poll_until(NOTICE_WITHIN, || daemon_answers(&project, daemon.pid())),
        "{NOTICE_WITHIN:?} after the record came to name {}, which is no daemon, it names {:?}, \
         not the running daemon {}; its log:\n{}",
        foreign.pid(),
        recorded_pid(&project),
        daemon.pid(),
        daemon.log()
    );
    assert!(
        daemon.running(),
        "the daemon exited; its log:\n{}",
        daemon.log()
    );
    assert!(
        foreign.running(),
        "the process the record named was signalled"
    );
}

/// What a planted `writer.pid` link points at.
#[cfg(unix)]
#[derive(Clone, Copy, Debug)]
enum LinkTarget {
    Stdin,
    DevZero,
    /// A path in a directory that does not exist.
    Dangling,
}

/// A pull replaced `writer.pid` with a link. A direct session replaces the
/// link itself with a regular file, takes the writer slot and keeps the index
/// live; nothing is created at the link's target.
#[cfg(unix)]
#[rstest]
#[case::stdin(LinkTarget::Stdin)]
#[case::dev_zero(LinkTarget::DevZero)]
#[case::dangling(LinkTarget::Dangling)]
fn a_non_regular_writer_pid_is_repaired(#[case] target: LinkTarget) {
    let dir = TestDir::new("link");
    let project = indexed_project(&dir);
    let writer = codegraph_daemon::writer_pid_path(&project).unwrap();
    let absent = dir.path().join("absent");
    let to = match target {
        LinkTarget::Stdin => PathBuf::from("/dev/stdin"),
        LinkTarget::DevZero => PathBuf::from("/dev/zero"),
        LinkTarget::Dangling => absent.join("writer.pid"),
    };
    let _ = fs::remove_file(&writer);
    std::os::unix::fs::symlink(&to, &writer).unwrap();

    let mut session = Session::start_direct(&project, dir.path(), "session", &[]);
    session.handshake();
    let pid = session.pid();
    assert!(
        poll_until(READY_WITHIN, || writer_pid(&project) == Some(pid)),
        "{target:?}: the session never held the writer slot; stderr:\n{}",
        session.stderr()
    );
    let entry = fs::symlink_metadata(&writer).unwrap();
    assert!(
        entry.file_type().is_file(),
        "{target:?}: writer.pid is still not a regular file: {:?}",
        entry.file_type()
    );
    assert!(
        fs::symlink_metadata(&absent).is_err(),
        "{target:?}: something was created where the link pointed"
    );
    let edited = "stateFilesEditAfterRepair";
    write_live_source(&project, edited);
    session.wait_for_symbol(edited);
    session.close();
}

/// A `writer.pid` that is a directory cannot be replaced by a rename: a direct
/// session still stops with an error naming it, and the directory stays as it
/// was.
#[cfg(unix)]
#[test]
fn a_writer_pid_directory_still_fails_closed() {
    let dir = TestDir::new("dir");
    let project = indexed_project(&dir);
    let writer = codegraph_daemon::writer_pid_path(&project).unwrap();
    let _ = fs::remove_file(&writer);
    fs::create_dir(&writer).unwrap();
    fs::write(writer.join("kept.txt"), b"kept").unwrap();

    let mut session = Session::start_direct(&project, dir.path(), "session", &[]);
    assert!(
        session.exits_within(READY_WITHIN),
        "a direct session runs with a directory at writer.pid; stderr:\n{}",
        session.stderr()
    );
    assert!(
        session.stderr().contains("writer.pid"),
        "the error must name writer.pid; stderr:\n{}",
        session.stderr()
    );
    assert!(fs::symlink_metadata(&writer).unwrap().is_dir());
    assert_eq!(fs::read(writer.join("kept.txt")).unwrap(), b"kept");
}

/// The same for a directory junction on Windows, which a rename cannot
/// replace either; the junction and what it points at stay as they were.
#[cfg(windows)]
#[test]
fn a_writer_pid_directory_link_still_fails_closed() {
    let dir = TestDir::new("junction");
    let project = indexed_project(&dir);
    let writer = codegraph_daemon::writer_pid_path(&project).unwrap();
    let target = dir.path().join("junction-target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("kept.txt"), b"kept").unwrap();
    let _ = fs::remove_file(&writer);
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&writer)
        .arg(&target)
        .stdout(Stdio::null())
        .status()
        .expect("run mklink /J");
    assert!(made.success(), "mklink /J failed");

    let mut session = Session::start_direct(&project, dir.path(), "session", &[]);
    assert!(
        session.exits_within(READY_WITHIN),
        "a direct session runs with a directory junction at writer.pid; stderr:\n{}",
        session.stderr()
    );
    assert!(
        session.stderr().contains("writer.pid"),
        "the error must name writer.pid; stderr:\n{}",
        session.stderr()
    );
    assert!(
        fs::symlink_metadata(&writer)
            .unwrap()
            .file_type()
            .is_symlink(),
        "the junction at writer.pid was replaced"
    );
    assert_eq!(fs::read(target.join("kept.txt")).unwrap(), b"kept");
    assert_eq!(fs::read_dir(&target).unwrap().count(), 1);
    fs::remove_dir(&writer).unwrap();
}

/// What `codegraph_status` says while the session's own watcher keeps the
/// index live.
#[cfg(unix)]
const WATCHING: &str = "**Auto-sync:** watching";

/// Upper bound for a writer to give its slot up once `writer.pid` is deleted:
/// a one-second grace period plus a direct session's five-second check.
#[cfg(unix)]
const GIVE_UP_WITHIN: Duration = Duration::from_secs(15);

/// `writer.pid` is deleted under a live writer, as `rm -rf .codegraph` or an
/// interrupted `uninit --force` leaves it. The writer never creates it again,
/// and once it has stayed missing for the grace period (one second here) the
/// writer gives the slot up: a daemon exits, and a direct session releases the
/// lock, no longer reports auto-sync as watching, and keeps answering reads.
#[cfg(unix)]
#[rstest]
#[case::daemon(Writer::Daemon)]
#[case::direct_session(Writer::DirectSession)]
fn a_writer_gives_up_a_deleted_writer_pid_after_the_grace(#[case] kind: Writer) {
    let dir = TestDir::new("deleted");
    let project = indexed_project(&dir);
    let mut writer = RunningWriter::start(kind, &project, dir.path(), &[(GONE_GRACE_ENV, "1000")]);
    let path = codegraph_daemon::writer_pid_path(&project).unwrap();
    let held = SlotFile::open(&project);
    if let RunningWriter::Session(session) = &mut writer {
        assert!(
            session.status().contains(WATCHING),
            "a direct writer does not report auto-sync as watching: {}",
            session.status()
        );
    }
    fs::remove_file(&path).unwrap();

    let gave_up = match &mut writer {
        RunningWriter::Daemon(daemon) => daemon.exits_within(GIVE_UP_WITHIN),
        RunningWriter::Session(_) => poll_until(GIVE_UP_WITHIN, || !held.held()),
    };
    assert!(
        gave_up,
        "{kind:?}: {GIVE_UP_WITHIN:?} after writer.pid was deleted the writer still holds the \
         slot; its log:\n{}",
        writer.log()
    );
    assert!(
        fs::symlink_metadata(&path).is_err(),
        "{kind:?}: writer.pid was created again"
    );
    if let RunningWriter::Session(session) = &mut writer {
        assert!(
            session.running(),
            "the direct session exited instead of serving reads; stderr:\n{}",
            session.stderr()
        );
        let found = session.search(SYMBOL);
        assert!(
            found.contains(SYMBOL),
            "the session stopped answering: {found}"
        );
        assert!(
            poll_until(Duration::from_secs(5), || !session
                .status()
                .contains(WATCHING)),
            "the session still reports auto-sync as watching after it gave the writer slot up: \
             {}",
            session.status()
        );
    }
}

/// The registry entry of an HTTP server names a live process that is not a
/// CodeGraph server, as a pid given to another program leaves it. `http stop`
/// removes the entry, says why it sent no signal, and leaves the process
/// running; `http list` does not show it as a running server.
#[test]
fn http_stop_never_signals_a_process_that_is_not_the_server() {
    use codegraph_daemon::http_registry::{HttpMode, HttpServerInfo, now_millis, registry_file};

    let dir = TestDir::new("http");
    let registry = dir.path().join("http-registry");
    fs::create_dir_all(&registry).unwrap();
    let mut foreign = Foreign::start();
    let addr = "127.0.0.1:47391";
    let entry = registry_file(&registry, addr);
    let info = HttpServerInfo {
        pid: foreign.pid(),
        addr: addr.to_string(),
        mode: HttpMode::Global,
        project: None,
        started_at: now_millis(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        log_file: None,
        boot_id: None,
        start_ticks: None,
    };
    fs::write(&entry, serde_json::to_string_pretty(&info).unwrap()).unwrap();

    let list = run_bounded(
        codegraph(dir.path(), &["http", "list"]),
        dir.path(),
        "http-list",
    );
    let stop = run_bounded(
        codegraph(dir.path(), &["http", "stop", addr]),
        dir.path(),
        "http-stop",
    );
    assert!(
        stop.status.success(),
        "http stop failed: {}\n{}",
        stop.stdout,
        stop.stderr
    );
    assert!(
        foreign.running(),
        "http stop signalled pid {}, which is not a CodeGraph server; it printed:\n{}",
        foreign.pid(),
        stop.stdout
    );
    assert!(
        !entry.exists(),
        "http stop kept the entry naming a process that is not the server: {}",
        stop.stdout
    );
    assert!(
        stop.stdout.contains(&foreign.pid().to_string()) && stop.stdout.contains("not a CodeGraph"),
        "http stop must say it sent no signal because pid {} is not a CodeGraph server: {}",
        foreign.pid(),
        stop.stdout
    );
    assert!(
        !list.stdout.contains(addr),
        "http list shows a process that is not a CodeGraph server as running:\n{}",
        list.stdout
    );
}
