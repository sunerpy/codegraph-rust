//! `codegraph status` and `codegraph_status` say, beside each language's file
//! count, how many of its files yielded symbols, and `status --strict` exits 1
//! unless the index is complete.
//!
//! A language whose files are all listed but none of which yielded a symbol
//! reads like a healthy one from the file count alone (upstream #3096):
//!
//! - the text row gains `(N with symbols)` when the two counts differ, and a
//!   language none of whose files yielded one gets a warning naming its files;
//! - `status --json` gains `filesByLanguage`, `parsedFilesByLanguage` and
//!   `unparsedLanguages`;
//! - `codegraph_status` annotates its language rows the same way and adds a
//!   `**No symbols from:**` line.
//!
//! File-level languages (YAML and the like) and XML yield nothing by design and
//! are never warned about. `status --strict` prints what `status` prints and
//! exits 1 when there is no index, another process writes it, its state is not
//! current, a resolution pass was interrupted, changes are pending, files are
//! missing their symbols, or a language yielded none. A parse error or a file
//! the index could not read does not fail it: one bad file should not fail a
//! whole project.
//!
//! A read of an index an older extraction version built names `codegraph
//! sync`, the supported upgrade, from the CLI and from a direct MCP session.
//!
//! Every `codegraph` here runs with a private `HOME`, registries of its own, no
//! daemon, no watcher and none of the switches a developer's shell may set.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codegraph_core::IndexPaths;
use codegraph_core::source_file::{UNREADABLE_MODIFIED_AT, UNREADABLE_SIZE};
use codegraph_core::types::{FileRecord, Language};
use codegraph_extract::engine::read_failure_result;
use codegraph_store::{
    CURRENT_EXTRACTION_VERSION, CURRENT_STORAGE_PROTOCOL, ExtractionStatus, IndexLease, Store,
    checksum_hex,
};
use serde_json::{Value, json};

static NEXT_SCRATCH: AtomicU32 = AtomicU32::new(0);

/// How long one MCP answer may take on a loaded runner.
const ANSWER_WITHIN: Duration = Duration::from_secs(60);
/// How long the test waits to take the index lease itself.
const LEASE_WAIT: Duration = Duration::from_secs(10);

const APP_TS: &str = "export function app(): number {\n  return 1;\n}\n";
const COMMENT_ONLY_LUA: &str = "-- only a comment, nothing to extract\n";

/// A scratch directory holding a home and registries of its own, and the
/// projects under it.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "cg-status-coverage-{label}-{}-{}-{}",
            std::process::id(),
            NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(path.join("home")).unwrap();
        Self(path)
    }

    /// A project called `name` holding `files`, not yet indexed.
    fn project(&self, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let project = self.0.join(name);
        fs::create_dir_all(&project).unwrap();
        for (relative, contents) in files {
            let path = project.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
        }
        project
    }

    /// [`Self::project`], indexed.
    fn indexed(&self, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let project = self.project(name, files);
        let init = self.run(&["init"], &project);
        assert!(init.status.success(), "init: {}", describe(&init));
        project
    }

    /// `codegraph <args>` with the scratch home and registries, no daemon and
    /// no watcher.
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
            .env("CODEGRAPH_NO_WATCH", "1")
            .env_remove("CODEGRAPH_DIR")
            .env_remove("CODEGRAPH_DEBUG")
            .env_remove("CODEGRAPH_MCP_TOOLS")
            .env_remove("CODEGRAPH_EXPLORE_ONE_SYMBOL")
            .env_remove("APP_CONFIG")
            .env_remove("RUST_LOG")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("ZUNO_HOME")
            .env_remove("APPDATA");
        command
    }

    /// `codegraph <args> <project>`.
    fn run(&self, args: &[&str], project: &Path) -> Output {
        self.command(args)
            .arg(project)
            .stdin(Stdio::null())
            .output()
            .expect("run codegraph")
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

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// `output`'s stdout with every run of whitespace made one space, so a row
/// reads the same however its columns are padded.
fn spaced(output: &Output) -> String {
    stdout(output)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn status_json(output: &Output) -> Value {
    serde_json::from_str(stdout(output).trim())
        .unwrap_or_else(|error| panic!("status --json is JSON ({error}): {}", describe(output)))
}

#[track_caller]
fn assert_exit(output: &Output, code: i32, why: &str) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "{why}: {}",
        describe(output)
    );
}

fn index_paths(project: &Path) -> IndexPaths {
    IndexPaths::resolve(project, None).expect("the project's index paths")
}

