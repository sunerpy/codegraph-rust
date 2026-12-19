//! (Windows) A host sees the pipes it gave a session close when the session
//! exits, while the daemon that session started runs on.
//!
//! A host starts `codegraph serve --mcp` with a pipe for each standard stream
//! and waits for stdout and stderr to close before it counts the session as
//! ended. On Windows a process the session creates inherits every inheritable
//! handle of the session, the host's pipes among them, so a detached daemon
//! the session started held them open until it exited, long after the session.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::session_harness::{
    ANSWER_WITHIN, Scratch, command, daemon_pid, exit_within, indexed_mini, initialize_params,
};

/// How long after the session exits each of its output pipes may stay open.
const EOF_WITHIN: Duration = Duration::from_secs(5);

/// The session started with three pipes, and the daemon it started: both are
/// stopped when this drops, the daemon by pid since it is not our child,
/// unless the test has stopped the daemon itself.
struct Started<'a> {
    session: Child,
    project: &'a Path,
    /// Set once the test has stopped the daemon. Its record outlives it, and
    /// by then Windows may have given the pid the record names to another
    /// process.
    daemon_stopped: bool,
}

impl Drop for Started<'_> {
    fn drop(&mut self) {
        if self.session.try_wait().ok().flatten().is_none() {
            let _ = self.session.kill();
            let _ = self.session.wait();
        }
        if self.daemon_stopped {
            return;
        }
        if let Some(pid) = daemon_pid(self.project) {
            stop_daemon(pid);
        }
    }
}

/// Stop the daemon `pid` and wait, at most [`ANSWER_WITHIN`], until it is gone.
fn stop_daemon(pid: u32) {
    let _ = codegraph_daemon::terminate_pid(pid);
    let deadline = Instant::now() + ANSWER_WITHIN;
    while codegraph_daemon::is_process_alive(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
}

/// Write one JSON-RPC line to the session.
fn send(stdin: &mut ChildStdin, value: &Value) {
    writeln!(stdin, "{value}")
        .and_then(|()| stdin.flush())
        .expect("write to the session's stdin");
}

/// The reply to request `id`, within [`ANSWER_WITHIN`].
fn reply(lines: &Receiver<String>, id: i64, stderr: &Mutex<Vec<u8>>) -> Value {
    let deadline = Instant::now() + ANSWER_WITHIN;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(line) = lines.recv_timeout(left) else {
            panic!(
                "no reply to id {id} within {ANSWER_WITHIN:?}; stderr:\n{}",
                String::from_utf8_lossy(&stderr.lock().unwrap())
            );
        };
        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if value.get("method").is_none() && value.get("id").and_then(Value::as_i64) == Some(id) {
            return value;
        }
    }
}

#[test]
fn a_host_sees_the_session_pipes_close_while_the_daemon_it_started_runs() {
    let scratch = Scratch::new("handles");
    let project = indexed_mini(&scratch, "mini");
    let mut command = command(&scratch);
    command
        .args(["serve", "--mcp", "--path"])
        .arg(&project)
        // The daemon outlives the session by far more than the waits below.
        .env("CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS", "120000")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut started = Started {
        session: command.spawn().expect("spawn codegraph serve"),
        project: &project,
        daemon_stopped: false,
    };
    let mut stdin = started.session.stdin.take().expect("piped stdin");
    let stdout = started.session.stdout.take().expect("piped stdout");
    let stderr = started.session.stderr.take().expect("piped stderr");

    // Each output pipe is read as it fills, by a thread that reports the
    // moment the pipe reaches EOF.
    let (eof_tx, eofs) = mpsc::channel::<(&'static str, Instant)>();
    let (line_tx, lines) = mpsc::channel::<String>();
    let stdout_eof = eof_tx.clone();
    thread::spawn(move || {
        let mut stdout = BufReader::new(stdout);
        loop {
            let mut line = String::new();
            if !matches!(stdout.read_line(&mut line), Ok(n) if n > 0) {
                break;
            }
            let _ = line_tx.send(line);
        }
        let _ = stdout_eof.send(("stdout", Instant::now()));
    });
    let stderr_text = Arc::new(Mutex::new(Vec::new()));
    let collected = Arc::clone(&stderr_text);
    thread::spawn(move || {
        let mut stderr = stderr;
        let mut chunk = [0_u8; 8192];
        while let Ok(n @ 1..) = stderr.read(&mut chunk) {
            collected.lock().unwrap().extend_from_slice(&chunk[..n]);
        }
        let _ = eof_tx.send(("stderr", Instant::now()));
    });

    send(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
                 "params": initialize_params("handles-test") }),
    );
    let answer = reply(&lines, 1, &stderr_text);
    assert_eq!(
        answer["result"]["serverInfo"]["name"], "codegraph",
        "{answer}"
    );
    send(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    );
    send(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                 "params": { "name": "codegraph_status", "arguments": {} } }),
    );
    let status = reply(&lines, 2, &stderr_text);
    assert!(status.get("result").is_some(), "{status}");

    // The session started the project's daemon on its cold start.
    let deadline = Instant::now() + ANSWER_WITHIN;
    let daemon = loop {
        if let Some(pid) = daemon_pid(&project) {
            break pid;
        }
        assert!(
            Instant::now() < deadline,
            "the session started no daemon within {ANSWER_WITHIN:?}; stderr:\n{}",
            String::from_utf8_lossy(&stderr_text.lock().unwrap())
        );
        thread::sleep(Duration::from_millis(25));
    };

    drop(stdin);
    let exited = exit_within(&mut started.session, ANSWER_WITHIN);
    assert!(
        exited.is_some(),
        "the session did not exit within {ANSWER_WITHIN:?} of stdin EOF"
    );
    let exited_at = Instant::now();
    let mut closed = Vec::new();
    while closed.len() < 2 {
        let left = (exited_at + EOF_WITHIN).saturating_duration_since(Instant::now());
        match eofs.recv_timeout(left) {
            Ok((pipe, _)) => closed.push(pipe),
            Err(_) => break,
        }
    }
    let daemon_was_alive = codegraph_daemon::is_process_alive(daemon);
    // Stop the daemon before any assertion, so a failure leaves nothing
    // running and the scratch directory can be removed.
    stop_daemon(daemon);
    started.daemon_stopped = true;

    assert!(
        daemon_was_alive,
        "the daemon (pid {daemon}) the session started had exited by the time its pipes were \
         checked, so this run says nothing about the handles it holds"
    );
    let open = ["stdout", "stderr"]
        .into_iter()
        .filter(|pipe| !closed.contains(pipe))
        .collect::<Vec<_>>();
    assert!(
        open.is_empty(),
        "no EOF within {EOF_WITHIN:?} after the session exited on {open:?}, while the daemon \
         (pid {daemon}) the session started still ran: it holds the host's pipes; session \
         exit {exited:?}"
    );
}
