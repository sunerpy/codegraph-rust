//! Read commands and `codegraph status` while another process writes the
//! index, as a rebuild or an incremental sync does: it holds the index lease
//! exclusively, and the index state is `building` during a rebuild and stays
//! `current` during a sync. The test plays that process: it takes the
//! exclusive lease of an indexed project, publishes `building` for a rebuild,
//! and keeps the lease while `codegraph` runs.
//!
//! - During a rebuild a read command exits 1 at once and says that another
//!   process is rebuilding the index, rather than calling the build
//!   interrupted and suggesting `codegraph index --force`.
//! - During a sync a read command says on stderr at once that it waits for
//!   the sync, and answers once the lease is free; with `--json` its stdout
//!   is still JSON alone.
//! - `status` names the writer: `State: syncing` or `State: rebuilding`, and
//!   in its JSON `writer` is `"sync"` or `"rebuild"` beside the
//!   `rebuilding: true` it reported before.
//! - A lease times out only once another process holds the lock: when opening
//!   the lock file outlasts the first try and nobody holds it, a read names no
//!   writer, an interrupted build keeps its recovery command, and `status`
//!   reports the index as it is.
//!
//! Every `codegraph` here runs with a private `HOME`, registries of its own,
//! no daemon, no watcher and none of the switches a developer's shell may set.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codegraph_core::IndexPaths;
use codegraph_store::{ExtractionStatus, IndexLease, StatePhase, Store, publish_index_state};
use serde_json::Value;

static NEXT_FIXTURE: AtomicU32 = AtomicU32::new(0);

/// How soon a read command must exit while another process rebuilds the
/// index: far below the 30 s it would wait for the lease.
const BUSY_ANSWER_WITHIN: Duration = Duration::from_secs(2);
/// How soon a read command must say that it waits for a sync. It says so
/// after a 100 ms lease try; the rest is room for a loaded machine.
const NOTE_WITHIN: Duration = Duration::from_secs(5);
/// How long the test keeps the lease after the note, to see the command wait.
const HOLD_AFTER_NOTE: Duration = Duration::from_secs(1);
/// How long one `codegraph` run may take before the test kills it: twice the
/// 30 s a read command may wait for the lease.
const RUN_WATCHDOG: Duration = Duration::from_secs(60);
/// How long the test waits to take a lease of its own.
const LEASE_WAIT: Duration = Duration::from_secs(10);

/// The answer of a read command while another process rebuilds the index,
/// before and after the project path.
const REBUILDING_PREFIX: &str = "another process is rebuilding the CodeGraph index in ";
const REBUILDING_SUFFIX: &str = "; wait for it to finish or try again later";
/// The line a read command writes to stderr while it waits for a sync,
/// before and after the project path.
const SYNC_NOTE_PREFIX: &str = "Another process is syncing the CodeGraph index in ";
const SYNC_NOTE_SUFFIX: &str = "; waiting up to 30 s for it to finish";

/// The mini fixture's source, indexed, in a scratch directory of its own.
struct Fixture {
    base: PathBuf,
    /// `<base>/project`, as an argument.
    project: String,
}

impl Fixture {
    fn indexed(label: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "cg-reads-during-writes-{label}-{}-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let project = base
            .join("project")
            .to_str()
            .expect("a UTF-8 temp path")
            .to_string();
        let fixture = Self { base, project };
        fs::create_dir_all(fixture.base.join("home")).unwrap();
        copy_tree(&mini_fixture(), &fixture.project());
        let init = run(fixture.command(&["init", fixture.project_arg()]));
        assert!(init.status.success(), "init: {}", init.describe());
        assert_eq!(
            Store::extraction_status(&fixture.paths()),
            ExtractionStatus::Current
        );
        fixture
    }

    fn project(&self) -> PathBuf {
        self.base.join("project")
    }

    fn project_arg(&self) -> &str {
        &self.project
    }

    fn paths(&self) -> IndexPaths {
        IndexPaths::resolve(&self.project(), None).expect("the project's index paths")
    }

