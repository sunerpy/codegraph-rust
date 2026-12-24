//! A project's index serves only the database its state slot published.
//!
//! The state slot names its project by an identity taken from the project
//! directory itself, so a slot brought in from another tree is refused as an
//! owner mismatch. The database beside it carried no such tie: another tree's
//! `codegraph.db` renamed over the project's own, with the project's state
//! slots kept, was served as the project's index. Each index records a random
//! binding in its database (`namespace_binding`) and in the state slot it
//! publishes (`databaseBinding`). A database whose binding differs, or that
//! lost its extraction stamp, is `replaced`, and so is one without the table
//! that holds both, such as another tool's database: read commands and MCP
//! tools refuse it and name the recovery, `status` reports it, and
//! `codegraph sync` (or `init`) rebuilds the index from the project's own
//! files. A slot written before bindings existed has none; it is served, and
//! the first sync binds it without leaving an unbound slot that would serve a
//! database swapped in later. A database a newer CodeGraph wrote is reported
//! as that instead, since the rebuild would refuse it, and neither a sync nor
//! a starting daemon runs git or reads the project before refusing it.
//!
//! Projects A and B each hold one file, `src/shared.ts`, with the same length
//! and modification time and a different function. A sync that trusted the
//! stored size and modification time would keep B's rows, so only a rebuild
//! drops them. A function counts as served when its signature marker reaches
//! an output: `search` repeats the query in every answer, so the name proves
//! nothing. Every run keeps the MCP registries inside the test's own directory
//! and disables the daemon and the watcher, except the cold sessions of the
//! daemon-mode tests, which run in the default daemon mode, each test
//! stopping any daemon its session started, and the foreground daemon the last
//! test runs with the watcher off. One test also runs this test binary again
//! as a child that writes to a database and dies without closing it.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codegraph_bench::oracle::{CanonicalDb, canonicalize_db, diff_canonical};
use codegraph_core::IndexPaths;
use codegraph_store::{AuthoritativeSlot, EXTRACTION_VERSION_KEY, ExtractionStatus, classify};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};

/// The one source file of both projects.
const SHARED_FILE: &str = "src/shared.ts";
/// Project A's function and the marker only its signature holds.
const HOME_SYMBOL: &str = "qzhomemarkerfn";
const HOME_SIGIL: &str = "QZHOMESIGIL";
/// Project B's function and the marker only its signature holds.
const SWAP_SYMBOL: &str = "qzswapmarkerfn";
const SWAP_SIGIL: &str = "QZSWAPSIGIL";
/// The modification time both copies of [`SHARED_FILE`] get.
const SHARED_MTIME_SECS: u64 = 1_700_000_000;
/// The recovery every refusal names.
const RECOVERY: &str = "codegraph sync";
/// Deadlock guard for each MCP answer and for the server's exit.
const WAIT: Duration = Duration::from_secs(60);

static SEQ: AtomicU64 = AtomicU64::new(0);

/// A fresh directory under the system temp dir, removed on drop.
struct Sandbox {
    base: PathBuf,
}

impl Sandbox {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "cg-db-binding-{label}-{}-{nanos}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&base).expect("create sandbox");
        Self { base }
    }

    /// A new path inside the sandbox for a file the test writes.
    fn scratch(&self, stem: &str) -> PathBuf {
        self.base
            .join(format!("{stem}-{}", SEQ.fetch_add(1, Ordering::Relaxed)))
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// `codegraph` with the daemon and watcher off and the MCP registries kept in
/// the sandbox.
fn codegraph(sandbox: &Sandbox) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codegraph"));
    command
        .current_dir(&sandbox.base)
        .env_remove("CODEGRAPH_DIR")
        .env("CODEGRAPH_NO_DAEMON", "1")
        .env("CODEGRAPH_NO_WATCH", "1")
        .env(
            "CODEGRAPH_MCP_REGISTRY_DIR",
            sandbox.base.join("mcp-registry"),
        )
        .env(
            "CODEGRAPH_HTTP_REGISTRY_DIR",
            sandbox.base.join("http-registry"),
        )
        .stdin(Stdio::null());
    command
}

/// One finished `codegraph` run.
struct Run {
    what: String,
    stdout: String,
    stderr: String,
    ok: bool,
}

impl Run {
    fn report(&self) -> String {
        format!(
            "{} ({})\nstdout:\n{}\nstderr:\n{}",
            self.what,
            if self.ok { "succeeded" } else { "failed" },
            self.stdout,
            self.stderr
        )
    }

    fn json(&self) -> Option<Value> {
        serde_json::from_str(&self.stdout).ok()
    }
}

fn finish(mut command: Command, what: String) -> Run {
    let output = command.output().expect("run codegraph");
    Run {
        what,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        ok: output.status.success(),
    }
}

/// `codegraph <verb> <project> <extra>…`: init, sync and status.
fn lifecycle(sandbox: &Sandbox, verb: &str, project: &Path, extra: &[&str]) -> Run {
    let mut command = codegraph(sandbox);
    command.arg(verb).arg(project).args(extra);
    finish(command, format!("codegraph {verb} {extra:?}"))
}

/// `codegraph search <query> --json -p <project>`.
fn search(sandbox: &Sandbox, query: &str, project: &Path) -> Run {
    let mut command = codegraph(sandbox);
    command.args(["search", query, "--json", "-p"]).arg(project);
    finish(command, format!("codegraph search {query} --json"))
}

fn index_paths(project: &Path) -> IndexPaths {
    IndexPaths::resolve(project, None).expect("resolve index paths")
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("utf-8 test path")
}

/// A and B differ in their function only: same path, same length.
const _: () =
    assert!(HOME_SYMBOL.len() == SWAP_SYMBOL.len() && HOME_SIGIL.len() == SWAP_SIGIL.len());

fn shared_source(symbol: &str, sigil: &str) -> String {
    format!("export function {symbol}(tag: string = \"{sigil}\"): string {{\n  return tag;\n}}\n")
}

/// `<sandbox>/<name>` holding [`SHARED_FILE`] with `symbol` and `sigil`,
/// modified at [`SHARED_MTIME_SECS`], indexed by `init`.
fn indexed_project(sandbox: &Sandbox, name: &str, symbol: &str, sigil: &str) -> PathBuf {
    let project = sandbox.base.join(name);
    let file = project.join(SHARED_FILE);
    fs::create_dir_all(file.parent().expect("source parent")).expect("create source dir");
    fs::write(&file, shared_source(symbol, sigil)).expect("write source");
    fs::File::options()
        .write(true)
        .open(&file)
        .and_then(|handle| handle.set_modified(UNIX_EPOCH + Duration::from_secs(SHARED_MTIME_SECS)))
        .expect("set the source's modification time");
    let init = lifecycle(sandbox, "init", &project, &[]);
    assert!(init.ok, "{}", init.report());
    assert_no_sidecars(&project);
    project
}

/// Projects A and B, both indexed.
fn two_projects(sandbox: &Sandbox) -> (PathBuf, PathBuf) {
    (
        indexed_project(sandbox, "a", HOME_SYMBOL, HOME_SIGIL),
        indexed_project(sandbox, "b", SWAP_SYMBOL, SWAP_SIGIL),
    )
}

/// Fails if a `-wal` or `-shm` file sits beside `project`'s database: the read
/// gate refuses one, so no test step may leave it behind.
fn assert_no_sidecars(project: &Path) {
    let db = index_paths(project).current_db();
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = db.clone().into_os_string();
        sidecar.push(suffix);
        let sidecar = PathBuf::from(sidecar);
        assert!(!sidecar.exists(), "{} must not exist", sidecar.display());
    }
}

/// Renames a copy of `from`'s database over `into`'s, the way a pull writes a
/// tracked file over an ignored one. `into`'s state slots stay as they are.
fn swap_database(from: &Path, into: &Path) {
    assert_no_sidecars(from);
    let target = index_paths(into).current_db();
    let staged = target.with_file_name(".swap.tmp");
    fs::copy(index_paths(from).current_db(), &staged).expect("stage the other database");
    fs::rename(&staged, &target).expect("rename it over the project's own");
}

