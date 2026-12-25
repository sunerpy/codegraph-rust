//! What `codegraph` says when SQLite cannot open or read a project's index
//! database, and that the step it names works.
//!
//! - A database this process may not open (mode 000) ends a read command with
//!   SQLite's code name (`SQLITE_CANTOPEN`, or `SQLITE_PERM`) and what to
//!   check; once the mode is back, the same command answers.
//! - A database SQLite cannot read (a text file in its place, `SQLITE_NOTADB`;
//!   damaged pages, `SQLITE_CORRUPT`) names the only recovery that works on
//!   such a namespace: remove the database files and both index-state slots,
//!   then `codegraph init`. The test runs the command the hint prints; a read
//!   command then answers, and the user's `config.toml` and `codegraph.json`
//!   in the index directory are still there, unchanged. An index directory
//!   `CODEGRAPH_DIR` names is named in that command too, so it works where
//!   `CODEGRAPH_DIR` is not set.
//! - `codegraph index --force` and `uninit --force`, which refuse such a
//!   database, print the same hint.
//! - An MCP `tools/call` meeting the same database answers `isError` with the
//!   same hint and asks the agent to retry once, then tell the user. When the
//!   hint names files to remove, the answer says that removing them is the
//!   user's decision. In the default daemon mode, where the project's daemon
//!   refuses to start on such a database, the call says the same.
//! - The hint goes to stderr only: with `--json`, stdout stays empty.
//!
//! Every `codegraph` here runs with a private `HOME`, registries of its own
//! and none of the switches a developer's shell may set; all but the daemon
//! mode case run with no daemon and no watcher.

use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use codegraph_core::IndexPaths;
use codegraph_store::{ExtractionStatus, Store};
use serde_json::{Value, json};

static NEXT_FIXTURE: AtomicU32 = AtomicU32::new(0);

/// How long the test waits for one MCP reply.
const REPLY_WITHIN: Duration = Duration::from_secs(60);

/// What a database this process may not open says to check.
const CANTOPEN_HINT: &str = "SQLITE_CANTOPEN: Check that the folder exists and that you can read and write it, and that no other program (a backup or antivirus scan, say) holds the file open.";
/// The same, where the platform reports the mode as `SQLITE_PERM`.
const PERM_HINT: &str =
    "SQLITE_PERM: Check that you can read and write the database file and its folder.";
/// What an MCP open failure SQLite reported asks the agent to do.
const RETRY_ONCE: &str = "Retry the call once; if it fails again, stop using CodeGraph for this and tell the user the message above.";
/// What an MCP answer whose hint names files to remove says about them.
const USER_DECIDES: &str =
    "Removing those files is the user's decision: do not run that command yourself.";

/// A user's `config.toml` in the index directory.
const USER_CONFIG: &str = "[app]\nname = \"mini\"\n\n[indexing]\nexclude = [\"vendor/\"]\n";
/// A user's `codegraph.json` in the index directory.
const USER_EXTENSIONS: &str = "{\"extensions\":{}}\n";

/// The recovery of a namespace whose database SQLite cannot read: the
/// sentence CodeGraph gives for a current namespace whose database is gone.
/// It removes the database, its two SQLite sidecars and both index-state
/// slots, and keeps the index directory and everything else in it.
fn damaged_recovery(paths: &IndexPaths) -> String {
    let db = paths.current_db();
    let [slot0, slot1] = paths.state_slots();
    let files = [
        db.clone(),
        PathBuf::from(format!("{}-wal", db.display())),
        PathBuf::from(format!("{}-shm", db.display())),
        slot0,
        slot1,
    ]
    .iter()
    .map(|file| format!("\"{}\"", file.display()))
    .collect::<Vec<_>>()
    .join(" ");
    // `codegraph init` builds the index in a directory other than the
    // default only when it is told the directory's name.
    let name = paths
        .current_root()
        .file_name()
        .and_then(OsStr::to_str)
        .expect("a UTF-8 index directory name");
    let init_env = if name == ".codegraph" {
        String::new()
    } else {
        format!("CODEGRAPH_DIR=\"{name}\" ")
    };
    format!(
        "no CodeGraph CLI command can recover this externally damaged namespace. After confirming no CodeGraph process is using it, run `rm -f -- {files} && {init_env}codegraph init \"{}\"`.",
        paths.project().display()
    )
}

fn notadb_hint(paths: &IndexPaths) -> String {
    format!(
        "SQLITE_NOTADB: The file is not a SQLite database; {}",
        damaged_recovery(paths)
    )
}

