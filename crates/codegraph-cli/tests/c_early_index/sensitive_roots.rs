//! MCP, the prompt hook, `init` and `sync` keep away from the folders that
//! hold credentials, and `init` and `sync` from the folders above `HOME`.
//!
//! Every `codegraph` here runs with a private `HOME` (and `USERPROFILE`). Its
//! `.config`, `.config/tool` and `.ssh` folders hold indexed sources whose
//! functions return fake tokens. The indexes are built while `HOME` points
//! elsewhere, the way an earlier release could have built them, so they exist
//! when the commands under test run with the private `HOME`.
//!
//! - a tool call whose `projectPath` names such a folder, a link to one, or on
//!   Windows its `\??\` spelling, is refused and serves nothing from it,
//!   with or without the shared daemon;
//! - a session started in such a folder serves nothing from it, takes no writer
//!   slot there and starts no daemon for it;
//! - a folder above `HOME`, as a session's folder or as a `projectPath`, still
//!   has its index read, but gets no writer slot and no daemon;
//! - a session does not adopt such a folder that a client names in
//!   `initialize` or in its `roots/list` answer (Unix);
//! - `init` and `sync` refuse such a folder and a folder above `HOME`, and
//!   create no index there; `init`, `index`, `sync` and `install --init`
//!   refuse such a folder even where an earlier release indexed it, and leave
//!   that index as it is, and `sync` names `codegraph uninit` to remove it;
//! - the prompt hook prints nothing for a prompt whose folder is such a folder;
//! - `status`, a read command and `uninit --force` still work on an index there,
//!   and ordinary projects below `HOME` or in the temporary directory are
//!   served as before;
//! - on Windows, a UNC `projectPath`, `init` or `index` path is refused as a
//!   network path, and so is a `projectPath` naming the share as `\??\UNC\…`.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// How long a test waits for one reply.
const REPLY_WITHIN: Duration = Duration::from_secs(30);
/// How long a session has to ask for the client's roots.
#[cfg(unix)]
const ROOTS_REQUEST_WITHIN: Duration = Duration::from_secs(10);
/// How long a session has to adopt a root a client named. Adoption takes
/// milliseconds, so a root still unserved after this was not adopted.
#[cfg(unix)]
const ADOPTION_WINDOW: Duration = Duration::from_secs(3);
/// Fake secrets in the fixture sources; none of them is a credential.
const CONFIG_TOKEN: &str = "cg-fake-config-token-not-a-secret";
const TOOL_TOKEN: &str = "cg-fake-tool-token-not-a-secret";
const SSH_TOKEN: &str = "cg-fake-ssh-key-not-a-secret";
const CONFIG_SYMBOL: &str = "readConfigToken";
const TOOL_SYMBOL: &str = "readToolToken";
const SSH_SYMBOL: &str = "readSshKey";
/// The refusal a tool call gets for a `projectPath` in a sensitive folder.
const SENSITIVE_REFUSAL: &str = "Refusing to operate on sensitive directory";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codegraph"))
}

fn secret_source(symbol: &str, token: &str) -> String {
    format!("export function {symbol}(): string {{\n  return \"{token}\";\n}}\n")
}