/// A TypeScript file with a symbol and a Lua file holding only a comment, so
/// Lua yields no symbol.
fn comment_only_lua(scratch: &Scratch) -> PathBuf {
    scratch.indexed(
        "lua",
        &[("src/app.ts", APP_TS), ("tools/x.lua", COMMENT_ONLY_LUA)],
    )
}

#[test]
fn status_counts_the_files_of_a_language_that_yielded_symbols() {
    let scratch = Scratch::new("text");
    let project = comment_only_lua(&scratch);

    let status = scratch.run(&["status"], &project);
    assert_exit(&status, 0, "status");
    let text = spaced(&status);
    assert!(
        text.contains("lua 1 (0 with symbols)"),
        "the Lua row says none of its files yielded a symbol: {}",
        describe(&status)
    );
    assert!(
        text.contains("typescript 1") && !text.contains("typescript 1 ("),
        "a language every file of which yielded symbols keeps its row: {}",
        describe(&status)
    );
    let warning = stdout(&status)
        .lines()
        .find(|line| line.contains("No symbols came from any lua file"))
        .map(str::to_string)
        .unwrap_or_else(|| panic!("a warning names the language: {}", describe(&status)));
    assert!(
        warning.contains("tools/x.lua"),
        "the warning names the file: {warning}"
    );
}

#[test]
fn status_json_adds_the_language_coverage_and_keeps_its_fields() {
    let scratch = Scratch::new("json");
    let project = comment_only_lua(&scratch);

    let status = scratch.run(&["status", "--json"], &project);
    assert_exit(&status, 0, "status --json");
    let json = status_json(&status);
    assert_eq!(
        json["filesByLanguage"],
        json!({"lua": 1, "typescript": 1}),
        "{json}"
    );
    assert_eq!(
        json["parsedFilesByLanguage"],
        json!({"lua": 0, "typescript": 1}),
        "{json}"
    );
    assert_eq!(json["unparsedLanguages"], json!(["lua"]), "{json}");
    assert_eq!(json["languages"], json!(["lua", "typescript"]), "{json}");
    assert_eq!(json["initialized"], true, "{json}");

    // The `index` object keeps its keys; status_debug_fields pins the rest.
    let mut index_keys: Vec<&str> = json["index"]
        .as_object()
        .expect("index is an object")
        .keys()
        .map(String::as_str)
        .collect();
    index_keys.sort_unstable();
    assert_eq!(
        index_keys,
        [
            "builtWithExtractionVersion",
            "builtWithVersion",
            "currentExtractionVersion",
            "filesNeedingReindex",
            "filesWithParseErrors",
            "filesWithReadErrors",
            "reindexRecommended",
        ],
        "{json}"
    );
}

#[test]
fn strict_status_fails_a_language_that_yielded_no_symbols() {
    let scratch = Scratch::new("strict-lua");
    let project = comment_only_lua(&scratch);

    let plain = scratch.run(&["status"], &project);
    let strict = scratch.run(&["status", "--strict"], &project);
    assert_exit(&strict, 1, "Lua yielded no symbol");
    assert_eq!(
        stdout(&strict),
        stdout(&plain),
        "--strict prints what status prints"
    );
    let strict_json = scratch.run(&["status", "--json", "--strict"], &project);
    assert_exit(&strict_json, 1, "Lua yielded no symbol, in JSON");
    assert_eq!(
        status_json(&strict_json)["unparsedLanguages"],
        json!(["lua"])
    );
}

#[test]
fn yaml_and_xml_that_yield_no_symbols_are_neither_warned_about_nor_failed() {
    let scratch = Scratch::new("file-level");
    let project = scratch.indexed(
        "file-level",
        &[
            ("config.yaml", "name: status\n"),
            ("layout.xml", "<layout><item/></layout>\n"),
        ],
    );

    let status = scratch.run(&["status"], &project);
    assert!(
        !stdout(&status).contains("No symbols came from"),
        "{}",
        describe(&status)
    );
    let strict = scratch.run(&["status", "--strict", "--json"], &project);
    assert_exit(&strict, 0, "only file-level languages");
    let json = status_json(&strict);
    assert_eq!(json["unparsedLanguages"], json!([]), "{json}");
    assert_eq!(json["parsedFilesByLanguage"], json!({}), "{json}");
    assert_eq!(
        json["filesByLanguage"],
        json!({"xml": 1, "yaml": 1}),
        "{json}"
    );
}

