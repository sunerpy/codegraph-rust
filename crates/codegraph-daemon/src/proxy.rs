//! MCP proxy mode (issue #411 / colby `mcp/proxy.ts`).
//!
//! The launcher process the MCP host actually spawns becomes a thin
//! stdio<->socket bridge to the shared daemon. Unlike a raw byte pump, this is
//! the LOCAL-HANDSHAKE proxy (colby `runLocalHandshakeProxy`):
//!
//!   * `initialize` is answered LOCALLY the instant the host asks, so tool
//!     registration is instant and the daemon cold-start race is avoided. The
//!     answer is the direct server's: this build's static result, with the
//!     `protocolVersion` rmcp would negotiate for the version asked for. The
//!     `initialize` is ALSO forwarded to the daemon (to prime its engine), but
//!     the daemon's reply to that id is SUPPRESSED — the host already got the
//!     local answer.
//!   * `tools/list` is answered locally and NOT forwarded, in the lifecycle
//!     that answer belongs to: after an `initialize`, when the request names no
//!     protocol version in its `_meta`. A 2026-07-28 session has no
//!     `initialize`: it opens with `server/discover` and names its version on
//!     every request, and a result there carries `resultType`. Such a
//!     `tools/list` is forwarded, and the daemon's rmcp handler answers it as a
//!     direct server would.
//!   * Every OTHER JSON-RPC line is forwarded verbatim host<->daemon.
//!
//! The daemon's one-line versioned hello is consumed and DISCARDED here — it is
//! NOT JSON-RPC and must never reach the host's stdout. Its `codegraph` version
//! and `protocol` are verified against this build; a mismatch returns
//! [`ProxyOutcome::VersionMismatch`] so the caller falls back to direct serving.
//!
//! A PPID watchdog (colby proxy.ts) forces the proxy to exit if the MCP
//! host dies without closing stdin (SIGKILL on POSIX). The proxy does NOT send a
//! client-hello yet.
//!
//! A daemon that goes away while the host still talks to the session (it
//! drained because another install replaced it or it gave up the writer slot,
//! its sweep closed the session, or it exited) ends the session: each request
//! the daemon took and never answered gets the JSON-RPC error `-32603`
//! ([`DAEMON_LOST_MESSAGE`]), stderr says why ([`DAEMON_LOST_NOTICE`]), and the
//! process exits with status 1, so the host starts a session that attaches
//! again. No server of this process saw the host's `initialize`, which the
//! proxy answered, so none may take over the rest of the host's input. Only a
//! failure before the proxy reads the host's first message leaves the caller
//! free to serve the host itself. Colby serves such a session on in an
//! in-process engine instead (`onDaemonLost`, `src/mcp/proxy.ts`, #662); see
//! "MCP sessions" in `docs/upstream-sync/KNOWN_DIFFS.md`.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::process::{SupervisionState, current_ppid, is_process_alive, supervision_lost_reason};
use crate::session::{MAX_HELLO_LINE_BYTES, read_daemon_hello};
use crate::transport::{ConnectError, Rendezvous, Shared, Stream, connect};

/// The wire protocol version the daemon advertises in its hello
/// (`session.rs` `DaemonHello.protocol`). Proxy and daemon must agree.
const EXPECTED_PROTOCOL: u64 = 1;

/// Poll cadence for the PPID watchdog (mirrors colby `DEFAULT_PPID_POLL_MS`).
const PPID_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Last-resort bound on the post-host-EOF wait for the replies the host is still
/// owed (see [`ReplyLedger`]). Never reached in normal operation — the ledger
/// settles the instant the daemon answers the last forwarded request, or the
/// instant the daemon stream ends. It exists only so a daemon that accepted the
/// connection and then stalled forever cannot wedge the proxy's teardown; it is
/// deliberately LONGER than any caller's own deadline, so a genuinely stalled
/// daemon still surfaces as that caller's failure rather than being absorbed
/// here.
const REPLY_DRAIN_BUDGET: Duration = Duration::from_secs(20);

/// How long a session that lost its daemon waits, after it answered what the
/// daemon owed, for the host -> daemon pump to finish a line it holds (see
/// [`ReplyLedger::begin_line`]). The pump answers such a line itself, and the
/// complete lines it already read; a pump parked on a host read holds
/// nothing, so the wait is then zero.
const HOLD_BUDGET: Duration = Duration::from_secs(2);

/// The capacity of the host -> daemon pump's own read buffer: no smaller than
/// any buffer between it and the host's pipe. std buffers stdin in
/// `STDIN_BUF_SIZE`, 8 KiB on Unix and 12 KiB on Windows, and `main.rs` wraps
/// stdin in an 8 KiB `BufReader`. A `BufReader` that holds nothing hands a
/// read at least its capacity straight to the reader under it, so every
/// complete line the session takes from the pipe lands in the pump's buffer,
/// where a lost daemon's ending can answer it. Only what a reader under it
/// already held when the pump began (lines an adopted session's handshake
/// loop read ahead) reaches the pump's buffer on a later read.
const HOST_READ_CAPACITY: usize = 64 * 1024;

/// The stderr line, after `[CodeGraph MCP] `, of a proxied session that ends
/// because its daemon connection closed while the host still talked to it.
pub const DAEMON_LOST_NOTICE: &str = "The connection to this project's CodeGraph daemon closed \
     while this session was attached to it; the session ends with status 1. Restart the MCP \
     server to attach again.";

/// The message of the JSON-RPC error (`-32603`) that answers each request a
/// proxied session forwarded and its lost daemon never answered.
pub const DAEMON_LOST_MESSAGE: &str = "The connection to the CodeGraph daemon closed before this \
     request was answered; the session ends. Restart the MCP server to attach again.";

/// The exit status of a proxied session that lost its daemon: a failure, as
/// any other `cli_main` error, and unlike a host that closed stdin (0).
const DAEMON_LOST_EXIT: i32 = 1;

/// Context of every error [`run_proxy`] returns after it began reading the
/// host's input. By then the session answered the host itself (its
/// `initialize` at least), so the caller must not serve the rest of that input
/// from another server; see [`proxy_session_failed`].
#[derive(Debug)]
pub struct ProxySessionFailed;

impl std::fmt::Display for ProxySessionFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the proxied MCP session failed after it began forwarding the host's messages")
    }
}

/// Whether `error`, returned by [`run_proxy`], came after the session began
/// reading the host's input ([`ProxySessionFailed`]) rather than from the
/// attach.
#[must_use]
pub fn proxy_session_failed(error: &anyhow::Error) -> bool {
    error.downcast_ref::<ProxySessionFailed>().is_some()
}

/// Context of a failed forward from the host -> daemon pump: the daemon end
/// of the connection is gone.
#[derive(Debug)]
struct DaemonWriteFailed;

impl std::fmt::Display for DaemonWriteFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("forwarding a host message to the daemon failed")
    }
}

fn daemon_write_failed(error: &anyhow::Error) -> bool {
    error.downcast_ref::<DaemonWriteFailed>().is_some()
}

/// The host -> daemon pump found the ledger closed by a lost daemon's ending,
/// which answered what the daemon owed ([`LineSlot::Closed`],
/// [`LineEnd::Closed`]): it answered the line it took, if that one found the
/// ledger closed, and every complete line it had already read, itself, and
/// forwarded none of them. The ending exits the process.
#[derive(Debug)]
struct AnsweredForLostDaemon;

impl std::fmt::Display for AnsweredForLostDaemon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the daemon connection closed; the host's requests were answered with an error")
    }
}

fn answered_for_lost_daemon(error: &anyhow::Error) -> bool {
    error.downcast_ref::<AnsweredForLostDaemon>().is_some()
}

/// Outcome of a proxy attempt.
#[derive(Debug, PartialEq, Eq)]
pub enum ProxyOutcome {
    /// Successfully attached to a same-version daemon and piped stdio until one
    /// end closed. The caller should exit cleanly (do NOT also serve direct).
    Proxied,
    /// The daemon hello did not match this build (version/protocol mismatch,
    /// or a build of this version that predates `projectIdentity`). The
    /// caller should transparently fall back to direct serving.
    VersionMismatch,
}

/// How a running daemon's build compares with this one, read from its hello.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonPeer {
    /// The same version and protocol: attach to it.
    Same,
    /// A plain `X.Y.Z` release older than this plain `X.Y.Z` build, or a build
    /// of this version and protocol whose hello names no project: it predates
    /// `projectIdentity` (v0.56.2 and earlier, or an unreleased build that
    /// still reports their version). A launcher replaces it (upstream #2343).
    OlderRelease { version: String },
    /// Anything else: a newer release, a prerelease, an unknown version, or
    /// another protocol at the same version. It is never stopped, so two
    /// installs cannot take turns replacing each other's daemon.
    Foreign { version: Option<String> },
}

/// Classify a daemon hello against this build; see [`DaemonPeer`].
#[must_use]
pub fn classify_daemon_hello(hello: &Value) -> DaemonPeer {
    classify_against(hello, env!("CARGO_PKG_VERSION"))
}

fn classify_against(hello: &Value, ours: &str) -> DaemonPeer {
    let version = hello.get("codegraph").and_then(Value::as_str);
    let protocol = hello.get("protocol").and_then(Value::as_u64);
    if version == Some(ours) && protocol == Some(EXPECTED_PROTOCOL) {
        if hello.get("projectIdentity").is_none() {
            return DaemonPeer::OlderRelease {
                version: ours.to_string(),
            };
        }
        return DaemonPeer::Same;
    }
    match (
        version,
        version.and_then(plain_release),
        plain_release(ours),
    ) {
        (Some(version), Some(peer), Some(ours)) if peer < ours => DaemonPeer::OlderRelease {
            version: version.to_string(),
        },
        _ => DaemonPeer::Foreign {
            version: version.map(str::to_string),
        },
    }
}

/// `X.Y.Z` with three all-digit parts and nothing else, or `None`: a
/// prerelease or build suffix is never ordered against a release.
fn plain_release(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.split('.');
    let mut next = || {
        parts
            .next()
            .filter(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|part| part.parse::<u64>().ok())
    };
    let release = (next()?, next()?, next()?);
    parts.next().is_none().then_some(release)
}

/// Verify the daemon hello matches THIS build and THIS project: `codegraph`
/// version equals `CARGO_PKG_VERSION`, `protocol` equals [`EXPECTED_PROTOCOL`],
/// and `projectIdentity` equals `project_identity`, the identity the client
/// computed for its own project (`IndexPaths::project_identity`).
///
/// Returns `Ok(None)` on a match (proceed) and `Ok(Some(VersionMismatch))` when
/// the version or protocol differs, which [`classify_daemon_hello`] then sorts
/// for the handover. A hello of this version and protocol without
/// `projectIdentity` is a mismatch too: the daemon predates the field, and
/// [`classify_daemon_hello`] sorts it as an older build. One whose
/// `projectIdentity` names another project is [`ConnectError::Unproven`]: no
/// daemon of this build serves another project at this project's rendezvous. Exposed (`pub`) so the daemon-crate
/// integration test can assert each branch without standing up a real daemon.
pub fn verify_daemon_hello(
    hello: &Value,
    project_identity: &str,
) -> Result<Option<ProxyOutcome>, ConnectError> {
    let version = hello.get("codegraph").and_then(Value::as_str);
    let protocol = hello.get("protocol").and_then(Value::as_u64);
    if version != Some(env!("CARGO_PKG_VERSION")) || protocol != Some(EXPECTED_PROTOCOL) {
        return Ok(Some(ProxyOutcome::VersionMismatch));
    }
    match hello.get("projectIdentity") {
        // The connection already proved the daemon runs as this user, at the
        // rendezvous this client computed for its project.
        None => Ok(Some(ProxyOutcome::VersionMismatch)),
        Some(identity) if identity.as_str() == Some(project_identity) => Ok(None),
        Some(identity) => Err(ConnectError::Unproven(format!(
            "its hello names project {identity}, not {project_identity}"
        ))),
    }
}

/// Run the local-handshake proxy: connect to the daemon at `socket_path`,
/// verify+discard its hello, then bridge `host_in`/`host_out` to the daemon
/// using JSON-RPC newline framing, answering `initialize`+`tools/list` locally.
///
/// `host_ppid` (typically [`current_ppid`]) drives a watchdog that exits the
/// proxy if the host dies without closing stdin. Returns
/// [`ProxyOutcome::Proxied`] once either stream closes, or
/// [`ProxyOutcome::VersionMismatch`] if the daemon is the wrong version (caller
/// falls back to direct). `project_identity` is the identity the caller
/// computed for the project; a listener that is not proven to be this user's
/// daemon for it, by the operating system or by its hello, is an error that
/// downcasts to [`ConnectError::Unproven`], and nothing was written to it.
///
/// A host that stops reading `host_out` while it keeps `host_in` open ends
/// the session too, but this function does not return then: the first write
/// the host's end rejects ([`codegraph_mcp::output_reader_gone`]) half-closes
/// the daemon connection and exits the process with status 0, because nothing
/// can interrupt the read on `host_in`. Call it only from the process that
/// serves the host.
///
/// Nor does it return when the daemon connection closes, or a forward to the
/// daemon fails, while the host still talks to the session: each request the
/// daemon took and did not answer gets the JSON-RPC error `-32603`
/// ([`DAEMON_LOST_MESSAGE`]), stderr says why ([`DAEMON_LOST_NOTICE`]), and the
/// process exits with status 1. A test that runs this function in its own
/// process must therefore let the proxy read all of `host_in` before its daemon
/// closes the connection, or the test process exits.
///
/// An error it returns once it began reading `host_in` carries
/// [`ProxySessionFailed`] (see [`proxy_session_failed`]): the session already
/// answered the host, so the caller must not serve the host from another
/// server. Only an error without it is a failed attach.
pub fn run_proxy<R: BufRead, W: Write + Send + 'static>(
    socket_path: &Path,
    project_identity: &str,
    host_ppid: Option<u32>,
    host_in: R,
    host_out: W,
) -> Result<ProxyOutcome> {
    run_proxy_from(
        socket_path,
        project_identity,
        host_ppid,
        None,
        None,
        host_in,
        host_out,
    )
}

/// The `--path` pin of a proxied session ([`run_proxy_from`]): the pin, and
/// the project it answers for, the daemon's.
#[derive(Clone, Copy)]
pub struct ProxyPin<'a> {
    pub pin: &'a codegraph_mcp::Pin,
    pub anchor: &'a Path,
}