/// A copy of `project`'s database, so a check never opens the index itself.
fn snapshot(sandbox: &Sandbox, project: &Path) -> PathBuf {
    assert_no_sidecars(project);
    let copy = sandbox.scratch("snapshot");
    fs::copy(index_paths(project).current_db(), &copy).expect("copy the database");
    copy
}

fn canonical(snapshot: &Path) -> CanonicalDb {
    canonicalize_db(snapshot).expect("canonicalize the database")
}

/// A report when `actual` is not the graph `expected` is.
fn graph_differs(expected: &CanonicalDb, actual: &CanonicalDb, what: &str) -> Option<String> {
    diff_canonical(expected, actual, None)
        .err()
        .map(|report| format!("{what}:\n{report}"))
}

/// The `namespace_binding` a database snapshot records.
fn database_binding(snapshot: &Path) -> Option<String> {
    recorded_binding(&rusqlite::Connection::open(snapshot).expect("open the snapshot"))
}

/// The `namespace_binding` in `project`'s own database file while a daemon
/// serves it, read with `immutable=1`, which takes no lock and leaves no
/// `-wal` or `-shm` behind. A rebuild writes the binding before its
/// checkpoint, so the main file holds it.
fn live_database_binding(project: &Path) -> Option<String> {
    let uri = format!(
        "{}?immutable=1",
        sqlite_file_uri(&index_paths(project).current_db())
    );
    let connection = rusqlite::Connection::open_with_flags(
        uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .expect("open the index database immutably");
    recorded_binding(&connection)
}

fn recorded_binding(connection: &rusqlite::Connection) -> Option<String> {
    connection
        .query_row(
            "SELECT value FROM project_metadata WHERE key = 'namespace_binding'",
            [],
            |row| row.get(0),
        )
        .optional()
        .expect("read namespace_binding")
}

/// `path` as an absolute SQLite `file:` URI: a Windows verbatim prefix (`\\?\`)
/// is dropped and every byte outside the unreserved set is percent-encoded.
fn sqlite_file_uri(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text);
    let mut uri = String::from("file://");
    if !text.starts_with('/') {
        uri.push('/');
    }
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~:".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

/// Deletes the extraction stamp row from `project`'s own database. Closing the
/// last connection folds the write into the main file and removes the
/// sidecars.
fn remove_extraction_stamp(project: &Path) {
    let connection = rusqlite::Connection::open(index_paths(project).current_db())
        .expect("open the index database");
    let deleted = connection
        .execute(
            "DELETE FROM project_metadata WHERE key = ?1",
            [EXTRACTION_VERSION_KEY],
        )
        .expect("delete the extraction stamp");
    assert_eq!(deleted, 1, "the index carried its extraction stamp");
    connection.close().expect("close the index database");
    assert_no_sidecars(project);
}

/// `project`'s authoritative state slot.
fn authoritative_slot(project: &Path) -> AuthoritativeSlot {
    let classification = classify(&index_paths(project));
    classification.authoritative().cloned().unwrap_or_else(|| {
        panic!(
            "{} has no authoritative state slot: {}",
            project.display(),
            classification.status()
        )
    })
}

/// The `databaseBinding` a state slot carries.
fn slot_binding(slot: &AuthoritativeSlot) -> Option<String> {
    let bytes = fs::read(&slot.path).expect("read the state slot");
    let json: Value = serde_json::from_slice(&bytes).expect("state slot JSON");
    json.get("databaseBinding")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// Rewrites `project`'s authoritative state slot the way a release before
/// bindings wrote it: the same fields and checksum, and no `databaseBinding`,
/// which the checksum does not cover. Returns the slot's sequence and the
/// binding it carried.
fn unbind_state_slot(project: &Path) -> (u64, Option<String>) {
    let slot = authoritative_slot(project);
    let carried = slot_binding(&slot);
    let record = &slot.record;
    let unbound = format!(
        "{{\"sequence\":{},\"storageProtocol\":{},\"extractionVersion\":{},\"phase\":\"{}\",\
         \"projectIdentity\":\"{}\",\"checksum\":\"{}\"}}",
        record.sequence,
        record.storage_protocol,
        record.extraction_version,
        record.phase_raw,
        record.project_identity,
        record.checksum
    );
    fs::write(&slot.path, unbound).expect("rewrite the state slot");
    let rewritten = authoritative_slot(project);
    assert_eq!(
        (rewritten.index, rewritten.record.sequence),
        (slot.index, record.sequence),
        "the unbound slot must stay the authoritative one"
    );
    assert_eq!(
        classify(&index_paths(project)).status(),
        &ExtractionStatus::Current
    );
    (record.sequence, carried)
}

/// `serve --mcp` over stdio. Its stderr goes to a file, which no full pipe can
/// stall, and its stdout is read on a thread, so every wait is bounded.
struct McpSession {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    reader: Option<JoinHandle<()>>,
    stderr_log: PathBuf,
    next_id: u64,
}

impl McpSession {
    /// A session started without `--path` in an unindexed directory of the
    /// sandbox, so it runs no catch-up sync or watcher and is pinned to no
    /// project: each call names its project with `projectPath` and is
    /// answered from that project's index as it stands. (A `--path` session
    /// answers only for its own project.)
    fn start(sandbox: &Sandbox) -> Self {
        let host = sandbox.base.join("host");
        fs::create_dir_all(&host).expect("create the unindexed host directory");
        let mut command = codegraph(sandbox);
        command
            .args(["serve", "--mcp", "--no-watch"])
            .current_dir(&host);
        Self::spawn(sandbox, command)
    }

    /// A cold `serve --mcp --path <project>` in the default daemon mode, with
    /// no daemon running for `project`: it answers its tool calls in-process
    /// and starts the project's daemon, which is what keeps the index live.
    /// The daemon inherits the short idle timeout, so one a failed test left
    /// behind exits soon after the session.
    fn cold(sandbox: &Sandbox, project: &Path) -> Self {
        let mut command = codegraph(sandbox);
        command
            .args(["serve", "--mcp", "--path"])
            .arg(project)
            .env_remove("CODEGRAPH_NO_DAEMON")
            .env_remove("CODEGRAPH_NO_WATCH")
            .env_remove("CODEGRAPH_DAEMON_INTERNAL")
            .env("CODEGRAPH_DAEMON_RETRY_MS", "200")
            .env("CODEGRAPH_DAEMON_RETRY_MAX_MS", "1000")
            .env("CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS", "5000")
            .env("CODEGRAPH_WATCH_DEBOUNCE_MS", "100");
        Self::spawn(sandbox, command)
    }

    fn spawn(sandbox: &Sandbox, mut command: Command) -> Self {
        let stderr_log = sandbox.scratch("serve-stderr");
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(fs::File::create(&stderr_log).expect("create the serve stderr log"))
            .spawn()
            .expect("spawn serve --mcp");
        let stdout = child.stdout.take().expect("serve stdout");
        let (sender, lines) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if sender.send(line).is_err() {
                    return;
                }
            }
        });
        let stdin = child.stdin.take();
        let mut session = Self {
            child,
            stdin,
            lines,
            reader: Some(reader),
            stderr_log,
            next_id: 1,
        };
        let initialized = session.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "database-binding", "version": "0" }
            }),
        );
        assert_eq!(
            initialized["result"]["serverInfo"]["name"],
            "codegraph",
            "{initialized}\nstderr:\n{}",
            session.stderr()
        );
        session.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        session
    }

    fn send(&mut self, frame: &Value) {
        let stdin = self.stdin.as_mut().expect("serve stdin is open");
        writeln!(stdin, "{frame}").expect("write a frame");
        stdin.flush().expect("flush the frame");
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let deadline = Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self.lines.recv_timeout(left).unwrap_or_else(|error| {
                panic!(
                    "no answer to {method} ({error}); stderr:\n{}",
                    self.stderr()
                )
            });
            if let Ok(value) = serde_json::from_str::<Value>(line.trim())
                && value.get("id") == Some(&json!(id))
            {
                return value;
            }
        }
    }

    /// The text a `tools/call` of `tool` answers: its text items, or the
    /// JSON-RPC error.
    fn call(&mut self, tool: &str, arguments: Value) -> String {
        let answer = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        if let Some(error) = answer.get("error") {
            return format!("JSON-RPC error: {error}");
        }
        answer["result"]["content"]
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

    fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr_log).unwrap_or_default()
    }

    /// Closes stdin; the server must exit within [`WAIT`].
    fn finish(mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + WAIT;
        while self.child.try_wait().expect("poll serve --mcp").is_none() {
            assert!(
                Instant::now() < deadline,
                "serve --mcp did not exit after its stdin closed; stderr:\n{}",
                self.stderr()
            );
            std::thread::park_timeout(Duration::from_millis(10));
        }
        if let Some(reader) = self.reader.take() {
            reader.join().expect("serve stdout reader");
        }
    }
}