#[test]
fn strict_status_passes_a_complete_index() {
    let scratch = Scratch::new("complete");
    let project = scratch.indexed("complete", &[("src/app.ts", APP_TS)]);
    for args in [
        &["status", "--strict"][..],
        &["status", "--strict", "--json"],
    ] {
        let strict = scratch.run(args, &project);
        assert_exit(&strict, 0, "a complete index");
    }
}

#[test]
fn strict_status_fails_an_index_with_pending_changes() {
    let scratch = Scratch::new("pending");
    let project = scratch.indexed("pending", &[("src/app.ts", APP_TS)]);
    fs::write(
        project.join("src/added.ts"),
        "export function added(): number {\n  return 2;\n}\n",
    )
    .unwrap();

    let plain = scratch.run(&["status"], &project);
    assert_exit(&plain, 0, "a plain status of the same index");
    let strict = scratch.run(&["status", "--strict"], &project);
    assert_exit(&strict, 1, "a change is pending");
}

#[test]
fn strict_status_passes_an_index_whose_only_flaw_is_a_parse_error() {
    let scratch = Scratch::new("parse-error");
    let project = scratch.indexed(
        "parse-error",
        &[
            ("src/app.ts", APP_TS),
            ("src/broken.ts", "@@@ ### ((( === }}} <<<\n"),
        ],
    );

    let status = scratch.run(&["status"], &project);
    assert!(
        stdout(&status).contains("1 file could not be parsed"),
        "the parse error is reported: {}",
        describe(&status)
    );
    let strict = scratch.run(&["status", "--strict"], &project);
    assert_exit(&strict, 0, "a parse error does not fail --strict");
}

/// A language whose only file failed to parse is not one that yielded no
/// symbols: the parse error is reported as such, and its row still counts the
/// file.
#[test]
fn strict_status_passes_a_language_whose_only_file_could_not_be_parsed() {
    let scratch = Scratch::new("parse-error-language");
    let project = scratch.indexed(
        "parse-error-language",
        &[
            ("src/app.ts", APP_TS),
            ("src/broken.js", "@@@ ### ((( === }}} <<<\n"),
        ],
    );

    let status = scratch.run(&["status"], &project);
    assert!(
        stdout(&status).contains("1 file could not be parsed"),
        "the parse error is reported: {}",
        describe(&status)
    );
    assert!(
        spaced(&status).contains("javascript 1 (0 with symbols)"),
        "the row still counts the file: {}",
        describe(&status)
    );
    assert!(
        !stdout(&status).contains("No symbols came from"),
        "a parse error is no parser that is not working: {}",
        describe(&status)
    );
    let strict = scratch.run(&["status", "--strict"], &project);
    assert_exit(&strict, 0, "the only JavaScript file failed to parse");
    let json = status_json(&scratch.run(&["status", "--json"], &project));
    assert_eq!(json["unparsedLanguages"], json!([]), "{json}");
    assert_eq!(
        json["parsedFilesByLanguage"],
        json!({"javascript": 0, "typescript": 1}),
        "{json}"
    );
}

/// Store the row indexing records for `relative`, a Lua file it could not
/// read: the size no file has, no nodes, and the one `read failed: <kind>`
/// error. The row is written through the store under the index lease and
/// checkpointed, so no platform's file modes are needed and no `-wal` stays
/// beside the database.
fn store_unreadable_lua_row(project: &Path, relative: &str) {
    let paths = index_paths(project);
    let _lease =
        IndexLease::acquire_exclusive_existing(&paths, Instant::now() + LEASE_WAIT, || false)
            .expect("hold the index lease the way a writer does");
    let store = Store::open(&paths.current_db()).expect("open the database");
    store
        .upsert_file(&FileRecord {
            path: relative.to_string(),
            content_hash: String::new(),
            language: Language::Lua,
            size: UNREADABLE_SIZE,
            modified_at: UNREADABLE_MODIFIED_AT,
            indexed_at: 1,
            node_count: 0,
            errors: read_failure_result(codegraph_core::source_file::ReadFailure {
                kind: std::io::ErrorKind::PermissionDenied,
                raw_os_error: None,
            })
            .errors,
            generated: false,
        })
        .expect("store the unreadable file's row");
    store.restore_default_pragmas().expect("checkpoint");
}

