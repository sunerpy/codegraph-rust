//! Per-project daemon lifecycle for CodeGraph.
//!
//! This crate owns the task-24 daemon mechanics: project-scoped rendezvous paths,
//! atomic pid locks, cross-platform local-socket session handling, parent/host
//! watchdogs, graceful shutdown, and stale-lock recovery. It deliberately does
//! not implement task-25 file watching.

pub mod control;
mod gone;
pub mod http_registry;
mod install;
mod lease_keeper;
mod lock;
pub mod mcp_registry;
mod paths;
mod peer;
mod process;
pub mod process_identity;
mod project_service;
pub mod proxy;
mod self_check;
mod session;
pub mod spawn;
#[cfg(all(test, unix))]
#[path = "../../codegraph-core/src/test_fifo.rs"]
mod test_fifo;
mod transport;
mod writer_lock;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, bail};
pub use control::{
    CONTROL_PROTOCOL, ControlAck, ControlFrame, ShutdownOutcome, parse_control_frame,
    request_daemon_shutdown, request_daemon_shutdown_of,
};
pub use install::{CODEGRAPH_DAEMON_INSTALL_CHECK_MS, InstallIdentity, install_check_interval};
pub use lease_keeper::{
    CODEGRAPH_DAEMON_RETRY_MAX_MS, CODEGRAPH_DAEMON_RETRY_MS, DaemonRetryPolicy, InProcessWriter,
    READ_ONLY_SESSION_NOTICE, SessionLeaseKeeper, UNPROVEN_RENDEZVOUS_NOTICE,
    keep_session_attached,
};
pub use lock::{
    AcquireResult, DaemonLockInfo, DaemonOwner, PidRecord, StaleReason, StaleRecord,
    UnresponsiveOwner, clear_stale_daemon_lock, clear_stale_daemon_socket, daemon_owner,
    decode_lock_info, encode_lock_info, live_daemon_owner, read_pid_record, recorded_socket_path,
    try_acquire_daemon_lock, unlock_project,
};
/// The ordered socket candidates of a project, exported for tests that place
/// a record or a socket at one of them.
#[cfg(unix)]
#[doc(hidden)]
pub use paths::daemon_socket_candidates;
pub use paths::{daemon_log_path, daemon_pid_path, daemon_socket_path};
pub use process::{
    SupervisionState, current_ppid, is_process_alive, is_session_leader, supervision_lost_reason,
    terminate_pid,
};
pub use project_service::{
    ProjectDaemonLease, attach_project_daemon_passive, project_service_broker,
    retain_project_daemon, retain_project_daemon_passive,
};
pub use proxy::{
    DaemonPeer, ProxyOutcome, ProxyPin, ProxySessionFailed, classify_daemon_hello,
    client_hello_line, proxy_session_failed, run_proxy, run_proxy_from, verify_daemon_hello,
};
pub use session::{SessionRegistry, read_daemon_hello, run_session_recv};
pub use spawn::{
    CODEGRAPH_AUTO_INIT_INTERNAL, CODEGRAPH_AUTO_INIT_PROJECT_IDENTITY,
    CODEGRAPH_HTTP_DETACH_INTERNAL, CODEGRAPH_MCP_AUTO_INIT, CODEGRAPH_SKIP_STARTUP_CATCHUP,
    spawn_detached_auto_init, spawn_detached_daemon, spawn_detached_daemon_for_project_service,
    spawn_detached_http,
};
use tracing::{debug, info, warn};
/// The descriptor of this user's daemon pipe, exported for tests whose
/// stand-in pipe must pass a client's check like this user's daemon.
#[cfg(all(windows, feature = "test-hooks"))]
#[doc(hidden)]
pub use transport::daemon_pipe_descriptor;
pub use transport::{ConnectError, is_unproven};
pub use writer_lock::{
    WRITER_SLOT_CHECK_INTERVAL, WriterAcquireResult, WriterLockGuard, WriterLockInfo, WriterSlot,
    WriterSlotKeeper, WriterSlotMonitor, clear_stale_writer_lock, decode_writer_lock_info,
    monitor_writer_slot, read_writer_lock, try_acquire_writer_lock, writer_lock_held_message,
    writer_pid_path, writer_slot_free,
};

use crate::lock::{cleanup_owned_lock, cleanup_owned_rendezvous, rewrite_lock_socket_path};
use crate::peer::PeerCheck;
use crate::self_check::{OwnRecord, SelfCheck};
use crate::session::{ControlHandle, ShutdownRequest, serve_session_async};
use crate::transport::{
    AsyncListener, AsyncStream, ConfirmedDead, DeadSocketWindow, Rendezvous, bind_tokio, connect,
};

const DEFAULT_WATCHDOG_INTERVAL: Duration = Duration::from_millis(500);
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Bounded budget for the post-control-frame drain: cancelled watcher/catch-up
/// lease loops must exit and active sessions must close before the daemon removes
/// its own rendezvous and ACKs. Exceeding it is reported and the daemon still
/// tears its own rendezvous down, so the caller never has to signal a pid.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
const DRAIN_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Env var name: when set to `"1"`, the process re-invoked by the launcher IS
/// the detached daemon and must listen+serve, never re-spawn.
pub const CODEGRAPH_DAEMON_INTERNAL: &str = "CODEGRAPH_DAEMON_INTERNAL";

/// Env var name: when set to `"1"`, the daemon is opted out and `serve --mcp`
/// runs in direct (single-process) mode.
pub const CODEGRAPH_NO_DAEMON: &str = "CODEGRAPH_NO_DAEMON";

/// Env var name: milliseconds the daemon lingers after the LAST client
/// disconnects before exiting (default 300000). Mirrors colby.
pub const CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS: &str = "CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS";

/// Env var name: hard backstop in milliseconds — exit once idle this long
/// regardless of client count (default 1800000; #692 phantom-client guard).
pub const CODEGRAPH_DAEMON_MAX_IDLE_MS: &str = "CODEGRAPH_DAEMON_MAX_IDLE_MS";

/// Env var name: how often (ms) the daemon sweeps connected sessions whose
/// announced host pid is dead and force-closes them (default 30000). Mirrors
/// colby `DEFAULT_CLIENT_SWEEP_MS`.
pub const CODEGRAPH_DAEMON_CLIENT_SWEEP_MS: &str = "CODEGRAPH_DAEMON_CLIENT_SWEEP_MS";

/// Env var name: the real MCP host pid, threaded down by the launcher so the
/// daemon watchdog polls the host directly (#1185). Unset/invalid/`0` → `None`,
/// which preserves the pre-#1185 behavior of watching only the launcher.
pub const CODEGRAPH_HOST_PPID: &str = "CODEGRAPH_HOST_PPID";

/// Env var name: milliseconds a freshly-accepting daemon waits for its FIRST
/// client request before assuming it was orphaned during startup and self-exits
/// (#1185). Default 900000 (15 min); `0` disables. Disarmed on the first
/// accepted connection, so a live session is never touched.
pub const CODEGRAPH_STARTUP_HANDSHAKE_TIMEOUT_MS: &str = "CODEGRAPH_STARTUP_HANDSHAKE_TIMEOUT_MS";

const DEFAULT_IDLE_TIMEOUT_MS: u128 = 300_000;
const DEFAULT_MAX_IDLE_MS: u128 = 1_800_000;
const MIN_IDLE_TIMEOUT_MS: u128 = 1_000;
const MAX_IDLE_TIMEOUT_MS: u128 = 3_600_000;

const DEFAULT_CLIENT_SWEEP_MS: u128 = 30_000;
const MIN_CLIENT_SWEEP_MS: u128 = 50;
const MAX_CLIENT_SWEEP_MS: u128 = 600_000;

const DEFAULT_STARTUP_HANDSHAKE_TIMEOUT_MS: u128 = 900_000;

/// Parse + clamp the idle-timeout env var (mirror colby `resolveIdleTimeoutMs`):
/// unset/empty/invalid -> default; otherwise clamp to [MIN, MAX].
fn resolve_idle_timeout_ms() -> u128 {
    resolve_ms_env(
        CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS,
        DEFAULT_IDLE_TIMEOUT_MS,
        MIN_IDLE_TIMEOUT_MS,
        MAX_IDLE_TIMEOUT_MS,
    )
}

/// Parse + clamp the max-idle backstop env var (mirror colby `resolveMaxIdleMs`).
fn resolve_max_idle_ms() -> u128 {
    resolve_ms_env(
        CODEGRAPH_DAEMON_MAX_IDLE_MS,
        DEFAULT_MAX_IDLE_MS,
        MIN_IDLE_TIMEOUT_MS,
        MAX_IDLE_TIMEOUT_MS,
    )
}

fn resolve_ms_env(name: &str, default: u128, min: u128, max: u128) -> u128 {
    match std::env::var(name) {
        Ok(raw) if !raw.is_empty() => raw
            .parse::<u128>()
            .map_or(default, |parsed| parsed.clamp(min, max)),
        _ => default,
    }
}

fn resolve_client_sweep_ms() -> u128 {
    resolve_ms_env(
        CODEGRAPH_DAEMON_CLIENT_SWEEP_MS,
        DEFAULT_CLIENT_SWEEP_MS,
        MIN_CLIENT_SWEEP_MS,
        MAX_CLIENT_SWEEP_MS,
    )
}

/// Read the real host pid from `CODEGRAPH_HOST_PPID` (#1185). Unset, empty,
/// non-numeric, or `0` → `None` (watch only the launcher, pre-#1185 behavior).
/// Exposed as [`host_pid_from_env`] so the CLI launch site can populate
/// `DaemonOptions.host_pid` without duplicating the parse.
fn resolve_host_pid_from_env() -> Option<u32> {
    match std::env::var(CODEGRAPH_HOST_PPID) {
        Ok(raw) if !raw.is_empty() => raw.parse::<u32>().ok().filter(|&pid| pid != 0),
        _ => None,
    }
}

/// Public accessor for the real host pid parsed from `CODEGRAPH_HOST_PPID`
/// (#1185); see [`resolve_host_pid_from_env`].
pub fn host_pid_from_env() -> Option<u32> {
    resolve_host_pid_from_env()
}

/// Startup-handshake timeout (#1185): unset/empty/invalid → default; `0` disables.
/// Unlike the idle timeouts this is NOT clamped to a floor — `0` must survive as
/// the explicit disable signal.
fn resolve_startup_handshake_timeout_ms() -> u128 {
    match std::env::var(CODEGRAPH_STARTUP_HANDSHAKE_TIMEOUT_MS) {
        Ok(raw) if !raw.is_empty() => raw
            .parse::<u128>()
            .unwrap_or(DEFAULT_STARTUP_HANDSHAKE_TIMEOUT_MS),
        _ => DEFAULT_STARTUP_HANDSHAKE_TIMEOUT_MS,
    }
}