/// [`run_proxy`] for a session that started in `start_path`, the folder its
/// default project was resolved from. The client hello tells the daemon that
/// folder ([`client_hello_line`]), so the daemon's answers to calls without
/// `projectPath` say when the index belongs to another git worktree, as a
/// direct session's do.
///
/// With `pin`, the session was started with `--path`: the hello says so, and
/// the daemon answers a `projectPath` only when it names the session's
/// project. The proxy checks too: a `tools/call` of the `initialize`
/// lifecycle, of a tool the server has, whose `projectPath` the lexical check
/// refuses ([`codegraph_mcp::pin_refusal`]) is answered here with the refusal
/// the daemon would give, held to the answer cap of this process
/// ([`codegraph_mcp::tool_error_call_result`]), and never reaches the daemon,
/// so a daemon that
/// ignores the hello's `pinned` still never serves a folder outside the
/// project. A call of an unknown tool or without a name, a call of the
/// 2026-07-28 lifecycle and a batch are forwarded as they are: only the
/// daemon checks those, and the nested projects the lexical check lets
/// through.
pub fn run_proxy_from<R: BufRead, W: Write + Send + 'static>(
    socket_path: &Path,
    project_identity: &str,
    host_ppid: Option<u32>,
    start_path: Option<&Path>,
    pin: Option<ProxyPin<'_>>,
    host_in: R,
    host_out: W,
) -> Result<ProxyOutcome> {
    let rendezvous = Rendezvous::from_socket_path(socket_path);
    let mut stream = connect(&rendezvous)
        .with_context(|| format!("connecting to daemon socket {}", socket_path.display()))?;

    // Consume + DISCARD the daemon hello line. It is NOT JSON-RPC; it must never
    // reach the host. `read_daemon_hello` reads exactly ONE bounded line, byte by
    // byte, so nothing after it is taken off the stream.
    let hello = read_daemon_hello(&mut stream).context("reading daemon hello")?;
    if let Some(mismatch) = verify_daemon_hello(&hello, project_identity)? {
        return Ok(mismatch);
    }

    // Share the stream between the two pumps (the replacement for
    // interprocess's deprecated split): every clone refers to the SAME kernel
    // object, so merely DROPPING the writer's clone does not signal EOF to the
    // daemon — the object stays open while any clone lives. This function keeps
    // its own clone and, once the host side is done, explicitly half-closes the
    // write direction through it (shutdown(SHUT_WR) on unix), which makes the
    // daemon's session reader hit EOF, flush its last reply, and close. Holding
    // that clone also keeps the socket open until the half-close, so it always
    // reaches this connection. Windows named pipes have NO half-close, so
    // teardown there cannot depend on the daemon closing first; the reply
    // ledger below is what bounds it on every platform.
    let stream = Shared::new(stream);
    let mut send = stream.clone();

    // Send the OPTIONAL client-hello FIRST (T9), before any JSON-RPC: it
    // announces the host pid this proxy serves so the daemon can reap our
    // session if the host dies. The daemon reads it from its ONE long-lived
    // recv reader; a daemon that does not understand it simply ignores a
    // non-JSON-RPC first line. Use the served host pid when known, else our own
    // parent pid.
    let host_pid = host_ppid.unwrap_or_else(current_ppid);
    let client_hello = client_hello_line(host_pid, start_path, pin.is_some());
    forward_to_daemon(&mut send, &client_hello).context("sending client hello")?;

    // Shared shutdown flag flipped by the watchdog on host death and polled
    // per-line by the up pump. Its byte-for-byte pump semantics are unchanged.
    let shutdown = Arc::new(AtomicBool::new(false));
    // Whether the host side finished first (a daemon connection that ends
    // after that is the normal teardown) or an ending took the session (a lost
    // daemon, or a host that stopped reading). See `SessionEnd`.
    let session_end = Arc::new(SessionEnd::default());
    // What the host is still OWED: every forwarded request id, retired only once
    // its reply has been written to the host. This is the platform-independent
    // teardown condition — see `ReplyLedger`.
    let ledger = Arc::new(ReplyLedger::default());
    // Event channel the watchdog parks on: lets teardown wake it the instant
    // shutdown is decided instead of after the remainder of a poll interval.
    let watchdog_wake = Arc::new(Shutdown::new());
    // The forwarded `initialize` id whose daemon reply must be suppressed.
    let suppressed_id: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    // Both directions write to the host; serialize them behind one lock so an
    // interleaved daemon reply can't split a local answer mid-line.
    let host_out = Arc::new(Mutex::new(host_out));

    // PPID watchdog: a SIGKILL'd host never closes stdin on POSIX, so poll the
    // host pid and flip shutdown when supervision is lost (colby proxy.ts).
    let watchdog =
        spawn_ppid_watchdog(host_ppid, Arc::clone(&watchdog_wake), Arc::clone(&shutdown));

    // daemon -> host pump (own thread): forward every daemon line to the host,
    // except the suppressed-initialize reply.
    let socket_reader = BufReader::new(stream.clone());
    let down_suppressed = Arc::clone(&suppressed_id);
    let down_out = Arc::clone(&host_out);
    let down_ledger = Arc::clone(&ledger);
    let down_shutdown = Arc::clone(&shutdown);
    let down_stream = stream.clone();
    let down_session_end = Arc::clone(&session_end);
    let down = thread::spawn(move || {
        let result = pump_daemon_to_host(socket_reader, &down_out, &down_suppressed, &down_ledger);
        if result.as_ref().is_err_and(host_stopped_reading) {
            end_after_host_stopped_reading(&down_shutdown, &down_session_end, &down_stream);
        }
        // The daemon end closed (EOF or a failed read). Unless the host side
        // finished first, the daemon went away while the host still talks to
        // this session: that ending does not return.
        if result.is_ok() {
            end_after_daemon_lost(&down_out, &down_ledger, &down_shutdown, &down_session_end);
        }
        // The daemon stream ended: nothing further can ever arrive, so whatever is
        // still outstanding will never be answered. Settle the ledger so a
        // teardown parked on it wakes instead of waiting out the budget.
        down_ledger.abandon();
        result
    });

    // host -> daemon pump (this thread): answer initialize/tools-list locally,
    // forward the rest. Runs to completion on host_in EOF.
    let up_result = pump_host_to_daemon(
        host_in,
        send,
        &host_out,
        &shutdown,
        &suppressed_id,
        &ledger,
        pin,
    );
    match &up_result {
        Err(error) if host_stopped_reading(error) => {
            end_after_host_stopped_reading(&shutdown, &session_end, &stream)
        }
        // A lost daemon's ending runs on the down pump's thread and exits.
        Err(error) if answered_for_lost_daemon(error) => park_until_exit(),
        Err(error) if daemon_write_failed(error) => {
            // The daemon end is gone. The down pump first delivers what the
            // daemon wrote before it went, then meets the end and ends the
            // session; the budget bounds a pump that never meets it.
            let _ = ledger.wait_until_settled(REPLY_DRAIN_BUDGET);
            // Returns only once the host side is done, which only this
            // thread marks; the teardown below would then run.
            end_after_daemon_lost(&host_out, &ledger, &shutdown, &session_end);
        }
        // The host side is done (stdin EOF, a failed read, the watchdog, or
        // another error), and before the half-close, so the daemon closing
        // its end next is the normal teardown. An ending that already took
        // the session exits the process instead.
        _ => {
            if !session_end.host_done() {
                park_until_exit()
            }
        }
    }

    // Host side is done, but the daemon may still owe replies to requests we
    // forwarded. Wait for the LEDGER to settle — every owed reply written, or the
    // daemon stream gone — NOT for the down pump to exit.
    //
    // On unix we first half-close the write direction: the daemon reader EOFs,
    // flushes its final reply, and closes, so the down pump reaches EOF on its
    // own and `down.join()` returns. Windows named pipes have NO half-close
    // (`half_close_write` is a documented no-op there), so the daemon's session
    // reader NEVER EOFs while our reader's clone keeps the pipe open — its rmcp serve
    // loop parks on the next frame, the pipe is never closed, and the down pump
    // therefore never returns. Joining it unconditionally is an UNBOUNDED wait on
    // windows; it is what made this function never return there.
    half_close_write(&stream);
    let settled = ledger.wait_until_settled(REPLY_DRAIN_BUDGET);
    shutdown.store(true, Ordering::SeqCst);
    // Wake the watchdog at once so its join (in drop) returns promptly instead
    // of waiting out the remainder of a poll interval.
    watchdog_wake.signal();
    drop(watchdog);
    // Join only when the down pump can actually be known to have finished: it
    // exits on daemon EOF, which only the half-closing platform guarantees.
    // Elsewhere it is detached — its thread ends when the daemon closes the pipe
    // (idle-exit, sweep, or shutdown), and it holds only clones.
    if HALF_CLOSE_EOFS_DAEMON {
        let _ = down.join();
    }

    up_result.context(ProxySessionFailed)?;
    if !settled {
        return Err(anyhow::anyhow!(
            "daemon did not answer every forwarded request within {REPLY_DRAIN_BUDGET:?}"
        )
        .context(ProxySessionFailed));
    }
    Ok(ProxyOutcome::Proxied)
}

/// How a proxied session ends, decided once: the host side finishes first
/// (stdin EOF, the watchdog, or another up-pump error), and the daemon
/// closing its end after that is the normal teardown; or an ending takes the
/// session first, because the daemon went away while the host still talked
/// to it, or the host stopped reading. One atomic holds both facts, the
/// host-done mark and the ending's claim, so the two threads that can decide
/// cannot both win: a normal teardown never races a lost daemon's exit.
#[derive(Default)]
struct SessionEnd(AtomicU8);

/// [`SessionEnd`]: neither side decided yet.
const SESSION_RUNNING: u8 = 0;
/// [`SessionEnd`]: the host side finished first.
const SESSION_HOST_DONE: u8 = 1;
/// [`SessionEnd`]: an ending took the session; it exits the process.
const SESSION_ENDING: u8 = 2;

/// Who an ending's claim on a [`SessionEnd`] found.
#[derive(Debug, PartialEq, Eq)]
enum EndingClaim {
    /// Nobody: this ending runs.
    Won,
    /// The host side finished first: the normal teardown runs.
    HostDone,
    /// Another ending runs.
    Taken,
}

impl SessionEnd {
    /// Mark the host side done. `false` when an ending took the session
    /// first: the caller must leave the process to it.
    fn host_done(&self) -> bool {
        match self.0.compare_exchange(
            SESSION_RUNNING,
            SESSION_HOST_DONE,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(_) => true,
            Err(phase) => phase == SESSION_HOST_DONE,
        }
    }

    /// Claim the session for a lost daemon's ending, unless the host side
    /// finished first or another ending runs.
    fn claim_for_daemon_loss(&self) -> EndingClaim {
        match self.0.compare_exchange(
            SESSION_RUNNING,
            SESSION_ENDING,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(_) => EndingClaim::Won,
            Err(SESSION_HOST_DONE) => EndingClaim::HostDone,
            Err(_) => EndingClaim::Taken,
        }
    }

    /// Claim the session for a host that stopped reading, whichever side is
    /// done: `false` when another ending runs.
    fn claim_for_host_stopped_reading(&self) -> bool {
        self.0.swap(SESSION_ENDING, Ordering::SeqCst) != SESSION_ENDING
    }
}

/// Whether [`half_close_write`] actually makes the daemon's session reader see
/// EOF. True on unix (`shutdown(SHUT_WR)` on the shared socket fd); FALSE on
/// windows, where named pipes have no half-close, so the daemon keeps its
/// session open and the daemon->host pump never reaches EOF on its own.
#[cfg(unix)]
const HALF_CLOSE_EOFS_DAEMON: bool = true;
#[cfg(not(unix))]
const HALF_CLOSE_EOFS_DAEMON: bool = false;

/// The proxy's platform-independent teardown condition: the set of forwarded
/// request ids the host is still OWED a reply for.
///
/// The proxy cannot tear down the instant the host's stdin closes — the daemon
/// may still be computing the answer to a `tools/call` already in flight, and
/// dropping it would lose the host's result. The ORIGINAL teardown waited for
/// the daemon->host pump to hit EOF, which is only reachable when the proxy can
/// half-close its write direction and make the daemon close first. That is a
/// UNIX property: windows named pipes have no half-close, so on windows nothing
/// ever ends that pump and the wait was unbounded.
///
/// A ledger replaces "wait for the peer to close" with "wait until nothing is
/// owed", which holds on every platform: an id is recorded when its request is
/// forwarded and retired when its reply is written to the host, so
/// [`wait_until_settled`](Self::wait_until_settled) returns exactly when the last
/// answer has been delivered. [`abandon`](Self::abandon) settles it when the
/// daemon stream ends (nothing more can arrive), and notifications — which have
/// no id and are never answered — are never recorded.
///
/// When the daemon goes away while the host still talks to the session, the
/// ledger also decides who answers each request with an error, exactly once.
/// The up pump enters every host line through [`begin_line`](Self::begin_line)
/// and lets it go through [`end_or_keep_line`](Self::end_or_keep_line), which
/// keeps it held while the pump's buffer holds another complete line;
/// [`close_for_daemon_loss`](Self::close_for_daemon_loss) takes what is owed
/// and closes the ledger under the same lock. A request entered before the
/// close is in what it takes, and the ending answers it; a line entered after
/// it finds the ledger closed, and the up pump answers it instead, as it
/// answers each complete line it already read once it finds the ledger closed
/// with a line held. The ending waits for the up pump to let go of what it
/// holds.
#[derive(Default)]
struct ReplyLedger {
    state: Mutex<LedgerState>,
    /// Signalled when the ledger settles, and when the up pump leaves a line.
    settled: Condvar,
    /// Where a test holds the up pump ([`PausePoint`]).
    #[cfg(test)]
    pauses: Mutex<Vec<Pause>>,
    /// Every [`LineSlot`] `begin_line` returned, in order.
    #[cfg(test)]
    slots: Mutex<Vec<LineSlot>>,
}

#[derive(Default)]
struct LedgerState {
    outstanding: Vec<Value>,
    abandoned: bool,
    /// A lost daemon's ending took what was owed: nothing is recorded any
    /// more.
    closed: bool,
    /// The up pump holds a host line: from `begin_line` until it lets the
    /// line go (`end_or_keep_line` returning `Left`, or `end_line` on the
    /// closed and error paths). A `Kept` line stays held into the next
    /// `begin_line`.
    holding: bool,
}

/// What [`ReplyLedger::begin_line`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineSlot {
    /// The ledger is open: forward the line as usual. Its id, if given, is
    /// owed.
    Open,
    /// A lost daemon's ending already took what was owed: forward nothing,
    /// and answer the line, and every complete line already read, here.
    Closed,
}

/// What [`ReplyLedger::end_or_keep_line`] did with the line the up pump
/// handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineEnd {
    /// Let it go: the pump holds no line until it takes the next.
    Left,
    /// Kept it held: the pump's buffer holds another complete line, the next
    /// it takes, so an ending that closes the ledger meanwhile waits for it.
    Kept,
    /// Kept it held because a lost daemon's ending closed the ledger: answer
    /// every complete line already read here, then let it go.
    Closed,
}

impl ReplyLedger {
    /// The up pump took a host line. Mark it held and, unless the ledger is
    /// closed, record `owed` (the id of a request the daemon is to answer).
    /// Once the line is handled, the pump calls
    /// [`end_or_keep_line`](Self::end_or_keep_line): `Left` lets it go,
    /// `Kept` holds it into the next `begin_line`, and the closed and error
    /// paths let it go through [`end_line`](Self::end_line).
    fn begin_line(&self, owed: Option<Value>) -> LineSlot {
        #[cfg(test)]
        self.pause_at(PausePoint::BeforeBeginLine);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.holding = true;
        let slot = if state.closed {
            LineSlot::Closed
        } else {
            if let Some(id) = owed {
                state.outstanding.push(id);
            }
            LineSlot::Open
        };
        #[cfg(test)]
        self.slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(slot);
        slot
    }

    /// The up pump let go of the line it took with
    /// [`begin_line`](Self::begin_line).
    fn end_line(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.holding = false;
        self.settled.notify_all();
    }

    /// The up pump handled the line it took with
    /// [`begin_line`](Self::begin_line) and goes for the next. It keeps
    /// holding when a lost daemon's ending closed the ledger
    /// ([`LineEnd::Closed`]: it answers the lines it already read, then
    /// [`end_line`](Self::end_line)), and when its buffer holds another
    /// complete line (`more_buffered`, [`LineEnd::Kept`]); otherwise it lets
    /// go ([`LineEnd::Left`]).
    fn end_or_keep_line(&self, more_buffered: bool) -> LineEnd {
        #[cfg(test)]
        self.pause_at(PausePoint::BeforeEndLine);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closed {
            return LineEnd::Closed;
        }
        if more_buffered {
            return LineEnd::Kept;
        }
        state.holding = false;
        self.settled.notify_all();
        LineEnd::Left
    }

    /// A forward to the daemon failed while the up pump holds the line.
    /// Unless a lost daemon's ending already closed the ledger, record
    /// `buffered`, the requests the pump read behind that line, as owed, so
    /// the ending answers them ([`LineSlot::Open`]); [`LineSlot::Closed`]
    /// leaves them to the pump.
    fn owe_unless_closed(&self, buffered: &[Value]) -> LineSlot {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closed {
            return LineSlot::Closed;
        }
        state.outstanding.extend_from_slice(buffered);
        LineSlot::Open
    }

