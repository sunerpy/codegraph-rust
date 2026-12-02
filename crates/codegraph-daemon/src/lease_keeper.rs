//! Keep a stdio session attached to its project's shared daemon (upstream #2293).
//!
//! A cold-start `serve --mcp` answers its handshake direct and spawns the shared
//! daemon fire-and-forget. That session holds no writer and runs no watcher: the
//! daemon is what keeps its index live, and a daemon with no client idle-exits
//! after `CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS`. The keeper retains a passive lease
//! once the daemon's socket is up, so the daemon lives as long as the session.
//! When the lease stops being live (the daemon crashed, was replaced, or the
//! index was re-created) it starts or re-attaches a daemon with backoff:
//! `CODEGRAPH_DAEMON_RETRY_MS` (default 5000, `0` disables retrying), doubling
//! up to `CODEGRAPH_DAEMON_RETRY_MAX_MS` (default 300000).
//!
//! A rendezvous whose process is not proven to be this user's daemon for the
//! project is never attached again: the keeper instead asks the session to
//! take the writer slot in-process, at most [`IN_PROCESS_WRITER_TRIES`] times
//! on the same backoff (a daemon just spawned holds the slot until it fails to
//! bind and exits), and the session serves reads without auto-sync if it never
//! gets the slot.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::Result;
use codegraph_mcp::ProjectService as _;
use tracing::{debug, info};

use crate::install::InstallIdentity;
use crate::project_service::{
    ProjectDaemonLease, attach_project_daemon_passive, retain_project_daemon_passive,
};

/// Env var name: milliseconds a stdio session waits before starting or
/// re-attaching the shared daemon after its lease was lost (default 5000).
/// `0` turns retrying off. Mirrors upstream.
pub const CODEGRAPH_DAEMON_RETRY_MS: &str = "CODEGRAPH_DAEMON_RETRY_MS";

/// Env var name: the cap the retry delay doubles up to (default 300000).
pub const CODEGRAPH_DAEMON_RETRY_MAX_MS: &str = "CODEGRAPH_DAEMON_RETRY_MAX_MS";

const DEFAULT_DAEMON_RETRY_MS: u64 = 5_000;
const DEFAULT_DAEMON_RETRY_MAX_MS: u64 = 300_000;

/// How many times a session whose daemon rendezvous is unproven tries to take
/// the writer slot itself.
pub const IN_PROCESS_WRITER_TRIES: u32 = 3;

/// The stderr notice of a session that serves reads while another process owns
/// the project's writer slot (upstream's `readOnlyFallback`).
pub const READ_ONLY_SESSION_NOTICE: &str = "Serving reads in-process without auto-sync";

/// The stderr line of a session that does not attach because the process at
/// its project's daemon rendezvous is not proven to be this user's daemon for
/// the project.
pub const UNPROVEN_RENDEZVOUS_NOTICE: &str = "The process at this project's daemon rendezvous is \
     not proven to run as this user for this project; serving in-process.";

/// What a session's attempt to take the writer slot in-process came to.
pub enum InProcessWriter {
    /// This process took the writer slot and runs the project's watcher and
    /// catch-up; the value holds them until the session ends.
    Started(Box<dyn Send>),
    /// The slot stays with another process, for the reason given.
    NotTaken(String),
}

/// How often a held lease is checked for liveness. The check reads the daemon's
/// pid record and stats the index database, so it is cheap.
const LEASE_LIVENESS_POLL: Duration = Duration::from_millis(500);

/// Backoff for re-attaching the shared daemon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DaemonRetryPolicy {
    base: Duration,
    max: Duration,
}

impl DaemonRetryPolicy {
    /// Read [`CODEGRAPH_DAEMON_RETRY_MS`] and [`CODEGRAPH_DAEMON_RETRY_MAX_MS`].
    #[must_use]
    pub fn from_env() -> Self {
        let base = parse_delay_ms(
            std::env::var(CODEGRAPH_DAEMON_RETRY_MS).ok().as_deref(),
            DEFAULT_DAEMON_RETRY_MS,
        );
        let max = parse_delay_ms(
            std::env::var(CODEGRAPH_DAEMON_RETRY_MAX_MS).ok().as_deref(),
            DEFAULT_DAEMON_RETRY_MAX_MS,
        );
        Self::from_millis(base, max)
    }

