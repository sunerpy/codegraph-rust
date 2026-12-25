use std::collections::HashMap;
use std::io::{BufRead, BufReader, Cursor, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::debug;

use crate::control::{ControlAck, ControlFrame, encode_control_line, parse_control_frame};
use crate::transport::{AsyncStream, Shared, Stream};

/// Max milliseconds the PROXY waits for the daemon's one-line versioned hello
/// after connecting, before giving up so the caller falls back to direct
/// serving. Without this bound a stale/wedged `daemon.sock` (a crashed daemon
/// that left its socket, or a daemon that accepted the connection but is stuck
/// before writing its hello) makes the proxy's `read_line` block forever —
/// which surfaces to an MCP host such as Kiro as a 60s "connection timed out"
/// on the `initialize` handshake. On timeout the hello read returns `Err`,
/// which `spawn_or_proxy` maps to direct serving. It bounds the whole hello,
/// not each read.
pub const DAEMON_HELLO_TIMEOUT_MS: u64 = 2000;

/// Hard cap on the OPTIONAL client-hello line length (mirrors colby
/// `MAX_HELLO_LINE_BYTES`). A first line longer than this is treated as "not a
/// hello" — its bytes are still handed intact to the JSON-RPC layer, never
/// dropped.
pub const MAX_HELLO_LINE_BYTES: usize = 4096;

/// The OPTIONAL hello a client (the proxy) MAY send back AFTER reading the
/// daemon hello and BEFORE any JSON-RPC: it announces the host process pid so
/// the daemon can reap the session if that pid dies (colby `DaemonClientHello`),
/// and, optionally, the folder the session started in.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonClientHello {
    pub host_pid: u32,
    /// The folder the proxied session started in, which its default project
    /// was resolved from, so answers to calls without `projectPath` can say
    /// when the index belongs to another git worktree. Only an absolute path
    /// given as a string is one; anything else is no start path, and the line
    /// is still a hello. An older proxy does not send it.
    #[serde(default, deserialize_with = "start_path_or_none")]
    pub start_path: Option<PathBuf>,
    /// The session was started with `--path`: the daemon answers a
    /// `projectPath` only when it names this project
    /// (`codegraph_mcp::pin_refusal`). An older proxy does not send it, and an
    /// older daemon ignores it.
    #[serde(default)]
    pub pinned: bool,
}

fn start_path_or_none<'de, D>(deserializer: D) -> Result<Option<PathBuf>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute()))
}

/// Try to parse one already-read line as a [`DaemonClientHello`], returning the
/// announced host pid. A line that is too long, is not JSON, or lacks `hostPid`
/// is NOT a hello (`None`) — the caller must then treat the line as the first
/// JSON-RPC frame and never drop it.
pub fn parse_client_hello_line(line: &str) -> Option<u32> {
    parse_client_hello(line).map(|hello| hello.host_pid)
}

/// [`parse_client_hello_line`], with the whole hello.
pub fn parse_client_hello(line: &str) -> Option<DaemonClientHello> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_HELLO_LINE_BYTES {
        return None;
    }
    serde_json::from_str::<DaemonClientHello>(trimmed).ok()
}

/// A session's force-close handle. Dropping the [`SessionGuard`] removes the
/// session from the registry; the sweep and the drain additionally call
/// [`SessionRegistry::shutdown_session`] to force the session task (blocked in
/// the rmcp session serve loop) to EOF by shutting its socket down.
#[derive(Clone)]
struct SessionEntry {
    pid: Option<u32>,
    /// A weak handle to the session's socket, so the entry never keeps it open.
    /// Once the session drops its stream the handle no longer upgrades, and a
    /// later shutdown touches nothing, whichever connection now holds the
    /// socket's old descriptor number.
    #[cfg(unix)]
    socket: Option<std::sync::Weak<AsyncStream>>,
}

/// Tracks live client sessions (each with an OPTIONAL host pid + a shutdown
/// handle) plus a shared last-active instant bumped on BOTH connect and
/// disconnect, so the accept loop can measure idle time AND reap dead peers.
#[derive(Clone)]
pub struct SessionRegistry {
    sessions: Arc<Mutex<HashMap<u64, SessionEntry>>>,
    next_id: Arc<AtomicU64>,
    last_active: Arc<Mutex<Instant>>,
    /// Cross-platform "stop serving" signal for EVERY data session. A `watch`
    /// channel (not a raw-fd shutdown, which exists only on Unix) is what lets the
    /// control-frame drain actively close long-lived rmcp sessions on Windows too;
    /// its retained value also refuses a session that connects after the signal.
    closing: Arc<tokio::sync::watch::Sender<bool>>,
}

impl std::fmt::Debug for SessionRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionRegistry")
            .field("active", &self.active_count())
            .finish_non_exhaustive()
    }
}

impl Default for SessionRegistry {
    fn default() -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            next_id: Arc::new(AtomicU64::new(1)),
            last_active: Arc::new(Mutex::new(Instant::now())),
            closing: Arc::new(tokio::sync::watch::channel(false).0),
        }
    }
}

impl SessionRegistry {
    pub fn active_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Milliseconds since the last connect-or-disconnect edge.
    pub fn millis_since_active(&self) -> u128 {
        let last = bump_or_read(&self.last_active, false);
        last.elapsed().as_millis()
    }