impl Drop for McpSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---- Checks: each is named for what it expects and returns the miss, if any,
// so a test reports every miss at once ---------------------------------------

/// What `text`, an answer about a replaced database, gets wrong.
fn replaced_faults(text: &str) -> Vec<&'static str> {
    let mut faults = Vec::new();
    if text.contains(SWAP_SIGIL) {
        faults.push("serves project B's function");
    }
    if !text.to_lowercase().contains("replaced") {
        faults.push("does not say the database was replaced");
    }
    if !text.contains(RECOVERY) {
        faults.push("does not name `codegraph sync`");
    }
    faults
}

fn problem(what: &str, faults: &[&str], output: &str) -> Option<String> {
    (!faults.is_empty()).then(|| format!("{what}: {}\n{output}", faults.join("; ")))
}

/// A read command over a replaced database must fail, serve nothing of
/// project B, and say how to recover.
fn refused_as_replaced(run: &Run) -> Option<String> {
    let mut faults = replaced_faults(&format!("{}{}", run.stdout, run.stderr));
    if run.ok {
        faults.push("exits 0");
    }
    problem(&run.what, &faults, &run.report())
}

/// `status --json` of a replaced database: the new value, not initialized,
/// and a detail that names the recovery.
fn reported_as_replaced(run: &Run) -> Option<String> {
    let mut faults = Vec::new();
    match run.json() {
        Some(status) if run.ok => {
            if status["extractionStatus"] != "replaced" {
                faults.push(format!(
                    "extractionStatus is {}",
                    status["extractionStatus"]
                ));
            }
            if status["initialized"].as_bool() != Some(false) {
                faults.push(format!("initialized is {}", status["initialized"]));
            }
            let detail = status["extractionStatusDetail"]
                .as_str()
                .unwrap_or_default();
            if !detail.contains(RECOVERY) {
                faults.push(format!("extractionStatusDetail does not name `{RECOVERY}`"));
            }
        }
        _ => faults.push("prints no status document".to_string()),
    }
    let faults: Vec<&str> = faults.iter().map(String::as_str).collect();
    problem(&run.what, &faults, &run.report())
}

/// `status --json` of a healthy index.
fn reported_as_current(run: &Run) -> Option<String> {
    match run.json() {
        Some(status)
            if run.ok
                && status["extractionStatus"] == "current"
                && status["initialized"].as_bool() == Some(true) =>
        {
            None
        }
        _ => Some(format!(
            "{} must report a current index:\n{}",
            run.what,
            run.report()
        )),
    }
}

/// `search` over project A's own index serves A's function and nothing of B.
fn serves_home(run: &Run) -> Option<String> {
    let output = format!("{}{}", run.stdout, run.stderr);
    (!run.ok || !output.contains(HOME_SIGIL) || output.contains(SWAP_SIGIL)).then(|| {
        format!(
            "{} must serve project A's function and nothing of B's:\n{}",
            run.what,
            run.report()
        )
    })
}

fn assert_no_problems(problems: &[String]) {
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
}

// ---- Tests -----------------------------------------------------------------

/// Project B's database renamed over project A's, with A's state slots kept,
/// is not served: `search` and MCP `codegraph_search` refuse it and name the
/// recovery, and `codegraph sync` rebuilds A's own graph from A's files.
#[test]
fn a_database_swapped_in_from_another_project_is_not_served() {
    let sandbox = Sandbox::new("swap");
    let (a, b) = two_projects(&sandbox);
    let own = canonical(&snapshot(&sandbox, &a));
    swap_database(&b, &a);

    let mut problems = Vec::new();
    problems.extend(refused_as_replaced(&search(&sandbox, SWAP_SYMBOL, &a)));
    let mut mcp = McpSession::start(&sandbox);
    let answer = mcp.call(
        "codegraph_search",
        json!({ "query": SWAP_SYMBOL, "projectPath": path_str(&a) }),
    );
    mcp.finish();
    problems.extend(problem(
        "MCP codegraph_search",
        &replaced_faults(&answer),
        &answer,
    ));

    let sync = lifecycle(&sandbox, "sync", &a, &[]);
    if sync.ok {
        problems.extend(graph_differs(
            &own,
            &canonical(&snapshot(&sandbox, &a)),
            "after `codegraph sync`, project A's graph is not the one its own files give",
        ));
        problems.extend(serves_home(&search(&sandbox, HOME_SYMBOL, &a)));
    } else {
        problems.push(format!(
            "`codegraph sync` must rebuild the index:\n{}",
            sync.report()
        ));
    }
    assert_no_problems(&problems);
}

/// A Current state slot whose database lost its extraction stamp is
/// `replaced`, not an error every command stops at: `status` reports it, a
/// read command names the recovery, and `codegraph sync` rebuilds the index.
#[test]
fn a_current_slot_whose_database_lost_its_stamp_rebuilds_on_sync() {
    let sandbox = Sandbox::new("stamp");
    let a = indexed_project(&sandbox, "a", HOME_SYMBOL, HOME_SIGIL);
    let own = canonical(&snapshot(&sandbox, &a));
    remove_extraction_stamp(&a);

    let mut problems = Vec::new();
    problems.extend(reported_as_replaced(&lifecycle(
        &sandbox,
        "status",
        &a,
        &["--json"],
    )));
    let read = search(&sandbox, HOME_SYMBOL, &a);
    let mut faults = Vec::new();
    if read.ok {
        faults.push("exits 0");
    }
    if !read.stderr.contains(RECOVERY) {
        faults.push("does not name `codegraph sync`");
    }
    problems.extend(problem(&read.what, &faults, &read.report()));

    let sync = lifecycle(&sandbox, "sync", &a, &[]);
    if sync.ok {
        problems.extend(reported_as_current(&lifecycle(
            &sandbox,
            "status",
            &a,
            &["--json"],
        )));
        problems.extend(serves_home(&search(&sandbox, HOME_SYMBOL, &a)));
        problems.extend(graph_differs(
            &own,
            &canonical(&snapshot(&sandbox, &a)),
            "after `codegraph sync`, project A's graph is not the one its own files give",
        ));
    } else {
        problems.push(format!(
            "`codegraph sync` must rebuild the index:\n{}",
            sync.report()
        ));
    }
    assert_no_problems(&problems);
}

