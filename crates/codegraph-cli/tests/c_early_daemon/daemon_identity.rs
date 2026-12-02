//! A session attaches only to a daemon that runs as this user, and a daemon
//! serves only clients of this user.
//!
//! Another local user can take a project's rendezvous before this user's
//! daemon binds it: the tmpdir fallback socket on Unix lives in a shared
//! directory, and the Windows pipe name sits in the global namespace. A
//! session that attached there would hand its tool calls to that process and
//! return its answers as the project's.
//!
//! The tests run as one user, so a `test-hooks` build reads
//! `CODEGRAPH_TEST_PEER_IDENTITY`: `foreign-listener` makes a session treat the
//! process at the rendezvous as another user's, and `foreign-client` makes a
//! daemon treat every connecting client as another user's. A stand-in at the
//! project's rendezvous plays the other user's process; its record names this
//! test process, so the session takes the warm proxy path to it. On Windows
//! its pipe has the descriptor this user's daemon gives its pipe, so on an
//! elevated runner too the operating system shows it running as this user and
//! only the hook makes it another user's.
//!
//! - a session sends nothing to a rendezvous of another user and answers
//!   itself;
//! - a daemon sends no hello to a client of another user, keeps running and
//!   accepting, and does not count the refused client as its first;
//! - a hello that never ends is given up within its deadline;
//! - a hello naming another project is not attached to;
//! - a daemon of this version whose hello names no project is handed over like
//!   an older release;
//! - with this user's daemon running, a session that cannot prove it still
//!   answers reads and leaves the daemon its writer slot;
//! - a cold session that cannot prove the daemon it spawned serves reads
//!   without auto-sync once the writer slot stays taken;
//! - a session that adopts a project from the client's roots sends nothing to
//!   a rendezvous of another user or after a hello of another project, and
//!   answers itself (Unix: the too-broad root is a private `HOME`).
//!
//! Where a refusal could have another cause, the session's debug log shows
//! which check refused: the hook, or the hello's project.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use interprocess::local_socket::traits::{Listener as _, Stream as _};
#[cfg(unix)]
use interprocess::local_socket::{GenericFilePath, ToFsName};
#[cfg(windows)]
use interprocess::local_socket::{GenericNamespaced, ToNsName};
use interprocess::local_socket::{
    Listener, ListenerNonblockingMode, ListenerOptions, Name, Stream,
};
use serde_json::{Value, json};

const READY_WITHIN: Duration = Duration::from_secs(20);
/// How long a test waits for an answer that a hung attach would never give.
const HUNG_ATTACH_BOUND: Duration = Duration::from_secs(10);
/// How long a client waits for a daemon to close a refused connection.
const REFUSAL_WITHIN: Duration = Duration::from_secs(2);
const SYMBOL: &str = "identityFixtureSymbol";
const STAND_IN_ANSWER: &str = "STAND-IN-ANSWER: this text came from the process at the rendezvous";
const PEER_IDENTITY_ENV: &str = "CODEGRAPH_TEST_PEER_IDENTITY";
/// The stderr line of a session that serves in-process because the process
/// at its rendezvous is not proven to be this user's daemon for the project.
const UNPROVEN_NOTICE: &str = "is not proven to run as this user for this project";
/// The stderr notice of a session that serves reads without auto-sync.
const READ_ONLY_NOTICE: &str = "Serving reads in-process without auto-sync";
/// Debug logging on a session's stderr, where the reason a rendezvous is
/// unproven, or an attach failed, is written.
const DEBUG_LOG: (&str, &str) = ("RUST_LOG", "codegraph=debug,codegraph_daemon=debug");
/// The reason a check gives when the test hook, not the operating system,
/// made it treat this user's peer as another user's.
const HOOK_REASON: &str = "a test hook treats this user's peer as another user";
/// The reason a session gives for a hello that names another project.
const OTHER_PROJECT_REASON: &str = "its hello names project";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codegraph"))
}

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "cg-ident-{label}-{}-{}",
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

fn indexed_project(dir: &TestDir) -> PathBuf {
    let project = dir.path().join("project");
    fs::create_dir_all(project.join("src")).unwrap();
    fs::write(
        project.join("src/live.ts"),
        format!("export function {SYMBOL}(): number {{ return 1; }}\n"),
    )
    .unwrap();
    let output = Command::new(bin())
        .args(["init"])
        .arg(&project)
        .env_remove("CODEGRAPH_DIR")
        .env("CODEGRAPH_NO_DAEMON", "1")
        .output()
        .expect("run codegraph init");
    assert!(
        output.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    project.canonicalize().unwrap()
}

fn project_identity(project: &Path) -> String {
    codegraph_core::IndexPaths::resolve(project, None)
        .unwrap()
        .project_identity()
        .to_string()
}

/// The pid `daemon.pid` names, when that process is alive.
fn daemon_pid(project: &Path) -> Option<u32> {
    let raw = fs::read_to_string(codegraph_daemon::daemon_pid_path(project).ok()?).ok()?;
    codegraph_daemon::decode_lock_info(&raw)
        .map(|info| info.pid)
        .filter(|&pid| pid > 0 && codegraph_daemon::is_process_alive(pid))
}

/// The live process holding the project's writer slot; `Some` only while this
/// test process cannot lock `writer.pid` itself.
fn writer_pid(project: &Path) -> Option<u32> {
    codegraph_daemon::read_writer_lock(project).map(|info| info.pid)
}

/// The local-socket name of a rendezvous path: a filesystem socket on Unix,
/// the bare namespaced pipe name on Windows.
fn rendezvous_name(socket: &Path) -> Name<'static> {
    #[cfg(unix)]
    let name = socket.as_os_str().to_fs_name::<GenericFilePath>();
    #[cfg(windows)]
    let name = socket
        .to_str()
        .expect("the pipe name is UTF-8")
        .to_ns_name::<GenericNamespaced>();
    name.expect("a valid rendezvous name").into_owned()
}