    pub(crate) fn start_session(&self) -> SessionGuard {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                id,
                SessionEntry {
                    pid: None,
                    #[cfg(unix)]
                    socket: None,
                },
            );
        bump_or_read(&self.last_active, true);
        SessionGuard {
            id,
            sessions: Arc::clone(&self.sessions),
            last_active: Arc::clone(&self.last_active),
        }
    }

    /// Record the OPTIONAL host pid parsed from a session's client-hello.
    pub(crate) fn set_pid(&self, session_id: u64, pid: u32) {
        if let Some(entry) = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(&session_id)
        {
            entry.pid = Some(pid);
        }
    }

    /// Record a weak handle to a session's socket so the sweep and the drain can
    /// force EOF by shutting it down (unix only).
    #[cfg(unix)]
    pub(crate) fn record_socket(&self, session_id: u64, socket: &Shared<AsyncStream>) {
        if let Some(entry) = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(&session_id)
        {
            entry.socket = Some(socket.downgrade());
        }
    }

    /// Return the ids of sessions whose host pid is KNOWN and NOT alive,
    /// per `is_alive`. Sessions with no announced pid are never returned (never
    /// swept), and neither are sessions that announced host pid 0: 0 names no
    /// host, the same rule as `supervision_lost_reason`. A proxy whose parent
    /// pid reads 0 sends it (every Windows proxy, and a unix proxy started from
    /// outside its pid namespace, as by `docker exec`); probed, it reads as dead.
    pub(crate) fn dead_session_ids(&self, is_alive: impl Fn(u32) -> bool) -> Vec<u64> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter_map(|(id, entry)| match entry.pid {
                Some(pid) if pid != 0 && !is_alive(pid) => Some(*id),
                _ => None,
            })
            .collect()
    }

    /// Whether ANY connected session's host pid is KNOWN and provably alive per
    /// `is_alive`. A session with no announced pid, or one that announced host
    /// pid 0, is a class the sweep cannot verify (it could be a phantom client
    /// whose socket-close was never delivered), so it never counts as provably
    /// alive. Backs the #1200 inactivity-backstop
    /// gate: the daemon must keep running while at least one client is provably
    /// alive, no matter how long that client has been quiet.
    pub(crate) fn has_provably_alive_client(&self, is_alive: impl Fn(u32) -> bool) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .any(|entry| matches!(entry.pid, Some(pid) if is_alive(pid)))
    }

    /// Signal every data session — current and future — to stop serving. Each
    /// session races its serve loop against this signal, so its transport is
    /// dropped and its socket closed on every platform. Idempotent.
    pub(crate) fn close_all_sessions(&self) {
        // `send_replace`, not `send`: `send` FAILS (and stores nothing) when no
        // receiver exists yet, which would let a session accepted after the signal
        // start serving. `send_replace` always updates the retained value.
        self.closing.send_replace(true);
        #[cfg(unix)]
        {
            // Additionally shut down every recorded socket that is still open: a
            // session blocked in a read that has not yet reached an await point
            // observes the close immediately rather than at its next poll.
            let ids = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .keys()
                .copied()
                .collect::<Vec<_>>();
            for id in ids {
                self.shutdown_session(id);
            }
        }
    }

    /// Whether [`close_all_sessions`](Self::close_all_sessions) has fired.
    pub(crate) fn is_closing(&self) -> bool {
        *self.closing.borrow()
    }

    fn closing_signal(&self) -> tokio::sync::watch::Receiver<bool> {
        self.closing.subscribe()
    }

    /// Force a session's reader to EOF by shutting down both directions of its
    /// socket. The session task, blocked in the rmcp serve loop, then sees EOF,
    /// returns, and drops its [`SessionGuard`] (which removes the entry + bumps
    /// last-active). No-op when no socket was recorded, when the session has
    /// already dropped its stream, or on non-unix.
    pub(crate) fn shutdown_session(&self, session_id: u64) {
        #[cfg(unix)]
        {
            let socket = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&session_id)
                .and_then(|entry| entry.socket.clone());
            // A session that dropped its stream no longer upgrades, so nothing is
            // touched even if its old descriptor number now names another
            // connection. While `stream` is held the socket cannot close, so the
            // shutdown reaches only this session's socket.
            if let Some(stream) = socket.and_then(|weak| weak.upgrade()) {
                let _ = crate::transport::shutdown_both(&stream);
            }
        }
        #[cfg(not(unix))]
        {
            let _ = session_id;
        }
    }
}

/// Bump the shared instant to now (when `bump`) or just read it. A poisoned
/// lock is recovered in place — the only datum behind it is one `Instant`.
fn bump_or_read(slot: &Mutex<Instant>, bump: bool) -> Instant {
    let mut guard = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if bump {
        *guard = Instant::now();
    }
    *guard
}

pub(crate) struct SessionGuard {
    id: u64,
    sessions: Arc<Mutex<HashMap<u64, SessionEntry>>>,
    last_active: Arc<Mutex<Instant>>,
}

impl SessionGuard {
    pub(crate) fn session_id(&self) -> u64 {
        self.id
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.id);
        // Bump on disconnect so the linger window starts at the LAST client leaving.
        bump_or_read(&self.last_active, true);
    }
}

/// One accepted control-frame shutdown, handed from a session task to the accept
/// loop. `ack` is signalled by the accept loop AFTER it has stopped accepting,
/// cancelled its watcher lease loops, drained, and removed its own rendezvous;
/// the session then writes the wire ACK and reports completion through `done` so
/// the loop never tears its runtime down mid-write.
pub(crate) struct ShutdownRequest {
    /// Carries the DRAIN RESULT, not merely a wake: `false` means the bounded
    /// drain did not complete, and the session must then answer with an UNDRAINED
    /// ack so `uninit --force` fails closed instead of deleting children behind a
    /// daemon that still holds work.
    pub(crate) ack: tokio::sync::oneshot::Sender<bool>,
    pub(crate) done: tokio::sync::oneshot::Receiver<()>,
}

/// The session-side capability for the control channel: the FULL project identity
/// a frame must name, plus the sender the accept loop listens on.
#[derive(Clone)]
pub(crate) struct ControlHandle {
    identity: Arc<str>,
    tx: tokio::sync::mpsc::UnboundedSender<ShutdownRequest>,
}

impl ControlHandle {
    pub(crate) fn new(
        identity: &str,
        tx: tokio::sync::mpsc::UnboundedSender<ShutdownRequest>,
    ) -> Self {
        Self {
            identity: Arc::from(identity),
            tx,
        }
    }

    fn authorizes(&self, frame: &ControlFrame) -> bool {
        frame.authorizes_shutdown_of(&self.identity)
    }
}

/// The version this daemon announces in its hello: its own build's. A
/// `test-hooks` build may announce `CODEGRAPH_TEST_DAEMON_HELLO_VERSION`
/// instead, so a test can stand up a daemon that claims to be an older or a
/// newer release.
fn hello_version() -> String {
    #[cfg(feature = "test-hooks")]
    if let Ok(version) = std::env::var("CODEGRAPH_TEST_DAEMON_HELLO_VERSION") {
        return version;
    }
    env!("CARGO_PKG_VERSION").to_string()
}

/// Whether a `test-hooks` build was asked (`CODEGRAPH_TEST_DAEMON_IGNORE_CONTROL`)
/// to close every control frame's connection without an answer, the way a
/// wedged or pre-control-protocol daemon fails to drain. Always false in a
/// normal build.
fn ignores_control_frames() -> bool {
    #[cfg(feature = "test-hooks")]
    if std::env::var_os("CODEGRAPH_TEST_DAEMON_IGNORE_CONTROL").is_some() {
        return true;
    }
    false
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonHello<'a> {
    pub codegraph: &'a str,
    pub pid: u32,
    pub socket_path: String,
    pub protocol: u8,
    /// The full physical identity of the project this daemon serves
    /// (`IndexPaths::project_identity`). A client attaches only when it equals
    /// the identity it computes for its own project.
    pub project_identity: &'a str,
}