/// A state slot written before bindings existed is still served, and the
/// first sync binds it without a rebuild: the slot gains a new
/// `databaseBinding` equal to the database's `namespace_binding`, its sequence
/// advances by one publication, and the graph is unchanged. A database
/// swapped in after that is refused like any other.
#[test]
fn an_index_built_before_binding_is_bound_by_its_first_sync() {
    let sandbox = Sandbox::new("bind");
    let (a, b) = two_projects(&sandbox);
    let (sequence, carried) = unbind_state_slot(&a);
    let own = canonical(&snapshot(&sandbox, &a));

    let mut problems = Vec::new();
    problems.extend(
        serves_home(&search(&sandbox, HOME_SYMBOL, &a))
            .map(|report| format!("an index without a binding must be served: {report}")),
    );
    let sync = lifecycle(&sandbox, "sync", &a, &[]);
    assert!(sync.ok, "{}", sync.report());
    let slot = authoritative_slot(&a);
    let bound = slot_binding(&slot);
    let synced = snapshot(&sandbox, &a);
    let recorded = database_binding(&synced);
    let graph = canonical(&synced);

    swap_database(&b, &a);
    problems.extend(refused_as_replaced(&search(&sandbox, SWAP_SYMBOL, &a)));

    if slot.record.sequence != sequence + 1 {
        problems.push(format!(
            "the first sync must bind with one publication and no rebuild: \
             sequence {sequence} became {}",
            slot.record.sequence
        ));
    }
    match bound.as_deref() {
        Some(token) if !token.is_empty() => {
            if carried.as_deref() == Some(token) {
                problems.push(format!(
                    "the first sync must draw a new binding, not reuse {token}"
                ));
            }
            if recorded.as_deref() != Some(token) {
                problems.push(format!(
                    "the database records namespace_binding {recorded:?}, the state slot {token:?}"
                ));
            }
        }
        _ => problems.push(format!(
            "after the first sync the state slot carries no databaseBinding: {}",
            fs::read_to_string(&slot.path).unwrap_or_default()
        )),
    }
    problems.extend(graph_differs(
        &own,
        &graph,
        "the first sync changed project A's graph",
    ));
    assert_no_problems(&problems);
}

/// The `status` contract for a replaced database: `--json` reports the new
/// `extractionStatus` value `replaced`, not initialized, with a detail that
/// names the recovery; the text form and MCP `codegraph_status` say the same.
/// Once `codegraph sync` rebuilt the index it reports `current` again.
#[test]
fn status_reports_a_replaced_database_and_its_recovery() {
    let sandbox = Sandbox::new("status");
    let (a, b) = two_projects(&sandbox);
    let healthy = lifecycle(&sandbox, "status", &a, &["--json"]);
    assert!(
        reported_as_current(&healthy).is_none(),
        "{}",
        healthy.report()
    );
    swap_database(&b, &a);

    let mut problems = Vec::new();
    problems.extend(reported_as_replaced(&lifecycle(
        &sandbox,
        "status",
        &a,
        &["--json"],
    )));
    let text = lifecycle(&sandbox, "status", &a, &[]);
    let mut faults = replaced_faults(&text.stdout);
    if !text.ok {
        faults.push("exits non-zero");
    }
    problems.extend(problem(&text.what, &faults, &text.report()));
    let mut mcp = McpSession::start(&sandbox);
    let answer = mcp.call("codegraph_status", json!({ "projectPath": path_str(&a) }));
    mcp.finish();
    problems.extend(problem(
        "MCP codegraph_status",
        &replaced_faults(&answer),
        &answer,
    ));

    let sync = lifecycle(&sandbox, "sync", &a, &[]);
    if sync.ok {
        problems.extend(reported_as_current(&lifecycle(
            &sandbox,
            "status",
            &a,
            &["--json"],
        )));
    } else {
        problems.push(format!(
            "`codegraph sync` must rebuild the index:\n{}",
            sync.report()
        ));
    }
    assert_no_problems(&problems);
}

/// `codegraph init` over a replaced database rebuilds the index from the
/// project's own files, as `sync` does: it neither stops at the refusal a read
/// gets nor keeps the database as an index that is already there.
#[test]
fn init_rebuilds_a_replaced_database() {
    let sandbox = Sandbox::new("init");
    let (a, b) = two_projects(&sandbox);
    let own = canonical(&snapshot(&sandbox, &a));
    swap_database(&b, &a);

    let mut problems = Vec::new();
    let init = lifecycle(&sandbox, "init", &a, &[]);
    if init.ok {
        problems.extend(reported_as_current(&lifecycle(
            &sandbox,
            "status",
            &a,
            &["--json"],
        )));
        problems.extend(serves_home(&search(&sandbox, HOME_SYMBOL, &a)));
        problems.extend(graph_differs(
            &own,
            &canonical(&snapshot(&sandbox, &a)),
            "after `codegraph init`, project A's graph is not the one its own files give",
        ));
    } else {
        problems.push(format!(
            "`codegraph init` must rebuild the index:\n{}",
            init.report()
        ));
    }
    assert_no_problems(&problems);
}

// ---- The slot a binding succeeds -------------------------------------------

/// Renames B's database over A's and removes A's authoritative state slot, the
/// bound one, as two pulls do when one writes tracked files over ignored ones
/// and a later one deletes a file: no slot left published B's database.
fn swap_and_remove_the_bound_slot(b: &Path, a: &Path) {
    swap_database(b, a);
    fs::remove_file(authoritative_slot(a).path).expect("remove A's authoritative state slot");
}

/// The miss when `run`, a read of project A, exited 0 or served B's function.
fn serves_the_swap(run: &Run) -> Option<String> {
    let output = format!("{}{}", run.stdout, run.stderr);
    (run.ok || output.contains(SWAP_SIGIL)).then(|| {
        format!(
            "{} must refuse the swapped-in database:\n{}",
            run.what,
            run.report()
        )
    })
}

/// Each way A's index is opened over the database swapped in after A was
/// bound: `search`, `status` and MCP `codegraph_search` must refuse it, and a
/// sync must not take it as A's own.
fn swapped_database_is_served(sandbox: &Sandbox, a: &Path) -> Vec<String> {
    let mut served = Vec::new();
    served.extend(serves_the_swap(&search(sandbox, SWAP_SYMBOL, a)));
    let status = lifecycle(sandbox, "status", a, &["--json"]);
    if reported_as_current(&status).is_none() {
        served.push(format!(
            "{} must not report the swapped-in database as current:\n{}",
            status.what,
            status.report()
        ));
    }
    let mut mcp = McpSession::start(sandbox);
    let answer = mcp.call(
        "codegraph_search",
        json!({ "query": SWAP_SYMBOL, "projectPath": path_str(a) }),
    );
    mcp.finish();
    if answer.contains(SWAP_SIGIL) {
        served.push(format!(
            "MCP codegraph_search served the swapped-in database:\n{answer}"
        ));
    }
    let sync = lifecycle(sandbox, "sync", a, &[]);
    served.extend(
        serves_the_swap(&search(sandbox, SWAP_SYMBOL, a))
            .map(|miss| format!("after {}:\n{}\n{miss}", sync.what, sync.report())),
    );
    served
}

/// `codegraph init`, the recovery for a database no state slot published,
/// rebuilds project A's own graph from A's files.
fn init_restores(sandbox: &Sandbox, a: &Path, own: &CanonicalDb) -> Vec<String> {
    let init = lifecycle(sandbox, "init", a, &[]);
    if !init.ok {
        return vec![format!(
            "`codegraph init` must rebuild the index:\n{}",
            init.report()
        )];
    }
    let mut problems = Vec::new();
    problems.extend(reported_as_current(&lifecycle(
        sandbox,
        "status",
        a,
        &["--json"],
    )));
    problems.extend(serves_home(&search(sandbox, HOME_SYMBOL, a)));
    problems.extend(graph_differs(
        own,
        &canonical(&snapshot(sandbox, a)),
        "after `codegraph init`, project A's graph is not the one its own files give",
    ));
    problems
}

/// An index built before bindings holds a building slot and an unbound current
/// one. Its first sync binds it and must leave no unbound slot behind: once
/// the bound slot is removed, that slot would serve a database swapped in
/// after the sync, and the next sync would bind it as the project's own.
#[test]
fn the_first_sync_leaves_no_unbound_slot_to_fall_back_on() {
    let sandbox = Sandbox::new("fallback");
    let (a, b) = two_projects(&sandbox);
    unbind_state_slot(&a);
    let own = canonical(&snapshot(&sandbox, &a));
    let sync = lifecycle(&sandbox, "sync", &a, &[]);
    assert!(sync.ok, "{}", sync.report());
    assert!(
        slot_binding(&authoritative_slot(&a)).is_some(),
        "the first sync binds the index"
    );

    swap_and_remove_the_bound_slot(&b, &a);
    let mut problems = swapped_database_is_served(&sandbox, &a);
    problems.extend(init_restores(&sandbox, &a, &own));
    assert_no_problems(&problems);
}

