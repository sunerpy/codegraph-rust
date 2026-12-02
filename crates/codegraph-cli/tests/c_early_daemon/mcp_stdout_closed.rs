//! A session whose host stops reading its output ends, as one whose host
//! closes its input does (upstream #2991, e4314919).
//!
//! A host can close its end of a server's stdout while it keeps the server's
//! stdin open and stays alive. The server's next reply then failed, and the
//! session kept reading requests it could no longer answer: a direct session
//! kept the project's writer slot, so the next session for the project was
//! refused, and a session proxied to the daemon kept its connection open.
//!
//! - a direct session exits with status 0 within [`EXIT_WITHIN`], gives up the
//!   writer slot and removes its record, and the next direct session is served;
//! - (Unix) a session proxied to the project's daemon exits the same way, and
//!   the daemon serves the next session;
//! - (Unix) a read command whose stdout reader is gone ends as a pipe writer
//!   under `head` does: by SIGPIPE, or with status 0, never with the panic
//!   "failed printing to stdout".

use std::path::Path;
use std::time::Duration;

use serde_json::json;

use crate::session_harness::{Scratch, Session, command, indexed_mini, writer_holder};

/// How long a session may take to exit once a reply met its closed stdout.
const EXIT_WITHIN: Duration = Duration::from_secs(10);

fn direct_session(scratch: &Scratch, project: &Path, label: &str) -> Session {
    let mut command = command(scratch);
    command
        .args(["serve", "--mcp", "--path"])
        .arg(project)
        .env("CODEGRAPH_NO_DAEMON", "1");
    Session::start(command, scratch, label)
}

/// Close the host's end of the session's stdout right after the reply to
/// tool call `id`, then send one more call, whose reply meets the closed pipe.
fn stop_reading_after_call(session: &mut Session, id: i64) {
    session.close_stdout_after(id);
    let reply = session.call(id, "codegraph_status", Some(json!({})));
    assert!(reply.get("result").is_some(), "{reply}");
    session.wait_stdout_closed();
    session.request(
        id + 1,
        "tools/call",
        json!({ "name": "codegraph_status", "arguments": {} }),
    );
}

/// The session's exit status once it exits within [`EXIT_WITHIN`]; panics,
/// naming the writer slot's holder, when it does not.
fn exit_after_stdout_closed(session: &mut Session, project: &Path) -> std::process::ExitStatus {
    let Some(status) = session.exit_within(EXIT_WITHIN) else {
        panic!(
            "the session still runs {EXIT_WITHIN:?} after its host closed its stdout; \
             the writer slot is held by pid {:?} (the session is pid {}); stderr:\n{}",
            writer_holder(project),
            session.pid(),
            session.stderr()
        );
    };
    let stderr = session.stderr();
    assert!(
        status.success(),
        "exit status {status:?}; stderr:\n{stderr}"
    );
    assert!(!stderr.contains("panicked"), "{stderr}");
    status
}

#[test]
fn a_direct_session_whose_host_stops_reading_exits_and_frees_the_writer_slot() {
    let scratch = Scratch::new("stdout-direct");
    let project = indexed_mini(&scratch, "mini");
    let mut session = direct_session(&scratch, &project, "first");
    session.handshake();
    assert_eq!(
        writer_holder(&project),
        Some(session.pid()),
        "the direct session holds the writer slot"
    );

    stop_reading_after_call(&mut session, 2);
    exit_after_stdout_closed(&mut session, &project);

    let record = codegraph_daemon::writer_pid_path(&project)
        .unwrap()
        .with_file_name("writer.json");
    assert!(
        !record.exists(),
        "the session exited without removing its writer record"
    );
    match codegraph_daemon::try_acquire_writer_lock(&project, "test").unwrap() {
        codegraph_daemon::WriterAcquireResult::Acquired(guard) => drop(guard),
        codegraph_daemon::WriterAcquireResult::Taken { existing, .. } => {
            panic!("the writer slot is still taken: {existing:?}")
        }
    }

    let mut next = direct_session(&scratch, &project, "second");
    next.handshake();
    let reply = next.call(2, "codegraph_status", Some(json!({})));
    assert!(
        reply.get("result").is_some(),
        "the next direct session was not served: {reply}\n{}",
        next.stderr()
    );
    let status = next.finish();
    assert!(status.success(), "{status:?}");
}