    /// `codegraph <args>` with the private home, registries of its own, no
    /// daemon and no watcher.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codegraph"));
        command
            .args(args)
            .current_dir(&self.base)
            .env("HOME", self.base.join("home"))
            .env("USERPROFILE", self.base.join("home"))
            .env("XDG_CONFIG_HOME", self.base.join("xdg"))
            .env("HERMES_HOME", self.base.join("hermes"))
            .env("CODEGRAPH_MCP_REGISTRY_DIR", self.base.join("mcp-registry"))
            .env(
                "CODEGRAPH_HTTP_REGISTRY_DIR",
                self.base.join("http-registry"),
            )
            .env("CODEGRAPH_NO_DAEMON", "1")
            .env("CODEGRAPH_NO_WATCH", "1")
            .env_remove("CODEGRAPH_DIR")
            .env_remove("CODEGRAPH_DEBUG")
            .env_remove("CODEGRAPH_MCP_TOOLS")
            .env_remove("APP_CONFIG")
            .env_remove("RUST_LOG")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("ZUNO_HOME")
            .env_remove("APPDATA")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// Play another process that syncs the index: hold its lease
    /// exclusively; the state stays `current`.
    fn sync_elsewhere(&self) -> IndexLease {
        let paths = self.paths();
        let lease =
            IndexLease::acquire_exclusive_existing(&paths, Instant::now() + LEASE_WAIT, || false)
                .expect("hold the index lease the way a sync does");
        assert_eq!(
            Store::extraction_status(&paths),
            ExtractionStatus::Current,
            "the index stays current while a sync holds the lease"
        );
        lease
    }

    /// Play another process that rebuilds the index: hold its lease
    /// exclusively and publish `building`.
    fn rebuild_elsewhere(&self) -> IndexLease {
        let paths = self.paths();
        let lease =
            IndexLease::acquire_exclusive_existing(&paths, Instant::now() + LEASE_WAIT, || false)
                .expect("hold the index lease the way a rebuild does");
        publish_index_state(&paths, &lease, StatePhase::Building).expect("publish building");
        assert!(matches!(
            Store::extraction_status(&paths),
            ExtractionStatus::Building { .. }
        ));
        lease
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn mini_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("codegraph-cli is under crates/")
        .join("codegraph-bench/fixtures/mini")
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let source = entry.path();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&source, &target);
        } else {
            fs::copy(&source, &target).unwrap();
        }
    }
}

/// One finished `codegraph` run.
struct Run {
    status: ExitStatus,
    stdout: String,
    stderr: String,
    took: Duration,
}

impl Run {
    fn describe(&self) -> String {
        format!(
            "{} after {:?}\nstdout:\n{}\nstderr:\n{}",
            self.status, self.took, self.stdout, self.stderr
        )
    }
}

