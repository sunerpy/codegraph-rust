//! The read commands leave an index's database as it was: `status --json`,
//! `search`, `callers`, `node` and `explore` over an indexed project answer,
//! and afterwards `codegraph.db` holds the same bytes with the same
//! modification time, with no `-wal`, `-shm` or `-journal` beside it.
//!
//! `status` reads the database through a connection that never opens its
//! log, and still reports the journal mode the database records, in
//! `--json` and on the `Journal:` line: `wal` for an index CodeGraph wrote,
//! and SQLite's own name, `delete`, for one switched to a rollback journal.
//! A sync refuses a `-wal` that is not a regular file and leaves it there.
//!
//! Every `codegraph` here runs with a private `HOME`, registries of its own,
//! no daemon and no watcher.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use codegraph_core::IndexPaths;

static NEXT_FIXTURE: AtomicU32 = AtomicU32::new(0);

/// The mini fixture's source, indexed, in a scratch directory of its own.
struct Fixture {
    base: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn indexed() -> Self {
        let base = std::env::temp_dir().join(format!(
            "cg-read-in-place-{}-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let project = base.join("project");
        fs::create_dir_all(base.join("home")).unwrap();
        copy_tree(&mini_fixture(), &project);
        let fixture = Self { base, project };
        let init = fixture.run(&["init", fixture.project_arg()]);
        assert!(init.status.success(), "init: {}", describe(&init));
        fixture
    }

    fn project_arg(&self) -> &str {
        self.project.to_str().expect("a UTF-8 temp path")
    }

    fn db(&self) -> PathBuf {
        IndexPaths::resolve(&self.project, None)
            .expect("the project's index paths")
            .current_db()
    }

    /// `codegraph <args>` with the private home, registries of its own, no
    /// daemon and no watcher.
    fn run(&self, args: &[&str]) -> Output {
        self.command(args)
            .output()
            .expect("run the codegraph binary")
    }

    /// [`Self::run`], killed and failed once `limit` has passed: a command
    /// that waited on a FIFO would never return.
    #[cfg(unix)]
    fn run_within(&self, args: &[&str], limit: std::time::Duration) -> Output {
        let out = self.base.join("run.stdout");
        let err = self.base.join("run.stderr");
        let mut child = self
            .command(args)
            .stdout(fs::File::create(&out).unwrap())
            .stderr(fs::File::create(&err).unwrap())
            .spawn()
            .expect("start the codegraph binary");
        let deadline = std::time::Instant::now() + limit;
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll codegraph") {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{args:?} did not finish within {limit:?}");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        Output {
            status,
            stdout: fs::read(&out).unwrap(),
            stderr: fs::read(&err).unwrap(),
        }
    }

    /// The journal mode `status --json` reports and the one the human
    /// output's `Journal:` line names, for a current index.
    fn status_journal_modes(&self) -> (String, String) {
        let json = self.run(&["status", self.project_arg(), "--json"]);
        assert!(json.status.success(), "status --json: {}", describe(&json));
        let status: serde_json::Value =
            serde_json::from_slice(&json.stdout).expect("status --json prints JSON");
        assert_eq!(status["extractionStatus"], "current", "{}", describe(&json));
        let reported = status["journalMode"]
            .as_str()
            .unwrap_or_else(|| panic!("status --json reports no journalMode: {}", describe(&json)))
            .to_string();
        let text = self.run(&["status", self.project_arg()]);
        assert!(text.status.success(), "status: {}", describe(&text));
        let stdout = String::from_utf8_lossy(&text.stdout);
        let shown = stdout
            .lines()
            .find_map(|line| line.trim().strip_prefix("Journal:"))
            .unwrap_or_else(|| panic!("status shows no Journal line: {}", describe(&text)))
            .trim()
            .to_string();
        (reported, shown)
    }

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
            .stdin(Stdio::null());
        command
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
        .join("codegraph-bench")
        .join("fixtures")
        .join("mini")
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

fn describe(output: &Output) -> String {
    format!(
        "{}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout).trim(),
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

fn sidecar(db: &Path, suffix: &str) -> PathBuf {
    let mut path = db.as_os_str().to_os_string();
    path.push(suffix);
    PathBuf::from(path)
}

fn modified(path: &Path) -> SystemTime {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .unwrap_or_else(|error| panic!("the modification time of {}: {error}", path.display()))
}

#[test]
fn read_commands_leave_the_database_bytes_and_modification_time_as_they_were() {
    let fixture = Fixture::indexed();
    let db = fixture.db();
    let bytes = fs::read(&db).expect("read the database");
    let mtime = modified(&db);
    let project = fixture.project_arg();

    for (args, answers) in [
        (
            vec!["status", project, "--json"],
            "\"extractionStatus\":\"current\"",
        ),
        (vec!["search", "add", "-p", project], "add"),
        (vec!["callers", "add", "-p", project], "increment"),
        (vec!["node", "Counter", "-p", project], "Counter"),
        (
            vec!["explore", "how does Counter add", "-p", project],
            "add",
        ),
    ] {
        let output = fixture.run(&args);
        let stdout = String::from_utf8_lossy(&output.stdout).replace(": ", ":");
        assert!(
            output.status.success() && stdout.contains(answers),
            "{args:?} answers with {answers:?}: {}",
            describe(&output)
        );
        assert!(
            fs::read(&db).expect("read the database") == bytes,
            "{args:?} changed the database's bytes"
        );
        assert_eq!(modified(&db), mtime, "{args:?}: the modification time");
        for suffix in ["-wal", "-shm", "-journal"] {
            let left = sidecar(&db, suffix);
            assert!(
                fs::symlink_metadata(&left).is_err(),
                "{args:?} left {}",
                left.display()
            );
        }
    }
}

/// An index CodeGraph wrote is a write-ahead-log database, and `status` says
/// so in both outputs.
#[test]
fn status_reports_a_write_ahead_log_index_as_wal() {
    let fixture = Fixture::indexed();
    assert_eq!(
        fixture.status_journal_modes(),
        ("wal".to_string(), "wal".to_string())
    );
}

/// A current index whose database was switched to a rollback journal, which
/// leaves its rows, binding and stamp as they were, is reported with the mode
/// SQLite reports for such a database, `delete`.
#[test]
fn status_reports_a_rollback_journal_index_as_delete() {
    let fixture = Fixture::indexed();
    let db = fixture.db();
    let conn = rusqlite::Connection::open(&db).expect("open the database");
    let mode: String = conn
        .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
        .expect("switch the database to a rollback journal");
    assert_eq!(mode, "delete");
    drop(conn);
    let header = fs::read(&db).expect("read the database");
    assert_eq!(
        (header[18], header[19]),
        (1, 1),
        "a rollback-journal database's format bytes"
    );
    for suffix in ["-wal", "-shm", "-journal"] {
        let left = sidecar(&db, suffix);
        assert!(
            fs::symlink_metadata(&left).is_err(),
            "the switch left {}",
            left.display()
        );
    }

    assert_eq!(
        fixture.status_journal_modes(),
        ("delete".to_string(), "delete".to_string())
    );
}

/// A sync refuses a `-wal` beside the database that is not a regular file, a
/// FIFO here: its schema check reads a log with the frames it holds, and that
/// read refuses anything but a regular file. The sync exits 1, says what it
/// found, and leaves the FIFO and the database as they were.
#[cfg(unix)]
#[test]
fn a_sync_beside_a_log_that_is_not_a_regular_file_refuses_it() {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::FileTypeExt as _;

    let fixture = Fixture::indexed();
    let db = fixture.db();
    let wal = sidecar(&db, "-wal");
    let name = std::ffi::CString::new(wal.as_os_str().as_bytes()).expect("a path with no NUL");
    // SAFETY: mkfifo(3) with a NUL-terminated path that outlives the call.
    let made = unsafe { libc::mkfifo(name.as_ptr(), 0o600) };
    assert_eq!(
        made,
        0,
        "mkfifo {}: {}",
        wal.display(),
        std::io::Error::last_os_error()
    );
    // A source change, so the sync has a file to write.
    let source = fixture.project.join("src").join("math.ts");
    let mut text = fs::read_to_string(&source).expect("read a source file");
    text.push_str("\n// changed\n");
    fs::write(&source, text).expect("change a source file");
    let bytes = fs::read(&db).expect("read the database");

    let sync = fixture.run_within(
        &["sync", fixture.project_arg()],
        std::time::Duration::from_secs(120),
    );
    let fifo_left = fs::symlink_metadata(&wal).is_ok_and(|metadata| metadata.file_type().is_fifo());
    let database_kept = fs::read(&db).expect("read the database") == bytes;

    // (exit code, names what it found, FIFO left, database unchanged)
    assert_eq!(
        (
            sync.status.code(),
            String::from_utf8_lossy(&sync.stderr).contains("not a regular file"),
            fifo_left,
            database_kept,
        ),
        (Some(1), true, true, true),
        "{}",
        describe(&sync)
    );
}
