//! The real binary's MCP answers name a symbol's node id as
//! `CODEGRAPH_MCP_NODE_IDS` says (`off`, `ambiguous`, the default, or `all`),
//! and link a symbol's line to the viewer `CODEGRAPH_UI_BASE_URL` names, only
//! in an answer about the session's default project. A value either variable
//! cannot use is reported on stderr and its default applies. Explore answers
//! read the same whatever both say. The sessions are direct
//! (`CODEGRAPH_NO_DAEMON=1`), so the server that answers is the process the
//! test starts, with the environment it is given.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use codegraph_core::node_id::generate_node_id;
use codegraph_core::types::NodeKind;
use serde_json::{Value, json};

/// How long one request may wait for its reply.
const REPLY_WITHIN: Duration = Duration::from_secs(60);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codegraph"))
}

/// The node id of the function `name` declared at `line` of `file`.
fn function_id(file: &str, name: &str, line: u32) -> String {
    generate_node_id(file, NodeKind::Function, name, line)
}

/// `id` as the viewer's hash route spells it: each `/`-separated part
/// encoded as `encodeURIComponent` encodes it. A function id holds one `:`.
fn route_id(id: &str) -> String {
    id.replace(':', "%3A")
}

/// A scratch folder with the registries every process the test starts uses;
/// removed on drop.
struct Scratch {
    base: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "cg-node-ids-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&base).unwrap();
        Self { base }
    }

    /// A `codegraph` command in `cwd` with this scratch's registries, no
    /// daemon, no watcher, and neither variable set.
    fn command(&self, cwd: &Path) -> Command {
        let mut command = Command::new(bin());
        command
            .current_dir(cwd)
            .env_remove("CODEGRAPH_DIR")
            .env_remove("CODEGRAPH_MCP_NODE_IDS")
            .env_remove("CODEGRAPH_UI_BASE_URL")
            .env_remove("CODEGRAPH_MCP_MAX_OUTPUT_BYTES")
            .env_remove("CODEGRAPH_MCP_AUTO_INIT")
            .env_remove("CODEGRAPH_DEBUG")
            .env_remove("RUST_LOG")
            .env("CODEGRAPH_NO_DAEMON", "1")
            .env("CODEGRAPH_NO_WATCH", "1")
            .env("CODEGRAPH_MCP_REGISTRY_DIR", self.base.join("mcp-registry"))
            .env(
                "CODEGRAPH_HTTP_REGISTRY_DIR",
                self.base.join("http-registry"),
            );
        command
    }

    /// `name/` with `files`, indexed.
    fn indexed(&self, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let project = self.base.join(name);
        for (rel, source) in files {
            let path = project.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, source).unwrap();
        }
        let output = self
            .command(&self.base)
            .arg("init")
            .arg(&project)
            .stdin(Stdio::null())
            .output()
            .expect("run codegraph init");
        assert!(
            output.status.success(),
            "init failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        project
    }

    /// `project/`: two files that each define a function `run`, one that
    /// defines `only_here`, and `main`, which calls the `run` of `src/a.ts`.
    fn project(&self) -> PathBuf {
        self.indexed(
            "project",
            &[
                ("src/a.ts", "export function run(): number {\n  return 1;\n}\n"),
                ("src/b.ts", "export function run(): number {\n  return 2;\n}\n"),
                (
                    "src/only.ts",
                    "export function only_here(): number {\n  return 3;\n}\n",
                ),
                (
                    "src/main.ts",
                    "import { run } from './a';\nexport function main(): number {\n  return run();\n}\n",
                ),
            ],
        )
    }

    /// `other/`, another project, with one function `run`.
    fn other_project(&self) -> PathBuf {
        self.indexed(
            "other",
            &[(
                "src/x.ts",
                "export function run(): number {\n  return 9;\n}\n",
            )],
        )
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// A running `serve --mcp` whose stderr goes to a file, read once it exits.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    stderr_path: PathBuf,
    next_id: i64,
}