    /// A lost daemon's ending: close the ledger and take every id still owed,
    /// which settles it. A line the up pump takes from now on finds it
    /// [`LineSlot::Closed`].
    fn close_for_daemon_loss(&self) -> Vec<Value> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.closed = true;
        state.abandoned = true;
        self.settled.notify_all();
        std::mem::take(&mut state.outstanding)
    }

    /// Whether a lost daemon's ending closed the ledger.
    fn is_closed(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .closed
    }

    /// Park until the up pump holds no line, bounded by `budget`. `true`
    /// means it holds none.
    fn wait_until_released(&self, budget: Duration) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (state, _) = self
            .settled
            .wait_timeout_while(state, budget, |state| state.holding)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !state.holding
    }

    /// Record `id` as owed, as the up pump does for a forwarded request.
    #[cfg(test)]
    fn record(&self, id: Value) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .outstanding
            .push(id);
    }

    fn retire(&self, id: &Value) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(at) = state.outstanding.iter().position(|owed| owed == id) {
            state.outstanding.remove(at);
        }
        if state.outstanding.is_empty() {
            self.settled.notify_all();
        }
    }

    fn abandon(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.abandoned = true;
        self.settled.notify_all();
    }

    /// Park until nothing is owed (or the daemon stream ended), bounded by
    /// `budget`. `true` means settled; `false` means the budget ran out with
    /// replies still owed.
    fn wait_until_settled(&self, budget: Duration) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (state, _) = self
            .settled
            .wait_timeout_while(state, budget, |state| {
                !state.abandoned && !state.outstanding.is_empty()
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.abandoned || state.outstanding.is_empty()
    }
}

/// Where a test can hold the up pump: once it took a line, before
/// [`ReplyLedger::begin_line`] locks the ledger, and once it handled the line,
/// before [`ReplyLedger::end_or_keep_line`] does.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PausePoint {
    BeforeBeginLine,
    BeforeEndLine,
}

/// One hold a test set with [`ReplyLedger::pause_once`].
#[cfg(test)]
struct Pause {
    at: PausePoint,
    arrived: std::sync::mpsc::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

#[cfg(test)]
impl ReplyLedger {
    /// Hold the up pump the next time it reaches `at`. The first receiver
    /// gets a message once it is held there; sending on (or dropping) the
    /// sender lets it go on.
    fn pause_once(
        &self,
        at: PausePoint,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (arrived, arrival) = std::sync::mpsc::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        self.pauses
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Pause {
                at,
                arrived,
                release,
            });
        (arrival, release_tx)
    }

    fn pause_at(&self, at: PausePoint) {
        let pause = {
            let mut pauses = self
                .pauses
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(index) = pauses.iter().position(|pause| pause.at == at) else {
                return;
            };
            pauses.remove(index)
        };
        let _ = pause.arrived.send(());
        let _ = pause.release.recv();
    }

    fn holding(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .holding
    }

    fn slots(&self) -> Vec<LineSlot> {
        self.slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// Half-close the WRITE direction of the daemon socket (`shutdown(SHUT_WR)`),
/// leaving the read direction open to drain the daemon's final reply. This is
/// the EOF signal the daemon's blocking line-reader needs; dropping the writer's
/// clone is insufficient because the socket stays open while any clone lives.
/// `stream` is a live clone, so the shutdown cannot reach a closed or reused
/// descriptor.
#[cfg(unix)]
fn half_close_write(stream: &Shared<Stream>) {
    let _ = crate::transport::shutdown_write(stream);
}

/// Windows named pipes have no half-close; the proxy relies on the full-stream
/// drop + the daemon's own idle/sweep lifecycle instead.
#[cfg(not(unix))]
fn half_close_write(_stream: &Shared<Stream>) {}

/// host -> daemon: read host_in line-by-line; answer `initialize`, and an
/// `initialize`-lifecycle `tools/list`, locally, and forward everything else.
/// On `initialize`, ALSO forward it to prime the daemon engine and record its
/// id so the daemon reply is suppressed.
///
/// Every line goes through `ledger`'s [`begin_line`](ReplyLedger::begin_line),
/// and the pump lets it go ([`end_or_keep_line`](ReplyLedger::end_or_keep_line))
/// only before a read its buffer cannot serve with a complete line. Once a lost
/// daemon's ending closed the ledger, the pump forwards nothing more: it
/// answers the line it took, if that one found the ledger closed, and each
/// complete line it already read, with the `-32603` error, and returns
/// [`AnsweredForLostDaemon`]. A failed forward is [`DaemonWriteFailed`]; the
/// requests already read behind it are then owed as well, or answered here
/// when the ledger is already closed.
fn pump_host_to_daemon<R, S, W>(
    host_in: R,
    daemon_send: S,
    host_out: &Arc<Mutex<W>>,
    shutdown: &Arc<AtomicBool>,
    suppressed_id: &Arc<Mutex<Option<Value>>>,
    ledger: &Arc<ReplyLedger>,
    pin: Option<ProxyPin<'_>>,
) -> Result<()>
where
    R: Read,
    S: Write,
    W: Write,
{
    // Its own buffer, so the lines already read are in view when a lost
    // daemon's ending closes the ledger (see `HOST_READ_CAPACITY`).
    let mut host_in = BufReader::with_capacity(HOST_READ_CAPACITY, host_in);
    let mut held = HeldLine::new(ledger);
    let result = pump_host_lines(
        &mut host_in,
        daemon_send,
        &mut held,
        host_out,
        shutdown,
        suppressed_id,
        pin,
    );
    if result.as_ref().is_err_and(daemon_write_failed) {
        // Still holding the line whose forward failed: the requests already
        // read behind it go where it went, to the ending's snapshot, or, once
        // the ending closed the ledger, to an answer from here.
        let buffered = buffered_request_ids(host_in.buffer());
        if ledger.owe_unless_closed(&buffered) == LineSlot::Closed {
            answer_unforwarded_requests(host_out, &buffered, shutdown);
        }
    }
    held.leave();
    result
}

/// The loop of [`pump_host_to_daemon`]. Returns with the line it took last
/// still `held`.
fn pump_host_lines<R, S, W>(
    host_in: &mut BufReader<R>,
    mut daemon_send: S,
    held: &mut HeldLine<'_>,
    host_out: &Arc<Mutex<W>>,
    shutdown: &AtomicBool,
    suppressed_id: &Arc<Mutex<Option<Value>>>,
    pin: Option<ProxyPin<'_>>,
) -> Result<()>
where
    R: Read,
    S: Write,
    W: Write,
{
    let mut raw = String::new();
    // Which lifecycle the host runs: an `initialize` handshake, or the
    // 2026-07-28 one that opens with `server/discover` instead.
    let mut initialized = false;
    let mut discovered = false;
    // The host's `clientInfo.name` from its `initialize`: it picks the text the
    // local answers give, as it does on the direct server.
    let mut client_name: Option<String> = None;
    loop {
        // Let the last line go before a read that can block. While the buffer
        // holds another complete line the pump keeps holding, so a lost
        // daemon's ending that closes the ledger meanwhile waits for that line
        // too; and once one closed it, the lines already read are answered
        // here.
        if held.is_held() {
            let more = host_in.buffer().contains(&b'\n');
            if held.end_or_keep(more) == LineEnd::Closed {
                let buffered = buffered_request_ids(host_in.buffer());
                answer_unforwarded_requests(host_out, &buffered, shutdown);
                return Err(anyhow::Error::msg(AnsweredForLostDaemon));
            }
        }
        raw.clear();
        match host_in.read_line(&mut raw) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let line = without_line_ending(&raw);
        if line.trim().is_empty() {
            continue;
        }

        let parsed: Option<Value> = serde_json::from_str(line).ok();
        let method = parsed
            .as_ref()
            .and_then(|v| v.get("method"))
            .and_then(Value::as_str);
        let id = parsed.as_ref().and_then(|v| v.get("id")).cloned();

        // A request of the `initialize` lifecycle. A request that names its
        // protocol version in `_meta` is the per-request lifecycle's, whose
        // results only rmcp shapes.
        let initialize_lifecycle = initialized
            && !discovered
            && !parsed
                .as_ref()
                .is_some_and(codegraph_mcp::request_declares_protocol_version);
        // A `tools/list` this proxy answers itself: one in the `initialize`
        // lifecycle.
        let local_tools_list = method == Some("tools/list") && initialize_lifecycle;
        // A `tools/call` of that lifecycle whose `projectPath` a session
        // pinned by `--path` refuses: answered here, never forwarded.
        let pin_refusal = match (pin, method, parsed.as_ref()) {
            (Some(pin), Some("tools/call"), Some(request)) if initialize_lifecycle => {
                pinned_call_refusal(pin, request)
            }
            _ => None,
        };

        // Only a REQUEST (one carrying an `id`) that the daemon is to answer
        // owes the host a reply: not the `initialize`, `tools/list` and
        // refused `tools/call` answered here, and not a notification, which
        // has no id.
        let owed = match method {
            Some("initialize") => None,
            Some("tools/list") if local_tools_list => None,
            Some("tools/call") if pin_refusal.is_some() => None,
            _ => id.clone(),
        };
        if held.begin(owed) == LineSlot::Closed {
            let unforwarded: Vec<Value> = request_id(line)
                .into_iter()
                .chain(buffered_request_ids(host_in.buffer()))
                .collect();
            answer_unforwarded_requests(host_out, &unforwarded, shutdown);
            return Err(anyhow::Error::msg(AnsweredForLostDaemon));
        }

        match method {
            Some("initialize") => {
                initialized = true;
                // Answer locally, then forward to prime the daemon and suppress
                // its reply to this id.
                let params = parsed.as_ref().and_then(|request| request.get("params"));
                client_name = params
                    .and_then(|params| params.get("clientInfo"))
                    .and_then(|client| client.get("name"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let Some(id) = id.clone() {
                    let requested = params
                        .and_then(|params| params.get("protocolVersion"))
                        .and_then(Value::as_str);
                    write_host_line(
                        host_out,
                        &reply(
                            &id,
                            codegraph_mcp::initialize_result_for(requested, client_name.as_deref()),
                        ),
                    )?;
                    *suppressed_id
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(id);
                }
                forward_to_daemon(&mut daemon_send, line).context(DaemonWriteFailed)?;
            }
            Some("tools/list") if local_tools_list => {
                // Answer locally; do NOT forward (the daemon would re-answer it).
                //
                // PRESERVE the static full-tool-surface answer
                // (`visible_tool_definitions`), NOT the dynamic
                // required-projectPath variant. This is correct here — the daemon
                // proxy path is only entered when the project has a `.codegraph/`
                // index (the daemon only starts pinned to an indexed root), so
                // the default project always resolves and the direct rmcp path's
                // dynamic `list_tools` would return the SAME full surface. The two
                // paths therefore do not diverge; the static call is retained
                // deliberately (reviewer-signed-off) rather than by omission.
                // An OpenCode client reads the descriptions naming the tools
                // the way OpenCode lists them, as the direct server answers it.
                if let Some(id) = id {
                    let tools = json!({
                        "tools": codegraph_mcp::opencode::tools_for_client(
                            codegraph_mcp::schemas::visible_tool_definitions(),
                            client_name.as_deref(),
                        )
                    });
                    write_host_line(host_out, &reply(&id, tools))?;
                }
            }
            Some("tools/call") if pin_refusal.is_some() => {
                // Answer locally, as the daemon would, held to this process's
                // answer cap; do NOT forward it.
                if let (Some(id), Some((tool, refusal))) = (id, &pin_refusal) {
                    write_host_line(
                        host_out,
                        &reply(&id, codegraph_mcp::tool_error_call_result(tool, refusal)),
                    )?;
                }
            }
            _ => {
                // Everything else (tools/call, ping, notifications, a 2026-07-28
                // `server/discover` and `tools/list`, ...) is forwarded verbatim
                // to the daemon; `begin_line` recorded its id, if any, as owed.
                if method == Some("server/discover") {
                    discovered = true;
                }
                forward_to_daemon(&mut daemon_send, line).context(DaemonWriteFailed)?;
            }
        }
    }
    Ok(())
}

/// `line` without its `\n` or `\r\n`, as [`BufRead::lines`] yields it.
fn without_line_ending(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// The line the up pump holds in its ledger, from
/// [`ReplyLedger::begin_line`] until it lets it go; dropping it lets the line
/// go on every way out of the pump, an error included.
struct HeldLine<'a> {
    ledger: &'a ReplyLedger,
    held: bool,
}

impl<'a> HeldLine<'a> {
    fn new(ledger: &'a ReplyLedger) -> Self {
        Self {
            ledger,
            held: false,
        }
    }

    fn is_held(&self) -> bool {
        self.held
    }

    /// Take a line ([`ReplyLedger::begin_line`]).
    fn begin(&mut self, owed: Option<Value>) -> LineSlot {
        self.held = true;
        self.ledger.begin_line(owed)
    }

    /// Let the handled line go, or keep holding
    /// ([`ReplyLedger::end_or_keep_line`]).
    fn end_or_keep(&mut self, more_buffered: bool) -> LineEnd {
        let end = self.ledger.end_or_keep_line(more_buffered);
        if end == LineEnd::Left {
            self.held = false;
        }
        end
    }

    /// Let the line go ([`ReplyLedger::end_line`]), if one is held.
    fn leave(&mut self) {
        if std::mem::take(&mut self.held) {
            self.ledger.end_line();
        }
    }
}

impl Drop for HeldLine<'_> {
    fn drop(&mut self) {
        self.leave();
    }
}

/// The id of `line` when it is a request: a JSON object with a `method` and
/// an `id`.
fn request_id(line: &str) -> Option<Value> {
    let request = serde_json::from_str::<Value>(line).ok()?;
    request.get("method")?;
    request.get("id").cloned()
}

/// The ids of the requests ([`request_id`]) among the complete lines in
/// `buffered`: read from the host, not handled yet.
fn buffered_request_ids(buffered: &[u8]) -> Vec<Value> {
    buffered
        .split_inclusive(|&byte| byte == b'\n')
        .filter(|chunk| chunk.ends_with(b"\n"))
        .filter_map(|chunk| std::str::from_utf8(chunk).ok())
        .filter_map(|line| request_id(without_line_ending(line)))
        .collect()
}

/// Answer each request in `ids`, which the up pump read once the daemon was
/// gone and never forwarded, with the `-32603` error
/// ([`write_daemon_lost_replies`]).
fn answer_unforwarded_requests<W: Write>(
    host_out: &Mutex<W>,
    ids: &[Value],
    host_gone: &AtomicBool,
) {
    let mut out = host_out
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    write_daemon_lost_replies(&mut *out, ids, host_gone);
}

/// daemon -> host: forward each daemon line to the host, dropping the response
/// to the suppressed-initialize id and retiring each delivered reply from
/// `ledger` — that retirement, not this pump's own EOF, is what releases the
/// teardown, so the final `tools/call` answer is delivered on every platform
/// including ones with no socket half-close. Still drains to EOF (NOT a
/// `shutdown` flag) so a daemon that keeps talking is never cut off mid-reply.
fn pump_daemon_to_host<S, W>(
    daemon_recv: S,
    host_out: &Arc<Mutex<W>>,
    suppressed_id: &Arc<Mutex<Option<Value>>>,
    ledger: &Arc<ReplyLedger>,
) -> Result<()>
where
    S: BufRead,
    W: Write,
{
    for line in daemon_recv.lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }

        // Suppress the daemon's reply to the forwarded initialize id. That id is
        // answered locally and never recorded as owed, so nothing is retired here.
        let mut delivered_id = None;
        if let Ok(resp) = serde_json::from_str::<Value>(&line) {
            let is_reply = resp.get("result").is_some() || resp.get("error").is_some();
            if is_reply {
                let resp_id = resp.get("id");
                let suppressed = suppressed_id
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let (Some(resp_id), Some(want)) = (resp_id, suppressed.as_ref())
                    && resp_id == want
                {
                    continue;
                }
                delivered_id = resp_id.cloned();
            }
        }

        // Retire AFTER the host write, while the host's writer is still held:
        // the teardown may proceed the instant the ledger settles, so the reply
        // must already be in the host's hands, and a lost daemon's ending,
        // which takes the writer before what is owed, answers only what never
        // reached the host. Once that ending closed the ledger nothing more is
        // delivered, so no reply follows its error for the same request.
        let delivered = write_host_line_then(
            host_out,
            &line,
            || !ledger.is_closed(),
            || {
                if let Some(id) = &delivered_id {
                    ledger.retire(id);
                }
            },
        )?;
        if !delivered {
            break;
        }
    }
    Ok(())
}

/// The refusal a proxy pinned by `pin` gives `request`, a `tools/call` of the
/// `initialize` lifecycle, with the name of the tool called: only a call of a
/// tool the server has ([`codegraph_mcp::schemas::is_known_tool`]) whose
/// arguments are an object naming a `projectPath` the lexical check refuses.
/// Every other call goes to the daemon, which answers it as it answers a
/// session served in its own process: an unknown tool, or a call without a
/// name, with a JSON-RPC error.
fn pinned_call_refusal(pin: ProxyPin<'_>, request: &Value) -> Option<(String, String)> {
    let params = request.get("params")?;
    let name = params.get("name")?.as_str()?;
    if !codegraph_mcp::schemas::is_known_tool(name) {
        return None;
    }
    let raw = params
        .get("arguments")?
        .as_object()?
        .get("projectPath")?
        .as_str()?;
    codegraph_mcp::pin_refusal(pin.pin, codegraph_mcp::PinScope::Project(pin.anchor), raw)
        .map(|refusal| (name.to_string(), refusal))
}

/// Build a JSON-RPC 2.0 success response line for `id` with `result`.
fn reply(id: &Value, result: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()
}

/// Write one newline-framed line to the shared host writer and flush. A write
/// that fails because nothing reads the host's end any more is a
/// [`HostStoppedReading`] error.
fn write_host_line<W: Write>(host_out: &Arc<Mutex<W>>, line: &str) -> Result<()> {
    write_host_line_then(host_out, line, || true, || {}).map(|_| ())
}

/// [`write_host_line`] with the host's writer held around it: `deliverable`
/// decides under that lock whether the line goes out at all, and `delivered`
/// runs once it is in the host's hands. Returns whether it was written.
fn write_host_line_then<W: Write>(
    host_out: &Arc<Mutex<W>>,
    line: &str,
    deliverable: impl FnOnce() -> bool,
    delivered: impl FnOnce(),
) -> Result<bool> {
    let mut out = host_out
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !deliverable() {
        return Ok(false);
    }
    writeln!(out, "{line}")
        .and_then(|()| out.flush())
        .map_err(|error| {
            if codegraph_mcp::output_reader_gone(&error) {
                anyhow::Error::new(HostStoppedReading(error))
            } else {
                anyhow::Error::from(error)
            }
        })?;
    delivered();
    Ok(true)
}

/// A write to the host failed because nothing reads the host's end of the
/// session's output any more ([`codegraph_mcp::output_reader_gone`]).
#[derive(Debug)]
struct HostStoppedReading(std::io::Error);

impl std::fmt::Display for HostStoppedReading {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the MCP host stopped reading the session's output: {}",
            self.0
        )
    }
}