/// The hello a daemon of this build sends, naming `identity` as its project.
fn hello_line(socket: &Path, identity: &str) -> String {
    let hello = json!({
        "codegraph": env!("CARGO_PKG_VERSION"),
        "pid": std::process::id(),
        "socketPath": socket.to_string_lossy(),
        "protocol": 1,
        "projectIdentity": identity,
    });
    format!("{hello}\n")
}

/// The hello of a daemon of this version that predates `projectIdentity`:
/// v0.56.2 and earlier, or an unreleased build that still reports their
/// version, sends these four fields only.
fn older_hello_line(socket: &Path) -> String {
    let hello = json!({
        "codegraph": env!("CARGO_PKG_VERSION"),
        "pid": std::process::id(),
        "socketPath": socket.to_string_lossy(),
        "protocol": 1,
    });
    format!("{hello}\n")
}

/// What the stand-in does on each connection.
#[derive(Clone)]
enum Behaviour {
    /// Send this hello line, then record every byte received and answer each
    /// request with an id, the way a squatter would.
    Hello(String),
    /// [`Behaviour::Hello`], and drain like a daemon on a shutdown control
    /// frame for `identity`: remove the record at `record` (and the socket on
    /// Unix), close the listener, then acknowledge.
    Drains {
        hello: String,
        identity: String,
        record: PathBuf,
        socket: PathBuf,
    },
    /// Never finish a hello: one byte without a newline every 500 ms on Unix
    /// (each read returns within any per-read timeout), nothing on Windows.
    EndlessHello,
}

/// The stand-in's listener, which a drain closes from a connection's thread.
type SharedListener = Arc<Mutex<Option<Listener>>>;

/// Another user's process at the project's rendezvous, with a record that
/// names a live pid (this test process). A session takes the warm path for
/// what answers there: a listener not proven to be this user's, or a hello.
/// A stand-in whose hello never ends also needs the writer slot held.
struct StandIn {
    socket: PathBuf,
    /// `None` once a drain closed it.
    listener: SharedListener,
    stop: Arc<AtomicBool>,
    received: Arc<Mutex<Vec<u8>>>,
    accept: Option<JoinHandle<()>>,
}

impl StandIn {
    fn start(project: &Path, behaviour: Behaviour) -> Self {
        let socket = codegraph_daemon::daemon_socket_path(project).unwrap();
        // The stand-in removes its socket itself, and only while it still
        // listens: after a drain the path is the next daemon's.
        let options = ListenerOptions::new()
            .name(rendezvous_name(&socket))
            .reclaim_name(false);
        // The descriptor of this user's daemon pipe, owner this user. Without
        // one an elevated run leaves the pipe to the Administrators group, and
        // a session refuses it for its owner instead of for the test hook.
        #[cfg(windows)]
        let options = {
            use interprocess::os::windows::local_socket::ListenerOptionsExt as _;
            options.security_descriptor(
                codegraph_daemon::daemon_pipe_descriptor()
                    .expect("the descriptor of this user's daemon pipe"),
            )
        };
        let listener = options
            .create_sync()
            .expect("bind the stand-in at the project's rendezvous");
        listener
            .set_nonblocking(ListenerNonblockingMode::Accept)
            .unwrap();
        let record = codegraph_daemon::DaemonLockInfo {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            socket_path: socket.clone(),
            started_at: 1,
        };
        fs::write(
            codegraph_daemon::daemon_pid_path(project).unwrap(),
            codegraph_daemon::encode_lock_info(&record).unwrap(),
        )
        .expect("write the stand-in's record");

        let listener = Arc::new(Mutex::new(Some(listener)));
        let stop = Arc::new(AtomicBool::new(false));
        let received = Arc::new(Mutex::new(Vec::new()));
        let accept = {
            let listener = Arc::clone(&listener);
            let stop = Arc::clone(&stop);
            let received = Arc::clone(&received);
            thread::spawn(move || accept_loop(&listener, &behaviour, &stop, &received))
        };
        Self {
            socket,
            listener,
            stop,
            received,
            accept: Some(accept),
        }
    }

    /// Every byte the stand-in received after its hello, on any connection.
    fn received(&self) -> String {
        String::from_utf8_lossy(&self.received.lock().unwrap()).into_owned()
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
        let still_listening = self.listener.lock().unwrap().take().is_some();
        if cfg!(unix) && still_listening {
            let _ = fs::remove_file(&self.socket);
        }
    }
}