    /// A policy starting at `base_ms` and doubling up to `max_ms`; the cap is
    /// never below the base.
    #[must_use]
    pub fn from_millis(base_ms: u64, max_ms: u64) -> Self {
        Self {
            base: Duration::from_millis(base_ms),
            max: Duration::from_millis(max_ms.max(base_ms)),
        }
    }

    /// Whether a lost or failed lease is retried at all.
    #[must_use]
    pub fn retries(&self) -> bool {
        !self.base.is_zero()
    }

    fn next(&self, delay: Duration) -> Duration {
        delay.saturating_mul(2).min(self.max)
    }
}

/// A non-negative millisecond value; unset, empty, malformed or negative gives
/// `fallback`, and a fraction is truncated (upstream `parseDelayMs`).
fn parse_delay_ms(raw: Option<&str>, fallback: u64) -> u64 {
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return fallback;
    };
    if let Ok(millis) = raw.parse::<u64>() {
        return millis;
    }
    match raw.parse::<f64>() {
        // `as` saturates, so an out-of-range value becomes u64::MAX.
        Ok(millis) if millis.is_finite() && millis >= 0.0 => millis.floor() as u64,
        _ => fallback,
    }
}

/// How the keeper asks for a lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attach {
    /// This process has just spawned the daemon: wait for its socket and never
    /// start a second one.
    JustSpawned,
    /// Start a daemon when no live one owns the project, then attach.
    StartIfAbsent,
}

/// Keeps a passive daemon lease for as long as it is alive; dropping it stops
/// the background thread at its next wait.
#[derive(Debug)]
pub struct SessionLeaseKeeper {
    _stop: mpsc::Sender<()>,
}

/// Keep this session attached to the daemon it has just spawned for
/// `project_root`, and start or re-attach one with backoff whenever the lease
/// is lost. Once the rendezvous turns out unproven, `in_process` is asked
/// instead, up to [`IN_PROCESS_WRITER_TRIES`] times, to take the writer slot
/// for this process. The work runs on a background thread; the returned keeper
/// must stay alive for the session, and it holds what `in_process` started.
#[must_use]
pub fn keep_session_attached(
    project_root: PathBuf,
    no_watch: bool,
    in_process: impl FnMut() -> InProcessWriter + Send + 'static,
) -> SessionLeaseKeeper {
    let (stop, stopped) = mpsc::channel::<()>();
    let policy = DaemonRetryPolicy::from_env();
    // The install this session runs. Once it is replaced or removed, the
    // session runs replaced code and must not start daemons for the project.
    let install = InstallIdentity::current();
    let spawned = std::thread::Builder::new()
        .name("codegraph-daemon-lease".to_string())
        .spawn(move || {
            run_keeper(
                policy,
                LEASE_LIVENESS_POLL,
                |attach| -> Result<ProjectDaemonLease> {
                    match attach {
                        Attach::JustSpawned => attach_project_daemon_passive(&project_root),
                        Attach::StartIfAbsent => {
                            retain_project_daemon_passive(&project_root, no_watch)
                        }
                    }
                },
                ProjectDaemonLease::is_live,
                |delay| wait_unless_stopped(&stopped, delay),
                || own_install_unchanged(install.as_ref()),
                in_process,
            );
        });
    if let Err(error) = spawned {
        debug!(%error, "could not start the daemon lease keeper; the session serves without one");
    }
    SessionLeaseKeeper { _stop: stop }
}

/// Whether this session may still start or re-attach daemons: false once its
/// own install was upgraded or removed (upstream #2346), which it reports once.
fn own_install_unchanged(install: Option<&InstallIdentity>) -> bool {
    if install.is_some_and(InstallIdentity::changed) {
        // stdout carries JSON-RPC only; MCP hosts log stderr.
        eprintln!(
            "[CodeGraph MCP] This session's CodeGraph install was upgraded or removed; it keeps \
             serving reads, but restart the session to use the current install."
        );
        return false;
    }
    true
}

/// Wait `delay`; `false` once the keeper was dropped.
fn wait_unless_stopped(stopped: &mpsc::Receiver<()>, delay: Duration) -> bool {
    matches!(
        stopped.recv_timeout(delay),
        Err(mpsc::RecvTimeoutError::Timeout)
    )
}

