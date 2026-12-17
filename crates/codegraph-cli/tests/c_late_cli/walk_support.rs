//! What `projectpath_walk`, `projectpath_proxied` and `worktree_notice`
//! share: a scratch folder with a private home, `git` and `codegraph` runs
//! that end within a bound, a stdio MCP session whose output is read as it
//! arrives, and a project's daemon found by its pid file.
//!
//! Every child's stdout and stderr are drained by their own threads while the
//! child runs, so a child that writes more than a pipe holds never parks.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// How long one `git` or `codegraph` run, or one reply, may take.
pub(crate) const GUARD: Duration = Duration::from_secs(120);

/// The variables a test's `git` must not inherit: each picks a repository,
/// an index or a configuration of the caller's.
const GIT_LOCAL_ENV: &[&str] = &[
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
];

pub(crate) fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codegraph"))
}

/// A temporary folder, by its real path, holding a private home; removed on
/// drop.
pub(crate) struct Scratch(PathBuf);

impl Scratch {
    pub(crate) fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "cg-walk-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(path.join("home")).unwrap();
        Self(real_path(&path))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    /// The private home every child runs with.
    pub(crate) fn home(&self) -> PathBuf {
        self.0.join("home")
    }

    /// An empty folder `name` in the scratch, with no index at or above it.
    pub(crate) fn dir(&self, name: &str) -> PathBuf {
        let dir = self.0.join(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `path`'s real path as a caller spells it: on Windows a `\\?\C:\` path is
/// given as `C:\`, which is how git and the CLI spell it.
pub(crate) fn real_path(path: &Path) -> PathBuf {
    let real = fs::canonicalize(path).unwrap();
    if cfg!(windows)
        && let Some(rest) = real.to_str().and_then(|text| text.strip_prefix(r"\\?\"))
        && rest.as_bytes().get(1) == Some(&b':')
    {
        return PathBuf::from(rest);
    }
    real
}

pub(crate) fn path_arg(path: &Path) -> &str {
    path.to_str().expect("test paths are UTF-8")
}

/// Run `command` to its end within [`GUARD`], reading its output as it
/// comes; a run that outlives the bound is killed and fails the test.
pub(crate) fn run_bounded(mut command: Command, what: &str) -> Output {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .unwrap_or_else(|error| panic!("{what}: {error}"));
    let drain = |mut pipe: Box<dyn Read + Send>| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            bytes
        })
    };
    let stdout = drain(Box::new(child.stdout.take().unwrap()));
    let stderr = drain(Box::new(child.stderr.take().unwrap()));
    let deadline = Instant::now() + GUARD;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{what}: did not end within {GUARD:?}");
        }
        thread::sleep(Duration::from_millis(10));
    };
    Output {
        status,
        stdout: stdout.join().unwrap(),
        stderr: stderr.join().unwrap(),
    }
}

/// Whether git runs here; where it does not, `test` says why it is skipped.
pub(crate) fn git_runs(test: &str) -> bool {
    let mut command = Command::new("git");
    command.arg("--version");
    match command.stdin(Stdio::null()).output() {
        Ok(output) if output.status.success() => true,
        Ok(output) => {
            eprintln!(
                "[{test}] skipped: `git --version` failed ({})",
                output.status
            );
            false
        }
        Err(error) => {
            eprintln!("[{test}] skipped: git does not run here ({error})");
            false
        }
    }
}

