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

/// Owns the sandbox and removes it on drop.
struct Sandbox {
    base: PathBuf,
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
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let base = std::env::temp_dir().join(format!(
        "cg-cli-outside-{}-{nanos}-{seq}",
        std::process::id()
    ));
    let sandbox = Sandbox { base };
    let outside = sandbox.base.join("outside");
    let repo = sandbox.repo();
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::create_dir_all(repo.join(".codegraph")).unwrap();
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
    let repo = sandbox.repo();
    let mut command = codegraph(sandbox);
    command.args(args).arg("-p").arg(&repo);
    let output = command.output().expect("run codegraph");
    Run {
        what: format!("codegraph {}", args.join(" ")),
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
