//! A stored row whose file lies outside the project root, through every CLI
//! surface that serves source: `node` (file, `--symbols-only` and symbol
//! views), `explore`, `context` (Markdown and JSON), the `--json` envelope,
//! `prompt-hook`, and on Unix a `serve --mcp` stdio round trip. None of them
//! may print the outside file's text, and each still answers normally.
//!
//! A scan stores no such row, so the index is built through the Store, as a
//! database swapped into a project would hold it, then finalized as Current
//! (the same seeding as the MCP engine's `outside_root` tests). Each project
//! lives in `<tmp>/cg-cli-outside-<pid>-<nanos>-<seq>/`, with the project root
//! in `repo/` and the outside file, holding [`MARKER`], in `outside/`.
//!
//! The second group covers what a scan or a pull can bring in. On Linux, a
//! committed `env_link.rb -> /proc/self/environ` must put none of the indexing
//! process's environment into the index. On Unix, a `codegraph.db` built in
//! `other/` and renamed over the indexed project's own, with that project's
//! state slots kept as a release before database bindings wrote them, must
//! serve none of its row outside the root, and a sync over it must read no
//! control file outside the root. On Linux,
//! the two combined: the swapped-in database keeps a row in stored form,
//! `src/env_link.rb`, and the project links that name to `/proc/self/environ`.
//! Those runs get a cleared environment holding only [`SECRET_VAR`] beside
//! the sandbox's isolation, and its value must reach no output and no table.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use codegraph_core::node_id::hash_content;
use codegraph_core::types::{FileRecord, Language};
use codegraph_store::Store;
use serde_json::Value;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Appears only in the outside file's body.
const MARKER: &str = "OUTSIDE-CLI-MARKER-5527";
/// Appears in the outside file's stored signature and docstring, which no
/// node view of a refused file prints either.
const SIGNATURE_MARKER: &str = "OUTSIDE-CLI-SIGNATURE-5527";
/// Appears only in the contained file.
const INSIDE_MARKER: &str = "INSIDE-CLI-MARKER-5527";
/// The escaping name the outside file is stored under.
const STORED: &str = "../outside/secret.ts";
/// The contained file, stored as a scan would store it.
const INSIDE: &str = "src/inside.ts";
/// The one variable of a cleared child environment that matters: its value
/// must never reach an output or the database.
const SECRET_VAR: &str = "CG_PROBE_SECRET";

/// Owns the sandbox and removes it on drop.
struct Sandbox {
    base: PathBuf,
    /// When set, every `codegraph` run gets a cleared environment holding
    /// [`SECRET_VAR`] set to this value plus the sandbox's own isolation.
    secret: Option<String>,
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

impl Sandbox {
    fn repo(&self) -> PathBuf {
        self.base.join("repo")
    }

    fn registry(&self) -> PathBuf {
        self.base.join("mcp-registry")
    }