impl std::error::Error for HostStoppedReading {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

fn host_stopped_reading(error: &anyhow::Error) -> bool {
    error.is::<HostStoppedReading>()
}

/// End the session once the host stopped reading its output. No reply can
/// reach the host any more, and the host -> daemon pump is parked on a host
/// read that only the host can end, so it would never return. Stop the pumps,
/// half-close this session's daemon connection (the daemon and its other
/// sessions serve on), and end the process with status 0, as a host closing
/// stdin ends it: only a `serve --mcp` process runs the proxy, for its one
/// session.
/// When a lost daemon's ending already runs, it ends the process instead.
fn end_after_host_stopped_reading(
    shutdown: &AtomicBool,
    session_end: &SessionEnd,
    stream: &Shared<Stream>,
) -> ! {
    if !session_end.claim_for_host_stopped_reading() {
        park_until_exit()
    }
    shutdown.store(true, Ordering::SeqCst);
    half_close_write(stream);
    tracing::info!("the MCP host stopped reading this session's output; the session ends");
    std::process::exit(0)
}

/// End the session once its daemon connection closed, or a forward to it
/// failed, while the host still talks to it. The daemon can answer nothing
/// more, and no server of this process saw the host's `initialize`, so the
/// session cannot go on: answer what the daemon owed
/// ([`answer_after_daemon_lost`]), say why on stderr, and exit with status 1
/// so the host starts a session that attaches again.
///
/// Returns only when the host side finished first: the daemon closing its end
/// is then the normal teardown. Parks when another ending runs.
fn end_after_daemon_lost<W: Write>(
    host_out: &Mutex<W>,
    ledger: &ReplyLedger,
    host_gone: &AtomicBool,
    session_end: &SessionEnd,
) {
    match session_end.claim_for_daemon_loss() {
        EndingClaim::Won => {}
        EndingClaim::HostDone => return,
        EndingClaim::Taken => park_until_exit(),
    }
    answer_after_daemon_lost(host_out, ledger, host_gone);
    // stdout carries JSON-RPC only; MCP hosts log stderr. `writeln!` rather
    // than `eprintln!`, which panics on a broken stderr and would keep the
    // process from exiting.
    let _ = writeln!(std::io::stderr(), "[CodeGraph MCP] {DAEMON_LOST_NOTICE}");
    std::process::exit(DAEMON_LOST_EXIT)
}

/// What a lost daemon's ending does before it exits. Take the host's writer,
/// close the ledger and take what the daemon owed
/// ([`ReplyLedger::close_for_daemon_loss`]), and answer each of those requests
/// with the `-32603` error, unless the watchdog found the host gone
/// (`host_gone`); a failed write stops the answers. Then let the writer go and
/// wait, at most [`HOLD_BUDGET`], until the up pump holds no line: a line it
/// took after the close, and each complete line it already read when it
/// found the ledger closed, is its own to answer.
fn answer_after_daemon_lost<W: Write>(
    host_out: &Mutex<W>,
    ledger: &ReplyLedger,
    host_gone: &AtomicBool,
) {
    {
        let mut out = host_out
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let owed = ledger.close_for_daemon_loss();
        write_daemon_lost_replies(&mut *out, &owed, host_gone);
    }
    ledger.wait_until_released(HOLD_BUDGET);
}

/// The JSON-RPC error line for request `id`, which the lost daemon never
/// answered.
fn daemon_lost_reply(id: &Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": codegraph_mcp::protocol::error_codes::INTERNAL_ERROR,
            "message": DAEMON_LOST_MESSAGE,
        },
    })
    .to_string()
}

/// Write [`daemon_lost_reply`] for `id` to the host and flush.
fn write_daemon_lost_reply<W: Write>(out: &mut W, id: &Value) -> std::io::Result<()> {
    writeln!(out, "{}", daemon_lost_reply(id))?;
    out.flush()
}

/// Answer each request in `ids` ([`write_daemon_lost_reply`]), unless the
/// watchdog found the host gone (`host_gone`); a failed write stops the
/// answers.
fn write_daemon_lost_replies<W: Write>(out: &mut W, ids: &[Value], host_gone: &AtomicBool) {
    for id in ids {
        if host_gone.load(Ordering::SeqCst) || write_daemon_lost_reply(out, id).is_err() {
            return;
        }
    }
}

/// Park the calling thread for good: an ending on another thread exits the
/// process.
fn park_until_exit() -> ! {
    loop {
        thread::park();
    }
}

/// Forward one host line to the daemon socket with newline framing + flush.
/// The client hello a proxy sends the daemon, without its newline: the host
/// pid, and `start_path`, the folder the session started in, when it is UTF-8
/// and the line stays within [`MAX_HELLO_LINE_BYTES`]. A longer first line is
/// not a hello to the daemon, which hands it on as the first JSON-RPC frame,
/// so the start path is left out instead and the session gets no worktree
/// notice. A daemon that predates the field ignores it. `pinned` (the session
/// was started with `--path`) adds `"pinned":true`, to the hello without a
/// start path too; a daemon that predates it ignores it as well.
#[must_use]
pub fn client_hello_line(host_pid: u32, start_path: Option<&Path>, pinned: bool) -> String {
    let with_pin = |mut hello: Value| {
        if pinned {
            hello["pinned"] = json!(true);
        }
        hello.to_string()
    };
    let bare = with_pin(json!({ "hostPid": host_pid }));
    let Some(start) = start_path.and_then(Path::to_str) else {
        return bare;
    };
    let line = with_pin(json!({ "hostPid": host_pid, "startPath": start }));
    if line.len() <= MAX_HELLO_LINE_BYTES {
        line
    } else {
        bare
    }
}

fn forward_to_daemon<S: Write>(daemon_send: &mut S, line: &str) -> Result<()> {
    writeln!(daemon_send, "{line}")?;
    daemon_send.flush()?;
    Ok(())
}

/// Event-driven shutdown signal for the PPID watchdog.
///
/// The watchdog must still wake every [`PPID_POLL_INTERVAL`] to re-run the
/// supervision check (host death is detected by polling, not by an event), but
/// the *shutdown* itself is an event: when teardown signals it the watchdog has
/// to wake at once so `WatchdogGuard::drop`'s join returns promptly instead of
/// blocking out the remainder of a `thread::sleep` (the old up-to-500ms stall).
///
/// A `Condvar` over a `Mutex<bool>` gives exactly that: [`wait_timeout`] parks
/// until either the timer elapses (a poll tick) or [`signal`] wakes it (a
/// shutdown). The `bool` is also the predicate guarding against the lost-wakeup
/// race — a `signal()` that lands before the wait is seen on entry.
///
/// [`wait_timeout`]: Shutdown::wait_timeout
/// [`signal`]: Shutdown::signal
struct Shutdown {
    signaled: Mutex<bool>,
    woke: Condvar,
}

impl Shutdown {
    fn new() -> Self {
        Self {
            signaled: Mutex::new(false),
            woke: Condvar::new(),
        }
    }

    /// Raise the shutdown event and wake every parked waiter at once.
    fn signal(&self) {
        let mut guard = self
            .signaled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = true;
        self.woke.notify_all();
    }

    /// Park until `signal()` fires or `timeout` elapses. Returns `true` when the
    /// wake was a shutdown signal, `false` on a plain timeout (a poll tick). The
    /// predicate is checked under the lock first, so a signal racing ahead of
    /// the wait is never missed and spurious wakeups never report a false
    /// shutdown.
    fn wait_timeout(&self, timeout: Duration) -> bool {
        let guard = self
            .signaled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (guard, _) = self
            .woke
            .wait_timeout_while(guard, timeout, |&mut signaled| !signaled)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard
    }
}

/// Spawn the PPID watchdog. Returns a guard whose drop joins the thread; the
/// thread exits the instant `wake` is signaled (by teardown or by its own
/// host-death detection) — the `Condvar` wake makes the join return without
/// waiting out a poll.
///
/// Two signals, two consumers: `wake` (a `Condvar`) is what the watchdog itself
/// parks on, so teardown can break it immediately; `pump_shutdown` (the
/// `AtomicBool` the pump loops poll per-line) is flipped by the watchdog when it
/// detects host death, so the host->daemon pump tears down too. On host death
/// the watchdog flips BOTH; on a clean teardown the caller signals `wake` (the
/// up pump has already exited on its own EOF, so its `AtomicBool` is moot).
fn spawn_ppid_watchdog(
    host_ppid: Option<u32>,
    wake: Arc<Shutdown>,
    pump_shutdown: Arc<AtomicBool>,
) -> WatchdogGuard {
    let original_ppid = current_ppid();
    let handle = thread::spawn(move || {
        loop {
            if wake.wait_timeout(PPID_POLL_INTERVAL) {
                break;
            }
            let state = SupervisionState {
                original_ppid,
                current_ppid: current_ppid(),
                host_pid: host_ppid,
                // The proxy is a short-lived child of the real host (never setsid'd),
                // so ppid divergence DOES mean the host died — keep that signal.
                session_leader: false,
            };
            if supervision_lost_reason(&state, is_process_alive).is_some() {
                pump_shutdown.store(true, Ordering::SeqCst);
                wake.signal();
                break;
            }
        }
    });
    WatchdogGuard {
        handle: Some(handle),
    }
}

struct WatchdogGuard {
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for WatchdogGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The client hello names where the session started, and the daemon
    /// reads it back.
    #[test]
    fn the_client_hello_names_the_folder_the_session_started_in() {
        let start = std::env::temp_dir().join("cg-proxy-start").join("wt");
        let line = client_hello_line(42, Some(&start), false);
        let hello = crate::session::parse_client_hello(&line).unwrap();
        assert_eq!(hello.host_pid, 42);
        assert_eq!(hello.start_path, Some(start));
        assert_eq!(client_hello_line(42, None, false), "{\"hostPid\":42}");
    }

    /// A line the daemon would not read as a hello is never sent: a start
    /// path that would take it past 4096 bytes is left out, and the session
    /// gets no worktree notice instead of losing its hello.
    #[test]
    fn a_client_hello_past_the_line_limit_leaves_the_start_path_out() {
        let overhead = json!({ "hostPid": 42, "startPath": "" }).to_string().len();
        let fitting = format!("/{}", "a".repeat(MAX_HELLO_LINE_BYTES - overhead - 1));
        let line = client_hello_line(42, Some(Path::new(&fitting)), false);
        assert_eq!(line.len(), MAX_HELLO_LINE_BYTES);
        assert!(
            line.contains("startPath"),
            "a line of exactly the limit keeps it"
        );
        assert_eq!(crate::session::parse_client_hello_line(&line), Some(42));
        let longer = format!("{fitting}a");
        let line = client_hello_line(42, Some(Path::new(&longer)), false);
        assert_eq!(line, "{\"hostPid\":42}");
        assert_eq!(crate::session::parse_client_hello_line(&line), Some(42));
    }

    /// A start path that is not UTF-8 cannot be a JSON string: it is left out.
    #[cfg(unix)]
    #[test]
    fn a_start_path_that_is_not_utf8_is_left_out() {
        use std::os::unix::ffi::OsStrExt as _;
        let start = Path::new(std::ffi::OsStr::from_bytes(b"/work/w\xff"));
        assert_eq!(client_hello_line(5, Some(start), false), "{\"hostPid\":5}");
        assert_eq!(
            client_hello_line(5, Some(start), true),
            "{\"hostPid\":5,\"pinned\":true}"
        );
    }

    /// A pinned session's hello says so, with its start path or, when that
    /// does not fit, without it; the daemon reads the field back.
    #[test]
    fn a_pinned_hello_says_so_with_or_without_its_start_path() {
        let start = std::env::temp_dir().join("app");
        let line = client_hello_line(5, Some(&start), true);
        assert_eq!(
            line,
            json!({ "hostPid": 5, "pinned": true, "startPath": start.to_str().unwrap() })
                .to_string()
        );
        assert!(
            line.starts_with("{\"hostPid\":5,\"pinned\":true,"),
            "{line}"
        );
        let hello = crate::session::parse_client_hello(&line).unwrap();
        assert!(hello.pinned);
        assert_eq!(hello.start_path.as_deref(), Some(start.as_path()));
        let long = std::env::temp_dir().join("a".repeat(MAX_HELLO_LINE_BYTES));
        assert_eq!(
            client_hello_line(5, Some(&long), true),
            "{\"hostPid\":5,\"pinned\":true}"
        );
        assert_eq!(
            client_hello_line(5, None, true),
            "{\"hostPid\":5,\"pinned\":true}"
        );
        let unpinned =
            crate::session::parse_client_hello(&client_hello_line(5, Some(&start), false)).unwrap();
        assert!(!unpinned.pinned);
    }
    use std::time::Instant;