#[derive(Clone, Debug)]
pub struct DaemonOptions {
    pub parent_pid: Option<u32>,
    pub host_pid: Option<u32>,
    pub watchdog_interval: Duration,
    pub run_mcp: bool,
    /// When true (default), the daemon owns ONE shared `ProjectWatcher` for the
    /// project (N client inotify sets collapse to 1). Honors
    /// `watch_disabled_reason` (e.g. `CODEGRAPH_NO_WATCH=1`).
    pub watch: bool,
    /// Bounded budget for the post-shutdown drain: how long the daemon waits for
    /// its cancelled watcher/catch-up lease loops and its actively-closed data
    /// sessions to finish before reporting an INCOMPLETE drain. Exceeding it never
    /// acknowledges success, so the caller fails closed. Defaults to
    /// [`DRAIN_TIMEOUT`].
    pub drain_budget: Duration,
    /// The install this daemon runs, recorded at start. Once the file there is
    /// replaced or removed (an upgrade), the daemon drains and exits so the next
    /// session starts one from the current install (upstream #2346). Defaults
    /// to the running executable; `None` disables the check.
    pub install: Option<InstallIdentity>,
    /// How often [`Self::install`] is checked. Defaults to
    /// [`install_check_interval`]; `None` disables the check.
    pub install_check: Option<Duration>,
}

impl Default for DaemonOptions {
    fn default() -> Self {
        Self {
            parent_pid: None,
            host_pid: None,
            watchdog_interval: DEFAULT_WATCHDOG_INTERVAL,
            run_mcp: true,
            watch: true,
            drain_budget: DRAIN_TIMEOUT,
            install: InstallIdentity::current(),
            install_check: install_check_interval(),
        }
    }
}

/// The capability a startup gate returns and the daemon RETAINS across
/// pid/socket publication (frozen plan lines 590-592: startup takes a shared
/// index lease across state/owner/tombstone validation AND publication, and
/// releases it only afterwards).
///
/// It is opaque here on purpose: the gate lives in the crate that owns the index
/// state protocol, so this crate cannot reclassify a namespace itself or reach a
/// store API behind the gate's back.
pub type StartupAuthorization = Box<dyn std::any::Any + Send>;

/// A startup gate: validate `project_root`'s namespace and return the capability
/// to retain until the rendezvous is published. `Err` refuses the start, and the
/// daemon then publishes NOTHING.
pub type StartupGate<'a> = &'a (dyn Fn(&Path) -> Result<StartupAuthorization> + Sync);

#[derive(Debug)]
pub enum StartOrAttach {
    Started(DaemonHandle),
    Attached(DaemonClient),
}

#[derive(Debug)]
pub struct DaemonClient {
    pub socket_path: PathBuf,
    pub hello: serde_json::Value,
}

#[derive(Debug)]
pub struct DaemonHandle {
    socket_path: PathBuf,
    registry: SessionRegistry,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<()>>>,
}

impl DaemonHandle {
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn active_sessions(&self) -> usize {
        self.registry.active_count()
    }

    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_some_and(JoinHandle::is_finished)
    }

    pub fn stop(mut self) -> Result<()> {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .unwrap_or_else(|_| bail!("daemon thread panicked"))?;
        }
        Ok(())
    }

    pub fn wait(mut self) -> Result<()> {
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .unwrap_or_else(|_| bail!("daemon thread panicked"))?;
        }
        Ok(())
    }
}

impl Drop for DaemonHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub fn start_or_attach(
    project_root: impl AsRef<Path>,
    options: DaemonOptions,
) -> Result<StartOrAttach> {
    start_or_attach_gated(project_root, options, None)
}

/// [`start_or_attach`] with the caller-supplied startup gate.
///
/// The gate runs BEFORE the pid record is claimed and its returned capability is
/// held until the socket is bound and the chosen rendezvous persisted, so a
/// concurrent `uninit --force` can never interleave its own exclusive-lease work
/// between validation and publication. A refused gate publishes nothing at all.
///
/// Before the gate, a root no daemon may serve is refused: the filesystem
/// root, the home directory or a folder above it, a WSL drive root, a system
/// folder, a credential folder in the home directory or anything below it,
/// and on Windows a network or device path
/// ([`codegraph_watch::live_services_refusal_reason`]). Such a root gets no
/// daemon, watcher or catch-up, and nothing is published for it.
///
/// A socket at one of the project's bind candidates is confirmed dead or not
/// before the claim, holding nothing, and the bind under the claim removes only
/// a socket confirmed so (see [`start_or_attach_gated_with`]).
pub fn start_or_attach_gated(
    project_root: impl AsRef<Path>,
    options: DaemonOptions,
    gate: Option<StartupGate<'_>>,
) -> Result<StartOrAttach> {
    start_or_attach_guarded(
        project_root.as_ref(),
        options,
        gate,
        codegraph_watch::live_services_refusal_reason,
    )
}

/// [`start_or_attach_gated`] with the root guard given: `refusal` says why
/// no daemon may serve a root, if none may.
fn start_or_attach_guarded(
    project_root: &Path,
    options: DaemonOptions,
    gate: Option<StartupGate<'_>>,
    refusal: fn(&Path) -> Option<String>,
) -> Result<StartOrAttach> {
    if let Some(reason) = refusal(project_root) {
        bail!(
            "refusing to start a daemon for {}: {reason}. This daemon did not publish a pid or \
             socket.",
            project_root.display()
        );
    }
    start_or_attach_gated_with(
        project_root,
        options,
        gate,
        transport::DEAD_SOCKET_WINDOW,
        thread::sleep,
    )
}

/// [`start_or_attach_gated`] with the window that confirms a socket dead, and
/// what sleeps between its probes, given.
///
/// Before each claim, and before the gate, the candidates are confirmed when
/// no live pid owns the record. A record naming a live pid probes nothing:
/// that claim is `Taken`, and the start attaches or reports the owner. The
/// confirmations are kept from one claim to the next, so a crash's residue (a
/// dead pid's record and its socket) costs one window although the record is
/// cleared between the claim that finds it and the claim that binds.
fn start_or_attach_gated_with(
    project_root: &Path,
    options: DaemonOptions,
    gate: Option<StartupGate<'_>>,
    window: DeadSocketWindow,
    mut sleep: impl FnMut(Duration),
) -> Result<StartOrAttach> {
    let mut confirmed: Vec<ConfirmedDead> = Vec::new();
    let mut retries = 0;
    loop {
        #[cfg(unix)]
        if live_daemon_owner(project_root).is_none() {
            confirm_dead_candidates(project_root, &mut confirmed, window, &mut sleep)?;
        }
        // Windows has no socket entry to confirm, so none ever is.
        #[cfg(not(unix))]
        let _ = (window, &mut sleep, &mut confirmed);
        match start_or_attach_once(project_root, &options, gate, &confirmed)? {
            Attempt::Done(outcome) => return Ok(outcome),
            // A stale record was cleared; claim again, a bounded number of times.
            Attempt::Cleared { .. } if retries < START_RETRY_LIMIT => retries += 1,
            Attempt::Cleared { pid_path } => bail!(
                "could not claim the daemon record {} after clearing it {START_RETRY_LIMIT} \
                 times; another process keeps replacing it",
                pid_path.display()
            ),
        }
    }
}

/// Bring `confirmed` up to date for `project_root`'s socket candidates, the
/// chain a bind tries: a confirmation whose candidate is still the same socket
/// stays and runs no window; one whose entry is gone, is no socket or is
/// another socket goes; a candidate that is a socket with no confirmation runs
/// `window` and is kept when it proves dead. No claim may be held.
#[cfg(unix)]
fn confirm_dead_candidates(
    project_root: &Path,
    confirmed: &mut Vec<ConfirmedDead>,
    window: DeadSocketWindow,
    sleep: &mut impl FnMut(Duration),
) -> Result<()> {
    let candidates = socket_candidate_chain(project_root, daemon_socket_path(project_root)?)?;
    confirmed.retain(|dead| {
        candidates.iter().any(|candidate| candidate == dead.path()) && dead.still_there()
    });
    for candidate in &candidates {
        if confirmed.iter().any(|dead| dead.path() == candidate) {
            continue;
        }
        if let Some(dead) = transport::confirm_dead_socket(candidate, window, &mut *sleep) {
            confirmed.push(dead);
        }
    }
    Ok(())
}

/// How often [`start_or_attach_gated`] clears a stale record and claims again
/// before it gives up.
const START_RETRY_LIMIT: usize = 3;

/// One claim of [`start_or_attach_gated`].
enum Attempt {
    Done(StartOrAttach),
    /// The record was stale and is gone; the claim may be tried again.
    Cleared {
        pid_path: PathBuf,
    },
}

fn start_or_attach_once(
    project_root: &Path,
    options: &DaemonOptions,
    gate: Option<StartupGate<'_>>,
    confirmed: &[ConfirmedDead],
) -> Result<Attempt> {
    let authorization = match gate {
        Some(gate) => Some(gate(project_root)?),
        None => None,
    };
    match try_acquire_daemon_lock(project_root)? {
        AcquireResult::Acquired { pid_path, info } => {
            let handle = start_with_lock(
                project_root.to_path_buf(),
                pid_path,
                info.socket_path,
                options.clone(),
                authorization,
                confirmed,
            )?;
            Ok(Attempt::Done(StartOrAttach::Started(handle)))
        }
        AcquireResult::Taken { existing, pid_path } => {
            // Nothing will be published on this path, so release the startup
            // capability before any retry re-acquires it.
            drop(authorization);
            if let Some(info) = existing {
                let socket_path = lock::socket_for_record(project_root, Some(&info))?;
                if let Ok(client) = attach_to_daemon(&socket_path) {
                    return Ok(Attempt::Done(StartOrAttach::Attached(client)));
                }
            }
            // Nothing attached at the record's rendezvous: who owns it decides
            // whether the record goes, and only a stale one does.
            let cannot_clear = || {
                anyhow::anyhow!(
                    "daemon lock exists but could not be cleared: {}",
                    pid_path.display()
                )
            };
            match daemon_owner(project_root)? {
                DaemonOwner::Absent => {}
                DaemonOwner::Stale(stale) if stale.clear() => {}
                DaemonOwner::Stale(_)
                | DaemonOwner::Starting { pid: None }
                | DaemonOwner::Unreadable { .. } => return Err(cannot_clear()),
                DaemonOwner::Live { pid, .. } | DaemonOwner::Starting { pid: Some(pid) } => {
                    bail!("daemon already running for this project (pid {pid})")
                }
                DaemonOwner::Busy { .. } => {
                    let writer_path = writer_pid_path(project_root)?;
                    bail!(
                        "{}",
                        writer_lock_held_message(
                            read_writer_lock(project_root).as_ref(),
                            &writer_path
                        )
                    );
                }
                DaemonOwner::Unproven { reason } => {
                    return Err(anyhow::Error::new(ConnectError::Unproven(reason))
                        .context("not starting another daemon for this project"));
                }
                DaemonOwner::Unresponsive(owner) => bail!("{}", owner.message()),
            }
            Ok(Attempt::Cleared { pid_path })
        }
    }
}