/// A language whose only file the index could not read is not one that yielded
/// no symbols, on every platform. The file is not on disk, so it is a pending
/// removal, the one reason `--strict` gives.
#[test]
fn a_language_whose_only_file_could_not_be_read_yielded_no_symbols_on_no_platform() {
    let scratch = Scratch::new("unreadable-row");
    let project = scratch.indexed("unreadable-row", &[("src/app.ts", APP_TS)]);
    store_unreadable_lua_row(&project, "tools/locked.lua");

    let status = scratch.run(&["status"], &project);
    assert!(
        stdout(&status).contains("1 file could not be read"),
        "the unreadable file is reported: {}",
        describe(&status)
    );
    assert!(
        spaced(&status).contains("lua 1 (0 with symbols)"),
        "the row still counts the file: {}",
        describe(&status)
    );
    assert!(
        !stdout(&status).contains("No symbols came from"),
        "a file the index could not read is no parser that is not working: {}",
        describe(&status)
    );
    let json = status_json(&scratch.run(&["status", "--json"], &project));
    assert_eq!(json["unparsedLanguages"], json!([]), "{json}");
    assert_eq!(
        json["filesByLanguage"],
        json!({"lua": 1, "typescript": 1}),
        "{json}"
    );
    assert_eq!(
        json["parsedFilesByLanguage"],
        json!({"lua": 0, "typescript": 1}),
        "{json}"
    );
    let strict = scratch.run(&["status", "--strict"], &project);
    assert_exit(&strict, 1, "the row's file is gone, a pending change");
    let stderr = String::from_utf8_lossy(&strict.stderr);
    assert!(stderr.contains("pending"), "{}", describe(&strict));
    assert!(
        !stderr.contains("no symbols came from"),
        "Lua is no reason: {}",
        describe(&strict)
    );
}

#[test]
fn strict_status_fails_where_there_is_no_index() {
    let scratch = Scratch::new("uninitialized");
    let project = scratch.project("uninitialized", &[("src/app.ts", APP_TS)]);

    let plain = scratch.run(&["status"], &project);
    assert_exit(&plain, 0, "a plain status of no index");
    for args in [
        &["status", "--strict"][..],
        &["status", "--strict", "--json"],
    ] {
        let strict = scratch.run(args, &project);
        assert_exit(&strict, 1, "no index has been built");
    }
}

/// Wipe `relative`'s row the way a lost row looks: no nodes, no error, and
/// the content hash still current.
fn wipe_row(project: &Path, relative: &str) {
    let db = index_paths(project).current_db();
    let conn = rusqlite::Connection::open(&db).unwrap();
    let updated = conn
        .execute(
            "UPDATE files SET node_count = 0 WHERE path = ?1",
            [relative],
        )
        .unwrap();
    assert_eq!(updated, 1);
    conn.close().unwrap();
}

#[test]
fn strict_status_fails_an_index_whose_files_are_missing_their_symbols() {
    let scratch = Scratch::new("needs-reindex");
    let project = scratch.indexed(
        "needs-reindex",
        &[
            ("src/app.ts", APP_TS),
            (
                "src/other.ts",
                "export function other(): number {\n  return 3;\n}\n",
            ),
        ],
    );
    wipe_row(&project, "src/other.ts");

    let status = scratch.run(&["status"], &project);
    assert!(
        stdout(&status).contains("1 file is missing its symbols"),
        "{}",
        describe(&status)
    );
    let strict = scratch.run(&["status", "--strict"], &project);
    assert_exit(&strict, 1, "a file is missing its symbols");
}

#[test]
fn strict_status_fails_a_partial_index() {
    let scratch = Scratch::new("partial");
    let project = scratch.indexed("partial", &[("src/app.ts", APP_TS)]);
    let db = index_paths(&project).current_db();
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "INSERT INTO project_metadata (key, value, updated_at) VALUES ('resolution_incomplete', '1', 0)",
        [],
    )
    .unwrap();
    conn.close().unwrap();

    let status = scratch.run(&["status"], &project);
    assert!(
        stdout(&status).contains("Index is PARTIAL"),
        "{}",
        describe(&status)
    );
    let strict = scratch.run(&["status", "--strict"], &project);
    assert_exit(&strict, 1, "a resolution pass was interrupted");
}

#[test]
fn strict_status_fails_while_another_process_writes_the_index() {
    let scratch = Scratch::new("writer");
    let project = scratch.indexed("writer", &[("src/app.ts", APP_TS)]);
    let paths = index_paths(&project);
    let lease =
        IndexLease::acquire_exclusive_existing(&paths, Instant::now() + LEASE_WAIT, || false)
            .expect("hold the index lease the way a sync does");

    let plain = scratch.run(&["status"], &project);
    let strict = scratch.run(&["status", "--strict"], &project);
    drop(lease);
    assert_exit(&plain, 0, "a plain status while a sync holds the lease");
    assert!(
        stdout(&plain).contains("State:   syncing"),
        "{}",
        describe(&plain)
    );
    assert_exit(&strict, 1, "another process holds the index lease");
}