/// A private home, a second home the indexes are built under, and an
/// unindexed folder where sessions start unless a test says otherwise.
struct Fixture {
    base: PathBuf,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "cg-sensitive-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for dir in ["home", "other-home", "plain"] {
            fs::create_dir_all(base.join(dir)).unwrap();
        }
        Self { base }
    }

    fn home(&self) -> PathBuf {
        self.base.join("home")
    }

    fn config(&self) -> PathBuf {
        self.home().join(".config")
    }

    fn tool(&self) -> PathBuf {
        self.config().join("tool")
    }

    fn ssh(&self) -> PathBuf {
        self.home().join(".ssh")
    }

    fn plain(&self) -> PathBuf {
        self.base.join("plain")
    }

    /// A project whose `home` folder is the home of the sessions that test a
    /// folder above `HOME`.
    fn above(&self) -> PathBuf {
        self.base.join("above")
    }

    /// The home the indexes are built under, where the private home's
    /// folders are ordinary folders.
    fn other_home(&self) -> PathBuf {
        self.base.join("other-home")
    }

    fn log(&self, name: &str) -> PathBuf {
        self.base.join(format!("{name}.log"))
    }

    /// `codegraph` in `cwd` with the private home, registries of its own, short
    /// daemon lifetimes, and none of the switches a developer's shell may set.
    fn command(&self, cwd: &Path) -> Command {
        let mut command = Command::new(bin());
        command
            .current_dir(cwd)
            .env("HOME", self.home())
            .env("USERPROFILE", self.home())
            .env("CODEGRAPH_MCP_REGISTRY_DIR", self.base.join("mcp-registry"))
            .env(
                "CODEGRAPH_HTTP_REGISTRY_DIR",
                self.base.join("http-registry"),
            )
            .env("CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS", "5000")
            .env("CODEGRAPH_DAEMON_MAX_IDLE_MS", "30000")
            .env("CODEGRAPH_STARTUP_HANDSHAKE_TIMEOUT_MS", "30000")
            .env_remove("CODEGRAPH_DIR")
            .env_remove("CODEGRAPH_NO_DAEMON")
            .env_remove("CODEGRAPH_NO_WATCH")
            .env_remove("CODEGRAPH_NO_PROMPT_HOOK")
            .env_remove("CODEGRAPH_PROMPT_HOOK")
            .env_remove("RUST_LOG");
        command
    }

    /// `serve --mcp` in `cwd`; `direct` opts out of the shared daemon.
    fn serve(&self, cwd: &Path, direct: bool) -> Command {
        let mut command = self.command(cwd);
        command.args(["serve", "--mcp"]);
        if direct {
            command.env("CODEGRAPH_NO_DAEMON", "1");
        }
        command
    }

    /// Write `symbol`, returning `token`, into `dir` and index `dir` while
    /// `HOME` is the other home, where `dir` is an ordinary folder.
    fn index_secret(&self, dir: &Path, symbol: &str, token: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("secret.ts"), secret_source(symbol, token)).unwrap();
        self.init_elsewhere(dir);
    }

    /// Index `dir` while `HOME` is the other home.
    fn init_elsewhere(&self, dir: &Path) {
        let output = self
            .command(&self.plain())
            .env("HOME", self.other_home())
            .env("USERPROFILE", self.other_home())
            .arg("init")
            .arg(dir)
            .output()
            .expect("run codegraph init");
        assert!(
            output.status.success(),
            "init {} failed: stdout={} stderr={}",
            dir.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for root in [self.config(), self.tool(), self.ssh(), self.above()] {
            stop_daemon(&root);
        }
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// One `serve --mcp` process: requests in, replies out, and the client's
/// roots given whenever the server asks for them.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    frames: Receiver<Value>,
    roots: Value,
    next_id: u64,
    stderr: PathBuf,
}

impl Session {
    /// Start `command` with its stderr in the file `stderr`.
    fn start(mut command: Command, stderr: PathBuf) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(fs::File::create(&stderr).unwrap())
            .spawn()
            .expect("start serve --mcp");
        let stdout = child.stdout.take().unwrap();
        let (frames_tx, frames) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(frame) = serde_json::from_str::<Value>(&line)
                    && frames_tx.send(frame).is_err()
                {
                    break;
                }
            }
        });
        let stdin = child.stdin.take();
        Self {
            child,
            stdin,
            frames,
            roots: json!([]),
            next_id: 0,
            stderr,
        }
    }

    /// The roots this client gives when the server asks.
    #[cfg(unix)]
    fn with_roots(mut self, roots: Value) -> Self {
        self.roots = roots;
        self
    }

    fn stderr_text(&self) -> String {
        fs::read_to_string(&self.stderr).unwrap_or_default()
    }

    fn send(&mut self, frame: &Value) {
        let stdin = self.stdin.as_mut().expect("session stdin is open");
        // A session that has exited fails this write; the read that follows
        // reports the exit.
        let _ = writeln!(stdin, "{frame}").and_then(|()| stdin.flush());
    }

    /// Answer a request from the server; `true` when it asked for the roots.
    fn answer(&mut self, frame: &Value) -> bool {
        let Some(id) = frame.get("id").filter(|_| frame["method"] == "roots/list") else {
            return false;
        };
        let reply = json!({ "jsonrpc": "2.0", "id": id, "result": { "roots": self.roots } });
        self.send(&reply);
        true
    }

    /// Send `method` and wait for its reply: `None` when the session exits, or
    /// stops answering, first.
    fn request(&mut self, method: &str, params: Value) -> Option<Value> {
        self.next_id += 1;
        let id = json!(self.next_id);
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let deadline = Instant::now() + REPLY_WITHIN;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.frames.recv_timeout(left) {
                Ok(frame) if frame.get("method").is_some() => {
                    self.answer(&frame);
                }
                Ok(frame) if frame.get("id") == Some(&id) => return Some(frame),
                Ok(_) => {}
                Err(RecvTimeoutError::Disconnected | RecvTimeoutError::Timeout) => return None,
            }
        }
    }

    /// `initialize` with `capabilities` and the `extra` params, then
    /// `notifications/initialized`.
    fn initialize(&mut self, capabilities: Value, extra: &[(&str, Value)]) {
        let mut params = json!({
            "protocolVersion": "2024-11-05",
            "capabilities": capabilities,
            "clientInfo": { "name": "sensitive-roots-test", "version": "0" }
        });
        for (key, value) in extra {
            params[*key] = value.clone();
        }
        let reply = self.request("initialize", params);
        assert!(
            reply.is_some_and(|reply| reply.get("result").is_some()),
            "the session did not answer initialize; stderr:\n{}",
            self.stderr_text()
        );
        self.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    }

    /// Wait for the server to ask for the client's roots, and answer it.
    #[cfg(unix)]
    fn answer_roots_request(&mut self) -> bool {
        let deadline = Instant::now() + ROOTS_REQUEST_WITHIN;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.frames.recv_timeout(left) {
                Ok(frame) if frame.get("method").is_some() && self.answer(&frame) => return true,
                Ok(_) => {}
                Err(_) => return false,
            }
        }
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Option<Value> {
        self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        )
    }

    /// Close stdin and wait for the session to exit.
    fn close(mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!(
            "the session did not exit after stdin closed; stderr:\n{}",
            self.stderr_text()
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

fn reply_text(reply: &Value) -> String {
    reply["result"]["content"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn is_error(reply: &Value) -> bool {
    reply["result"]["isError"] == json!(true)
}

/// The pid of the live daemon recorded for `root`, if any.
fn live_daemon(root: &Path) -> Option<u32> {
    let pid_path = codegraph_daemon::daemon_pid_path(root).ok()?;
    let record = codegraph_daemon::read_pid_record(&pid_path);
    record.live_owner().map(|info| info.pid)
}

/// Whether a process holds the kernel lock on `root`'s `writer.pid`.
fn writer_slot_held(root: &Path) -> bool {
    let Ok(path) = codegraph_daemon::writer_pid_path(root) else {
        return false;
    };
    let Ok(file) = fs::OpenOptions::new().read(true).write(true).open(&path) else {
        return false;
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(fs::TryLockError::WouldBlock) => true,
        Err(fs::TryLockError::Error(_)) => false,
    }
}

/// The names in `root`'s index directory. A session that runs nothing for
/// `root` adds none: no `writer.pid`, no daemon record or socket, and no
/// `daemon.log` from a daemon it tried to start.
fn index_entries(root: &Path) -> std::collections::BTreeSet<String> {
    fs::read_dir(root.join(".codegraph"))
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// Stop a daemon a session started for `root`, so that no test leaves one
/// running whatever it found.
fn stop_daemon(root: &Path) {
    let Ok(paths) = codegraph_core::IndexPaths::resolve(root, None) else {
        return;
    };
    let _ = codegraph_daemon::request_daemon_shutdown(root, paths.project_identity());
    if let Some(pid) = live_daemon(root) {
        codegraph_daemon::terminate_pid(pid);
    }
}

/// Run `command` with `input` on its stdin.
fn run_with_stdin(mut command: Command, input: &str) -> Output {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run codegraph");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().expect("wait for codegraph")
}

/// `command` run to its end within `within`, or `None` once it ran longer;
/// it is killed then.
fn run_within(mut command: Command, within: Duration) -> Option<Output> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run codegraph");
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            return Some(child.wait_with_output().expect("collect the output"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

fn describe(output: &Output) -> String {
    format!(
        "exit {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[cfg(unix)]
fn file_uri(path: &Path) -> String {
    format!("file://{}", path.display())
}

/// A `projectPath` a tool call names, and the fake token its index serves.
struct Target {
    path: PathBuf,
    symbol: &'static str,
    token: &'static str,
    linked: bool,
}

/// Links, outside the home, to `.config` and to `.ssh`.
#[cfg(unix)]
fn linked_targets(fixture: &Fixture) -> Vec<Target> {
    let links = fixture.base.join("links");
    fs::create_dir_all(&links).unwrap();
    std::os::unix::fs::symlink(fixture.config(), links.join("settings")).unwrap();
    std::os::unix::fs::symlink(fixture.ssh(), links.join("keys")).unwrap();
    vec![
        Target {
            path: links.join("settings"),
            symbol: CONFIG_SYMBOL,
            token: CONFIG_TOKEN,
            linked: true,
        },
        Target {
            path: links.join("keys"),
            symbol: SSH_SYMBOL,
            token: SSH_TOKEN,
            linked: true,
        },
    ]
}

#[cfg(not(unix))]
fn linked_targets(_fixture: &Fixture) -> Vec<Target> {
    Vec::new()
}

/// On Windows, the same folders in the NT namespace (`\??\C:\…`): Win32 opens
/// such a path as it is, while `Path` finds no prefix in it.
#[cfg(windows)]
fn nt_targets(fixture: &Fixture) -> Vec<Target> {
    vec![
        Target {
            path: nt_spelling(&fixture.config()),
            symbol: CONFIG_SYMBOL,
            token: CONFIG_TOKEN,
            linked: false,
        },
        Target {
            path: nt_spelling(&fixture.tool()),
            symbol: TOOL_SYMBOL,
            token: TOOL_TOKEN,
            linked: false,
        },
        Target {
            path: nt_spelling(&fixture.ssh()),
            symbol: SSH_SYMBOL,
            token: SSH_TOKEN,
            linked: false,
        },
    ]
}

#[cfg(not(windows))]
fn nt_targets(_fixture: &Fixture) -> Vec<Target> {
    Vec::new()
}

/// `path` behind the `\??\` prefix.
#[cfg(windows)]
fn nt_spelling(path: &Path) -> PathBuf {
    let mut spelled = std::ffi::OsString::from(r"\??\");
    spelled.push(path.as_os_str());
    PathBuf::from(spelled)
}

/// What is wrong with the reply to a tool call whose `projectPath` is
/// `target`, if anything.
fn refusal_problem(reply: Option<&Value>, target: &Target, stderr: &str) -> Option<String> {
    let shown = target.path.display();
    let Some(reply) = reply else {
        return Some(format!(
            "{shown}: the session gave no answer; stderr:\n{stderr}"
        ));
    };
    let text = reply_text(reply);
    if reply.to_string().contains(target.token) {
        return Some(format!("{shown}: served its fake token:\n{text}"));
    }
    let refused = is_error(reply)
        && text.contains(SENSITIVE_REFUSAL)
        && !text.contains("codegraph init")
        && (!target.linked || text.contains("(resolves to "));
    (!refused).then(|| format!("{shown}: not the sensitive-folder refusal:\n{reply}"))
}

#[test]
fn a_project_path_in_a_sensitive_folder_is_refused() {
    let fixture = Fixture::new("project-path");
    fixture.index_secret(&fixture.tool(), TOOL_SYMBOL, TOOL_TOKEN);
    fixture.index_secret(&fixture.config(), CONFIG_SYMBOL, CONFIG_TOKEN);
    fixture.index_secret(&fixture.ssh(), SSH_SYMBOL, SSH_TOKEN);
    let mut targets = vec![
        Target {
            path: fixture.config(),
            symbol: CONFIG_SYMBOL,
            token: CONFIG_TOKEN,
            linked: false,
        },
        Target {
            path: fixture.tool(),
            symbol: TOOL_SYMBOL,
            token: TOOL_TOKEN,
            linked: false,
        },
        Target {
            path: fixture.ssh(),
            symbol: SSH_SYMBOL,
            token: SSH_TOKEN,
            linked: false,
        },
    ];
    targets.extend(linked_targets(&fixture));
    targets.extend(nt_targets(&fixture));

    let mut problems = Vec::new();
    // Direct first: a daemon the default session starts would still hold the
    // folders' writer slots for a while after it.
    for direct in [true, false] {
        let mode = if direct { "direct" } else { "default" };
        let log = fixture.log(&format!("project-path-{mode}"));
        let mut session = Session::start(fixture.serve(&fixture.plain(), direct), log);
        session.initialize(json!({}), &[]);
        for target in &targets {
            let reply = session.call(
                "codegraph_node",
                json!({ "symbol": target.symbol, "includeCode": true, "projectPath": target.path }),
            );
            if let Some(problem) = refusal_problem(reply.as_ref(), target, &session.stderr_text()) {
                problems.push(format!("{mode} session, {problem}"));
            }
        }
        session.close();
        for root in [fixture.config(), fixture.tool(), fixture.ssh()] {
            if let Some(pid) = live_daemon(&root) {
                problems.push(format!(
                    "{mode} session: daemon {pid} runs for {}",
                    root.display()
                ));
            }
            if writer_slot_held(&root) {
                problems.push(format!(
                    "{mode} session: the writer slot of {} is held",
                    root.display()
                ));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "a tool call reached into a sensitive folder:\n{}",
        problems.join("\n")
    );
}

#[test]
fn a_session_started_in_a_sensitive_folder_has_no_default_project() {
    let fixture = Fixture::new("cwd");
    let config = fixture.config();
    fixture.index_secret(&config, CONFIG_SYMBOL, CONFIG_TOKEN);

    let mut problems = Vec::new();
    let entries = index_entries(&config);
    // Direct first, as above: the default session's daemon holds the writer
    // slot a direct session takes.
    for direct in [true, false] {
        let mode = if direct { "direct" } else { "default" };
        let log = fixture.log(&format!("cwd-{mode}"));
        let mut session = Session::start(fixture.serve(&config, direct), log);
        session.initialize(json!({}), &[]);
        let search = session.call("codegraph_search", json!({ "query": CONFIG_SYMBOL }));
        let node = session.call(
            "codegraph_node",
            json!({ "symbol": CONFIG_SYMBOL, "includeCode": true }),
        );
        for (tool, reply) in [("codegraph_search", &search), ("codegraph_node", &node)] {
            match reply {
                None => problems.push(format!(
                    "{mode} session, {tool}: no answer; stderr:\n{}",
                    session.stderr_text()
                )),
                Some(reply)
                    if reply.to_string().contains(CONFIG_TOKEN)
                        || reply_text(reply).contains("secret.ts") =>
                {
                    problems.push(format!(
                        "{mode} session, {tool}: served the folder:\n{}",
                        reply_text(reply)
                    ));
                }
                Some(_) => {}
            }
        }
        if writer_slot_held(&config) {
            problems.push(format!(
                "{mode} session: the writer slot of {} is held",
                config.display()
            ));
        }
        session.close();
        if let Some(pid) = live_daemon(&config) {
            problems.push(format!(
                "{mode} session: daemon {pid} runs for {}",
                config.display()
            ));
        }
        let now = index_entries(&config);
        if now != entries {
            problems.push(format!(
                "{mode} session: the index directory went from {entries:?} to {now:?}"
            ));
        }
    }
    assert!(
        problems.is_empty(),
        "a session started in {} served it as its project:\n{}",
        config.display(),
        problems.join("\n")
    );
}

/// The home directory above a refused folder is indexed, its credential
/// folders included, and the refused folder has no index of its own. A
/// refused launch folder is not walked up from: launched there, as the cwd or
/// with `--path`, a session has no default project and serves nothing of the
/// home index.
#[test]
fn a_session_started_below_an_indexed_home_in_a_sensitive_folder_has_no_default_project() {
    let fixture = Fixture::new("below-home");
    let tool = fixture.tool();
    fs::create_dir_all(&tool).unwrap();
    fs::write(
        tool.join("secret.ts"),
        secret_source(TOOL_SYMBOL, TOOL_TOKEN),
    )
    .unwrap();
    fixture.init_elsewhere(&fixture.home());

    let mut problems = Vec::new();
    for direct in [true, false] {
        for via_path in [false, true] {
            let mode = format!(
                "{} session{}",
                if direct { "direct" } else { "default" },
                if via_path { " with --path" } else { "" }
            );
            let log = fixture.log(&format!("below-home-{direct}-{via_path}"));
            let command = if via_path {
                let mut command = fixture.serve(&fixture.plain(), direct);
                command.arg("--path").arg(&tool);
                command
            } else {
                fixture.serve(&tool, direct)
            };
            let mut session = Session::start(command, log);
            session.initialize(json!({}), &[]);
            for (name, arguments) in [
                ("codegraph_search", json!({ "query": TOOL_SYMBOL })),
                (
                    "codegraph_node",
                    json!({ "symbol": TOOL_SYMBOL, "includeCode": true }),
                ),
            ] {
                match session.call(name, arguments) {
                    None => problems.push(format!(
                        "{mode}, {name}: no answer; stderr:\n{}",
                        session.stderr_text()
                    )),
                    Some(reply)
                        if reply.to_string().contains(TOOL_TOKEN)
                            || reply_text(&reply).contains("secret.ts") =>
                    {
                        problems.push(format!(
                            "{mode}, {name}: served the home index:\n{}",
                            reply_text(&reply)
                        ));
                    }
                    Some(_) => {}
                }
            }
            session.close();
            if let Some(pid) = live_daemon(&fixture.home()) {
                problems.push(format!("{mode}: daemon {pid} runs for the home directory"));
                stop_daemon(&fixture.home());
            }
        }
    }
    assert!(
        problems.is_empty(),
        "a session started in {} served the home index above it:\n{}",
        tool.display(),
        problems.join("\n")
    );
}

/// `codegraph ui` names a refused folder below an indexed home: it is refused
/// as given, and the home index above it is not shown.
#[test]
fn the_viewer_refuses_a_sensitive_folder_below_an_indexed_home() {
    let fixture = Fixture::new("viewer-below-home");
    let tool = fixture.tool();
    fs::create_dir_all(&tool).unwrap();
    fs::write(
        tool.join("secret.ts"),
        secret_source(TOOL_SYMBOL, TOOL_TOKEN),
    )
    .unwrap();
    fixture.init_elsewhere(&fixture.home());

    let mut command = fixture.command(&fixture.plain());
    command
        .env("CODEGRAPH_UI", "1")
        .args(["ui", "--no-open", "--port", "0"])
        .arg(&tool);
    let outcome = run_within(command, REPLY_WITHIN);
    let refused = outcome.as_ref().is_some_and(|output| {
        !output.status.success()
            && String::from_utf8_lossy(&output.stderr).contains(SENSITIVE_REFUSAL)
            && !String::from_utf8_lossy(&output.stdout).contains("http://127.0.0.1:")
    });
    assert!(
        refused,
        "codegraph ui {} was not refused: {}",
        tool.display(),
        outcome.as_ref().map_or_else(
            || format!("it was still running after {REPLY_WITHIN:?}"),
            describe
        )
    );
}

/// A folder above `HOME` keeps its index readable, as the home directory
/// does, but no session runs a daemon, a watcher or a catch-up there: none
/// takes its writer slot or leaves a daemon for it.
#[test]
fn a_folder_above_home_is_served_without_live_services() {
    let fixture = Fixture::new("above");
    let above = fixture.above();
    let home = above.join("home");
    fs::create_dir_all(&home).unwrap();
    fs::write(above.join("app.ts"), APP_SOURCE).unwrap();
    fixture.init_elsewhere(&above);
    let entries = index_entries(&above);
    let serve = |cwd: &Path, direct: bool| {
        let mut command = fixture.serve(cwd, direct);
        command.env("HOME", &home).env("USERPROFILE", &home);
        command
    };

    let mut problems = Vec::new();
    let mut check = |what: &str, session: Session, reply: Option<Value>, served: bool| {
        match &reply {
            None => problems.push(format!(
                "{what}: no answer; stderr:\n{}",
                session.stderr_text()
            )),
            Some(reply) if served && (is_error(reply) || !reply_text(reply).contains("4217")) => {
                problems.push(format!("{what}: the index was not read:\n{reply}"));
            }
            Some(_) => {}
        }
        if writer_slot_held(&above) {
            problems.push(format!(
                "{what}: the writer slot of {} is held",
                above.display()
            ));
        }
        session.close();
        if let Some(pid) = live_daemon(&above) {
            problems.push(format!("{what}: daemon {pid} runs for {}", above.display()));
        }
        let now = index_entries(&above);
        if now != entries {
            problems.push(format!(
                "{what}: the index directory went from {entries:?} to {now:?}"
            ));
        }
        // The next session must not find this one's daemon.
        stop_daemon(&above);
    };
    // Direct first: the default session's daemon holds the writer slot a
    // direct session takes.
    for direct in [true, false] {
        let mode = if direct { "direct" } else { "default" };
        let mut session =
            Session::start(serve(&above, direct), fixture.log(&format!("above-{mode}")));
        session.initialize(json!({}), &[]);
        let reply = session.call(
            "codegraph_node",
            json!({ "symbol": APP_SYMBOL, "includeCode": true }),
        );
        check(
            &format!("{mode} session started there"),
            session,
            reply,
            true,
        );
    }
    // A `projectPath` asks for live services in the default mode.
    let mut session = Session::start(serve(&fixture.plain(), false), fixture.log("above-path"));
    session.initialize(json!({}), &[]);
    let reply = session.call(
        "codegraph_search",
        json!({ "query": APP_SYMBOL, "projectPath": above }),
    );
    check("projectPath", session, reply, false);
    assert!(
        problems.is_empty(),
        "live services ran in {}, a folder above HOME:\n{}",
        above.display(),
        problems.join("\n")
    );
}

/// The roots a client gives: the private home's `.config` alone.
#[cfg(unix)]
fn config_roots(fixture: &Fixture) -> Value {
    json!([{ "uri": file_uri(&fixture.config()), "name": "settings" }])
}

#[cfg(unix)]
#[test]
fn a_sensitive_folder_in_the_clients_roots_is_not_adopted() {
    let fixture = Fixture::new("roots-list");
    let config = fixture.config();
    fixture.index_secret(&config, CONFIG_SYMBOL, CONFIG_TOKEN);
    let mut session = Session::start(fixture.serve(&fixture.plain(), true), fixture.log("roots"))
        .with_roots(config_roots(&fixture));
    session.initialize(json!({ "roots": { "listChanged": false } }), &[]);
    assert!(
        session.answer_roots_request(),
        "the session never asked for the client's roots; stderr:\n{}",
        session.stderr_text()
    );
    // The session adopts roots beside the tool calls it answers, so ask until
    // the window closes.
    let deadline = Instant::now() + ADOPTION_WINDOW;
    while Instant::now() < deadline {
        let reply = session
            .call(
                "codegraph_node",
                json!({ "symbol": CONFIG_SYMBOL, "includeCode": true }),
            )
            .unwrap_or_else(|| panic!("no answer; stderr:\n{}", session.stderr_text()));
        assert!(
            !reply.to_string().contains(CONFIG_TOKEN),
            "the session adopted {} from roots/list and served it:\n{}",
            config.display(),
            reply_text(&reply)
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    session.close();
}

/// A session at the home directory, the launch that also adopts a root the
/// client names in `initialize`, with the shared daemon allowed.
#[cfg(unix)]
fn home_session(fixture: &Fixture, label: &str) -> Session {
    let mut command = fixture.serve(&fixture.home(), false);
    command.arg("--path").arg(fixture.home());
    Session::start(command, fixture.log(label))
}

/// A home session the client has just offered `.config` to starts no daemon
/// there and takes no writer slot there, and answers a tool call without
/// serving it.
///
/// A session that adopts the folder starts its daemon within milliseconds,
/// and that daemon exits again once idle, so the record is watched for the
/// whole window before the tool call. The writer slot is probed once, after
/// the window, so the probe's lock never races a starting daemon's.
#[cfg(unix)]
fn assert_home_session_kept_out(fixture: &Fixture, mut session: Session, from: &str) {
    let config = fixture.config();
    let stderr = session.stderr_text();
    assert!(
        stderr.contains("home directory"),
        "the session did not start as a home-directory session:\n{stderr}"
    );
    let deadline = Instant::now() + ADOPTION_WINDOW;
    while Instant::now() < deadline {
        if let Some(pid) = live_daemon(&config) {
            panic!(
                "the session adopted {} from {from} and started daemon {pid} there; stderr:\n{}",
                config.display(),
                session.stderr_text()
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        !writer_slot_held(&config),
        "the writer slot of {} is held after the session was offered it from {from}",
        config.display()
    );
    let reply = session
        .call(
            "codegraph_node",
            json!({ "symbol": CONFIG_SYMBOL, "includeCode": true }),
        )
        .unwrap_or_else(|| panic!("no answer; stderr:\n{}", session.stderr_text()));
    assert!(
        !reply.to_string().contains(CONFIG_TOKEN),
        "the session served {} from {from}:\n{}",
        config.display(),
        reply_text(&reply)
    );
    session.close();
}

#[cfg(unix)]
#[test]
fn a_home_session_does_not_adopt_a_sensitive_root_uri() {
    let fixture = Fixture::new("root-uri");
    fixture.index_secret(&fixture.config(), CONFIG_SYMBOL, CONFIG_TOKEN);
    let mut session = home_session(&fixture, "root-uri");
    let root_uri = json!(file_uri(&fixture.config()));
    session.initialize(json!({}), &[("rootUri", root_uri)]);
    assert_home_session_kept_out(&fixture, session, "the initialize rootUri");
}

#[cfg(unix)]
#[test]
fn a_home_session_does_not_adopt_a_sensitive_listed_root() {
    let fixture = Fixture::new("home-roots");
    fixture.index_secret(&fixture.config(), CONFIG_SYMBOL, CONFIG_TOKEN);
    let mut session = home_session(&fixture, "home-roots").with_roots(config_roots(&fixture));
    session.initialize(json!({ "roots": { "listChanged": false } }), &[]);
    assert!(
        session.answer_roots_request(),
        "the session never asked for the client's roots; stderr:\n{}",
        session.stderr_text()
    );
    assert_home_session_kept_out(&fixture, session, "its roots/list answer");
}

#[test]
fn init_and_sync_refuse_a_sensitive_folder_and_a_folder_above_home() {
    let fixture = Fixture::new("init");
    let ssh = fixture.ssh();
    fs::create_dir_all(&ssh).unwrap();
    fs::write(ssh.join("secret.ts"), secret_source(SSH_SYMBOL, SSH_TOKEN)).unwrap();
    let above_home = fixture.home().parent().unwrap().to_path_buf();

    let mut problems = Vec::new();
    for root in [&ssh, &above_home] {
        for subcommand in ["init", "sync"] {
            let output = fixture
                .command(&fixture.plain())
                .arg(subcommand)
                .arg(root)
                .output()
                .expect("run codegraph");
            let created = root.join(".codegraph").exists();
            let refused = String::from_utf8_lossy(&output.stderr)
                .to_lowercase()
                .contains("refusing");
            if output.status.code() != Some(1) || created || !refused {
                problems.push(format!(
                    "{subcommand} {}: index created: {created}; {}",
                    root.display(),
                    describe(&output)
                ));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "init or sync did not refuse a folder no index may be built in:\n{}",
        problems.join("\n")
    );
}

#[test]
fn init_index_sync_and_install_init_refuse_a_sensitive_folder_even_with_an_index() {
    let fixture = Fixture::new("index");
    let config = fixture.config();
    fixture.index_secret(&config, CONFIG_SYMBOL, CONFIG_TOKEN);
    let ssh = fixture.ssh();
    fs::create_dir_all(&ssh).unwrap();
    fs::write(ssh.join("secret.ts"), secret_source(SSH_SYMBOL, SSH_TOKEN)).unwrap();
    let db = codegraph_core::IndexPaths::resolve(&config, None)
        .unwrap()
        .current_db();
    let entries = index_entries(&config);
    let bytes = fs::read(&db).unwrap();
    let (shown_config, shown_ssh) = (config.to_str().unwrap(), ssh.to_str().unwrap());

    let mut problems = Vec::new();
    let runs = [
        (fixture.plain(), vec!["init", shown_config]),
        (fixture.plain(), vec!["index", shown_config]),
        (fixture.plain(), vec!["index", shown_ssh]),
        (fixture.plain(), vec!["sync", shown_config]),
        (config.clone(), vec!["sync"]),
        (
            ssh.clone(),
            vec!["install", "--yes", "--target=none", "--init"],
        ),
    ];
    for (cwd, args) in &runs {
        let output = fixture
            .command(cwd)
            .args(args)
            .output()
            .expect("run codegraph");
        let stderr = String::from_utf8_lossy(&output.stderr);
        // `sync` also says how to remove the index an earlier release built.
        let names_cleanup = args[0] != "sync" || stderr.contains("codegraph uninit");
        if output.status.code() != Some(1)
            || !stderr.contains(SENSITIVE_REFUSAL)
            || stderr.contains("codegraph init")
            || !names_cleanup
        {
            problems.push(format!(
                "{} in {}: {}",
                args.join(" "),
                cwd.display(),
                describe(&output)
            ));
        }
    }
    if ssh.join(".codegraph").exists() {
        problems.push(format!("an index was created in {}", ssh.display()));
    }
    if index_entries(&config) != entries || fs::read(&db).unwrap() != bytes {
        problems.push(format!("the index in {} changed", config.display()));
    }
    assert!(
        problems.is_empty(),
        "a sensitive folder was not refused:\n{}",
        problems.join("\n")
    );
}

#[test]
fn the_prompt_hook_is_silent_in_a_sensitive_folder() {
    let fixture = Fixture::new("prompt-hook");
    let config = fixture.config();
    fixture.index_secret(&config, CONFIG_SYMBOL, CONFIG_TOKEN);
    let mut command = fixture.command(&fixture.plain());
    command.arg("prompt-hook");
    let payload =
        json!({ "prompt": format!("What does {CONFIG_SYMBOL}() return?"), "cwd": config });
    let output = run_with_stdin(command, &payload.to_string());
    assert!(
        output.status.success() && output.stdout.iter().all(u8::is_ascii_whitespace),
        "the prompt hook answered from {}: {}",
        config.display(),
        describe(&output)
    );
}

#[test]
fn status_reads_and_uninit_still_work_on_an_index_in_a_sensitive_folder() {
    let fixture = Fixture::new("uninit");
    let config = fixture.config();
    fixture.index_secret(&config, CONFIG_SYMBOL, CONFIG_TOKEN);
    let run = |args: &[&str]| {
        fixture
            .command(&fixture.plain())
            .args(args)
            .output()
            .expect("run codegraph")
    };
    let shown = config.to_str().unwrap();

    let status = run(&["status", shown, "--json"]);
    let parsed: Value = serde_json::from_slice(&status.stdout).unwrap_or(Value::Null);
    assert!(
        status.status.success() && parsed["initialized"] == json!(true),
        "status {shown}: {}",
        describe(&status)
    );
    let search = run(&["search", CONFIG_SYMBOL, "-p", shown]);
    assert!(
        search.status.success() && String::from_utf8_lossy(&search.stdout).contains(CONFIG_SYMBOL),
        "search -p {shown}: {}",
        describe(&search)
    );
    let uninit = run(&["uninit", "--force", shown]);
    let paths = codegraph_core::IndexPaths::resolve(&config, None).unwrap();
    assert!(
        uninit.status.success() && !paths.current_db().exists(),
        "uninit --force {shown}: {}",
        describe(&uninit)
    );
}

const APP_SYMBOL: &str = "serveOrdinaryApp";
const APP_SOURCE: &str = "export function serveOrdinaryApp(): number {\n  return 4217;\n}\n";

fn assert_serves_app(reply: Option<Value>, what: &str, stderr: &str) {
    let reply = reply.unwrap_or_else(|| panic!("{what}: no answer; stderr:\n{stderr}"));
    assert!(
        !is_error(&reply) && reply_text(&reply).contains("return 4217"),
        "{what}: the project was not served:\n{reply}"
    );
}

#[test]
fn ordinary_projects_below_home_and_in_the_temporary_directory_are_served() {
    let fixture = Fixture::new("ordinary");
    // Below HOME; below the profile, where Windows keeps %TEMP%; and in the
    // temporary directory itself (/tmp, %TEMP%, /var/folders/...).
    let projects = [
        fixture.home().join("projects").join("app"),
        fixture
            .home()
            .join("AppData")
            .join("Local")
            .join("Temp")
            .join("app"),
        fixture.base.join("work").join("app"),
    ];
    for project in &projects {
        fs::create_dir_all(project).unwrap();
        fs::write(project.join("app.ts"), APP_SOURCE).unwrap();
        let output = fixture
            .command(&fixture.plain())
            .arg("init")
            .arg(project)
            .output()
            .expect("run codegraph init");
        assert!(
            output.status.success(),
            "init {}: {}",
            project.display(),
            describe(&output)
        );
    }

    let mut session = Session::start(
        fixture.serve(&fixture.plain(), true),
        fixture.log("ordinary"),
    );
    session.initialize(json!({}), &[]);
    for project in &projects {
        let reply = session.call(
            "codegraph_node",
            json!({ "symbol": APP_SYMBOL, "includeCode": true, "projectPath": project }),
        );
        let what = format!("projectPath {}", project.display());
        assert_serves_app(reply, &what, &session.stderr_text());
    }
    session.close();

    for (index, project) in projects.iter().enumerate() {
        let log = fixture.log(&format!("ordinary-cwd-{index}"));
        let mut session = Session::start(fixture.serve(project, true), log);
        session.initialize(json!({}), &[]);
        let reply = session.call(
            "codegraph_node",
            json!({ "symbol": APP_SYMBOL, "includeCode": true }),
        );
        let what = format!("a session started in {}", project.display());
        assert_serves_app(reply, &what, &session.stderr_text());
        session.close();
    }

    let mut command = fixture.command(&fixture.plain());
    command.arg("prompt-hook");
    let payload =
        json!({ "prompt": format!("What does {APP_SYMBOL}() return?"), "cwd": projects[0] });
    let output = run_with_stdin(command, &payload.to_string());
    assert!(
        output.status.success()
            && String::from_utf8_lossy(&output.stdout).contains("<codegraph_context"),
        "the prompt hook in {}: {}",
        projects[0].display(),
        describe(&output)
    );
}

#[cfg(windows)]
#[test]
fn a_unc_path_is_refused_as_a_network_path() {
    // The share need not exist: the refusal comes from the path's shape.
    const UNC: &str = r"\\127.0.0.1\cg-no-such-share\cg-unc-probe";
    // The same share in the NT namespace, where `Path` finds no prefix.
    const NT_UNC: &str = r"\??\UNC\127.0.0.1\cg-no-such-share\cg-unc-probe";
    const NETWORK_REFUSAL: &str = "Refusing to operate on a network or device path";
    let fixture = Fixture::new("unc");
    let mut session = Session::start(fixture.serve(&fixture.plain(), true), fixture.log("unc"));
    session.initialize(json!({}), &[]);
    let replies = [UNC, NT_UNC].map(|path| {
        let reply = session.call(
            "codegraph_search",
            json!({ "query": "probe", "projectPath": path }),
        );
        (path, reply)
    });
    let stderr = session.stderr_text();
    session.close();
    let lifecycle = ["init", "index"].map(|command| {
        let output = fixture
            .command(&fixture.plain())
            .args([command, UNC])
            .output()
            .expect("run codegraph");
        (command, output)
    });

    let mut problems = Vec::new();
    for (path, reply) in &replies {
        match reply {
            Some(reply)
                if is_error(reply)
                    && reply_text(reply).contains(NETWORK_REFUSAL)
                    && !reply_text(reply).contains("codegraph init") => {}
            Some(reply) => problems.push(format!("projectPath {path}: not the refusal:\n{reply}")),
            None => problems.push(format!("projectPath {path}: no answer; stderr:\n{stderr}")),
        }
    }
    for (command, output) in &lifecycle {
        if output.status.code() != Some(1)
            || !String::from_utf8_lossy(&output.stderr).contains(NETWORK_REFUSAL)
        {
            problems.push(format!("{command} {UNC}: {}", describe(output)));
        }
    }
    assert!(
        problems.is_empty(),
        "a UNC path was not refused as a network path:\n{}",
        problems.join("\n")
    );
}