    /// A watchdog still needs to wake every poll interval to run the supervision
    /// check (host-death detection is a poll, not an event), but the *shutdown*
    /// signal must wake it immediately. With a plain `thread::sleep`, a signal
    /// raised mid-sleep is invisible until the sleep elapses, so `drop`+`join`
    /// blocked up to one full poll interval (~500ms) on every clean exit.
    ///
    /// `Shutdown::wait_timeout` is the fix: it parks on a `Condvar` and returns
    /// the instant `signal()` is called. This test parks a thread on a LONG
    /// timeout, signals from the main thread, and asserts the parked thread
    /// woke in WELL UNDER the timeout — proving the wake is event-driven, not a
    /// timer that must run out.
    #[test]
    fn shutdown_signal_wakes_waiter_immediately() {
        let long = Duration::from_secs(10);
        let shutdown = Arc::new(Shutdown::new());

        let waiter = Arc::clone(&shutdown);
        let parked = thread::spawn(move || {
            let start = Instant::now();
            // Returns `true` only if shutdown was signaled (vs. timing out).
            let signaled = waiter.wait_timeout(long);
            (signaled, start.elapsed())
        });

        // Give the waiter a beat to actually park on the condvar, then signal.
        thread::sleep(Duration::from_millis(20));
        shutdown.signal();

        let (signaled, elapsed) = parked.join().expect("waiter thread panicked");
        assert!(signaled, "wait_timeout must report the shutdown signal");
        assert!(
            elapsed < Duration::from_millis(500),
            "Condvar wake must be near-immediate, not bounded by the {long:?} \
             timeout; woke after {elapsed:?}"
        );
    }

    /// When NO signal arrives, `wait_timeout` must run out the timer and report
    /// `false` (a poll tick, not a shutdown) — this is what keeps the watchdog
    /// polling `supervision_lost_reason` every `PPID_POLL_INTERVAL`.
    #[test]
    fn shutdown_wait_times_out_when_not_signaled() {
        let shutdown = Shutdown::new();
        let start = Instant::now();
        let signaled = shutdown.wait_timeout(Duration::from_millis(40));
        assert!(
            !signaled,
            "an un-signaled wait must report a timeout, not a signal"
        );
        assert!(
            start.elapsed() >= Duration::from_millis(40),
            "wait_timeout must actually wait out the poll interval"
        );
    }