/// A crash after the first sync's binding publication, before the unbound
/// slot it succeeded is dealt with, leaves that slot beside the bound one. The
/// next sync finishes the binding: a database swapped in after it is not
/// served once the bound slot is removed.
#[test]
fn a_sync_finishes_a_binding_a_crash_cut_short() {
    let sandbox = Sandbox::new("crash");
    let (a, b) = two_projects(&sandbox);
    unbind_state_slot(&a);
    let unbound = authoritative_slot(&a);
    let unbound_bytes = fs::read(&unbound.path).expect("read the unbound state slot");
    let own = canonical(&snapshot(&sandbox, &a));
    let sync = lifecycle(&sandbox, "sync", &a, &[]);
    assert!(sync.ok, "{}", sync.report());
    // What the crash leaves: the bound slot, and the unbound one it succeeded.
    fs::write(&unbound.path, &unbound_bytes).expect("restore the unbound state slot");
    let bound = authoritative_slot(&a);
    assert!(
        bound.index != unbound.index && slot_binding(&bound).is_some(),
        "the bound slot stays authoritative"
    );
    let sync = lifecycle(&sandbox, "sync", &a, &[]);
    assert!(sync.ok, "{}", sync.report());

    swap_and_remove_the_bound_slot(&b, &a);
    let mut problems = swapped_database_is_served(&sandbox, &a);
    problems.extend(init_restores(&sandbox, &a, &own));
    assert_no_problems(&problems);
}

/// A pull that writes B's database and garbage over the bound state slot makes
/// `status` report `corrupt`, and `cli.md` says to remove that entry and run
/// `codegraph init`. That init must rebuild A's index from A's files, not keep
/// the swapped-in database as an index already there.
#[test]
fn init_after_removing_a_corrupt_slot_rebuilds_a_swapped_database() {
    let sandbox = Sandbox::new("corrupt");
    let (a, b) = two_projects(&sandbox);
    unbind_state_slot(&a);
    let own = canonical(&snapshot(&sandbox, &a));
    let sync = lifecycle(&sandbox, "sync", &a, &[]);
    assert!(sync.ok, "{}", sync.report());
    let bound = authoritative_slot(&a);
    assert!(
        slot_binding(&bound).is_some(),
        "the first sync binds the index"
    );

    swap_database(&b, &a);
    fs::write(&bound.path, "not json").expect("write garbage over the bound state slot");
    let mut problems = Vec::new();
    problems.extend(serves_the_swap(&search(&sandbox, SWAP_SYMBOL, &a)));
    fs::remove_file(&bound.path).expect("remove the corrupt state slot");
    problems.extend(init_restores(&sandbox, &a, &own));
    assert_no_problems(&problems);
}

// ---- A database without the metadata table ---------------------------------

/// Drops `project_metadata`, the table that holds the extraction stamp and the
/// binding, from `project`'s own database, if it is there. Closing the
/// connection folds the change into the main file and removes the sidecars.
fn drop_metadata_table(_sandbox: &Sandbox, project: &Path) {
    let connection = rusqlite::Connection::open(index_paths(project).current_db())
        .expect("open the index database");
    connection
        .execute_batch("DROP TABLE IF EXISTS project_metadata;")
        .expect("drop project_metadata");
    connection.close().expect("close the index database");
    assert_no_sidecars(project);
}

/// Writes another tool's SQLite database, one table of its own and no
/// `project_metadata`, over `project`'s own database file in place.
fn overwrite_with_another_database(sandbox: &Sandbox, project: &Path) {
    let other = sandbox.scratch("other.db");
    let connection = rusqlite::Connection::open(&other).expect("create the other database");
    connection
        .execute_batch("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1);")
        .expect("fill the other database");
    connection.close().expect("close the other database");
    fs::copy(&other, index_paths(project).current_db()).expect("write it over the index");
    assert_no_sidecars(project);
}

/// `codegraph <verb> <a> <extra>…` must rebuild project A's own graph from A's
/// files: `status` reports a current index and `search` serves A's function.
fn rebuilt_by(
    sandbox: &Sandbox,
    a: &Path,
    own: &CanonicalDb,
    verb: &str,
    extra: &[&str],
) -> Vec<String> {
    let run = lifecycle(sandbox, verb, a, extra);
    if !run.ok {
        return vec![format!(
            "`{}` must rebuild the index:\n{}",
            run.what,
            run.report()
        )];
    }
    let mut problems = Vec::new();
    problems.extend(reported_as_current(&lifecycle(
        sandbox,
        "status",
        a,
        &["--json"],
    )));
    problems.extend(serves_home(&search(sandbox, HOME_SYMBOL, a)));
    problems.extend(graph_differs(
        own,
        &canonical(&snapshot(sandbox, a)),
        &format!(
            "after `{}`, project A's graph is not the one its own files give",
            run.what
        ),
    ));
    problems
}

/// Every command over project A's index once `break_index` left its database
/// without `project_metadata`. Such a database records neither the stamp nor
/// the binding, so it is `replaced` like one that lost those rows, not an
/// error every command stops at: `status` reports it and a read refuses it,
/// both naming `codegraph sync`; `sync`, `index --force` and `init` rebuild
/// A's own graph; and `uninit --force` discards it, after which `init`
/// rebuilds the index. Each command meets a database broken anew.
fn without_its_metadata_table(label: &str, break_index: fn(&Sandbox, &Path)) {
    let sandbox = Sandbox::new(label);
    let a = indexed_project(&sandbox, "a", HOME_SYMBOL, HOME_SIGIL);
    let own = canonical(&snapshot(&sandbox, &a));

    let mut problems = Vec::new();
    break_index(&sandbox, &a);
    problems.extend(reported_as_replaced(&lifecycle(
        &sandbox,
        "status",
        &a,
        &["--json"],
    )));
    problems.extend(refused_as_replaced(&search(&sandbox, HOME_SYMBOL, &a)));
    problems.extend(rebuilt_by(&sandbox, &a, &own, "sync", &[]));
    break_index(&sandbox, &a);
    problems.extend(rebuilt_by(&sandbox, &a, &own, "index", &["--force"]));
    break_index(&sandbox, &a);
    problems.extend(init_restores(&sandbox, &a, &own));
    break_index(&sandbox, &a);
    let uninit = lifecycle(&sandbox, "uninit", &a, &["--force"]);
    if uninit.ok && !index_paths(&a).current_db().exists() {
        problems.extend(init_restores(&sandbox, &a, &own));
    } else {
        problems.push(format!(
            "`{}` must discard the index:\n{}",
            uninit.what,
            uninit.report()
        ));
    }
    assert_no_problems(&problems);
}

/// `DROP TABLE project_metadata` on project A's own database, the connection
/// then closed, as another tool or a hand edit can leave it.
#[test]
fn a_database_that_lost_its_metadata_table_is_replaced() {
    without_its_metadata_table("dropped-table", drop_metadata_table);
}

/// Another tool's SQLite database in place of project A's own.
#[test]
fn another_tools_database_in_its_place_is_replaced() {
    without_its_metadata_table("other-tool", overwrite_with_another_database);
}

// ---- The daemon's upgrade path ---------------------------------------------

/// Upper bound for the daemon a cold session starts to rebuild the replaced
/// database and serve it: the spawn, a rebuild of one file, the startup gate,
/// and slack for a loaded runner.
const REBUILT_WITHIN: Duration = Duration::from_secs(60);
/// Pause between two searches while the daemon rebuilds.
const POLL: Duration = Duration::from_millis(100);

/// Milliseconds since the Unix epoch, the clock a daemon stamps its record
/// with.
fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_millis()
}

/// The daemon `project`'s record names, when that process is alive and answers
/// as itself at the rendezvous the record names.
fn serving_daemon(project: &Path) -> Option<codegraph_daemon::DaemonLockInfo> {
    let record = codegraph_daemon::daemon_pid_path(project).ok()?;
    let info = codegraph_daemon::decode_lock_info(&fs::read_to_string(record).ok()?)?;
    let answers = info.pid > 0
        && codegraph_daemon::is_process_alive(info.pid)
        && codegraph_daemon::recorded_socket_path(project)
            .ok()
            .and_then(|socket| codegraph_daemon::attach_to_daemon(&socket).ok())
            .is_some_and(|client| client.hello["pid"].as_u64() == Some(u64::from(info.pid)));
    answers.then_some(info)
}