pub fn run_foreground(project_root: impl AsRef<Path>, options: DaemonOptions) -> Result<()> {
    run_foreground_gated(project_root, options, None)
}

/// [`run_foreground`] under a startup gate; see [`start_or_attach_gated`].
pub fn run_foreground_gated(
    project_root: impl AsRef<Path>,
    options: DaemonOptions,
    gate: Option<StartupGate<'_>>,
) -> Result<()> {
    match start_or_attach_gated(project_root, options, gate)? {
        StartOrAttach::Started(handle) => handle.wait(),
        StartOrAttach::Attached(client) => {
            bail!("daemon already running at {}", client.socket_path.display())
        }
    }
}

/// What [`probe_rendezvous`] found at a recorded rendezvous.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RendezvousProbe {
    /// A daemon could be listening there now.
    Accepts,
    /// Something listens there that is not proven to run as this user, or that
    /// kept every pipe instance busy for as long as a client waits (only a
    /// Windows probe connects, so only a Windows probe finds this).
    Unproven,
    /// Nothing listens there.
    Absent,
}

/// What listens at the recorded rendezvous `socket_path` now. On Unix that is
/// its socket file existing. On Windows the record holds a bare pipe name with
/// no file behind it, so only connecting can tell; the probe checks who
/// listens before anything else and drops the connection at once, which ends
/// its session without a byte sent.
pub fn probe_rendezvous(socket_path: &Path) -> RendezvousProbe {
    #[cfg(unix)]
    {
        if socket_path.exists() {
            RendezvousProbe::Accepts
        } else {
            RendezvousProbe::Absent
        }
    }
    #[cfg(windows)]
    {
        if socket_path.as_os_str().is_empty() {
            return RendezvousProbe::Absent;
        }
        match connect(&Rendezvous::from_socket_path(socket_path)) {
            Ok(_) => RendezvousProbe::Accepts,
            Err(ConnectError::Unproven(reason)) => {
                tracing::debug!(%reason, "the daemon rendezvous is held by an unproven process");
                RendezvousProbe::Unproven
            }
            Err(ConnectError::Io(_)) => RendezvousProbe::Absent,
        }
    }
}

/// Whether a daemon of this user could be listening at the recorded rendezvous
/// `socket_path` now: [`probe_rendezvous`] found [`RendezvousProbe::Accepts`].
pub fn rendezvous_accepts(socket_path: &Path) -> bool {
    probe_rendezvous(socket_path) == RendezvousProbe::Accepts
}

/// Whether no process listens at any of `project_root`'s rendezvous
/// candidates (on Unix the in-root and the tmp socket, on Windows the pipe):
/// each one has no entry, or refuses or finds nothing on a connect. Anything
/// that accepts a connection counts, whether or not it would prove to be this
/// user's daemon, and so does any error. A project whose candidates cannot be
/// resolved may have a listener, so the answer is `false`.
#[must_use]
pub fn nobody_listens(project_root: &Path) -> bool {
    daemon_socket_path(project_root)
        .and_then(|preferred| socket_candidate_chain(project_root, preferred))
        .is_ok_and(|candidates| {
            candidates
                .iter()
                .all(|candidate| transport::nobody_listens_at(candidate))
        })
}

pub fn attach_to_daemon(socket_path: &Path) -> Result<DaemonClient> {
    let rendezvous = Rendezvous::from_socket_path(socket_path);
    let mut stream = connect(&rendezvous)
        .with_context(|| format!("connecting to daemon socket {}", socket_path.display()))?;
    let hello = read_daemon_hello(&mut stream)?;
    Ok(DaemonClient {
        socket_path: socket_path.to_path_buf(),
        hello,
    })
}

fn start_with_lock(
    project_root: PathBuf,
    pid_path: PathBuf,
    socket_path: PathBuf,
    options: DaemonOptions,
    authorization: Option<StartupAuthorization>,
    confirmed: &[ConfirmedDead],
) -> Result<DaemonHandle> {
    let rendezvous_dir = paths::rendezvous_dir(&project_root)?;
    fs::create_dir_all(&rendezvous_dir)
        .with_context(|| format!("creating {}", rendezvous_dir.display()))?;
    let writer_guard = match try_acquire_writer_lock(&project_root, "daemon")? {
        WriterAcquireResult::Acquired(guard) => guard,
        WriterAcquireResult::Taken {
            pid_path: writer_path,
            existing,
        } => {
            // A live writer holds the project. This start bound no socket, so the
            // one at the candidate path is that writer's: withdraw only our claim.
            cleanup_owned_lock(&pid_path, std::process::id());
            bail!(
                "{}",
                writer_lock_held_message(existing.as_ref(), &writer_path)
            );
        }
    };
    let index_paths = paths::index_paths(&project_root)?;
    let project_identity = index_paths.project_identity().to_string();
    let tombstone = index_paths.tombstone();

    // The async interprocess Listener must be created inside a tokio runtime
    // context, so build the runtime here and bind within it. The runtime is
    // then moved into the accept-loop thread to drive the whole session model.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("building daemon tokio runtime")?;
    let (listener, socket_path) = match runtime
        .block_on(async { bind_with_fallback(&project_root, socket_path, confirmed) })
    {
        Ok(bound) => bound,
        Err(err) => {
            // Another daemon serves this project; leave it its rendezvous so
            // the project never has two, and withdraw our claim.
            if err.downcast_ref::<AlreadyListening>().is_some() {
                cleanup_owned_lock(&pid_path, std::process::id());
            }
            return Err(err);
        }
    };
    // The bind-fallback may have selected a candidate other than the one
    // recorded at acquire time; persist the CHOSEN socket so a client reading
    // the lock attaches to the socket actually bound (f83a1ec / D-Daemon).
    let own_record = match rewrite_lock_socket_path(&pid_path, &socket_path) {
        Ok(record) => record,
        Err(err) => {
            debug!(error = %err, "could not persist chosen daemon socket into lock");
            lock::this_daemon_record(&socket_path)
        }
    };
    // The rendezvous is published; the startup capability is released here, and
    // every later data request takes its own shared lease.
    drop(authorization);
    let registry = SessionRegistry::default();
    let shutdown = Arc::new(AtomicBool::new(false));
    let thread_registry = registry.clone();
    let thread_shutdown = Arc::clone(&shutdown);
    let thread_project = project_root.clone();
    let thread_socket = socket_path.clone();
    // Taken right after the bind: the socket identity it records is the one
    // this daemon listens on.
    let self_check = SelfCheck::new(
        OwnRecord {
            project_root: project_root.clone(),
            project_identity: project_identity.clone(),
            pid_path: pid_path.clone(),
            record: own_record,
            tombstone,
            socket: socket_path.clone(),
        },
        index_paths.project().to_path_buf(),
        index_paths.current_root().to_path_buf(),
    );

    let thread = thread::spawn(move || {
        runtime.block_on(run_accept_loop_async(
            listener,
            thread_project,
            project_identity,
            thread_socket,
            self_check,
            thread_registry,
            thread_shutdown,
            options,
            writer_guard,
        ))
    });

    Ok(DaemonHandle {
        socket_path,
        registry,
        shutdown,
        thread: Some(thread),
    })
}

/// Ordered bind candidates: the lock-recorded `preferred` socket first, then the
/// remaining unix fallback candidates (`f83a1ec`). On non-unix there is a single
/// namespaced pipe name, so the chain is just `[preferred]`.
#[cfg(unix)]
fn socket_candidate_chain(project_root: &Path, preferred: PathBuf) -> Result<Vec<PathBuf>> {
    let mut candidates = vec![preferred];
    for candidate in paths::daemon_socket_candidates(project_root)? {
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
    Ok(candidates)
}

#[cfg(not(unix))]
fn socket_candidate_chain(_project_root: &Path, preferred: PathBuf) -> Result<Vec<PathBuf>> {
    Ok(vec![preferred])
}

/// Bind the daemon listener, falling through the deterministic socket-candidate
/// chain on bind failure (`f83a1ec`). `preferred` is the socket the lock
/// recorded; it is tried first, then any remaining
/// [`daemon_socket_candidates`] in order. Returns the async listener plus the
/// socket that actually bound. Errors when EVERY candidate fails, and at once,
/// with [`AlreadyListening`], when a candidate is a socket that may still be a
/// listener's: one not in `confirmed`, the sockets this start confirmed dead
/// before its claim, or one that no longer is the socket confirmed or no
/// longer refuses a connect. That may be another daemon's rendezvous, never
/// replaced. Must be called inside a tokio runtime context (the async listener
/// requires it).
fn bind_with_fallback(
    project_root: &Path,
    preferred: PathBuf,
    confirmed: &[ConfirmedDead],
) -> Result<(AsyncListener, PathBuf)> {
    let candidates = socket_candidate_chain(project_root, preferred)?;
    #[cfg(not(unix))]
    let _ = confirmed;

    let mut last_err = None;
    for socket_path in candidates {
        #[cfg(unix)]
        if !clear_bind_candidate(&socket_path, confirmed) {
            return Err(AlreadyListening(socket_path).into());
        }
        let rendezvous = Rendezvous::from_socket_path(&socket_path);
        match bind_tokio(&rendezvous) {
            Ok(listener) => return Ok((listener, socket_path)),
            Err(err) => {
                debug!(socket = %socket_path.display(), error = %err, "daemon socket bind failed; trying next candidate");
                last_err = Some((socket_path, err));
            }
        }
    }
    let (socket_path, err) = last_err.expect("candidate list is never empty");
    Err(err).with_context(|| format!("binding daemon socket {}", socket_path.display()))
}

/// Make room to bind the candidate `socket_path`, or report (`false`) that a
/// socket there may still be a listener's. A link (dangling or not) is never a
/// live daemon's socket and goes itself; a socket goes only when `confirmed`
/// holds it, confirmed dead before the claim, and it is still that socket and
/// refuses one more connect ([`transport::remove_confirmed_dead`]); any other
/// entry but a directory cannot be a listener and goes; a directory is left for
/// the bind to fail on. Nothing here waits: this runs under the claim.
#[cfg(unix)]
fn clear_bind_candidate(socket_path: &Path, confirmed: &[ConfirmedDead]) -> bool {
    use std::os::unix::fs::FileTypeExt as _;

    let Ok(entry) = fs::symlink_metadata(socket_path) else {
        return true;
    };
    let file_type = entry.file_type();
    if file_type.is_socket() {
        return confirmed
            .iter()
            .find(|dead| dead.path() == socket_path)
            .is_some_and(transport::remove_confirmed_dead);
    }
    if file_type.is_dir() {
        return true;
    }
    let _ = fs::remove_file(socket_path);
    true
}

/// A candidate socket that may still be a listener's: another daemon may serve
/// there, and this one neither replaces it nor tries another candidate.
#[derive(Debug)]
struct AlreadyListening(PathBuf);

impl std::fmt::Display for AlreadyListening {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "a codegraph daemon is already listening at {}; not replacing it",
            self.0.display()
        )
    }
}

