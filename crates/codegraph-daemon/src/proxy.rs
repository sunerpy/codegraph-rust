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

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::process::{SupervisionState, current_ppid, is_process_alive, supervision_lost_reason};
use crate::session::read_daemon_hello;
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
pub fn run_proxy<R: BufRead, W: Write + Send + 'static>(
    socket_path: &Path,
    project_identity: &str,
    host_ppid: Option<u32>,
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
    let client_hello = json!({ "hostPid": host_pid }).to_string();
    forward_to_daemon(&mut send, &client_hello).context("sending client hello")?;

    // Shared shutdown flag flipped by the watchdog on host death and polled
    // per-line by the up pump. Its byte-for-byte pump semantics are unchanged.
    let shutdown = Arc::new(AtomicBool::new(false));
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
    let down = thread::spawn(move || {
        let result = pump_daemon_to_host(socket_reader, &down_out, &down_suppressed, &down_ledger);
        if result.as_ref().is_err_and(host_stopped_reading) {
            end_after_host_stopped_reading(&down_shutdown, &down_stream);
        }
        // The daemon stream ended: nothing further can ever arrive, so whatever is
        // still outstanding will never be answered. Settle the ledger so a
        // teardown parked on it wakes instead of waiting out the budget.
        down_ledger.abandon();
        result
    });

    // host -> daemon pump (this thread): answer initialize/tools-list locally,
    // forward the rest. Runs to completion on host_in EOF.
    let up_result =
        pump_host_to_daemon(host_in, send, &host_out, &shutdown, &suppressed_id, &ledger);
    if up_result.as_ref().is_err_and(host_stopped_reading) {
        end_after_host_stopped_reading(&shutdown, &stream);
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

    up_result?;
    anyhow::ensure!(
        settled,
        "daemon did not answer every forwarded request within {REPLY_DRAIN_BUDGET:?}"
    );
    Ok(ProxyOutcome::Proxied)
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
#[derive(Default)]
struct ReplyLedger {
    state: Mutex<LedgerState>,
    settled: Condvar,
}

#[derive(Default)]
struct LedgerState {
    outstanding: Vec<Value>,
    abandoned: bool,
}

impl ReplyLedger {
    fn record(&self, id: Value) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.outstanding.push(id);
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
fn pump_host_to_daemon<R, S, W>(
    host_in: R,
    mut daemon_send: S,
    host_out: &Arc<Mutex<W>>,
    shutdown: &Arc<AtomicBool>,
    suppressed_id: &Arc<Mutex<Option<Value>>>,
    ledger: &Arc<ReplyLedger>,
) -> Result<()>
where
    R: BufRead,
    S: Write,
    W: Write,
{
    // Which lifecycle the host runs: an `initialize` handshake, or the
    // 2026-07-28 one that opens with `server/discover` instead.
    let mut initialized = false;
    let mut discovered = false;
    for line in host_in.lines() {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }

        let parsed: Option<Value> = serde_json::from_str(&line).ok();
        let method = parsed
            .as_ref()
            .and_then(|v| v.get("method"))
            .and_then(Value::as_str);
        let id = parsed.as_ref().and_then(|v| v.get("id")).cloned();

        // A `tools/list` this proxy answers itself: one in the `initialize`
        // lifecycle. A request that names its protocol version in `_meta` is
        // the per-request lifecycle's, whose results only rmcp shapes.
        let local_tools_list = method == Some("tools/list")
            && initialized
            && !discovered
            && !parsed
                .as_ref()
                .is_some_and(codegraph_mcp::request_declares_protocol_version);

        match method {
            Some("initialize") => {
                initialized = true;
                // Answer locally, then forward to prime the daemon and suppress
                // its reply to this id.
                if let Some(id) = id.clone() {
                    let requested = parsed
                        .as_ref()
                        .and_then(|request| request.get("params"))
                        .and_then(|params| params.get("protocolVersion"))
                        .and_then(Value::as_str);
                    write_host_line(
                        host_out,
                        &reply(&id, codegraph_mcp::initialize_result_for(requested)),
                    )?;
                    *suppressed_id
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(id);
                }
                forward_to_daemon(&mut daemon_send, &line)?;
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
                if let Some(id) = id {
                    let tools = json!({
                        "tools": codegraph_mcp::schemas::visible_tool_definitions()
                    });
                    write_host_line(host_out, &reply(&id, tools))?;
                }
            }
            _ => {
                // Everything else (tools/call, ping, notifications, a 2026-07-28
                // `server/discover` and `tools/list`, ...) is forwarded verbatim
                // to the daemon. Only a REQUEST (one carrying an `id`) is ever
                // answered, so only that owes the host a reply; a notification
                // has no id and is deliberately not recorded.
                if method == Some("server/discover") {
                    discovered = true;
                }
                if let Some(id) = id {
                    ledger.record(id);
                }
                forward_to_daemon(&mut daemon_send, &line)?;
            }
        }
    }
    Ok(())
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

        write_host_line(host_out, &line)?;
        // Retire AFTER the host write: the teardown may proceed the instant the
        // ledger settles, so the reply must already be in the host's hands.
        if let Some(id) = delivered_id {
            ledger.retire(&id);
        }
    }
    Ok(())
}

/// Build a JSON-RPC 2.0 success response line for `id` with `result`.
fn reply(id: &Value, result: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()
}

/// Write one newline-framed line to the shared host writer and flush. A write
/// that fails because nothing reads the host's end any more is a
/// [`HostStoppedReading`] error.
fn write_host_line<W: Write>(host_out: &Arc<Mutex<W>>, line: &str) -> Result<()> {
    let mut out = host_out
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    writeln!(out, "{line}")
        .and_then(|()| out.flush())
        .map_err(|error| {
            if codegraph_mcp::output_reader_gone(&error) {
                anyhow::Error::new(HostStoppedReading(error))
            } else {
                error.into()
            }
        })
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
fn end_after_host_stopped_reading(shutdown: &AtomicBool, stream: &Shared<Stream>) -> ! {
    shutdown.store(true, Ordering::SeqCst);
    half_close_write(stream);
    tracing::info!("the MCP host stopped reading this session's output; the session ends");
    std::process::exit(0)
}

/// Forward one host line to the daemon socket with newline framing + flush.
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
}