/// `check` until it gives a value, for at most `within`.
fn poll_for<T>(within: Duration, mut check: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + within;
    loop {
        if let Some(value) = check() {
            return Some(value);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(POLL);
    }
}

/// Stops the daemon `pid`, which [`serving_daemon`] named for `project`: a
/// drain on its control channel, then a terminate signal. Returns the miss
/// when it does not exit.
fn stop_daemon(project: &Path, pid: u32) -> Option<String> {
    let identity = index_paths(project).project_identity().to_string();
    let _ = codegraph_daemon::request_daemon_shutdown(project, &identity);
    let gone = || (!codegraph_daemon::is_process_alive(pid)).then_some(());
    if poll_for(WAIT, gone).is_some() {
        return None;
    }
    let _ = codegraph_daemon::terminate_pid(pid);
    poll_for(WAIT, gone)
        .is_none()
        .then(|| format!("the daemon {pid} this test started did not stop"))
}

/// Project B's database renamed over project A's, then a cold `serve --mcp`
/// session in the default daemon mode. The session answers in-process and
/// leaves the index to the daemon it starts, so every tool call refuses the
/// replaced database until that daemon rebuilds it. The daemon's startup gate
/// refuses the replaced database, so the daemon must rebuild it, as it
/// upgrades an outdated index, and then serve: within [`REBUILT_WITHIN`]
/// `codegraph_search` serves A's function and never B's, the state slot names
/// the binding the rebuilt database records, and the daemon serving A is one
/// this session started.
#[test]
fn a_cold_session_in_daemon_mode_rebuilds_a_replaced_database() {
    let sandbox = Sandbox::new("daemon");
    let (a, b) = two_projects(&sandbox);
    swap_database(&b, &a);
    assert_a_cold_session_rebuilds_and_serves(&sandbox, &a);
}

/// The same with the `-wal` and `-shm` a process killed with the swapped-in
/// database open leaves beside it: `status` and `search` still report the
/// database as replaced, and the sidecars do not keep the daemon from
/// rebuilding it.
#[cfg(unix)]
#[test]
fn a_cold_session_in_daemon_mode_rebuilds_a_replaced_database_beside_leftover_sidecars() {
    let sandbox = Sandbox::new("daemon-sidecars");
    let (a, b) = two_projects(&sandbox);
    swap_database(&b, &a);
    leave_sidecars_of_a_killed_process(&index_paths(&a).current_db());
    let problems: Vec<String> = [
        reported_as_replaced(&lifecycle(&sandbox, "status", &a, &["--json"])),
        refused_as_replaced(&search(&sandbox, HOME_SYMBOL, &a)),
    ]
    .into_iter()
    .flatten()
    .collect();
    assert_no_problems(&problems);
    // Neither command may have removed or folded them.
    assert_sidecars_beside(&index_paths(&a).current_db());
    assert_a_cold_session_rebuilds_and_serves(&sandbox, &a);
}

/// Env var naming the database [`leave_sidecars_of_a_killed_process`]'s child
/// writes to before it dies.
#[cfg(unix)]
const LEAVE_SIDECARS_DB: &str = "CODEGRAPH_TEST_LEAVE_SIDECARS_DB";

/// Leaves a real `-wal` holding a committed row, and its `-shm`, beside `db`:
/// this test binary, run again as a child, writes the row with automatic
/// checkpoints off and dies without closing SQLite, as a killed daemon does.
/// A process that is gone is the point: one still holding the database open
/// would be a live owner of the sidecars.
#[cfg(unix)]
fn leave_sidecars_of_a_killed_process(db: &Path) {
    let output = Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "database_binding::leave_sidecars_child_process",
            "--nocapture",
        ])
        .env(LEAVE_SIDECARS_DB, db)
        .stdin(Stdio::null())
        .output()
        .expect("run the child that leaves sidecars");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !output.status.success() && stdout.contains("LEFT SIDECARS"),
        "the child must commit a row and die without closing SQLite: {:?}\nstdout:\n{stdout}\n\
         stderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert_sidecars_beside(db);
}

/// Fails unless a non-empty `-wal` and `-shm` sit beside `db`.
#[cfg(unix)]
fn assert_sidecars_beside(db: &Path) {
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = db.as_os_str().to_os_string();
        sidecar.push(suffix);
        let len = fs::metadata(&sidecar).map(|meta| meta.len()).unwrap_or(0);
        assert!(
            len > 0,
            "{suffix} beside {} is missing or empty",
            db.display()
        );
    }
}

/// The child half of [`leave_sidecars_of_a_killed_process`]; a no-op in an
/// ordinary run.
#[cfg(unix)]
#[test]
fn leave_sidecars_child_process() {
    let Ok(db) = std::env::var(LEAVE_SIDECARS_DB) else {
        return;
    };
    let store = codegraph_store::Store::open(Path::new(&db)).expect("open the database");
    store
        .connection()
        .pragma_update(None, "wal_autocheckpoint", 0)
        .expect("turn automatic checkpoints off");
    store
        .set_project_metadata("leftover_sidecar_probe", "1")
        .expect("commit a row to the log");
    println!("LEFT SIDECARS");
    std::process::abort();
}

/// A cold `serve --mcp` session in the default daemon mode on `a`, whose
/// database is project B's: it must come to serve A's function, never B's,
/// from a daemon it started, under a state slot naming the binding the
/// rebuilt database records.
fn assert_a_cold_session_rebuilds_and_serves(sandbox: &Sandbox, a: &Path) {
    let a = a.to_path_buf();
    let record = codegraph_daemon::daemon_pid_path(&a).expect("the daemon record's path");
    assert!(
        fs::symlink_metadata(&record).is_err(),
        "no daemon may have served project A before the session"
    );
    let started = now_millis();
    let mut session = McpSession::cold(sandbox, &a);

    let mut problems = Vec::new();
    let deadline = Instant::now() + REBUILT_WITHIN;
    let (mut answers, mut refusals, mut swap_served) = (0_usize, 0_usize, false);
    let unserved = loop {
        let answer = session.call("codegraph_search", json!({ "query": HOME_SYMBOL }));
        answers += 1;
        swap_served |= answer.contains(SWAP_SIGIL);
        if answer.contains(HOME_SIGIL) {
            break None;
        }
        if answer.to_lowercase().contains("replaced") && answer.contains(RECOVERY) {
            refusals += 1;
        }
        if Instant::now() >= deadline {
            break Some(answer);
        }
        std::thread::sleep(POLL);
    };
    match &unserved {
        Some(last) => problems.push(format!(
            "within {REBUILT_WITHIN:?} `codegraph_search` never served project A's function; \
             {refusals} of its {answers} answers refused the database as replaced and named \
             `{RECOVERY}`, the last:\n{last}\ndaemon.log:\n{}\nsession stderr:\n{}",
            fs::read_to_string(index_paths(&a).daemon_log()).unwrap_or_default(),
            session.stderr()
        )),
        None => {
            let answer = session.call("codegraph_search", json!({ "query": SWAP_SYMBOL }));
            swap_served |= answer.contains(SWAP_SIGIL);
        }
    }
    if swap_served {
        problems.push("`codegraph_search` served project B's function".to_string());
    }

    // A served session waits for the daemon; an unserved one reports it as is.
    let within = if unserved.is_none() {
        REBUILT_WITHIN
    } else {
        Duration::ZERO
    };
    let daemon = poll_for(within, || serving_daemon(&a));
    match &daemon {
        Some(info) if info.started_at >= started => {}
        Some(info) => problems.push(format!(
            "the daemon serving project A (pid {}) was started at {} ms, before the session at \
             {started} ms",
            info.pid, info.started_at
        )),
        None => problems.push(format!(
            "no daemon serves project A; its record is {:?}",
            fs::read_to_string(&record).ok()
        )),
    }
    let bound = slot_binding(&authoritative_slot(&a));
    let recorded = live_database_binding(&a);
    if bound.is_none() || bound != recorded {
        problems.push(format!(
            "the state slot names databaseBinding {bound:?}, the database records \
             namespace_binding {recorded:?}"
        ));
    }

    session.finish();
    if let Some(info) = daemon {
        problems.extend(stop_daemon(&a, info.pid));
    }
    assert_no_problems(&problems);
}