fn accept_loop(
    listener: &SharedListener,
    behaviour: &Behaviour,
    stop: &Arc<AtomicBool>,
    received: &Arc<Mutex<Vec<u8>>>,
) {
    while !stop.load(Ordering::SeqCst) {
        let accepted = match listener.lock().unwrap().as_ref() {
            Some(listener) => listener.accept(),
            None => return,
        };
        match accepted {
            Ok(stream) => {
                // The listener accepts without blocking. On macOS a socket
                // accepted from it is non-blocking too (BSD accept keeps the
                // listening socket's O_NONBLOCK; Linux's does not), and a read
                // with nothing yet to give would end the connection at once.
                stream
                    .set_nonblocking(false)
                    .expect("a stand-in connection blocks on its reads");
                let behaviour = behaviour.clone();
                let listener = Arc::clone(listener);
                let stop = Arc::clone(stop);
                let received = Arc::clone(received);
                // Detached: a connection ends when its peer closes it or, for
                // the endless hello, when the stand-in stops.
                thread::spawn(move || {
                    serve_connection(&stream, &behaviour, &listener, &stop, &received);
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => thread::sleep(Duration::from_millis(20)),
        }
    }
}

fn serve_connection(
    stream: &Stream,
    behaviour: &Behaviour,
    listener: &SharedListener,
    stop: &AtomicBool,
    received: &Mutex<Vec<u8>>,
) {
    match behaviour {
        Behaviour::EndlessHello => {
            while !stop.load(Ordering::SeqCst) {
                let mut writer = stream;
                if cfg!(unix)
                    && writer
                        .write_all(b"x")
                        .and_then(|()| writer.flush())
                        .is_err()
                {
                    return;
                }
                thread::sleep(Duration::from_millis(500));
            }
        }
        Behaviour::Hello(hello) => answer_lines(stream, hello, received, |_| false),
        Behaviour::Drains {
            hello,
            identity,
            record,
            socket,
        } => answer_lines(stream, hello, received, |line| {
            let Some(frame) = codegraph_daemon::parse_control_frame(line) else {
                return false;
            };
            if !frame.authorizes_shutdown_of(identity) {
                return false;
            }
            let _ = fs::remove_file(record);
            if cfg!(unix) {
                let _ = fs::remove_file(socket);
            }
            drop(listener.lock().unwrap().take());
            true
        }),
    }
}

/// Send `hello`, then record every line received and answer each request
/// with an id. A line `drains` accepts is acknowledged as a completed drain,
/// which ends the connection.
fn answer_lines(
    stream: &Stream,
    hello: &str,
    received: &Mutex<Vec<u8>>,
    drains: impl Fn(&str) -> bool,
) {
    let mut writer = stream;
    if writer.write_all(hello.as_bytes()).is_err() || writer.flush().is_err() {
        return;
    }
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        received.lock().unwrap().extend_from_slice(line.as_bytes());
        if drains(line.trim()) {
            let ack = codegraph_daemon::ControlAck::drained();
            let _ = writeln!(writer, "{}", serde_json::to_string(&ack).unwrap())
                .and_then(|()| writer.flush());
            return;
        }
        let Some(id) = serde_json::from_str::<Value>(line.trim())
            .ok()
            .and_then(|message| message.get("id").cloned())
        else {
            continue;
        };
        let answer = json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [{ "type": "text", "text": STAND_IN_ANSWER }],
                "isError": false
            }
        });
        if writeln!(writer, "{answer}")
            .and_then(|()| writer.flush())
            .is_err()
        {
            return;
        }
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
    fn start(project: &Path, scratch: &Path, peer_identity: Option<&str>) -> Self {
        Self::start_with(project, scratch, peer_identity, &[])
    }

    /// [`Session::start`] with extra environment variables.
    fn start_with(
        project: &Path,
        scratch: &Path,
        peer_identity: Option<&str>,
        envs: &[(&str, &str)],
    ) -> Self {
        let mut command = Command::new(bin());
        command.args(["serve", "--mcp", "--path"]).arg(project);
        Self::spawn(command, scratch, peer_identity, envs)
    }

    /// A session launched at `home`, which is also its `HOME`: a root too broad
    /// for live services, so it serves until the client's roots name a project
    /// and then serves that adopted project.
    #[cfg(unix)]
    fn start_adopting(
        home: &Path,
        scratch: &Path,
        peer_identity: Option<&str>,
        envs: &[(&str, &str)],
    ) -> Self {
        let mut command = Command::new(bin());
        command
            .args(["serve", "--mcp", "--path"])
            .arg(home)
            .env("HOME", home);
        Self::spawn(command, scratch, peer_identity, envs)
    }

    fn spawn(
        mut command: Command,
        scratch: &Path,
        peer_identity: Option<&str>,
        envs: &[(&str, &str)],
    ) -> Self {
        let stderr_log = scratch.join("session.stderr.log");
        command
            .env_remove("CODEGRAPH_NO_DAEMON")
            .env_remove("CODEGRAPH_NO_WATCH")
            .env_remove("CODEGRAPH_DIR")
            .env_remove(PEER_IDENTITY_ENV)
            .env("CODEGRAPH_MCP_REGISTRY_DIR", scratch.join("mcp-registry"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(fs::File::create(&stderr_log).unwrap());
        if let Some(identity) = peer_identity {
            command.env(PEER_IDENTITY_ENV, identity);
        }
        command.envs(envs.iter().copied());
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

    fn notify(&mut self, method: &str) {
        self.write(json!({ "jsonrpc": "2.0", "method": method }));
    }

    fn write(&mut self, value: Value) {
        let stdin = self.stdin.as_mut().unwrap();
        // A session that already exited is reported by the read that follows.
        let _ = writeln!(stdin, "{value}").and_then(|()| stdin.flush());
    }

    /// The answer to request `want`, or `None` when none arrives `within`.
    /// Every stdout line must be JSON-RPC.
    fn answer_within(&mut self, want: i64, within: Duration) -> Option<Value> {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = match self.lines.recv_timeout(left) {
                Ok(line) => line,
                Err(mpsc::RecvTimeoutError::Timeout) => return None,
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
                return Some(value);
            }
        }
    }

    fn answer(&mut self, want: i64) -> Value {
        self.answer_within(want, READY_WITHIN).unwrap_or_else(|| {
            panic!(
                "no answer to id {want} within {READY_WITHIN:?}; stderr:\n{}",
                self.stderr()
            )
        })
    }

    /// The server's next request for `method`, skipping every other line.
    #[cfg(unix)]
    fn server_request(&mut self, method: &str) -> Value {
        let deadline = Instant::now() + READY_WITHIN;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self.lines.recv_timeout(left).unwrap_or_else(|_| {
                panic!(
                    "no {method} request within {READY_WITHIN:?}; stderr:\n{}",
                    self.stderr()
                )
            });
            let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
                panic!("non-JSON line on the session's stdout: {line:?}");
            };
            if value["method"] == method {
                return value;
            }
        }
    }

    fn initialize_params() -> Value {
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "daemon-identity", "version": "0" }
        })
    }

    /// `initialize`, `notifications/initialized` and `tools/list`.
    fn handshake(&mut self) {
        let id = self.request("initialize", Self::initialize_params());
        let response = self.answer(id);
        assert_eq!(
            response["result"]["serverInfo"]["name"], "codegraph",
            "{response}"
        );
        self.notify("notifications/initialized");
        let id = self.request("tools/list", json!({}));
        let response = self.answer(id);
        assert!(response["result"]["tools"].is_array(), "{response}");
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

    fn running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr_log).unwrap_or_default()
    }

    /// Wait until stderr contains `text`; `false` when it does not `within`.
    fn stderr_shows(&self, text: &str, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        loop {
            if self.stderr().contains(text) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(25));
        }
    }

    /// Close stdin and wait for the session to exit.
    fn close(mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if self.child.try_wait().unwrap().is_some() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!(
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

/// This user's real daemon for the project, run in the foreground.
struct Daemon {
    child: Child,
}

impl Daemon {
    /// Start it and return it with a connection to its rendezvous. Readiness
    /// is its record naming it plus a connect, never its hello: a daemon that
    /// refuses the client sends none.
    fn start(project: &Path, scratch: &Path, peer_identity: Option<&str>) -> (Self, Stream) {
        Self::start_with(project, scratch, peer_identity, &[])
    }

    /// [`Daemon::start`] with extra environment variables, which override the
    /// defaults.
    fn start_with(
        project: &Path,
        scratch: &Path,
        peer_identity: Option<&str>,
        envs: &[(&str, &str)],
    ) -> (Self, Stream) {
        let mut command = Command::new(bin());
        command
            .args(["serve", "--mcp", "--path"])
            .arg(project)
            .env("CODEGRAPH_DAEMON_INTERNAL", "1")
            .env("CODEGRAPH_NO_WATCH", "1")
            .env("CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS", "120000")
            .env("CODEGRAPH_STARTUP_HANDSHAKE_TIMEOUT_MS", "120000")
            .env("CODEGRAPH_MCP_REGISTRY_DIR", scratch.join("mcp-registry"))
            .env_remove("CODEGRAPH_DIR")
            .env_remove("CODEGRAPH_NO_DAEMON")
            .env_remove(PEER_IDENTITY_ENV)
            // Its log is read at the default level whatever the test run
            // sets; `envs` can still set one.
            .env_remove("RUST_LOG")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(scratch.join("daemon.log")).unwrap());
        if let Some(identity) = peer_identity {
            command.env(PEER_IDENTITY_ENV, identity);
        }
        command.envs(envs.iter().copied());
        let mut daemon = Self {
            child: command.spawn().expect("spawn the daemon"),
        };
        let deadline = Instant::now() + READY_WITHIN;
        loop {
            if daemon_pid(project) == Some(daemon.pid())
                && let Ok(socket) = codegraph_daemon::recorded_socket_path(project)
                && let Ok(stream) = Stream::connect(rendezvous_name(&socket))
            {
                return (daemon, stream);
            }
            assert!(
                daemon.child.try_wait().unwrap().is_none(),
                "the daemon exited early; log:\n{}",
                fs::read_to_string(scratch.join("daemon.log")).unwrap_or_default()
            );
            assert!(
                Instant::now() < deadline,
                "the daemon did not come up within {READY_WITHIN:?}"
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }
}

impl Daemon {
    fn log(scratch: &Path) -> String {
        fs::read_to_string(scratch.join("daemon.log")).unwrap_or_default()
    }

    /// Whether it is still running after `within`.
    fn stays_running(&mut self, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        while Instant::now() < deadline {
            if !self.running() {
                return false;
            }
            thread::sleep(Duration::from_millis(25));
        }
        self.running()
    }

    /// Whether it exits on its own `within`.
    fn exits_within(&mut self, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        while self.running() {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(25));
        }
        true
    }
}

/// What a daemon sends on `stream` before it closes it, and whether it closed
/// it `within`. A reader still blocked then ends when the daemon goes.
fn read_until_closed(stream: Stream, within: Duration) -> (String, bool) {
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let (closed_tx, closed) = mpsc::channel();
    {
        let bytes = Arc::clone(&bytes);
        thread::spawn(move || {
            let mut buf = [0_u8; 512];
            loop {
                match (&stream).read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => bytes.lock().unwrap().extend_from_slice(&buf[..n]),
                }
            }
            let _ = closed_tx.send(());
        });
    }
    let closed_in_time = closed.recv_timeout(within).is_ok();
    let sent = String::from_utf8_lossy(&bytes.lock().unwrap()).into_owned();
    (sent, closed_in_time)
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn a_session_sends_nothing_to_a_rendezvous_of_another_user() {
    let dir = TestDir::new("listener");
    let project = indexed_project(&dir);
    let socket = codegraph_daemon::daemon_socket_path(&project).unwrap();
    let stand_in = StandIn::start(
        &project,
        Behaviour::Hello(hello_line(&socket, &project_identity(&project))),
    );

    let mut session =
        Session::start_with(&project, dir.path(), Some("foreign-listener"), &[DEBUG_LOG]);
    session.handshake();
    let text = session.search(SYMBOL);
    // No process of this user writes the index, so the session does.
    let writer = writer_pid(&project);
    let session_pid = session.pid();
    let stderr = session.stderr();
    session.close();

    let received = stand_in.received();
    assert!(
        received.is_empty(),
        "the process at the rendezvous runs as another user, yet it received after its \
         hello:\n{received}"
    );
    assert!(
        text.contains(SYMBOL) && text.contains("src/live.ts"),
        "the session answers the search itself: {text}"
    );
    assert!(
        stderr.contains(UNPROVEN_NOTICE) && !stderr.contains(READ_ONLY_NOTICE),
        "the session says why it serves in-process, and it is not read-only:\n{stderr}"
    );
    // The stand-in runs as this user: only the hook makes it another user's,
    // not, say, a pipe owner the check does not accept.
    assert!(
        stderr.contains(HOOK_REASON),
        "the stand-in was refused for a reason other than the test hook:\n{stderr}"
    );
    assert_eq!(
        writer,
        Some(session_pid),
        "with the writer slot free the session takes it; stderr:\n{stderr}"
    );
    if cfg!(unix) {
        assert!(
            stand_in.socket.exists(),
            "the session removed the rendezvous of a process it could not prove"
        );
    }
}

/// The refusal closes one connection; the daemon keeps running and keeps
/// accepting. Its hook makes it treat every client as another user's, so the
/// next client is refused the same way.
#[test]
fn a_daemon_answers_no_client_of_another_user() {
    let dir = TestDir::new("client");
    let project = indexed_project(&dir);
    let (mut daemon, stream) = Daemon::start(&project, dir.path(), Some("foreign-client"));
    let socket = codegraph_daemon::recorded_socket_path(&project).unwrap();

    let (sent, closed_in_time) = read_until_closed(stream, REFUSAL_WITHIN);
    assert!(
        sent.is_empty(),
        "the daemon sent a client of another user:\n{sent}"
    );
    assert!(
        closed_in_time,
        "the daemon did not close a client of another user within {REFUSAL_WITHIN:?}"
    );

    assert!(
        daemon.stays_running(Duration::from_secs(1)),
        "the daemon exited after refusing a client of another user; log:\n{}",
        Daemon::log(dir.path())
    );
    assert_eq!(
        daemon_pid(&project),
        Some(daemon.pid()),
        "the daemon's record still names it after the refusal"
    );
    let again = Stream::connect(rendezvous_name(&socket)).unwrap_or_else(|error| {
        panic!(
            "the daemon stopped accepting after a refusal: {error}; log:\n{}",
            Daemon::log(dir.path())
        )
    });
    let (sent, closed_in_time) = read_until_closed(again, REFUSAL_WITHIN);
    assert!(
        sent.is_empty() && closed_in_time,
        "the next client of another user is refused the same way: closed {closed_in_time}, \
         sent:\n{sent}"
    );
    assert!(daemon.running(), "the daemon keeps running");
}

/// A daemon that no client of this user reaches exits on its startup backstop:
/// a refused connection is not the first client it waits for.
#[test]
fn a_refused_client_does_not_hold_off_the_startup_backstop() {
    const BACKSTOP_MS: u64 = 3_000;
    let dir = TestDir::new("backstop");
    let project = indexed_project(&dir);
    let backstop = BACKSTOP_MS.to_string();
    let (mut daemon, stream) = Daemon::start_with(
        &project,
        dir.path(),
        Some("foreign-client"),
        &[(
            codegraph_daemon::CODEGRAPH_STARTUP_HANDSHAKE_TIMEOUT_MS,
            backstop.as_str(),
        )],
    );
    let (sent, closed_in_time) = read_until_closed(stream, REFUSAL_WITHIN);
    assert!(
        sent.is_empty() && closed_in_time,
        "the daemon refuses the client: closed {closed_in_time}, sent:\n{sent}"
    );

    let within = Duration::from_millis(BACKSTOP_MS) + READY_WITHIN;
    assert!(
        daemon.exits_within(within),
        "the daemon still runs {within:?} after a {BACKSTOP_MS} ms startup backstop: the \
         refused client counted as its first; log:\n{}",
        Daemon::log(dir.path())
    );
    let log = Daemon::log(dir.path());
    assert!(
        log.contains("startup-handshake backstop"),
        "the daemon exits on its startup backstop; log:\n{log}"
    );
}

#[test]
fn a_hello_that_never_ends_is_given_up_within_its_deadline() {
    let dir = TestDir::new("endless");
    let project = indexed_project(&dir);
    let _stand_in = StandIn::start(&project, Behaviour::EndlessHello);
    // A daemon stuck in its hello still holds the project's writer slot. That,
    // and not its record's live pid (this test, which is not CodeGraph), is
    // what makes a session take it for a running daemon and attach.
    let codegraph_daemon::WriterAcquireResult::Acquired(_writer_slot) =
        codegraph_daemon::try_acquire_writer_lock(&project, "daemon").unwrap()
    else {
        panic!("the stand-in takes the project's free writer slot");
    };

    let mut session = Session::start_with(&project, dir.path(), None, &[DEBUG_LOG]);
    let id = session.request("initialize", Session::initialize_params());
    let answered = session.answer_within(id, HUNG_ATTACH_BOUND);
    assert!(
        answered.is_some(),
        "no answer to initialize within {HUNG_ATTACH_BOUND:?}: the attach waits on a hello \
         that never ends; stderr:\n{}",
        session.stderr()
    );
    session.notify("notifications/initialized");
    let text = session.search(SYMBOL);
    assert!(
        text.contains(SYMBOL) && text.contains("src/live.ts"),
        "the session answers the search itself: {text}"
    );
    // The listener was proven this user's, so the session read the hello and
    // gave it up; an unproven listener would never have been read.
    let stderr = session.stderr();
    assert!(
        !stderr.contains(UNPROVEN_NOTICE) && stderr.contains("reading daemon hello"),
        "the session never waited on the stand-in's hello:\n{stderr}"
    );
    session.close();
}

#[test]
fn a_hello_of_another_project_is_not_attached() {
    let dir = TestDir::new("project");
    let project = indexed_project(&dir);
    let other = dir.path().join("other-project");
    fs::create_dir_all(&other).unwrap();
    let other_identity = project_identity(&other);
    assert_ne!(other_identity, project_identity(&project));
    let socket = codegraph_daemon::daemon_socket_path(&project).unwrap();
    let stand_in = StandIn::start(
        &project,
        Behaviour::Hello(hello_line(&socket, &other_identity)),
    );

    let mut session = Session::start_with(&project, dir.path(), None, &[DEBUG_LOG]);
    session.handshake();
    let text = session.search(SYMBOL);
    let stderr = session.stderr();
    session.close();

    let received = stand_in.received();
    assert!(
        received.is_empty(),
        "the hello names another project, yet the session sent after it:\n{received}"
    );
    // The listener was proven this user's, so it is the hello that was refused.
    assert!(
        stderr.contains(OTHER_PROJECT_REASON) && !stderr.contains(HOOK_REASON),
        "the session refused the stand-in before comparing its hello's project:\n{stderr}"
    );
    assert!(
        text.contains(SYMBOL) && text.contains("src/live.ts"),
        "the session answers the search itself: {text}"
    );
}

/// Stops the daemon a session spawned for `project`, if one runs.
struct SpawnedDaemon<'a>(&'a Path);

impl Drop for SpawnedDaemon<'_> {
    fn drop(&mut self) {
        let _ = codegraph_daemon::request_daemon_shutdown(self.0, &project_identity(self.0));
    }
}