fn corrupt_hint(paths: &IndexPaths) -> String {
    format!(
        "SQLITE_CORRUPT: The database is damaged; {}",
        damaged_recovery(paths)
    )
}

/// The mini fixture's source, indexed, in a scratch directory of its own.
struct Fixture {
    base: PathBuf,
    /// `<base>/project`, as an argument.
    project: String,
    /// The `CODEGRAPH_DIR` every `codegraph` here runs with, if any.
    codegraph_dir: Option<&'static str>,
}

impl Fixture {
    fn indexed(label: &str) -> Self {
        Self::indexed_in(label, None)
    }

    /// [`Self::indexed`], with `CODEGRAPH_DIR` set to `codegraph_dir`.
    fn indexed_in(label: &str, codegraph_dir: Option<&'static str>) -> Self {
        let base = std::env::temp_dir().join(format!(
            "cg-db-open-errors-{label}-{}-{}-{}",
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
        let fixture = Self {
            base,
            project,
            codegraph_dir,
        };
        fs::create_dir_all(fixture.base.join("home")).unwrap();
        copy_tree(&mini_fixture(), &fixture.project());
        fixture.init(fixture.project_arg());
        fixture
    }

    fn project(&self) -> PathBuf {
        self.base.join("project")
    }

    fn project_arg(&self) -> &str {
        &self.project
    }

    fn paths(&self) -> IndexPaths {
        IndexPaths::resolve(&self.project(), self.codegraph_dir).expect("the project's index paths")
    }

    fn db(&self) -> PathBuf {
        self.paths().current_db()
    }

    /// `codegraph init <project>`, which must succeed and leave the index
    /// current.
    fn init(&self, project: &str) {
        let init = self.run(&["init", project]);
        assert!(init.status.success(), "init: {}", describe(&init));
        assert_eq!(
            Store::extraction_status(&self.paths()),
            ExtractionStatus::Current
        );
    }

    /// `codegraph <args>` with the private home, registries of its own, no
    /// daemon and no watcher.
    fn command(&self, args: &[&str]) -> Command {
        self.command_of(OsStr::new(env!("CARGO_BIN_EXE_codegraph")), args)
    }

    /// `program <args>` in the environment of [`Self::command`], with the
    /// fixture's `CODEGRAPH_DIR`, if any.
    fn command_of(&self, program: &OsStr, args: &[&str]) -> Command {
        let mut command = Command::new(program);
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
            .env_remove("CODEGRAPH_MCP_AUTO_INIT")
            .env_remove("APP_CONFIG")
            .env_remove("RUST_LOG")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("ZUNO_HOME")
            .env_remove("APPDATA")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(codegraph_dir) = self.codegraph_dir {
            command.env("CODEGRAPH_DIR", codegraph_dir);
        }
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("run codegraph")
    }

    /// `codegraph search add -p <project>`.
    fn search(&self) -> Output {
        self.run(&["search", "add", "-p", self.project_arg()])
    }

    /// A read command that answers: exit 0 with the fixture's `add`.
    #[track_caller]
    fn assert_search_answers(&self, after: &str) {
        let search = self.search();
        assert!(
            search.status.success() && stdout(&search).contains("add"),
            "search after {after}: {}",
            describe(&search)
        );
    }

    /// A read command that fails: exit 1 with `hint` on stderr and nothing on
    /// stdout.
    #[track_caller]
    fn assert_search_fails_with(&self, hints: &[&str]) -> String {
        let search = self.search();
        assert_eq!(search.status.code(), Some(1), "{}", describe(&search));
        let stderr = stderr(&search);
        assert!(
            hints.iter().any(|hint| stderr.contains(hint)),
            "stderr names none of {hints:#?}:\n{}",
            describe(&search)
        );
        assert!(stdout(&search).is_empty(), "{}", describe(&search));
        stderr
    }

    /// The text of one MCP `codegraph_search` call's result, which must be an
    /// error.
    #[track_caller]
    fn mcp_search_error(&self) -> String {
        let result = McpSession::start(self).search(self.project_arg());
        assert_eq!(result["isError"], json!(true), "{result}");
        result["content"]
            .as_array()
            .expect("content")
            .iter()
            .filter_map(|item| item["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// A `config.toml` and a `codegraph.json` of the user's in the index
    /// directory.
    fn write_user_config(&self) {
        let paths = self.paths();
        fs::write(paths.config_toml(), USER_CONFIG).unwrap();
        fs::write(paths.extension_config(), USER_EXTENSIONS).unwrap();
    }

    /// The user's files are still in the index directory, unchanged.
    #[track_caller]
    fn assert_user_config_kept(&self) {
        let paths = self.paths();
        assert_eq!(
            fs::read_to_string(paths.config_toml()).ok().as_deref(),
            Some(USER_CONFIG),
            "config.toml after the recovery"
        );
        assert_eq!(
            fs::read_to_string(paths.extension_config()).ok().as_deref(),
            Some(USER_EXTENSIONS),
            "codegraph.json after the recovery"
        );
    }

    /// Run the command `stderr`'s hint names, with this build's `codegraph`
    /// first on `PATH` and no `CODEGRAPH_DIR`, so the command has to name a
    /// directory other than the default itself; it must succeed.
    #[track_caller]
    fn run_named_recovery(&self, stderr: &str) {
        let command = stderr
            .split_once("run `")
            .and_then(|(_, rest)| rest.split_once("`."))
            .map(|(command, _)| command)
            .unwrap_or_else(|| panic!("no command in:\n{stderr}"));
        let bin_dir = Path::new(env!("CARGO_BIN_EXE_codegraph"))
            .parent()
            .expect("the binary's folder");
        let path = std::env::join_paths(std::iter::once(bin_dir.to_path_buf()).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))
        .expect("a PATH");
        let output = self
            .command_of(OsStr::new("sh"), &["-c", command])
            .env_remove("CODEGRAPH_DIR")
            .env("PATH", path)
            .output()
            .expect("run sh");
        assert!(
            output.status.success(),
            "the named recovery `{command}`: {}",
            describe(&output)
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Ok(meta) = fs::metadata(self.db()) {
            let mut permissions = meta.permissions();
            permissions.set_mode(0o600);
            let _ = fs::set_permissions(self.db(), permissions);
        }
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// One `codegraph serve --mcp` for the fixture's project, killed on drop.
struct McpSession {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
}

impl McpSession {
    /// `serve --mcp --no-watch` with no daemon.
    fn start(fixture: &Fixture) -> Self {
        let command = fixture.command(&[
            "serve",
            "--mcp",
            "--no-watch",
            "--path",
            fixture.project_arg(),
        ]);
        Self::start_command(command)
    }

    /// `serve --mcp` in the default mode: a daemon and a watcher per
    /// project. Daemons it leaves idle exit after a few seconds.
    fn start_in_daemon_mode(fixture: &Fixture) -> Self {
        let mut command = fixture.command(&["serve", "--mcp", "--path", fixture.project_arg()]);
        command
            .env_remove("CODEGRAPH_NO_DAEMON")
            .env_remove("CODEGRAPH_NO_WATCH")
            .env("CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS", "3000")
            .env("CODEGRAPH_DAEMON_MAX_IDLE_MS", "3000");
        Self::start_command(command)
    }

    fn start_command(mut command: Command) -> Self {
        command.stdin(Stdio::piped()).stderr(Stdio::null());
        let mut child = command.spawn().expect("spawn codegraph serve --mcp");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("piped stdout");
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut session = Self {
            child,
            stdin,
            lines,
        };
        session.send(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "db-open-errors", "version": "0" }
            }
        }));
        session.reply(1);
        session.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        session
    }

    fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("open stdin");
        writeln!(stdin, "{message}").expect("write to the MCP server");
        stdin.flush().expect("flush to the MCP server");
    }

    fn reply(&mut self, id: i64) -> Value {
        loop {
            let line = self
                .lines
                .recv_timeout(REPLY_WITHIN)
                .unwrap_or_else(|error| panic!("no reply {id} from the MCP server: {error}"));
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value["id"] == json!(id) {
                return value;
            }
        }
    }

    /// The result of one `codegraph_search` call naming `project`.
    fn search(mut self, project: &str) -> Value {
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "codegraph_search",
                "arguments": { "query": "add", "projectPath": project }
            }
        }));
        let reply = self.reply(2);
        reply["result"].clone()
    }
}