/// What a daemon whose rebuild of a replaced database failed logs.
const FAILED_REBUILD: &str = "could not rebuild its replaced database";

/// `project`'s database and both state slots, byte for byte (`None` for an
/// absent file).
fn namespace_bytes(project: &Path) -> Vec<Option<Vec<u8>>> {
    let paths = index_paths(project);
    let [slot0, slot1] = paths.state_slots();
    [paths.current_db(), slot0, slot1]
        .iter()
        .map(|path| fs::read(path).ok())
        .collect()
}

/// A failed rebuild is a failed migration, as for an outdated index: the
/// daemon claims and publishes nothing, and nothing changes. Here project A's
/// config cannot be parsed, so the rebuild that follows the startup gate's
/// refusal fails before it takes the index lease. The daemon logs the failed
/// rebuild; its record never appears, and a daemon claims the record before it
/// publishes a rendezvous; no daemon serves A; a tool call does not serve B's
/// function; and A's database and state slots keep their bytes.
#[test]
fn a_daemon_whose_rebuild_fails_still_refuses_the_replaced_database() {
    let sandbox = Sandbox::new("daemon-failed");
    let (a, b) = two_projects(&sandbox);
    swap_database(&b, &a);
    let log_path = index_paths(&a).daemon_log();
    let record = codegraph_daemon::daemon_pid_path(&a).expect("the daemon record's path");
    assert!(
        fs::symlink_metadata(&record).is_err(),
        "no daemon may have served project A before the session"
    );
    fs::write(index_paths(&a).config_toml(), "[indexing\n").expect("break the config");
    let before = namespace_bytes(&a);
    let mut session = McpSession::cold(&sandbox, &a);

    let mut problems = Vec::new();
    let mut claimed = false;
    let daemon_log = || fs::read_to_string(&log_path).unwrap_or_default();
    let failed = poll_for(REBUILT_WITHIN, || {
        claimed |= fs::symlink_metadata(&record).is_ok();
        daemon_log().contains(FAILED_REBUILD).then_some(())
    });
    if failed.is_none() {
        problems.push(format!(
            "within {REBUILT_WITHIN:?} no daemon logged `{FAILED_REBUILD}`; daemon.log:\n{}\n\
             session stderr:\n{}",
            daemon_log(),
            session.stderr()
        ));
    }
    let answer = session.call("codegraph_search", json!({ "query": SWAP_SYMBOL }));
    if answer.contains(SWAP_SIGIL) {
        problems.push(format!(
            "`codegraph_search` served project B's function:\n{answer}"
        ));
    }

    session.finish();
    if let Some(info) = serving_daemon(&a) {
        problems.push(format!(
            "a daemon (pid {}) serves the replaced database",
            info.pid
        ));
        problems.extend(stop_daemon(&a, info.pid));
    }
    claimed |= fs::symlink_metadata(&record).is_ok();
    if claimed {
        problems.push(format!(
            "a daemon whose rebuild failed claimed project A's record: {:?}\ndaemon.log:\n{}",
            fs::read_to_string(&record).ok(),
            daemon_log()
        ));
    }
    if namespace_bytes(&a) != before {
        problems.push(
            "a failed rebuild must leave the database and the state slots as they were".to_string(),
        );
    }
    assert_no_problems(&problems);
}

// ---- A database a newer CodeGraph wrote ------------------------------------

/// The schema a newer CodeGraph records: one past this binary's.
const NEWER_SCHEMA: i64 = codegraph_store::migrations::CURRENT_SCHEMA_VERSION + 1;

/// Records schema [`NEWER_SCHEMA`] in `project`'s own database, as a newer
/// CodeGraph's migration does. Closing the connection folds the write into the
/// main file and removes the sidecars.
fn record_newer_schema(project: &Path) {
    let connection = rusqlite::Connection::open(index_paths(project).current_db())
        .expect("open the index database");
    connection
        .execute(
            "INSERT INTO schema_versions (version, applied_at, description) VALUES (?1, 0, 'newer')",
            [NEWER_SCHEMA],
        )
        .expect("record a newer schema");
    connection.close().expect("close the index database");
    assert_no_sidecars(project);
}

/// Rewrites `project`'s authoritative state slot as the extraction version
/// before this binary's published it, under the checksum of that record, and
/// removes the other slot: the index is `outdated`, which a sync and a
/// starting daemon migrate from the project's files.
fn make_outdated(project: &Path) {
    let paths = index_paths(project);
    let slot = authoritative_slot(project);
    let record = &slot.record;
    let built = codegraph_store::CURRENT_EXTRACTION_VERSION - 1;
    let checksum = codegraph_store::checksum_hex(
        record.sequence,
        record.storage_protocol,
        built,
        "current",
        &record.project_identity,
    );
    let outdated = format!(
        "{{\"sequence\":{},\"storageProtocol\":{},\"extractionVersion\":{built},\
         \"phase\":\"current\",\"projectIdentity\":\"{}\",\"checksum\":\"{checksum}\"}}",
        record.sequence, record.storage_protocol, record.project_identity
    );
    fs::write(&slot.path, outdated).expect("rewrite the state slot");
    for other in paths.state_slots() {
        if other != slot.path {
            let _ = fs::remove_file(other);
        }
    }
    assert_eq!(
        classify(&paths).status(),
        &ExtractionStatus::Outdated { built }
    );
}

/// What a refusal of a newer CodeGraph's database misses: it serves nothing of
/// project B, names the newer schema and offers `uninit --force`, which
/// discards the index, and does not name `codegraph sync`, whose rebuild
/// refuses that database too.
fn newer_faults(text: &str) -> Vec<&'static str> {
    let mut faults = Vec::new();
    if text.contains(SWAP_SIGIL) {
        faults.push("serves project B's function");
    }
    if !text.contains(&format!("schema {NEWER_SCHEMA}")) {
        faults.push("does not name the newer schema");
    }
    if !text.contains("uninit --force") {
        faults.push("does not offer `uninit --force`");
    }
    if text.contains(RECOVERY) {
        faults.push("names `codegraph sync`, whose rebuild refuses the database");
    }
    faults
}

/// `status --json` of a newer CodeGraph's index: `current`, not initialized,
/// and a detail that names the versions and the recovery that works.
fn reported_as_newer(run: &Run) -> Option<String> {
    let mut faults = Vec::new();
    match run.json() {
        Some(status) if run.ok => {
            if status["extractionStatus"] != "current" {
                faults.push(format!(
                    "extractionStatus is {}",
                    status["extractionStatus"]
                ));
            }
            if status["initialized"].as_bool() != Some(false) {
                faults.push(format!("initialized is {}", status["initialized"]));
            }
            let detail = status["extractionStatusDetail"]
                .as_str()
                .unwrap_or_default();
            faults.extend(
                newer_faults(detail)
                    .into_iter()
                    .map(|fault| format!("extractionStatusDetail {fault}")),
            );
        }
        _ => faults.push("prints no status document".to_string()),
    }
    let faults: Vec<&str> = faults.iter().map(String::as_str).collect();
    problem(&run.what, &faults, &run.report())
}

