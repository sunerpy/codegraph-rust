//! Opt-in automatic initialization of a stdio MCP session's launch directory
//! (sunerpy/codegraph-rust#269, option B), end to end against the real binary.
//!
//! With `CODEGRAPH_MCP_AUTO_INIT=1` in the server's environment, a stdio
//! session started in an unindexed git repository root builds that root's
//! index in a detached `codegraph init` child the first time a tool call needs
//! it, and answers from it once it is there. Every other launch keeps today's
//! answers and creates nothing: the switch unset or set to anything but `1`, a
//! folder that is not the root of a main git checkout (a subdirectory, a linked
//! `.git`, any gitfile), `$HOME`, a sensitive folder, a namespace `uninit
//! --force` left behind, and an invalid `CODEGRAPH_DIR`.
//!
//! Each session's stdout is read on a thread and every line must be JSON-RPC.
//! Channel and poll deadlines are deadlock guards only: no assertion here is
//! satisfied by waiting. The fixtures are copies of the mini corpus with a
//! synthetic `.git` directory, so no git binary is needed.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codegraph_core::IndexPaths;
use codegraph_store::{IndexLease, StatePhase, publish_index_state};
use serde_json::{Value, json};

/// The switch an MCP host sets in the server's environment to opt in.
const SWITCH: &str = "CODEGRAPH_MCP_AUTO_INIT";
/// How long the first eligible call waits for the build, in milliseconds.
const WAIT_ENV: &str = "CODEGRAPH_MCP_AUTO_INIT_WAIT_MS";
/// A first-call wait in which the mini corpus is built inside the call, so a
/// build a refusal case started by mistake leaves its index behind.
const LONG_WAIT_MS: &str = "30000";
/// The home directory the root guard reads on this platform.
const HOME_VAR: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

/// The deadlock guard for one reply or one exit.
const GUARD: Duration = Duration::from_secs(90);
/// How long a background build of the mini corpus may take.
const READY_WITHIN: Duration = Duration::from_secs(120);
/// Within this a call about an index another process builds is answered: it
/// does not wait for the index lock, as opening the index would.
const AT_ONCE: Duration = Duration::from_secs(2);

/// The answer while the build runs: the project, then the seconds since it
/// started.
const BUILDING: &str = "CodeGraph is building the index for ";
const BUILDING_WHY: &str =
    " because automatic initialization is on (CODEGRAPH_MCP_AUTO_INIT=1). It started ";
const BUILDING_NEXT: &str =
    " s ago. Retry this call shortly; codegraph_status reports when it is ready.";
/// Words only the answer to an attempt that failed for this session uses.
const FAILED: [&str; 2] = ["did not finish", "not retried in this session"];
/// The answer while the index lock is held, after the folder.
const BUSY: &str = " is being built or changed now, so this session did not start a build.";
/// The answer to the call whose own build stepped aside for the holder of
/// the index lock, after the folder.
const STEPPED_ASIDE: &str =
    " is being built or changed now, so the build this session started stepped aside.";
/// The sentence every not-indexed answer ends with (`roots.rs`).
const ASK_BEFORE_INIT: &str = "If the project has no CodeGraph index yet, tell the user so, offer to run `codegraph init .` in the project directory, and do not run it without the user's consent.";
/// A symbol only the concurrent-sessions fixture defines.
const RACE_SYMBOL: &str = "zqracebuiltonce";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codegraph"))
}

fn mini_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../codegraph-bench/fixtures/mini")
}

/// A temporary directory, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "cg-autoinit-{label}-{}-{}",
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

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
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

/// What `git init` leaves in a main checkout's `.git` that the root check
/// reads: `HEAD` naming a branch, `objects/` and `refs/`.
fn synthetic_git_dir(git: &Path) {
    fs::create_dir_all(git.join("objects")).unwrap();
    fs::create_dir_all(git.join("refs")).unwrap();
    fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
}

/// A copy of the mini corpus at `dir`, the root of a synthetic git checkout.
fn mini_repo(dir: &Path) -> PathBuf {
    copy_tree(&mini_fixture(), dir);
    synthetic_git_dir(&dir.join(".git"));
    dir.to_path_buf()
}

fn index_paths(project: &Path, codegraph_dir: Option<&str>) -> IndexPaths {
    IndexPaths::resolve(project, codegraph_dir).unwrap()
}

fn path_arg(path: &Path) -> &str {
    path.to_str().expect("test paths are UTF-8")
}

/// `codegraph` publishing in this scratch's registries, with the daemon and
/// the watcher off and none of the caller's CodeGraph settings.
fn command(scratch: &Scratch) -> Command {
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
        .env("CODEGRAPH_NO_DAEMON", "1")
        .env("CODEGRAPH_NO_WATCH", "1");
    for name in [
        SWITCH,
        WAIT_ENV,
        "CODEGRAPH_AUTO_INIT_INTERNAL",
        "CODEGRAPH_AUTO_INIT_PROJECT_IDENTITY",
        "CODEGRAPH_DIR",
        "CODEGRAPH_DAEMON_INTERNAL",
        "CODEGRAPH_MCP_TOOL_TIMEOUT_SECS",
        "CODEGRAPH_MCP_TOOLS",
        "CODEGRAPH_TEST_LEASE_BARRIER_CHECKPOINT",
        "CODEGRAPH_TEST_LEASE_BARRIER_MODE",
        "CODEGRAPH_TEST_LEASE_BARRIER_ADDR",
        "CODEGRAPH_DEBUG",
        "RUST_LOG",
    ] {
        command.env_remove(name);
    }
    command
}