/// An index nothing may read, which `status` reports without failing: a
/// database whose state slots are gone, and a current one beside the uninit
/// tombstone.
#[test]
fn strict_status_fails_an_index_nothing_may_read() {
    let scratch = Scratch::new("blocked");
    let stateless = scratch.indexed("stateless", &[("src/app.ts", APP_TS)]);
    for slot in index_paths(&stateless).state_slots() {
        let _ = fs::remove_file(slot);
    }
    let tombstoned = scratch.indexed("tombstoned", &[("src/app.ts", APP_TS)]);
    fs::write(index_paths(&tombstoned).tombstone(), b"uninitialized\n").unwrap();

    for (project, state) in [
        (&stateless, "State:   missing"),
        (
            &tombstoned,
            "State:   current (blocked by the uninit tombstone)",
        ),
    ] {
        let plain = scratch.run(&["status"], project);
        assert_exit(&plain, 0, "a plain status of a blocked index");
        assert!(stdout(&plain).contains(state), "{}", describe(&plain));
        let strict = scratch.run(&["status", "--strict"], project);
        assert_exit(&strict, 1, state);
        assert_eq!(
            stdout(&strict),
            stdout(&plain),
            "--strict prints what status prints"
        );
    }
}

/// Stage the index state of `project` as one an older extraction version
/// published: the authoritative slot names it, as an index built before an
/// upgrade does.
fn stage_older_extraction(project: &Path) -> u64 {
    let paths = index_paths(project);
    let built = CURRENT_EXTRACTION_VERSION - 1;
    let sequence = 2;
    let identity = paths.project_identity();
    let checksum = checksum_hex(
        sequence,
        CURRENT_STORAGE_PROTOCOL,
        built,
        "current",
        identity,
    );
    let body = format!(
        "{{\"sequence\":{sequence},\"storageProtocol\":{CURRENT_STORAGE_PROTOCOL},\
         \"extractionVersion\":{built},\"phase\":\"current\",\
         \"projectIdentity\":\"{identity}\",\"checksum\":\"{checksum}\"}}\n"
    );
    let [slot0, slot1] = paths.state_slots();
    fs::write(&slot0, body).expect("stage the authoritative state slot");
    let _ = fs::remove_file(&slot1);
    assert_eq!(
        Store::extraction_status(&paths),
        ExtractionStatus::Outdated { built }
    );
    built
}

#[test]
fn strict_status_fails_an_outdated_index() {
    let scratch = Scratch::new("strict-outdated");
    let project = scratch.indexed("outdated", &[("src/app.ts", APP_TS)]);
    stage_older_extraction(&project);

    let plain = scratch.run(&["status"], &project);
    assert_exit(&plain, 0, "a plain status of an outdated index");
    let strict = scratch.run(&["status", "--strict"], &project);
    assert_exit(&strict, 1, "the index is outdated");
}

#[test]
fn a_read_of_an_outdated_index_names_the_sync_that_upgrades_it() {
    let scratch = Scratch::new("read-outdated");
    let project = scratch.indexed("outdated", &[("src/app.ts", APP_TS)]);
    let built = stage_older_extraction(&project);

    let search = scratch
        .command(&["search", "app", "-p"])
        .arg(&project)
        .stdin(Stdio::null())
        .output()
        .expect("run codegraph search");
    assert_exit(&search, 1, "the read refuses an outdated index");
    let stderr = String::from_utf8_lossy(&search.stderr);
    assert!(
        stderr.contains(&format!("(built with extraction version {built})")),
        "{}",
        describe(&search)
    );
    assert!(
        stderr.contains(&format!("`codegraph sync {}`", project.display())),
        "the read names the sync that upgrades the index: {}",
        describe(&search)
    );
    assert!(
        !stderr.contains("index --force"),
        "an upgrade needs no forced rebuild: {}",
        describe(&search)
    );
}

// ---- codegraph_status over a direct `serve --mcp` session ------------------

/// A direct `serve --mcp` session started in `cwd`: its project, if any, is
/// the one `cwd` lies in.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    reader: Option<JoinHandle<()>>,
    stderr: PathBuf,
    next_id: i64,
}