/// A session for `project` while its daemon runs: it proxies to the daemon.
#[cfg(unix)]
fn warm_session(scratch: &Scratch, project: &Path, label: &str) -> Session {
    let mut command = command(scratch);
    command
        .args(["serve", "--mcp", "--path"])
        .arg(project)
        .env("RUST_LOG", "codegraph=debug");
    Session::start(command, scratch, label)
}

#[cfg(unix)]
#[test]
fn a_proxied_session_whose_host_stops_reading_exits_and_the_daemon_serves_on() {
    use crate::session_harness::{ProjectDaemon, daemon_pid};

    let scratch = Scratch::new("stdout-proxy");
    let project = indexed_mini(&scratch, "mini");
    let mut daemon = ProjectDaemon::start(&project, &scratch);
    let mut session = warm_session(&scratch, &project, "first");
    session.handshake();
    stop_reading_after_call(&mut session, 2);
    let stderr = session.stderr();
    assert!(
        stderr.contains("attaching to existing daemon (warm)")
            && !stderr.contains("falling back to direct"),
        "the session was not proxied to the daemon:\n{stderr}"
    );
    exit_after_stdout_closed(&mut session, &project);

    assert!(
        daemon.running(),
        "the daemon exited with the session; log:\n{}",
        daemon.log()
    );
    assert_eq!(daemon_pid(&project), Some(daemon.pid()));
    let mut next = warm_session(&scratch, &project, "second");
    next.handshake();
    let reply = next.call(2, "codegraph_search", Some(json!({ "query": "add" })));
    assert!(
        reply["result"]["isError"] != json!(true)
            && reply["result"]["content"][0]["text"]
                .as_str()
                .is_some_and(|text| text.contains("add")),
        "the daemon did not serve the next session: {reply}\n{}",
        next.stderr()
    );
    assert!(next.finish().success());
    assert!(daemon.running(), "log:\n{}", daemon.log());
}

/// `search` and `explore` writing to a pipe whose reader already closed.
#[cfg(unix)]
#[test]
fn a_read_command_whose_stdout_reader_is_gone_ends_by_sigpipe() {
    use std::os::unix::process::ExitStatusExt;
    use std::process::Stdio;

    let scratch = Scratch::new("stdout-cli");
    let project = indexed_mini(&scratch, "mini");
    let mut wrong = Vec::new();
    for args in [["search", "add"], ["explore", "Counter add"]] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let log = scratch.path().join(format!("{}.stderr.log", args[0]));
        let mut command = command(&scratch);
        command
            .args(args)
            .arg("--path")
            .arg(&project)
            .stdin(Stdio::null())
            .stdout(writer)
            .stderr(std::fs::File::create(&log).unwrap());
        let mut child = command.spawn().expect("run the read command");
        drop(command);
        let Some(status) = crate::session_harness::exit_within(&mut child, EXIT_WITHIN) else {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "`codegraph {}` did not exit within {EXIT_WITHIN:?}",
                args[0]
            );
        };
        let stderr = std::fs::read_to_string(&log).unwrap();
        let panicked = stderr.contains("failed printing to stdout") || stderr.contains("panicked");
        if panicked || !(status.signal() == Some(libc::SIGPIPE) || status.code() == Some(0)) {
            wrong.push(format!(
                "`codegraph {}` ended with {status}:\n{stderr}",
                args[0]
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "want SIGPIPE or status 0 and no panic:\n{}",
        wrong.join("\n")
    );
}