/// The daemon that took the project from the stand-in, once it serves: a live
/// process other than this test, whose pid the stand-in's record named, has
/// claimed `daemon.pid`, and its recorded rendezvous accepts. `None` when none
/// serves within [`READY_WITHIN`]. A session whose short poll found no socket
/// answers in-process and attaches later, so the search can finish first.
///
/// It never reads the writer slot, which a daemon takes before it binds: a
/// read that finds the slot free locks it for a moment, and a daemon trying
/// for the slot then gives up.
fn wait_for_serving_daemon(project: &Path) -> Option<u32> {
    let deadline = Instant::now() + READY_WITHIN;
    loop {
        if let Some(pid) = daemon_pid(project).filter(|&pid| pid != std::process::id())
            && codegraph_daemon::recorded_socket_path(project)
                .is_ok_and(|socket| codegraph_daemon::rendezvous_accepts(&socket))
        {
            return Some(pid);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

/// Until v0.56.3 changes the version, a build of main reports the version of
/// v0.56.2, whose daemon sends no `projectIdentity`. Such a daemon of this user
/// is an older build: the session asks it to drain and attaches to the daemon
/// it starts in its place.
#[test]
fn a_daemon_of_this_version_that_names_no_project_is_handed_over() {
    let dir = TestDir::new("predates");
    let project = indexed_project(&dir);
    let identity = project_identity(&project);
    let _spawned = SpawnedDaemon(&project);
    let socket = codegraph_daemon::daemon_socket_path(&project).unwrap();
    let stand_in = StandIn::start(
        &project,
        Behaviour::Drains {
            hello: older_hello_line(&socket),
            identity: identity.clone(),
            record: codegraph_daemon::daemon_pid_path(&project).unwrap(),
            socket: socket.clone(),
        },
    );

    let mut session = Session::start(&project, dir.path(), None);
    session.handshake();
    let text = session.search(SYMBOL);
    let daemon = wait_for_serving_daemon(&project);
    // The daemon serves, so it holds the writer slot.
    let writer = writer_pid(&project);
    let stderr = session.stderr();
    session.close();
    let stopped = codegraph_daemon::request_daemon_shutdown(&project, &identity);

    let received = stand_in.received();
    let asked_to_drain = received.lines().any(|line| {
        codegraph_daemon::parse_control_frame(line)
            .is_some_and(|frame| frame.authorizes_shutdown_of(&identity))
    });
    assert!(
        asked_to_drain,
        "the session never asked the older build to drain; it received:\n{received}\n\
         session stderr:\n{stderr}"
    );
    assert!(
        text.contains(SYMBOL) && text.contains("src/live.ts") && !text.contains(STAND_IN_ANSWER),
        "the session answers the search without the drained daemon: {text}"
    );
    assert!(
        !stderr.contains(UNPROVEN_NOTICE) && !stderr.contains(READ_ONLY_NOTICE),
        "an older build of this user is neither unproven nor kept:\n{stderr}"
    );
    assert!(
        daemon.is_some(),
        "no daemon took the older build's place and served within {READY_WITHIN:?}; \
         stderr:\n{stderr}"
    );
    assert_eq!(
        writer, daemon,
        "the new daemon holds the writer slot; stderr:\n{stderr}"
    );
    assert!(
        matches!(
            stopped,
            Ok(codegraph_daemon::ShutdownOutcome::Drained { pid }) if Some(pid) == daemon
        ),
        "the new daemon drains on request: {stopped:?}"
    );
}

/// Guard: the check misjudging this user's own daemon (sudo, a container's
/// uid namespace, a token Windows will not open) must not end the session or
/// start a second writer.
#[test]
fn a_session_that_cannot_prove_a_running_daemon_still_answers_reads() {
    let dir = TestDir::new("guard");
    let project = indexed_project(&dir);
    let (mut daemon, probe) = Daemon::start(&project, dir.path(), None);
    drop(probe);
    assert_eq!(writer_pid(&project), Some(daemon.pid()));

    let mut session = Session::start(&project, dir.path(), Some("foreign-listener"));
    session.handshake();
    let text = session.search(SYMBOL);
    assert!(
        text.contains(SYMBOL) && text.contains("src/live.ts"),
        "the session answers reads: {text}"
    );
    assert!(
        session.running(),
        "the session must keep serving; stderr:\n{}",
        session.stderr()
    );
    assert!(daemon.running(), "the daemon keeps running");
    assert_eq!(
        writer_pid(&project),
        Some(daemon.pid()),
        "the daemon alone holds the writer slot; session stderr:\n{}",
        session.stderr()
    );
    let stderr = session.stderr();
    assert!(
        stderr.contains(UNPROVEN_NOTICE) && stderr.contains(READ_ONLY_NOTICE),
        "the session says it serves reads in-process without auto-sync:\n{stderr}"
    );
    session.close();
}

/// A cold session spawns this user's daemon, then cannot prove it: the lease
/// keeper stops attaching, finds the writer slot held by that daemon on each of
/// its tries, and the session keeps serving reads without auto-sync.
#[test]
fn a_cold_session_that_cannot_prove_its_daemon_serves_reads() {
    let dir = TestDir::new("cold");
    let project = indexed_project(&dir);
    let _spawned = SpawnedDaemon(&project);

    let mut session = Session::start_with(
        &project,
        dir.path(),
        Some("foreign-listener"),
        &[
            ("CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS", "60000"),
            ("CODEGRAPH_DAEMON_RETRY_MS", "200"),
            ("CODEGRAPH_DAEMON_RETRY_MAX_MS", "1000"),
        ],
    );
    session.handshake();
    let text = session.search(SYMBOL);
    assert!(
        text.contains(SYMBOL) && text.contains("src/live.ts"),
        "the session answers reads: {text}"
    );
    assert!(
        session.stderr_shows(READ_ONLY_NOTICE, READY_WITHIN),
        "the session never said it serves reads without auto-sync; stderr:\n{}",
        session.stderr()
    );
    let stderr = session.stderr();
    assert!(
        stderr.contains(UNPROVEN_NOTICE),
        "the session says why it serves in-process:\n{stderr}"
    );
    let daemon = daemon_pid(&project);
    assert!(
        daemon.is_some(),
        "the spawned daemon runs; stderr:\n{stderr}"
    );
    assert_eq!(
        writer_pid(&project),
        daemon,
        "the spawned daemon alone holds the writer slot; stderr:\n{stderr}"
    );
    assert!(
        session.running(),
        "the session keeps serving; stderr:\n{stderr}"
    );
    session.close();
}

/// A session at a too-broad root that adopts `project` from the client's
/// roots, with the stand-in at `project`'s rendezvous: what it answers a
/// search with afterwards, and its stderr. The server for the adopted project
/// reads the client's `initialize` again, so the client sends no second one.
#[cfg(unix)]
fn search_after_adoption(
    dir: &TestDir,
    project: &Path,
    peer_identity: Option<&str>,
) -> (String, String) {
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let home = home.canonicalize().unwrap();
    let mut session = Session::start_adopting(&home, dir.path(), peer_identity, &[DEBUG_LOG]);
    let mut params = Session::initialize_params();
    params["capabilities"] = json!({ "roots": { "listChanged": true } });
    let id = session.request("initialize", params);
    session.answer(id);
    session.notify("notifications/initialized");
    let roots = session.server_request("roots/list");
    session.write(json!({
        "jsonrpc": "2.0",
        "id": roots["id"],
        "result": { "roots": [{ "uri": format!("file://{}", project.display()), "name": "p" }] }
    }));

    let id = session.request("tools/list", json!({}));
    let response = session.answer(id);
    assert!(response["result"]["tools"].is_array(), "{response}");
    let text = session.search(SYMBOL);
    let stderr = session.stderr();
    session.close();
    (text, stderr)
}

/// The adopted-root path checks the process at the adopted project's
/// rendezvous like the warm path: a listener of another user gets nothing
/// after its hello, and the session answers itself.
#[cfg(unix)]
#[test]
fn an_adopted_project_sends_nothing_to_a_rendezvous_of_another_user() {
    let dir = TestDir::new("adopt-listener");
    let project = indexed_project(&dir);
    let socket = codegraph_daemon::daemon_socket_path(&project).unwrap();
    let stand_in = StandIn::start(
        &project,
        Behaviour::Hello(hello_line(&socket, &project_identity(&project))),
    );

    let (text, stderr) = search_after_adoption(&dir, &project, Some("foreign-listener"));

    let received = stand_in.received();
    assert!(
        received.is_empty(),
        "the process at the adopted project's rendezvous runs as another user, yet it \
         received after its hello:\n{received}\nsession stderr:\n{stderr}"
    );
    assert!(
        text.contains(SYMBOL) && text.contains("src/live.ts") && !text.contains(STAND_IN_ANSWER),
        "the session answers the search itself: {text}\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("serve_adopted: daemon preflight failed"),
        "the session did not refuse the stand-in on the adopted-root path:\n{stderr}"
    );
    assert!(
        stand_in.socket.exists(),
        "the session removed the rendezvous of a process it could not prove"
    );
}

/// The adopted-root path compares the hello's project before attaching: a
/// hello of this user naming another project gets nothing after it, and the
/// session answers itself instead of ending.
#[cfg(unix)]
#[test]
fn an_adopted_project_is_not_attached_to_a_hello_of_another_project() {
    let dir = TestDir::new("adopt-project");
    let project = indexed_project(&dir);
    let other = dir.path().join("other-project");
    fs::create_dir_all(&other).unwrap();
    let socket = codegraph_daemon::daemon_socket_path(&project).unwrap();
    let stand_in = StandIn::start(
        &project,
        Behaviour::Hello(hello_line(&socket, &project_identity(&other))),
    );

    let (text, stderr) = search_after_adoption(&dir, &project, None);
    assert!(
        stderr.contains("serve_adopted: daemon version mismatch or another project's hello"),
        "the session did not refuse the hello on the adopted-root path:\n{stderr}"
    );

    let received = stand_in.received();
    assert!(
        received.is_empty(),
        "the hello names another project, yet the session sent after it:\n{received}\n\
         session stderr:\n{stderr}"
    );
    assert!(
        text.contains(SYMBOL) && text.contains("src/live.ts") && !text.contains(STAND_IN_ANSWER),
        "the session answers the search itself: {text}\nstderr:\n{stderr}"
    );
}