/// Collect everything a child writes to its stdout.
fn drain(mut pipe: impl Read + Send + 'static) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

/// A running `codegraph`, killed if the test ends before it does. Its stderr
/// arrives line by line, so the test can see a line while the run goes on.
struct Running {
    child: Option<Child>,
    started: Instant,
    stdout: Option<JoinHandle<String>>,
    stderr_lines: Receiver<String>,
    stderr: Vec<String>,
}

impl Running {
    fn spawn(mut command: Command) -> Self {
        let started = Instant::now();
        let mut child = command.spawn().expect("spawn codegraph");
        let stdout = drain(child.stdout.take().expect("piped stdout"));
        let stderr = child.stderr.take().expect("piped stderr");
        let (sender, stderr_lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child: Some(child),
            started,
            stdout: Some(stdout),
            stderr_lines,
            stderr: Vec::new(),
        }
    }

    /// The first stderr line `wanted` accepts, if one arrives within
    /// `within` of the start, and how long after the start it came.
    fn stderr_line(&mut self, within: Duration, wanted: impl Fn(&str) -> bool) -> Option<Duration> {
        if self.stderr.iter().any(|line| wanted(line)) {
            return Some(self.started.elapsed());
        }
        loop {
            let left = within.checked_sub(self.started.elapsed())?;
            match self.stderr_lines.recv_timeout(left) {
                Ok(line) => {
                    let found = wanted(&line);
                    self.stderr.push(line);
                    if found {
                        return Some(self.started.elapsed());
                    }
                }
                Err(_) => return None,
            }
        }
    }

    fn is_running(&mut self) -> bool {
        self.child
            .as_mut()
            .expect("the run has not been finished")
            .try_wait()
            .expect("poll codegraph")
            .is_none()
    }

    /// Wait for the run to end. A run longer than [`RUN_WATCHDOG`] is killed
    /// and fails the test.
    fn finish(mut self) -> Run {
        let mut child = self.child.take().expect("the run has not been finished");
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll codegraph") {
                break status;
            }
            if self.started.elapsed() > RUN_WATCHDOG {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "codegraph ran for more than {RUN_WATCHDOG:?}\nstderr:\n{}",
                    self.stderr.join("\n")
                );
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let took = self.started.elapsed();
        let stdout = self
            .stdout
            .take()
            .expect("stdout is drained once")
            .join()
            .expect("read stdout");
        // The child has exited, so its stderr reader ends once it has sent
        // every line.
        while let Ok(line) = self.stderr_lines.recv_timeout(Duration::from_secs(5)) {
            self.stderr.push(line);
        }
        Run {
            status,
            stdout,
            stderr: self.stderr.join("\n"),
            took,
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn run(command: Command) -> Run {
    Running::spawn(command).finish()
}

/// The one `Error: ` line that ends stderr, without its prefix.
fn error_body(run: &Run) -> &str {
    let lines: Vec<&str> = run
        .stderr
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let errors: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| line.starts_with("Error: "))
        .collect();
    assert!(
        errors.len() == 1 && lines.last() == errors.first(),
        "stderr must end with its only error line:\n{}",
        run.stderr
    );
    &errors[0]["Error: ".len()..]
}

/// `named` is the path of `project`.
#[track_caller]
fn assert_names_project(named: &str, project: &Path, line: &str) {
    assert_eq!(
        fs::canonicalize(named).ok(),
        Some(fs::canonicalize(project).expect("canonicalize the project")),
        "the line must name the project: {line}"
    );
}

/// Whether `line` is the note a read command writes while it waits for a
/// sync of `project`.
fn is_sync_note(line: &str, project: &Path) -> bool {
    line.strip_prefix(SYNC_NOTE_PREFIX)
        .and_then(|rest| rest.strip_suffix(SYNC_NOTE_SUFFIX))
        .is_some_and(|named| fs::canonicalize(named).ok() == fs::canonicalize(project).ok())
}

/// The read commands, by the way they open the index: `search` opens the
/// store, `explore` the engine the MCP tools answer with.
const READ_COMMANDS: [&[&str]; 2] = [&["search", "runDemo"], &["explore", "runDemo"]];

#[test]
fn a_read_command_says_at_once_that_another_process_is_rebuilding_the_index() {
    for args in READ_COMMANDS {
        let fixture = Fixture::indexed("rebuild");
        let project = fixture.project();
        let lease = fixture.rebuild_elsewhere();
        let mut command_args = args.to_vec();
        command_args.extend(["-p", fixture.project_arg()]);

        let run = run(fixture.command(&command_args));
        drop(lease);

        eprintln!("{args:?} during a rebuild ended after {:?}", run.took);
        assert!(
            run.status.code() == Some(1) && run.took < BUSY_ANSWER_WITHIN,
            "{args:?} must exit 1 within {BUSY_ANSWER_WITHIN:?} while another process rebuilds \
             the index: {}",
            run.describe()
        );
        assert_eq!(run.stdout, "", "{args:?} prints nothing on stdout");
        let body = error_body(&run);
        let named = body
            .strip_prefix(REBUILDING_PREFIX)
            .and_then(|rest| rest.strip_suffix(REBUILDING_SUFFIX))
            .unwrap_or_else(|| {
                panic!("{args:?} must say that another process is rebuilding the index: {body}")
            });
        assert_names_project(named, &project, body);
    }
}

#[test]
fn a_read_command_says_that_it_waits_for_another_processs_sync_then_answers() {
    let cases: [(&[&str], bool); 3] = [
        (&["search", "runDemo"], false),
        (&["search", "runDemo", "--json"], true),
        (&["explore", "runDemo"], false),
    ];
    for (args, json_output) in cases {
        let fixture = Fixture::indexed("sync");
        let project = fixture.project();
        let lease = fixture.sync_elsewhere();
        let mut command_args = args.to_vec();
        command_args.extend(["-p", fixture.project_arg()]);

        let mut running = Running::spawn(fixture.command(&command_args));
        let noted = running.stderr_line(NOTE_WITHIN, |line| is_sync_note(line, &project));
        let noted = noted.unwrap_or_else(|| {
            panic!(
                "{args:?} must say on stderr within {NOTE_WITHIN:?} that it waits for another \
                 process's sync of the index; stderr so far:\n{}",
                running.stderr.join("\n")
            )
        });
        eprintln!("{args:?} noted the sync after {noted:?}");
        std::thread::sleep(HOLD_AFTER_NOTE);
        assert!(
            running.is_running(),
            "{args:?} waits for the lease while the sync holds it; stderr:\n{}",
            running.stderr.join("\n")
        );
        drop(lease);
        let run = running.finish();

        eprintln!("{args:?} answered after {:?}", run.took);
        assert!(
            run.status.success(),
            "{args:?} answers once the sync is done: {}",
            run.describe()
        );
        assert!(
            run.stdout.contains("runDemo"),
            "{args:?} answers with runDemo: {}",
            run.describe()
        );
        if json_output {
            let parsed: Value = serde_json::from_str(&run.stdout).unwrap_or_else(|error| {
                panic!("{args:?}: stdout is not JSON ({error}):\n{}", run.stdout)
            });
            assert!(parsed.is_array(), "{args:?}: {parsed}");
        }
    }
}

/// `status` and `status --json` while `hold` plays another process writing
/// the index: the text's `State:` line and the JSON.
fn status_while(fixture: &Fixture, hold: impl FnOnce(&Fixture) -> IndexLease) -> (String, Value) {
    let lease = hold(fixture);
    let text = run(fixture.command(&["status", fixture.project_arg()]));
    let json = run(fixture.command(&["status", "--json", fixture.project_arg()]));
    drop(lease);
    assert!(text.status.success(), "status: {}", text.describe());
    assert!(json.status.success(), "status --json: {}", json.describe());
    let state = text
        .stdout
        .lines()
        .find(|line| line.starts_with("State:"))
        .unwrap_or_else(|| panic!("status prints a State line: {}", text.describe()))
        .to_string();
    let value = serde_json::from_str(json.stdout.trim())
        .unwrap_or_else(|error| panic!("status --json is JSON ({error}): {}", json.describe()));
    (state, value)
}

#[test]
fn status_names_the_sync_or_the_rebuild_that_holds_the_index() {
    let fixture = Fixture::indexed("status");
    for (hold, state, writer) in [
        (
            Fixture::sync_elsewhere as fn(&Fixture) -> IndexLease,
            "State:   syncing",
            "sync",
        ),
        (Fixture::rebuild_elsewhere, "State:   rebuilding", "rebuild"),
    ] {
        let (text, json) = status_while(&fixture, hold);
        assert_eq!(text, state, "status --json: {json}");
        assert_eq!(json["writer"], writer, "{json}");
        // The fields status gave before keep their values: the index is busy.
        assert_eq!(json["rebuilding"], true, "{json}");
        assert_eq!(json["initialized"], false, "{json}");
        assert_eq!(json["extractionStatus"], Value::Null, "{json}");
        assert_eq!(json["extractionStatusDetail"], "rebuilding", "{json}");
    }
}

/// Opening the lock file takes longer than a read's first lease try, as on a
/// slow or network disk, while no process holds the lock. The test build's
/// lease seam (`shared-handle-opened`) stops each shared acquisition of
/// `codegraph` after it opened the lock and before it tries it; the test lets
/// the first one's deadline pass there (`P`) and lets any later one go on at
/// once (`R`).
struct SlowLockOpen {
    address: SocketAddr,
    arrivals: Arc<AtomicUsize>,
}

impl SlowLockOpen {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the lease barrier");
        let address = listener.local_addr().expect("the lease barrier's address");
        let arrivals = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&arrivals);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut marker = [0_u8; 1];
                if stream.read_exact(&mut marker).is_err() || marker[0] == b'C' {
                    return;
                }
                assert_eq!(marker[0], b'h', "a shared acquisition stops after its open");
                let release = if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                    b'P'
                } else {
                    b'R'
                };
                let _ = stream.write_all(&[release]);
            }
        });
        Self { address, arrivals }
    }

    fn command(&self, fixture: &Fixture, args: &[&str]) -> Command {
        let mut command = fixture.command(args);
        command
            .env(
                "CODEGRAPH_TEST_LEASE_BARRIER_ADDR",
                self.address.to_string(),
            )
            .env(
                "CODEGRAPH_TEST_LEASE_BARRIER_CHECKPOINT",
                "shared-handle-opened",
            );
        command
    }

    /// How many shared acquisitions reached the seam.
    fn arrivals(&self) -> usize {
        self.arrivals.load(Ordering::SeqCst)
    }
}

