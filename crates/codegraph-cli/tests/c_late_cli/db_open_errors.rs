//! What `codegraph` says when SQLite cannot open or read a project's index
//! database, and that the step it names works.
//!
//! - A database this process may not open (mode 000) ends a read command with
//!   SQLite's code name (`SQLITE_CANTOPEN`, or `SQLITE_PERM`) and what to
//!   check; once the mode is back, the same command answers.
//! - A database SQLite cannot read (a text file in its place, `SQLITE_NOTADB`;
//!   damaged pages, `SQLITE_CORRUPT`) names the only recovery that works on
//!   such a namespace: remove the index directory, then `codegraph init`.
//!   The test runs that step, and a read command then answers.
//! - An MCP `tools/call` meeting the same database answers `isError` with the
//!   same hint and asks the agent to retry once, then tell the user.
//! - The hint goes to stderr only: with `--json`, stdout stays empty.
//!
//! Every `codegraph` here runs with a private `HOME`, registries of its own,
//! no daemon, no watcher and none of the switches a developer's shell may set.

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

/// The recovery of a namespace whose database SQLite cannot read: the
/// sentence CodeGraph gives for a current namespace whose database is gone,
/// naming the database's folder and the project.
fn damaged_recovery(paths: &IndexPaths) -> String {
    let db = paths.current_db();
    format!(
        "no CodeGraph CLI command can recover this externally damaged namespace. After confirming no CodeGraph process is using it, run `rm -rf -- \"{}\" && codegraph init \"{}\"`.",
        db.parent().expect("the index directory").display(),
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
}

impl Fixture {
    fn indexed(label: &str) -> Self {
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
        let fixture = Self { base, project };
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
        IndexPaths::resolve(&self.project(), None).expect("the project's index paths")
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
            .env_remove("CODEGRAPH_MCP_AUTO_INIT")
            .env_remove("APP_CONFIG")
            .env_remove("RUST_LOG")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("APPDATA")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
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

    /// Remove the index directory, as the hint says.
    fn remove_index_directory(&self) {
        fs::remove_dir_all(self.paths().current_root()).expect("remove the index directory");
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
    fn start(fixture: &Fixture) -> Self {
        let mut command = fixture.command(&[
            "serve",
            "--mcp",
            "--no-watch",
            "--path",
            fixture.project_arg(),
        ]);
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

    // What the hint says to check: the file's mode.
    set_mode(&db, mode);
    fixture.assert_search_answers("restoring the database's mode");
}

#[test]
fn a_text_file_in_place_of_the_database_names_the_recovery_that_works() {
    let fixture = Fixture::indexed("notadb");
    let paths = fixture.paths();
    let text_file = fixture.base.join("not-a-database.txt");
    fs::write(&text_file, "this is not a database\n").unwrap();
    fs::rename(&text_file, fixture.db()).unwrap();
    let hint = notadb_hint(&paths);

    fixture.assert_search_fails_with(&[&hint]);
    let json = fixture.run(&["search", "add", "-p", fixture.project_arg(), "--json"]);
    assert_eq!(json.status.code(), Some(1), "{}", describe(&json));
    assert!(stderr(&json).contains(&hint), "{}", describe(&json));
    assert!(
        json.stdout.is_empty(),
        "the hint stays off stdout: {}",
        describe(&json)
    );
    let text = fixture.mcp_search_error();
    assert!(text.contains(&hint), "{text}");
    assert!(text.contains(RETRY_ONCE), "{text}");

    fixture.remove_index_directory();
    fixture.init(paths.project().to_str().expect("a UTF-8 project path"));
    fixture.assert_search_answers("removing the index directory and running init");
}

#[test]
fn a_damaged_database_names_the_recovery_that_works() {
    let fixture = Fixture::indexed("corrupt");
    let paths = fixture.paths();
    // Keep SQLite's 100-byte header and overwrite everything after it, so the
    // file is still recognized as a database whose pages are damaged.
    let mut bytes = fs::read(fixture.db()).unwrap();
    assert!(bytes.len() > 100, "an indexed database has pages");
    bytes[100..].fill(0xA5);
    fs::write(fixture.db(), &bytes).unwrap();
    let hint = corrupt_hint(&paths);

    fixture.assert_search_fails_with(&[&hint]);
    let text = fixture.mcp_search_error();
    assert!(text.contains(&hint), "{text}");
    assert!(text.contains(RETRY_ONCE), "{text}");

    fixture.remove_index_directory();
    fixture.init(paths.project().to_str().expect("a UTF-8 project path"));
    fixture.assert_search_answers("removing the index directory and running init");
}