impl std::error::Error for AlreadyListening {}

/// Whether the process that connected `stream` is proven to run as this user.
fn client_is_this_user(stream: &AsyncStream) -> bool {
    match peer::check_client(stream) {
        PeerCheck::ThisUser { pid } => {
            debug!(?pid, "daemon client runs as this user");
            true
        }
        PeerCheck::OtherUser(reason) | PeerCheck::Unknown(reason) => {
            debug!(%reason, "closing a daemon connection not proven to come from this user");
            false
        }
    }
}

/// Async accept loop (the fully-async session model). A `tokio::select!` races
/// `listener.accept()` against a lifecycle-check interval; each accepted
/// connection is served on a `tokio::spawn`ed [`serve_session_async`] task
/// (unix) — no OS thread per connection, and each session hands rmcp a
/// genuinely-async socket via the standard `serve(socket)`. The ONE shared
/// watcher + catch-up stay owned by this scope (never per-connection). The idle
/// / max-idle / sweep / supervision logic and its log lines are byte-identical
/// to the former blocking loop; only the accept/wait mechanics changed.
#[allow(clippy::too_many_arguments)]
async fn run_accept_loop_async(
    listener: AsyncListener,
    project_root: PathBuf,
    project_identity: String,
    socket_path: PathBuf,
    mut self_check: SelfCheck,
    registry: SessionRegistry,
    shutdown: Arc<AtomicBool>,
    options: DaemonOptions,
    writer_guard: WriterLockGuard,
) -> Result<()> {
    let pid_path = self_check.pid_path().to_path_buf();
    // Checked on every tick: a `writer.pid` replaced under this daemon is taken
    // over or given up, and one that stays missing is given up after the grace.
    let writer_slot = WriterSlotKeeper::new(writer_guard);
    use interprocess::local_socket::traits::tokio::Listener as _;

    let original_ppid = options.parent_pid.unwrap_or_else(current_ppid);
    let socket_display = socket_path.to_string_lossy().to_string();
    let idle_timeout_ms = resolve_idle_timeout_ms();
    let max_idle_ms = resolve_max_idle_ms();
    let client_sweep_ms = resolve_client_sweep_ms();
    // Startup-handshake backstop (#1185): a daemon whose launcher was killed
    // mid-startup while its stdio pipes stayed open is orphaned — it received no
    // client at all. Arm a one-shot timer from accept-loop entry and disarm it on
    // the FIRST accepted connection; if it fires with zero connections the daemon
    // self-exits. `0` disables. A live session that connects even once is never
    // touched (the idle/max-idle/supervision paths own its later lifecycle).
    let startup_handshake_ms = resolve_startup_handshake_timeout_ms();
    let accept_loop_started = std::time::Instant::now();
    let mut first_connection_seen = false;
    info!(project = %project_root.display(), socket = %socket_path.display(), "daemon started");

    // ONE cooperative cancellation shared by the watcher's lease loops and the
    // startup catch-up, so a shutdown control frame can refuse queued loops and
    // interrupt a running one instead of waiting out its lease budget.
    let lease_loops = codegraph_watch::SyncCancellation::new();

    // ONE shared watcher per daemon process. Bound to a local so
    // its `Drop` stops the watch thread on shutdown. NEVER move this into
    // the session task: per-connection would spawn N watchers.
    let watcher = start_project_watcher(&project_root, &options, &lease_loops);

    let _catch_up_done = (std::env::var(CODEGRAPH_SKIP_STARTUP_CATCHUP).as_deref() != Ok("1"))
        .then(|| spawn_catch_up(&project_root, &lease_loops));

    // The control channel is separate from the request path by construction: a
    // session that reads a control frame never builds an engine and never takes a
    // data-request shared lease.
    let (control_tx, mut control_rx) = tokio::sync::mpsc::unbounded_channel::<ShutdownRequest>();
    let control = ControlHandle::new(&project_identity, control_tx);
    let hello_identity: Arc<str> = Arc::from(project_identity.as_str());
    let mut pending_shutdown: Option<ShutdownRequest> = None;

    // Tick cadence for lifecycle checks: the client-sweep interval clamped to a
    // responsive ceiling so idle-exit / supervision loss are observed promptly
    // even when the sweep window is long. Same thresholds are evaluated per tick.
    let tick_ms = client_sweep_ms.min(ACCEPT_POLL_INTERVAL.as_millis()).max(1) as u64;
    let mut ticker = tokio::time::interval(Duration::from_millis(tick_ms));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_sweep = std::time::Instant::now();
    let mut last_install_check = std::time::Instant::now();

    let stop_reason: Option<anyhow::Error> = loop {
        if shutdown.load(Ordering::SeqCst) {
            break None;
        }
        tokio::select! {
            accepted = listener.accept() => match accepted {
                // Checked before the hello: a client not proven to run as this
                // user is closed unanswered, and does not count as the first
                // connection the startup backstop waits for.
                Ok(stream) if !client_is_this_user(&stream) => drop(stream),
                Ok(stream) => {
                    first_connection_seen = true;
                    let session_project = project_root.clone();
                    let session_identity = Arc::clone(&hello_identity);
                    let session_socket = socket_display.clone();
                    let session_registry = registry.clone();
                    let run_mcp = options.run_mcp;
                    let project_services = run_mcp.then(|| {
                        project_service_broker(!options.watch)
                    });
                    let session_control = control.clone();
                    tokio::spawn(async move {
                        if let Err(err) = serve_session_async(
                            stream,
                            session_project,
                            session_identity,
                            session_socket,
                            session_registry,
                            run_mcp,
                            project_services,
                            Some(session_control),
                        )
                        .await
                        {
                            debug!(error = %err, "daemon session ended with error");
                        }
                    });
                }
                Err(err) => {
                    break Some(anyhow::Error::new(err).context("accepting daemon connection"));
                }
            },
            Some(request) = control_rx.recv() => {
                info!(project = %project_root.display(), "daemon shutting down on control frame");
                pending_shutdown = Some(request);
                break None;
            }
            _ = ticker.tick() => {
                let state = SupervisionState {
                    original_ppid,
                    current_ppid: current_ppid(),
                    host_pid: options.host_pid,
                    session_leader: is_session_leader(),
                };
                if let Some(reason) = supervision_lost_reason(&state, is_process_alive) {
                    warn!(reason, "daemon watchdog stopping after supervisor loss");
                    break None;
                }
                if startup_handshake_ms > 0
                    && !first_connection_seen
                    && accept_loop_started.elapsed().as_millis() >= startup_handshake_ms
                {
                    warn!(
                        startup_handshake_ms,
                        "daemon exiting on startup-handshake backstop: no client connected"
                    );
                    break None;
                }
                if last_sweep.elapsed().as_millis() >= client_sweep_ms {
                    sweep_dead_clients(&registry);
                    last_sweep = std::time::Instant::now();
                }
                // A daemon keeps running the code it started with. Once its
                // install is replaced or removed it steps aside, so the next
                // session starts a daemon from the current install (#2346).
                if let (Some(install), Some(every)) = (&options.install, options.install_check)
                    && last_install_check.elapsed() >= every
                {
                    last_install_check = std::time::Instant::now();
                    if install.changed() {
                        info!(
                            install = %install.path().display(),
                            "daemon exiting: its install was upgraded or removed"
                        );
                        break None;
                    }
                }
                let idle_ms = registry.millis_since_active();
                if idle_ms > max_idle_ms {
                    sweep_dead_clients(&registry);
                    if backstop_should_exit(&registry, is_process_alive) {
                        info!(idle_ms, max_idle_ms, "daemon exiting on max-idle backstop");
                        break None;
                    }
                }
                if registry.active_count() == 0 && idle_ms > idle_timeout_ms {
                    info!(idle_ms, idle_timeout_ms, "daemon idle-exit: no clients");
                    break None;
                }
                // Another process holds the file `writer.pid` names now, or it
                // stayed missing: this daemon is no longer the project's writer.
                if !writer_slot.still_held() {
                    warn!(
                        reason = %writer_slot.lost_reason().unwrap_or_default(),
                        "daemon exiting: it no longer holds the project's writer slot"
                    );
                    break None;
                }
                // The project or the state it is served from gone for the
                // grace period, a socket no client reaches, or another daemon
                // of the project named by the record: this daemon steps aside.
                // A record replaced under it (a pull over the ignored file, a
                // heal of a forged record) points clients and starters
                // elsewhere; it publishes its own again (see `self_check`).
                if let Some(reason) = self_check.tick(std::time::Instant::now()).await {
                    warn!(reason, "daemon exiting: it no longer serves this project");
                    break None;
                }
            }
        }
    };

    // Accepting has stopped (the loop exited and `listener` is dropped below with
    // this scope). Drain in the plan's order: signal the watcher and cancel every
    // queued/running lease loop, actively close every data session, wait for both
    // to finish within the bounded budget, remove the rendezvous this process owns,
    // and only then answer with the ACTUAL drain result.
    //
    // `begin_shutdown` deliberately does NOT join: a running sync can hold the
    // event-loop thread for a whole extraction pass, so joining here would block
    // past the budget and make the "incomplete drain" answer unreachable.
    lease_loops.cancel();
    if let Some(watcher) = &watcher {
        watcher.begin_shutdown();
    }
    let watcher_done = {
        let watcher = watcher.as_ref();
        move || watcher.is_none_or(codegraph_watch::ProjectWatcher::is_finished)
    };
    let drained =
        close_sessions_and_drain(watcher_done, &lease_loops, &registry, options.drain_budget).await;
    // Past the deadline the watcher thread is already cancelled and exits on its
    // own; detach it so no destructor re-introduces an unbounded join AFTER the
    // incomplete result was computed.
    match watcher {
        Some(watcher) if drained => watcher.stop(),
        Some(watcher) => watcher.detach(),
        None => {}
    }
    // Only this process's own rendezvous goes: a socket path that names
    // another entry now (a pull replaced the socket) is left alone, and only
    // the record, if it is still ours, is removed.
    #[cfg(unix)]
    let socket_ours = self_check.socket_still_bound();
    #[cfg(not(unix))]
    let socket_ours = true;
    if socket_ours {
        cleanup_owned_rendezvous(&pid_path, &socket_path, std::process::id());
    } else {
        cleanup_owned_lock(&pid_path, std::process::id());
    }
    if let Some(request) = pending_shutdown {
        if !drained {
            warn!(
                "daemon drain exceeded its bounded budget; reporting an INCOMPLETE drain so the \
                 caller fails closed"
            );
        }
        // The reply is written by the session task, which still owns its socket;
        // wait for it so this runtime is not torn down mid-write.
        if request.ack.send(drained).is_ok() {
            let _ = tokio::time::timeout(DRAIN_TIMEOUT, request.done).await;
        }
    }
    info!(project = %project_root.display(), "daemon stopped");
    // Dropping the listener removes whatever its path names. Once that is no
    // longer the socket it bound (removed above, or replaced), the path may
    // name a new daemon's socket by now; leave it.
    #[cfg(unix)]
    {
        let mut listener = listener;
        if !self_check.socket_still_bound() {
            listener.do_not_reclaim_name_on_drop();
        }
    }
    match stop_reason {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

/// Sample what is outstanding, signal every data session to close, then drain
/// within `budget`.
///
/// SAMPLING BEFORE THE SIGNAL IS LOAD-BEARING. The signalled sessions retire on
/// other tokio worker threads, so the first drain poll can already observe an
/// EMPTIED registry — and then report a COMPLETED drain for a budget that
/// permitted no waiting at all. A daemon must never report a drain it did not
/// perform, so the zero-budget answer is decided by the state AT THE SHUTDOWN
/// INSTANT, before any session can react, instead of by whichever thread the
/// scheduler happened to run next.
///
/// A nonzero budget keeps its previous semantics exactly: sessions are given the
/// whole budget to retire and the poll loop decides.
/// This is deliberately NOT an `async fn`: the body of one does not run until the
/// future is first polled, which would put the sample back on the scheduler's
/// timeline. Sampling here, then returning the drain future, makes the sample
/// happen at the CALL.
fn close_sessions_and_drain<'a>(
    watcher_done: impl Fn() -> bool + 'a,
    lease_loops: &'a codegraph_watch::SyncCancellation,
    registry: &'a SessionRegistry,
    budget: Duration,
) -> impl std::future::Future<Output = bool> + 'a {
    let idle_at_shutdown =
        watcher_done() && lease_loops.active_syncs() == 0 && registry.active_count() == 0;
    registry.close_all_sessions();
    async move {
        if budget.is_zero() {
            return idle_at_shutdown;
        }
        drain_watcher_loops_and_sessions(watcher_done, lease_loops, registry, budget).await
    }
}