impl Drop for SlowLockOpen {
    fn drop(&mut self) {
        if let Ok(mut stop) = TcpStream::connect(self.address) {
            let _ = stop.write_all(b"C");
        }
    }
}

#[test]
fn a_read_command_names_no_writer_when_opening_the_lock_outlasts_its_first_try() {
    for args in READ_COMMANDS {
        let fixture = Fixture::indexed("slow-open");
        let slow = SlowLockOpen::start();
        let mut command_args = args.to_vec();
        command_args.extend(["-p", fixture.project_arg()]);

        let run = run(slow.command(&fixture, &command_args));

        assert!(
            slow.arrivals() >= 1,
            "{args:?} opens the lock through the seam"
        );
        assert!(
            run.status.success() && run.stdout.contains("runDemo"),
            "{args:?} answers: {}",
            run.describe()
        );
        assert!(
            !run.stderr.contains("Another process is"),
            "{args:?}: no process holds the lock, so no writer is named: {}",
            run.describe()
        );
    }
}

#[test]
fn an_interrupted_build_keeps_its_recovery_command_when_opening_the_lock_outlasts_the_probe() {
    for args in READ_COMMANDS {
        let fixture = Fixture::indexed("slow-open-interrupted");
        // A rebuild that stopped after it published `building`, as one killed
        // there does: the state stays `building` and nobody holds the lock.
        drop(fixture.rebuild_elsewhere());
        let slow = SlowLockOpen::start();
        let mut command_args = args.to_vec();
        command_args.extend(["-p", fixture.project_arg()]);

        let run = run(slow.command(&fixture, &command_args));

        assert!(
            slow.arrivals() >= 1,
            "{args:?} probes the lock through the seam"
        );
        assert_eq!(run.status.code(), Some(1), "{args:?}: {}", run.describe());
        let body = error_body(&run);
        assert!(
            body.starts_with("CodeGraph index build was interrupted in ")
                && body.contains("Run `codegraph index --force "),
            "{args:?} calls the build interrupted and names its recovery command: {body}"
        );
    }
}

#[test]
fn status_names_no_writer_when_opening_the_lock_outlasts_its_wait() {
    let fixture = Fixture::indexed("slow-open-status");
    let quick = run(fixture.command(&["status", "--json", fixture.project_arg()]));
    assert!(
        quick.status.success(),
        "status --json: {}",
        quick.describe()
    );
    let expected: Value = serde_json::from_str(quick.stdout.trim()).expect("status --json");
    assert_eq!(expected["initialized"], true, "{expected}");

    let slow = SlowLockOpen::start();
    let run = run(slow.command(&fixture, &["status", "--json", fixture.project_arg()]));

    assert!(
        slow.arrivals() >= 1,
        "status opens the lock through the seam"
    );
    assert!(run.status.success(), "status --json: {}", run.describe());
    let answered: Value = serde_json::from_str(run.stdout.trim())
        .unwrap_or_else(|error| panic!("status --json is JSON ({error}): {}", run.describe()));
    assert_eq!(
        answered, expected,
        "no process holds the lock, so status reports the index as it is"
    );
}