    /// A signal raised BEFORE the wait must be observed immediately (the
    /// predicate is checked under the lock before parking), so a shutdown that
    /// races ahead of the watchdog loop is never missed.
    #[test]
    fn shutdown_already_signaled_returns_without_waiting() {
        let shutdown = Shutdown::new();
        shutdown.signal();
        let start = Instant::now();
        let signaled = shutdown.wait_timeout(Duration::from_secs(10));
        assert!(signaled, "a pre-set shutdown must be seen on entry");
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "a pre-signaled wait must not park"
        );
    }

    /// The host pid a Windows session announces is 0 (`current_ppid` has no
    /// parent pid to report there), and it names no host. The watchdog must
    /// leave the pumps running past its first supervision checks rather than
    /// take pid 0 for a host that exited and drop the next request.
    #[test]
    fn a_watchdog_given_host_pid_zero_leaves_the_pumps_running() {
        let wake = Arc::new(Shutdown::new());
        let flag = Arc::new(AtomicBool::new(false));
        let watchdog = spawn_ppid_watchdog(Some(0), Arc::clone(&wake), Arc::clone(&flag));
        // Three poll intervals. The defect fires on the first check, so a
        // longer wait only makes a failure more certain; a wait too short to
        // reach a check could only pass falsely.
        thread::sleep(PPID_POLL_INTERVAL * 3);
        let tripped = flag.load(Ordering::SeqCst);
        wake.signal();
        drop(watchdog);
        assert!(
            !tripped,
            "the watchdog took host pid 0 for a host that exited and stopped the pumps"
        );
    }

    #[test]
    fn only_an_older_plain_release_is_classified_for_replacement() {
        // The hello of a daemon of v0.56.2 or earlier, which names no project.
        let hello = |version: Option<&str>, protocol: u64| match version {
            Some(version) => json!({ "codegraph": version, "protocol": protocol }),
            None => json!({ "protocol": protocol }),
        };
        // Every case but `Same` holds whether the daemon predates
        // `projectIdentity` or names its project, as a later build does.
        let assert_either_shape = |predates: Value, ours: &str, want: DaemonPeer| {
            let mut names = predates.clone();
            names["projectIdentity"] = json!(IDENTITY);
            for hello in [predates, names] {
                assert_eq!(
                    classify_against(&hello, ours),
                    want,
                    "{hello} against {ours}"
                );
            }
        };
        let ours = "0.55.0";
        let mut same = hello(Some(ours), EXPECTED_PROTOCOL);
        same["projectIdentity"] = json!(IDENTITY);
        assert_eq!(classify_against(&same, ours), DaemonPeer::Same);
        for older in ["0.54.0", "0.54.12", "0.0.1"] {
            assert_either_shape(
                hello(Some(older), EXPECTED_PROTOCOL),
                ours,
                DaemonPeer::OlderRelease {
                    version: older.to_string(),
                },
            );
        }
        for foreign in [
            "0.55.1",
            "1.0.0",
            "0.56.0-rc.1",
            "0.54.0-rc.1",
            "0.54",
            "0.54.0.1",
            "v0.54.0",
            "0.54.x",
            "",
        ] {
            assert_either_shape(
                hello(Some(foreign), EXPECTED_PROTOCOL),
                ours,
                DaemonPeer::Foreign {
                    version: Some(foreign.to_string()),
                },
            );
        }
        assert_either_shape(
            hello(None, EXPECTED_PROTOCOL),
            ours,
            DaemonPeer::Foreign { version: None },
        );
        // Another protocol at the same version is never replaced either, even
        // when its hello names no project.
        assert_either_shape(
            hello(Some(ours), EXPECTED_PROTOCOL + 1),
            ours,
            DaemonPeer::Foreign {
                version: Some(ours.to_string()),
            },
        );
        // A prerelease build never replaces anything.
        assert_either_shape(
            hello(Some("0.54.0"), EXPECTED_PROTOCOL),
            "0.55.0-dev",
            DaemonPeer::Foreign {
                version: Some("0.54.0".to_string()),
            },
        );
    }

    const IDENTITY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn verify_daemon_hello_accepts_matching_build() {
        let hello = json!({
            "codegraph": env!("CARGO_PKG_VERSION"),
            "protocol": EXPECTED_PROTOCOL,
            "projectIdentity": IDENTITY,
        });
        assert_eq!(verify_daemon_hello(&hello, IDENTITY).ok(), Some(None));
    }

    #[test]
    fn verify_daemon_hello_rejects_version_or_protocol_divergence() {
        let wrong_version = json!({
            "codegraph": "0.0.0-nope",
            "protocol": EXPECTED_PROTOCOL,
            "projectIdentity": IDENTITY,
        });
        assert_eq!(
            verify_daemon_hello(&wrong_version, IDENTITY).ok(),
            Some(Some(ProxyOutcome::VersionMismatch))
        );
        let wrong_protocol = json!({
            "codegraph": env!("CARGO_PKG_VERSION"),
            "protocol": EXPECTED_PROTOCOL + 1,
            "projectIdentity": IDENTITY,
        });
        assert_eq!(
            verify_daemon_hello(&wrong_protocol, IDENTITY).ok(),
            Some(Some(ProxyOutcome::VersionMismatch))
        );
        let missing_fields = json!({ "unrelated": true });
        assert_eq!(
            verify_daemon_hello(&missing_fields, IDENTITY).ok(),
            Some(Some(ProxyOutcome::VersionMismatch))
        );
    }

    #[test]
    fn verify_daemon_hello_leaves_another_version_to_the_handover_whatever_its_project() {
        // A daemon of another build may predate `projectIdentity`, or name any
        // project: `classify_daemon_hello` sorts it, as before.
        for identity in [None, Some("another-project")] {
            let mut hello = json!({ "codegraph": "0.0.1", "protocol": EXPECTED_PROTOCOL });
            if let Some(identity) = identity {
                hello["projectIdentity"] = json!(identity);
            }
            assert_eq!(
                verify_daemon_hello(&hello, IDENTITY).ok(),
                Some(Some(ProxyOutcome::VersionMismatch)),
                "{hello}"
            );
        }
    }

    #[test]
    fn verify_daemon_hello_of_this_build_without_this_project_is_unproven() {
        let other = "f".repeat(64);
        for identity in [Value::from(other.as_str()), Value::from(7), Value::Null] {
            let hello = json!({
                "codegraph": env!("CARGO_PKG_VERSION"),
                "protocol": EXPECTED_PROTOCOL,
                "projectIdentity": identity,
            });
            assert!(
                matches!(
                    verify_daemon_hello(&hello, IDENTITY),
                    Err(ConnectError::Unproven(_))
                ),
                "a hello of this build that does not name this project is unproven: {hello}"
            );
        }
    }

    /// A daemon of this version that names no project predates
    /// `projectIdentity`: v0.56.2 and earlier, or an unreleased build that
    /// still reports their version. It is handed over like an older release.
    /// One that names a project attaches only when it names this one.
    #[test]
    fn a_hello_of_this_version_without_a_project_is_an_older_build() {
        let ours = env!("CARGO_PKG_VERSION");
        let without = json!({ "codegraph": ours, "pid": 1, "socketPath": "/s", "protocol": 1 });
        assert_eq!(
            verify_daemon_hello(&without, IDENTITY).ok(),
            Some(Some(ProxyOutcome::VersionMismatch)),
            "a hello without projectIdentity goes to the handover"
        );
        assert_eq!(
            classify_daemon_hello(&without),
            DaemonPeer::OlderRelease {
                version: ours.to_string()
            },
            "and the handover replaces it as an older build"
        );

        let mut equal = without.clone();
        equal["projectIdentity"] = json!(IDENTITY);
        assert_eq!(verify_daemon_hello(&equal, IDENTITY).ok(), Some(None));
        assert_eq!(classify_daemon_hello(&equal), DaemonPeer::Same);

        let mut unequal = without;
        unequal["projectIdentity"] = json!("f".repeat(64));
        assert!(
            matches!(
                verify_daemon_hello(&unequal, IDENTITY),
                Err(ConnectError::Unproven(_))
            ),
            "a hello naming another project stays unproven"
        );
        assert_ne!(
            classify_daemon_hello(&unequal),
            DaemonPeer::OlderRelease {
                version: ours.to_string()
            },
            "a hello naming another project is never replaced as an older build"
        );
    }

    #[test]
    fn reply_builds_jsonrpc_success_envelope() {
        let line = reply(&json!(7), json!({ "ok": true }));
        let parsed: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed["jsonrpc"], json!("2.0"));
        assert_eq!(parsed["id"], json!(7));
        assert_eq!(parsed["result"]["ok"], json!(true));
    }

    #[test]
    fn write_host_line_and_forward_to_daemon_frame_and_flush() {
        let host_out = Arc::new(Mutex::new(Vec::<u8>::new()));
        write_host_line(&host_out, "hello").unwrap();
        let written = host_out.lock().unwrap().clone();
        assert_eq!(String::from_utf8(written).unwrap(), "hello\n");

        let mut daemon = Vec::<u8>::new();
        forward_to_daemon(&mut daemon, "frame").unwrap();
        assert_eq!(String::from_utf8(daemon).unwrap(), "frame\n");
    }

    #[test]
    fn pump_host_to_daemon_answers_initialize_and_tools_list_locally() {
        let host_in = std::io::Cursor::new(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n\
             {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n\
             \n\
             {\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\"}\n"
                .as_bytes()
                .to_vec(),
        );
        let mut daemon_sink = Vec::<u8>::new();
        let host_out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let suppressed: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let ledger = Arc::new(ReplyLedger::default());

        pump_host_to_daemon(
            host_in,
            &mut daemon_sink,
            &host_out,
            &shutdown,
            &suppressed,
            &ledger,
            None,
        )
        .expect("pump runs to host_in EOF");

        let to_host = String::from_utf8(host_out.lock().unwrap().clone()).unwrap();
        assert!(to_host.contains("\"id\":1"), "initialize answered locally");
        assert!(to_host.contains("\"id\":2"), "tools/list answered locally");

        let to_daemon = String::from_utf8(daemon_sink).unwrap();
        assert!(
            to_daemon.contains("initialize"),
            "initialize forwarded to prime daemon"
        );
        assert!(to_daemon.contains("tools/call"), "other methods forwarded");
        assert!(
            !to_daemon.contains("tools/list"),
            "tools/list not forwarded"
        );

        assert_eq!(
            *suppressed.lock().unwrap(),
            Some(json!(1)),
            "the forwarded initialize id is recorded for reply suppression"
        );

        // Only the FORWARDED request whose reply must come from the daemon (id 3)
        // is owed. The locally answered initialize (id 1, suppressed) and
        // tools/list (id 2, not forwarded) are already delivered, so recording
        // them would leave the ledger permanently unsettled.
        assert!(
            !ledger.wait_until_settled(Duration::from_millis(0)),
            "the forwarded tools/call still owes the host a reply"
        );
        ledger.retire(&json!(3));
        assert!(
            ledger.wait_until_settled(Duration::from_millis(0)),
            "retiring the only owed id settles the ledger"
        );
    }

    /// Run the host->daemon pump over `requests` (one JSON value per line) and
    /// return what reached the host, what reached the daemon, and the ledger.
    fn pump(requests: &[Value]) -> (Vec<Value>, Vec<Value>, Arc<ReplyLedger>) {
        pump_pinned(requests, None)
    }

    /// [`pump`] for a session pinned by `pin`.
    fn pump_pinned(
        requests: &[Value],
        pin: Option<ProxyPin<'_>>,
    ) -> (Vec<Value>, Vec<Value>, Arc<ReplyLedger>) {
        let input: String = requests.iter().map(|r| format!("{r}\n")).collect();
        let mut daemon_sink = Vec::<u8>::new();
        let host_out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let ledger = Arc::new(ReplyLedger::default());
        pump_host_to_daemon(
            std::io::Cursor::new(input.into_bytes()),
            &mut daemon_sink,
            &host_out,
            &Arc::new(AtomicBool::new(false)),
            &Arc::new(Mutex::new(None)),
            &ledger,
            pin,
        )
        .expect("pump runs to host_in EOF");
        let lines = |bytes: Vec<u8>| -> Vec<Value> {
            String::from_utf8(bytes)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        };
        let to_host = lines(host_out.lock().unwrap().clone());
        (to_host, lines(daemon_sink), ledger)
    }

    fn search_call(id: i64, project_path: &str, version: Option<&str>) -> Value {
        let mut params = json!({ "name": "codegraph_search",
            "arguments": { "query": "x", "projectPath": project_path } });
        if let Some(version) = version {
            params["_meta"] = meta(version);
        }
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params})
    }

    /// A proxy pinned by `--path` answers an `initialize`-lifecycle
    /// `tools/call` whose `projectPath` is outside its project with the
    /// refusal the daemon would give, and does not forward it or owe its
    /// reply. A call inside the project, a nested project's (the daemon
    /// checks that one), one that names its protocol version in `_meta`, and
    /// a batch all go to the daemon.
    #[test]
    fn a_pinned_proxy_answers_a_call_outside_its_project_itself() {
        let anchor = std::env::temp_dir().join("cg-proxy-pin-none").join("proj");
        let pin = codegraph_mcp::Pin::new(anchor.clone());
        let outside = std::env::temp_dir().join("cg-proxy-pin-none").join("other");
        let outside = outside.to_str().unwrap();
        let inside = anchor.join("src");
        let inside = inside.to_str().unwrap();
        let batch = json!([search_call(9, outside, None)]);
        let (to_host, to_daemon, ledger) = pump_pinned(
            &[
                initialize(1, "2025-06-18"),
                search_call(2, outside, None),
                search_call(3, inside, None),
                search_call(4, "../other", None),
                search_call(5, outside, Some("2026-07-28")),
                batch.clone(),
            ],
            Some(ProxyPin {
                pin: &pin,
                anchor: &anchor,
            }),
        );
        let refusal = |raw: &str| {
            codegraph_mcp::tool_error_call_result(
                "codegraph_search",
                &codegraph_mcp::pin_refusal(&pin, codegraph_mcp::PinScope::Project(&anchor), raw)
                    .unwrap(),
            )
        };
        assert_eq!(to_host.len(), 3, "{to_host:#?}");
        assert_eq!(
            to_host[1],
            json!({"jsonrpc": "2.0", "id": 2, "result": refusal(outside)})
        );
        assert_eq!(
            to_host[2],
            json!({"jsonrpc": "2.0", "id": 4, "result": refusal("../other")})
        );
        assert_eq!(to_host[1]["result"]["isError"], json!(true));
        assert!(
            to_host[1]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("Error: This server was started with --path and answers only for"),
            "{to_host:#?}"
        );
        let forwarded: Vec<Value> = to_daemon
            .iter()
            .map(|line| line.get("id").cloned().unwrap_or_else(|| line.clone()))
            .collect();
        assert_eq!(
            forwarded,
            vec![json!(1), json!(3), json!(5), batch],
            "the initialize, the call inside the project, the 2026-07-28 call and the batch"
        );
        for owed in [3, 5] {
            assert!(!ledger.wait_until_settled(Duration::from_millis(0)));
            ledger.retire(&json!(owed));
        }
        assert!(
            ledger.wait_until_settled(Duration::from_millis(0)),
            "a refused call owes no reply"
        );
    }

    /// The refusal a pinned proxy gives itself is held to the answer cap of
    /// its own process, 45,000 bytes by default, as the answers of a session
    /// served in that process are: the refusal names the project twice, so a
    /// project path of 25,000 bytes takes it past the cap, and the answer is
    /// cut there and ends with the closing note. A refused `codegraph_export`
    /// is answered whole, as a session's refusal of one is.
    #[test]
    fn a_pinned_proxys_own_refusal_is_held_to_the_answer_cap() {
        let mut anchor = std::env::temp_dir().join("cg-proxy-pin-none");
        for n in 0..2_500 {
            anchor.push(format!("dir_{n:05}"));
        }
        let pin = codegraph_mcp::Pin::new(anchor.clone());
        let outside = std::env::temp_dir().join("cg-proxy-pin-none").join("other");
        let outside = outside.to_str().unwrap();
        let export = json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "codegraph_export", "arguments": { "projectPath": outside } }});
        let (to_host, to_daemon, _) = pump_pinned(
            &[
                initialize(1, "2025-06-18"),
                search_call(2, outside, None),
                export,
            ],
            Some(ProxyPin {
                pin: &pin,
                anchor: &anchor,
            }),
        );
        assert_eq!(to_daemon.len(), 1, "only the initialize is forwarded");
        let refusal = format!(
            "Error: {}",
            codegraph_mcp::pin_refusal(&pin, codegraph_mcp::PinScope::Project(&anchor), outside)
                .unwrap()
        );
        assert!(refusal.len() > 50_000, "{} bytes", refusal.len());
        let text = |id: i64| -> &str {
            let answer = to_host
                .iter()
                .find(|line| line["id"] == json!(id))
                .unwrap_or_else(|| panic!("no answer to {id}: {to_host:#?}"));
            assert_eq!(answer["result"]["isError"], json!(true));
            answer["result"]["content"][0]["text"].as_str().unwrap()
        };
        let searched = text(2);
        assert!(
            searched.len() <= 45_000,
            "the refusal is {} bytes, past the 45,000-byte answer cap",
            searched.len()
        );
        let kept = searched
            .strip_suffix("\n\n... (output truncated)")
            .unwrap_or_else(|| panic!("no closing note: {:?}", &searched[searched.len() - 80..]));
        assert!(refusal.starts_with(kept) && kept.len() > 36_000);
        assert_eq!(
            text(3),
            refusal,
            "a refused codegraph_export is answered whole"
        );
    }

    /// Without a pin the same calls all go to the daemon.
    #[test]
    fn an_unpinned_proxy_forwards_every_call() {
        let outside = std::env::temp_dir().join("cg-proxy-pin-none").join("other");
        let (to_host, to_daemon, _) = pump(&[
            initialize(1, "2025-06-18"),
            search_call(2, outside.to_str().unwrap(), None),
        ]);
        assert_eq!(to_host.len(), 1, "{to_host:#?}");
        assert_eq!(to_daemon.len(), 2, "{to_daemon:#?}");
    }

    /// A pinned proxy answers only a call of a tool it knows, whose
    /// arguments are an object, itself. A call of an unknown tool, one
    /// without a name and one whose arguments are no object go to the
    /// daemon, which answers them as it answers any session's, so the reply
    /// does not depend on the session being proxied.
    #[test]
    fn a_pinned_proxy_forwards_a_call_that_names_no_known_tool() {
        let anchor = std::env::temp_dir().join("cg-proxy-pin-none").join("proj");
        let pin = codegraph_mcp::Pin::new(anchor.clone());
        let outside = std::env::temp_dir().join("cg-proxy-pin-none").join("other");
        let outside = outside.to_str().unwrap();
        let call = |id: i64, params: Value| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params});
        let (to_host, to_daemon, _) = pump_pinned(
            &[
                initialize(1, "2025-06-18"),
                call(
                    2,
                    json!({ "name": "codegraph_nope", "arguments": { "projectPath": outside } }),
                ),
                call(3, json!({ "arguments": { "projectPath": outside } })),
                call(
                    4,
                    json!({ "name": "codegraph_search", "arguments": [{ "projectPath": outside }] }),
                ),
                search_call(5, outside, None),
            ],
            Some(ProxyPin {
                pin: &pin,
                anchor: &anchor,
            }),
        );
        let forwarded: Vec<Value> = to_daemon.iter().map(|line| line["id"].clone()).collect();
        assert_eq!(
            forwarded,
            vec![json!(1), json!(2), json!(3), json!(4)],
            "the initialize, the unknown tool's call, the nameless call and the call with \
             arguments that are no object"
        );
        assert_eq!(to_host.len(), 2, "{to_host:#?}");
        assert_eq!(to_host[1]["id"], json!(5), "{to_host:#?}");
        assert_eq!(to_host[1]["result"]["isError"], json!(true), "{to_host:#?}");
    }

    fn meta(version: &str) -> Value {
        json!({
            "io.modelcontextprotocol/protocolVersion": version,
            "io.modelcontextprotocol/clientCapabilities": {},
            "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "0"}
        })
    }

    fn initialize(id: i64, version: &str) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": "initialize", "params": {
            "protocolVersion": version, "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"}}})
    }

    /// MCP 2026-07-28 has no `initialize`: the session opens with
    /// `server/discover` and names its version in every request's `_meta`, and
    /// only rmcp gives such a `tools/list` its `resultType`. Both are the
    /// daemon's to answer, and both are owed.
    #[test]
    fn pump_host_to_daemon_forwards_a_2026_tools_list_and_owes_its_reply() {
        let (to_host, to_daemon, ledger) = pump(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "server/discover",
                   "params": {"_meta": meta("2026-07-28")}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list",
                   "params": {"_meta": meta("2026-07-28")}}),
        ]);
        assert!(to_host.is_empty(), "nothing answered locally: {to_host:?}");
        let methods: Vec<&str> = to_daemon
            .iter()
            .map(|request| request["method"].as_str().unwrap())
            .collect();
        assert_eq!(methods, ["server/discover", "tools/list"]);
        ledger.retire(&json!(1));
        assert!(
            !ledger.wait_until_settled(Duration::from_millis(0)),
            "the forwarded tools/list still owes the host a reply"
        );
        ledger.retire(&json!(2));
        assert!(ledger.wait_until_settled(Duration::from_millis(0)));
    }

    /// After an `initialize`, a `tools/list` with no protocol version in `_meta`
    /// is still answered here; one that names a version is rmcp's to shape.
    #[test]
    fn pump_host_to_daemon_answers_only_an_initialize_lifecycle_tools_list_locally() {
        let (to_host, to_daemon, _) = pump(&[
            initialize(1, "2025-06-18"),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list",
                   "params": {"_meta": meta("2025-06-18")}}),
        ]);
        let ids: Vec<&Value> = to_host.iter().map(|reply| &reply["id"]).collect();
        assert_eq!(ids, [&json!(1), &json!(2)]);
        assert_eq!(
            to_host[1]["result"],
            json!({"tools": codegraph_mcp::schemas::visible_tool_definitions()})
        );
        let forwarded: Vec<(&str, &Value)> = to_daemon
            .iter()
            .map(|request| (request["method"].as_str().unwrap(), &request["id"]))
            .collect();
        assert_eq!(
            forwarded,
            [
                ("initialize", &json!(1)),
                ("notifications/initialized", &Value::Null),
                ("tools/list", &json!(3)),
            ]
        );
    }

    /// A session that opened with `server/discover` runs the per-request
    /// lifecycle even if it also sent an `initialize`, so its `tools/list` is
    /// the daemon's to answer, `_meta` or not.
    #[test]
    fn pump_host_to_daemon_forwards_a_tools_list_after_server_discover() {
        let (to_host, to_daemon, _) = pump(&[
            initialize(1, "2025-06-18"),
            json!({"jsonrpc": "2.0", "id": 2, "method": "server/discover",
                   "params": {"_meta": meta("2026-07-28")}}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}),
        ]);
        let ids: Vec<&Value> = to_host.iter().map(|reply| &reply["id"]).collect();
        assert_eq!(ids, [&json!(1)], "only the initialize is answered here");
        assert_eq!(to_daemon.last().unwrap()["method"], "tools/list");
    }

    /// The local `initialize` answer negotiates what the direct server does: a
    /// version with an `initialize` handshake is echoed, 2026-07-28 (which has
    /// none) and an unknown one get 2024-11-05.
    #[test]
    fn pump_host_to_daemon_answers_initialize_with_the_version_the_direct_server_negotiates() {
        for (asked, answered) in [
            ("2025-06-18", "2025-06-18"),
            ("2025-11-25", "2025-11-25"),
            ("2024-11-05", "2024-11-05"),
            ("2026-07-28", "2024-11-05"),
            ("1999-01-01", "2024-11-05"),
        ] {
            let (to_host, _, _) = pump(&[initialize(1, asked)]);
            let mut expected = codegraph_mcp::initialize_result();
            expected["protocolVersion"] = json!(answered);
            assert_eq!(to_host[0]["result"], expected, "{asked}");
        }
    }

    /// An OpenCode client lists our tools as `codegraph_codegraph_<tool>`, and
    /// the `initialize` and `tools/list` answered here name them that way, as
    /// the direct server does; each tool keeps its name. The `initialize` the
    /// daemon is primed with is the host's own, so the daemon's session knows
    /// the client too.
    #[test]
    fn pump_host_to_daemon_names_the_tools_the_way_opencode_lists_them() {
        let opencode_initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                       "clientInfo": {"name": "OpenCode", "version": "1.4.0"}}});
        let (to_host, to_daemon, _) = pump(&[
            opencode_initialize.clone(),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        ]);
        let instructions = to_host[0]["result"]["instructions"]
            .as_str()
            .expect("instructions");
        assert!(
            instructions.contains("codegraph_codegraph_explore"),
            "{instructions}"
        );
        assert!(
            !instructions.contains(" `codegraph_explore`"),
            "{instructions}"
        );
        assert!(
            instructions.contains("the tool names below begin with `codegraph_codegraph_`"),
            "{instructions}"
        );
        let plain = codegraph_mcp::schemas::visible_tool_definitions();
        let tools = to_host[1]["result"]["tools"].as_array().expect("tools");
        let names = |tools: &[Value]| -> Vec<Value> {
            tools.iter().map(|tool| tool["name"].clone()).collect()
        };
        assert_eq!(names(tools), names(plain.as_array().unwrap()));
        let search = tools
            .iter()
            .find(|tool| tool["name"] == "codegraph_search")
            .expect("search is listed");
        assert!(
            search["description"]
                .as_str()
                .unwrap()
                .contains("codegraph_codegraph_explore"),
            "{search}"
        );
        assert_eq!(to_daemon[0], opencode_initialize, "forwarded as sent");
        assert_eq!(
            to_host[0]["result"],
            codegraph_mcp::initialize_result_for(Some("2025-06-18"), Some("OpenCode")),
            "the answer the direct server gives the same request"
        );
        assert_eq!(
            to_host[1]["result"]["tools"],
            codegraph_mcp::opencode::tools_for_client(plain, Some("OpenCode"))
        );
    }

    #[test]
    fn pump_host_to_daemon_stops_when_shutdown_flagged() {
        let host_in = std::io::Cursor::new(
            "{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"ping\"}\n"
                .as_bytes()
                .to_vec(),
        );
        let mut daemon_sink = Vec::<u8>::new();
        let host_out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let shutdown = Arc::new(AtomicBool::new(true));
        let suppressed: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let ledger = Arc::new(ReplyLedger::default());

        pump_host_to_daemon(
            host_in,
            &mut daemon_sink,
            &host_out,
            &shutdown,
            &suppressed,
            &ledger,
            None,
        )
        .expect("pump exits promptly on a pre-set shutdown");
        assert!(
            daemon_sink.is_empty(),
            "no line forwarded once shutdown is set"
        );
    }

    #[test]
    fn pump_daemon_to_host_suppresses_the_recorded_initialize_reply() {
        let daemon_recv = std::io::Cursor::new(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"suppressed\":true}}\n\
             {\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"forwarded\":true}}\n\
             \n"
            .as_bytes()
            .to_vec(),
        );
        let host_out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let suppressed: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(Some(json!(1))));
        let ledger = Arc::new(ReplyLedger::default());
        ledger.record(json!(3));

        pump_daemon_to_host(daemon_recv, &host_out, &suppressed, &ledger).expect("drains to EOF");

        let to_host = String::from_utf8(host_out.lock().unwrap().clone()).unwrap();
        assert!(!to_host.contains("suppressed"), "id 1 reply is dropped");
        assert!(to_host.contains("forwarded"), "id 3 reply is delivered");
        assert!(
            ledger.wait_until_settled(Duration::from_millis(0)),
            "delivering the owed reply retires it from the ledger"
        );
    }

    /// The teardown wait must be released by the LEDGER, not by the daemon
    /// closing its end: a windows named pipe has no half-close, so the daemon
    /// never EOFs while the proxy's reader holds the pipe open. Waiting on the
    /// ledger settles on the last reply DELIVERED, which happens on every
    /// platform.
    #[test]
    fn reply_ledger_settles_on_the_last_delivered_reply_not_on_peer_close() {
        let ledger = Arc::new(ReplyLedger::default());
        ledger.record(json!(1));
        ledger.record(json!("two"));
        assert!(
            !ledger.wait_until_settled(Duration::from_millis(0)),
            "two owed replies keep the ledger unsettled"
        );

        let settler = Arc::clone(&ledger);
        let parked = thread::spawn(move || {
            let start = Instant::now();
            let settled = settler.wait_until_settled(Duration::from_secs(10));
            (settled, start.elapsed())
        });

        thread::sleep(Duration::from_millis(20));
        ledger.retire(&json!(1));
        ledger.retire(&json!("two"));

        let (settled, elapsed) = parked.join().expect("waiter thread panicked");
        assert!(settled, "the ledger settles once nothing is owed");
        assert!(
            elapsed < Duration::from_secs(5),
            "settling must wake the waiter at once, not run out the budget; \
             woke after {elapsed:?}"
        );
    }

    /// A daemon stream that ends with replies still owed can never answer them,
    /// so `abandon` settles the wait immediately instead of burning the budget.
    #[test]
    fn reply_ledger_abandon_settles_an_unanswerable_wait() {
        let ledger = Arc::new(ReplyLedger::default());
        ledger.record(json!(4));
        ledger.abandon();
        let start = Instant::now();
        assert!(ledger.wait_until_settled(Duration::from_secs(10)));
        assert!(start.elapsed() < Duration::from_millis(500));
    }

    /// Retiring an id that was never owed (a daemon reply to something the proxy
    /// did not forward, e.g. the primed `initialize`) must not underflow the
    /// ledger or falsely settle a wait that still owes another reply.
    #[test]
    fn reply_ledger_ignores_an_unrecorded_retirement() {
        let ledger = ReplyLedger::default();
        ledger.record(json!(1));
        ledger.retire(&json!(99));
        assert!(
            !ledger.wait_until_settled(Duration::from_millis(0)),
            "an unrelated retirement must not settle a ledger that still owes id 1"
        );
        ledger.retire(&json!(1));
        assert!(ledger.wait_until_settled(Duration::from_millis(0)));
    }

    /// An unsettled ledger must still give up at its budget so teardown is
    /// bounded even against a daemon that accepted the connection and stalled.
    #[test]
    fn reply_ledger_reports_an_unsettled_budget_expiry() {
        let ledger = ReplyLedger::default();
        ledger.record(json!(5));
        let start = Instant::now();
        assert!(!ledger.wait_until_settled(Duration::from_millis(40)));
        assert!(start.elapsed() >= Duration::from_millis(40));
    }

    #[test]
    fn ppid_watchdog_guard_joins_cleanly_on_wake_signal() {
        let wake = Arc::new(Shutdown::new());
        let pump_shutdown = Arc::new(AtomicBool::new(false));
        let guard = spawn_ppid_watchdog(Some(std::process::id()), Arc::clone(&wake), pump_shutdown);
        wake.signal();
        let start = Instant::now();
        drop(guard);
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "guard drop must join promptly after a wake signal"
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_proxy_falls_back_on_version_mismatch_over_a_real_socket() {
        use crate::transport::{Rendezvous, bind, connect};
        use interprocess::local_socket::traits::Listener as _;
        use std::io::Write as _;

        let dir = std::env::temp_dir().join(format!(
            "cg-proxy-mismatch-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let socket_path = dir.join("daemon.sock");
        let rendezvous = Rendezvous::from_socket_path(&socket_path);
        let listener = bind(&rendezvous).expect("bind listener");

        // Readiness sync + loop-accept: the listener is non-blocking (bind sets
        // ListenerNonblockingMode::Accept), so accept() returns WouldBlock until
        // run_proxy connects; the acceptor loops over that, and the ready signal
        // lets the main thread wait for the bound socket before run_proxy's
        // one-shot connect fires — removing the accept<->connect race that flakes
        // on a loaded CI runner (production run_proxy attaches to a live daemon).
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
        let acceptor = thread::spawn(move || {
            let _ = ready_tx.send(());
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok(mut stream) => {
                        let hello =
                            json!({ "codegraph": "0.0.0-wrong", "protocol": 1 }).to_string();
                        let _ = writeln!(stream, "{hello}");
                        let _ = stream.flush();
                        return;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => return,
                }
            }
        });
        ready_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("acceptor thread signals readiness before accept");

        let host_in = std::io::Cursor::new(Vec::<u8>::new());
        let host_out = Vec::<u8>::new();
        let outcome = run_proxy(
            &socket_path,
            "any",
            Some(std::process::id()),
            host_in,
            host_out,
        )
        .expect("proxy connects and reads the hello");
        assert_eq!(outcome, ProxyOutcome::VersionMismatch);

        let _ = acceptor.join();
        let _ = connect(&rendezvous);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A writer whose every write and flush fails with its error kind.
    struct FailingWriter(std::io::ErrorKind);

    impl Write for FailingWriter {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(self.0.into())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(self.0.into())
        }
    }

    fn failing_host(kind: std::io::ErrorKind) -> Arc<Mutex<FailingWriter>> {
        Arc::new(Mutex::new(FailingWriter(kind)))
    }

    /// Only a host whose reader is gone ends the session: another failed host
    /// write, or a failed write to the daemon, stays an ordinary error.
    #[test]
    fn a_host_whose_reader_is_gone_is_told_apart_from_other_write_failures() {
        let gone = write_host_line(&failing_host(std::io::ErrorKind::BrokenPipe), "{}");
        assert!(host_stopped_reading(&gone.unwrap_err()));
        let refused = write_host_line(&failing_host(std::io::ErrorKind::PermissionDenied), "{}");
        assert!(!host_stopped_reading(&refused.unwrap_err()));
        let daemon_gone =
            forward_to_daemon(&mut FailingWriter(std::io::ErrorKind::BrokenPipe), "{}");
        assert!(!host_stopped_reading(&daemon_gone.unwrap_err()));
    }

    /// A reply the proxy answers itself that the host can no longer read ends
    /// the session, rather than counting as a failed attach.
    #[test]
    fn pump_host_to_daemon_reports_a_host_that_stopped_reading() {
        let input = format!("{}\n", initialize(1, "2025-06-18"));
        let result = pump_host_to_daemon(
            std::io::Cursor::new(input.into_bytes()),
            Vec::<u8>::new(),
            &failing_host(std::io::ErrorKind::BrokenPipe),
            &Arc::new(AtomicBool::new(false)),
            &Arc::new(Mutex::new(None)),
            &Arc::new(ReplyLedger::default()),
            None,
        );
        assert!(result.is_err_and(|error| host_stopped_reading(&error)));
    }

    #[test]
    fn pump_daemon_to_host_reports_a_host_that_stopped_reading() {
        let daemon_recv =
            std::io::Cursor::new(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}\n".to_vec());
        let result = pump_daemon_to_host(
            daemon_recv,
            &failing_host(std::io::ErrorKind::BrokenPipe),
            &Arc::new(Mutex::new(None)),
            &Arc::new(ReplyLedger::default()),
        );
        assert!(result.is_err_and(|error| host_stopped_reading(&error)));
    }

    fn tool_call(id: i64) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": "codegraph_search", "arguments": { "query": "x" } }
        })
    }

    /// The JSON lines written to an in-memory host.
    fn host_lines(host_out: &Mutex<Vec<u8>>) -> Vec<Value> {
        String::from_utf8(host_out.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// The `-32603` answer to `id`, parsed.
    fn daemon_lost_error(id: Value) -> Value {
        serde_json::from_str(&daemon_lost_reply(&id)).unwrap()
    }

    /// An in-memory daemon end the up pump can own on its own thread while
    /// the test reads what reached it.
    #[derive(Clone, Default)]
    struct SharedSink(Arc<Mutex<Vec<u8>>>);

    impl SharedSink {
        fn ids(&self) -> Vec<Value> {
            host_lines(&self.0)
                .into_iter()
                .map(|line| line["id"].clone())
                .collect()
        }
    }

    impl Write for SharedSink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// The up pump over `input` on its own thread, writing to `host_out` and
    /// `daemon`, with `ledger`.
    fn spawn_pump(
        input: String,
        daemon: SharedSink,
        host_out: &Arc<Mutex<Vec<u8>>>,
        ledger: &Arc<ReplyLedger>,
    ) -> thread::JoinHandle<Result<()>> {
        let host_out = Arc::clone(host_out);
        let ledger = Arc::clone(ledger);
        thread::spawn(move || {
            pump_host_to_daemon(
                std::io::Cursor::new(input.into_bytes()),
                daemon,
                &host_out,
                &Arc::new(AtomicBool::new(false)),
                &Arc::new(Mutex::new(None)),
                &ledger,
                None,
            )
        })
    }

    const HELD_WITHIN: Duration = Duration::from_secs(10);

    /// A lost daemon's ending ([`answer_after_daemon_lost`]) on its own
    /// thread. The receiver gets what the host had when it returned, which in
    /// a session is the moment the process exits.
    fn spawn_ending(
        host_out: &Arc<Mutex<Vec<u8>>>,
        ledger: &Arc<ReplyLedger>,
    ) -> (
        thread::JoinHandle<()>,
        std::sync::mpsc::Receiver<Vec<Value>>,
    ) {
        let (at_return_tx, at_return) = std::sync::mpsc::channel();
        let host_out = Arc::clone(host_out);
        let ledger = Arc::clone(ledger);
        let ending = thread::spawn(move || {
            answer_after_daemon_lost(&host_out, &ledger, &AtomicBool::new(false));
            let _ = at_return_tx.send(host_lines(&host_out));
        });
        (ending, at_return)
    }

    /// Wait, at most [`HELD_WITHIN`], until a lost daemon's ending closed
    /// `ledger`.
    fn wait_until_closed(ledger: &ReplyLedger) {
        let deadline = Instant::now() + HELD_WITHIN;
        while !ledger.is_closed() {
            assert!(
                Instant::now() < deadline,
                "the ending never closed the ledger"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// A forward the daemon end refused leaves its request owed, so the
    /// session can answer it, and is told apart from a failed host write.
    #[test]
    fn pump_host_to_daemon_owes_a_request_whose_forward_failed() {
        let input = format!("{}\n", tool_call(7));
        let ledger = Arc::new(ReplyLedger::default());
        let result = pump_host_to_daemon(
            std::io::Cursor::new(input.into_bytes()),
            FailingWriter(std::io::ErrorKind::BrokenPipe),
            &Arc::new(Mutex::new(Vec::<u8>::new())),
            &Arc::new(AtomicBool::new(false)),
            &Arc::new(Mutex::new(None)),
            &ledger,
            None,
        );
        let error = result.expect_err("the forward failed");
        assert!(
            daemon_write_failed(&error) && !host_stopped_reading(&error),
            "{error:#}"
        );
        assert!(!ledger.holding(), "the pump left the line it held");
        assert_eq!(ledger.close_for_daemon_loss(), vec![json!(7)]);
    }

    /// Each request still owed gets one `-32603` once the daemon is gone; one
    /// already answered gets none, and nothing is owed twice.
    #[test]
    fn every_request_still_owed_gets_one_daemon_lost_error() {
        let ledger = ReplyLedger::default();
        ledger.record(json!(2));
        ledger.record(json!("call-3"));
        ledger.record(json!(4));
        ledger.retire(&json!(4));
        let host_out = Mutex::new(Vec::<u8>::new());
        answer_after_daemon_lost(&host_out, &ledger, &AtomicBool::new(false));
        assert_eq!(
            host_lines(&host_out),
            vec![
                daemon_lost_error(json!(2)),
                daemon_lost_error(json!("call-3"))
            ]
        );
        assert_eq!(
            host_lines(&host_out)[0],
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "error": { "code": -32603, "message": DAEMON_LOST_MESSAGE },
            })
        );
        assert!(ledger.close_for_daemon_loss().is_empty());
        assert!(ledger.wait_until_settled(Duration::ZERO));

        // A host the watchdog found gone gets no answers.
        let ledger = ReplyLedger::default();
        ledger.record(json!(5));
        let host_out = Mutex::new(Vec::<u8>::new());
        answer_after_daemon_lost(&host_out, &ledger, &AtomicBool::new(true));
        assert!(host_lines(&host_out).is_empty());
        assert!(ledger.wait_until_settled(Duration::ZERO));
    }

    /// A reply the host got before the daemon went is no longer owed.
    #[test]
    fn a_reply_delivered_before_the_daemon_went_is_not_owed() {
        let ledger = Arc::new(ReplyLedger::default());
        ledger.record(json!(2));
        ledger.record(json!(3));
        let daemon_recv =
            std::io::Cursor::new(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}\n".to_vec());
        pump_daemon_to_host(
            daemon_recv,
            &Arc::new(Mutex::new(Vec::<u8>::new())),
            &Arc::new(Mutex::new(None)),
            &ledger,
        )
        .expect("drains to EOF");
        assert_eq!(ledger.close_for_daemon_loss(), vec![json!(3)]);
    }

    /// Once a lost daemon's ending answered what was owed, the down pump
    /// delivers nothing more, so no reply follows that error.
    #[test]
    fn nothing_reaches_the_host_from_the_daemon_after_the_daemon_loss_answers() {
        let ledger = Arc::new(ReplyLedger::default());
        ledger.record(json!(2));
        let host_out = Arc::new(Mutex::new(Vec::<u8>::new()));
        answer_after_daemon_lost(&host_out, &ledger, &AtomicBool::new(false));
        let daemon_recv =
            std::io::Cursor::new(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}\n".to_vec());
        pump_daemon_to_host(daemon_recv, &host_out, &Arc::new(Mutex::new(None)), &ledger)
            .expect("stops without an error");
        assert_eq!(host_lines(&host_out), vec![daemon_lost_error(json!(2))]);
    }

    /// A request the up pump took after the ending took what was owed finds
    /// the ledger closed: the up pump answers it, once, and forwards nothing.
    #[test]
    fn a_request_read_after_the_daemon_loss_snapshot_is_answered_by_the_host_pump() {
        let ledger = Arc::new(ReplyLedger::default());
        let (arrived, release) = ledger.pause_once(PausePoint::BeforeBeginLine);
        let host_out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let daemon = SharedSink::default();
        let pump = spawn_pump(
            format!("{}\n", tool_call(5)),
            daemon.clone(),
            &host_out,
            &ledger,
        );
        arrived
            .recv_timeout(HELD_WITHIN)
            .expect("the pump took the line");
        // The ending's snapshot comes before the pump enters the line.
        answer_after_daemon_lost(&host_out, &ledger, &AtomicBool::new(false));
        assert!(host_lines(&host_out).is_empty(), "nothing was owed yet");
        drop(release);
        let result = pump.join().expect("the pump thread");
        assert!(
            result.as_ref().is_err_and(answered_for_lost_daemon),
            "{result:?}"
        );
        assert_eq!(ledger.slots(), vec![LineSlot::Closed]);
        assert_eq!(host_lines(&host_out), vec![daemon_lost_error(json!(5))]);
        assert!(daemon.ids().is_empty(), "forwarded: {:?}", daemon.ids());
        assert!(!ledger.holding());
    }

    /// The ending waits for a line the up pump holds before it exits, and
    /// gives up after `HOLD_BUDGET` on one that is never let go.
    #[test]
    fn the_daemon_loss_ending_waits_for_a_line_the_host_pump_holds() {
        let ledger = Arc::new(ReplyLedger::default());
        let (arrived, release) = ledger.pause_once(PausePoint::BeforeEndLine);
        let host_out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let daemon = SharedSink::default();
        let pump = spawn_pump(
            format!("{}\n{}\n", tool_call(3), tool_call(4)),
            daemon.clone(),
            &host_out,
            &ledger,
        );
        arrived
            .recv_timeout(HELD_WITHIN)
            .expect("the pump holds the first line");
        assert!(ledger.holding());
        let (ending, done) = spawn_ending(&host_out, &ledger);
        assert!(
            done.recv_timeout(Duration::from_millis(300)).is_err(),
            "the ending did not wait for the line the pump holds"
        );
        drop(release);
        let at_return = done
            .recv_timeout(HELD_WITHIN)
            .expect("the ending went on once the pump let the line go");
        ending.join().unwrap();
        let result = pump.join().expect("the pump thread");
        assert!(
            result.as_ref().is_err_and(answered_for_lost_daemon),
            "{result:?}"
        );
        // Request 3 was owed and the ending answered it; request 4 came after
        // the close and the pump answered it. Each got one answer, by the time
        // the ending returned: a session exits then.
        assert_eq!(
            at_return,
            vec![daemon_lost_error(json!(3)), daemon_lost_error(json!(4))],
            "what the host had when the ending returned"
        );
        assert_eq!(
            host_lines(&host_out),
            vec![daemon_lost_error(json!(3)), daemon_lost_error(json!(4))]
        );
        assert_eq!(daemon.ids(), vec![json!(3)]);
        // Request 4 was answered from the pump's buffer, as the pump found the
        // ledger closed with request 3 still held, not as a line of its own.
        assert_eq!(ledger.slots(), vec![LineSlot::Open]);
        assert!(!ledger.holding());

        // A line that is never let go holds the ending only for its budget.
        let ledger = Arc::new(ReplyLedger::default());
        let (arrived, release) = ledger.pause_once(PausePoint::BeforeEndLine);
        let host_out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let pump = spawn_pump(
            format!("{}\n", tool_call(8)),
            SharedSink::default(),
            &host_out,
            &ledger,
        );
        arrived
            .recv_timeout(HELD_WITHIN)
            .expect("the pump holds the line");
        let start = Instant::now();
        answer_after_daemon_lost(&host_out, &ledger, &AtomicBool::new(false));
        let waited = start.elapsed();
        assert!(ledger.holding(), "the line is still held");
        assert!(
            waited >= HOLD_BUDGET && waited < HOLD_BUDGET + HELD_WITHIN,
            "the ending waited {waited:?}"
        );
        assert_eq!(host_lines(&host_out), vec![daemon_lost_error(json!(8))]);
        drop(release);
        // Let go late, the pump finds the ledger closed and reads no more.
        let result = pump.join().expect("the pump thread");
        assert!(
            result.as_ref().is_err_and(answered_for_lost_daemon),
            "{result:?}"
        );
        assert_eq!(host_lines(&host_out), vec![daemon_lost_error(json!(8))]);
        assert!(!ledger.holding());
    }

    /// Complete lines the up pump already read when it finds the ledger
    /// closed are each answered, a request with one error and a notification
    /// with none; none is forwarded.
    #[test]
    fn buffered_lines_after_the_snapshot_are_each_answered() {
        let ledger = Arc::new(ReplyLedger::default());
        let (arrived, release) = ledger.pause_once(PausePoint::BeforeBeginLine);
        let host_out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let daemon = SharedSink::default();
        let notification = json!({ "jsonrpc": "2.0", "method": "notifications/cancelled" });
        let pump = spawn_pump(
            format!("{}\n{notification}\r\n{}\n", tool_call(6), tool_call(7)),
            daemon.clone(),
            &host_out,
            &ledger,
        );
        arrived
            .recv_timeout(HELD_WITHIN)
            .expect("the pump took the first line");
        answer_after_daemon_lost(&host_out, &ledger, &AtomicBool::new(false));
        drop(release);
        let result = pump.join().expect("the pump thread");
        assert!(
            result.as_ref().is_err_and(answered_for_lost_daemon),
            "{result:?}"
        );
        assert_eq!(
            host_lines(&host_out),
            vec![daemon_lost_error(json!(6)), daemon_lost_error(json!(7))]
        );
        assert!(daemon.ids().is_empty(), "forwarded: {:?}", daemon.ids());
        assert_eq!(ledger.slots(), vec![LineSlot::Closed]);
        assert!(!ledger.holding());
    }

    /// The ending closed the ledger while the up pump held request 3, which
    /// it forwarded; request 4 is already in the pump's buffer. Request 4 is
    /// answered by the time the ending returns, even with the pump held where
    /// it would take request 4 as a line of its own.
    #[test]
    fn a_line_read_behind_a_held_line_is_answered_before_the_ending_returns() {
        let ledger = Arc::new(ReplyLedger::default());
        let (arrived, release) = ledger.pause_once(PausePoint::BeforeEndLine);
        let host_out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let daemon = SharedSink::default();
        let pump = spawn_pump(
            format!("{}\n{}\n", tool_call(3), tool_call(4)),
            daemon.clone(),
            &host_out,
            &ledger,
        );
        arrived
            .recv_timeout(HELD_WITHIN)
            .expect("the pump holds request 3");
        let (_taken, let_go) = ledger.pause_once(PausePoint::BeforeBeginLine);
        let (ending, at_return) = spawn_ending(&host_out, &ledger);
        wait_until_closed(&ledger);
        drop(release);
        let at_return = at_return
            .recv_timeout(HELD_WITHIN)
            .expect("the ending returned");
        assert_eq!(
            at_return,
            vec![daemon_lost_error(json!(3)), daemon_lost_error(json!(4))],
            "what the host had when the ending returned"
        );
        drop(let_go);
        ending.join().unwrap();
        let result = pump.join().expect("the pump thread");
        assert!(
            result.as_ref().is_err_and(answered_for_lost_daemon),
            "{result:?}"
        );
        assert_eq!(host_lines(&host_out), at_return, "answered once each");
        assert_eq!(daemon.ids(), vec![json!(3)]);
        assert!(!ledger.holding());
    }

    /// The up pump forwarded request 3 and took request 4 from its buffer;
    /// the ending closes the ledger between the two. Request 4 is answered by
    /// the time the ending returns: the pump does not let go while its buffer
    /// holds a complete line.
    #[test]
    fn a_line_read_before_the_pump_let_the_last_one_go_is_answered_before_the_ending_returns() {
        let ledger = Arc::new(ReplyLedger::default());
        let (arrived, release) = ledger.pause_once(PausePoint::BeforeEndLine);
        let host_out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let daemon = SharedSink::default();
        let pump = spawn_pump(
            format!("{}\n{}\n", tool_call(3), tool_call(4)),
            daemon.clone(),
            &host_out,
            &ledger,
        );
        arrived
            .recv_timeout(HELD_WITHIN)
            .expect("the pump holds request 3");
        let (taken, let_go) = ledger.pause_once(PausePoint::BeforeBeginLine);
        drop(release);
        taken
            .recv_timeout(HELD_WITHIN)
            .expect("the pump took request 4");
        let (ending, at_return) = spawn_ending(&host_out, &ledger);
        wait_until_closed(&ledger);
        drop(let_go);
        let at_return = at_return
            .recv_timeout(HELD_WITHIN)
            .expect("the ending returned");
        assert_eq!(
            at_return,
            vec![daemon_lost_error(json!(3)), daemon_lost_error(json!(4))],
            "what the host had when the ending returned"
        );
        ending.join().unwrap();
        let result = pump.join().expect("the pump thread");
        assert!(
            result.as_ref().is_err_and(answered_for_lost_daemon),
            "{result:?}"
        );
        assert_eq!(host_lines(&host_out), at_return, "answered once each");
        assert_eq!(daemon.ids(), vec![json!(3)]);
        assert_eq!(ledger.slots(), vec![LineSlot::Open, LineSlot::Closed]);
        assert!(!ledger.holding());
    }

    /// Requests already in the up pump's buffer when a forward fails stay
    /// owed, so the ending answers them along with the failed one; a
    /// notification among them gets nothing.
    #[test]
    fn requests_read_behind_a_failed_forward_are_answered_by_the_ending() {
        let notification = json!({ "jsonrpc": "2.0", "method": "notifications/cancelled" });
        let input = format!("{}\n{notification}\n{}\n", tool_call(7), tool_call(8));
        let ledger = Arc::new(ReplyLedger::default());
        let host_out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let result = pump_host_to_daemon(
            std::io::Cursor::new(input.into_bytes()),
            FailingWriter(std::io::ErrorKind::BrokenPipe),
            &host_out,
            &Arc::new(AtomicBool::new(false)),
            &Arc::new(Mutex::new(None)),
            &ledger,
            None,
        );
        let error = result.expect_err("the forward failed");
        assert!(daemon_write_failed(&error), "{error:#}");
        assert!(!ledger.holding(), "the pump left the line it held");
        answer_after_daemon_lost(&host_out, &ledger, &AtomicBool::new(false));
        assert_eq!(
            host_lines(&host_out),
            vec![daemon_lost_error(json!(7)), daemon_lost_error(json!(8))]
        );
    }

    /// A daemon end whose first write starts a lost daemon's ending on
    /// another thread ([`spawn_ending`], its receiver sent on `ending`) and
    /// fails once that ending closed the ledger.
    struct ClosingDaemon {
        ledger: Arc<ReplyLedger>,
        host_out: Arc<Mutex<Vec<u8>>>,
        ending: Option<std::sync::mpsc::Sender<std::sync::mpsc::Receiver<Vec<Value>>>>,
    }

    impl Write for ClosingDaemon {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            if let Some(ending) = self.ending.take() {
                let (_, at_return) = spawn_ending(&self.host_out, &self.ledger);
                wait_until_closed(&self.ledger);
                let _ = ending.send(at_return);
            }
            Err(std::io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }

    /// A forward fails after the ending closed the ledger: the ending answers
    /// the failed request, and the up pump answers the requests already in
    /// its buffer before the ending returns.
    #[test]
    fn requests_read_behind_a_forward_that_failed_after_the_close_are_answered_by_the_host_pump() {
        let notification = json!({ "jsonrpc": "2.0", "method": "notifications/cancelled" });
        let input = format!("{}\n{notification}\n{}\n", tool_call(7), tool_call(8));
        let ledger = Arc::new(ReplyLedger::default());
        let host_out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let (ending_tx, ending) = std::sync::mpsc::channel();
        let daemon = ClosingDaemon {
            ledger: Arc::clone(&ledger),
            host_out: Arc::clone(&host_out),
            ending: Some(ending_tx),
        };
        let result = pump_host_to_daemon(
            std::io::Cursor::new(input.into_bytes()),
            daemon,
            &host_out,
            &Arc::new(AtomicBool::new(false)),
            &Arc::new(Mutex::new(None)),
            &ledger,
            None,
        );
        let error = result.expect_err("the forward failed");
        assert!(daemon_write_failed(&error), "{error:#}");
        let at_return = ending
            .recv_timeout(HELD_WITHIN)
            .expect("the forward started the ending")
            .recv_timeout(HELD_WITHIN)
            .expect("the ending returned");
        assert_eq!(
            at_return,
            vec![daemon_lost_error(json!(7)), daemon_lost_error(json!(8))],
            "what the host had when the ending returned"
        );
        assert_eq!(host_lines(&host_out), at_return, "answered once each");
        assert!(!ledger.holding());
    }

    /// A host reader that counts the bytes it handed out.
    struct CountedReader {
        bytes: std::io::Cursor<Vec<u8>>,
        taken: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Read for CountedReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let read = self.bytes.read(buf)?;
            self.taken.fetch_add(read, Ordering::SeqCst);
            Ok(read)
        }
    }

    /// Each complete line the session took from the host's pipe is answered
    /// once the daemon is gone, also through Windows' stdin buffer: std
    /// buffers stdin there in 12 KiB (`STDIN_BUF_SIZE`), and `main.rs` wraps
    /// it in an 8 KiB `BufReader`. One write of about 20 KB, more than either.
    #[test]
    fn every_complete_line_taken_through_a_windows_sized_stdin_buffer_is_answered() {
        let mut input = String::new();
        let mut id = 0;
        while input.len() < 20_000 {
            id += 1;
            input.push_str(&format!("{}\n", tool_call(id)));
        }
        let bytes = input.into_bytes();
        let taken = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pipe = CountedReader {
            bytes: std::io::Cursor::new(bytes.clone()),
            taken: Arc::clone(&taken),
        };
        let host_in = BufReader::new(BufReader::with_capacity(12 * 1024, pipe));
        let ledger = Arc::new(ReplyLedger::default());
        // The daemon went before the pump read anything.
        assert!(ledger.close_for_daemon_loss().is_empty());
        let host_out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let daemon = SharedSink::default();
        let result = pump_host_to_daemon(
            host_in,
            daemon.clone(),
            &host_out,
            &Arc::new(AtomicBool::new(false)),
            &Arc::new(Mutex::new(None)),
            &ledger,
            None,
        );
        assert!(
            result.as_ref().is_err_and(answered_for_lost_daemon),
            "{result:?}"
        );
        let taken_ids: Vec<Value> = bytes[..taken.load(Ordering::SeqCst)]
            .split_inclusive(|&byte| byte == b'\n')
            .filter(|line| line.ends_with(b"\n"))
            .map(|line| serde_json::from_slice::<Value>(line).unwrap()["id"].clone())
            .collect();
        let answered: Vec<Value> = host_lines(&host_out)
            .into_iter()
            .map(|line| line["id"].clone())
            .collect();
        assert!(taken_ids.len() > 1, "took {} lines", taken_ids.len());
        assert_eq!(
            answered,
            taken_ids,
            "answered {} of the {} complete lines taken from the pipe",
            answered.len(),
            taken_ids.len()
        );
        assert!(daemon.ids().is_empty(), "forwarded: {:?}", daemon.ids());
    }

    /// The host side finishing first makes a later daemon EOF the normal
    /// teardown; an ending that took the session first keeps it.
    #[test]
    fn the_session_end_is_decided_once() {
        let host_first = SessionEnd::default();
        assert!(host_first.host_done());
        assert_eq!(host_first.claim_for_daemon_loss(), EndingClaim::HostDone);
        assert!(host_first.claim_for_host_stopped_reading());
        assert_eq!(host_first.claim_for_daemon_loss(), EndingClaim::Taken);

        let daemon_first = SessionEnd::default();
        assert_eq!(daemon_first.claim_for_daemon_loss(), EndingClaim::Won);
        assert!(!daemon_first.host_done());
        assert!(!daemon_first.claim_for_host_stopped_reading());
        assert_eq!(daemon_first.claim_for_daemon_loss(), EndingClaim::Taken);
    }

    /// A failure after the session began reading the host is marked, so the
    /// caller does not serve that host again; a failed attach is not.
    #[cfg(unix)]
    #[test]
    fn an_error_after_the_session_began_forwarding_is_not_a_failed_attach() {
        use crate::transport::{Rendezvous, bind};
        use interprocess::local_socket::traits::{Listener as _, Stream as _};
        use std::io::Write as _;

        let dir = std::env::temp_dir().join(format!(
            "cg-proxy-began-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let socket_path = dir.join("daemon.sock");
        let listener = bind(&Rendezvous::from_socket_path(&socket_path)).expect("bind listener");
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
        let daemon = thread::spawn(move || {
            let _ = ready_tx.send(());
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok(mut stream) => {
                        // On macOS an accepted socket inherits the listener's
                        // O_NONBLOCK, so the read below would end at once with
                        // WouldBlock and close the connection before the proxy's
                        // client hello. Read it blocking, as on Linux.
                        stream
                            .set_nonblocking(false)
                            .expect("a blocking accepted stream");
                        let hello = json!({
                            "codegraph": env!("CARGO_PKG_VERSION"),
                            "protocol": EXPECTED_PROTOCOL,
                            "projectIdentity": "this-project",
                        });
                        let _ = writeln!(stream, "{hello}");
                        let _ = stream.flush();
                        // Read to the proxy's half-close, then close.
                        for line in BufReader::new(&mut stream).lines() {
                            if line.is_err() {
                                break;
                            }
                        }
                        return;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => return,
                }
            }
        });
        ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        // The host's writer refuses the local `initialize` answer, which is
        // not a host that stopped reading.
        let host_in =
            std::io::Cursor::new(format!("{}\n", initialize(1, "2025-06-18")).into_bytes());
        let began = run_proxy(
            &socket_path,
            "this-project",
            Some(std::process::id()),
            host_in,
            FailingWriter(std::io::ErrorKind::PermissionDenied),
        )
        .expect_err("the host write failed");
        assert!(proxy_session_failed(&began), "{began:#}");
        let _ = daemon.join();

        let missing = run_proxy(
            &dir.join("missing.sock"),
            "this-project",
            Some(std::process::id()),
            std::io::Cursor::new(Vec::<u8>::new()),
            Vec::<u8>::new(),
        )
        .expect_err("nothing listens there");
        assert!(!proxy_session_failed(&missing), "{missing:#}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