/// Wait for the watcher's event loop to finish, every cancellation-aware lease
/// loop to exit, and every active session to close — all bounded by `budget` and
/// observed by POLLING, never by a blocking join. Returns whether all three
/// reached completion; `false` is reported to the caller as an INCOMPLETE drain
/// and never acknowledged as success.
async fn drain_watcher_loops_and_sessions(
    watcher_done: impl Fn() -> bool,
    lease_loops: &codegraph_watch::SyncCancellation,
    registry: &SessionRegistry,
    budget: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        if watcher_done() && lease_loops.active_syncs() == 0 && registry.active_count() == 0 {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(DRAIN_POLL_INTERVAL).await;
    }
}

fn sweep_dead_clients(registry: &SessionRegistry) {
    for id in registry.dead_session_ids(is_process_alive) {
        debug!(session = id, "sweeping session whose host pid is dead");
        registry.shutdown_session(id);
    }
}

/// #1200 max-idle-backstop decision, extracted for unit testing with an injected
/// liveness probe (mirrors `dead_session_ids`). The backstop exists only to reap
/// a PHANTOM client — one counted but gone whose socket-close was never
/// delivered. After the inactivity window, the daemon may exit only when NO
/// remaining client can be proven alive: every session is either gone (swept
/// already) or an unverifiable connection that announced no pid or host pid 0,
/// the phantom class the sweep cannot catch. One provably-alive client keeps the daemon up regardless
/// of how long it has been quiet, so a genuinely-live editor session that simply
/// has not queried in 30 min is never dropped to in-process mode.
fn backstop_should_exit(registry: &SessionRegistry, is_alive: impl Fn(u32) -> bool) -> bool {
    !registry.has_provably_alive_client(is_alive)
}

fn start_project_watcher(
    project_root: &Path,
    options: &DaemonOptions,
    lease_loops: &codegraph_watch::SyncCancellation,
) -> Option<codegraph_watch::ProjectWatcher> {
    let counter = Arc::new(AtomicUsize::new(0));
    // The watcher's scope comes from THIS project's own config (include/exclude,
    // debounce, enable flag, extension overrides), loaded from its resolved index
    // root — never from a process-global value or from whichever project the
    // launcher happened to start in. A config that cannot be read is reported and
    // the daemon keeps serving without a watcher rather than watching the wrong
    // scope.
    let mut watch_options = match codegraph_watch::watch_options_for_project(project_root) {
        Ok(watch_options) => watch_options,
        Err(err) => {
            warn!(error = %err, "daemon could not load project watch config");
            return None;
        }
    };
    // An explicit `--no-watch` (or `CODEGRAPH_NO_WATCH`) still wins over config.
    watch_options.no_watch = watch_options.no_watch || !options.watch;
    watch_options = watch_options.with_cancellation(lease_loops.clone());
    watch_options.on_sync_complete =
        Some(Arc::new(move |outcome: codegraph_watch::SyncOutcome| {
            let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
            // Report the watcher event batch even when startup catch-up won the
            // writer lease and already indexed it. `changed_paths` deliberately
            // remains the set this particular sync actually mutated.
            let tail = changed_paths_tail(&outcome.trigger_paths);
            // The subscriber prepends the RFC3339 timestamp; this daemon's stderr
            // is redirected to `.codegraph/daemon.log`, so events land there timed.
            info!(
                sync = n,
                files_reindexed = outcome.files_reindexed,
                files_removed = outcome.files_removed,
                "watcher sync #{n}: {} file(s) reindexed, {} removed{tail}",
                outcome.files_reindexed,
                outcome.files_removed,
            );
        }));
    watch_options.on_degraded = Some(Arc::new(|reason: String| {
        warn!(%reason, "file watcher degraded");
    }));
    watch_options.on_sync_error = Some(Arc::new(|reason: String| {
        warn!(%reason, "file watcher warning");
    }));
    match codegraph_watch::start_serve_watcher(project_root, watch_options) {
        Ok(watcher) => watcher,
        Err(err) => {
            warn!(error = %err, "daemon failed to start project watcher");
            None
        }
    }
}

/// Bounded inline file list ` — a, b`: first 10 paths, then ` (+N more)`, so a
/// large batch can never produce a multi-kilobyte log line. Empty when no paths.
fn changed_paths_tail(paths: &[String]) -> String {
    const MAX: usize = 10;
    if paths.is_empty() {
        return String::new();
    }
    let shown = paths
        .iter()
        .take(MAX)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    match paths.len().checked_sub(MAX) {
        Some(extra) if extra > 0 => format!(" — {shown} (+{extra} more)"),
        _ => format!(" — {shown}"),
    }
}