/// Project B's database, which a newer CodeGraph wrote, renamed over project
/// A's. It is not the database A's slot published, but it is not reported as
/// replaced: the rebuild `codegraph sync` would run refuses it. `status`, in
/// JSON and as text, `search` and MCP `codegraph_status` report the newer
/// schema and `uninit --force` instead, and change no byte; `uninit --force`
/// followed by `init` gives A its own index back.
#[test]
fn a_replaced_database_a_newer_codegraph_wrote_is_reported_as_newer() {
    let sandbox = Sandbox::new("newer-status");
    let (a, b) = two_projects(&sandbox);
    record_newer_schema(&b);
    swap_database(&b, &a);
    let before = namespace_bytes(&a);

    let mut problems = Vec::new();
    problems.extend(reported_as_newer(&lifecycle(
        &sandbox,
        "status",
        &a,
        &["--json"],
    )));
    let text = lifecycle(&sandbox, "status", &a, &[]);
    let mut faults = newer_faults(&text.stdout);
    if !text.ok {
        faults.push("exits non-zero");
    }
    problems.extend(problem(&text.what, &faults, &text.report()));
    let read = search(&sandbox, SWAP_SYMBOL, &a);
    let mut faults = newer_faults(&format!("{}{}", read.stdout, read.stderr));
    if read.ok {
        faults.push("exits 0");
    }
    problems.extend(problem(&read.what, &faults, &read.report()));
    let mut mcp = McpSession::start(&sandbox);
    let answer = mcp.call("codegraph_status", json!({ "projectPath": path_str(&a) }));
    mcp.finish();
    problems.extend(problem(
        "MCP codegraph_status",
        &newer_faults(&answer),
        &answer,
    ));
    if namespace_bytes(&a) != before {
        problems.push("a refusal changed the database or a state slot".to_string());
    }

    let uninit = lifecycle(&sandbox, "uninit", &a, &["--force"]);
    let init = lifecycle(&sandbox, "init", &a, &[]);
    if uninit.ok && init.ok {
        problems.extend(reported_as_current(&lifecycle(
            &sandbox,
            "status",
            &a,
            &["--json"],
        )));
        problems.extend(serves_home(&search(&sandbox, HOME_SYMBOL, &a)));
    } else {
        problems.push(format!(
            "`uninit --force` and then `init` must rebuild the index:\n{}\n{}",
            uninit.report(),
            init.report()
        ));
    }
    assert_no_problems(&problems);
}

/// The name of the source directory [`LockedDir`] locks.
#[cfg(unix)]
const LOCKED_DIR: &str = "qzlockedsources";

/// A `git` first on `PATH` that appends each call's arguments to `calls` and
/// fails, so a run shows whether it asked git anything. Returns that `PATH`.
#[cfg(unix)]
fn counting_git(sandbox: &Sandbox, calls: &Path) -> std::ffi::OsString {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = sandbox.scratch("git-bin");
    fs::create_dir_all(&dir).expect("create the git directory");
    let git = dir.join("git");
    fs::write(
        &git,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 128\n",
            calls.display()
        ),
    )
    .expect("write the counting git");
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).expect("make it executable");
    // Another thread of this test binary may fork while the script is still
    // open for writing, and running it meanwhile fails with ETXTBSY. Once one
    // run succeeded no writer is left; that run's line is not a call.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match Command::new(&git).stdin(Stdio::null()).status() {
            Ok(_) => break,
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(error) => panic!("cannot run {}: {error}", git.display()),
        }
    }
    fs::remove_file(calls).expect("forget the trial run");
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::join_paths(std::iter::once(dir).chain(std::env::split_paths(&path)))
        .expect("join PATH")
}

/// A directory of a project's sources that no one may list, so a scan of the
/// project fails naming it. Root lists it anyway, which `effective` records.
/// Dropping it lets the sandbox remove it.
#[cfg(unix)]
struct LockedDir {
    path: PathBuf,
    effective: bool,
}

#[cfg(unix)]
impl LockedDir {
    fn new(project: &Path) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let path = project.join("src").join(LOCKED_DIR);
        fs::create_dir_all(&path).expect("create the locked directory");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).expect("lock it");
        let effective = fs::read_dir(&path).is_err();
        Self { path, effective }
    }
}

#[cfg(unix)]
impl Drop for LockedDir {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o755));
    }
}

/// Runs `command` with its output in files, so no full pipe stalls it, and
/// kills it when it has not exited within [`WAIT`].
fn bounded(sandbox: &Sandbox, mut command: Command, what: String) -> Run {
    let (stdout, stderr) = (sandbox.scratch("stdout"), sandbox.scratch("stderr"));
    let mut child = command
        .stdout(fs::File::create(&stdout).expect("create the stdout file"))
        .stderr(fs::File::create(&stderr).expect("create the stderr file"))
        .spawn()
        .expect("spawn codegraph");
    let deadline = Instant::now() + WAIT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll codegraph") {
            break Some(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let mut stderr = fs::read_to_string(&stderr).unwrap_or_default();
    if status.is_none() {
        stderr.push_str(&format!("\n(killed: still running after {WAIT:?})"));
    }
    Run {
        what,
        stdout: fs::read_to_string(&stdout).unwrap_or_default(),
        stderr,
        ok: status.is_some_and(|status| status.success()),
    }
}

/// A sync and a starting daemon refuse a database a newer CodeGraph wrote
/// before they run git or read a file of the project, as the rebuild they
/// would start refuses it: project B's renamed over project A's current index,
/// which both rebuild as replaced, and A's own under an outdated slot, which
/// both migrate. The daemon runs in the foreground, as a session starts it.
/// Each run fails naming the newer schema and `uninit --force`, the daemon
/// claims no record, and the database and the state slots keep their bytes.
/// On Unix a `git` first on `PATH` records every call, and a source directory
/// no one may list makes a scan of A fail naming it.
#[test]
fn a_newer_schema_is_refused_before_a_rebuild_reads_the_project() {
    let mut problems = Vec::new();
    for case in ["replaced", "outdated"] {
        let sandbox = Sandbox::new(&format!("newer-{case}"));
        let (a, b) = two_projects(&sandbox);
        if case == "replaced" {
            record_newer_schema(&b);
            swap_database(&b, &a);
        } else {
            record_newer_schema(&a);
            make_outdated(&a);
        }
        let record = codegraph_daemon::daemon_pid_path(&a).expect("the daemon record's path");
        let before = namespace_bytes(&a);
        #[cfg(unix)]
        let calls = sandbox.scratch("git-calls");
        #[cfg(unix)]
        let path = counting_git(&sandbox, &calls);
        #[cfg(unix)]
        let locked = LockedDir::new(&a);

        for runs in ["sync", "daemon"] {
            let mut command = codegraph(&sandbox);
            if runs == "sync" {
                command.arg("sync").arg(&a);
            } else {
                command
                    .args(["serve", "--mcp", "--path"])
                    .arg(&a)
                    .env_remove("CODEGRAPH_NO_DAEMON")
                    .env("CODEGRAPH_DAEMON_INTERNAL", "1")
                    .env("CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS", "5000");
            }
            #[cfg(unix)]
            command.env("PATH", &path);
            let run = bounded(&sandbox, command, format!("{case}: the {runs}"));
            let output = format!(
                "{}{}{}",
                run.stdout,
                run.stderr,
                fs::read_to_string(index_paths(&a).daemon_log()).unwrap_or_default()
            );
            let mut faults: Vec<String> = newer_faults(&output)
                .into_iter()
                .map(str::to_owned)
                .collect();
            if run.ok {
                faults.push("exits 0".to_string());
            }
            #[cfg(unix)]
            {
                let asked = fs::read_to_string(&calls).unwrap_or_default();
                if !asked.is_empty() {
                    faults.push(format!(
                        "runs git: {}",
                        asked.trim_end().replace('\n', " | ")
                    ));
                }
                let _ = fs::remove_file(&calls);
                if locked.effective && output.contains(LOCKED_DIR) {
                    faults.push(format!(
                        "scans the project, reading {}",
                        locked.path.display()
                    ));
                }
            }
            if namespace_bytes(&a) != before {
                faults.push("changes the database or a state slot".to_string());
            }
            if fs::symlink_metadata(&record).is_ok() {
                faults.push("leaves a daemon record".to_string());
            }
            let faults: Vec<&str> = faults.iter().map(String::as_str).collect();
            problems.extend(problem(&run.what, &faults, &run.report()));
        }
    }
    assert_no_problems(&problems);
}