/// The keeper loop, with every effect injected so the backoff is unit-testable:
/// `attach` acquires a lease, `is_live` checks a held one, `wait` sleeps for
/// the given delay and returns `false` when the keeper should stop,
/// `may_retry` is asked before every retry, and `in_process` takes the writer
/// slot once the rendezvous is unproven.
fn run_keeper<L>(
    policy: DaemonRetryPolicy,
    liveness_poll: Duration,
    mut attach: impl FnMut(Attach) -> Result<L>,
    is_live: impl Fn(&L) -> bool,
    mut wait: impl FnMut(Duration) -> bool,
    mut may_retry: impl FnMut() -> bool,
    in_process: impl FnMut() -> InProcessWriter,
) {
    let mut mode = Attach::JustSpawned;
    let mut delay = policy.base;
    loop {
        match attach(mode) {
            Ok(lease) => {
                debug!(?mode, "retained a passive lease on the shared daemon");
                delay = policy.base;
                loop {
                    if !wait(liveness_poll) {
                        return;
                    }
                    if !is_live(&lease) {
                        break;
                    }
                }
                drop(lease);
                if policy.retries() {
                    info!(
                        retry_in_ms = delay.as_millis(),
                        "shared daemon lease lost; starting or re-attaching a daemon"
                    );
                } else {
                    info!("shared daemon lease lost; retrying is disabled");
                }
            }
            // Asking again will not change who listens there, and nothing may
            // be sent to it or started against it: serve in-process instead.
            Err(error) if crate::is_unproven(&error) => {
                info!(?mode, error = %format!("{error:#}"), "the daemon rendezvous is unproven");
                // stdout carries JSON-RPC only; MCP hosts log stderr.
                eprintln!("[CodeGraph MCP] {UNPROVEN_RENDEZVOUS_NOTICE}");
                return run_in_process(policy, liveness_poll, wait, may_retry, in_process);
            }
            Err(error) => {
                debug!(?mode, error = %format!("{error:#}"), "no shared daemon lease");
            }
        }
        if !policy.retries() || !wait(delay) || !may_retry() {
            return;
        }
        delay = policy.next(delay);
        mode = Attach::StartIfAbsent;
    }
}