/// Spawn a ONE-SHOT background catch-up sync absorbing edits made while the
/// daemon was down (#905). Returns an `Arc<AtomicBool>` flipped `true` on
/// completion. Runs on a detached `std::thread`; the accept loop is never
/// blocked on it, so the first client's first tool call does not wait.
fn spawn_catch_up(
    project_root: &Path,
    lease_loops: &codegraph_watch::SyncCancellation,
) -> Arc<AtomicBool> {
    let done = Arc::new(AtomicBool::new(false));
    let thread_done = Arc::clone(&done);
    let root = project_root.to_path_buf();
    let cancel = lease_loops.clone();
    thread::spawn(move || {
        match codegraph_watch::sync_project_once_cancellable(&root, &cancel) {
            Ok(outcome) => {
                if let Some(notice) = outcome.unstorable_notice() {
                    warn!("daemon catch-up sync {notice}");
                }
                let changed = outcome.files_reindexed + outcome.files_removed;
                if changed > 0 {
                    info!(
                        changed,
                        "caught up {changed} file(s) changed since last run"
                    );
                }
            }
            Err(err) => warn!(error = %err, "daemon catch-up sync failed"),
        }
        thread_done.store(true, Ordering::SeqCst);
    });
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn resolve_ms_env_defaults_when_unset_or_empty() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let key = "CODEGRAPH_TEST_MS_UNSET";
        // SAFETY: guarded by ENV_LOCK; single-threaded within the guard.
        unsafe { std::env::remove_var(key) };
        assert_eq!(resolve_ms_env(key, 100, 10, 1000), 100);
        unsafe { std::env::set_var(key, "") };
        assert_eq!(resolve_ms_env(key, 100, 10, 1000), 100);
        unsafe { std::env::set_var(key, "not-a-number") };
        assert_eq!(resolve_ms_env(key, 100, 10, 1000), 100);
        unsafe { std::env::remove_var(key) };
    }

    #[test]
    fn resolve_ms_env_clamps_to_range() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let key = "CODEGRAPH_TEST_MS_CLAMP";
        // SAFETY: guarded by ENV_LOCK.
        unsafe { std::env::set_var(key, "5") };
        assert_eq!(resolve_ms_env(key, 100, 10, 1000), 10);
        unsafe { std::env::set_var(key, "9999") };
        assert_eq!(resolve_ms_env(key, 100, 10, 1000), 1000);
        unsafe { std::env::set_var(key, "500") };
        assert_eq!(resolve_ms_env(key, 100, 10, 1000), 500);
        unsafe { std::env::remove_var(key) };
    }

    #[test]
    fn idle_and_sweep_resolvers_return_clamped_defaults() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for key in [
            CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS,
            CODEGRAPH_DAEMON_MAX_IDLE_MS,
            CODEGRAPH_DAEMON_CLIENT_SWEEP_MS,
        ] {
            // SAFETY: guarded by ENV_LOCK.
            unsafe { std::env::remove_var(key) };
        }
        assert_eq!(resolve_idle_timeout_ms(), DEFAULT_IDLE_TIMEOUT_MS);
        assert_eq!(resolve_max_idle_ms(), DEFAULT_MAX_IDLE_MS);
        assert_eq!(resolve_client_sweep_ms(), DEFAULT_CLIENT_SWEEP_MS);
    }

    #[test]
    fn changed_paths_tail_formats_empty_short_and_overflow() {
        assert_eq!(changed_paths_tail(&[]), "");
        assert_eq!(
            changed_paths_tail(&["a.rs".to_string(), "b.rs".to_string()]),
            " — a.rs, b.rs"
        );
        let many: Vec<String> = (0..12).map(|i| format!("f{i}.rs")).collect();
        let tail = changed_paths_tail(&many);
        assert!(tail.starts_with(" — f0.rs, "));
        assert!(tail.ends_with("(+2 more)"), "overflow suffix: {tail}");
        let exactly_ten: Vec<String> = (0..10).map(|i| format!("f{i}.rs")).collect();
        assert!(!changed_paths_tail(&exactly_ten).contains("more"));
    }

    #[test]
    fn daemon_options_default_enables_mcp_and_watch() {
        let options = DaemonOptions::default();
        assert!(options.run_mcp);
        assert!(options.watch);
        assert_eq!(options.drain_budget, DRAIN_TIMEOUT);
        assert_eq!(options.parent_pid, None);
        assert_eq!(options.host_pid, None);
        assert_eq!(options.watchdog_interval, DEFAULT_WATCHDOG_INTERVAL);
    }

    #[tokio::test]
    async fn drain_reports_completion_only_when_loops_and_sessions_reach_zero() {
        let lease_loops = codegraph_watch::SyncCancellation::new();
        let registry = SessionRegistry::default();
        // Nothing outstanding: the drain completes.
        assert!(
            drain_watcher_loops_and_sessions(
                || true,
                &lease_loops,
                &registry,
                Duration::from_millis(50)
            )
            .await
        );

        // A still-open session keeps the drain INCOMPLETE, which is what must
        // travel to the caller as a refusal instead of a success acknowledgement.
        let session = registry.start_session();
        assert!(
            !drain_watcher_loops_and_sessions(
                || true,
                &lease_loops,
                &registry,
                Duration::from_millis(50)
            )
            .await,
            "an outstanding session must report an incomplete drain"
        );
        drop(session);
        assert!(
            drain_watcher_loops_and_sessions(
                || true,
                &lease_loops,
                &registry,
                Duration::from_millis(50)
            )
            .await
        );

        // An unfinished watcher ALONE also keeps the drain incomplete, and the wait
        // returns at its deadline instead of joining the event-loop thread.
        assert!(
            !drain_watcher_loops_and_sessions(
                || false,
                &lease_loops,
                &registry,
                Duration::from_millis(50)
            )
            .await,
            "an unfinished watcher event loop must report an incomplete drain"
        );
    }

    #[tokio::test]
    async fn a_zero_budget_answers_from_the_state_at_the_shutdown_instant() {
        let lease_loops = codegraph_watch::SyncCancellation::new();

        let idle = SessionRegistry::default();
        assert!(
            close_sessions_and_drain(|| true, &lease_loops, &idle, Duration::ZERO).await,
            "a zero budget with nothing outstanding completes"
        );

        // Retiring the session BEFORE the drain can poll is the exact interleaving
        // that used to answer `true`, so the guarantee must hold on that schedule.
        let racing = SessionRegistry::default();
        let leaving = racing.start_session();
        let answer = close_sessions_and_drain(|| true, &lease_loops, &racing, Duration::ZERO);
        drop(leaving);
        assert_eq!(racing.active_count(), 0, "the session retired first");
        assert!(
            !answer.await,
            "a session outstanding AT the shutdown instant must report an incomplete drain even \
             when it retires before the drain is polled"
        );

        let empty = SessionRegistry::default();
        assert!(
            !close_sessions_and_drain(|| false, &lease_loops, &empty, Duration::ZERO).await,
            "an unfinished watcher event loop at a zero budget is equally incomplete"
        );
    }

    #[test]
    fn backstop_exits_only_when_no_client_is_provably_alive() {
        let registry = SessionRegistry::default();
        // Empty registry: no provably-alive client, so the backstop may exit.
        assert!(backstop_should_exit(&registry, is_process_alive));

        // A no-pid (unverifiable phantom) session does NOT keep the daemon up.
        let phantom = registry.start_session();
        assert!(backstop_should_exit(&registry, |_| true));

        // A provably-alive client keeps the daemon up even at the max-idle window.
        let live = registry.start_session();
        registry.set_pid(live.session_id(), 1234);
        assert!(!backstop_should_exit(&registry, |pid| pid == 1234));

        // Once that client's pid is dead, the backstop may exit again.
        assert!(backstop_should_exit(&registry, |pid| pid != 1234));

        drop((phantom, live));
    }

    #[test]
    fn resolve_host_pid_reads_env_and_defaults_to_none() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: guarded by ENV_LOCK.
        unsafe { std::env::remove_var(CODEGRAPH_HOST_PPID) };
        assert_eq!(resolve_host_pid_from_env(), None);
        unsafe { std::env::set_var(CODEGRAPH_HOST_PPID, "4321") };
        assert_eq!(resolve_host_pid_from_env(), Some(4321));
        unsafe { std::env::set_var(CODEGRAPH_HOST_PPID, "not-a-pid") };
        assert_eq!(resolve_host_pid_from_env(), None);
        unsafe { std::env::set_var(CODEGRAPH_HOST_PPID, "0") };
        assert_eq!(resolve_host_pid_from_env(), None);
        unsafe { std::env::remove_var(CODEGRAPH_HOST_PPID) };
    }

    #[test]
    fn resolve_startup_handshake_timeout_parses_and_disables() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: guarded by ENV_LOCK.
        unsafe { std::env::remove_var(CODEGRAPH_STARTUP_HANDSHAKE_TIMEOUT_MS) };
        assert_eq!(
            resolve_startup_handshake_timeout_ms(),
            DEFAULT_STARTUP_HANDSHAKE_TIMEOUT_MS
        );
        unsafe { std::env::set_var(CODEGRAPH_STARTUP_HANDSHAKE_TIMEOUT_MS, "0") };
        assert_eq!(resolve_startup_handshake_timeout_ms(), 0);
        unsafe { std::env::set_var(CODEGRAPH_STARTUP_HANDSHAKE_TIMEOUT_MS, "1500") };
        assert_eq!(resolve_startup_handshake_timeout_ms(), 1500);
        unsafe { std::env::set_var(CODEGRAPH_STARTUP_HANDSHAKE_TIMEOUT_MS, "bogus") };
        assert_eq!(
            resolve_startup_handshake_timeout_ms(),
            DEFAULT_STARTUP_HANDSHAKE_TIMEOUT_MS
        );
        unsafe { std::env::remove_var(CODEGRAPH_STARTUP_HANDSHAKE_TIMEOUT_MS) };
    }

    #[cfg(unix)]
    #[test]
    fn socket_candidate_chain_puts_preferred_first_and_dedups() {
        let root = temp_root("candidate-chain");
        let preferred = socket_path_of(&root);
        let chain = socket_candidate_chain(&root, preferred.clone()).expect("resolve candidates");
        assert_eq!(chain[0], preferred);
        let mut deduped = chain.clone();
        deduped.sort();
        deduped.dedup();
        assert_eq!(deduped.len(), chain.len());
        let _ = fs::remove_dir_all(&root);
    }

    fn temp_root(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "cg-daemon-lifecycle-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        root.canonicalize().unwrap()
    }

    fn pid_path_of(root: &Path) -> PathBuf {
        daemon_pid_path(root).expect("resolve the v2 rendezvous pid path")
    }

    fn socket_path_of(root: &Path) -> PathBuf {
        daemon_socket_path(root).expect("resolve the v2 rendezvous socket identity")
    }

    fn create_rendezvous_dir(root: &Path) {
        fs::create_dir_all(paths::rendezvous_dir(root).expect("resolve rendezvous dir")).unwrap();
    }

    fn quiet_options() -> DaemonOptions {
        DaemonOptions {
            run_mcp: false,
            watch: false,
            ..DaemonOptions::default()
        }
    }

    #[test]
    fn start_or_attach_starts_a_daemon_and_handle_reports_state() {
        let root = temp_root("start");
        let started = start_or_attach(&root, quiet_options()).expect("start a fresh daemon");
        let StartOrAttach::Started(handle) = started else {
            panic!("a fresh project must start (not attach) a daemon");
        };
        assert!(!handle.socket_path().as_os_str().is_empty());
        assert_eq!(handle.active_sessions(), 0);
        handle.stop().expect("stop joins the accept thread cleanly");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn second_start_attaches_to_the_running_daemon() {
        let root = temp_root("attach");
        let started = start_or_attach(&root, quiet_options()).expect("first start");
        let StartOrAttach::Started(handle) = started else {
            panic!("first call must start the daemon");
        };

        match start_or_attach(&root, quiet_options()).expect("second call resolves") {
            StartOrAttach::Attached(client) => {
                assert!(
                    client.hello.get("codegraph").is_some(),
                    "hello carries version"
                );
            }
            StartOrAttach::Started(second) => {
                second.stop().ok();
                panic!("second call must attach to the live daemon, not start a new one");
            }
        }

        handle.stop().expect("stop the daemon");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn run_foreground_errors_when_a_daemon_already_serves() {
        let root = temp_root("foreground-busy");
        let started = start_or_attach(&root, quiet_options()).expect("start daemon");
        let StartOrAttach::Started(handle) = started else {
            panic!("expected a started daemon");
        };
        let err = run_foreground(&root, quiet_options())
            .expect_err("a second foreground serve must refuse when one is already running");
        assert!(
            err.to_string().contains("already running"),
            "unexpected error: {err}"
        );
        handle.stop().expect("stop the daemon");
        let _ = fs::remove_dir_all(&root);
    }

    /// A root the guard refuses gets no daemon: the gate never runs, and no
    /// pid record, writer slot or socket is published for it.
    #[test]
    fn a_refused_root_starts_no_daemon_and_runs_no_gate() {
        let root = temp_root("refused");
        let gate_ran = AtomicBool::new(false);
        let gate = |_: &Path| -> Result<StartupAuthorization> {
            gate_ran.store(true, Ordering::SeqCst);
            Ok(Box::new(()))
        };
        let error = start_or_attach_guarded(&root, quiet_options(), Some(&gate), |_| {
            Some("refused for this test".to_string())
        })
        .expect_err("a refused root must not start a daemon");
        let message = format!("{error:#}");
        assert!(
            message.contains("refusing to start a daemon")
                && message.contains("refused for this test"),
            "unexpected error: {message}"
        );
        assert!(!gate_ran.load(Ordering::SeqCst), "the gate ran");
        for published in [
            daemon_pid_path(&root).unwrap(),
            writer_pid_path(&root).unwrap(),
            paths::rendezvous_dir(&root).unwrap(),
        ] {
            assert!(
                !published.exists(),
                "{} exists for a refused root",
                published.display()
            );
        }

        let StartOrAttach::Started(handle) =
            start_or_attach_guarded(&root, quiet_options(), Some(&gate), |_| None)
                .expect("a root the guard lets through starts")
        else {
            panic!("a fresh project must start a daemon");
        };
        assert!(gate_ran.load(Ordering::SeqCst), "the gate did not run");
        handle.stop().expect("stop the daemon");
        let _ = fs::remove_dir_all(&root);
    }

    /// A folder the shared guard refuses whatever `HOME` is: a system folder
    /// on Unix (`/proc`, where nothing can be created), a UNC path on Windows.
    #[cfg(unix)]
    const REFUSED_WHATEVER_HOME_IS: &str = "/proc";
    #[cfg(windows)]
    const REFUSED_WHATEVER_HOME_IS: &str = r"\\127.0.0.1\cg-no-such-share\cg-unc-probe";

    /// The startup gate uses the shared guard, not only the gate it is given.
    #[test]
    fn the_startup_gate_uses_the_shared_guard() {
        let error = start_or_attach_gated(REFUSED_WHATEVER_HOME_IS, quiet_options(), None)
            .expect_err("a refused folder must not get a daemon");
        assert!(
            format!("{error:#}").starts_with("refusing to start a daemon for"),
            "unexpected error: {error:#}"
        );
    }

    #[test]
    fn handle_wait_returns_after_shutdown_and_reports_finished() {
        let root = temp_root("wait");
        let StartOrAttach::Started(handle) =
            start_or_attach(&root, quiet_options()).expect("start a fresh daemon")
        else {
            panic!("a fresh project must start a daemon");
        };
        assert!(
            !handle.is_finished(),
            "a just-started daemon is not finished"
        );
        handle.shutdown.store(true, Ordering::SeqCst);
        for _ in 0..200 {
            if handle.is_finished() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(handle.is_finished(), "loop must observe the shutdown flag");
        handle.wait().expect("wait joins the accept thread cleanly");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn start_or_attach_clears_a_stale_lock_with_a_dead_pid_and_restarts() {
        let root = temp_root("stale-dead");
        create_rendezvous_dir(&root);
        let mut dead_pid = 999_999u32;
        while is_process_alive(dead_pid) {
            dead_pid -= 1;
        }
        let pid_path = pid_path_of(&root);
        let stale = DaemonLockInfo {
            pid: dead_pid,
            version: env!("CARGO_PKG_VERSION").to_string(),
            socket_path: socket_path_of(&root),
            started_at: 1,
        };
        fs::write(&pid_path, encode_lock_info(&stale).unwrap()).unwrap();

        let started = start_or_attach(&root, quiet_options())
            .expect("a stale dead-pid lock must be cleared and a new daemon started");
        let StartOrAttach::Started(handle) = started else {
            panic!("a stale dead-pid lock must yield a freshly started daemon, not an attach");
        };
        assert_eq!(handle.active_sessions(), 0);
        handle.stop().expect("stop the recovered daemon");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn start_or_attach_clears_a_garbage_lock_without_info_and_restarts() {
        let root = temp_root("stale-garbage");
        create_rendezvous_dir(&root);
        let pid_path = pid_path_of(&root);
        fs::write(&pid_path, b"not-json-at-all").unwrap();

        let started = start_or_attach(&root, quiet_options())
            .expect("an undecodable lock must be cleared and a new daemon started");
        let StartOrAttach::Started(handle) = started else {
            panic!("an undecodable lock must yield a freshly started daemon");
        };
        handle.stop().expect("stop the recovered daemon");
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn bind_with_fallback_binds_the_preferred_socket_first() {
        let root = temp_root("bind-fallback");
        create_rendezvous_dir(&root);
        let preferred = socket_path_of(&root);
        let (_listener, bound) =
            bind_with_fallback(&root, preferred.clone(), &[]).expect("preferred socket must bind");
        assert_eq!(bound, preferred, "the preferred candidate binds first");
        #[cfg(unix)]
        if let Some(stale) = Rendezvous::from_socket_path(&bound).cleanup_path() {
            let _ = fs::remove_file(stale);
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_rendezvous_nobody_binds_accepts_nothing() {
        let root = temp_root("accepts-dead");
        assert!(!rendezvous_accepts(&socket_path_of(&root)));
        assert!(!rendezvous_accepts(Path::new("")));
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_bound_rendezvous_accepts() {
        let root = temp_root("accepts-bound");
        create_rendezvous_dir(&root);
        let (_listener, bound) = bind_with_fallback(&root, socket_path_of(&root), &[])
            .expect("the preferred socket binds");
        assert!(
            rendezvous_accepts(&bound),
            "a bound rendezvous is found, by file on Unix and by connecting on Windows"
        );
        #[cfg(unix)]
        if let Some(stale) = Rendezvous::from_socket_path(&bound).cleanup_path() {
            let _ = fs::remove_file(stale);
        }
        let _ = fs::remove_dir_all(&root);
    }

    /// Nobody listens for a project while each candidate has no entry or
    /// refuses a connection; a listener at any one of them, the tmp one here,
    /// counts. The project sits under `/tmp`, so both candidates exist
    /// wherever `TMPDIR` points.
    #[cfg(unix)]
    #[test]
    fn nobody_listens_for_a_project_until_any_candidate_listens() {
        let root = Path::new("/tmp").join(format!(
            "cg-nobody-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        create_rendezvous_dir(&root);
        let (in_root, tmp) = in_root_and_tmp_candidates(&root);
        let none = nobody_listens(&root);
        drop(std::os::unix::net::UnixListener::bind(&in_root).unwrap());
        let dead = nobody_listens(&root);
        let listener = std::os::unix::net::UnixListener::bind(&tmp).unwrap();
        let listened = !nobody_listens(&root);
        drop(listener);
        let _ = fs::remove_file(&tmp);
        let _ = fs::remove_dir_all(&root);
        assert!(none, "no candidate has an entry");
        assert!(dead, "a socket nobody listens on");
        assert!(listened, "a listener at the tmp candidate was missed");
    }

    #[test]
    fn attach_to_a_dead_socket_path_errors() {
        let root = temp_root("attach-dead");
        let socket = socket_path_of(&root);
        let err = attach_to_daemon(&socket).expect_err("attaching to an unbound socket must fail");
        assert!(
            err.to_string().contains("connecting to daemon socket"),
            "unexpected error: {err}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    fn socket_inode(path: &Path) -> Option<u64> {
        use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
        fs::symlink_metadata(path)
            .ok()
            .filter(|metadata| metadata.file_type().is_socket())
            .map(|metadata| metadata.ino())
    }

    /// A project under `/tmp/cgl-<pid>-<seq>`, short enough on every Unix for
    /// the in-root socket candidate to fit whatever `TMPDIR` is (macOS runners
    /// have a long one, and canonicalize `/tmp` to `/private/tmp`). Fails with
    /// the path when the in-root socket is still not the chosen identity.
    #[cfg(unix)]
    fn short_root() -> PathBuf {
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = Path::new("/tmp").join(format!("cgl-{}-{seq}", std::process::id()));
        // A directory left by an earlier process that had the same pid.
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let in_root = paths::index_paths(&root).unwrap().daemon_socket();
        assert_eq!(
            socket_path_of(&root),
            in_root,
            "precondition: the in-root socket fits the POSIX limit: {}",
            in_root.display()
        );
        root
    }

    /// What a start confirms dead at `socket` before its claim: the
    /// production window, slept for real.
    #[cfg(unix)]
    fn confirmed_by_a_start(socket: &Path) -> Vec<transport::ConfirmedDead> {
        transport::confirm_dead_socket(socket, transport::DEAD_SOCKET_WINDOW, thread::sleep)
            .into_iter()
            .collect()
    }

    /// The in-root and tmp socket candidates; the test project comes from
    /// [`short_root`], so its path is short enough for both.
    #[cfg(unix)]
    fn in_root_and_tmp_candidates(root: &Path) -> (PathBuf, PathBuf) {
        let candidates = paths::daemon_socket_candidates(root).expect("resolve candidates");
        let [in_root, tmp] = candidates.as_slice() else {
            panic!("precondition: an in-root and a tmp candidate: {candidates:?}");
        };
        (in_root.clone(), tmp.clone())
    }

    /// A start that wins the pid claim but finds the writer lock held never
    /// bound a socket, so it must not remove the one the live daemon serves on.
    /// In-process the writer lock refuses a second handle just as it refuses
    /// another process, and the record names this pid, as a claim would.
    #[cfg(unix)]
    #[test]
    fn a_writer_lock_loser_leaves_the_live_socket_alone() {
        let root = temp_root("writer-loser");
        let StartOrAttach::Started(handle) =
            start_or_attach(&root, quiet_options()).expect("start daemon A")
        else {
            panic!("a fresh project must start a daemon");
        };
        let socket = handle.socket_path().to_path_buf();
        let inode = socket_inode(&socket).expect("daemon A's socket is bound");

        let err = start_with_lock(
            root.clone(),
            pid_path_of(&root),
            socket.clone(),
            quiet_options(),
            None,
            &[],
        )
        .expect_err("a start that finds the writer lock held must fail");
        assert!(
            err.to_string().contains("writer lock held"),
            "unexpected error: {err}"
        );
        assert_eq!(
            socket_inode(&socket),
            Some(inode),
            "the writer-lock loser removed daemon A's socket"
        );
        attach_to_daemon(&socket).expect("daemon A still accepts connections");

        handle.stop().expect("stop daemon A");
        let _ = fs::remove_dir_all(&root);
    }

    /// A socket that still accepts connections is never replaced: the bind
    /// reports the listener and tries no other candidate.
    #[cfg(unix)]
    #[tokio::test]
    async fn bind_with_fallback_never_replaces_a_live_listener() {
        let root = short_root();
        create_rendezvous_dir(&root);
        let (in_root, tmp) = in_root_and_tmp_candidates(&root);
        let live = std::os::unix::net::UnixListener::bind(&in_root).expect("bind a live socket");
        let inode = socket_inode(&in_root).expect("the live socket is bound");

        let confirmed = confirmed_by_a_start(&in_root);
        let result = bind_with_fallback(&root, in_root.clone(), &confirmed);
        let bound = result.as_ref().map(|(_, bound)| bound.clone());
        assert!(
            matches!(&result, Err(err) if err.to_string().contains("already listening")),
            "binding over a live listener must fail, got {bound:?}"
        );
        assert_eq!(
            socket_inode(&in_root),
            Some(inode),
            "the live listener's socket was replaced"
        );
        std::os::unix::net::UnixStream::connect(&in_root)
            .expect("the live listener still accepts connections");
        assert!(
            fs::symlink_metadata(&tmp).is_err(),
            "no other candidate is bound"
        );
        drop(result);
        drop(live);
        let _ = fs::remove_dir_all(&root);
    }

    /// A socket file nobody listens on is stale: it is replaced and the in-root
    /// candidate bound.
    #[cfg(unix)]
    #[tokio::test]
    async fn bind_with_fallback_replaces_a_dead_socket() {
        let root = short_root();
        create_rendezvous_dir(&root);
        let (in_root, _) = in_root_and_tmp_candidates(&root);
        drop(std::os::unix::net::UnixListener::bind(&in_root).expect("bind a socket"));
        assert!(
            socket_inode(&in_root).is_some(),
            "precondition: a dead socket"
        );

        let confirmed = confirmed_by_a_start(&in_root);
        let (_listener, bound) = bind_with_fallback(&root, in_root.clone(), &confirmed)
            .expect("a dead socket is replaced");
        assert_eq!(bound, in_root);
        let _ = fs::remove_file(&bound);
        let _ = fs::remove_dir_all(&root);
    }

    /// The window of Unix other than Linux and Android, injected so a start
    /// probes and sleeps the same on every platform.
    #[cfg(unix)]
    const FIVE_PROBES: DeadSocketWindow = DeadSocketWindow {
        probes: 5,
        interval: Duration::from_millis(250),
    };

    /// Fails when the record at `pid_path` names this process: a start that
    /// sleeps then holds its claim.
    #[cfg(unix)]
    fn assert_no_claim_held(pid_path: &Path) {
        let record = fs::read_to_string(pid_path)
            .ok()
            .and_then(|raw| decode_lock_info(&raw));
        assert!(
            record.is_none_or(|info| info.pid != std::process::id()),
            "a sleep came while this process held the claim"
        );
    }

    /// A socket the start did not confirm dead before its claim is never
    /// removed under it, dead though it is: the bind reports a listener.
    #[cfg(unix)]
    #[tokio::test]
    async fn bind_never_removes_a_socket_it_did_not_confirm() {
        let root = temp_root("bind-unconfirmed");
        create_rendezvous_dir(&root);
        let socket = socket_path_of(&root);
        drop(std::os::unix::net::UnixListener::bind(&socket).expect("bind a socket"));
        let inode = socket_inode(&socket).expect("precondition: a dead socket");

        let result = bind_with_fallback(&root, socket.clone(), &[]);
        let refused = matches!(&result, Err(err) if err.to_string().contains("already listening"));
        let bound = result.map(|(_, bound)| bound).ok();
        let kept = socket_inode(&socket);
        let _ = fs::remove_file(&socket);
        let _ = fs::remove_dir_all(&root);
        assert!(
            refused,
            "a socket nobody confirmed dead was replaced; bound {bound:?}"
        );
        assert_eq!(kept, Some(inode), "the unconfirmed socket was removed");
    }

    /// A socket that replaced the one the start confirmed dead is not that
    /// socket: the bind reports a listener and leaves it.
    #[cfg(unix)]
    #[tokio::test]
    async fn bind_keeps_a_socket_replaced_after_its_confirmation() {
        let root = temp_root("bind-replaced");
        create_rendezvous_dir(&root);
        let socket = socket_path_of(&root);
        drop(std::os::unix::net::UnixListener::bind(&socket).expect("bind a socket"));
        let confirmed = confirmed_by_a_start(&socket);
        assert_eq!(
            confirmed.len(),
            1,
            "precondition: the dead socket is confirmed"
        );
        // Moved aside, the confirmed socket's inode stays taken, so the new
        // socket cannot reuse it.
        let moved = socket.with_extension("moved");
        fs::rename(&socket, &moved).unwrap();
        drop(std::os::unix::net::UnixListener::bind(&socket).expect("bind another socket"));
        let replacement = socket_inode(&socket).expect("the replacement is a socket");

        let result = bind_with_fallback(&root, socket.clone(), &confirmed);
        let refused = matches!(&result, Err(err) if err.to_string().contains("already listening"));
        let bound = result.map(|(_, bound)| bound).ok();
        let kept = socket_inode(&socket);
        let _ = fs::remove_file(&socket);
        let _ = fs::remove_file(&moved);
        let _ = fs::remove_dir_all(&root);
        assert!(
            refused,
            "a socket that replaced the confirmed one was replaced; bound {bound:?}"
        );
        assert_eq!(
            kept,
            Some(replacement),
            "a socket that replaced the confirmed one was removed"
        );
    }

    /// A start with no record confirms the dead socket at its candidate before
    /// it claims, sleeping only then, and binds a new socket in its place.
    #[cfg(unix)]
    #[test]
    fn a_start_confirms_before_its_claim() {
        let root = temp_root("start-confirms");
        create_rendezvous_dir(&root);
        let pid_path = pid_path_of(&root);
        let socket = socket_path_of(&root);
        drop(std::os::unix::net::UnixListener::bind(&socket).expect("bind a socket"));
        let dead = socket_inode(&socket).expect("precondition: a dead socket");
        // A second link, where one to a socket can be made, keeps the dead
        // socket's inode taken, so the daemon's socket cannot reuse it.
        let kept = socket.with_extension("kept");
        let _ = fs::hard_link(&socket, &kept);

        let mut slept = Vec::new();
        let outcome =
            start_or_attach_gated_with(&root, quiet_options(), None, FIVE_PROBES, |pause| {
                assert_no_claim_held(&pid_path);
                slept.push(pause);
            });
        let StartOrAttach::Started(handle) = outcome.expect("a start over a dead socket") else {
            panic!("a project with no record must start a daemon");
        };
        let bound = handle.socket_path().to_path_buf();
        let inode = socket_inode(&bound);
        let answers = attach_to_daemon(&bound).is_ok();
        handle.stop().expect("stop the daemon");
        let _ = fs::remove_file(&kept);
        let _ = fs::remove_dir_all(&root);
        assert_eq!(
            slept,
            [Duration::from_millis(250); 4],
            "the dead socket's window ran once, before the claim"
        );
        assert_eq!(bound, socket, "the daemon binds where the dead socket was");
        assert!(
            inode.is_some_and(|inode| inode != dead),
            "the daemon's socket is not a new one"
        );
        assert!(answers, "the daemon does not answer at its socket");
    }

    /// A crash's residue, a dead pid's record and its socket, costs one
    /// window: the first claim finds the record and clears it, the second
    /// claims and binds, and the socket confirmed before the first claim is
    /// not confirmed again.
    #[cfg(unix)]
    #[test]
    fn a_start_confirms_a_crash_residue_once() {
        let root = temp_root("start-residue");
        create_rendezvous_dir(&root);
        let pid_path = pid_path_of(&root);
        let socket = socket_path_of(&root);
        let mut dead_pid = 999_999u32;
        while is_process_alive(dead_pid) {
            dead_pid -= 1;
        }
        let residue = DaemonLockInfo {
            pid: dead_pid,
            version: env!("CARGO_PKG_VERSION").to_string(),
            socket_path: socket.clone(),
            started_at: 1,
        };
        fs::write(&pid_path, encode_lock_info(&residue).unwrap()).unwrap();
        drop(std::os::unix::net::UnixListener::bind(&socket).expect("bind a socket"));

        let attempts = AtomicUsize::new(0);
        let count_attempts = |_: &Path| -> Result<StartupAuthorization> {
            attempts.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(()))
        };
        let gate: StartupGate<'_> = &count_attempts;
        let mut slept = Vec::new();
        let outcome =
            start_or_attach_gated_with(&root, quiet_options(), Some(gate), FIVE_PROBES, |pause| {
                assert_no_claim_held(&pid_path);
                slept.push(pause);
            });
        let StartOrAttach::Started(handle) = outcome.expect("a start over a crash's residue")
        else {
            panic!("a crash's residue must yield a freshly started daemon");
        };
        handle.stop().expect("stop the daemon");
        let _ = fs::remove_dir_all(&root);
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            2,
            "the first claim clears the residue's record, the second binds"
        );
        assert_eq!(
            slept,
            [Duration::from_millis(250); 4],
            "the residue's socket was confirmed dead more than once"
        );
    }

    /// A link at the in-root socket path, dangling here, is never a live
    /// daemon's socket: the link itself is removed and the daemon binds and
    /// records the in-root candidate, not the tmp one.
    #[cfg(unix)]
    #[test]
    fn a_link_at_the_in_root_socket_path_is_replaced() {
        let root = short_root();
        create_rendezvous_dir(&root);
        let (in_root, _) = in_root_and_tmp_candidates(&root);
        std::os::unix::fs::symlink(root.join("nowhere.sock"), &in_root).unwrap();

        let StartOrAttach::Started(handle) =
            start_or_attach(&root, quiet_options()).expect("start a daemon")
        else {
            panic!("a fresh project must start a daemon");
        };
        let bound = handle.socket_path().to_path_buf();
        let recorded = decode_lock_info(&fs::read_to_string(pid_path_of(&root)).unwrap())
            .expect("the daemon's record")
            .socket_path;
        handle.stop().expect("stop the daemon");
        assert_eq!(bound, in_root, "the daemon must bind the in-root candidate");
        assert_eq!(recorded, in_root, "the record must name the in-root socket");
        let _ = fs::remove_dir_all(&root);
    }

    /// A running daemon whose record is replaced by a forged one (a dead pid,
    /// the default socket) publishes its own record again within a few ticks,
    /// and its socket keeps accepting connections.
    #[test]
    fn a_running_daemon_republishes_a_replaced_record() {
        let root = temp_root("republish");
        let StartOrAttach::Started(handle) =
            start_or_attach(&root, quiet_options()).expect("start a daemon")
        else {
            panic!("a fresh project must start a daemon");
        };
        let pid_path = pid_path_of(&root);
        let own = fs::read(&pid_path).expect("the daemon's record");
        let mut dead_pid = 999_999u32;
        while is_process_alive(dead_pid) {
            dead_pid -= 1;
        }
        let forged = DaemonLockInfo {
            pid: dead_pid,
            version: env!("CARGO_PKG_VERSION").to_string(),
            socket_path: socket_path_of(&root),
            started_at: 1,
        };
        let tmp = pid_path.with_extension("forged");
        fs::write(&tmp, encode_lock_info(&forged).unwrap()).unwrap();
        fs::rename(&tmp, &pid_path).unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while fs::read(&pid_path).ok().as_ref() != Some(&own)
            && std::time::Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(25));
        }
        let republished = fs::read(&pid_path).ok();
        attach_to_daemon(handle.socket_path()).expect("the daemon still accepts connections");
        handle.stop().expect("stop the daemon");
        assert_eq!(
            republished,
            Some(own),
            "the daemon must publish its own record again"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