impl Session {
    fn start(scratch: &Scratch, cwd: &Path) -> Self {
        let stderr = scratch.0.join(format!(
            "serve-{}.stderr.log",
            NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed)
        ));
        let mut child = scratch
            .command(&["serve", "--mcp"])
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(fs::File::create(&stderr).expect("create the session's stderr log"))
            .spawn()
            .expect("spawn serve --mcp");
        let stdout = child.stdout.take().expect("serve stdout");
        let (sender, lines) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let stdin = child.stdin.take();
        let mut session = Self {
            child,
            stdin,
            lines,
            reader: Some(reader),
            stderr,
            next_id: 1,
        };
        let initialized = session.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "status-coverage", "version": "0"}
            }),
        );
        assert_eq!(
            initialized["result"]["serverInfo"]["name"], "codegraph",
            "{initialized}"
        );
        session.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        session
    }

    fn send(&mut self, frame: &Value) {
        let stdin = self.stdin.as_mut().expect("the session's stdin is open");
        writeln!(stdin, "{frame}").expect("write a request");
        stdin.flush().expect("flush the request");
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let deadline = Instant::now() + ANSWER_WITHIN;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self.lines.recv_timeout(left).unwrap_or_else(|error| {
                panic!(
                    "no answer to {method} ({error}); the session logged:\n{}",
                    fs::read_to_string(&self.stderr).unwrap_or_default()
                )
            });
            let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
                panic!("a line on the session's stdout is not JSON: {line:?}");
            };
            if value["id"] == json!(id) {
                return value;
            }
        }
    }

    /// The text of the answer to `tool`, and whether it is an error.
    fn call(&mut self, tool: &str, arguments: Value) -> (String, bool) {
        let answer = self.request("tools/call", json!({"name": tool, "arguments": arguments}));
        let text = answer["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{tool} answers with text: {answer}"))
            .to_string();
        (text, answer["result"]["isError"] == json!(true))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.child.try_wait().ok().flatten().is_none() {
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

#[test]
fn codegraph_status_counts_the_files_of_a_language_that_yielded_symbols() {
    let scratch = Scratch::new("mcp-lua");
    let project = comment_only_lua(&scratch);
    let mut session = Session::start(&scratch, &project);

    let (text, is_error) = session.call("codegraph_status", json!({}));
    assert!(!is_error, "{text}");
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.contains(&"- lua: 1 (0 with symbols)"), "{text}");
    assert!(lines.contains(&"- typescript: 1"), "{text}");
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("**No symbols from:** lua")),
        "{text}"
    );
}

/// Whether a file's mode can keep this process from reading it: not when it
/// runs as root. Prints why a test checks nothing.
#[cfg(unix)]
fn modes_apply(test: &str) -> bool {
    // SAFETY: `geteuid` takes nothing and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!(
            "[{test}] skipped: running as root, whom no file mode keeps out, so no file can be \
             made unreadable"
        );
        return false;
    }
    true
}

/// A readable TypeScript file and one whose mode refuses every read, indexed.
#[cfg(unix)]
fn with_an_unreadable_file(scratch: &Scratch) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let project = scratch.project(
        "unreadable",
        &[
            ("src/app.ts", APP_TS),
            (
                "src/locked.ts",
                "export function locked(): number {\n  return 4;\n}\n",
            ),
        ],
    );
    let locked = project.join("src/locked.ts");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    assert!(
        fs::File::open(&locked).is_err(),
        "the mode change must refuse a read"
    );
    let init = scratch.run(&["init"], &project);
    assert!(init.status.success(), "init: {}", describe(&init));
    project
}

#[cfg(unix)]
fn restore_mode(project: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(
        project.join("src/locked.ts"),
        fs::Permissions::from_mode(0o644),
    );
}

#[cfg(unix)]
#[test]
fn strict_status_passes_an_index_whose_only_flaw_is_a_file_it_could_not_read() {
    if !modes_apply("strict_status_passes_an_index_whose_only_flaw_is_a_file_it_could_not_read") {
        return;
    }
    let scratch = Scratch::new("unreadable");
    let project = with_an_unreadable_file(&scratch);

    let status = scratch.run(&["status"], &project);
    let strict = scratch.run(&["status", "--strict"], &project);
    restore_mode(&project);
    assert!(
        stdout(&status).contains("1 file could not be read"),
        "the unreadable file is reported: {}",
        describe(&status)
    );
    assert_exit(&strict, 0, "a file the index could not read");
}

