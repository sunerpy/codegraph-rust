//! The real binary's MCP answers stay under the answer cap, which
//! `CODEGRAPH_MCP_MAX_OUTPUT_BYTES` overrides once per process: a value it
//! cannot use is reported on stderr and the default, 45,000 bytes, applies.
//! The sessions are direct (`CODEGRAPH_NO_DAEMON=1`), so the server that
//! answers is the process the test starts, with the environment it is given.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The answer cap when `CODEGRAPH_MCP_MAX_OUTPUT_BYTES` is not set.
const DEFAULT_CAP: usize = 45_000;

/// How long one request may wait for its reply.
const REPLY_WITHIN: Duration = Duration::from_secs(60);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codegraph"))
}

/// A scratch folder with the registries every process the test starts uses;
/// removed on drop.
struct Scratch {
    base: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "cg-output-cap-{label}-{}-{}",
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
    /// daemon, no watcher, no answer cap override and the default node ids
    /// and viewer links.
    fn command(&self, cwd: &Path) -> Command {
        let mut command = Command::new(bin());
        command
            .current_dir(cwd)
            .env_remove("CODEGRAPH_DIR")
            .env_remove("CODEGRAPH_MCP_MAX_OUTPUT_BYTES")
            .env_remove("CODEGRAPH_MCP_NODE_IDS")
            .env_remove("CODEGRAPH_UI_BASE_URL")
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

    /// `project/` with a 2,500-line file `src/long.ts` of 40-byte lines,
    /// indexed.
    fn indexed_project(&self) -> PathBuf {
        let project = self.base.join("project");
        fs::create_dir_all(project.join("src")).unwrap();
        fs::write(project.join("src/long.ts"), forty_byte_lines(2_500)).unwrap();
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
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// `count` source lines of 40 bytes, joined by line breaks with none after
/// the last: a constant first, so the file has a symbol, then comments.
fn forty_byte_lines(count: usize) -> String {
    (1..=count)
        .map(|n| {
            let mut line = if n == 1 {
                "export const first_value = 1; //".to_string()
            } else {
                format!("// line {n:05} of a long file ")
            };
            while line.len() < 40 {
                line.push('.');
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A running `serve --mcp` whose stderr goes to a file, read once it exits.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    stderr_path: PathBuf,
}

impl Session {
    /// `serve --mcp` with `args` from `cwd`, its handshake done, with
    /// `CODEGRAPH_MCP_MAX_OUTPUT_BYTES` set to `cap` when given.
    fn start(scratch: &Scratch, cwd: &Path, args: &[&str], cap: Option<&str>, label: &str) -> Self {
        let stderr_path = scratch.base.join(format!("{label}.stderr"));
        let stderr = fs::File::create(&stderr_path).unwrap();
        let mut command = scratch.command(cwd);
        command.arg("serve").arg("--mcp").args(args);
        if let Some(cap) = cap {
            command.env("CODEGRAPH_MCP_MAX_OUTPUT_BYTES", cap);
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
        };
        session.send(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "output-cap-test", "version": "0" }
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

    /// The result of the tool call `name` with `arguments`.
    fn call(&mut self, id: i64, name: &str, arguments: Value) -> Value {
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }));
        self.reply(id)["result"].clone()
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

/// The text of `result`, with its length and ends for a failure message.
fn text_of(result: &Value) -> (&str, String) {
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    let head = text.chars().take(160).collect::<String>();
    let tail = text
        .chars()
        .rev()
        .take(160)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<String>();
    (text, format!("{} bytes: {head} […] {tail}", text.len()))
}

/// Whether `text` ends with the page hint of a file read from line 1 of 2,500.
fn ends_with_page_hint(text: &str) -> bool {
    text.rsplit_once("\n\n").is_some_and(|(_, hint)| {
        hint.starts_with("(lines 1–")
            && hint.ends_with(
                " of 2500 — pass `offset`/`limit` for another range, or `codegraph_node <symbol>` for one symbol in full)",
            )
    })
}

#[test]
fn an_override_caps_a_direct_sessions_answers() {
    let scratch = Scratch::new("override");
    let project = scratch.indexed_project();
    let mut session = Session::start(
        &scratch,
        &scratch.base,
        &["--path", project.to_str().unwrap()],
        Some("20000"),
        "override",
    );
    let result = session.call(2, "codegraph_node", json!({ "file": "src/long.ts" }));
    let stderr = session.finish();
    let (text, shown) = text_of(&result);
    assert_ne!(result["isError"], json!(true), "{shown}");
    assert!(text.len() <= 20_000, "{shown}");
    assert!(ends_with_page_hint(text), "{shown}");
    assert!(
        !stderr.contains("CODEGRAPH_MCP_MAX_OUTPUT_BYTES"),
        "a valid value is not reported: {stderr}"
    );
}

#[test]
fn a_value_it_cannot_use_is_reported_and_the_default_applies() {
    let scratch = Scratch::new("malformed");
    let project = scratch.indexed_project();
    let mut session = Session::start(
        &scratch,
        &scratch.base,
        &["--path", project.to_str().unwrap()],
        Some("abc"),
        "malformed",
    );
    let result = session.call(2, "codegraph_node", json!({ "file": "src/long.ts" }));
    let stderr = session.finish();
    let (text, shown) = text_of(&result);
    assert_ne!(result["isError"], json!(true), "{shown}");
    assert!(
        text.len() <= DEFAULT_CAP && text.len() > DEFAULT_CAP - 4_096,
        "{shown}"
    );
    assert!(ends_with_page_hint(text), "{shown}");
    assert!(
        stderr.contains(
            "[CodeGraph MCP] CODEGRAPH_MCP_MAX_OUTPUT_BYTES=\"abc\" is not a whole number of bytes from 4096 to 1048576; using 45000."
        ),
        "stderr: {stderr}"
    );
}

#[test]
fn an_answer_naming_a_long_project_path_stays_under_the_cap() {
    let scratch = Scratch::new("long-path");
    let project = scratch.indexed_project();
    let long = std::env::temp_dir().join("p".repeat(60_000));
    let long = long.to_str().unwrap();
    // A session started in the project, without `--path`, and one pinned to it.
    for (label, cwd, args) in [
        ("unpinned", project.clone(), Vec::new()),
        (
            "pinned",
            scratch.base.clone(),
            vec!["--path", project.to_str().unwrap()],
        ),
    ] {
        let mut session = Session::start(&scratch, &cwd, &args, None, label);
        let result = session.call(
            2,
            "codegraph_search",
            json!({ "query": "first_value", "projectPath": long }),
        );
        session.finish();
        let (text, shown) = text_of(&result);
        assert_eq!(result["isError"], json!(true), "{label}: {shown}");
        assert!(
            text.contains("pppppppp"),
            "{label}: the path is not named: {shown}"
        );
        assert!(text.len() <= DEFAULT_CAP, "{label}: {shown}");
    }
}
