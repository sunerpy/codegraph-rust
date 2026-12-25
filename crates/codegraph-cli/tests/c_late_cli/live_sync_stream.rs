//! A direct `serve --mcp` session's watcher syncs a source edit while another
//! writer appends to a log at the project root every 100 ms: events the index
//! keeps nothing of do not postpone the sync an edit owes. The index it leaves
//! is the one a fresh `init` of the same sources builds.
//!
//! Every `codegraph` here runs with a private `HOME`, registries of its own
//! and no daemon.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codegraph_bench::oracle::{canonicalize_db, diff_canonical};
use codegraph_core::IndexPaths;

const APP_TS: &str = "export function boot(): number {\n  return 1;\n}\n";
const EDITED_APP_TS: &str = "export function boot(): number {\n  return 1;\n}\n\nexport function streamed(): number {\n  return boot() + 1;\n}\n";

/// How long the session may take to sync an edit on a loaded runner while
/// the log is written. The writer runs the whole time, so a sync seen at all
/// is a sync it did not postpone.
const SYNCED_WITHIN: Duration = Duration::from_secs(20);

/// A scratch directory holding a home and registries of its own, and the
/// projects under it.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "cg-live-sync-stream-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(path.join("home")).unwrap();
        Self(path)
    }

    /// A project called `name` holding `files`.
    fn project(&self, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let project = self.0.join(name);
        for (relative, contents) in files {
            let path = project.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
        }
        project
    }

    /// `codegraph <args>` with the scratch home and registries and no daemon.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codegraph"));
        command
            .args(args)
            .current_dir(&self.0)
            .env("HOME", self.0.join("home"))
            .env("USERPROFILE", self.0.join("home"))
            .env("XDG_CONFIG_HOME", self.0.join("xdg"))
            .env("HERMES_HOME", self.0.join("hermes"))
            .env("CODEGRAPH_MCP_REGISTRY_DIR", self.0.join("mcp-registry"))
            .env("CODEGRAPH_HTTP_REGISTRY_DIR", self.0.join("http-registry"))
            .env("CODEGRAPH_NO_DAEMON", "1")
            .env_remove("CODEGRAPH_NO_WATCH")
            .env_remove("CODEGRAPH_WATCH_DEBOUNCE_MS")
            .env_remove("CODEGRAPH_DIR")
            .env_remove("CODEGRAPH_DEBUG")
            .env_remove("CODEGRAPH_MCP_TOOLS")
            .env_remove("APP_CONFIG")
            .env_remove("RUST_LOG")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("ZUNO_HOME")
            .env_remove("APPDATA");
        command
    }

    #[track_caller]
    fn init(&self, project: &Path) {
        let output = self
            .command(&["init", project.to_str().expect("a UTF-8 temp path")])
            .env("CODEGRAPH_NO_WATCH", "1")
            .stdin(Stdio::null())
            .output()
            .expect("run codegraph init");
        assert!(output.status.success(), "init: {}", describe(&output));
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn describe(output: &Output) -> String {
    format!(
        "{}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// A direct `serve --mcp` session in `project`, with every line it logged.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    log: Arc<Mutex<Vec<String>>>,
    readers: Vec<JoinHandle<()>>,
}

impl Session {
    fn start(scratch: &Scratch, project: &Path) -> Self {
        let mut child = scratch
            .command(&["serve", "--mcp"])
            .current_dir(project)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn serve --mcp");
        let log = Arc::new(Mutex::new(Vec::new()));
        let stderr = child.stderr.take().expect("serve stderr");
        let sink = Arc::clone(&log);
        let stderr_reader = thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                sink.lock().unwrap().push(line);
            }
        });
        let mut stdout = child.stdout.take().expect("serve stdout");
        let stdout_reader = thread::spawn(move || {
            let _ = std::io::copy(&mut stdout, &mut std::io::sink());
        });
        let stdin = child.stdin.take();
        let mut session = Self {
            child,
            stdin,
            log,
            readers: vec![stderr_reader, stdout_reader],
        };
        session.send(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"live-sync-stream","version":"0"}}}"#,
        );
        session.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        session
    }

    fn send(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("the session's stdin is open");
        stdin.write_all(line.as_bytes()).expect("write a request");
        stdin.write_all(b"\n").expect("end the request");
        stdin.flush().expect("flush the request");
    }

    fn lines(&self) -> usize {
        self.log.lock().unwrap().len()
    }

    /// Whether a line logged after the first `from` says the watcher synced
    /// at least one file.
    fn synced_since(&self, from: usize) -> bool {
        self.log.lock().unwrap()[from..]
            .iter()
            .any(|line| line.contains("auto-synced") && !line.contains("auto-synced 0 file"))
    }

    #[track_caller]
    fn wait_for(&self, what: &str, within: Duration, mut done: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + within;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "{what} within {within:?}; the session logged:\n{}",
                self.log.lock().unwrap().join("\n")
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Close stdin, which ends the session, and wait for it to exit.
    fn finish(mut self) -> Vec<String> {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(60);
        while self.child.try_wait().expect("poll the session").is_none() {
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                panic!(
                    "the session did not exit within 60 s of its stdin closing; it logged:\n{}",
                    self.log.lock().unwrap().join("\n")
                );
            }
            thread::sleep(Duration::from_millis(50));
        }
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
        self.log.lock().unwrap().clone()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Another writer appending a line to `path` every 100 ms until stopped.
struct LogWriter {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<usize>>,
}

impl LogWriter {
    fn start(path: PathBuf) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            let mut writes = 0;
            while !stopped.load(Ordering::SeqCst) {
                let mut log = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .expect("open the log");
                writeln!(log, "line {writes}").expect("append to the log");
                drop(log);
                writes += 1;
                thread::sleep(Duration::from_millis(100));
            }
            writes
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }

    /// Stop writing; how many lines were written.
    fn stop(mut self) -> usize {
        self.stop.store(true, Ordering::SeqCst);
        self.thread
            .take()
            .expect("the writer runs")
            .join()
            .expect("the writer ends")
    }
}