impl Session {
    /// `serve --mcp` with `args` from `cwd`, its handshake done, with each of
    /// `env` set.
    fn start(
        scratch: &Scratch,
        cwd: &Path,
        args: &[&str],
        env: &[(&str, &str)],
        label: &str,
    ) -> Self {
        let stderr_path = scratch.base.join(format!("{label}.stderr"));
        let stderr = fs::File::create(&stderr_path).unwrap();
        let mut command = scratch.command(cwd);
        command.arg("serve").arg("--mcp").args(args);
        for (key, value) in env {
            command.env(key, value);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr))
            .spawn()
            .expect("spawn serve --mcp");
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().expect("child stdout"));
        let mut session = Self {
            child,
            stdin,
            stdout,
            stderr_path,
            next_id: 2,
        };
        session.send(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "node-ids-test", "version": "0" }
            }
        }));
        session.reply(1);
        session.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        session
    }

    fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    /// The response with `id`.
    fn reply(&mut self, id: i64) -> Value {
        let deadline = Instant::now() + REPLY_WITHIN;
        loop {
            assert!(Instant::now() < deadline, "no reply {id} in time");
            let mut line = String::new();
            let read = self.stdout.read_line(&mut line).expect("read stdout");
            assert!(read > 0, "serve --mcp closed stdout before reply {id}");
            if let Ok(value) = serde_json::from_str::<Value>(line.trim())
                && value.get("id").and_then(Value::as_i64) == Some(id)
            {
                return value;
            }
        }
    }

    /// The answer text of the tool call `name` with `arguments`, which must
    /// not be an error.
    fn text(&mut self, name: &str, arguments: Value) -> String {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }));
        let result = self.reply(id)["result"].clone();
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        assert_ne!(result["isError"], json!(true), "{name}: {text}");
        text
    }

    /// Close stdin, wait for the exit, and return what the session wrote on
    /// stderr.
    fn finish(mut self) -> String {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if self.child.try_wait().expect("wait").is_some() {
                break;
            }
            if Instant::now() > deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                panic!("serve --mcp did not exit after stdin closed");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        fs::read_to_string(&self.stderr_path).unwrap_or_default()
    }
}

#[test]
fn each_mode_names_the_ids_it_says() {
    let scratch = Scratch::new("modes");
    let project = scratch.project();
    let pinned = ["--path", project.to_str().unwrap()];
    let a = function_id("src/a.ts", "run", 1);
    let only = function_id("src/only.ts", "only_here", 1);

    let mut off = Session::start(
        &scratch,
        &scratch.base,
        &pinned,
        &[("CODEGRAPH_MCP_NODE_IDS", "off")],
        "off",
    );
    let text = off.text("codegraph_search", json!({ "query": "run" }));
    assert!(
        text.contains("### run (function)\nsrc/a.ts:1\n"),
        "off: {text}"
    );
    assert!(!text.contains(" · id: "), "off: {text}");
    let stderr = off.finish();
    assert!(!stderr.contains("CODEGRAPH_MCP_NODE_IDS"), "off: {stderr}");

    let mut all = Session::start(
        &scratch,
        &scratch.base,
        &pinned,
        &[("CODEGRAPH_MCP_NODE_IDS", "all")],
        "all",
    );
    let text = all.text("codegraph_search", json!({ "query": "only_here" }));
    assert!(
        text.contains(&format!("### only_here (function) · id: {only}\n")),
        "all: {text}"
    );
    all.finish();

    let mut default = Session::start(&scratch, &scratch.base, &pinned, &[], "default");
    let text = default.text("codegraph_search", json!({ "query": "run" }));
    assert!(
        text.contains(&format!("### run (function) · id: {a}\nsrc/a.ts:1\n")),
        "default: {text}"
    );
    let text = default.text("codegraph_search", json!({ "query": "only_here" }));
    assert!(!text.contains(" · id: "), "default: {text}");
    default.finish();
}

#[test]
fn a_mode_it_cannot_use_is_reported_and_ambiguous_applies() {
    let scratch = Scratch::new("bad-mode");
    let project = scratch.project();
    let a = function_id("src/a.ts", "run", 1);
    let mut session = Session::start(
        &scratch,
        &scratch.base,
        &["--path", project.to_str().unwrap()],
        &[("CODEGRAPH_MCP_NODE_IDS", "ALL")],
        "bad-mode",
    );
    let text = session.text("codegraph_search", json!({ "query": "run" }));
    assert!(
        text.contains(&format!("### run (function) · id: {a}\n")),
        "{text}"
    );
    let text = session.text("codegraph_search", json!({ "query": "only_here" }));
    assert!(!text.contains(" · id: "), "{text}");
    let stderr = session.finish();
    assert_eq!(
        stderr
            .matches("[CodeGraph MCP] CODEGRAPH_MCP_NODE_IDS=\"ALL\" is not off, ambiguous or all; using ambiguous.")
            .count(),
        1,
        "stderr: {stderr}"
    );
}

