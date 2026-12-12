//! A session proxied to the project's daemon that loses the daemon ends.
//!
//! The daemon can go away while a session is attached to it: an install that
//! replaces it asks it to drain, the sweep closes the session, or the process
//! is killed. The session used to serve the rest of its input from a direct
//! server that never saw the host's `initialize`: the request in hand got no
//! answer and every later one `-32602`, until the host closed stdin. Now:
//!
//! - a session whose daemon drains exits with status 1 and says why on stderr;
//! - a session whose daemon is killed while it holds a request answers that
//!   request with a JSON-RPC error (`-32603`) and exits with status 1;
//! - everything the session writes to stdout is JSON-RPC.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::json;

use crate::session_harness::{
    ANSWER_WITHIN, ProjectDaemon, Scratch, Session, command, indexed_mini, project_identity,
};

/// How long a session may take to exit once its daemon is gone.
const EXIT_WITHIN: Duration = Duration::from_secs(10);
/// JSON-RPC internal error.
const INTERNAL_ERROR: i64 = -32603;
/// What the session says on stderr when it ends this way.
const GONE_NOTICE: &str = "The connection to this project's CodeGraph daemon closed";

/// A session for `project` while its daemon runs: it proxies to the daemon.
fn warm_session(scratch: &Scratch, project: &Path, label: &str) -> Session {
    let mut command = command(scratch);
    command
        .args(["serve", "--mcp", "--path"])
        .arg(project)
        .env("RUST_LOG", "codegraph=debug");
    Session::start(command, scratch, label)
}

fn assert_proxied(session: &Session) {
    let stderr = session.stderr();
    assert!(
        stderr.contains("attaching to existing daemon (warm)"),
        "the session was not proxied to the daemon:\n{stderr}"
    );
}

/// The session's exit status once it exits within [`EXIT_WITHIN`] of `what`.
fn exit_after(session: &mut Session, what: &str) -> ExitStatus {
    session.exit_within(EXIT_WITHIN).unwrap_or_else(|| {
        panic!(
            "the session still runs {EXIT_WITHIN:?} after {what}; stderr:\n{}",
            session.stderr()
        )
    })
}

fn assert_ended_for_its_daemon(session: &mut Session, status: ExitStatus) {
    assert_eq!(
        status.code(),
        Some(1),
        "{status:?}; stderr:\n{}",
        session.stderr()
    );
    let stderr = session.stderr();
    assert!(
        stderr.contains(GONE_NOTICE) && !stderr.contains("falling back to direct"),
        "the session did not say it ended for its daemon:\n{stderr}"
    );
}

#[test]
fn a_proxied_session_whose_daemon_drains_ends_with_status_1() {
    let scratch = Scratch::new("gone-drain");
    let project = indexed_mini(&scratch, "mini");
    let mut daemon = ProjectDaemon::start(&project, &scratch);
    let mut session = warm_session(&scratch, &project, "drained");
    session.handshake();
    let reply = session.call(2, "codegraph_search", Some(json!({ "query": "add" })));
    assert!(reply.get("result").is_some(), "{reply}");
    assert_proxied(&session);

    // An install that replaces the daemon asks it to drain, which closes
    // every session's connection.
    match codegraph_daemon::request_daemon_shutdown(&project, &project_identity(&project)) {
        Ok(codegraph_daemon::ShutdownOutcome::Drained { .. }) => {}
        other => panic!("the daemon did not drain: {other:?}"),
    }
    assert!(
        daemon.exit_within(ANSWER_WITHIN).is_some(),
        "the drained daemon did not exit; log:\n{}",
        daemon.log()
    );

    let status = exit_after(&mut session, "its daemon drained");
    assert_ended_for_its_daemon(&mut session, status);
    let rest = session.rest();
    assert!(
        rest.is_empty(),
        "nothing was owed, yet the session wrote {rest:?}"
    );
}

#[test]
fn a_proxied_session_answers_the_request_its_killed_daemon_held_with_an_error() {
    let scratch = Scratch::new("gone-kill");
    let project = indexed_mini(&scratch, "mini");
    let barrier = LeaseBarrier::new();
    let mut daemon = ProjectDaemon::spawn(&project, &scratch, |command| barrier.configure(command));
    // The daemon's startup lease reaches the barrier first; let it go on so
    // the daemon publishes its rendezvous.
    barrier.release_next("the daemon's startup lease");
    daemon.wait_ready(&project);

    let mut session = warm_session(&scratch, &project, "killed");
    session.handshake();
    session.request(
        2,
        "tools/call",
        json!({ "name": "codegraph_search", "arguments": { "query": "add" } }),
    );
    // The daemon holds the call at its per-request lease, unanswered; it dies
    // there.
    let held = barrier.next_arrival("the call's lease");
    daemon.kill();
    drop(held);

    let reply = session.reply(2);
    assert_eq!(reply["error"]["code"], json!(INTERNAL_ERROR), "{reply}");
    assert!(
        reply["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("CodeGraph daemon")),
        "{reply}"
    );
    let status = exit_after(&mut session, "its daemon was killed");
    assert_ended_for_its_daemon(&mut session, status);
    let rest = session.rest();
    assert!(
        rest.iter().all(|value| value.get("id") != Some(&json!(2))),
        "request 2 was answered twice: {reply} and {rest:?}"
    );
    assert_eq!(session.replies_to(2), 1);
    assert_proxied(&session);
}

/// The test end of the store's lease barrier (`test-hooks`): each shared
/// lease the daemon takes writes `S` to it and waits for `R`.
struct LeaseBarrier {
    address: SocketAddr,
    arrived: mpsc::Receiver<TcpStream>,
}

impl LeaseBarrier {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the lease barrier");
        let address = listener.local_addr().expect("the lease barrier's address");
        let (arrived_tx, arrived) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else {
                    return;
                };
                let _ = stream.set_read_timeout(Some(ANSWER_WITHIN));
                let mut marker = [0_u8; 1];
                if stream.read_exact(&mut marker).is_err() || marker[0] != b'S' {
                    continue;
                }
                if arrived_tx.send(stream).is_err() {
                    return;
                }
            }
        });
        Self { address, arrived }
    }

    fn configure(&self, command: &mut Command) {
        command
            .env(
                "CODEGRAPH_TEST_LEASE_BARRIER_ADDR",
                self.address.to_string(),
            )
            .env("CODEGRAPH_TEST_LEASE_BARRIER_MODE", "shared");
    }

    /// The next shared lease that reached the barrier, still held there.
    fn next_arrival(&self, what: &str) -> TcpStream {
        self.arrived
            .recv_timeout(ANSWER_WITHIN)
            .unwrap_or_else(|_| panic!("{what} did not reach the barrier within {ANSWER_WITHIN:?}"))
    }

    fn release_next(&self, what: &str) {
        let mut held = self.next_arrival(what);
        held.write_all(b"R").expect("release the lease barrier");
    }
}