impl Drop for McpSession {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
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

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn describe(output: &Output) -> String {
    format!(
        "{}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        stdout(output),
        stderr(output)
    )
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set the file mode");
}

#[test]
fn a_database_this_process_may_not_open_says_what_to_check() {
    let fixture = Fixture::indexed("cantopen");
    let db = fixture.db();
    let mode = fs::metadata(&db).unwrap().permissions().mode() & 0o7777;
    set_mode(&db, 0o000);
    if fs::read(&db).is_ok() {
        eprintln!(
            "skipped: a mode 000 file can still be read (running as root), so the database \
             cannot be made unreadable"
        );
        return;
    }

    let stderr = fixture.assert_search_fails_with(&[CANTOPEN_HINT, PERM_HINT]);
    let text = fixture.mcp_search_error();
    let hint = if stderr.contains(CANTOPEN_HINT) {
        CANTOPEN_HINT
    } else {
        PERM_HINT
    };
    assert!(
        text.contains(hint),
        "the MCP answer names {hint:?}:\n{text}"
    );
    assert!(text.contains(RETRY_ONCE), "{text}");
    assert!(
        !text.contains(USER_DECIDES),
        "the hint names no file to remove:\n{text}"
    );

    // What the hint says to check: the file's mode.
    set_mode(&db, mode);
    fixture.assert_search_answers("restoring the database's mode");
}

/// The error line names the database by its path wherever SQLite's message
/// names the file it could not open, as SQLite names a path it is handed:
/// `codegraph` prints no URI of its own making.
#[test]
fn a_database_this_process_may_not_open_is_named_by_its_path() {
    let fixture = Fixture::indexed("cantopen-path");
    let db = fixture.db();
    let mode = fs::metadata(&db).unwrap().permissions().mode() & 0o7777;
    set_mode(&db, 0o000);
    if fs::read(&db).is_ok() {
        set_mode(&db, mode);
        eprintln!(
            "skipped: a mode 000 file can still be read (running as root), so the database \
             cannot be made unreadable"
        );
        return;
    }
    let search = fixture.search();
    set_mode(&db, mode);

    assert_eq!(search.status.code(), Some(1), "{}", describe(&search));
    let stderr = stderr(&search);
    assert!(
        !stderr.contains("?mode=ro") && !stderr.contains("immutable"),
        "{}",
        describe(&search)
    );
    if stderr.contains(CANTOPEN_HINT) {
        let shown = db.display();
        let message = format!("unable to open database file: {shown}");
        assert_eq!(
            stderr.lines().next(),
            Some(
                format!(
                    "Error: failed to open SQLite database {shown}: {message}: {message}: Error \
                     code 14: unable to open database file"
                )
                .as_str()
            ),
            "{}",
            describe(&search)
        );
    }
}

#[test]
fn a_text_file_in_place_of_the_database_names_the_recovery_that_works() {
    let fixture = Fixture::indexed("notadb");
    let paths = fixture.paths();
    fixture.write_user_config();
    replace_with_text(&fixture);
    let hint = notadb_hint(&paths);

    let search_stderr = fixture.assert_search_fails_with(&[&hint]);
    let json = fixture.run(&["search", "add", "-p", fixture.project_arg(), "--json"]);
    assert_eq!(json.status.code(), Some(1), "{}", describe(&json));
    assert!(stderr(&json).contains(&hint), "{}", describe(&json));
    assert!(
        json.stdout.is_empty(),
        "the hint stays off stdout: {}",
        describe(&json)
    );
    let text = fixture.mcp_search_error();
    assert_hint_decision_and_retry(&text, &hint);

    fixture.run_named_recovery(&search_stderr);
    assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
    fixture.assert_search_answers("the named recovery");
    fixture.assert_user_config_kept();
}

#[test]
fn a_damaged_database_names_the_recovery_that_works() {
    let fixture = Fixture::indexed("corrupt");
    let paths = fixture.paths();
    fixture.write_user_config();
    damage_pages(&fixture);
    let hint = corrupt_hint(&paths);

    let search_stderr = fixture.assert_search_fails_with(&[&hint]);
    let text = fixture.mcp_search_error();
    assert_hint_decision_and_retry(&text, &hint);

    fixture.run_named_recovery(&search_stderr);
    assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
    fixture.assert_search_answers("the named recovery");
    fixture.assert_user_config_kept();
}

#[test]
fn an_index_directory_codegraph_dir_names_is_named_in_the_recovery_that_works() {
    let fixture = Fixture::indexed_in("notadb-cgx", Some(".cgx"));
    let paths = fixture.paths();
    assert_eq!(paths.current_root().file_name(), Some(OsStr::new(".cgx")));
    fixture.write_user_config();
    replace_with_text(&fixture);

    let search_stderr = fixture.assert_search_fails_with(&["SQLITE_NOTADB: "]);
    // The command the hint prints, run where CODEGRAPH_DIR is not set.
    fixture.run_named_recovery(&search_stderr);
    assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
    fixture.assert_search_answers("the named recovery");
    fixture.assert_user_config_kept();
    assert!(
        !fixture.project().join(".codegraph").exists(),
        "the recovery builds no index in the default directory"
    );
    assert!(
        search_stderr.contains(&notadb_hint(&paths)),
        "stderr names {:?}:\n{search_stderr}",
        notadb_hint(&paths)
    );
}

#[test]
fn rebuilding_or_removing_an_index_sqlite_cannot_read_says_what_to_check() {
    for (label, damage) in [
        ("notadb", replace_with_text as fn(&Fixture)),
        ("corrupt", damage_pages),
    ] {
        let fixture = Fixture::indexed(&format!("{label}-writes"));
        damage(&fixture);
        let search = fixture.assert_search_fails_with(&["SQLITE_"]);
        let hint = search
            .lines()
            .find(|line| line.starts_with("SQLITE_"))
            .expect("the hint line");
        for args in [
            ["index", "--force", fixture.project_arg()],
            ["uninit", "--force", fixture.project_arg()],
        ] {
            let output = fixture.run(&args);
            assert_eq!(
                output.status.code(),
                Some(1),
                "{label} {args:?}: {}",
                describe(&output)
            );
            assert!(
                stderr(&output).lines().any(|line| line == hint),
                "{label} {args:?} prints the hint {hint:?}: {}",
                describe(&output)
            );
        }
    }
}

#[test]
fn in_the_default_daemon_mode_a_call_naming_the_project_says_what_to_check() {
    let fixture = Fixture::indexed("notadb-daemon");
    replace_with_text(&fixture);
    let _daemon = DaemonReaper::new(&fixture);

    let result = McpSession::start_in_daemon_mode(&fixture).search(fixture.project_arg());
    assert_eq!(result["isError"], json!(true), "{result}");
    let text = result["content"]
        .as_array()
        .expect("content")
        .iter()
        .filter_map(|item| item["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("SQLITE_NOTADB: The file is not a SQLite database; "),
        "SQLite's code and what to do:\n{text}"
    );
    assert!(text.contains(RETRY_ONCE), "{text}");
}

/// The MCP answer names `hint`, then that removing the files is the user's
/// decision, then asks to retry once.
#[track_caller]
fn assert_hint_decision_and_retry(text: &str, hint: &str) {
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("the MCP answer names {needle:?}:\n{text}"))
    };
    let (hint, decision, retry) = (at(hint), at(USER_DECIDES), at(RETRY_ONCE));
    assert!(hint < decision && decision < retry, "in order:\n{text}");
}