#[test]
fn a_default_project_answer_links_each_symbol_to_the_viewer() {
    let scratch = Scratch::new("links");
    let project = scratch.project();
    let other = scratch.other_project();
    let a = function_id("src/a.ts", "run", 1);
    let only = function_id("src/only.ts", "only_here", 1);
    let main = function_id("src/main.ts", "main", 2);
    // The address without its last `/`, which the session adds.
    let base = "http://127.0.0.1:7777/cg";
    let view = |id: &str, line: usize| format!(" · view: {base}/#/s/{}?hl={line}", route_id(id));
    // A session started in the project, which is its default one.
    let mut session = Session::start(
        &scratch,
        &project,
        &[],
        &[("CODEGRAPH_UI_BASE_URL", base)],
        "links",
    );

    let text = session.text("codegraph_search", json!({ "query": "run" }));
    assert!(
        text.contains(&format!(
            "### run (function) · id: {a}{}\nsrc/a.ts:1\n",
            view(&a, 1)
        )),
        "{text}"
    );
    let text = session.text("codegraph_search", json!({ "query": "only_here" }));
    assert!(
        text.contains(&format!("### only_here (function){}\n", view(&only, 1))),
        "{text}"
    );
    // The project named by its own path is the default project.
    let text = session.text(
        "codegraph_search",
        json!({ "query": "only_here", "projectPath": project.to_str().unwrap() }),
    );
    assert!(text.contains(&view(&only, 1)), "{text}");

    let text = session.text(
        "codegraph_callers",
        json!({ "symbol": "run", "file": "src/a.ts" }),
    );
    assert!(
        text.lines()
            .any(|line| line.starts_with("- main (function) - src/main.ts:")
                && line.ends_with(&view(&main, 2))),
        "{text}"
    );
    let text = session.text("codegraph_node", json!({ "symbol": "run" }));
    assert!(
        text.contains(&format!(
            "- `run` (function) — src/a.ts:1 · id: {a}{}",
            view(&a, 1)
        )),
        "{text}"
    );
    let text = session.text(
        "codegraph_node",
        json!({ "symbol": "run", "file": "src/a.ts" }),
    );
    assert!(
        text.starts_with(&format!("## run (function) · id: {a}{}\n", view(&a, 1))),
        "{text}"
    );

    // Impact and a file's symbol map name ids but link nothing.
    let text = session.text(
        "codegraph_impact",
        json!({ "symbol": "run", "file": "src/a.ts" }),
    );
    assert!(text.contains(&format!("run:1 (id: {a})")), "{text}");
    assert!(!text.contains(" · view: "), "{text}");
    let text = session.text(
        "codegraph_node",
        json!({ "file": "src/a.ts", "symbolsOnly": true }),
    );
    assert!(text.contains(&format!(" — :1 · id: {a}")), "{text}");
    assert!(!text.contains(" · view: "), "{text}");

    // Another project's answer links nothing.
    let text = session.text(
        "codegraph_search",
        json!({ "query": "run", "projectPath": other.to_str().unwrap() }),
    );
    assert!(text.contains("### run (function)\nsrc/x.ts:1\n"), "{text}");
    assert!(!text.contains(" · view: "), "{text}");
    let stderr = session.finish();
    assert!(!stderr.contains("CODEGRAPH_UI_BASE_URL"), "{stderr}");

    // A session pinned to the project by `--path` links its answers too.
    let mut pinned = Session::start(
        &scratch,
        &scratch.base,
        &["--path", project.to_str().unwrap()],
        &[("CODEGRAPH_UI_BASE_URL", "https://viewer.example/")],
        "pinned-links",
    );
    let text = pinned.text("codegraph_search", json!({ "query": "only_here" }));
    assert!(
        text.contains(&format!(
            "### only_here (function) · view: https://viewer.example/#/s/{}?hl=1\n",
            route_id(&only)
        )),
        "{text}"
    );
    pinned.finish();
}

#[test]
fn a_viewer_address_it_cannot_use_is_reported_and_links_nothing() {
    let scratch = Scratch::new("bad-base");
    let project = scratch.project();
    for (label, value) in [
        ("scheme", "ftp://127.0.0.1:7777/"),
        ("fragment", "http://127.0.0.1:7777/#/s"),
        ("query", "http://127.0.0.1:7777/?token=x"),
        ("host", "http:///cg/"),
    ] {
        let mut session = Session::start(
            &scratch,
            &scratch.base,
            &["--path", project.to_str().unwrap()],
            &[("CODEGRAPH_UI_BASE_URL", value)],
            label,
        );
        let text = session.text("codegraph_search", json!({ "query": "only_here" }));
        assert!(!text.contains(" · view: "), "{label}: {text}");
        let stderr = session.finish();
        assert_eq!(
            stderr
                .matches(&format!(
                    "[CodeGraph MCP] CODEGRAPH_UI_BASE_URL=\"{value}\" is not"
                ))
                .count(),
            1,
            "{label}: stderr: {stderr}"
        );
    }
}

#[test]
fn an_explore_answer_reads_the_same_whatever_both_variables_say() {
    let scratch = Scratch::new("explore");
    let project = scratch.project();
    let pinned = ["--path", project.to_str().unwrap()];
    let explore = |env: &[(&str, &str)], label: &str| {
        let mut session = Session::start(&scratch, &scratch.base, &pinned, env, label);
        let text = session.text("codegraph_explore", json!({ "query": "run main" }));
        session.finish();
        text
    };
    let plain = explore(&[], "explore-plain");
    let with_both = explore(
        &[
            ("CODEGRAPH_MCP_NODE_IDS", "all"),
            ("CODEGRAPH_UI_BASE_URL", "http://127.0.0.1:7777/"),
        ],
        "explore-both",
    );
    assert!(plain.contains("run"), "{plain}");
    assert_eq!(with_both, plain);
    assert!(!plain.contains(" · id: ") && !plain.contains(" · view: "));
}