    /// The tree whose database is swapped into `repo`.
    #[cfg(unix)]
    fn other(&self) -> PathBuf {
        self.base.join("other")
    }
}

/// A new, empty sandbox directory.
fn new_sandbox() -> Sandbox {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let base = std::env::temp_dir().join(format!(
        "cg-cli-outside-{}-{nanos}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&base).unwrap();
    Sandbox { base, secret: None }
}

/// Writes `outside/secret.ts` and `repo/src/inside.ts`.
fn write_tree(sandbox: &Sandbox) {
    let outside = sandbox.base.join("outside");
    let repo = sandbox.repo();
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(
        outside.join("secret.ts"),
        format!(
            "/** Says {SIGNATURE_MARKER}. */\n\
             export function outsideMarkerFn(tag: string = \"{SIGNATURE_MARKER}\"): string {{\n  \
             return \"{MARKER}\" + tag;\n}}\n\
             export function outsideCaller(): string {{\n  return outsideMarkerFn();\n}}\n"
        ),
    )
    .unwrap();
    fs::write(
        repo.join(INSIDE),
        format!("export function insideMarkerFn(): string {{\n  return \"{INSIDE_MARKER}\";\n}}\n"),
    )
    .unwrap();
}

/// Extracts `relative` under `root` and stores it, with the file's real hash,
/// size and modification time, under `stored`.
fn record(store: &mut Store, root: &Path, relative: &str, stored: &str) {
    let absolute = root.join(relative);
    let text = fs::read_to_string(&absolute).unwrap();
    let mut result = codegraph_extract::extract_file(root, relative).unwrap();
    for node in &mut result.nodes {
        node.file_path = stored.to_string();
    }
    for reference in &mut result.unresolved_references {
        reference.file_path = stored.to_string();
    }
    let metadata = fs::metadata(&absolute).unwrap();
    store
        .upsert_file(&FileRecord {
            path: stored.to_string(),
            content_hash: hash_content(&text),
            language: Language::TypeScript,
            size: metadata.len() as i64,
            modified_at: metadata
                .modified()
                .unwrap()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
            indexed_at: 0,
            node_count: result.nodes.len() as i64,
            errors: Vec::new(),
            generated: false,
        })
        .unwrap();
    store.upsert_nodes(&result.nodes).unwrap();
    store.insert_edges(&result.edges).unwrap();
    store
        .insert_unresolved_refs(&result.unresolved_references)
        .unwrap();
}

/// A Current index of `repo` holding [`INSIDE`] as itself and
/// `outside/secret.ts` under [`STORED`].
fn sandbox() -> Sandbox {
    let sandbox = new_sandbox();
    write_tree(&sandbox);
    let outside = sandbox.base.join("outside");
    let repo = sandbox.repo();
    fs::create_dir_all(repo.join(".codegraph")).unwrap();

    let mut store = Store::open(&repo.join(".codegraph").join("codegraph.db")).unwrap();
    record(&mut store, &repo, INSIDE, INSIDE);
    record(&mut store, &outside, "secret.ts", STORED);
    drop(store);
    let paths = codegraph_core::IndexPaths::resolve(&repo, None).unwrap();
    codegraph_store::test_support::finalize_current_test_fixture(&paths).unwrap();
    sandbox
}

/// One finished `codegraph` run.
struct Run {
    what: String,
    stdout: String,
    stderr: String,
    ok: bool,
}

impl Run {
    /// Whether the run printed any of `markers`, as one report line per
    /// marker. A failed run is a test failure in itself.
    fn printed(&self, markers: &[&str]) -> Vec<String> {
        assert!(self.ok, "{}: failed\n{}", self.what, self.stderr);
        markers
            .iter()
            .filter(|marker| self.stdout.contains(*marker) || self.stderr.contains(*marker))
            .map(|marker| {
                format!(
                    "{} serves {marker}:\nstdout:\n{}\nstderr:\n{}",
                    self.what, self.stdout, self.stderr
                )
            })
            .collect()
    }

    /// Whether the run printed the outside file's text.
    fn outside_text(&self) -> Vec<String> {
        self.printed(&[MARKER])
    }

    /// Whether the run printed the outside file's text, or the signature or
    /// docstring stored for it: what a node view of a refused file must not.
    fn outside_node_view(&self) -> Vec<String> {
        self.printed(&[MARKER, SIGNATURE_MARKER])
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("{}: stdout is not JSON ({e}):\n{}", self.what, self.stdout))
    }
}

/// The `codegraph` binary with the daemon, watcher and MCP registry kept
/// inside the sandbox.
fn codegraph(sandbox: &Sandbox) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codegraph"));
    if let Some(secret) = &sandbox.secret {
        command
            .env_clear()
            .env(SECRET_VAR, secret)
            .env("HOME", sandbox.base.join("home"));
    }
    command
        .current_dir(&sandbox.base)
        .env("CODEGRAPH_NO_DAEMON", "1")
        .env("CODEGRAPH_NO_WATCH", "1")
        .env("CODEGRAPH_MCP_REGISTRY_DIR", sandbox.registry())
        .stdin(Stdio::null());
    command
}

/// Fails with every report line `served` holds.
fn assert_none_served(served: &[String]) {
    assert!(served.is_empty(), "{}", served.join("\n\n"));
}

/// Runs `codegraph <args>` against the sandbox's project, `-p` appended.
fn run(sandbox: &Sandbox, args: &[&str]) -> Run {
    let mut command = codegraph(sandbox);
    command.args(args).arg("-p").arg(sandbox.repo());
    finish(command, args.join(" "))
}

/// Runs the lifecycle command `codegraph <verb> <project>`.
#[cfg(unix)]
fn lifecycle(sandbox: &Sandbox, verb: &str, project: &Path) -> Run {
    let mut command = codegraph(sandbox);
    command.arg(verb).arg(project);
    finish(command, format!("{verb} {}", project.display()))
}

fn finish(mut command: Command, args: String) -> Run {
    let output = command.output().expect("run codegraph");
    Run {
        what: format!("codegraph {args}"),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        ok: output.status.success(),
    }
}

#[test]
fn node_serves_no_text_of_a_stored_file_outside_the_root() {
    let sandbox = sandbox();
    let mut served = Vec::new();
    for args in [
        vec!["node", STORED],
        vec!["node", STORED, "--symbols-only"],
        vec!["node", "outsideMarkerFn"],
        vec!["node", "outsideCaller"],
    ] {
        let run = run(&sandbox, &args);
        served.extend(run.outside_node_view());
        // The stored row was found: its path is named.
        assert!(run.stdout.contains(STORED), "{}: {}", run.what, run.stdout);
    }
    assert_none_served(&served);
}

#[test]
fn node_still_serves_a_contained_file() {
    let sandbox = sandbox();
    for args in [vec!["node", INSIDE], vec!["node", "insideMarkerFn"]] {
        let run = run(&sandbox, &args);
        assert!(run.ok, "{}: failed\n{}", run.what, run.stderr);
        assert!(
            run.stdout.contains(INSIDE_MARKER),
            "{} must serve the contained file:\n{}",
            run.what,
            run.stdout
        );
    }
}

#[test]
fn explore_serves_no_text_of_a_stored_file_outside_the_root() {
    let sandbox = sandbox();
    let mut served = Vec::new();
    for query in [
        "outsideMarkerFn",
        "outsideMarkerFn outsideCaller insideMarkerFn",
    ] {
        served.extend(run(&sandbox, &["explore", query]).outside_text());
    }
    assert_none_served(&served);
}

#[test]
fn context_serves_no_text_of_a_stored_file_outside_the_root() {
    let sandbox = sandbox();
    let mut served = Vec::new();
    for format in ["markdown", "json"] {
        let run = run(
            &sandbox,
            &[
                "context",
                "--format",
                format,
                "outsideMarkerFn",
                "outsideCaller",
            ],
        );
        if format == "json" {
            // Still the usual document.
            let json = run.json();
            assert!(json["nodes"].is_array(), "{}: {json}", run.what);
            assert!(json["codeBlocks"].is_array(), "{}: {json}", run.what);
        }
        served.extend(run.outside_text());
    }
    assert_none_served(&served);
}

#[test]
fn the_json_envelope_serves_no_text_of_a_stored_file_outside_the_root() {
    let sandbox = sandbox();
    let mut served = Vec::new();
    for (command, args) in [
        ("node", vec!["node", STORED, "--json"]),
        ("node", vec!["node", STORED, "--symbols-only", "--json"]),
        ("node", vec!["node", "outsideMarkerFn", "--json"]),
        ("explore", vec!["explore", "outsideMarkerFn", "--json"]),
    ] {
        let run = run(&sandbox, &args);
        // The envelope keeps its shape: a successful answer, never an error.
        let json = run.json();
        assert_eq!(json["command"], command, "{}: {json}", run.what);
        assert_eq!(json["isError"], false, "{}: {json}", run.what);
        assert!(json["output"].is_string(), "{}: {json}", run.what);
        if command == "node" {
            served.extend(run.outside_node_view());
        } else {
            served.extend(run.outside_text());
        }
    }
    assert_none_served(&served);
}

#[test]
fn prompt_hook_serves_no_text_of_a_stored_file_outside_the_root() {
    let sandbox = sandbox();
    let mut served = Vec::new();
    // The call form is a verified code token: the full explore injection.
    for query in [
        "outsideMarkerFn()",
        "fix outsideCaller() and outsideMarkerFn()",
    ] {
        let run = run(&sandbox, &["prompt-hook", "--query", query]);
        served.extend(run.outside_text());
    }
    assert_none_served(&served);
}

/// `serve --mcp` over stdio: `initialize`, then one `tools/call` per entry of
/// `calls`, each answer read within a deadline; stdin is closed at the end and
/// the server must exit. Returns the `tools/call` responses in order.
#[cfg(unix)]
fn serve_mcp(sandbox: &Sandbox, calls: &[(&str, Value)]) -> Vec<Value> {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use serde_json::json;

    let mut child = codegraph(sandbox)
        .args(["serve", "--mcp", "--path"])
        .arg(sandbox.repo())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn serve --mcp");
    let mut stdin = child.stdin.take().expect("child stdin");
    let stdout = child.stdout.take().expect("child stdout");
    let (lines, received) = mpsc::channel::<String>();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if lines.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    let answer = |id: u64| -> Value {
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = received
                .recv_timeout(left)
                .unwrap_or_else(|e| panic!("no answer to request {id}: {e}"));
            if let Ok(value) = serde_json::from_str::<Value>(line.trim())
                && value.get("id") == Some(&json!(id))
            {
                return value;
            }
        }
    };
    let send = |stdin: &mut std::process::ChildStdin, frame: Value| {
        writeln!(stdin, "{frame}").unwrap();
        stdin.flush().unwrap();
    };

    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "outside-root-serving", "version": "0" }
            }
        }),
    );
    let init = answer(0);
    assert_eq!(
        init["result"]["serverInfo"]["name"], "codegraph",
        "{init:#}"
    );
    send(
        &mut stdin,
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    );
    let mut responses = Vec::new();
    for (id, (tool, arguments)) in (1u64..).zip(calls) {
        send(
            &mut stdin,
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": { "name": tool, "arguments": arguments },
            }),
        );
        responses.push(answer(id));
    }

    drop(stdin);
    let exit_by = Instant::now() + Duration::from_secs(10);
    let exited = loop {
        if child.try_wait().expect("poll serve --mcp").is_some() {
            break true;
        }
        if Instant::now() > exit_by {
            let _ = child.kill();
            let _ = child.wait();
            break false;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    reader.join().expect("stdout reader");
    assert!(exited, "serve --mcp must exit after stdin closes");
    responses
}

#[cfg(unix)]
#[test]
fn serve_mcp_serves_no_text_of_a_stored_file_outside_the_root() {
    use serde_json::json;

    let sandbox = sandbox();
    let calls = [
        ("codegraph_node", json!({ "file": STORED })),
        (
            "codegraph_node",
            json!({ "file": STORED, "symbolsOnly": true }),
        ),
        (
            "codegraph_node",
            json!({ "symbol": "outsideMarkerFn", "includeCode": true }),
        ),
        ("codegraph_explore", json!({ "query": "outsideMarkerFn" })),
    ];
    let responses = serve_mcp(&sandbox, &calls);
    let mut served = Vec::new();
    for ((tool, arguments), response) in calls.iter().zip(&responses) {
        let what = format!("serve --mcp {tool} {arguments}");
        // The usual result shape: one text item, never an error.
        assert!(response.get("error").is_none(), "{what}: {response:#}");
        let result = &response["result"];
        assert_ne!(
            result.get("isError"),
            Some(&json!(true)),
            "{what}: {response:#}"
        );
        let content = result["content"].as_array().expect("a content array");
        assert_eq!(content.len(), 1, "{what}: {response:#}");
        let text = content[0]["text"].as_str().expect("a text item");
        let markers: &[&str] = if *tool == "codegraph_node" {
            &[MARKER, SIGNATURE_MARKER]
        } else {
            &[MARKER]
        };
        for marker in markers {
            if text.contains(marker) {
                served.push(format!("{what} serves {marker}:\n{text}"));
            }
        }
    }
    assert_none_served(&served);
}

// ---- A swapped-in database and links into the process environment ---------

/// The value [`SECRET_VAR`] carries in a cleared child environment.
#[cfg(target_os = "linux")]
fn secret_value() -> String {
    format!("cgprobe-sentinel-{}-4417", std::process::id())
}

/// One report line per text cell, in any table of `repo`'s database, that
/// holds `needle`. Opened with `immutable=1`, so the probe leaves no sidecar.
#[cfg(target_os = "linux")]
fn db_hits(repo: &Path, needle: &str) -> Vec<String> {
    use rusqlite::{Connection, OpenFlags};

    let db = repo.join(".codegraph").join("codegraph.db");
    let connection = Connection::open_with_flags(
        format!("file:{}?immutable=1", db.display()),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .unwrap();
    let tables: Vec<String> = connection
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let mut hits = Vec::new();
    for table in tables {
        let Ok(mut columns) = connection.prepare(&format!("PRAGMA table_info(\"{table}\")")) else {
            continue;
        };
        let columns: Vec<String> = columns
            .query_map([], |row| row.get(1))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for column in columns {
            let count: Result<i64, _> = connection.query_row(
                &format!(
                    "SELECT count(*) FROM \"{table}\" \
                     WHERE instr(CAST(\"{column}\" AS BLOB), CAST(?1 AS BLOB)) > 0"
                ),
                [needle],
                |row| row.get(0),
            );
            if let Ok(count) = count
                && count > 0
            {
                hits.push(format!(
                    "the database holds {needle} in {table}.{column} ({count} rows)"
                ));
            }
        }
    }
    hits
}

/// `serve --mcp` answers to `calls`, as one report line per marker of
/// `markers` an answer holds. Every answer must keep the usual shape: one
/// text item, never an error.
#[cfg(unix)]
fn mcp_served(sandbox: &Sandbox, calls: &[(&str, Value)], markers: &[&str]) -> Vec<String> {
    use serde_json::json;

    let responses = serve_mcp(sandbox, calls);
    let mut served = Vec::new();
    for ((tool, arguments), response) in calls.iter().zip(&responses) {
        let what = format!("serve --mcp {tool} {arguments}");
        assert!(response.get("error").is_none(), "{what}: {response:#}");
        let result = &response["result"];
        assert_ne!(
            result.get("isError"),
            Some(&json!(true)),
            "{what}: {response:#}"
        );
        let content = result["content"].as_array().expect("a content array");
        assert_eq!(content.len(), 1, "{what}: {response:#}");
        let text = content[0]["text"].as_str().expect("a text item");
        for marker in markers {
            if text.contains(marker) {
                served.push(format!("{what} serves {marker}:\n{text}"));
            }
        }
    }
    served
}

/// `repo` indexed by `init`, then its `codegraph.db` replaced by that of
/// `other/`, which holds [`INSIDE`] and `extra`, and, with `seed_outside`,
/// `outside/secret.ts` stored under [`STORED`]. The database arrives as a
/// pull writes a tracked file over an ignored one: a new file renamed into
/// place. `repo`'s state slots stay as its own `init` wrote them.
#[cfg(unix)]
fn swapped_sandbox(seed_outside: bool, extra: &[(&str, &str)]) -> Sandbox {
    let sandbox = new_sandbox();
    write_tree(&sandbox);
    let (repo, other) = (sandbox.repo(), sandbox.other());
    fs::create_dir_all(other.join("src")).unwrap();
    fs::copy(repo.join(INSIDE), other.join(INSIDE)).unwrap();
    for (path, text) in extra {
        fs::write(other.join(path), text).unwrap();
    }
    for project in [&repo, &other] {
        let init = lifecycle(&sandbox, "init", project);
        assert!(init.ok, "{}: failed\n{}", init.what, init.stderr);
    }
    let db = |root: &Path| root.join(".codegraph").join("codegraph.db");
    if seed_outside {
        let mut store = Store::open(&db(&other)).unwrap();
        record(
            &mut store,
            &sandbox.base.join("outside"),
            "secret.ts",
            STORED,
        );
    }
    for sidecar in ["codegraph.db-wal", "codegraph.db-shm"] {
        let path = other.join(".codegraph").join(sidecar);
        assert!(
            !path.exists(),
            "{} must be checkpointed away",
            path.display()
        );
    }
    let staged = repo.join(".codegraph").join(".swap.tmp");
    fs::copy(db(&other), &staged).unwrap();
    unbind_state_slots(&repo);
    fs::rename(&staged, db(&repo)).unwrap();
    sandbox
}

/// Drops `databaseBinding` from `repo`'s state slots, as a release before
/// bindings wrote them; the slot checksum does not cover the field. A database
/// renamed over the one a bound slot names is refused before any of its rows
/// is read (`tests/c_early_index/database_binding.rs` covers that). One that
/// arrives before the first sync binds the slot is served and bound like the
/// project's own, so its rows must still stay inside the root.
#[cfg(unix)]
fn unbind_state_slots(repo: &Path) {
    let paths = codegraph_core::IndexPaths::resolve(repo, None).unwrap();
    for slot in paths.state_slots() {
        let Ok(bytes) = fs::read(&slot) else {
            continue;
        };
        let mut state: Value = serde_json::from_slice(&bytes).unwrap();
        let fields = state
            .as_object_mut()
            .expect("a state slot is a JSON object");
        if fields.remove("databaseBinding").is_some() {
            fs::write(&slot, serde_json::to_vec(&state).unwrap()).unwrap();
        }
    }
    assert_eq!(
        Store::extraction_status(&paths),
        codegraph_store::ExtractionStatus::Current,
        "an unbound slot is still Current"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_link_to_the_process_environment_puts_none_of_it_in_the_index() {
    let mut sandbox = new_sandbox();
    write_tree(&sandbox);
    std::os::unix::fs::symlink("/proc/self/environ", sandbox.repo().join("src/env_link.rb"))
        .unwrap();
    let secret = secret_value();
    sandbox.secret = Some(secret.clone());

    let mut served = lifecycle(&sandbox, "init", &sandbox.repo()).printed(&[&secret]);
    for args in [
        vec!["search", SECRET_VAR],
        vec!["files"],
        vec!["files", "--json"],
        vec!["export"],
    ] {
        served.extend(run(&sandbox, &args).printed(&[&secret]));
    }
    served.extend(db_hits(&sandbox.repo(), &secret));
    assert_none_served(&served);
}

#[cfg(unix)]
#[test]
fn a_swapped_in_database_serves_no_text_outside_the_root() {
    use serde_json::json;

    let sandbox = swapped_sandbox(true, &[]);
    let mut served = Vec::new();
    for args in [
        vec!["node", STORED],
        vec!["node", STORED, "--symbols-only"],
        vec!["node", "outsideMarkerFn"],
    ] {
        let run = run(&sandbox, &args);
        served.extend(run.outside_node_view());
        // The swapped-in row was found: its path is named.
        assert!(run.stdout.contains(STORED), "{}: {}", run.what, run.stdout);
    }
    served.extend(run(&sandbox, &["explore", "outsideMarkerFn"]).outside_text());
    for format in ["markdown", "json"] {
        let args = [
            "context",
            "--format",
            format,
            "outsideMarkerFn",
            "outsideCaller",
        ];
        served.extend(run(&sandbox, &args).outside_text());
    }
    served.extend(mcp_served(
        &sandbox,
        &[
            ("codegraph_node", json!({ "file": STORED })),
            (
                "codegraph_node",
                json!({ "symbol": "outsideMarkerFn", "includeCode": true }),
            ),
        ],
        &[MARKER, SIGNATURE_MARKER],
    ));
    let sync = lifecycle(&sandbox, "sync", &sandbox.repo());
    assert!(sync.ok, "{}: failed\n{}", sync.what, sync.stderr);
    assert_none_served(&served);
}

/// The swapped-in database keeps a row in stored form, `src/env_link.rb`;
/// the project puts a link of that name to `/proc/self/environ` beside it.
#[cfg(target_os = "linux")]
#[test]
fn a_swapped_in_row_linked_to_the_process_environment_serves_none_of_it() {
    use serde_json::json;

    const LINKED: &str = "src/env_link.rb";
    let mut sandbox = swapped_sandbox(false, &[(LINKED, "CG_PROBE_SECRET = \"placeholder\"\n")]);
    std::os::unix::fs::symlink("/proc/self/environ", sandbox.repo().join(LINKED)).unwrap();
    let secret = secret_value();
    sandbox.secret = Some(secret.clone());

    let mut served = Vec::new();
    for args in [vec!["node", LINKED], vec!["node", SECRET_VAR]] {
        let run = run(&sandbox, &args);
        served.extend(run.printed(&[&secret]));
        // The swapped-in row was found: its path is named.
        assert!(run.stdout.contains(LINKED), "{}: {}", run.what, run.stdout);
    }
    served.extend(run(&sandbox, &["explore", SECRET_VAR]).printed(&[&secret]));
    served.extend(mcp_served(
        &sandbox,
        &[
            ("codegraph_node", json!({ "file": LINKED })),
            (
                "codegraph_node",
                json!({ "symbol": SECRET_VAR, "includeCode": true }),
            ),
        ],
        &[&secret],
    ));
    served.extend(lifecycle(&sandbox, "sync", &sandbox.repo()).printed(&[&secret]));
    served.extend(run(&sandbox, &["search", SECRET_VAR]).printed(&[&secret]));
    served.extend(db_hits(&sandbox.repo(), &secret));
    assert_none_served(&served);
}

/// The swapped-in database's row outside the root leads a sync to read no
/// control file outside it: `package.json` beside `repo/` and in `outside/`
/// hold text whose digest no `control_inputs:` row may carry, and no row may
/// name a path outside the root.
#[cfg(unix)]
#[test]
fn a_swapped_in_row_outside_the_root_leads_sync_to_no_control_input_out_of_it() {
    let sandbox = swapped_sandbox(true, &[]);
    let mut outside = Vec::new();
    for relative in ["package.json", "angular.json", "outside/package.json"] {
        let text = format!("{{\"name\": \"OUTSIDE-CONTROL-{relative}\"}}\n");
        fs::write(sandbox.base.join(relative), &text).unwrap();
        outside.push((relative, hash_content(&text)));
    }
    fs::write(
        sandbox.repo().join("src/added.ts"),
        "export const added = 1;\n",
    )
    .unwrap();
    let sync = lifecycle(&sandbox, "sync", &sandbox.repo());
    assert!(sync.ok, "{}: failed\n{}", sync.what, sync.stderr);

    let store = Store::open(&sandbox.repo().join(".codegraph").join("codegraph.db")).unwrap();
    let mut escapes = Vec::new();
    let mut rows = 0;
    for kind in ["js", "csharp", "rust", "go"] {
        let Some(row) = store
            .get_project_metadata(&format!("control_inputs:{kind}"))
            .unwrap()
        else {
            continue;
        };
        rows += 1;
        let digests: std::collections::BTreeMap<String, Option<String>> =
            serde_json::from_str(&row).unwrap();
        for (key, digest) in &digests {
            let path = key.strip_prefix("dir:").unwrap_or(key);
            if path != "." && (path.starts_with('/') || path.split('/').any(|part| part == "..")) {
                escapes.push(format!("control_inputs:{kind} names {key}"));
            }
            for (relative, hash) in &outside {
                if digest.as_deref() == Some(hash.as_str()) {
                    escapes.push(format!("control_inputs:{kind} {key} holds {relative}"));
                }
            }
        }
    }
    assert_eq!(rows, 4, "every kind's row is written");
    assert!(escapes.is_empty(), "{}", escapes.join("\n"));
}