/// `serve --mcp` launched in `cwd`, the switch off, the first call's wait set.
fn serve(scratch: &Scratch, cwd: &Path, wait_ms: &str) -> Command {
    let mut command = command(scratch);
    command
        .args(["serve", "--mcp"])
        .current_dir(cwd)
        .env(WAIT_ENV, wait_ms);
    command
}

/// [`serve`] with automatic initialization switched on.
fn auto_serve(scratch: &Scratch, cwd: &Path, wait_ms: &str) -> Command {
    let mut command = serve(scratch, cwd, wait_ms);
    command.env(SWITCH, "1");
    command
}

fn run(mut command: Command) -> Output {
    command
        .stdin(Stdio::null())
        .output()
        .expect("run codegraph")
}

fn run_ok(command: Command, what: &str) -> Output {
    let output = run(command);
    assert!(
        output.status.success(),
        "{what} failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn init(scratch: &Scratch, project: &Path) {
    let mut init = command(scratch);
    init.arg("init").arg(project);
    run_ok(init, "codegraph init");
}

fn uninit_force(scratch: &Scratch, project: &Path) {
    let mut uninit = command(scratch);
    uninit.args(["uninit", "--force"]).arg(project);
    run_ok(uninit, "codegraph uninit --force");
}

fn status_json(scratch: &Scratch, project: &Path, codegraph_dir: Option<&str>) -> Value {
    let mut status = command(scratch);
    status.arg("status").arg(project).arg("--json");
    if let Some(dir) = codegraph_dir {
        status.env("CODEGRAPH_DIR", dir);
    }
    let output = run(status);
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "status --json printed no JSON ({error}): stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

/// The project's graph as `codegraph export` prints it.
fn export(scratch: &Scratch, project: &Path, codegraph_dir: Option<&str>) -> String {
    let mut export = command(scratch);
    export.args(["export", "-p"]).arg(project);
    if let Some(dir) = codegraph_dir {
        export.env("CODEGRAPH_DIR", dir);
    }
    String::from_utf8(run_ok(export, "codegraph export").stdout).unwrap()
}

/// Every entry below `dir` (none when it is absent) with each file's bytes and
/// each link's target, leaving out `skip`.
fn snapshot(dir: &Path, skip: &[PathBuf]) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut entries = BTreeMap::new();
    if fs::symlink_metadata(dir).is_ok() {
        collect(dir, dir, skip, &mut entries);
    }
    entries
}

fn collect(
    root: &Path,
    dir: &Path,
    skip: &[PathBuf],
    entries: &mut BTreeMap<PathBuf, Option<Vec<u8>>>,
) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if skip.contains(&path) {
            continue;
        }
        let relative = path.strip_prefix(root).unwrap().to_path_buf();
        let kind = entry.file_type().unwrap();
        if kind.is_symlink() {
            let target = fs::read_link(&path).unwrap();
            entries.insert(relative, Some(target.into_os_string().into_encoded_bytes()));
        } else if kind.is_dir() {
            entries.insert(relative, None);
            collect(root, &path, skip, entries);
        } else {
            entries.insert(relative, Some(fs::read(&path).unwrap()));
        }
    }
}

/// Fail with the entries that appeared, went away or changed.
fn assert_unchanged(
    what: &str,
    before: &BTreeMap<PathBuf, Option<Vec<u8>>>,
    after: &BTreeMap<PathBuf, Option<Vec<u8>>>,
) {
    let mut changes = Vec::new();
    for (path, bytes) in after {
        match before.get(path) {
            None => changes.push(format!("created {}", path.display())),
            Some(old) if old != bytes => changes.push(format!("changed {}", path.display())),
            Some(_) => {}
        }
    }
    for path in before.keys().filter(|path| !after.contains_key(*path)) {
        changes.push(format!("removed {}", path.display()));
    }
    assert!(changes.is_empty(), "{what}: {}", changes.join(", "));
}

/// One `codegraph serve --mcp` process: requests in, every stdout line read
/// on a thread and checked to be JSON-RPC. Stderr goes to a file, so a pipe
/// read late cannot park the session.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr_log: PathBuf,
    label: String,
}

impl Session {
    fn start(mut command: Command, scratch: &Scratch, label: &str) -> Self {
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
        Self {
            child,
            stdin,
            lines,
            stderr_log,
            label: label.to_string(),
        }
    }

    fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr_log).unwrap_or_default()
    }

    fn send(&mut self, value: &Value) {
        if let Some(stdin) = self.stdin.as_mut() {
            let _ = writeln!(stdin, "{value}").and_then(|()| stdin.flush());
        }
    }

    fn request(&mut self, id: i64, method: &str, params: Value) {
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
    }

    /// `initialize` (id 1) of a client without roots, then `initialized`.
    fn handshake(&mut self) {
        self.request(
            1,
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "auto-init-test", "version": "0" }
            }),
        );
        let reply = self.reply(1);
        assert_eq!(
            reply["result"]["serverInfo"]["name"], "codegraph",
            "{reply}"
        );
        self.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    }

    /// Send `tools/call` without waiting for its reply.
    fn ask(&mut self, id: i64, tool: &str, arguments: Value) {
        self.request(
            id,
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
    }

    fn call(&mut self, id: i64, tool: &str, arguments: Value) -> Value {
        self.ask(id, tool, arguments);
        self.reply(id)
    }

    fn reply(&mut self, id: i64) -> Value {
        let deadline = Instant::now() + GUARD;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    if let Some(value) = self.check(&line)
                        && is_reply(&value, id)
                    {
                        return value;
                    }
                }
                Err(RecvTimeoutError::Timeout) => panic!(
                    "{}: no reply to id {id} within {GUARD:?}; stderr:\n{}",
                    self.label,
                    self.stderr()
                ),
                Err(RecvTimeoutError::Disconnected) => {
                    let status = self.exit_within(Duration::from_secs(5));
                    panic!(
                        "{}: stdout closed before the reply to id {id} (exit status \
                         {status:?}); stderr:\n{}",
                        self.label,
                        self.stderr()
                    )
                }
            }
        }
    }

    /// The reply to `id` if it has arrived, without waiting.
    fn try_reply(&mut self, id: i64) -> Option<Value> {
        loop {
            match self.lines.try_recv() {
                Ok(line) => {
                    if let Some(value) = self.check(&line)
                        && is_reply(&value, id)
                    {
                        return Some(value);
                    }
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return None,
            }
        }
    }

    /// One stdout line as JSON; every non-empty line must be JSON-RPC.
    fn check(&self, line: &str) -> Option<Value> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        let value: Value = serde_json::from_str(trimmed)
            .unwrap_or_else(|_| panic!("{}: a stdout line is not JSON: {line:?}", self.label));
        assert_eq!(
            value["jsonrpc"], "2.0",
            "{}: a stdout line is not JSON-RPC: {line}",
            self.label
        );
        Some(value)
    }

    fn exit_within(&mut self, within: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + within;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Close stdin, wait for the session to exit, and check every line it
    /// wrote after the last reply read. Stdout closes with the session: no
    /// process the session started may hold it open.
    fn finish(&mut self) -> ExitStatus {
        drop(self.stdin.take());
        let status = self.exit_within(GUARD).unwrap_or_else(|| {
            panic!(
                "{}: the session did not exit after stdin EOF; stderr:\n{}",
                self.label,
                self.stderr()
            )
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    self.check(&line);
                }
                Err(RecvTimeoutError::Disconnected) => return status,
                Err(RecvTimeoutError::Timeout) => panic!(
                    "{}: stdout stayed open after the session exited, so a process it \
                     started holds it",
                    self.label
                ),
            }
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

fn is_reply(value: &Value, id: i64) -> bool {
    value.get("method").is_none() && value.get("id").and_then(Value::as_i64) == Some(id)
}

/// A tool result's text; a JSON-RPC error is never a tool result.
fn tool_text(reply: &Value) -> String {
    assert!(
        reply.get("error").is_none(),
        "a JSON-RPC error, not a tool result: {reply}"
    );
    reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn is_error(reply: &Value) -> bool {
    reply["result"]["isError"] == json!(true)
}

fn names_failure(text: &str) -> bool {
    FAILED.iter().any(|words| text.contains(words))
}

fn names_busy(text: &str) -> bool {
    text.contains(BUSY)
}

fn names_stepped_aside(text: &str) -> bool {
    text.contains(STEPPED_ASIDE)
}

/// Whether `text` says a build started for the project whose folder is `name`.
fn is_building(text: &str, name: &str) -> bool {
    let Some(start) = text.find(BUILDING) else {
        return false;
    };
    let rest = &text[start + BUILDING.len()..];
    let Some(why) = rest.find(BUILDING_WHY) else {
        return false;
    };
    let after = &rest[why + BUILDING_WHY.len()..];
    let digits = after.chars().take_while(char::is_ascii_digit).count();
    rest[..why].ends_with(name) && digits > 0 && after[digits..].starts_with(BUILDING_NEXT)
}

/// A search result naming `symbol`, not an error.
fn finds(reply: &Value, symbol: &str) -> bool {
    !is_error(reply) && tool_text(reply).contains(&format!("### {symbol} ("))
}

/// Call `codegraph_status` (no `projectPath`) from id `id` until it answers
/// with the index's status. Every answer before that is the building answer
/// for `name`. Returns the status text and the next free id.
fn status_when_ready(session: &mut Session, mut id: i64, name: &str) -> (String, i64) {
    let deadline = Instant::now() + READY_WITHIN;
    loop {
        let reply = session.call(id, "codegraph_status", json!({}));
        let text = tool_text(&reply);
        if !is_error(&reply) && text.starts_with("## CodeGraph Status") {
            return (text, id + 1);
        }
        assert!(
            is_building(&text, name),
            "until the index is built every call says it is being built; got: {text}"
        );
        assert!(
            Instant::now() < deadline,
            "the index was not ready within {READY_WITHIN:?}; stderr:\n{}",
            session.stderr()
        );
        thread::sleep(Duration::from_millis(100));
        id += 1;
    }
}

/// Poll `codegraph status --json` until the project's index is current.
fn wait_current(scratch: &Scratch, project: &Path, codegraph_dir: Option<&str>) {
    let deadline = Instant::now() + READY_WITHIN;
    loop {
        let status = status_json(scratch, project, codegraph_dir);
        if status["extractionStatus"] == "current" {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the index of {} was not current within {READY_WITHIN:?}: {status}",
            project.display()
        );
        thread::sleep(Duration::from_millis(200));
    }
}

/// The first call in an unindexed repository root starts the build and says
/// so at once; once the build is done the same session answers from the new
/// index, which is the graph a manual `codegraph init` builds.
#[test]
fn auto_init_builds_the_launch_root_and_then_answers() {
    let scratch = Scratch::new("builds");
    let repo = mini_repo(&scratch.path().join("autoinit-builds"));
    let mut session = Session::start(auto_serve(&scratch, &repo, "0"), &scratch, "session");
    session.handshake();

    let asked = Instant::now();
    let first = session.call(2, "codegraph_status", json!({}));
    let took = asked.elapsed();
    let text = tool_text(&first);
    assert!(
        is_building(&text, "autoinit-builds"),
        "the first call in an unindexed repository root starts the build and says so; got: \
         {text} (index root present: {})",
        index_paths(&repo, None).current_root().exists()
    );
    assert!(
        !is_error(&first),
        "without projectPath the building answer is a normal result: {first}"
    );
    assert!(
        took <= Duration::from_secs(2),
        "with no wait the first call answers at once; it took {took:?}"
    );

    let (status, next) = status_when_ready(&mut session, 3, "autoinit-builds");
    assert!(status.contains("**Files indexed:** 3"), "{status}");
    let bare = session.call(next, "codegraph_search", json!({ "query": "Counter" }));
    assert!(finds(&bare, "Counter"), "{bare}");
    let explicit = session.call(
        next + 1,
        "codegraph_search",
        json!({ "query": "Counter", "projectPath": path_arg(&repo) }),
    );
    assert!(finds(&explicit, "Counter"), "{explicit}");
    assert!(session.finish().success(), "stderr:\n{}", session.stderr());

    let status = status_json(&scratch, &repo, None);
    assert_eq!(status["extractionStatus"], "current", "{status}");
    let manual = mini_repo(&scratch.path().join("manual-init"));
    init(&scratch, &manual);
    assert_eq!(
        export(&scratch, &repo, None),
        export(&scratch, &manual, None),
        "the automatic build is the graph a manual init builds"
    );
}

/// Without the switch, and with any value but exactly `1`, a session in an
/// unindexed repository root keeps the consent answer and creates no index
/// root: the cross-platform twin of `zed_bare_serve`'s assertion (c).
#[test]
fn auto_init_is_off_by_default() {
    let scratch = Scratch::new("off");
    let values = [
        None,
        Some("0"),
        Some("true"),
        Some("yes"),
        Some(" 1"),
        Some("1 "),
        Some("01"),
        Some(""),
    ];
    for (index, value) in values.into_iter().enumerate() {
        let repo = mini_repo(&scratch.path().join(format!("off-{index}")));
        let mut launch = serve(&scratch, &repo, LONG_WAIT_MS);
        if let Some(value) = value {
            launch.env(SWITCH, value);
        }
        let mut session = Session::start(launch, &scratch, &format!("off-{index}"));
        session.handshake();
        let bare = session.call(2, "codegraph_search", json!({ "query": "Counter" }));
        let text = tool_text(&bare);
        assert!(
            text.starts_with("No indexed project resolved.") && text.ends_with(ASK_BEFORE_INIT),
            "{SWITCH}={value:?}: the session asks for consent; got: {text}"
        );
        let explicit = session.call(
            3,
            "codegraph_search",
            json!({ "query": "Counter", "projectPath": path_arg(&repo) }),
        );
        let text = tool_text(&explicit);
        assert!(
            is_error(&explicit)
                && text.contains("No indexed project found for projectPath")
                && text.ends_with(ASK_BEFORE_INIT),
            "{SWITCH}={value:?}: the session asks for consent; got: {text}"
        );
        assert!(session.finish().success(), "stderr:\n{}", session.stderr());
        assert!(
            !index_paths(&repo, None).current_root().exists(),
            "{SWITCH}={value:?} created an index root in {}",
            repo.display()
        );
    }
}

/// One launch the switch must not build in: the session's folder, what it adds
/// to the environment, the tree that must stay as it was, the files a session
/// started there writes in it anyway, and what each answer must say.
struct Refusal {
    name: &'static str,
    cwd: PathBuf,
    env: Vec<(&'static str, String)>,
    tree: PathBuf,
    session_files: Vec<PathBuf>,
    says: Option<&'static str>,
}

impl Refusal {
    fn new(name: &'static str, tree: PathBuf, cwd: PathBuf) -> Self {
        Self {
            name,
            cwd,
            env: Vec::new(),
            tree,
            session_files: Vec::new(),
            says: None,
        }
    }
}

/// A checkout at `dir` of the mini corpus whose `.git` is the file `gitfile`.
fn gitfile_checkout(dir: &Path, gitfile: &str) -> PathBuf {
    copy_tree(&mini_fixture(), dir);
    fs::write(dir.join(".git"), gitfile).unwrap();
    dir.to_path_buf()
}

fn refusal_cases(base: &Path, scratch: &Scratch) -> Vec<Refusal> {
    let mut cases = Vec::new();

    // A subdirectory of a repository: only the root qualifies, and nothing
    // walks up to it.
    let tree = base.join("subdirectory");
    let repo = mini_repo(&tree.join("repo"));
    cases.push(Refusal::new("subdirectory", tree, repo.join("src")));

    // The home directory itself, even as a repository root.
    let tree = base.join("home");
    let repo = mini_repo(&tree.join("repo"));
    let mut home = Refusal::new("home", tree, repo.clone());
    home.env.push((HOME_VAR, path_arg(&repo).to_string()));
    cases.push(home);

    // What `init` and then `uninit --force` leave: the tombstone stays.
    let tree = base.join("tombstone");
    let repo = mini_repo(&tree.join("repo"));
    init(scratch, &repo);
    uninit_force(scratch, &repo);
    let root_name = index_paths(&repo, None)
        .current_root()
        .file_name()
        .unwrap()
        .to_owned();
    let root = repo.join(root_name);
    let mut tombstone = Refusal::new("tombstone", tree, repo);
    // A direct session started over an existing index root takes its writer slot.
    tombstone.session_files = vec![root.join("writer.pid"), root.join("writer.json")];
    cases.push(tombstone);

    // An invalid CODEGRAPH_DIR keeps the invalid-configuration answer.
    let tree = base.join("invalid-codegraph-dir");
    let repo = mini_repo(&tree.join("repo"));
    let mut invalid = Refusal::new("invalid-codegraph-dir", tree, repo);
    invalid.env.push(("CODEGRAPH_DIR", "../escape".to_string()));
    invalid.says = Some("Invalid CODEGRAPH_DIR configuration");
    cases.push(invalid);

    // A repository inside a credential folder of the home directory.
    let tree = base.join("sensitive");
    let home_dir = tree.join("home");
    let repo = mini_repo(&home_dir.join(".config").join("repo"));
    let mut sensitive = Refusal::new("sensitive", tree, repo);
    sensitive
        .env
        .push((HOME_VAR, path_arg(&home_dir).to_string()));
    cases.push(sensitive);

    // A `.git` that is a link to a git directory elsewhere.
    #[cfg(unix)]
    {
        let tree = base.join("linked-git");
        let repo = tree.join("repo");
        copy_tree(&mini_fixture(), &repo);
        synthetic_git_dir(&tree.join("real.git"));
        std::os::unix::fs::symlink("../real.git", repo.join(".git")).unwrap();
        cases.push(Refusal::new("linked-git", tree, repo));
    }

    // Gitfiles are refused whatever they name: nothing, an empty folder, a
    // linked worktree's or a submodule's git directory.
    let tree = base.join("dangling-gitfile");
    let repo = gitfile_checkout(&tree.join("repo"), "gitdir: ../x\n");
    cases.push(Refusal::new("dangling-gitfile", tree, repo));

    let tree = base.join("gitfile-to-empty-dir");
    fs::create_dir_all(tree.join("empty")).unwrap();
    let repo = gitfile_checkout(&tree.join("repo"), "gitdir: ../empty\n");
    cases.push(Refusal::new("gitfile-to-empty-dir", tree, repo));

    // `git worktree add` lays a linked worktree out like this.
    let tree = base.join("linked-worktree");
    let main = mini_repo(&tree.join("main"));
    let admin = main.join(".git").join("worktrees").join("wt");
    fs::create_dir_all(&admin).unwrap();
    fs::write(admin.join("HEAD"), "ref: refs/heads/wt\n").unwrap();
    fs::write(admin.join("commondir"), "../..\n").unwrap();
    let worktree = tree.join("wt");
    fs::write(
        admin.join("gitdir"),
        format!("{}\n", worktree.join(".git").display()),
    )
    .unwrap();
    let worktree = gitfile_checkout(&worktree, &format!("gitdir: {}\n", admin.display()));
    cases.push(Refusal::new("linked-worktree", tree, worktree));

    // A submodule's git directory lives in the superproject's `.git/modules`.
    let tree = base.join("submodule");
    let superproject = mini_repo(&tree.join("super"));
    synthetic_git_dir(&superproject.join(".git").join("modules").join("sub"));
    let submodule = gitfile_checkout(&superproject.join("sub"), "gitdir: ../.git/modules/sub\n");
    cases.push(Refusal::new("submodule", tree, submodule));

    cases
}

/// With the switch on, a launch that is not a main checkout's root, or whose
/// namespace is not plain Missing, keeps its answer and changes nothing. The
/// session refuses it itself and starts no build: a `codegraph init` it
/// started would refuse several of these too without writing anything, so
/// only an answer saying how that build ended, or the session's stderr,
/// would show it.
#[test]
fn auto_init_refuses() {
    let scratch = Scratch::new("refuses");
    for case in refusal_cases(&scratch.path().join("cases"), &scratch) {
        let before = snapshot(&case.tree, &case.session_files);
        let mut launch = auto_serve(&scratch, &case.cwd, LONG_WAIT_MS);
        for (name, value) in &case.env {
            launch.env(name, value);
        }
        let mut session = Session::start(launch, &scratch, case.name);
        session.handshake();
        let bare = session.call(2, "codegraph_search", json!({ "query": "Counter" }));
        let explicit = session.call(
            3,
            "codegraph_search",
            json!({ "query": "Counter", "projectPath": path_arg(&case.cwd) }),
        );
        for reply in [&bare, &explicit] {
            let text = tool_text(reply);
            assert!(
                !text.contains(BUILDING) && !text.contains("## Search Results"),
                "{}: the switch must not build here; got: {text}",
                case.name
            );
            assert!(
                !names_failure(&text),
                "{}: the session must refuse before it starts a build; got: {text}",
                case.name
            );
            if let Some(says) = case.says {
                assert!(text.contains(says), "{}: {text}", case.name);
            }
        }
        assert!(
            session.finish().success(),
            "{}: stderr:\n{}",
            case.name,
            session.stderr()
        );
        assert!(
            !session.stderr().contains("building the index for"),
            "{}: the session started a build; stderr:\n{}",
            case.name,
            session.stderr()
        );
        let after = snapshot(&case.tree, &case.session_files);
        assert_unchanged(case.name, &before, &after);
    }
}

/// `CODEGRAPH_DIR` names the index root the build creates; an index the
/// project already has under the default name is left alone.
#[test]
fn auto_init_honors_codegraph_dir() {
    let scratch = Scratch::new("alt-dir");
    let repo = mini_repo(&scratch.path().join("autoinit-alt"));
    init(&scratch, &repo);
    let default_root = index_paths(&repo, None).current_root().to_path_buf();
    let default_before = snapshot(&default_root, &[]);

    let mut launch = auto_serve(&scratch, &repo, LONG_WAIT_MS);
    launch.env("CODEGRAPH_DIR", ".cg-alt");
    let mut session = Session::start(launch, &scratch, "session");
    session.handshake();
    let reply = session.call(
        2,
        "codegraph_search",
        json!({ "query": "Counter", "projectPath": path_arg(&repo) }),
    );
    assert!(
        finds(&reply, "Counter"),
        "the first call builds the CODEGRAPH_DIR root within its wait and answers from \
         it: {reply}"
    );
    assert!(session.finish().success(), "stderr:\n{}", session.stderr());

    let alt = index_paths(&repo, Some(".cg-alt"));
    assert_eq!(alt.current_root().file_name().unwrap(), ".cg-alt");
    assert!(alt.current_db().is_file(), "no database in .cg-alt");
    let status = status_json(&scratch, &repo, Some(".cg-alt"));
    assert_eq!(status["extractionStatus"], "current", "{status}");
    assert_unchanged(
        "the existing default index root",
        &default_before,
        &snapshot(&default_root, &[]),
    );
    assert_eq!(
        export(&scratch, &repo, Some(".cg-alt")),
        export(&scratch, &repo, None),
        "both roots hold the graph of the same project"
    );
}

/// The build is detached: closing the session right after the building answer
/// does not stop it, and the index becomes current afterwards.
#[test]
fn auto_init_survives_the_session() {
    let scratch = Scratch::new("survives");
    let repo = mini_repo(&scratch.path().join("autoinit-survives"));
    let mut session = Session::start(auto_serve(&scratch, &repo, "0"), &scratch, "session");
    session.handshake();
    let first = session.call(
        2,
        "codegraph_search",
        json!({ "query": "Counter", "projectPath": path_arg(&repo) }),
    );
    let text = tool_text(&first);
    assert!(
        is_building(&text, "autoinit-survives"),
        "the first call starts the build and says so; got: {text}"
    );
    assert!(
        is_error(&first),
        "with projectPath the building answer is a tool error: {first}"
    );
    assert!(session.finish().success(), "stderr:\n{}", session.stderr());
    wait_current(&scratch, &repo, None);
}

/// While another process holds the new namespace's lease, as a running build
/// does, the session says so and creates nothing; once the lease is free the
/// next call builds.
#[test]
fn auto_init_yields_to_a_running_build() {
    let scratch = Scratch::new("yields");
    let repo = mini_repo(&scratch.path().join("autoinit-yields"));
    // The session starts before the namespace exists: a direct session started
    // over an existing index root takes its writer slot there at startup.
    let mut session = Session::start(
        auto_serve(&scratch, &repo, LONG_WAIT_MS),
        &scratch,
        "session",
    );
    session.handshake();

    let paths = index_paths(&repo, None);
    let lease =
        IndexLease::create_exclusive(&paths, Instant::now() + Duration::from_secs(10), || false)
            .expect("create the namespace and hold its exclusive lease");
    // The lease holds a byte-range lock on the lock file, which Windows
    // enforces against reads, so the snapshots leave it out.
    let unread = [paths.permanent_lock()];
    let held = snapshot(paths.current_root(), &unread);
    let first = session.call(2, "codegraph_search", json!({ "query": "Counter" }));
    let text = tool_text(&first);
    assert!(
        names_busy(&text) && !names_failure(&text),
        "while another process holds the index lease the session says the index is being \
         built or changed; got: {text}"
    );
    assert_unchanged(
        "the namespace another process holds",
        &held,
        &snapshot(paths.current_root(), &unread),
    );
    drop(lease);

    let deadline = Instant::now() + READY_WITHIN;
    let mut id = 3;
    loop {
        let reply = session.call(id, "codegraph_search", json!({ "query": "Counter" }));
        if finds(&reply, "Counter") {
            break;
        }
        let text = tool_text(&reply);
        assert!(
            !names_failure(&text)
                && (is_building(&text, "autoinit-yields")
                    || names_busy(&text)
                    || names_stepped_aside(&text)),
            "once the lease is free the next call builds; got: {text}"
        );
        assert!(
            Instant::now() < deadline,
            "the index was not built within {READY_WITHIN:?}; stderr:\n{}",
            session.stderr()
        );
        thread::sleep(Duration::from_millis(100));
        id += 1;
    }
    assert!(session.finish().success(), "stderr:\n{}", session.stderr());
    let status = status_json(&scratch, &repo, None);
    assert_eq!(status["extractionStatus"], "current", "{status}");
}

/// Another process's build of the launch folder's index, past the point where
/// it created the database: every call about the folder says that another
/// process is building the index, at once, rather than waiting for the index
/// lock, and the session starts nothing. Once a build finishes the index, the
/// session answers from it.
#[test]
fn auto_init_answers_at_once_while_another_process_builds_the_index() {
    let scratch = Scratch::new("elsewhere");
    let repo = mini_repo(&scratch.path().join("autoinit-elsewhere"));
    // The session starts first, as in `auto_init_yields_to_a_running_build`.
    let mut session = Session::start(
        auto_serve(&scratch, &repo, LONG_WAIT_MS),
        &scratch,
        "session",
    );
    session.handshake();

    // The other build as `codegraph init` has it once it opened the
    // database: the exclusive lease held, `building` published, the database
    // file there. The lock file stays out of the snapshot: the lease holds a
    // byte-range lock on it, which Windows enforces against reads.
    let paths = index_paths(&repo, None);
    let lease =
        IndexLease::create_exclusive(&paths, Instant::now() + Duration::from_secs(10), || false)
            .expect("create the namespace and hold its exclusive lease");
    publish_index_state(&paths, &lease, StatePhase::Building).expect("publish building");
    fs::write(paths.current_db(), b"").expect("create the database file");
    let unread = [paths.permanent_lock()];
    let held = snapshot(paths.current_root(), &unread);

    let calls = [
        json!({ "query": "Counter" }),
        json!({ "query": "Counter", "projectPath": path_arg(&repo) }),
    ];
    for (id, arguments) in (2..).zip(calls) {
        let explicit = arguments.get("projectPath").is_some();
        let asked = Instant::now();
        let reply = session.call(id, "codegraph_search", arguments);
        let took = asked.elapsed();
        let text = tool_text(&reply);
        assert!(
            names_busy(&text) && !names_failure(&text) && !text.contains(BUILDING),
            "while another process builds the index, call {id} says so; after {took:?} it got: \
             {text}"
        );
        assert!(
            took < AT_ONCE,
            "call {id} is answered at once, not after waiting for the index lock: {took:?}"
        );
        assert_eq!(
            is_error(&reply),
            explicit,
            "only with projectPath is it a tool error: {reply}"
        );
    }
    assert_unchanged(
        "the index another process builds",
        &held,
        &snapshot(paths.current_root(), &unread),
    );
    assert!(
        !session.stderr().contains("building the index for"),
        "the session started no build; stderr:\n{}",
        session.stderr()
    );

    // That build ends unfinished; `codegraph init` rebuilds the index, and
    // the session answers from it.
    drop(lease);
    init(&scratch, &repo);
    let reply = session.call(4, "codegraph_search", json!({ "query": "Counter" }));
    assert!(
        finds(&reply, "Counter"),
        "the session answers from the index once it is built: {reply}"
    );
    assert!(session.finish().success(), "stderr:\n{}", session.stderr());
}

/// Wait until the build `session` started stops at the lease barrier (`H`);
/// fail at once if the session answers call `id` first, since a call that
/// starts a build waits for it.
fn parked_at_barrier(barrier: &TcpListener, session: &mut Session, id: i64) -> TcpStream {
    let deadline = Instant::now() + GUARD;
    loop {
        match barrier.accept() {
            Ok((mut stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(GUARD)).unwrap();
                let mut marker = [0_u8; 1];
                stream.read_exact(&mut marker).unwrap();
                assert_eq!(&marker, b"H", "the lease barrier's arrival byte");
                return stream;
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            Err(error) => panic!("accept at the lease barrier: {error}"),
        }
        if let Some(reply) = session.try_reply(id) {
            panic!(
                "{} answered call {id} before its build reached the lease barrier: {}",
                session.label,
                tool_text(&reply)
            );
        }
        assert!(
            Instant::now() < deadline,
            "no build reached the lease barrier within {GUARD:?}; stderr:\n{}",
            session.stderr()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

/// What a second build would change: the database's size (and on Unix its
/// inode) and both state slots' bytes.
fn published(paths: &IndexPaths) -> Vec<String> {
    let db = fs::metadata(paths.current_db()).expect("the published database");
    let mut parts = vec![format!("database size {}", db.len())];
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        parts.push(format!("database inode {}:{}", db.dev(), db.ino()));
    }
    for slot in paths.state_slots() {
        let bytes = fs::read_to_string(&slot).unwrap_or_else(|error| format!("<{error}>"));
        parts.push(format!("{}: {bytes}", slot.display()));
    }
    parts
}

/// Two sessions both see Missing and both start a build; the index is built
/// once and both get the answer. Ordered with the existing lease barrier: S1's
/// child creates the permanent lock in the lockless index root and stops
/// before its first lock attempt, S2's child builds and publishes, then S1's
/// child takes the lease and finds the index current.
#[test]
fn auto_init_concurrent_sessions_both_succeed() {
    let scratch = Scratch::new("concurrent");
    let repo = scratch.path().join("autoinit-race");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(
        repo.join("src/race.ts"),
        format!("export function {RACE_SYMBOL}(): number {{\n  return 7;\n}}\n"),
    )
    .unwrap();
    synthetic_git_dir(&repo.join(".git"));

    let barrier = TcpListener::bind("127.0.0.1:0").unwrap();
    barrier.set_nonblocking(true).unwrap();
    let address = barrier.local_addr().unwrap().to_string();
    let mut parked = auto_serve(&scratch, &repo, LONG_WAIT_MS);
    parked
        .env("CODEGRAPH_TEST_LEASE_BARRIER_CHECKPOINT", "handle-opened")
        .env("CODEGRAPH_TEST_LEASE_BARRIER_ADDR", &address);
    let mut s1 = Session::start(parked, &scratch, "s1");
    let mut s2 = Session::start(auto_serve(&scratch, &repo, LONG_WAIT_MS), &scratch, "s2");
    s1.handshake();
    s2.handshake();

    // An index root with nothing in it (no lock, no state, no database), as a
    // daemon start that failed leaves it: plain Missing. It is created after
    // both sessions started, since a direct session started over an existing
    // index root takes the writer slot there and a second one then exits.
    let paths = index_paths(&repo, None);
    fs::create_dir(paths.current_root()).unwrap();

    let arguments = json!({ "query": RACE_SYMBOL, "projectPath": path_arg(&repo) });
    s1.ask(2, "codegraph_search", arguments.clone());
    let mut release = parked_at_barrier(&barrier, &mut s1, 2);

    let built = s2.call(2, "codegraph_search", arguments.clone());
    assert!(
        finds(&built, RACE_SYMBOL),
        "S2's call builds the index and answers from it: {built}"
    );
    let first_build = published(&paths);
    release.write_all(b"R").unwrap();

    // S1's call answers once its child is done: from S2's index, or, when the
    // child gave up waiting for the lease on a slow machine, with the answer
    // that the index is being built; then the next call answers from the index.
    let mut answer = s1.reply(2);
    if !finds(&answer, RACE_SYMBOL) {
        let text = tool_text(&answer);
        assert!(
            names_stepped_aside(&text) && !names_failure(&text),
            "S1's build lost the race to S2's; it did not fail: {text}"
        );
        answer = s1.call(3, "codegraph_search", arguments);
    }
    assert!(
        finds(&answer, RACE_SYMBOL),
        "S1 answers from the index S2 built: {answer}"
    );
    assert_eq!(
        published(&paths),
        first_build,
        "the index was built once: S1's child changed it after S2's build"
    );
    assert!(s1.finish().success(), "stderr:\n{}", s1.stderr());
    assert!(s2.finish().success(), "stderr:\n{}", s2.stderr());
}