#[cfg(unix)]
#[test]
fn codegraph_status_counts_a_file_the_index_could_not_read() {
    if !modes_apply("codegraph_status_counts_a_file_the_index_could_not_read") {
        return;
    }
    let scratch = Scratch::new("mcp-unreadable");
    let project = with_an_unreadable_file(&scratch);
    let mut session = Session::start(&scratch, &project);

    let (text, is_error) = session.call("codegraph_status", json!({}));
    drop(session);
    restore_mode(&project);
    assert!(!is_error, "{text}");
    assert!(
        text.contains("1 file could not be read, so its symbols are missing: src/locked.ts"),
        "{text}"
    );
}

/// The Lua file that would yield a symbol if it could be read.
#[cfg(unix)]
const LOCKED_LUA: &str = "tools/locked.lua";

/// `files`, a TypeScript file with a symbol and [`LOCKED_LUA`], whose mode
/// refuses every read, indexed.
#[cfg(unix)]
fn with_an_unreadable_lua_file(scratch: &Scratch, name: &str, files: &[(&str, &str)]) -> PathBuf {
    with_unreadable_lua_files(scratch, name, &[LOCKED_LUA], files)
}

/// `files`, a TypeScript file with a symbol and the Lua files `locked`, each
/// with a function and a mode that refuses every read, indexed.
#[cfg(unix)]
fn with_unreadable_lua_files(
    scratch: &Scratch,
    name: &str,
    locked: &[&str],
    files: &[(&str, &str)],
) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let mut files = files.to_vec();
    files.push(("src/app.ts", APP_TS));
    files.extend(
        locked
            .iter()
            .map(|path| (*path, "local function locked()\n  return 4\nend\n")),
    );
    let project = scratch.project(name, &files);
    for path in locked {
        let path = project.join(path);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        assert!(
            fs::File::open(&path).is_err(),
            "the mode change must refuse a read"
        );
    }
    let init = scratch.run(&["init"], &project);
    assert!(init.status.success(), "init: {}", describe(&init));
    project
}

#[cfg(unix)]
fn restore_lua_mode(project: &Path) {
    restore_lua_modes(project, &[LOCKED_LUA]);
}

#[cfg(unix)]
fn restore_lua_modes(project: &Path, locked: &[&str]) {
    use std::os::unix::fs::PermissionsExt;
    for path in locked {
        let _ = fs::set_permissions(project.join(path), fs::Permissions::from_mode(0o644));
    }
}

/// A language whose only file the index could not read is not one that yielded
/// no symbols: the file gets the read-error warning, and its row still counts
/// it.
#[cfg(unix)]
#[test]
fn strict_status_passes_a_language_whose_only_file_it_could_not_read() {
    if !modes_apply("strict_status_passes_a_language_whose_only_file_it_could_not_read") {
        return;
    }
    let scratch = Scratch::new("unreadable-language");
    let project = with_an_unreadable_lua_file(&scratch, "unreadable-language", &[]);

    let status = scratch.run(&["status"], &project);
    let strict = scratch.run(&["status", "--strict"], &project);
    let json = scratch.run(&["status", "--json"], &project);
    restore_lua_mode(&project);
    assert!(
        stdout(&status)
            .contains("1 file could not be read, so its symbols are missing: tools/locked.lua"),
        "the unreadable file is reported: {}",
        describe(&status)
    );
    assert!(
        spaced(&status).contains("lua 1 (0 with symbols)"),
        "the row still counts the file: {}",
        describe(&status)
    );
    assert!(
        !stdout(&status).contains("No symbols came from"),
        "a file the index could not read is no parser that is not working: {}",
        describe(&status)
    );
    assert_exit(&strict, 0, "the only Lua file could not be read");
    let json = status_json(&json);
    assert_eq!(json["unparsedLanguages"], json!([]), "{json}");
    assert_eq!(
        json["parsedFilesByLanguage"],
        json!({"lua": 0, "typescript": 1}),
        "{json}"
    );
}