/// Serve one async session over the daemon's tokio local-socket `stream`
/// through the rmcp handler: daemon hello on accept, optional client-hello pid
/// parse recorded BEFORE serving, force-close reap via a recorded weak handle to
/// the socket (unix), and no lost/duplicated bytes at the hello seam.
///
/// The reader and the writer are two clones of one [`Shared`] stream (the
/// replacement for interprocess's deprecated split). On unix the registry keeps
/// a weak handle to it for the pid-sweep and drain force-close; the
/// (hello-consumed) reader is re-chained via [`tokio::io::AsyncReadExt::chain`]
/// and joined with the writer into one async transport handed to the standard
/// rmcp serve. On non-unix no handle is recorded (no `SHUT_RDWR`), so the
/// half-dead-peer force-close reap is unix-only; ordinary disconnects still reap
/// via async EOF everywhere.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn serve_session_async(
    stream: AsyncStream,
    project_root: PathBuf,
    project_identity: Arc<str>,
    socket_path: String,
    registry: SessionRegistry,
    run_mcp: bool,
    project_services: Option<codegraph_mcp::ProjectServiceBroker>,
    control: Option<ControlHandle>,
) -> Result<()> {
    let guard = registry.start_session();
    let session_id = guard.session_id();

    let stream = Shared::new(stream);
    #[cfg(unix)]
    registry.record_socket(session_id, &stream);
    let mut send = stream.clone();
    let recv = stream;

    let version = hello_version();
    let hello = DaemonHello {
        codegraph: &version,
        pid: std::process::id(),
        socket_path,
        protocol: 1,
        project_identity: &project_identity,
    };
    let hello_line = format!("{}\n", serde_json::to_string(&hello)?);
    send.write_all(hello_line.as_bytes()).await?;
    send.flush().await?;

    if !run_mcp && control.is_none() {
        return Ok(());
    }

    // The first-line read parks until the peer speaks, so it must observe the
    // registry's closing signal too — otherwise a connected-but-silent client would
    // keep the session count nonzero for the whole drain budget on platforms with
    // no raw-fd half-close.
    if registry.is_closing() {
        return Ok(());
    }
    let mut closing = registry.closing_signal();
    // Mark the current value seen so `changed()` awaits the NEXT edge.
    let _ = closing.borrow_and_update();
    let (first, recv) = tokio::select! {
        read = read_first_line_bounded_async(recv, MAX_HELLO_LINE_BYTES + 1) => read,
        _ = closing.changed() => {
            debug!("daemon session closed by shutdown drain before its first frame");
            return Ok(());
        }
    };
    let line = String::from_utf8_lossy(&first);

    // A CONTROL frame never reaches the request executor, so it never takes a
    // data-request shared index lease — that is what lets it be answered while
    // `uninit --force` holds the namespace's exclusive lease.
    if let Some(frame) = parse_control_frame(&line) {
        drop(guard);
        if ignores_control_frames() {
            debug!("test hook: closing a control frame's connection unanswered");
            return Ok(());
        }
        return serve_control_frame(send, &frame, control.as_ref()).await;
    }
    if !run_mcp {
        return Ok(());
    }
    let hello = parse_client_hello(&line);
    let pid = hello.as_ref().map(|hello| hello.host_pid);
    if let Some(pid) = pid {
        registry.set_pid(session_id, pid);
    }
    let pinned = hello.as_ref().is_some_and(|hello| hello.pinned);
    let start_path = hello.and_then(|hello| hello.start_path);

    // Re-chain: when the first line was a hello it is fully consumed (empty
    // put-back); otherwise the first frame's bytes are prepended intact so no
    // byte is lost or duplicated at the seam.
    let put_back: Vec<u8> = if pid.is_some() { Vec::new() } else { first };
    let chained = AsyncReadExt::chain(Cursor::new(put_back), recv);
    let transport = tokio::io::join(chained, send);
    // Race the session against the registry's closing signal so a shutdown
    // control frame ACTIVELY ends this session (dropping the transport closes the
    // socket) instead of waiting for the client to disconnect.
    tokio::select! {
        served = codegraph_mcp::rmcp_session::serve_daemon_session_rmcp_async(
            transport,
            project_root,
            project_services,
            start_path,
            pinned,
        ) => {
            served?;
        }
        _ = closing.changed() => {
            debug!("daemon session closed by shutdown drain");
        }
    }
    Ok(())
}

/// Answer one control frame on its own connection.
///
/// An unauthorized frame (foreign protocol version, unknown action, or another
/// project's identity) is refused with an undrained ACK and changes nothing. An
/// authorized frame hands the request to the accept loop, waits for the loop's
/// post-drain signal, writes the ACK, and reports completion.
async fn serve_control_frame(
    mut send: Shared<AsyncStream>,
    frame: &ControlFrame,
    control: Option<&ControlHandle>,
) -> Result<()> {
    let Some(control) = control.filter(|control| control.authorizes(frame)) else {
        send.write_all(refusal_line(frame).as_bytes()).await?;
        send.flush().await?;
        return Ok(());
    };

    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    if control
        .tx
        .send(ShutdownRequest {
            ack: ack_tx,
            done: done_rx,
        })
        .is_err()
    {
        anyhow::bail!("daemon accept loop is gone; shutdown control frame cannot be served");
    }
    let drained = ack_rx
        .await
        .map_err(|_| anyhow::anyhow!("daemon drain ended without acknowledging shutdown"))?;
    // An incomplete drain answers with `drained: false`, which the caller treats as
    // unresponsive and therefore fail-closed. A success ack is emitted ONLY when
    // every session and lease loop actually finished.
    send.write_all(shutdown_reply_line(drained).as_bytes())
        .await?;
    send.flush().await?;
    let _ = done_tx.send(());
    Ok(())
}

/// The wire reply for a completed (`true`) or INCOMPLETE (`false`) drain.
fn shutdown_reply_line(drained: bool) -> String {
    encode_control_line(&ControlAck::for_drain(drained))
}

/// The wire reply for an UNAUTHORIZED control frame: never drained, and the
/// frame's own action is echoed so the caller can see what was refused. Nothing
/// is mutated and no shutdown is scheduled.
fn refusal_line(frame: &ControlFrame) -> String {
    encode_control_line(&ControlAck {
        codegraph_control: crate::control::CONTROL_PROTOCOL,
        action: frame.action.clone(),
        drained: false,
    })
}