/// `git <args>` in `dir` with the scratch's home, no system configuration and
/// a fixed identity; it must succeed. Its stdout.
pub(crate) fn git(scratch: &Scratch, dir: &Path, args: &[&str]) -> String {
    let home = scratch.home();
    let mut command = Command::new("git");
    command
        .args(args)
        .current_dir(dir)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("XDG_CONFIG_HOME", home.join("xdg"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "CodeGraph Test")
        .env("GIT_AUTHOR_EMAIL", "codegraph-test@example.invalid")
        .env("GIT_COMMITTER_NAME", "CodeGraph Test")
        .env("GIT_COMMITTER_EMAIL", "codegraph-test@example.invalid");
    for name in GIT_LOCAL_ENV {
        command.env_remove(name);
    }
    let output = run_bounded(command, &format!("git {args:?}"));
    assert!(
        output.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A git repository at `dir` holding `files`, committed.
pub(crate) fn repo(scratch: &Scratch, dir: &Path, files: &[(&str, &str)]) {
    fs::create_dir_all(dir).unwrap();
    git(scratch, dir, &["init", "-q", "-b", "main"]);
    git(scratch, dir, &["config", "commit.gpgsign", "false"]);
    for (path, text) in files {
        let file = dir.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
    git(scratch, dir, &["add", "-A"]);
    git(scratch, dir, &["commit", "-q", "-m", "fixture"]);
}

/// `codegraph` with the scratch's home and registries, the daemon and the
/// watcher off, and none of the caller's CodeGraph settings.
pub(crate) fn command(scratch: &Scratch) -> Command {
    let home = scratch.home();
    let mut command = Command::new(bin());
    command
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("XDG_CONFIG_HOME", home.join("xdg"))
        .env(
            "CODEGRAPH_MCP_REGISTRY_DIR",
            scratch.path().join("mcp-registry"),
        )
        .env(
            "CODEGRAPH_HTTP_REGISTRY_DIR",
            scratch.path().join("http-registry"),
        )
        .env("CODEGRAPH_NO_DAEMON", "1")
        .env("CODEGRAPH_NO_WATCH", "1");
    for name in [
        "CODEGRAPH_MCP_AUTO_INIT",
        "CODEGRAPH_MCP_AUTO_INIT_WAIT_MS",
        "CODEGRAPH_AUTO_INIT_INTERNAL",
        "CODEGRAPH_AUTO_INIT_PROJECT_IDENTITY",
        "CODEGRAPH_DIR",
        "CODEGRAPH_DAEMON_INTERNAL",
        "CODEGRAPH_MCP_TOOL_TIMEOUT_SECS",
        "CODEGRAPH_MCP_TOOLS",
        "CODEGRAPH_NO_PROMPT_HOOK",
        "CODEGRAPH_PROMPT_HOOK",
        "CODEGRAPH_DEBUG",
        "RUST_LOG",
    ] {
        command.env_remove(name);
    }
    for name in GIT_LOCAL_ENV {
        command.env_remove(name);
    }
    command
}

/// `codegraph <args>` in `cwd`, to its end.
pub(crate) fn codegraph(scratch: &Scratch, cwd: &Path, args: &[&str]) -> Output {
    let mut command = command(scratch);
    command.args(args).current_dir(cwd);
    run_bounded(command, &format!("codegraph {args:?}"))
}

/// `codegraph init <project>`, which must succeed.
pub(crate) fn init(scratch: &Scratch, project: &Path) {
    let output = codegraph(scratch, scratch.path(), &["init", path_arg(project)]);
    assert!(
        output.status.success(),
        "init {}: {}{}",
        project.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

pub(crate) fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A stdio `serve --mcp` session, its stdout read line by line as it comes
/// and its stderr written to a file.
pub(crate) struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr_log: PathBuf,
    label: String,
    next_id: i64,
}

impl Session {
    /// `command` started, then `initialize` and `initialized` sent.
    pub(crate) fn start(mut command: Command, scratch: &Scratch, label: &str) -> Self {
        let stderr_log = scratch.path().join(format!("{label}.stderr.log"));
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(File::create(&stderr_log).unwrap());
        let mut child = command.spawn().expect("spawn codegraph serve --mcp");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (lines_tx, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if lines_tx.send(line).is_err() {
                    return;
                }
            }
        });
        let mut session = Self {
            child,
            stdin,
            lines,
            stderr_log,
            label: label.to_string(),
            next_id: 1,
        };
        let reply = session.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "walk-test", "version": "0" }
            }),
        );
        assert_eq!(
            reply["result"]["serverInfo"]["name"], "codegraph",
            "{reply}"
        );
        session.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        session
    }

    /// `serve --mcp` launched in `cwd` with the daemon off.
    pub(crate) fn direct(scratch: &Scratch, cwd: &Path, label: &str) -> Self {
        let mut command = command(scratch);
        command.args(["serve", "--mcp"]).current_dir(cwd);
        Self::start(command, scratch, label)
    }

    pub(crate) fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr_log).unwrap_or_default()
    }

    fn send(&mut self, value: &Value) {
        if let Some(stdin) = self.stdin.as_mut() {
            let _ = writeln!(stdin, "{value}").and_then(|()| stdin.flush());
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        self.reply(id)
    }

    /// `tools/call` of `tool` with `arguments`: the tool result.
    pub(crate) fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let reply = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        assert!(
            reply.get("error").is_none(),
            "{}: a JSON-RPC error, not a tool result: {reply}",
            self.label
        );
        reply["result"].clone()
    }

    fn reply(&mut self, id: i64) -> Value {
        let deadline = Instant::now() + GUARD;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let value: Value = serde_json::from_str(trimmed).unwrap_or_else(|_| {
                        panic!("{}: a stdout line is not JSON: {line:?}", self.label)
                    });
                    if value.get("method").is_none()
                        && value.get("id").and_then(Value::as_i64) == Some(id)
                    {
                        return value;
                    }
                }
                Err(RecvTimeoutError::Timeout) => panic!(
                    "{}: no reply to id {id} within {GUARD:?}; stderr:\n{}",
                    self.label,
                    self.stderr()
                ),
                Err(RecvTimeoutError::Disconnected) => panic!(
                    "{}: stdout closed before the reply to id {id}; stderr:\n{}",
                    self.label,
                    self.stderr()
                ),
            }
        }
    }

    /// Close stdin and wait, within [`GUARD`], for the session to exit.
    pub(crate) fn finish(&mut self) -> ExitStatus {
        drop(self.stdin.take());
        let deadline = Instant::now() + GUARD;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "{}: the session did not exit after stdin EOF; stderr:\n{}",
                self.label,
                self.stderr()
            );
            thread::sleep(Duration::from_millis(20));
        }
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

/// A tool result's text.
pub(crate) fn text(result: &Value) -> String {
    result["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

pub(crate) fn is_error(result: &Value) -> bool {
    result["isError"] == json!(true)
}

/// The pid of `project`'s daemon, from its pid file, while that process runs.
pub(crate) fn daemon_pid(project: &Path) -> Option<u32> {
    let path = codegraph_daemon::daemon_pid_path(project).ok()?;
    let raw = fs::read_to_string(path).ok()?;
    codegraph_daemon::decode_lock_info(&raw)
        .map(|info| info.pid)
        .filter(|&pid| pid > 0 && codegraph_daemon::is_process_alive(pid))
}

/// The daemon of `project` once its socket answers.
pub(crate) fn wait_for_daemon(project: &Path) -> u32 {
    let deadline = Instant::now() + GUARD;
    loop {
        if let Some(pid) = daemon_pid(project)
            && codegraph_daemon::recorded_socket_path(project)
                .ok()
                .is_some_and(|socket| codegraph_daemon::attach_to_daemon(&socket).is_ok())
        {
            return pid;
        }
        assert!(
            Instant::now() < deadline,
            "no daemon answered for {}",
            project.display()
        );
        thread::sleep(Duration::from_millis(50));
    }
}