impl Drop for LogWriter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn index_db(project: &Path) -> PathBuf {
    IndexPaths::resolve(project, None)
        .expect("the project's index paths")
        .current_db()
}

#[test]
fn a_log_written_at_the_root_does_not_postpone_the_sync_of_an_edit() {
    let scratch = Scratch::new();
    let project = scratch.project("live", &[("src/app.ts", APP_TS)]);
    scratch.init(&project);
    let session = Session::start(&scratch, &project);
    session.wait_for(
        "the session starts its watcher",
        Duration::from_secs(60),
        |session| {
            session
                .log
                .lock()
                .unwrap()
                .iter()
                .any(|line| line.contains("file watcher active"))
        },
    );
    // The watcher syncs edits once an edit made now reaches a sync: the
    // start's catch-up is over by then.
    let mut canary = String::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    for round in 1.. {
        canary = format!("export const canary = {round};\n");
        let from = session.lines();
        fs::write(project.join("src/canary.ts"), &canary).unwrap();
        thread::sleep(Duration::from_millis(500));
        if session.synced_since(from) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the watcher never synced the canary edit; the session logged:\n{}",
            session.log.lock().unwrap().join("\n")
        );
    }

    let writer = LogWriter::start(project.join("notes.log"));
    // The log is being written before the edit.
    thread::sleep(Duration::from_millis(500));
    let from = session.lines();
    fs::write(project.join("src/app.ts"), EDITED_APP_TS).unwrap();
    session.wait_for(
        "the edit syncs while the log is written",
        SYNCED_WITHIN,
        |session| session.synced_since(from),
    );
    let writes = writer.stop();
    let log = session.finish();
    assert!(writes > 0, "the log was written");

    let fresh = scratch.project(
        "fresh",
        &[
            ("src/app.ts", EDITED_APP_TS),
            ("src/canary.ts", canary.as_str()),
            (
                "notes.log",
                &fs::read_to_string(project.join("notes.log")).unwrap(),
            ),
        ],
    );
    scratch.init(&fresh);
    let expected = canonicalize_db(&index_db(&fresh)).expect("canonicalize the fresh index");
    let actual = canonicalize_db(&index_db(&project)).expect("canonicalize the synced index");
    if let Err(diff) = diff_canonical(&expected, &actual, None) {
        panic!(
            "the synced index differs from a fresh one:\n{diff}\nthe session logged:\n{}",
            log.join("\n")
        );
    }
}