/// Stops the project's daemon, if one is running, however the test ends:
/// asks it to shut down, then kills what is still alive after a while.
struct DaemonReaper {
    project: PathBuf,
}

impl DaemonReaper {
    fn new(fixture: &Fixture) -> Self {
        Self {
            project: fixture.project(),
        }
    }

    fn live_pid(&self) -> Option<u32> {
        let path = codegraph_daemon::daemon_pid_path(&self.project).ok()?;
        let raw = fs::read_to_string(path).ok()?;
        let pid = codegraph_daemon::decode_lock_info(&raw)?.pid;
        codegraph_daemon::is_process_alive(pid).then_some(pid)
    }
}

impl Drop for DaemonReaper {
    fn drop(&mut self) {
        if let Ok(paths) = IndexPaths::resolve(&self.project, None) {
            let _ =
                codegraph_daemon::request_daemon_shutdown(&self.project, paths.project_identity());
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while let Some(pid) = self.live_pid() {
            if std::time::Instant::now() >= deadline {
                // SAFETY: `kill` takes no pointers; `pid` is the daemon this
                // test's session started for its own scratch project.
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// A text file in place of the database (`SQLITE_NOTADB`).
fn replace_with_text(fixture: &Fixture) {
    let text_file = fixture.base.join("not-a-database.txt");
    fs::write(&text_file, "this is not a database\n").unwrap();
    fs::rename(&text_file, fixture.db()).unwrap();
}

/// Keep SQLite's 100-byte header and overwrite everything after it, so the
/// file is still recognized as a database whose pages are damaged
/// (`SQLITE_CORRUPT`).
fn damage_pages(fixture: &Fixture) {
    let mut bytes = fs::read(fixture.db()).unwrap();
    assert!(bytes.len() > 100, "an indexed database has pages");
    bytes[100..].fill(0xA5);
    fs::write(fixture.db(), &bytes).unwrap();
}