/// A file of the same language the index read, and which yielded no symbol,
/// still makes the language one that yielded none, and the warning names that
/// file, not the unreadable ones whose paths sort before it.
#[cfg(unix)]
#[test]
fn strict_status_fails_a_language_whose_readable_file_yielded_no_symbols_beside_an_unreadable_one()
{
    if !modes_apply(
        "strict_status_fails_a_language_whose_readable_file_yielded_no_symbols_beside_an_unreadable_one",
    ) {
        return;
    }
    let scratch = Scratch::new("unreadable-and-empty");
    let locked = ["tools/a.lua", "tools/b.lua", LOCKED_LUA];
    let project = with_unreadable_lua_files(
        &scratch,
        "unreadable-and-empty",
        &locked,
        &[("tools/x.lua", COMMENT_ONLY_LUA)],
    );

    let status = scratch.run(&["status"], &project);
    let strict = scratch.run(&["status", "--strict"], &project);
    let json = scratch.run(&["status", "--json"], &project);
    restore_lua_modes(&project, &locked);
    assert!(
        stdout(&status).contains("3 files could not be read"),
        "{}",
        describe(&status)
    );
    let warning = stdout(&status)
        .lines()
        .find(|line| line.contains("No symbols came from any lua file"))
        .map(str::to_string)
        .unwrap_or_else(|| panic!("a warning names the language: {}", describe(&status)));
    assert!(
        warning.ends_with("otherwise its parser isn't working: tools/x.lua"),
        "the warning names only the file the index read: {warning}"
    );
    for path in locked {
        assert!(
            !warning.contains(path),
            "the warning names no file it could not read: {warning}"
        );
    }
    assert_exit(&strict, 1, "the Lua file the index read yielded no symbol");
    assert!(
        String::from_utf8_lossy(&strict.stderr).contains("no symbols came from lua"),
        "{}",
        describe(&strict)
    );
    assert_eq!(status_json(&json)["unparsedLanguages"], json!(["lua"]));
}

#[test]
fn a_direct_session_names_the_sync_that_upgrades_an_outdated_index_it_is_pointed_at() {
    let scratch = Scratch::new("mcp-outdated");
    let default = scratch.indexed("default", &[("src/app.ts", APP_TS)]);
    let outdated = scratch.indexed("outdated", &[("src/app.ts", APP_TS)]);
    let built = stage_older_extraction(&outdated);
    let mut session = Session::start(&scratch, &default);

    let (text, is_error) = session.call(
        "codegraph_search",
        json!({"query": "app", "projectPath": outdated.to_str().expect("a UTF-8 temp path")}),
    );
    assert!(is_error, "{text}");
    assert!(
        text.contains(&format!("outdated (built with extraction version {built})")),
        "{text}"
    );
    assert!(
        text.contains("run `codegraph sync`"),
        "the refusal names the sync that upgrades the index: {text}"
    );
    assert_eq!(
        Store::extraction_status(&index_paths(&outdated)),
        ExtractionStatus::Outdated { built },
        "the session leaves the index alone"
    );
}

/// `sync` refuses an index that carries the uninit tombstone, and only `init`
/// rebuilds it, so a direct session's refusal of such an outdated index names
/// `init`, as the CLI's read commands do. Without the tombstone it still names
/// `sync`.
#[test]
fn a_direct_session_names_init_for_an_outdated_index_beside_the_uninit_tombstone() {
    let scratch = Scratch::new("mcp-outdated-tombstone");
    let default = scratch.indexed("default", &[("src/app.ts", APP_TS)]);
    let tombstoned = scratch.indexed("tombstoned", &[("src/app.ts", APP_TS)]);
    let built = stage_older_extraction(&tombstoned);
    fs::write(index_paths(&tombstoned).tombstone(), b"uninitialized\n").unwrap();
    let outdated = scratch.indexed("outdated", &[("src/app.ts", APP_TS)]);
    stage_older_extraction(&outdated);
    let mut session = Session::start(&scratch, &default);

    let mut refusal = |project: &Path| {
        let (text, is_error) = session.call(
            "codegraph_search",
            json!({"query": "app", "projectPath": project.to_str().expect("a UTF-8 temp path")}),
        );
        assert!(is_error, "{text}");
        assert!(
            text.contains(&format!("outdated (built with extraction version {built})")),
            "{text}"
        );
        text
    };
    let text = refusal(&tombstoned);
    assert!(
        text.contains("still carries an uninit tombstone; run `codegraph init` to rebuild it"),
        "the refusal names the init that rebuilds the index: {text}"
    );
    assert!(
        !text.contains("codegraph sync"),
        "sync refuses an index beside the tombstone: {text}"
    );
    let text = refusal(&outdated);
    assert!(text.contains("run `codegraph sync`"), "{text}");
    assert!(!text.contains("codegraph init"), "{text}");
    assert_eq!(
        Store::extraction_status(&index_paths(&tombstoned)),
        ExtractionStatus::Outdated { built },
        "the session leaves the index alone"
    );
}