/// Take the writer slot for this process, at most [`IN_PROCESS_WRITER_TRIES`]
/// times on the keeper's backoff, and hold what that started until the keeper
/// stops; a slot that stays taken leaves the session read-only, which it says
/// once.
fn run_in_process(
    policy: DaemonRetryPolicy,
    liveness_poll: Duration,
    mut wait: impl FnMut(Duration) -> bool,
    mut may_retry: impl FnMut() -> bool,
    mut in_process: impl FnMut() -> InProcessWriter,
) {
    let mut delay = policy.base;
    for attempt in 1..=IN_PROCESS_WRITER_TRIES {
        match in_process() {
            InProcessWriter::Started(held) => {
                info!(attempt, "took the project's writer slot in-process");
                while wait(liveness_poll) {}
                drop(held);
                return;
            }
            InProcessWriter::NotTaken(reason) if attempt == IN_PROCESS_WRITER_TRIES => {
                info!(%reason, "the writer slot stayed taken; the session serves reads only");
                eprintln!("[CodeGraph MCP] {READ_ONLY_SESSION_NOTICE}: {reason}.");
                return;
            }
            InProcessWriter::NotTaken(reason) => {
                debug!(attempt, %reason, "the writer slot is taken");
            }
        }
        if !wait(delay) || !may_retry() {
            return;
        }
        delay = policy.next(delay);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use anyhow::anyhow;

    use super::*;

    const POLL: Duration = Duration::from_millis(500);

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    /// One scripted attach result: `Some(n)` is a lease that stays live for
    /// `n` liveness polls, `None` a failed attach.
    struct Script {
        attaches: RefCell<Vec<Option<u32>>>,
        modes: RefCell<Vec<Attach>>,
        waits: RefCell<Vec<Duration>>,
        polls_left: Cell<u32>,
        max_waits: usize,
        may_retry: Cell<bool>,
        /// Whether a failed attach found an unproven rendezvous.
        unproven: Cell<bool>,
        /// Scripted in-process writer tries: `true` takes the slot.
        writer: RefCell<Vec<bool>>,
        writer_tries: Cell<u32>,
    }

    impl Script {
        fn new(attaches: Vec<Option<u32>>, max_waits: usize) -> Self {
            Self {
                attaches: RefCell::new(attaches.into_iter().rev().collect()),
                modes: RefCell::new(Vec::new()),
                waits: RefCell::new(Vec::new()),
                polls_left: Cell::new(0),
                max_waits,
                may_retry: Cell::new(true),
                unproven: Cell::new(false),
                writer: RefCell::new(Vec::new()),
                writer_tries: Cell::new(0),
            }
        }

        fn unproven_then_writer(mut self, tries: Vec<bool>) -> Self {
            self.unproven = Cell::new(true);
            self.writer = RefCell::new(tries.into_iter().rev().collect());
            self
        }

        fn run(&self, policy: DaemonRetryPolicy) {
            run_keeper(
                policy,
                POLL,
                |mode| {
                    self.modes.borrow_mut().push(mode);
                    match self.attaches.borrow_mut().pop() {
                        Some(Some(live_polls)) => {
                            self.polls_left.set(live_polls);
                            Ok(())
                        }
                        Some(None) | None if self.unproven.get() => Err(anyhow::Error::new(
                            crate::ConnectError::Unproven("another user".to_string()),
                        )
                        .context("connecting to daemon socket")),
                        Some(None) | None => Err(anyhow!("no daemon")),
                    }
                },
                |()| {
                    let left = self.polls_left.get();
                    self.polls_left.set(left.saturating_sub(1));
                    left > 0
                },
                |delay| {
                    let mut waits = self.waits.borrow_mut();
                    waits.push(delay);
                    waits.len() < self.max_waits
                },
                || self.may_retry.get(),
                || {
                    self.writer_tries.set(self.writer_tries.get() + 1);
                    if self.writer.borrow_mut().pop() == Some(true) {
                        InProcessWriter::Started(Box::new(()))
                    } else {
                        InProcessWriter::NotTaken("held by the daemon".to_string())
                    }
                },
            );
        }

        fn retry_waits(&self) -> Vec<Duration> {
            self.waits
                .borrow()
                .iter()
                .copied()
                .filter(|&delay| delay != POLL)
                .collect()
        }
    }

    #[test]
    fn retry_delay_doubles_up_to_the_cap() {
        let script = Script::new(vec![None, None, None, None, None], 5);
        script.run(DaemonRetryPolicy::from_millis(5_000, 15_000));
        assert_eq!(
            script.retry_waits(),
            [ms(5_000), ms(10_000), ms(15_000), ms(15_000), ms(15_000)]
        );
    }

    #[test]
    fn first_attach_never_starts_a_daemon_and_later_ones_may() {
        // Stops on the fourth wait, while the third attach's lease is held.
        let script = Script::new(vec![None, None, Some(9)], 4);
        script.run(DaemonRetryPolicy::from_millis(5_000, 300_000));
        assert_eq!(
            *script.modes.borrow(),
            [
                Attach::JustSpawned,
                Attach::StartIfAbsent,
                Attach::StartIfAbsent
            ]
        );
    }

    #[test]
    fn a_lost_lease_is_retried_from_the_base_delay() {
        // Fails twice (5 s, 10 s), holds a lease for two polls, loses it, then
        // the next retry waits the base delay again rather than 20 s.
        let script = Script::new(vec![None, None, Some(2), None], 8);
        script.run(DaemonRetryPolicy::from_millis(5_000, 300_000));
        assert_eq!(
            *script.waits.borrow(),
            [
                ms(5_000),
                ms(10_000),
                POLL,
                POLL,
                POLL,
                ms(5_000),
                ms(10_000),
                ms(20_000)
            ]
        );
    }

    #[test]
    fn zero_retry_delay_attaches_once_and_never_retries() {
        let failed = Script::new(vec![None, Some(9)], 10);
        failed.run(DaemonRetryPolicy::from_millis(0, 300_000));
        assert_eq!(*failed.modes.borrow(), [Attach::JustSpawned]);
        assert!(failed.waits.borrow().is_empty());

        let lost = Script::new(vec![Some(1), Some(9)], 10);
        lost.run(DaemonRetryPolicy::from_millis(0, 300_000));
        assert_eq!(*lost.modes.borrow(), [Attach::JustSpawned]);
        assert_eq!(*lost.waits.borrow(), [POLL, POLL]);
    }

    #[test]
    fn a_stop_request_ends_the_keeper_while_a_lease_is_held() {
        let script = Script::new(vec![Some(u32::MAX)], 3);
        script.run(DaemonRetryPolicy::from_millis(5_000, 300_000));
        assert_eq!(*script.modes.borrow(), [Attach::JustSpawned]);
        assert_eq!(*script.waits.borrow(), [POLL, POLL, POLL]);
    }

    #[test]
    fn a_session_whose_install_changed_never_retries() {
        // The first attach fails; the retry is refused, so no daemon is started.
        let script = Script::new(vec![None, Some(9)], 10);
        script.may_retry.set(false);
        script.run(DaemonRetryPolicy::from_millis(5_000, 300_000));
        assert_eq!(*script.modes.borrow(), [Attach::JustSpawned]);
        assert_eq!(*script.waits.borrow(), [ms(5_000)]);
    }

    #[test]
    fn an_unproven_rendezvous_is_not_attached_again_and_the_slot_is_taken_in_process() {
        // The second try takes the slot; the keeper then only holds it.
        let script = Script::new(vec![None, Some(9)], 6).unproven_then_writer(vec![false, true]);
        script.run(DaemonRetryPolicy::from_millis(5_000, 300_000));
        assert_eq!(*script.modes.borrow(), [Attach::JustSpawned]);
        assert_eq!(script.writer_tries.get(), 2);
        assert_eq!(
            *script.waits.borrow(),
            [ms(5_000), POLL, POLL, POLL, POLL, POLL]
        );
    }

    #[test]
    fn an_unproven_rendezvous_tries_the_writer_slot_three_times_on_the_backoff() {
        let script =
            Script::new(vec![None], 10).unproven_then_writer(vec![false, false, false, true]);
        script.run(DaemonRetryPolicy::from_millis(5_000, 300_000));
        assert_eq!(*script.modes.borrow(), [Attach::JustSpawned]);
        assert_eq!(script.writer_tries.get(), IN_PROCESS_WRITER_TRIES);
        assert_eq!(*script.waits.borrow(), [ms(5_000), ms(10_000)]);
    }

    #[test]
    fn an_unproven_rendezvous_after_a_lost_lease_is_handled_alike() {
        let script = Script::new(vec![Some(1), None], 10).unproven_then_writer(vec![true]);
        script.run(DaemonRetryPolicy::from_millis(5_000, 300_000));
        assert_eq!(
            *script.modes.borrow(),
            [Attach::JustSpawned, Attach::StartIfAbsent]
        );
        assert_eq!(script.writer_tries.get(), 1);
    }

    #[test]
    fn unproven_is_told_apart_from_other_attach_failures() {
        let unproven = anyhow::Error::new(crate::ConnectError::Unproven("x".to_string()))
            .context("connecting")
            .context("retaining");
        assert!(crate::is_unproven(&unproven));
        let refused = anyhow::Error::new(crate::ConnectError::Io(std::io::Error::from(
            std::io::ErrorKind::ConnectionRefused,
        )))
        .context("connecting");
        assert!(!crate::is_unproven(&refused));
        assert!(!crate::is_unproven(&anyhow!("no daemon")));
    }

    #[test]
    fn dropping_the_keeper_stops_its_waits() {
        let (stop, stopped) = mpsc::channel::<()>();
        assert!(wait_unless_stopped(&stopped, ms(1)));
        drop(stop);
        assert!(!wait_unless_stopped(&stopped, ms(60_000)));
    }

    #[test]
    fn delay_values_parse_like_upstream() {
        assert_eq!(parse_delay_ms(None, 5_000), 5_000);
        assert_eq!(parse_delay_ms(Some(""), 5_000), 5_000);
        assert_eq!(parse_delay_ms(Some("  "), 5_000), 5_000);
        assert_eq!(parse_delay_ms(Some("0"), 5_000), 0);
        assert_eq!(parse_delay_ms(Some("250"), 5_000), 250);
        assert_eq!(parse_delay_ms(Some("1500.9"), 5_000), 1_500);
        assert_eq!(parse_delay_ms(Some("-1"), 5_000), 5_000);
        assert_eq!(parse_delay_ms(Some("soon"), 5_000), 5_000);
        assert_eq!(parse_delay_ms(Some("NaN"), 5_000), 5_000);
    }

    #[test]
    fn the_cap_is_never_below_the_base() {
        let policy = DaemonRetryPolicy::from_millis(10_000, 1_000);
        assert_eq!(policy.next(ms(10_000)), ms(10_000));
        assert!(policy.retries());
        assert!(!DaemonRetryPolicy::from_millis(0, 1_000).retries());
    }
}