/// Async analog of [`read_first_line_bounded`]: read from `recv` up to and
/// including the first `\n`, or `max` bytes, whichever comes first. Returns the
/// raw bytes read plus the (unconsumed) reader so the caller can chain the
/// put-back bytes in front of it. One-byte reads consume EXACTLY the first line.
async fn read_first_line_bounded_async(
    mut recv: Shared<AsyncStream>,
    max: usize,
) -> (Vec<u8>, Shared<AsyncStream>) {
    let mut buf = Vec::with_capacity(64);
    let mut byte = [0u8; 1];
    while buf.len() < max {
        match recv.read(&mut byte).await {
            Ok(0) => break,
            Ok(_) => {
                buf.push(byte[0]);
                if byte[0] == b'\n' {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    (buf, recv)
}

/// The session reader/writer bounds. The rmcp path (`serve_session_rmcp`) moves
/// the halves into a tokio runtime, so it needs `Send + Unpin + 'static`. A
/// blanket impl keeps these as zero-cost aliases over the real traits.
pub trait SessionReader: BufRead + Send + Unpin + 'static {}
impl<T: BufRead + Send + Unpin + 'static> SessionReader for T {}
pub trait SessionWriter: Write + Send + Unpin + 'static {}
impl<T: Write + Send + Unpin + 'static> SessionWriter for T {}

/// Buffer-safe generic recv seam (the T9 GENERIC SEAM): read the OPTIONAL
/// client-hello line from `reader`, surface the parsed host pid via
/// `on_client_pid` BEFORE blocking, then hand the SAME logical stream to
/// `serve_session_rmcp(reader, writer, ...)`. Also returns the parsed host pid (`Some`)
/// when the first line was a [`DaemonClientHello`], else `None`.
///
/// `on_client_pid` is invoked exactly once, immediately after the hello phase
/// and BEFORE the (blocking) rmcp serve loop, so a long-lived daemon can record
/// the pid in time for its dead-client sweep. Tests that only care about the
/// return value pass a no-op.
///
/// BUFFER SAFETY: there is exactly ONE reader. We read the first line's bytes
/// once. If they parse as a client-hello we consume them and continue with the
/// remaining `reader`. If they do NOT (a normal client whose first line is its
/// first JSON-RPC frame, OR a timed-out/partial read), we PREPEND the bytes we
/// already read back in front of `reader` via `Cursor::chain`, so the session
/// sees the complete, in-order stream and no byte is ever lost.
pub fn run_session_recv<R: SessionReader, W: SessionWriter>(
    reader: R,
    writer: W,
    project_root: PathBuf,
    run_mcp: bool,
) -> Result<Option<u32>> {
    run_session_recv_with(reader, writer, project_root, run_mcp, |_| {})
}

/// [`run_session_recv`] plus an `on_client_pid` hook fired right after the hello
/// phase and before the blocking run. See [`run_session_recv`] for the buffer
/// safety contract.
pub fn run_session_recv_with<R, W, F>(
    mut reader: R,
    writer: W,
    project_root: PathBuf,
    run_mcp: bool,
    on_client_pid: F,
) -> Result<Option<u32>>
where
    R: SessionReader,
    W: SessionWriter,
    F: FnOnce(Option<u32>),
{
    if !run_mcp {
        on_client_pid(None);
        return Ok(None);
    }

    // Read the first line's bytes ONCE, bounded by MAX_HELLO_LINE_BYTES + 1 (the
    // trailing newline). A timeout/partial read leaves whatever arrived in
    // `first`, which is then prepended intact below.
    let first = read_first_line_bounded(&mut reader, MAX_HELLO_LINE_BYTES + 1);

    let line = String::from_utf8_lossy(&first);
    if let Some(pid) = parse_client_hello_line(&line) {
        // It WAS a client-hello: surface the pid BEFORE blocking, then consume
        // it and serve the rest from the same reader (no bytes to prepend — the
        // hello line is fully consumed).
        on_client_pid(Some(pid));
        serve_stream(reader, writer, project_root)?;
        return Ok(Some(pid));
    }

    // NOT a hello: `first` is the first JSON-RPC frame (or partial bytes). We
    // must not lose it — prepend it in front of the remaining reader so the
    // session sees one continuous, in-order stream.
    on_client_pid(None);
    let chained = BufReader::new(std::io::Read::chain(Cursor::new(first), reader));
    serve_stream(chained, writer, project_root)?;
    Ok(None)
}

/// Serve one session's (hello-consumed) stream to EOF through the rmcp
/// [`CodeGraphHandler`] (the sole MCP transport). Blocks until the reader hits
/// EOF (socket half/full-close), so the session thread returns and its
/// [`SessionGuard`] drops — preserving the dead-client reap contract.
fn serve_stream<R, W>(reader: R, writer: W, project_root: PathBuf) -> Result<()>
where
    R: SessionReader,
    W: SessionWriter,
{
    codegraph_mcp::rmcp_session::serve_session_rmcp(reader, writer, project_root)
}

/// Read bytes from `reader` up to and including the first `\n`, or until `max`
/// bytes have been read, whichever comes first. Returns the raw bytes read
/// (which may be empty on immediate EOF/timeout, or a partial line on a bounded
/// stop). Uses one-byte reads so it consumes EXACTLY the first line and not a
/// byte more — the rest stays buffered in `reader` for the JSON-RPC layer.
fn read_first_line_bounded<R: BufRead>(reader: &mut R, max: usize) -> Vec<u8> {
    let mut buf = Vec::with_capacity(64);
    let mut byte = [0u8; 1];
    while buf.len() < max {
        match reader.read(&mut byte) {
            Ok(0) => break, // EOF
            Ok(_) => {
                buf.push(byte[0]);
                if byte[0] == b'\n' {
                    break;
                }
            }
            // Timeout (WouldBlock/TimedOut) or any read error: stop and hand
            // back whatever we have. Nothing is lost — partial bytes are
            // prepended by the caller.
            Err(_) => break,
        }
    }
    buf
}

/// Read the daemon's one-line hello from a freshly connected `stream` and
/// parse it as JSON.
///
/// The read is bounded twice. It takes at most [`MAX_HELLO_LINE_BYTES`] plus
/// the newline, and it ends [`DAEMON_HELLO_TIMEOUT_MS`] after it starts, however
/// the bytes trickle in: a peer that sends one byte at a time without a newline
/// cannot keep it going. Bytes are read one at a time, so nothing after the
/// newline is taken off the stream.
///
/// On Unix each read waits first, in poll(2), for at most what is left of the
/// deadline, and reads only once the socket has a byte or its end to give. A
/// receive timeout would have to be set again before each read, and macOS
/// refuses to set a socket option (EINVAL) once the peer has closed, though
/// the hello it wrote is still there to read. A Windows pipe has no receive
/// timeout, so a worker reads from a clone of the handle while this thread
/// waits on a channel until the deadline; a peer that never answers strands
/// that worker until the pipe closes, and never this thread.
pub fn read_daemon_hello(stream: &mut Stream) -> Result<serde_json::Value> {
    read_daemon_hello_until(
        stream,
        Instant::now() + std::time::Duration::from_millis(DAEMON_HELLO_TIMEOUT_MS),
    )
}

/// [`read_daemon_hello`], given up at `deadline` instead.
pub(crate) fn read_daemon_hello_until(
    stream: &mut Stream,
    deadline: Instant,
) -> Result<serde_json::Value> {
    let line = read_hello_line(stream, deadline)?;
    let line = std::str::from_utf8(&line).context("the daemon hello is not UTF-8")?;
    Ok(serde_json::from_str(line.trim())?)
}

#[cfg(unix)]
fn read_hello_line(stream: &Stream, deadline: Instant) -> Result<Vec<u8>> {
    // The only variant on Unix, so a new one fails to compile here.
    let Stream::UdSocket(socket) = stream;
    read_bounded_hello_line(&mut &*stream, || wait_readable(socket, deadline))
}

/// Wait until `socket` has a byte, or its end, to read, or until `deadline`.
/// A socket that has neither by then is `TimedOut`; an interrupted wait is
/// `Interrupted`, which the reader retries with what is left.
#[cfg(unix)]
fn wait_readable(socket: &impl std::os::fd::AsFd, deadline: Instant) -> std::io::Result<()> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};

    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(std::io::ErrorKind::TimedOut.into());
    }
    let timeout = Timespec::try_from(left)
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let mut fds = [PollFd::new(socket, PollFlags::IN)];
    match poll(&mut fds, Some(&timeout)) {
        Ok(0) => Err(std::io::ErrorKind::TimedOut.into()),
        Ok(_) => Ok(()),
        Err(rustix::io::Errno::INTR) => Err(std::io::ErrorKind::Interrupted.into()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(windows)]
fn read_hello_line(stream: &Stream, deadline: Instant) -> Result<Vec<u8>> {
    use interprocess::TryClone as _;

    let clone = stream
        .try_clone()
        .context("cloning the daemon connection to read its hello")?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("codegraph-daemon-hello".to_string())
        .spawn(move || {
            let _ = tx.send(read_bounded_hello_line(&mut &clone, || Ok(())));
        })
        .context("starting the daemon hello reader")?;
    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(result) => result,
        Err(_) => bail!("no daemon hello within {DAEMON_HELLO_TIMEOUT_MS} ms"),
    }
}

/// Read one line, one byte at a time, and return it without its `\n` (which
/// is consumed). `before_read` runs ahead of each read; an error from it ends
/// the read. Refuses a line of more than [`MAX_HELLO_LINE_BYTES`] plus the
/// newline, and a peer that closes before the newline.
fn read_bounded_hello_line<R: std::io::Read>(
    reader: &mut R,
    mut before_read: impl FnMut() -> std::io::Result<()>,
) -> Result<Vec<u8>> {
    let mut line = Vec::with_capacity(256);
    let mut byte = [0_u8; 1];
    while line.len() <= MAX_HELLO_LINE_BYTES {
        let read = before_read().and_then(|()| reader.read(&mut byte));
        match read {
            Ok(0) => bail!("the daemon closed the connection before its hello ended"),
            Ok(_) if byte[0] == b'\n' => return Ok(line),
            Ok(_) => line.push(byte[0]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
            {
                bail!("no daemon hello within {DAEMON_HELLO_TIMEOUT_MS} ms")
            }
            Err(error) => return Err(anyhow::Error::new(error).context("reading the daemon hello")),
        }
    }
    bail!("the daemon hello is longer than {MAX_HELLO_LINE_BYTES} bytes")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_client_hello_line_extracts_host_pid_from_valid_json() {
        assert_eq!(parse_client_hello_line("{\"hostPid\":4242}"), Some(4242));
        assert_eq!(parse_client_hello_line("  {\"hostPid\": 7}  \n"), Some(7));
    }

    #[test]
    fn parse_client_hello_line_rejects_non_hello_lines() {
        assert_eq!(parse_client_hello_line(""), None);
        assert_eq!(parse_client_hello_line("   "), None);
        assert_eq!(parse_client_hello_line("not json"), None);
        assert_eq!(
            parse_client_hello_line("{\"jsonrpc\":\"2.0\",\"id\":1}"),
            None
        );
        let too_long = format!(
            "{{\"hostPid\":1,\"pad\":\"{}\"}}",
            "x".repeat(MAX_HELLO_LINE_BYTES)
        );
        assert_eq!(parse_client_hello_line(&too_long), None);
    }

    /// A hello that also says where the session started announces its host
    /// pid as one without it does, whatever the extra field holds.
    #[test]
    fn a_hello_naming_where_the_session_started_still_announces_its_host() {
        assert_eq!(
            parse_client_hello_line("{\"hostPid\":7,\"startPath\":\"/work/app/wt\"}"),
            Some(7)
        );
        assert_eq!(
            parse_client_hello_line("{\"startPath\":\"/work/app\",\"hostPid\":8}"),
            Some(8)
        );
        for odd in ["5", "null", "[\"/w\"]", "{\"a\":1}"] {
            assert_eq!(
                parse_client_hello_line(&format!("{{\"hostPid\":9,\"startPath\":{odd}}}")),
                Some(9),
                "startPath {odd}"
            );
        }
    }

    /// The start path a hello carries: only an absolute path given as a
    /// string; the host pid is read either way.
    #[test]
    fn a_hello_carries_the_absolute_folder_the_session_started_in() {
        let start = std::env::temp_dir().join("cg-hello-start");
        let line = serde_json::json!({ "hostPid": 7, "startPath": start }).to_string();
        let hello = parse_client_hello(&line).unwrap();
        assert_eq!(hello.host_pid, 7);
        assert_eq!(hello.start_path, Some(start));
        for odd in ["\"relative/wt\"", "\"\"", "5", "null", "[\"/w\"]"] {
            let hello =
                parse_client_hello(&format!("{{\"hostPid\":9,\"startPath\":{odd}}}")).unwrap();
            assert_eq!(hello.host_pid, 9, "startPath {odd}");
            assert_eq!(hello.start_path, None, "startPath {odd}");
        }
        assert_eq!(
            parse_client_hello("{\"hostPid\":3}").unwrap().start_path,
            None
        );
    }

    /// A daemon built before the proxy said where the session started (the
    /// client hello as v0.57.0 declares it) reads the new hello as a hello.
    #[test]
    fn an_older_daemon_reads_a_hello_naming_where_the_session_started() {
        #[derive(Debug, Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct OlderClientHello {
            host_pid: u32,
        }
        let line = "{\"hostPid\":4242,\"startPath\":\"/work/app/wt\"}";
        let hello: OlderClientHello = serde_json::from_str(line).unwrap();
        assert_eq!(hello.host_pid, 4242);
    }

    #[test]
    fn run_session_recv_with_run_mcp_false_fires_none_pid_and_returns_none() {
        let reader = std::io::Cursor::new(Vec::<u8>::new());
        let writer = Vec::<u8>::new();
        let mut fired: Option<Option<u32>> = None;
        let result =
            run_session_recv_with(reader, writer, PathBuf::from("/tmp/unused"), false, |pid| {
                fired = Some(pid)
            })
            .expect("run_mcp=false short-circuits without serving");
        assert_eq!(result, None);
        assert_eq!(fired, Some(None));
    }

    #[test]
    fn session_registry_tracks_active_count_and_pid_and_dead_ids() {
        let registry = SessionRegistry::default();
        assert_eq!(registry.active_count(), 0);

        let guard = registry.start_session();
        let id = guard.session_id();
        assert_eq!(registry.active_count(), 1);

        registry.set_pid(id, 1234);
        let dead = registry.dead_session_ids(|pid| pid != 1234);
        assert_eq!(dead, vec![id]);
        let alive = registry.dead_session_ids(|_| true);
        assert!(alive.is_empty());

        drop(guard);
        assert_eq!(registry.active_count(), 0);
    }

    #[test]
    fn has_provably_alive_client_only_counts_known_live_pids() {
        let registry = SessionRegistry::default();
        // No sessions: nothing is provably alive.
        assert!(!registry.has_provably_alive_client(|_| true));

        // A session with NO announced pid is never provably alive (the phantom
        // class the sweep cannot verify) — even under an all-alive probe.
        let no_pid = registry.start_session();
        assert!(!registry.has_provably_alive_client(|_| true));

        // A session whose pid the probe reports dead is not provably alive.
        let dead = registry.start_session();
        registry.set_pid(dead.session_id(), 4242);
        assert!(!registry.has_provably_alive_client(|pid| pid != 4242));

        // A session whose pid the probe reports alive IS provably alive.
        let alive = registry.start_session();
        registry.set_pid(alive.session_id(), 1234);
        assert!(registry.has_provably_alive_client(|pid| pid == 1234));

        drop((no_pid, dead, alive));
    }

    #[test]
    fn a_host_pid_of_zero_is_never_swept() {
        // A proxy whose parent pid reads 0 (every Windows proxy, and a unix
        // proxy started from outside its pid namespace) announces `hostPid: 0`.
        // 0 names no host, so the sweep must never take it for one that died.
        let registry = SessionRegistry::default();
        let session = registry.start_session();
        let id = session.session_id();
        registry.set_pid(id, 0);
        assert_eq!(
            registry.dead_session_ids(|_| false),
            Vec::<u64>::new(),
            "the sweep took host pid 0 for a host that exited"
        );
        // Nor does it prove a live client: the real probe finds no process 0.
        assert!(!registry.has_provably_alive_client(crate::process::is_process_alive));
        drop(session);
    }

    #[test]
    fn shutdown_reply_reports_the_drain_result_and_a_refusal_is_never_drained() {
        let completed: ControlAck =
            serde_json::from_str(shutdown_reply_line(true).trim()).expect("ack json");
        assert!(
            completed.accepted(),
            "a completed drain acknowledges success"
        );

        let incomplete: ControlAck =
            serde_json::from_str(shutdown_reply_line(false).trim()).expect("ack json");
        assert!(
            !incomplete.accepted(),
            "an incomplete drain must NOT be acknowledged as success"
        );

        let foreign = ControlFrame::shutdown("another-project");
        let refusal: ControlAck =
            serde_json::from_str(refusal_line(&foreign).trim()).expect("refusal json");
        assert!(!refusal.accepted());
        assert_eq!(refusal.action, foreign.action);
    }

    #[test]
    fn close_all_sessions_is_observable_and_idempotent() {
        let registry = SessionRegistry::default();
        assert!(!registry.is_closing());
        let guard = registry.start_session();
        registry.close_all_sessions();
        assert!(
            registry.is_closing(),
            "the closing signal must be observable by every session"
        );
        // Idempotent: a second call is a no-op and a session that connects AFTER
        // the signal still observes it.
        registry.close_all_sessions();
        assert!(registry.is_closing());
        let late = registry.start_session();
        assert!(registry.is_closing());
        drop((guard, late));
    }

    #[test]
    fn session_registry_millis_since_active_advances_over_time() {
        let registry = SessionRegistry::default();
        let first = registry.millis_since_active();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let later = registry.millis_since_active();
        assert!(later >= first);
    }

    #[test]
    fn session_registry_start_bumps_last_active_to_recent() {
        let registry = SessionRegistry::default();
        std::thread::sleep(std::time::Duration::from_millis(10));
        let guard = registry.start_session();
        assert!(
            registry.millis_since_active() < 10,
            "starting a session resets last-active to now"
        );
        drop(guard);
    }

    #[test]
    fn session_registry_debug_reports_active_count() {
        let registry = SessionRegistry::default();
        let debug = format!("{registry:?}");
        assert!(debug.contains("SessionRegistry"));
        assert!(debug.contains("active"));
    }

    #[test]
    fn set_pid_on_unknown_session_is_a_noop() {
        let registry = SessionRegistry::default();
        registry.set_pid(9999, 1);
        assert_eq!(registry.active_count(), 0);
    }

    #[test]
    fn read_first_line_bounded_stops_at_newline_and_on_eof() {
        use std::io::BufReader;
        let mut reader = BufReader::new(std::io::Cursor::new(b"hello\nworld".to_vec()));
        let first = read_first_line_bounded(&mut reader, 64);
        assert_eq!(first, b"hello\n");
        let mut empty = BufReader::new(std::io::Cursor::new(Vec::<u8>::new()));
        assert!(read_first_line_bounded(&mut empty, 64).is_empty());
    }

    /// A tokio local-socket stream over one end of a fresh socket pair, and the
    /// pair's other end. Must run inside a tokio runtime.
    #[cfg(unix)]
    fn async_stream_pair() -> (Shared<AsyncStream>, std::os::unix::net::UnixStream) {
        use std::os::fd::OwnedFd;
        use std::os::unix::net::UnixStream;

        let (session_end, peer) = UnixStream::pair().expect("session socket pair");
        session_end
            .set_nonblocking(true)
            .expect("tokio needs a nonblocking socket");
        let stream = interprocess::os::unix::uds_local_socket::tokio::Stream::try_from(
            OwnedFd::from(session_end),
        )
        .expect("register the session socket with tokio");
        (Shared::new(AsyncStream::from(stream)), peer)
    }

    #[cfg(unix)]
    fn test_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .expect("test runtime")
    }

    /// The state behind the `control_shutdown` BrokenPipe flake: a registered
    /// session whose socket closed before its guard dropped, and another
    /// connection that took the descriptor number the session's socket had.
    #[cfg(unix)]
    struct ReusedSessionFd {
        registry: SessionRegistry,
        guard: SessionGuard,
        /// The session socket's old number, which now names `other`'s socket.
        _number: std::os::fd::OwnedFd,
        other: std::os::unix::net::UnixStream,
        other_peer: std::os::unix::net::UnixStream,
    }

    #[cfg(unix)]
    impl ReusedSessionFd {
        fn new() -> Self {
            use std::os::fd::{AsFd, AsRawFd};
            use std::os::unix::net::UnixStream;

            let runtime = test_runtime();
            // Dropping the session's stream frees its number, and the next
            // descriptor any thread opens takes it. The other connection exists
            // before that, so its own sockets cannot take the number; when another
            // test thread wins it, the scenario is rebuilt, a bounded number of
            // times.
            for _ in 0..20 {
                let registry = SessionRegistry::default();
                let guard = registry.start_session();
                let (other, other_peer) = UnixStream::pair().expect("other socket pair");
                let number = {
                    let _runtime = runtime.enter();
                    let (stream, _peer) = async_stream_pair();
                    registry.record_socket(guard.session_id(), &stream);
                    let AsyncStream::UdSocket(uds) = &*stream;
                    uds.as_fd().as_raw_fd()
                    // `stream` is the session's last clone: it drops here and
                    // closes the socket while `guard` keeps the registry entry.
                };
                // The lowest free number at or above `number`: `number` itself
                // unless another thread took it in between.
                let reused = rustix::io::fcntl_dupfd_cloexec(&other, number)
                    .expect("duplicate the other socket");
                if reused.as_raw_fd() == number {
                    return Self {
                        registry,
                        guard,
                        _number: reused,
                        other,
                        other_peer,
                    };
                }
            }
            panic!("in 20 attempts the retired session's fd number never went to the other socket");
        }

        /// The other connection is still open: it can write, and its peer reads
        /// the byte it wrote.
        fn assert_other_connection_still_open(&self) {
            use std::io::{Read, Write};

            (&self.other)
                .write_all(b"x")
                .expect("a socket that reused a retired session's fd number must stay open");
            self.other_peer
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .expect("bound the peer read");
            let mut byte = [0u8; 1];
            (&self.other_peer)
                .read_exact(&mut byte)
                .expect("the byte written on the other connection arrives");
            assert_eq!(&byte, b"x");
        }
    }

    /// The drain (`close_all_sessions`) must never shut down a socket that took a
    /// retired session's fd number. On failure the other connection's write fails
    /// with `BrokenPipe`, the error the flaky control test reported.
    #[cfg(unix)]
    #[test]
    fn close_all_sessions_never_shuts_down_a_socket_that_reused_a_retired_sessions_fd() {
        let state = ReusedSessionFd::new();
        state.registry.close_all_sessions();
        state.assert_other_connection_still_open();
    }

    /// The dead-client sweep (`shutdown_session`) must never shut down a socket
    /// that took a retired session's fd number either.
    #[cfg(unix)]
    #[test]
    fn shutdown_session_never_shuts_down_a_socket_that_reused_a_retired_sessions_fd() {
        let state = ReusedSessionFd::new();
        state.registry.shutdown_session(state.guard.session_id());
        state.assert_other_connection_still_open();
    }

    /// The force-close still works: shutting down a session whose stream is
    /// alive makes its peer read EOF.
    #[cfg(unix)]
    fn assert_a_live_session_shutdown_reaches_its_peer(
        shut_down: impl FnOnce(&SessionRegistry, u64),
    ) {
        use std::io::Read;

        let runtime = test_runtime();
        let _runtime = runtime.enter();
        let registry = SessionRegistry::default();
        let guard = registry.start_session();
        let (stream, peer) = async_stream_pair();
        registry.record_socket(guard.session_id(), &stream);
        shut_down(&registry, guard.session_id());
        peer.set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .expect("bound the peer read");
        let mut byte = [0u8; 1];
        let read = (&peer)
            .read(&mut byte)
            .expect("the peer of a shut-down session reads EOF, not a timeout");
        assert_eq!(read, 0, "the peer of a shut-down session reads EOF");
        drop((stream, guard));
    }

    #[cfg(unix)]
    #[test]
    fn shutdown_session_makes_a_live_sessions_peer_read_eof() {
        assert_a_live_session_shutdown_reaches_its_peer(|registry, id| {
            registry.shutdown_session(id);
        });
    }

    #[cfg(unix)]
    #[test]
    fn close_all_sessions_makes_a_live_sessions_peer_read_eof() {
        assert_a_live_session_shutdown_reaches_its_peer(|registry, _| {
            registry.close_all_sessions();
        });
    }
}

#[cfg(all(test, unix))]
mod hello_timeout_tests {
    use std::thread;
    use std::time::{Duration, Instant};

    use interprocess::local_socket::traits::Listener as _;

    use crate::transport::{Rendezvous, bind, connect};

    #[test]
    fn read_daemon_hello_times_out_on_silent_socket() {
        let dir = std::env::temp_dir().join(format!(
            "cg-hello-timeout-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let socket_path = dir.join("daemon.sock");
        let rendezvous = Rendezvous::from_socket_path(&socket_path);

        let listener = bind(&rendezvous).expect("bind listener");
        let acceptor = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match listener.accept() {
                    Ok(stream) => {
                        thread::sleep(Duration::from_secs(4));
                        drop(stream);
                        return;
                    }
                    Err(_) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return,
                }
            }
        });

        let mut stream = connect(&rendezvous).expect("connect to listener");
        let started = Instant::now();
        let result = super::read_daemon_hello(&mut stream);
        let elapsed = started.elapsed();

        assert!(
            result.is_err(),
            "a daemon that never sends a hello must surface as Err, not a value"
        );
        assert!(
            elapsed < Duration::from_millis(super::DAEMON_HELLO_TIMEOUT_MS + 1500),
            "hello read must give up near the bound, not hang (elapsed {elapsed:?})"
        );

        drop(stream);
        let _ = acceptor.join();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod hello_bound_tests {
    use std::io::{Read as _, Write as _};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use interprocess::local_socket::traits::Listener as _;

    use super::{DAEMON_HELLO_TIMEOUT_MS, MAX_HELLO_LINE_BYTES, read_daemon_hello};
    use crate::transport::{Rendezvous, Stream, bind, connect};

    /// How long a test waits for a hello read that a bounded reader gives up
    /// well before.
    const READ_BOUND: Duration = Duration::from_secs(6);

    /// A short socket path under the temp dir on Unix, a bare pipe name on
    /// Windows. The returned directory, if any, is the caller's to remove.
    fn scratch_rendezvous(label: &str) -> (Rendezvous, Option<std::path::PathBuf>) {
        let unique = format!(
            "{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        #[cfg(unix)]
        {
            let dir = std::env::temp_dir().join(format!("cg-hello-{unique}"));
            std::fs::create_dir_all(&dir).unwrap();
            (Rendezvous::from_socket_path(dir.join("h.sock")), Some(dir))
        }
        #[cfg(windows)]
        {
            (
                Rendezvous::from_socket_path(format!("codegraph-hello-test-{unique}")),
                None,
            )
        }
    }

    /// A listener that runs `script` on its first connection, and a client
    /// connected to it.
    fn scripted_peer(
        label: &str,
        script: impl FnOnce(Stream) + Send + 'static,
    ) -> (Stream, thread::JoinHandle<()>, Option<std::path::PathBuf>) {
        let (rendezvous, dir) = scratch_rendezvous(label);
        let listener = bind(&rendezvous).expect("bind a scratch listener");
        let peer = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok(stream) => return script(stream),
                    Err(_) => thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        let client = connect(&rendezvous).expect("connect to the scratch listener");
        (client, peer, dir)
    }

    /// `read_daemon_hello` on a worker, so a reader that never gives up fails
    /// the test instead of hanging it.
    fn read_hello_bounded(
        mut client: Stream,
    ) -> (Option<anyhow::Result<serde_json::Value>>, Duration, Stream) {
        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        thread::spawn(move || {
            let result = read_daemon_hello(&mut client);
            let _ = tx.send((result, client));
        });
        match rx.recv_timeout(READ_BOUND) {
            Ok((result, client)) => (Some(result), started.elapsed(), client),
            Err(_) => panic!(
                "read_daemon_hello did not return within {READ_BOUND:?}: it waits on a hello \
                 that never ends"
            ),
        }
    }

    #[test]
    fn a_hello_that_never_ends_is_given_up_within_its_deadline() {
        // Unix: one byte without a newline every 300 ms, so every single read
        // returns inside any per-read timeout. Windows: nothing at all.
        let (client, peer, dir) = scripted_peer("endless", |stream| {
            let mut writer = &stream;
            let until = Instant::now() + Duration::from_secs(8);
            while Instant::now() < until {
                if cfg!(unix)
                    && writer
                        .write_all(b"x")
                        .and_then(|()| writer.flush())
                        .is_err()
                {
                    return;
                }
                thread::sleep(Duration::from_millis(300));
            }
        });
        let (result, elapsed, client) = read_hello_bounded(client);
        let result = result.expect("the read returned");
        assert!(
            result.is_err(),
            "a hello that never ends is not a hello: {result:?}"
        );
        assert!(
            elapsed < Duration::from_millis(DAEMON_HELLO_TIMEOUT_MS + 1500),
            "the hello read gives up near its deadline, not when the peer stops ({elapsed:?})"
        );
        drop(client);
        let _ = peer.join();
        if let Some(dir) = dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// A daemon may write its hello and close at once, and the hello is still
    /// there to read. The reader must not need to change the closed socket's
    /// options first: macOS refuses to set one (EINVAL) once the peer is gone
    /// (run 46809061884).
    #[cfg(unix)]
    #[test]
    fn a_hello_written_before_the_peer_closed_is_still_read() {
        let hello = serde_json::json!({ "codegraph": env!("CARGO_PKG_VERSION"), "protocol": 1 });
        let expected = hello.clone();
        let (client, peer, dir) = scripted_peer("closed", move |stream| {
            let mut writer = &stream;
            let _ = writeln!(writer, "{hello}").and_then(|()| writer.flush());
        });
        // The peer has written its hello and closed before the first read.
        let _ = peer.join();
        let (result, _, client) = read_hello_bounded(client);
        let read = result
            .expect("the read returned")
            .expect("a hello written before the peer closed is read");
        assert_eq!(read, expected);
        drop(client);
        if let Some(dir) = dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn a_hello_longer_than_its_cap_is_refused() {
        // Valid JSON of this build, padded past the cap: only the length is wrong.
        let hello = serde_json::json!({
            "codegraph": env!("CARGO_PKG_VERSION"),
            "protocol": 1,
            "pad": "x".repeat(MAX_HELLO_LINE_BYTES),
        });
        let (client, peer, dir) = scripted_peer("long", move |stream| {
            let mut writer = &stream;
            let _ = writeln!(writer, "{hello}").and_then(|()| writer.flush());
            // Hold the connection open past the client's read.
            thread::sleep(Duration::from_secs(3));
        });
        let (result, _, client) = read_hello_bounded(client);
        let result = result.expect("the read returned");
        assert!(
            result.is_err(),
            "a hello line longer than {MAX_HELLO_LINE_BYTES} bytes is refused: {result:?}"
        );
        drop(client);
        let _ = peer.join();
        if let Some(dir) = dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn the_hello_read_leaves_the_bytes_after_it_on_the_stream() {
        let hello = serde_json::json!({ "codegraph": "0.0.0-any", "protocol": 1 });
        let (client, peer, dir) = scripted_peer("exact", move |stream| {
            let mut writer = &stream;
            // One write: the hello and the next line arrive together.
            let _ = write!(writer, "{hello}\nnext\n").and_then(|()| writer.flush());
            thread::sleep(Duration::from_secs(3));
        });
        let (result, _, client) = read_hello_bounded(client);
        let hello_read = result
            .expect("the read returned")
            .expect("a whole hello parses");
        assert_eq!(hello_read["codegraph"], "0.0.0-any");
        let mut next = [0_u8; 5];
        (&client)
            .read_exact(&mut next)
            .expect("the next line is still on the stream");
        assert_eq!(&next, b"next\n");
        drop(client);
        let _ = peer.join();
        if let Some(dir) = dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
