use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tracing::debug;

use codegraph_core::managed_file::create_fresh;
use codegraph_core::source_file::{STATE_READ_LIMIT, read_regular_file_nofollow};

use crate::paths::{daemon_pid_path, daemon_socket_path, own_rendezvous, rendezvous_dir};
use crate::process::is_process_alive;
use crate::process_identity::{
    self, CommandLine, HolderKind, ProcessDescription, ServerRole, classify,
};
use crate::transport::ConnectError;

/// Write a temp record that is about to be renamed over `daemon.pid`. Its name
/// is predictable, so whatever already holds it (a link a repository planted,
/// dangling or not) is replaced by a fresh file rather than written through.
fn write_temp_record(tmp: &Path, payload: impl AsRef<[u8]>) -> io::Result<()> {
    create_fresh(tmp)?.write_all(payload.as_ref())
}

const EMPTY_RETRY_DELAY: Duration = Duration::from_millis(20);

/// Waits between retries of a pid-file replace on Windows, doubling to a cap:
/// eight attempts wait about 1.6s in all, well inside a launcher's connect
/// window (upstream #2053, #1773). Windows refuses to replace a file another
/// process holds open without sharing deletion — an antivirus scan, an indexer
/// — for a moment, and for longer on a loaded machine.
const LOCK_REPLACE_RETRY_DELAYS_MS: [u64; 7] = [25, 50, 100, 200, 400, 400, 400];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DaemonLockInfo {
    pub pid: u32,
    pub version: String,
    pub socket_path: PathBuf,
    pub started_at: u128,
}

#[derive(Debug)]
pub enum AcquireResult {
    Acquired {
        pid_path: PathBuf,
        info: DaemonLockInfo,
    },
    Taken {
        pid_path: PathBuf,
        existing: Option<DaemonLockInfo>,
    },
}

pub fn encode_lock_info(info: &DaemonLockInfo) -> Result<String> {
    Ok(format!("{}\n", serde_json::to_string_pretty(info)?))
}

pub fn decode_lock_info(raw: &str) -> Option<DaemonLockInfo> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(info) = serde_json::from_str::<DaemonLockInfo>(trimmed) {
        return Some(info);
    }
    trimmed
        .parse::<u32>()
        .ok()
        .filter(|pid| *pid > 0)
        .map(|pid| DaemonLockInfo {
            pid,
            version: "unknown".to_string(),
            socket_path: PathBuf::new(),
            started_at: 0,
        })
}

pub fn try_acquire_daemon_lock(project_root: &Path) -> Result<AcquireResult> {
    let pid_path = daemon_pid_path(project_root)?;
    let dir = rendezvous_dir(project_root)?;
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;

    let info = this_daemon_record(&daemon_socket_path(project_root)?);

    // Port of upstream mcp/daemon.ts:393-412: write a complete private temp
    // pidfile, then atomically claim the final path by renaming the temp over a
    // freshly created (create_new) placeholder. Renaming the fully-written temp
    // means a concurrent reader never observes an empty or partial lock record.
    let payload = encode_lock_info(&info)?;
    let tmp = pid_path.with_extension(format!("pid.{}.tmp", process::id()));
    write_temp_record(&tmp, &payload)
        .with_context(|| format!("writing temp daemon lock {}", tmp.display()))?;

    let acquired = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&pid_path)
    {
        Ok(placeholder) => {
            drop(placeholder);
            replace_owned_lock(
                &pid_path,
                &tmp,
                "",
                is_transient_sharing_violation,
                |from, to| fs::rename(from, to),
                thread::sleep,
            )
            .with_context(|| format!("publishing daemon lock {}", pid_path.display()))?;
            true
        }
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(&tmp);
            false
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            return Err(err).with_context(|| format!("claiming {}", pid_path.display()));
        }
    };

    if acquired {
        return Ok(AcquireResult::Acquired { pid_path, info });
    }

    let existing = read_pid_record_tolerant(&pid_path).info().cloned();
    Ok(AcquireResult::Taken { pid_path, existing })
}

/// Rewrite the lock's recorded `socket_path` to `socket_path` (`f83a1ec`),
/// preserving pid/version/started_at. The daemon calls this after bind-fallback
/// selects a socket other than the one recorded at acquire time, so the client
/// reading the lock attaches to the socket the daemon actually bound.
pub fn rewrite_lock_socket_path(pid_path: &Path, socket_path: &Path) -> Result<DaemonLockInfo> {
    let (raw, mut info) = match read_pid_record(pid_path) {
        PidRecord::Record { raw, info } if info.pid == process::id() => (raw, info),
        other => anyhow::bail!(
            "daemon lock {} is not this daemon's record: {other:?}",
            pid_path.display()
        ),
    };
    info.socket_path = socket_path.to_path_buf();
    // A complete temp record renamed over the lock, so a reader never sees a
    // truncated one, and only while the lock still holds the record read above.
    let tmp = pid_path.with_extension(format!("pid.{}.bound", process::id()));
    write_temp_record(&tmp, &encode_lock_info(&info)?)
        .with_context(|| format!("writing temp daemon lock {}", tmp.display()))?;
    replace_owned_lock(
        pid_path,
        &tmp,
        &raw,
        is_transient_sharing_violation,
        |from, to| fs::rename(from, to),
        thread::sleep,
    )
    .with_context(|| format!("rewriting daemon lock {}", pid_path.display()))?;
    Ok(info)
}

/// The record this process publishes as a daemon bound at `socket_path`,
/// started now.
pub(crate) fn this_daemon_record(socket_path: &Path) -> DaemonLockInfo {
    DaemonLockInfo {
        pid: process::id(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        socket_path: socket_path.to_path_buf(),
        started_at: now_millis(),
    }
}

/// Publish `own`, the record of this live daemon, again when `pid_path` no
/// longer holds a record of a live daemon: the entry is missing, is no record
/// (a link, another kind of entry, or invalid bytes), or names a dead pid —
/// what [`clear_stale_daemon_lock`] would remove. A complete temp record is
/// renamed over the entry, so a link or FIFO there is replaced, not followed.
///
/// Nothing is written while the record names this process or another live
/// pid, while a claim's placeholder is in flight or the entry cannot be read,
/// or once `tombstone` (an interrupted `uninit`) exists. Returns whether the
/// record was published.
pub(crate) fn reassert_own_record(pid_path: &Path, own: &DaemonLockInfo, tombstone: &Path) -> bool {
    let stale = match read_pid_record(pid_path) {
        PidRecord::Missing | PidRecord::NotRegular | PidRecord::Invalid => true,
        PidRecord::Record { info, .. } => {
            info.pid != own.pid && !(info.pid > 0 && is_process_alive(info.pid))
        }
        PidRecord::Empty | PidRecord::Unreadable => false,
    };
    if !stale || fs::symlink_metadata(tombstone).is_ok() {
        return false;
    }
    publish_own_record(pid_path, own)
}

/// Publish `own` over the record at `pid_path` while the entry is still
/// `judged`: a record a judgement of this daemon found naming no other daemon
/// of the project ([`owner_besides_this_daemon`]). Nothing is written once the
/// entry changed since, or once `tombstone` exists. Returns whether the record
/// was published.
pub(crate) fn republish_over(
    pid_path: &Path,
    own: &DaemonLockInfo,
    tombstone: &Path,
    judged: &PidRecord,
) -> bool {
    if read_pid_record(pid_path) != *judged || fs::symlink_metadata(tombstone).is_ok() {
        return false;
    }
    publish_own_record(pid_path, own)
}

/// Rename a complete temp record of `own` over `pid_path`: a link or FIFO
/// there is replaced, not followed.
fn publish_own_record(pid_path: &Path, own: &DaemonLockInfo) -> bool {
    let Ok(payload) = encode_lock_info(own) else {
        return false;
    };
    let tmp = pid_path.with_extension(format!("pid.{}.reassert", process::id()));
    let published = write_temp_record(&tmp, &payload).is_ok() && fs::rename(&tmp, pid_path).is_ok();
    if !published {
        let _ = fs::remove_file(&tmp);
    }
    published
}

/// Replace `pid_path` with the fully written `tmp` while `pid_path` still holds
/// `expected`. A transient failure (`is_transient`) is retried per
/// [`LOCK_REPLACE_RETRY_DELAYS_MS`], re-checking ownership before every
/// attempt, so a retry never replaces a record whose owner changed meanwhile;
/// any other failure aborts at once. `tmp` is removed unless it was renamed.
fn replace_owned_lock(
    pid_path: &Path,
    tmp: &Path,
    expected: &str,
    is_transient: impl Fn(&std::io::Error) -> bool,
    mut rename: impl FnMut(&Path, &Path) -> std::io::Result<()>,
    mut wait: impl FnMut(Duration),
) -> Result<()> {
    let outcome = (|| {
        let mut delays = LOCK_REPLACE_RETRY_DELAYS_MS.iter();
        loop {
            // Read as a record is read: a link or any error is a lost claim.
            let current = read_regular_file_nofollow(pid_path, STATE_READ_LIMIT);
            if !current.is_ok_and(|bytes| bytes == expected.as_bytes()) {
                anyhow::bail!("lost daemon lock ownership of {}", pid_path.display());
            }
            match rename(tmp, pid_path) {
                Ok(()) => return Ok(()),
                Err(error) if is_transient(&error) => match delays.next() {
                    Some(delay) => wait(Duration::from_millis(*delay)),
                    None => return Err(error.into()),
                },
                Err(error) => return Err(error.into()),
            }
        }
    })();
    let _ = fs::remove_file(tmp);
    outcome
}

/// A Windows sharing failure another process's open handle causes:
/// `ERROR_ACCESS_DENIED`, `ERROR_SHARING_VIOLATION` or `ERROR_LOCK_VIOLATION`.
/// Never transient elsewhere.
fn is_transient_sharing_violation(error: &std::io::Error) -> bool {
    cfg!(windows) && matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

pub fn clear_stale_daemon_lock(pid_path: &Path, expected_dead_pid: Option<u32>) -> bool {
    // Port of upstream mcp/daemon.ts:453-481: compare-and-delete the
    // pidfile only after re-reading it, and never remove a lock held by a live pid.
    match read_pid_record_tolerant(pid_path) {
        PidRecord::Missing => return true,
        // An empty pidfile is an in-flight publish (create_new placeholder before
        // the rename lands); treat as live, never delete on empty.
        PidRecord::Unreadable | PidRecord::Empty => return false,
        // No daemon's record: the entry itself goes, never what a link names.
        // A directory cannot be removed this way and stays.
        PidRecord::NotRegular | PidRecord::Invalid => {}
        PidRecord::Record { info, .. } => {
            if expected_dead_pid.is_some_and(|pid| pid != info.pid) {
                return false;
            }
            if info.pid > 0 && is_process_alive(info.pid) {
                return false;
            }
        }
    }
    fs::remove_file(pid_path).is_ok()
}

/// Clear `project_root`'s daemon record when [`daemon_owner`] finds it stale:
/// `true` once no record is left (there was none, or it was removed). An
/// unresolvable index root is reported as "not cleared" rather than
/// reconstructing a rendezvous path.
pub fn unlock_project(project_root: &Path) -> bool {
    match daemon_owner(project_root) {
        Ok(DaemonOwner::Absent) => true,
        Ok(DaemonOwner::Stale(stale)) => stale.clear(),
        _ => false,
    }
}

/// The mutation boundaries of [`clear_stale_daemon_socket`], exposed only so a
/// test can drive a competing daemon start at an exact point with no timing
/// assumption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StaleHealCheckpoint {
    /// The stale (dead/absent-owner) pid record is gone and NOTHING is claimed:
    /// the namespace is momentarily unowned and open to any starter. The socket
    /// has not been touched.
    StaleRecordCleared,
    /// The window that confirms the socket dead is over, whatever it found,
    /// and still NOTHING is claimed. The socket has not been touched.
    SocketConfirmed,
    /// This cleaner WON the heal claim — its own pid record is published, so
    /// every starter now reports `Taken`. The socket has not been touched.
    HealClaimHeld,
    /// The socket confirmed dead is gone, if it was; the heal claim is STILL
    /// published and still ours.
    SocketRemoved,
}

/// Self-heal a project's stale daemon artifacts after a failed attach (Fix A):
/// clears the pid lock AND removes the leftover `daemon.sock` at the RECORDED
/// (fallback-aware) socket path, so the next `serve --mcp` spawns a fresh daemon
/// instead of re-attaching to a dead socket that never answers. The recorded
/// path counts only when it is one of this project's own candidates, and the
/// socket goes only when nobody listens on it: a record naming a dead pid may
/// have replaced the record of a daemon that still serves on that socket.
///
/// Gated on the owner: returns `false` and touches nothing unless
/// [`daemon_owner`] finds the record stale or absent, so a record naming a
/// daemon that answers, a process that may be one, or a daemon still starting
/// is never removed.
///
/// OWNERSHIP IS LOAD-BEARING — this cleaner unlinks a socket it did not bind, so
/// it must first BECOME the namespace's owner. The published pid record IS the
/// single-instance exclusion token ([`try_acquire_daemon_lock`] claims it with
/// `create_new`, and a daemon only ever binds after that claim succeeds). An
/// earlier revision cleared the stale record and THEN unlinked, holding no token
/// in between: a replacement daemon could legitimately claim the freed record and
/// bind the same path, and this unlink then destroyed the LIVE replacement's
/// socket — leaving a record naming a live daemon with no socket, which the
/// liveness gate makes unhealable. Merely swapping the two deletions does not fix
/// that, because an unlink performed while owning nothing is unsafe in either
/// order.
///
/// So the sequence is confirm, claim, then clean, and the unlink is conditional
/// on WINNING the claim:
///
/// 1. read the RECORDED socket (the record is the only place a fallback path is
///    written down; a path that is not one of the project's candidates names
///    no socket to remove), then remove the stale record — owner-gated, so a
///    live owner's namespace is never entered;
/// 2. confirm the socket dead while holding NOTHING
///    ([`crate::transport::confirm_dead_socket`]): the entry itself must be a
///    socket that keeps its device and inode and refuses every probe of a
///    window. Outside Linux and Android a live listener whose accept backlog
///    is full refuses a connect too, so there the window takes about a second,
///    and a claim held across it would keep every starter waiting that long.
///    A start that claims and binds meanwhile replaces the entry, which ends
///    the window, and holds the record that step 3 then fails to claim;
/// 3. re-claim the pid record via [`try_acquire_daemon_lock`], i.e. with the very
///    same `create_new` token a starter uses. LOSING this claim means a
///    replacement (or a competing cleaner) now owns the namespace, so this cleaner
///    returns `false` and touches NOTHING — that is what closes the race rather
///    than narrowing it;
/// 4. unlink the socket while the claim excludes every starter, so no process
///    can have bound that path in the meantime, and only when it is still the
///    socket step 2 confirmed (same device and inode) and refuses one more
///    connect ([`crate::transport::remove_confirmed_dead`]); nothing sleeps
///    under the claim;
/// 5. release the claim last, re-corroborated against our own pid
///    ([`cleanup_owned_lock`]).
///
/// An ABSENT pid record is treated as an unowned namespace when no daemon of the
/// project answers: step 3 then claims it, so the socket is still only ever
/// removed under a held claim. A crash mid-heal leaves a record naming this
/// now-dead process and no socket — exactly the self-healing residue the next
/// heal clears.
///
/// On Windows the recorded "socket path" is a bare namespaced pipe name rather
/// than a filesystem entry, so steps 2 and 4 do nothing (a pipe disappears with
/// its owning process); steps 1, 3 and 5 operate on the real pid file and are
/// what carry the exclusion there.
pub fn clear_stale_daemon_socket(project_root: &Path) -> bool {
    clear_stale_daemon_socket_with(
        project_root,
        crate::transport::DEAD_SOCKET_WINDOW,
        thread::sleep,
        |_| {},
    )
}

fn clear_stale_daemon_socket_with(
    project_root: &Path,
    window: crate::transport::DeadSocketWindow,
    mut sleep: impl FnMut(Duration),
    mut checkpoint: impl FnMut(StaleHealCheckpoint),
) -> bool {
    let Ok(pid_path) = daemon_pid_path(project_root) else {
        return false;
    };
    // Read the recorded socket BEFORE the stale record goes away: the record is
    // the only place a bind-fallback path is written down.
    let Ok(socket_path) = stale_socket_target(project_root, &read_pid_record_tolerant(&pid_path))
    else {
        return false;
    };
    // Owner gate: only proceed once no daemon of the project answers and the
    // record is proven stale (then removed) or absent.
    let cleared = match daemon_owner(project_root) {
        Ok(DaemonOwner::Absent) => true,
        Ok(DaemonOwner::Stale(stale)) => stale.clear(),
        _ => false,
    };
    if !cleared {
        return false;
    }
    checkpoint(StaleHealCheckpoint::StaleRecordCleared);

    // A record replaced under a live daemon names a dead pid while that daemon
    // still serves on the socket, so the socket must prove dead itself: over a
    // window of probes that may sleep, so before any claim. Windows has no
    // socket file to remove.
    #[cfg(unix)]
    let confirmed = socket_path
        .as_deref()
        .and_then(|path| crate::transport::confirm_dead_socket(path, window, &mut sleep));
    #[cfg(not(unix))]
    let _ = (socket_path, window, &mut sleep);
    checkpoint(StaleHealCheckpoint::SocketConfirmed);

    // Become the owner before deleting anything in the namespace. A lost claim
    // means somebody else owns it now; their socket is not ours to unlink.
    let claim_pid = match try_acquire_daemon_lock(project_root) {
        Ok(AcquireResult::Acquired { info, .. }) => info.pid,
        Ok(AcquireResult::Taken { .. }) => {
            debug!(
                pid_path = %pid_path.display(),
                "daemon rendezvous was re-claimed while healing; leaving its record and socket intact"
            );
            return false;
        }
        Err(err) => {
            debug!(
                pid_path = %pid_path.display(), error = %err,
                "could not claim the daemon rendezvous for healing; leaving it untouched"
            );
            return false;
        }
    };
    checkpoint(StaleHealCheckpoint::HealClaimHeld);

    // Under the claim no starter can have bound this path. The socket goes only
    // when it is still the one confirmed dead and refuses once more; nothing
    // waits here.
    #[cfg(unix)]
    if let Some(confirmed) = &confirmed {
        let _ = crate::transport::remove_confirmed_dead(confirmed);
    }
    checkpoint(StaleHealCheckpoint::SocketRemoved);

    // Release the claim last, re-corroborated against our pid.
    cleanup_owned_lock(&pid_path, claim_pid)
}

/// The socket the heal may remove for `record`: the recorded socket when it is
/// one of this project's own candidates, nothing when the record names any
/// other path, and the default socket when there is no decoded record or it
/// records no socket (a legacy plain-pid lock).
fn stale_socket_target(project_root: &Path, record: &PidRecord) -> Result<Option<PathBuf>> {
    match record.info() {
        Some(info) if !info.socket_path.as_os_str().is_empty() => {
            recorded_own_rendezvous(project_root, Some(info))
        }
        _ => daemon_socket_path(project_root).map(Some),
    }
}

/// Whether the published pid record currently names `pid`.
fn record_names(pid_path: &Path, pid: u32) -> bool {
    read_pid_record_tolerant(pid_path)
        .info()
        .is_some_and(|info| info.pid == pid)
}

pub(crate) fn cleanup_owned_lock(pid_path: &Path, pid: u32) -> bool {
    let owned = record_names(pid_path, pid);
    if owned {
        let _ = fs::remove_file(pid_path);
    }
    owned
}

/// What a `daemon.pid` entry is. A daemon publishes its record only as a
/// regular file it wrote and renamed into place, so a link (dangling or not,
/// wherever it points) or any other kind of entry is no daemon's record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PidRecord {
    /// No entry at the path.
    Missing,
    /// A link, FIFO, device, socket or directory.
    NotRegular,
    /// A regular file that could not be read (an I/O error, or nothing to
    /// read without waiting).
    Unreadable,
    /// Only whitespace: a claim's `create_new` placeholder whose record has
    /// not been renamed over it yet.
    Empty,
    /// A regular file no daemon wrote: larger than [`STATE_READ_LIMIT`], not
    /// UTF-8, or not a lock record.
    Invalid,
    /// A decoded record.
    Record { raw: String, info: DaemonLockInfo },
}

impl PidRecord {
    /// The decoded record, if this is one.
    #[must_use]
    pub fn info(&self) -> Option<&DaemonLockInfo> {
        match self {
            Self::Record { info, .. } => Some(info),
            _ => None,
        }
    }

    /// The record, if the pid it names is alive: the one liveness test for a
    /// daemon owner.
    #[must_use]
    pub fn live_owner(&self) -> Option<&DaemonLockInfo> {
        self.info()
            .filter(|info| info.pid > 0 && is_process_alive(info.pid))
    }
}

/// Read and classify `pid_path` once, never following a link and never
/// reading more than [`STATE_READ_LIMIT`]. Nothing is removed here.
pub fn read_pid_record(pid_path: &Path) -> PidRecord {
    let bytes = match read_regular_file_nofollow(pid_path, STATE_READ_LIMIT) {
        Ok(bytes) => bytes,
        Err(err) => return classify_read_error(pid_path, &err),
    };
    let Ok(raw) = String::from_utf8(bytes) else {
        return PidRecord::Invalid;
    };
    if raw.trim().is_empty() {
        return PidRecord::Empty;
    }
    match decode_lock_info(&raw) {
        Some(info) => PidRecord::Record { raw, info },
        None => PidRecord::Invalid,
    }
}

/// The class of an entry the nofollow read refused or failed on. A refused
/// entry and a read error both surface as `InvalidInput` (a pseudo file
/// answers some reads with EINVAL), so the entry's own `lstat` decides which.
fn classify_read_error(pid_path: &Path, err: &std::io::Error) -> PidRecord {
    match err.kind() {
        ErrorKind::NotFound => PidRecord::Missing,
        ErrorKind::FileTooLarge => PidRecord::Invalid,
        _ => match fs::symlink_metadata(pid_path) {
            Err(lstat) if lstat.kind() == ErrorKind::NotFound => PidRecord::Missing,
            Ok(entry) if !is_plain_regular_file(&entry) => PidRecord::NotRegular,
            _ => PidRecord::Unreadable,
        },
    }
}

/// A regular file in its own right: not a link and, on Windows, not a
/// reparse point.
fn is_plain_regular_file(entry: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        entry.file_type().is_file() && entry.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
    }
    #[cfg(not(windows))]
    {
        entry.file_type().is_file()
    }
}

/// [`read_pid_record`], read once more after [`EMPTY_RETRY_DELAY`] when the
/// first read finds a claim's placeholder.
pub(crate) fn read_pid_record_tolerant(pid_path: &Path) -> PidRecord {
    match read_pid_record(pid_path) {
        PidRecord::Empty => {
            thread::sleep(EMPTY_RETRY_DELAY);
            read_pid_record(pid_path)
        }
        other => other,
    }
}

/// The live daemon that owns `project_root`'s rendezvous, per its record.
#[must_use]
pub fn live_daemon_owner(project_root: &Path) -> Option<DaemonLockInfo> {
    let pid_path = daemon_pid_path(project_root).ok()?;
    read_pid_record_tolerant(&pid_path).live_owner().cloned()
}

/// How long one rendezvous candidate gets to answer [`daemon_owner`] with a
/// daemon hello.
const OWNER_HELLO_BUDGET: Duration = Duration::from_millis(500);

/// How long [`daemon_owner`] spends asking candidates in all: no more
/// candidates are asked than this many [`OWNER_HELLO_BUDGET`]s fit in.
const OWNER_HELLO_TOTAL: Duration = Duration::from_secs(2);

/// A record published at most this long ago (in milliseconds) is a daemon's
/// that may still be starting.
const STARTING_WITHIN_MS: u128 = 10_000;

/// A record dated at most this far (in milliseconds) after now still counts
/// as just published; one dated later never does.
const STARTING_AHEAD_MS: u128 = 1_000;

/// How much of what a process runs a message quotes, in characters.
const RUNS_QUOTE_LIMIT: usize = 200;

/// Who owns a project's daemon rendezvous, as [`daemon_owner`] judged it from
/// the record, what answers at the project's rendezvous, and what the OS says
/// the recorded process runs. Only [`DaemonOwner::Stale`] may be cleared,
/// through [`StaleRecord::clear`]; a daemon may be started only for it and for
/// [`DaemonOwner::Absent`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DaemonOwner {
    /// A daemon of this user for this project answered at `socket`, one of
    /// its rendezvous candidates, as `pid` by its hello. The record may name
    /// another pid or another socket (it is out of date), or be gone, so a
    /// client attaches at `socket`.
    Live { pid: u32, socket: PathBuf },
    /// The rendezvous a client of this project connects to is held by a
    /// process not proven to be this user's daemon for it: it runs as another
    /// user, or its hello names another project.
    Unproven { reason: String },
    /// No daemon answered; the record names the live process `pid`, and a
    /// live writer holds the project's writer slot: a daemon still starting,
    /// or a direct session.
    Busy { pid: u32 },
    /// No daemon answered; the record was published moments ago by `pid`, or
    /// is a claim's placeholder (`None`) whose record is not in place yet.
    Starting { pid: Option<u32> },
    /// No daemon answered, and the record names a live process that runs a
    /// CodeGraph server that did not start after the record was published,
    /// or that the OS does not describe. The record stays.
    Unresponsive(UnresponsiveOwner),
    /// The record names no daemon: its pid is dead, it runs another program
    /// or a CodeGraph server that started after the record was published, or
    /// the entry is no record at all.
    Stale(StaleRecord),
    /// The record is a regular file that cannot be read. It stays.
    Unreadable { pid_path: PathBuf },
    /// No record, and no daemon answered.
    Absent,
}

impl DaemonOwner {
    /// The rendezvous a [`Self::Live`] daemon answered at.
    #[must_use]
    pub fn live_socket(&self) -> Option<&Path> {
        match self {
            Self::Live { socket, .. } => Some(socket),
            _ => None,
        }
    }

    /// Whether a daemon of the project may be running or about to: every
    /// verdict but [`Self::Stale`] and [`Self::Absent`], the only two under
    /// which a new daemon may start.
    #[must_use]
    pub fn may_be_running(&self) -> bool {
        !matches!(self, Self::Stale(_) | Self::Absent)
    }
}

/// A live process a project's record names that answered no hello, and runs
/// a CodeGraph server or could not be identified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnresponsiveOwner {
    /// The process the record names.
    pub pid: u32,
    /// [`HolderKind::CodeGraphServer`] or [`HolderKind::Unknown`].
    pub kind: HolderKind,
    /// What the OS says the process runs, printable, when it said anything.
    pub runs: Option<String>,
    /// The record.
    pub pid_path: PathBuf,
}

impl UnresponsiveOwner {
    /// What a command that left the record in place reports: the process,
    /// what it runs, and how to clear it.
    #[must_use]
    pub fn message(&self) -> String {
        let pid = self.pid;
        let record = self.pid_path.display();
        let stop = if cfg!(windows) {
            format!("taskkill /PID {pid} /F")
        } else {
            format!("kill {pid}")
        };
        if self.kind == HolderKind::CodeGraphServer {
            let runs = self.runs.as_deref().unwrap_or("codegraph serve --mcp");
            format!(
                "Process {pid} runs a CodeGraph server (`{runs}`) and holds this project's daemon \
                 record {record}, but did not answer as its daemon, so it was left running. It \
                 is probably an older or stuck CodeGraph daemon: stop it with `{stop}`, or \
                 delete {record}."
            )
        } else {
            format!(
                "Process {pid} holds this project's daemon record {record} but did not answer \
                 as a CodeGraph daemon, and CodeGraph could not tell what it runs, so it was \
                 left running. If it is a CodeGraph server, stop it with `{stop}`; if it is \
                 not, delete {record}."
            )
        }
    }
}

/// Why [`daemon_owner`] judged a record stale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaleReason {
    /// The entry is no record: a link, another kind of entry, or a regular
    /// file no daemon wrote.
    NoRecord,
    /// The record's pid names no live process.
    Dead { pid: u32 },
    /// The record's pid runs a program that is not a CodeGraph daemon.
    OtherProgram { pid: u32 },
    /// The record's pid runs a CodeGraph server that started later than the
    /// record was published, so it is not the daemon that published it.
    StartedLater { pid: u32 },
}

/// A record [`daemon_owner`] judged stale, as it was read then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaleRecord {
    pid_path: PathBuf,
    /// The decoded record's bytes; `None` when the entry was no record.
    raw: Option<String>,
    reason: StaleReason,
}

impl StaleRecord {
    #[must_use]
    pub fn reason(&self) -> StaleReason {
        self.reason
    }

    /// Remove the entry while it still holds what was judged stale: the same
    /// record, or still no record at all, which goes as itself and never what
    /// a link names. `true` once the entry is gone. A record replaced since, a
    /// claim's placeholder, and an entry that cannot be read or removed stay.
    #[must_use]
    pub fn clear(&self) -> bool {
        let unchanged = match read_pid_record_tolerant(&self.pid_path) {
            PidRecord::Missing => return true,
            PidRecord::NotRegular | PidRecord::Invalid => true,
            PidRecord::Record { raw, .. } => self.raw.as_deref() == Some(raw.as_str()),
            PidRecord::Empty | PidRecord::Unreadable => false,
        };
        unchanged && fs::remove_file(&self.pid_path).is_ok()
    }
}

/// What a rendezvous candidate answered when [`daemon_owner`] asked it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HelloAnswer {
    /// Nothing accepted a connection there.
    Nobody,
    /// A process of this user accepted, but sent no daemon hello in time.
    Silent,
    /// The process there is not proven to be this user's daemon for this
    /// project.
    Unproven(String),
    /// A daemon of this user for this project, `pid` by its hello.
    Daemon { pid: u32 },
}

/// What [`judge_daemon_owner`] asks about one project. [`SystemProbe`] asks
/// the system; a unit test answers itself, and no time passes.
pub(crate) trait OwnerProbe {
    /// The project's `daemon.pid`.
    fn pid_path(&self) -> &Path;
    /// The project's record, read as [`read_pid_record_tolerant`] reads it.
    fn record(&self) -> PidRecord;
    /// The candidates to ask, first the one a client of `record` connects to.
    fn candidates(&self, record: Option<&DaemonLockInfo>) -> Vec<PathBuf>;
    /// Ask `candidate` for a daemon hello, giving it `budget`.
    fn hello(&self, candidate: &Path, budget: Duration) -> HelloAnswer;
    /// Whether process `pid` is alive.
    fn alive(&self, pid: u32) -> bool;
    /// Whether a live writer holds the project's writer slot.
    fn writer_held(&self) -> bool;
    /// What the OS says process `pid` is.
    fn describe(&self, pid: u32) -> Option<ProcessDescription>;
    /// Now, in milliseconds since the Unix epoch.
    fn now_millis(&self) -> u128;
}

/// Who owns `project_root`'s daemon rendezvous; see [`DaemonOwner`].
///
/// The record is read first. Then the project's rendezvous candidates are
/// asked for a daemon hello over a connection that proves the listener runs
/// as this user, the candidate a client of the record connects to first, each
/// for at most 500 ms and 2 s in all: a daemon of this project answering makes
/// the owner [`DaemonOwner::Live`], and a process not proven to be one at the
/// first candidate [`DaemonOwner::Unproven`]. When no daemon answers, the
/// record decides: no record is [`DaemonOwner::Absent`], a dead pid or no
/// record at all [`DaemonOwner::Stale`]; for a live pid, a held writer slot is
/// [`DaemonOwner::Busy`], a record published in the last 10 s (or up to 1 s
/// ahead) [`DaemonOwner::Starting`], and otherwise what the OS says the
/// process runs: another program, or a CodeGraph server that started more
/// than 2 s after the record was published, is stale; any other CodeGraph
/// server or a process the OS does not describe is
/// [`DaemonOwner::Unresponsive`].
pub fn daemon_owner(project_root: &Path) -> Result<DaemonOwner> {
    let paths = crate::paths::index_paths(project_root)?;
    let probe = SystemProbe {
        project_root: project_root.to_path_buf(),
        pid_path: paths.daemon_pid(),
        project_identity: paths.project_identity().to_string(),
        read: None,
    };
    Ok(judge_daemon_owner(&probe, None))
}

/// Who owns the rendezvous of `project_root` (whose record is `pid_path` and
/// whose identity is `project_identity`) besides this process, its daemon at
/// `own_socket`, judged from `record` as this daemon read it: [`daemon_owner`]
/// without asking `own_socket`, and with no hello naming this process
/// counting as another daemon's. Connects to sockets and may ask the OS what
/// a process runs, so a daemon calls it off its lifecycle tick.
pub(crate) fn owner_besides_this_daemon(
    project_root: &Path,
    pid_path: &Path,
    project_identity: &str,
    own_socket: &Path,
    record: PidRecord,
) -> DaemonOwner {
    let probe = SystemProbe {
        project_root: project_root.to_path_buf(),
        pid_path: pid_path.to_path_buf(),
        project_identity: project_identity.to_string(),
        read: Some(record),
    };
    judge_daemon_owner(&probe, Some(own_socket))
}

/// [`daemon_owner`] over `probe`. `own_socket` is the socket this process
/// serves the project at as its daemon, if it does: that candidate is not
/// asked, and a hello naming this process is no other daemon's.
pub(crate) fn judge_daemon_owner(
    probe: &impl OwnerProbe,
    own_socket: Option<&Path>,
) -> DaemonOwner {
    let record = probe.record();
    let most = usize::try_from(OWNER_HELLO_TOTAL.as_millis() / OWNER_HELLO_BUDGET.as_millis())
        .unwrap_or(1);
    let mut unproven = None;
    for (index, candidate) in probe.candidates(record.info()).iter().enumerate() {
        if index == most {
            break;
        }
        if own_socket.is_some_and(|own| own == candidate.as_path()) {
            continue;
        }
        match probe.hello(candidate, OWNER_HELLO_BUDGET) {
            HelloAnswer::Daemon { pid } if own_socket.is_some() && pid == process::id() => {}
            HelloAnswer::Daemon { pid } => {
                return DaemonOwner::Live {
                    pid,
                    socket: candidate.clone(),
                };
            }
            HelloAnswer::Unproven(reason) if index == 0 => unproven = Some(reason),
            HelloAnswer::Unproven(_) | HelloAnswer::Nobody | HelloAnswer::Silent => {}
        }
    }
    match unproven {
        Some(reason) => DaemonOwner::Unproven { reason },
        None => judge_record(probe, record),
    }
}

/// The owner of a record no daemon answered for; see [`daemon_owner`].
fn judge_record(probe: &impl OwnerProbe, record: PidRecord) -> DaemonOwner {
    let pid_path = probe.pid_path().to_path_buf();
    let (raw, info) = match record {
        PidRecord::Missing => return DaemonOwner::Absent,
        PidRecord::NotRegular | PidRecord::Invalid => {
            return DaemonOwner::Stale(StaleRecord {
                pid_path,
                raw: None,
                reason: StaleReason::NoRecord,
            });
        }
        PidRecord::Empty => return DaemonOwner::Starting { pid: None },
        PidRecord::Unreadable => return DaemonOwner::Unreadable { pid_path },
        PidRecord::Record { raw, info } => (raw, info),
    };
    let pid = info.pid;
    let stale = |reason| {
        DaemonOwner::Stale(StaleRecord {
            pid_path: pid_path.clone(),
            raw: Some(raw.clone()),
            reason,
        })
    };
    if pid == 0 || !probe.alive(pid) {
        return stale(StaleReason::Dead { pid });
    }
    if probe.writer_held() {
        return DaemonOwner::Busy { pid };
    }
    let now = probe.now_millis();
    if info.started_at.saturating_add(STARTING_WITHIN_MS) >= now
        && info.started_at <= now.saturating_add(STARTING_AHEAD_MS)
    {
        return DaemonOwner::Starting { pid: Some(pid) };
    }
    let description = probe.describe(pid);
    match classify(description.as_ref(), ServerRole::Daemon) {
        HolderKind::Other => stale(StaleReason::OtherProgram { pid }),
        HolderKind::CodeGraphServer if started_after(description.as_ref(), info.started_at) => {
            stale(StaleReason::StartedLater { pid })
        }
        kind => DaemonOwner::Unresponsive(UnresponsiveOwner {
            pid,
            kind,
            runs: description.as_ref().and_then(what_it_runs),
            pid_path,
        }),
    }
}

/// Whether the process `description` describes started more than the slack
/// HTTP entries get ([`crate::http_registry::START_SLACK`]) after
/// `published`, the epoch milliseconds its record was published at. A daemon
/// publishes its record after it starts, so such a process is not the daemon
/// that published it. A record without a time (0) or a start the OS does not
/// report proves nothing.
///
/// Only a record whose writer slot is free is judged so: a live daemon holds
/// its slot and is [`DaemonOwner::Busy`] before this, so a wall clock set
/// forward since a daemon started cannot make its record stale.
fn started_after(description: Option<&ProcessDescription>, published: u128) -> bool {
    let Some(started) = description.and_then(|known| known.started_at) else {
        return false;
    };
    let latest = u64::try_from(published)
        .ok()
        .filter(|millis| *millis > 0)
        .and_then(|millis| UNIX_EPOCH.checked_add(Duration::from_millis(millis)))
        .and_then(|recorded| recorded.checked_add(crate::http_registry::START_SLACK));
    latest.is_some_and(|latest| started > latest)
}

/// What `description` says its process runs, printable: its arguments, or
/// else its executable's or its short name.
pub(crate) fn what_it_runs(description: &ProcessDescription) -> Option<String> {
    let runs = match &description.command_line {
        Some(CommandLine::Argv(argv)) if !argv.is_empty() => argv.join(" "),
        Some(CommandLine::Joined(line)) if !line.is_empty() => line.clone(),
        _ => description
            .exe_name
            .clone()
            .or_else(|| description.short_name.clone())?,
    };
    Some(printable(&runs))
}

/// `text` with control characters escaped, cut to [`RUNS_QUOTE_LIMIT`]
/// characters: what another process reports is never printed raw.
fn printable(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(RUNS_QUOTE_LIMIT));
    for (count, character) in text.chars().enumerate() {
        if count == RUNS_QUOTE_LIMIT {
            out.push('…');
            break;
        }
        if character.is_control() {
            out.extend(character.escape_default());
        } else {
            out.push(character);
        }
    }
    out
}

/// The system's answers to [`OwnerProbe`] for one project.
struct SystemProbe {
    project_root: PathBuf,
    pid_path: PathBuf,
    project_identity: String,
    /// The record the caller already read and asks about, if it did.
    read: Option<PidRecord>,
}

impl OwnerProbe for SystemProbe {
    fn pid_path(&self) -> &Path {
        &self.pid_path
    }

    fn record(&self) -> PidRecord {
        self.read
            .clone()
            .unwrap_or_else(|| read_pid_record_tolerant(&self.pid_path))
    }

    fn candidates(&self, record: Option<&DaemonLockInfo>) -> Vec<PathBuf> {
        socket_for_record(&self.project_root, record)
            .and_then(|first| crate::socket_candidate_chain(&self.project_root, first))
            .unwrap_or_default()
    }

    fn hello(&self, candidate: &Path, budget: Duration) -> HelloAnswer {
        ask_for_hello(candidate, &self.project_identity, budget)
    }

    fn alive(&self, pid: u32) -> bool {
        is_process_alive(pid)
    }

    fn writer_held(&self) -> bool {
        crate::writer_lock::writer_slot_held(&self.project_root)
    }

    fn describe(&self, pid: u32) -> Option<ProcessDescription> {
        process_identity::describe(pid, process_identity::lookup_budget())
    }

    fn now_millis(&self) -> u128 {
        now_millis()
    }
}

/// Ask whatever listens at `candidate` for a daemon hello within `budget`.
/// A connect can wait (a full Unix backlog, a busy Windows pipe), so the
/// attempt runs on a worker: a listener that never answers strands that
/// worker until it lets go, and never the caller.
fn ask_for_hello(candidate: &Path, project_identity: &str, budget: Duration) -> HelloAnswer {
    let deadline = Instant::now() + budget;
    let candidate = candidate.to_path_buf();
    let project_identity = project_identity.to_string();
    let (sender, receiver) = mpsc::sync_channel(1);
    let asked = thread::Builder::new()
        .name("codegraph-owner-hello".to_string())
        .spawn(move || {
            // After the budget nobody listens any more, which is fine.
            let _ = sender.send(hello_answer(&candidate, &project_identity, deadline));
        });
    if asked.is_err() {
        return HelloAnswer::Silent;
    }
    receiver.recv_timeout(budget).unwrap_or(HelloAnswer::Silent)
}

/// Connect to `candidate` through the check that the listener runs as this
/// user, and read its hello by `deadline`. Nothing is written to it.
fn hello_answer(candidate: &Path, project_identity: &str, deadline: Instant) -> HelloAnswer {
    let rendezvous = crate::transport::Rendezvous::from_socket_path(candidate);
    let mut stream = match crate::transport::connect(&rendezvous) {
        Ok(stream) => stream,
        Err(ConnectError::Io(_)) => return HelloAnswer::Nobody,
        Err(ConnectError::Unproven(reason)) => return HelloAnswer::Unproven(reason),
    };
    match crate::session::read_daemon_hello_until(&mut stream, deadline) {
        Ok(hello) => answer_of(&hello, project_identity),
        Err(_) => HelloAnswer::Silent,
    }
}

/// What `hello` says about the process of this user that sent it. A daemon's
/// hello names its version and pid, and its project unless a build older than
/// `projectIdentity` sent it; one naming another project is not this
/// project's daemon.
fn answer_of(hello: &serde_json::Value, project_identity: &str) -> HelloAnswer {
    let pid = hello
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid > 0);
    let names_a_version = hello
        .get("codegraph")
        .is_some_and(serde_json::Value::is_string);
    let (true, Some(pid)) = (names_a_version, pid) else {
        return HelloAnswer::Silent;
    };
    match hello.get("projectIdentity") {
        None => HelloAnswer::Daemon { pid },
        Some(identity) if identity.as_str() == Some(project_identity) => {
            HelloAnswer::Daemon { pid }
        }
        Some(identity) => HelloAnswer::Unproven(format!(
            "its hello names project {identity}, not {project_identity}"
        )),
    }
}

/// The socket a client should connect to for `project_root` (`f83a1ec` /
/// D-Daemon-b): the path the daemon RECORDED in its lock, which is where it
/// actually bound after any bind-fallback, provided it is one of this
/// project's own candidates ([`own_rendezvous`]). Falls back to the computed
/// default [`daemon_socket_path`] when the lock is absent, is no record (a
/// link or another kind of entry), carries no recorded socket (a legacy
/// plain-pid lock), or records a path no daemon of this project binds.
/// Reading the recorded path — not recomputing — is what lets a client attach
/// to a daemon that bound a fallback candidate (e.g. the tmpdir socket on an
/// ExFAT project dir).
pub fn recorded_socket_path(project_root: &Path) -> Result<PathBuf> {
    let pid_path = daemon_pid_path(project_root)?;
    socket_for_record(project_root, read_pid_record_tolerant(&pid_path).info())
}

/// The socket to connect to for a record already read: see
/// [`recorded_socket_path`].
pub(crate) fn socket_for_record(
    project_root: &Path,
    record: Option<&DaemonLockInfo>,
) -> Result<PathBuf> {
    match recorded_own_rendezvous(project_root, record)? {
        Some(own) => Ok(own),
        None => daemon_socket_path(project_root),
    }
}

/// The recorded socket of `record` when it is one of this project's own
/// candidates; `None` when there is no record, it records no socket, or the
/// socket it records is not this project's.
fn recorded_own_rendezvous(
    project_root: &Path,
    record: Option<&DaemonLockInfo>,
) -> Result<Option<PathBuf>> {
    match record.map(|info| info.socket_path.as_path()) {
        Some(recorded) if !recorded.as_os_str().is_empty() => {
            own_rendezvous(project_root, recorded)
        }
        _ => Ok(None),
    }
}

/// The two mutation boundaries of [`cleanup_owned_rendezvous`], exposed only so a
/// test can drive a competing daemon start at an exact point with no timing
/// assumption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RendezvousCleanupCheckpoint {
    /// The pid record was just corroborated as ours and is STILL PUBLISHED. The
    /// socket has not been touched.
    OwnershipCorroborated,
    /// Our socket is gone; the pid record is still published and still ours.
    SocketRemoved,
}

/// Remove the rendezvous artifacts this daemon process itself published: on Unix
/// its bound socket file, then its owner-bound pid record.
///
/// ORDER IS LOAD-BEARING. The published pid record IS the single-instance
/// exclusion: `try_acquire_daemon_lock` claims it with `create_new`, so while our
/// record exists a competing start reports `Taken` and never binds this socket
/// path. Removing the record FIRST (as an earlier revision did) opens a window in
/// which a replacement daemon legitimately claims the record and binds the same
/// path — and the departing process's later unlink then destroys the LIVE
/// daemon's socket while its record still advertises it. So the record is held as
/// exclusion until our socket is unlinked, and only then is the record removed,
/// re-corroborated against our pid.
///
/// Crash behavior between the two operations is fail-closed and self-healing: the
/// namespace is left with a pid record naming a now-dead pid and no socket. A
/// client's attach to the recorded socket fails fast (bounded, never hangs), and
/// `clear_stale_daemon_lock` / `clear_stale_daemon_socket` clear that record on the
/// next start because the recorded pid is provably not alive. The inverse order
/// could instead leave a LIVE daemon with no socket, which nothing can heal.
///
/// An already-replaced record (an owner mismatch observed on entry) preserves BOTH
/// the replacement record and its socket and reports `false`. The permanent index
/// lock is never named here.
pub(crate) fn cleanup_owned_rendezvous(pid_path: &Path, socket_path: &Path, pid: u32) -> bool {
    cleanup_owned_rendezvous_with(pid_path, socket_path, pid, |_| {})
}

fn cleanup_owned_rendezvous_with(
    pid_path: &Path,
    socket_path: &Path,
    pid: u32,
    mut checkpoint: impl FnMut(RendezvousCleanupCheckpoint),
) -> bool {
    if !record_names(pid_path, pid) {
        debug!(
            pid_path = %pid_path.display(),
            "daemon rendezvous is owned by another process; leaving its record and socket intact"
        );
        return false;
    }
    checkpoint(RendezvousCleanupCheckpoint::OwnershipCorroborated);

    #[cfg(unix)]
    if let Some(stale) = crate::transport::Rendezvous::from_socket_path(socket_path).cleanup_path()
    {
        let _ = fs::remove_file(stale);
    }
    #[cfg(not(unix))]
    let _ = socket_path;
    checkpoint(RendezvousCleanupCheckpoint::SocketRemoved);

    // Re-corroborate at the second mutation boundary: only a record that STILL
    // names this process may be removed.
    cleanup_owned_lock(pid_path, pid)
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sharing_violation() -> std::io::Error {
        std::io::Error::from_raw_os_error(32)
    }

    /// The replace a lock publish ends with retries a transient sharing
    /// violation, re-checking ownership first, and never touches a record
    /// whose owner changed (upstream #2053, #1773).
    #[test]
    fn lock_replace_retries_transient_failures_while_the_record_is_ours() {
        let base = temp_base("replace-retry");
        let pid_path = base.join("daemon.pid");
        let tmp = base.join("daemon.pid.tmp");
        fs::create_dir_all(&base).unwrap();
        fs::write(&pid_path, "ours").unwrap();
        fs::write(&tmp, "next").unwrap();

        let mut failures = 3;
        let mut waits = Vec::new();
        replace_owned_lock(
            &pid_path,
            &tmp,
            "ours",
            |_| true,
            |from, to| {
                if failures > 0 {
                    failures -= 1;
                    return Err(sharing_violation());
                }
                fs::rename(from, to)
            },
            |delay| waits.push(delay.as_millis()),
        )
        .expect("transient failures are retried");
        assert_eq!(fs::read_to_string(&pid_path).unwrap(), "next");
        assert!(!tmp.exists());
        assert_eq!(waits, vec![25, 50, 100]);

        // A failure that never clears gives up after the whole budget.
        fs::write(&tmp, "later").unwrap();
        let mut attempts = 0;
        let mut waits = Vec::new();
        let result = replace_owned_lock(
            &pid_path,
            &tmp,
            "next",
            |_| true,
            |_, _| {
                attempts += 1;
                Err(sharing_violation())
            },
            |delay| waits.push(delay.as_millis()),
        );
        assert!(result.is_err());
        assert_eq!(attempts, 8);
        assert_eq!(waits, vec![25, 50, 100, 200, 400, 400, 400]);
        assert!(!tmp.exists(), "the temp record is cleaned up");
        assert_eq!(fs::read_to_string(&pid_path).unwrap(), "next");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn lock_replace_stops_on_lost_ownership_and_on_non_transient_errors() {
        let base = temp_base("replace-stop");
        let pid_path = base.join("daemon.pid");
        let tmp = base.join("daemon.pid.tmp");
        fs::create_dir_all(&base).unwrap();
        fs::write(&pid_path, "ours").unwrap();
        fs::write(&tmp, "next").unwrap();

        let mut attempts = 0;
        let result = replace_owned_lock(
            &pid_path,
            &tmp,
            "ours",
            |_| true,
            |_, to| {
                attempts += 1;
                // Another daemon takes the lock while this one waits.
                fs::write(to, "theirs").unwrap();
                Err(sharing_violation())
            },
            |_| {},
        );
        assert!(result.is_err());
        assert_eq!(attempts, 1, "a changed owner stops the retry");
        assert_eq!(fs::read_to_string(&pid_path).unwrap(), "theirs");

        fs::write(&tmp, "next").unwrap();
        let mut attempts = 0;
        let result = replace_owned_lock(
            &pid_path,
            &tmp,
            "theirs",
            |_| false,
            |_, _| {
                attempts += 1;
                Err(std::io::Error::other("disk full"))
            },
            |_| {},
        );
        assert!(result.is_err());
        assert_eq!(attempts, 1, "a non-transient error is not retried");
        assert!(!tmp.exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn only_windows_sharing_errors_are_transient() {
        assert_eq!(
            is_transient_sharing_violation(&sharing_violation()),
            cfg!(windows)
        );
        assert!(!is_transient_sharing_violation(&std::io::Error::other(
            "disk full"
        )));
    }

    #[test]
    fn legacy_plain_pid_decodes() {
        let info = decode_lock_info("1234\n").expect("pid decodes");
        assert_eq!(info.pid, 1234);
        assert_eq!(info.version, "unknown");
    }

    #[test]
    fn rewrite_socket_path_updates_recorded_socket_and_keeps_pid() {
        // Given an acquired lock recording the default socket, rewriting the
        // recorded socket to a fallback path is what the client later reads.
        let base = temp_base("rewrite");
        let AcquireResult::Acquired { pid_path, info } =
            try_acquire_daemon_lock(&base).expect("acquire lock")
        else {
            panic!("expected a fresh lock to be acquired");
        };

        let fallback = std::env::temp_dir().join("codegraph-fallback.sock");
        rewrite_lock_socket_path(&pid_path, &fallback).expect("rewrite socket path");

        let raw = fs::read_to_string(&pid_path).expect("read lock");
        let reloaded = decode_lock_info(&raw).expect("decode lock");
        assert_eq!(reloaded.socket_path, fallback);
        assert_eq!(reloaded.pid, info.pid);
        assert_eq!(reloaded.version, info.version);

        let _ = fs::remove_dir_all(&base);
    }

    /// A real, existing project directory. `IndexPaths` derives the physical
    /// project identity from the filesystem object, so the project must exist
    /// before any rendezvous path resolves.
    fn temp_base(label: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "cg-lock-{label}-{}-{}",
            process::id(),
            now_millis()
        ));
        fs::create_dir_all(&base).unwrap();
        base.canonicalize().unwrap()
    }

    /// A project under `/tmp/cgk-<pid>-<seq>`, for a test whose socket must
    /// fit a Unix socket address wherever the temporary directory is: macOS
    /// allows 104 bytes and puts it under `/var/folders/...`.
    #[cfg(unix)]
    fn short_base() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let base = Path::new("/tmp").join(format!("cgk-{}-{seq}", process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        base.canonicalize().unwrap()
    }

    fn pid_path_of(base: &Path) -> PathBuf {
        daemon_pid_path(base).expect("resolve the v2 rendezvous pid path")
    }

    fn socket_path_of(base: &Path) -> PathBuf {
        daemon_socket_path(base).expect("resolve the v2 rendezvous socket identity")
    }

    fn create_rendezvous_dir(base: &Path) {
        let dir = rendezvous_dir(base).expect("resolve the v2 rendezvous dir");
        fs::create_dir_all(dir).unwrap();
    }

    /// A bound socket is a FILESYSTEM artifact only on unix. On windows
    /// [`daemon_socket_path`] returns a bare namespaced pipe NAME
    /// (`codegraph-v2-<hash16>`), a kernel object reclaimed when its last handle
    /// closes — which is why [`cleanup_owned_rendezvous`] unlinks nothing there,
    /// correctly. Writing that name as a file and then asserting it was removed
    /// tests a premise windows does not have, so these helpers confine the
    /// file-level claims to unix. The ORDERING guarantees stay asserted on EVERY
    /// platform: the pid record as exclusion, a competing start refused at the
    /// midpoint, and the crash residue the stale heal clears.
    ///
    /// On unix the socket is real and dead: bound, then its listener dropped,
    /// so the file stays and nobody listens on it.
    fn publish_socket_file(socket: &Path) {
        #[cfg(unix)]
        drop(std::os::unix::net::UnixListener::bind(socket).unwrap());
        #[cfg(not(unix))]
        let _ = socket;
    }

    /// Whether the socket file is there; always true on windows, which has
    /// none (see [`publish_socket_file`]).
    fn socket_file_present(socket: &Path) -> bool {
        cfg!(not(unix)) || socket.exists()
    }

    fn assert_socket_file_present(socket: &Path, message: &str) {
        assert!(socket_file_present(socket), "{message}");
    }

    fn assert_socket_file_absent(socket: &Path, message: &str) {
        #[cfg(unix)]
        assert!(!socket.exists(), "{message}");
        #[cfg(not(unix))]
        let _ = (socket, message);
    }

    #[test]
    fn decode_lock_info_rejects_empty_and_zero_and_garbage() {
        assert!(decode_lock_info("").is_none());
        assert!(decode_lock_info("   \n").is_none());
        assert!(decode_lock_info("0").is_none());
        assert!(decode_lock_info("not-a-pid").is_none());
    }

    #[test]
    fn encode_then_decode_round_trips_full_lock_info() {
        let info = DaemonLockInfo {
            pid: 4242,
            version: "9.9.9".to_string(),
            socket_path: PathBuf::from("/tmp/x.sock"),
            started_at: 1_700_000_000_000,
        };
        let encoded = encode_lock_info(&info).unwrap();
        assert!(encoded.ends_with('\n'));
        assert_eq!(decode_lock_info(&encoded), Some(info));
    }

    #[test]
    fn clear_stale_lock_returns_true_when_missing() {
        let base = temp_base("clear-missing");
        let pid_path = pid_path_of(&base);
        assert!(clear_stale_daemon_lock(&pid_path, None));
    }

    #[test]
    fn clear_stale_lock_refuses_to_remove_a_live_owned_lock() {
        let base = temp_base("clear-live");
        let AcquireResult::Acquired { pid_path, .. } =
            try_acquire_daemon_lock(&base).expect("acquire")
        else {
            panic!("expected fresh acquire");
        };
        assert!(
            !clear_stale_daemon_lock(&pid_path, None),
            "a lock held by this live pid must never be cleared"
        );
        assert!(pid_path.exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn clear_stale_lock_removes_a_dead_pid_lock() {
        let base = temp_base("clear-dead");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let dead = DaemonLockInfo {
            pid: 4_000_000_000,
            version: "1.0.0".to_string(),
            socket_path: PathBuf::from("/tmp/dead.sock"),
            started_at: 0,
        };
        fs::write(&pid_path, encode_lock_info(&dead).unwrap()).unwrap();
        assert!(clear_stale_daemon_lock(&pid_path, None));
        assert!(!pid_path.exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn clear_stale_lock_refuses_when_expected_pid_mismatches() {
        let base = temp_base("clear-mismatch");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let dead = DaemonLockInfo {
            pid: 4_000_000_000,
            version: "1.0.0".to_string(),
            socket_path: PathBuf::new(),
            started_at: 0,
        };
        fs::write(&pid_path, encode_lock_info(&dead).unwrap()).unwrap();
        assert!(
            !clear_stale_daemon_lock(&pid_path, Some(12345)),
            "an expected-dead-pid that mismatches the lock must not delete it"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn unlock_project_clears_a_dead_lock() {
        let base = temp_base("unlock");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let dead = DaemonLockInfo {
            pid: 4_000_000_000,
            version: "1.0.0".to_string(),
            socket_path: PathBuf::new(),
            started_at: 0,
        };
        fs::write(&pid_path, encode_lock_info(&dead).unwrap()).unwrap();
        assert!(unlock_project(&base));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn recorded_socket_path_falls_back_to_default_when_lock_absent() {
        let base = temp_base("recorded-absent");
        assert_eq!(
            recorded_socket_path(&base).expect("resolve recorded socket"),
            socket_path_of(&base)
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn recorded_socket_path_reads_the_recorded_socket_from_the_lock() {
        // Both Unix candidates must fit a socket address.
        #[cfg(unix)]
        let base = short_base();
        #[cfg(not(unix))]
        let base = temp_base("recorded-present");
        let AcquireResult::Acquired { pid_path, .. } =
            try_acquire_daemon_lock(&base).expect("acquire")
        else {
            panic!("expected fresh acquire");
        };
        // A record names one of the project's own candidates; on unix the
        // tmp one, which differs from the default.
        #[cfg(unix)]
        let recorded = crate::paths::daemon_socket_candidates(&base).unwrap()[1].clone();
        #[cfg(not(unix))]
        let recorded = socket_path_of(&base);
        rewrite_lock_socket_path(&pid_path, &recorded).unwrap();
        assert_eq!(
            recorded_socket_path(&base).expect("resolve recorded socket"),
            recorded
        );
        let _ = fs::remove_dir_all(&base);
    }

    /// Each kind of `daemon.pid` entry is classified without following or
    /// removing anything.
    #[test]
    fn pid_records_are_classified_by_what_the_entry_is() {
        let base = temp_base("classify");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        assert_eq!(read_pid_record(&pid_path), PidRecord::Missing);
        fs::write(&pid_path, b" \n").unwrap();
        assert_eq!(read_pid_record(&pid_path), PidRecord::Empty);
        fs::write(&pid_path, b"not-a-record").unwrap();
        assert_eq!(read_pid_record(&pid_path), PidRecord::Invalid);
        publish_record(&pid_path, process::id(), &socket_path_of(&base));
        let record = read_pid_record(&pid_path);
        assert_eq!(record.info().map(|info| info.pid), Some(process::id()));
        assert_eq!(
            record.live_owner().map(|info| info.pid),
            Some(process::id())
        );
        publish_record(&pid_path, dead_pid(), &socket_path_of(&base));
        let record = read_pid_record(&pid_path);
        assert!(record.info().is_some() && record.live_owner().is_none());
        fs::remove_file(&pid_path).unwrap();
        fs::create_dir(&pid_path).unwrap();
        assert_eq!(read_pid_record(&pid_path), PidRecord::NotRegular);
        assert!(
            !clear_stale_daemon_lock(&pid_path, None),
            "a directory cannot be removed as a record"
        );
        assert!(pid_path.is_dir());
        let _ = fs::remove_dir_all(&base);
    }

    /// A recorded socket that is not one of the project's own candidates is
    /// never connected to: the client uses the default socket instead.
    #[test]
    fn recorded_socket_path_ignores_a_path_that_is_not_a_candidate() {
        let base = temp_base("recorded-elsewhere");
        let AcquireResult::Acquired { pid_path, .. } =
            try_acquire_daemon_lock(&base).expect("acquire")
        else {
            panic!("expected fresh acquire");
        };
        let elsewhere = std::env::temp_dir().join("cg-recorded-elsewhere.sock");
        rewrite_lock_socket_path(&pid_path, &elsewhere).unwrap();
        assert_eq!(
            recorded_socket_path(&base).expect("resolve recorded socket"),
            socket_path_of(&base)
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn try_acquire_reports_taken_when_lock_held_by_live_pid() {
        let base = temp_base("taken");
        let AcquireResult::Acquired { .. } = try_acquire_daemon_lock(&base).expect("first acquire")
        else {
            panic!("first acquire should succeed");
        };
        match try_acquire_daemon_lock(&base).expect("second acquire") {
            AcquireResult::Taken { existing, .. } => {
                let info = existing.expect("existing lock info present");
                assert_eq!(info.pid, process::id());
            }
            AcquireResult::Acquired { .. } => panic!("second acquire must report Taken"),
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cleanup_owned_rendezvous_preserves_a_replacement_owners_record_and_socket() {
        let base = temp_base("cleanup-replaced");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let socket = socket_path_of(&base);
        // A NEW owner already replaced the record and rebound the same socket.
        let replacement = DaemonLockInfo {
            pid: process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            socket_path: socket.clone(),
            started_at: 2,
        };
        fs::write(&pid_path, encode_lock_info(&replacement).unwrap()).unwrap();
        fs::write(&socket, b"").unwrap();

        // The DEPARTING daemon (a different pid) must strip neither artifact.
        let mut departing = 4_000_000_000u32;
        while departing == process::id() {
            departing -= 1;
        }
        assert!(
            !cleanup_owned_rendezvous(&pid_path, &socket, departing),
            "an owner mismatch must report that nothing was cleaned"
        );
        assert!(
            pid_path.exists(),
            "the replacement owner's record must survive"
        );
        assert!(
            socket.exists(),
            "the replacement owner's socket must survive"
        );

        // The true owner cleans both.
        assert!(cleanup_owned_rendezvous(&pid_path, &socket, process::id()));
        assert!(!pid_path.exists());
        #[cfg(unix)]
        assert!(!socket.exists());
        let _ = fs::remove_dir_all(&base);
    }

    /// The former vulnerable midpoint. A competing start is driven at the EXACT
    /// boundary where the old revision had already removed the pid record, and it
    /// is allowed to claim the record and rebind the same socket path. The
    /// departing owner must not destroy that replacement.
    ///
    /// Deterministic by construction: the replacement runs inside the checkpoint
    /// callback, so it is ordered by the call itself, not by any sleep.
    ///
    /// Under the OLD pid-record-first order this test fails — `try_acquire` would
    /// succeed (the record was gone), and the subsequent unlink would delete the
    /// replacement's socket.
    #[test]
    fn a_replacement_start_at_the_cleanup_midpoint_keeps_its_own_rendezvous() {
        let base = temp_base("cleanup-midpoint");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let socket = socket_path_of(&base);

        // The DEPARTING owner: a distinct, provably dead pid, with its record
        // published and its socket bound.
        let mut departing = 4_000_000_000u32;
        while departing == process::id() || is_process_alive(departing) {
            departing -= 1;
        }
        let old = DaemonLockInfo {
            pid: departing,
            version: env!("CARGO_PKG_VERSION").to_string(),
            socket_path: socket.clone(),
            started_at: 1,
        };
        fs::write(&pid_path, encode_lock_info(&old).unwrap()).unwrap();
        publish_socket_file(&socket);

        let mut replacement_claim = None;
        let cleaned = cleanup_owned_rendezvous_with(&pid_path, &socket, departing, |checkpoint| {
            if checkpoint != RendezvousCleanupCheckpoint::OwnershipCorroborated {
                return;
            }
            // A competing start races here. While OUR record is still published it
            // must be refused, which is exactly what keeps the replacement from
            // binding a socket the departing owner is about to unlink.
            replacement_claim = Some(try_acquire_daemon_lock(&base).expect("competing start"));
        });

        match replacement_claim.expect("the competing start ran at the checkpoint") {
            AcquireResult::Taken { existing, .. } => {
                let existing = existing.expect("the departing record is readable");
                assert_eq!(
                    existing.pid, departing,
                    "the published record must still be the departing owner's, so the \
                     replacement is refused instead of binding a doomed socket"
                );
            }
            AcquireResult::Acquired { .. } => panic!(
                "a competing start must NOT be able to claim the record before the departing \
                 owner has finished unlinking its socket"
            ),
        }

        assert!(cleaned, "the departing owner cleans its own rendezvous");
        assert!(!pid_path.exists(), "its record is removed last");
        assert_socket_file_absent(&socket, "its socket was removed first");

        // The replacement can now claim a clean namespace and bind its own socket,
        // and nothing left over can delete it.
        let AcquireResult::Acquired { .. } =
            try_acquire_daemon_lock(&base).expect("post-cleanup acquire")
        else {
            panic!("a cleaned namespace must be claimable");
        };
        publish_socket_file(&socket);
        assert!(
            !cleanup_owned_rendezvous(&pid_path, &socket, departing),
            "a second cleanup pass by the departed owner must be refused"
        );
        assert!(pid_path.exists());
        assert_socket_file_present(&socket, "the replacement's socket survives");
        let _ = fs::remove_dir_all(&base);
    }

    /// The socket is unlinked BEFORE the record, so a crash between the two
    /// boundaries leaves a dead-pid record with no socket — the self-healing
    /// residue `clear_stale_daemon_socket` is built to clear. The inverse order
    /// would leave a live daemon with no socket, which nothing can heal.
    #[test]
    fn a_crash_between_cleanup_boundaries_leaves_only_self_healing_residue() {
        let base = temp_base("cleanup-crash");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let socket = socket_path_of(&base);
        let mut departing = 4_000_000_000u32;
        while departing == process::id() || is_process_alive(departing) {
            departing -= 1;
        }
        let old = DaemonLockInfo {
            pid: departing,
            version: env!("CARGO_PKG_VERSION").to_string(),
            socket_path: socket.clone(),
            started_at: 1,
        };
        fs::write(&pid_path, encode_lock_info(&old).unwrap()).unwrap();
        publish_socket_file(&socket);

        // Simulate the crash by panicking-free early return: run cleanup only up to
        // the socket-removed boundary and drop the process there.
        let mut reached_socket_removed = false;
        let _ = cleanup_owned_rendezvous_with(&pid_path, &socket, departing, |checkpoint| {
            if checkpoint == RendezvousCleanupCheckpoint::SocketRemoved {
                reached_socket_removed = true;
                assert_socket_file_absent(&socket, "the socket is gone at this boundary");
                assert!(
                    pid_path.exists(),
                    "the record is STILL published as exclusion at this boundary"
                );
            }
        });
        assert!(reached_socket_removed);

        // The residue is exactly what the stale-socket self-heal clears.
        assert!(clear_stale_daemon_socket(&base));
        assert!(!pid_path.exists());
        let _ = fs::remove_dir_all(&base);
    }

    /// A dead pid whose record and socket are the stale residue to be healed.
    fn dead_pid() -> u32 {
        let mut candidate = 4_000_000_000u32;
        while candidate == process::id() || is_process_alive(candidate) {
            candidate -= 1;
        }
        candidate
    }

    fn publish_record(pid_path: &Path, pid: u32, socket: &Path) {
        let info = DaemonLockInfo {
            pid,
            version: env!("CARGO_PKG_VERSION").to_string(),
            socket_path: socket.to_path_buf(),
            started_at: 1,
        };
        fs::write(pid_path, encode_lock_info(&info).unwrap()).unwrap();
    }

    /// The rendezvous-ownership race. A replacement daemon legitimately claims the
    /// namespace at the EXACT point where the stale record is gone and nothing is
    /// owned, and binds the same socket path. The cleaner must lose its claim and
    /// destroy nothing.
    ///
    /// Deterministic by construction: the replacement runs inside the checkpoint
    /// callback, so it is ordered by the call itself, not by any sleep.
    ///
    /// Under the OLD clear-record-then-unlink order this test fails — the unlink
    /// was unconditional, so it deleted the LIVE replacement's socket.
    #[test]
    fn a_replacement_start_during_the_stale_heal_keeps_its_own_socket() {
        let base = temp_base("heal-replaced");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let socket = socket_path_of(&base);
        publish_record(&pid_path, dead_pid(), &socket);
        fs::write(&socket, b"stale").unwrap();

        let mut replacement_ran = false;
        let healed = clear_stale_daemon_socket_with(
            &base,
            crate::transport::DEAD_SOCKET_WINDOW,
            thread::sleep,
            |checkpoint| {
                if checkpoint != StaleHealCheckpoint::StaleRecordCleared {
                    return;
                }
                // A replacement start wins the freed namespace here: it claims the
                // record with its own LIVE pid and binds the same socket path.
                replacement_ran = true;
                publish_record(&pid_path, process::id(), &socket);
                fs::write(&socket, b"live-replacement").unwrap();
            },
        );

        assert!(replacement_ran, "the replacement ran at the checkpoint");
        assert!(
            socket.exists(),
            "the LIVE replacement's socket must survive the stale heal"
        );
        assert_eq!(
            fs::read(&socket).unwrap(),
            b"live-replacement",
            "the surviving socket must be the replacement's, not the stale one"
        );
        assert!(
            !healed,
            "a cleaner that lost the namespace must report that it healed nothing"
        );
        let surviving = read_pid_record_tolerant(&pid_path)
            .info()
            .cloned()
            .expect("the replacement record survives");
        assert_eq!(
            surviving.pid,
            process::id(),
            "the replacement's record must be left exactly as published"
        );
        let _ = fs::remove_dir_all(&base);
    }

    /// The claim is what makes the unlink safe, so it must be PUBLISHED across the
    /// unlink and released only afterwards. While it is held every starter is
    /// excluded, which is why no process can have bound the path being unlinked.
    #[test]
    fn the_stale_heal_holds_its_claim_across_the_unlink_and_releases_it_last() {
        let base = temp_base("heal-claim");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let socket = socket_path_of(&base);
        publish_record(&pid_path, dead_pid(), &socket);
        publish_socket_file(&socket);

        let mut competing_start = None;
        let mut saw_socket_removed = false;
        let healed = clear_stale_daemon_socket_with(
            &base,
            crate::transport::DEAD_SOCKET_WINDOW,
            thread::sleep,
            |checkpoint| match checkpoint {
                StaleHealCheckpoint::HealClaimHeld => {
                    let claim = read_pid_record_tolerant(&pid_path)
                        .info()
                        .cloned()
                        .expect("the heal claim is published");
                    assert_eq!(
                        claim.pid,
                        process::id(),
                        "the heal claim must name this cleaner"
                    );
                    assert_socket_file_present(&socket, "the socket is untouched under the claim");
                    competing_start = Some(
                        try_acquire_daemon_lock(&base).expect("competing start under the claim"),
                    );
                }
                StaleHealCheckpoint::SocketRemoved => {
                    saw_socket_removed = true;
                    assert_socket_file_absent(&socket, "the stale socket is gone at this boundary");
                    assert!(
                        pid_path.exists(),
                        "the heal claim must STILL be published while the socket is unlinked"
                    );
                }
                StaleHealCheckpoint::StaleRecordCleared | StaleHealCheckpoint::SocketConfirmed => {}
            },
        );

        match competing_start.expect("a competing start ran under the claim") {
            AcquireResult::Taken { existing, .. } => {
                let existing = existing.expect("the heal claim is readable");
                assert_eq!(
                    existing.pid,
                    process::id(),
                    "a starter racing the heal must be refused BY the heal claim, so it \
                     cannot bind the socket the cleaner is about to unlink"
                );
            }
            AcquireResult::Acquired { .. } => panic!(
                "a starter must NOT be able to claim the namespace while the cleaner holds \
                 its heal claim"
            ),
        }
        assert!(saw_socket_removed);
        assert!(healed, "a genuinely stale namespace heals");
        assert!(!pid_path.exists(), "the heal claim is released last");
        let _ = fs::remove_dir_all(&base);
    }

    /// Stale recovery still works: a dead owner's record AND socket are both gone
    /// after the heal, so the next start spawns fresh.
    #[test]
    fn a_genuinely_stale_namespace_still_self_heals_both_artifacts() {
        let base = temp_base("heal-stale");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let socket = socket_path_of(&base);
        publish_record(&pid_path, dead_pid(), &socket);
        publish_socket_file(&socket);

        assert!(clear_stale_daemon_socket(&base), "the stale residue heals");
        assert!(!pid_path.exists(), "the stale record is gone");
        assert_socket_file_absent(&socket, "the stale socket is gone");
        let AcquireResult::Acquired { .. } =
            try_acquire_daemon_lock(&base).expect("post-heal acquire")
        else {
            panic!("a healed namespace must be claimable by a fresh start");
        };
        let _ = fs::remove_dir_all(&base);
    }

    /// An ABSENT record means nobody owns the namespace, so a leftover socket may
    /// be removed — but only after the cleaner has CLAIMED that namespace, exactly
    /// as it does for a dead-owner record. Without the claim, an absent record
    /// would be the widest interleaving of all: it names no pid to prove dead, so
    /// an unlink under it could hit a daemon that bound between the two syscalls.
    #[test]
    fn an_absent_record_is_claimed_before_its_leftover_socket_is_removed() {
        let base = temp_base("heal-absent");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let socket = socket_path_of(&base);
        publish_socket_file(&socket);
        assert!(!pid_path.exists(), "precondition: no record at all");

        let mut claim_held_with_socket_present = false;
        let healed = clear_stale_daemon_socket_with(
            &base,
            crate::transport::DEAD_SOCKET_WINDOW,
            thread::sleep,
            |checkpoint| {
                if checkpoint == StaleHealCheckpoint::HealClaimHeld {
                    claim_held_with_socket_present =
                        record_names(&pid_path, process::id()) && socket_file_present(&socket);
                }
            },
        );

        assert!(
            claim_held_with_socket_present,
            "the leftover socket must still be present at the moment the claim is won, \
             proving the removal happens UNDER the claim and not before it"
        );
        assert!(healed, "an unowned namespace with a leftover socket heals");
        assert_socket_file_absent(&socket, "the orphaned socket is removed");
        assert!(!pid_path.exists(), "the heal claim is released");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn clear_stale_daemon_socket_removes_lock_and_socket_when_dead() {
        let base = temp_base("socket-dead");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let socket = socket_path_of(&base);
        let dead = DaemonLockInfo {
            pid: 4_000_000_000,
            version: "1.0.0".to_string(),
            socket_path: socket.clone(),
            started_at: 0,
        };
        fs::write(&pid_path, encode_lock_info(&dead).unwrap()).unwrap();
        let _ = fs::write(&socket, b"");
        assert!(clear_stale_daemon_socket(&base));
        assert!(!pid_path.exists());
        let _ = fs::remove_dir_all(&base);
    }

    /// A `daemon.pid` that is a FIFO is no record: reading it does not wait for
    /// a writer that never comes, and the stale entry is cleared.
    #[cfg(unix)]
    #[test]
    fn a_fifo_pid_record_is_read_and_cleared_without_blocking() {
        let base = temp_base("pid-fifo");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        crate::test_fifo::make_fifo(&pid_path);

        let project = base.clone();
        let recorded = crate::test_fifo::returns_without_blocking(
            "recorded_socket_path",
            &pid_path,
            move || recorded_socket_path(&project).expect("resolve recorded socket"),
        );
        assert_eq!(recorded, socket_path_of(&base));

        let cleared_path = pid_path.clone();
        let cleared = crate::test_fifo::returns_without_blocking(
            "clear_stale_daemon_lock",
            &pid_path,
            move || clear_stale_daemon_lock(&cleared_path, None),
        );
        assert!(cleared, "a FIFO is no record, so it is stale");
        assert_entry_absent(&pid_path, "the FIFO is removed");
        let _ = fs::remove_dir_all(&base);
    }

    /// No entry at all is left at `path`, not even a link.
    #[cfg(unix)]
    fn assert_entry_absent(path: &Path, message: &str) {
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            other => panic!("{message}: {} is still there: {other:?}", path.display()),
        }
    }

    #[cfg(unix)]
    fn socket_inode(path: &Path) -> Option<u64> {
        use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
        fs::symlink_metadata(path)
            .ok()
            .filter(|metadata| metadata.file_type().is_socket())
            .map(|metadata| metadata.ino())
    }

    /// A replaced record (a dead pid naming the default socket) does not make a
    /// live daemon's socket stale: the heal clears the record and its own claim,
    /// and the socket that still accepts connections stays where it is.
    #[cfg(unix)]
    #[test]
    fn the_heal_never_unlinks_a_socket_that_accepts() {
        let base = temp_base("heal-live-socket");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let socket = socket_path_of(&base);
        let live = std::os::unix::net::UnixListener::bind(&socket).expect("bind a live socket");
        let inode = socket_inode(&socket).expect("the live socket is bound");
        publish_record(&pid_path, dead_pid(), &socket);

        let _ = clear_stale_daemon_socket(&base);

        assert_eq!(
            socket_inode(&socket),
            Some(inode),
            "the heal removed a socket that still accepts connections"
        );
        std::os::unix::net::UnixStream::connect(&socket)
            .expect("the live socket still accepts connections");
        assert_entry_absent(&pid_path, "the replaced record and the heal claim are gone");
        drop(live);
        let _ = fs::remove_dir_all(&base);
    }

    /// The window of Unix other than Linux and Android, injected so the heal
    /// probes and sleeps the same on every platform.
    #[cfg(unix)]
    const FIVE_PROBES: crate::transport::DeadSocketWindow = crate::transport::DeadSocketWindow {
        probes: 5,
        interval: Duration::from_millis(250),
    };

    /// A heal's checkpoints and sleeps, in the order they came.
    #[cfg(unix)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum HealStep {
        At(StaleHealCheckpoint),
        Slept(Duration),
    }

    /// Fails when the record at `pid_path` names this process: a heal that
    /// sleeps then holds its claim.
    #[cfg(unix)]
    fn assert_no_claim_held(pid_path: &Path) {
        assert!(
            !record_names(pid_path, process::id()),
            "a sleep came while this process held the claim"
        );
    }

    #[cfg(unix)]
    fn quiet_options() -> crate::DaemonOptions {
        crate::DaemonOptions {
            run_mcp: false,
            watch: false,
            ..crate::DaemonOptions::default()
        }
    }

    /// The heal confirms the socket dead before it claims anything: every
    /// sleep of the window comes between clearing the stale record and the
    /// claim, none after it, and the dead socket is removed under the claim.
    #[cfg(unix)]
    #[test]
    fn the_heal_confirms_before_its_claim_and_never_waits_under_it() {
        use HealStep::{At, Slept};
        use StaleHealCheckpoint::{
            HealClaimHeld, SocketConfirmed, SocketRemoved, StaleRecordCleared,
        };

        let base = temp_base("heal-window");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let socket = socket_path_of(&base);
        publish_record(&pid_path, dead_pid(), &socket);
        publish_socket_file(&socket);

        let steps = std::cell::RefCell::new(Vec::new());
        let healed = clear_stale_daemon_socket_with(
            &base,
            FIVE_PROBES,
            |pause| {
                assert_no_claim_held(&pid_path);
                steps.borrow_mut().push(Slept(pause));
            },
            |checkpoint| steps.borrow_mut().push(At(checkpoint)),
        );

        let pause = Slept(Duration::from_millis(250));
        assert_eq!(
            steps.into_inner(),
            [
                At(StaleRecordCleared),
                pause,
                pause,
                pause,
                pause,
                At(SocketConfirmed),
                At(HealClaimHeld),
                At(SocketRemoved),
            ]
        );
        assert!(healed, "a dead pid's record and a dead socket heal");
        assert_socket_file_absent(&socket, "the dead socket is removed");
        assert_entry_absent(&pid_path, "the heal claim is released");
        let _ = fs::remove_dir_all(&base);
    }

    /// A start that comes while the heal holds its claim is told a daemon runs
    /// for the project, the answer it got before the heal confirmed a socket
    /// over a window. The heal does not sleep after its claim, removes the
    /// dead socket and leaves a namespace the next start claims.
    #[cfg(unix)]
    #[test]
    fn a_start_during_the_heal_claim_is_told_a_daemon_runs() {
        let base = temp_base("heal-claim-start");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let socket = socket_path_of(&base);
        publish_record(&pid_path, dead_pid(), &socket);
        publish_socket_file(&socket);

        let claimed = std::cell::Cell::new(false);
        let mut start = None;
        let healed = clear_stale_daemon_socket_with(
            &base,
            FIVE_PROBES,
            |_| {
                assert!(!claimed.get(), "the heal slept after its claim");
                assert_no_claim_held(&pid_path);
            },
            |checkpoint| {
                if checkpoint == StaleHealCheckpoint::HealClaimHeld {
                    claimed.set(true);
                    start = Some(crate::start_or_attach(&base, quiet_options()));
                }
            },
        );

        let answer = match start.expect("a start ran under the heal claim") {
            Err(err) => format!("{err:#}"),
            Ok(crate::StartOrAttach::Started(handle)) => {
                let _ = handle.stop();
                "a daemon started under the heal claim".to_string()
            }
            Ok(crate::StartOrAttach::Attached(_)) => "the start attached".to_string(),
        };
        assert!(
            answer.contains("daemon already running for this project"),
            "unexpected answer to a start under the heal claim: {answer}"
        );
        assert!(healed, "the heal still heals");
        assert_socket_file_absent(&socket, "the dead socket is removed");
        assert_entry_absent(&pid_path, "the heal claim is released");
        let AcquireResult::Acquired { .. } =
            try_acquire_daemon_lock(&base).expect("a claim after the heal")
        else {
            panic!("the namespace the heal left cannot be claimed");
        };
        let _ = fs::remove_dir_all(&base);
    }

    /// A start that wins the namespace while the heal confirms (it claims the
    /// record and binds a live listener in place of the dead socket) keeps its
    /// socket and its record: the window sees another inode and confirms
    /// nothing, and the heal loses its claim.
    #[cfg(unix)]
    #[test]
    fn a_start_during_the_heal_window_keeps_its_socket() {
        let base = temp_base("heal-window-start");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let socket = socket_path_of(&base);
        publish_record(&pid_path, dead_pid(), &socket);
        publish_socket_file(&socket);

        let mut started = None;
        let healed = clear_stale_daemon_socket_with(
            &base,
            FIVE_PROBES,
            |_| {
                assert!(
                    started.is_none(),
                    "the heal went on confirming a socket that was replaced"
                );
                assert_no_claim_held(&pid_path);
                // The start: its claim, the dead socket moved aside so that its
                // inode stays taken, and a live listener in its place.
                publish_record(&pid_path, process::id(), &socket);
                fs::rename(&socket, socket.with_extension("moved")).unwrap();
                let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
                let inode = socket_inode(&socket).expect("the live listener is bound");
                started = Some((listener, inode, fs::read(&pid_path).unwrap()));
            },
            |_| {},
        );

        let (listener, inode, record) = started.expect("the start ran in the window");
        let kept = socket_inode(&socket);
        let accepts = std::os::unix::net::UnixStream::connect(&socket).is_ok();
        let left = fs::read(&pid_path).ok();
        drop(listener);
        let _ = fs::remove_dir_all(&base);
        assert!(!healed, "a heal that lost the namespace healed something");
        assert_eq!(kept, Some(inode), "the start's socket was removed");
        assert!(
            accepts,
            "the start's listener no longer accepts connections"
        );
        assert_eq!(left, Some(record), "the start's record was changed");
    }

    /// A socket that replaced the confirmed one after the window and before
    /// the claim is not the socket confirmed dead: the heal leaves it, and
    /// still releases its claim.
    #[cfg(unix)]
    #[test]
    fn the_heal_keeps_a_socket_replaced_after_its_window() {
        let base = temp_base("heal-after-window");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let socket = socket_path_of(&base);
        publish_record(&pid_path, dead_pid(), &socket);
        publish_socket_file(&socket);

        let mut replacement = None;
        let healed = clear_stale_daemon_socket_with(
            &base,
            FIVE_PROBES,
            |_| assert_no_claim_held(&pid_path),
            |checkpoint| {
                if checkpoint == StaleHealCheckpoint::SocketConfirmed {
                    // Moved aside, the confirmed socket's inode stays taken, so
                    // the new socket cannot reuse it.
                    fs::rename(&socket, socket.with_extension("moved")).unwrap();
                    publish_socket_file(&socket);
                    replacement = socket_inode(&socket);
                }
            },
        );

        let left = socket_inode(&socket);
        let record_gone = fs::symlink_metadata(&pid_path).is_err();
        let _ = fs::remove_dir_all(&base);
        assert!(
            replacement.is_some(),
            "the socket was replaced after the window"
        );
        assert_eq!(
            left, replacement,
            "the heal removed a socket it did not confirm dead"
        );
        assert!(healed, "the heal releases its claim as usual");
        assert!(record_gone, "the heal claim is released");
    }

    /// On Linux a listener whose accept backlog is full makes a connect wait
    /// (`EAGAIN`) rather than refuse it: it is never confirmed dead, and the
    /// heal leaves its socket where it is.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_live_listener_with_a_full_backlog_is_not_dead_on_linux() {
        use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};

        let base = temp_base("heal-full-backlog");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let socket = socket_path_of(&base);
        let address = SocketAddrUnix::new(&socket).unwrap();
        let nonblocking = || {
            rustix::net::socket_with(
                AddressFamily::UNIX,
                SocketType::STREAM,
                SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
                None,
            )
            .unwrap()
        };
        let listener = nonblocking();
        rustix::net::bind(&listener, &address).unwrap();
        rustix::net::listen(&listener, 1).unwrap();
        let mut waiting = Vec::new();
        loop {
            let client = nonblocking();
            match rustix::net::connect(&client, &address) {
                Ok(()) => waiting.push(client),
                Err(rustix::io::Errno::AGAIN) => break,
                Err(other) => panic!("a connect to a listener that never accepts: {other}"),
            }
            assert!(waiting.len() < 64, "the backlog never filled");
        }
        let inode = socket_inode(&socket).expect("the listener is bound");
        publish_record(&pid_path, dead_pid(), &socket);

        let confirmed = crate::transport::confirm_dead_socket(
            &socket,
            crate::transport::DEAD_SOCKET_WINDOW,
            thread::sleep,
        );
        let _ = clear_stale_daemon_socket(&base);
        let kept = socket_inode(&socket);
        drop(waiting);
        drop(listener);
        let _ = fs::remove_dir_all(&base);
        assert_eq!(
            confirmed, None,
            "a listener with a full backlog was confirmed dead"
        );
        assert_eq!(
            kept,
            Some(inode),
            "the heal removed the socket of a listener with a full backlog"
        );
    }

    /// A recorded socket path that is not one of this project's own candidates
    /// is never unlinked, even when a dead socket sits there.
    #[cfg(unix)]
    #[test]
    fn the_heal_unlinks_nothing_for_a_path_that_is_not_a_candidate() {
        let base = short_base();
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let elsewhere = base.join("elsewhere.sock");
        publish_socket_file(&elsewhere);
        let inode = socket_inode(&elsewhere).expect("the dead socket is there");
        publish_record(&pid_path, dead_pid(), &elsewhere);

        let _ = clear_stale_daemon_socket(&base);

        assert_eq!(
            socket_inode(&elsewhere),
            Some(inode),
            "the heal unlinked a path that is not this project's socket"
        );
        assert_entry_absent(&pid_path, "the stale record is cleared");
        let _ = fs::remove_dir_all(&base);
    }

    /// On Windows a record names a pipe, never a file: a recorded path is
    /// never removed, whether absolute or relative to the working directory.
    #[cfg(windows)]
    #[test]
    fn the_heal_unlinks_nothing_for_a_path_that_is_not_a_candidate() {
        let base = temp_base("heal-elsewhere");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let outside = temp_base("heal-elsewhere-outside").join("sentinel.txt");
        fs::write(&outside, b"sentinel").unwrap();
        let relative = PathBuf::from(format!(
            "cg-heal-relative-{}-{}.txt",
            process::id(),
            now_millis()
        ));
        fs::write(&relative, b"relative sentinel").unwrap();

        for recorded in [&outside, &relative] {
            publish_record(&pid_path, dead_pid(), recorded);
            let _ = clear_stale_daemon_socket(&base);
            assert!(
                recorded.exists(),
                "the heal removed {}, which no daemon of this project bound",
                recorded.display()
            );
        }
        assert_eq!(fs::read(&outside).unwrap(), b"sentinel");
        assert_eq!(fs::read(&relative).unwrap(), b"relative sentinel");
        let _ = fs::remove_file(&relative);
        let _ = fs::remove_dir_all(outside.parent().unwrap());
        let _ = fs::remove_dir_all(&base);
    }

    /// Only a socket nobody listens on is stale: a regular file at the default
    /// socket path is left alone.
    #[cfg(unix)]
    #[test]
    fn the_heal_leaves_a_regular_file_at_the_socket_path() {
        let base = temp_base("heal-regular-file");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let socket = socket_path_of(&base);
        fs::write(&socket, b"not a socket").unwrap();
        publish_record(&pid_path, dead_pid(), &socket);

        let _ = clear_stale_daemon_socket(&base);

        assert_eq!(
            fs::read(&socket).ok().as_deref(),
            Some(&b"not a socket"[..]),
            "the heal removed a regular file at the socket path"
        );
        assert_entry_absent(&pid_path, "the stale record is cleared");
        let _ = fs::remove_dir_all(&base);
    }

    /// The same for a link at the default socket path to a file outside the
    /// project: the link and its target are left as they were.
    #[cfg(unix)]
    #[test]
    fn the_heal_leaves_a_link_at_the_socket_path() {
        let base = temp_base("heal-link");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let socket = socket_path_of(&base);
        let outside = temp_base("heal-link-outside");
        let sentinel = outside.join("sentinel.txt");
        fs::write(&sentinel, b"sentinel").unwrap();
        std::os::unix::fs::symlink(&sentinel, &socket).unwrap();
        publish_record(&pid_path, dead_pid(), &socket);

        let _ = clear_stale_daemon_socket(&base);

        assert!(
            fs::symlink_metadata(&socket).is_ok_and(|metadata| metadata.file_type().is_symlink()),
            "the heal removed a link at the socket path"
        );
        assert_eq!(fs::read(&sentinel).unwrap(), b"sentinel");
        assert_entry_absent(&pid_path, "the stale record is cleared");
        let _ = fs::remove_dir_all(&outside);
        let _ = fs::remove_dir_all(&base);
    }

    /// `to`, as a relative link target from the directory `from`.
    #[cfg(unix)]
    fn relative_target(from: &Path, to: &Path) -> PathBuf {
        let from: Vec<_> = from.components().collect();
        let to: Vec<_> = to.components().collect();
        let common = from
            .iter()
            .zip(&to)
            .take_while(|(left, right)| left == right)
            .count();
        let mut target = PathBuf::new();
        for _ in common..from.len() {
            target.push("..");
        }
        for component in &to[common..] {
            target.push(component.as_os_str());
        }
        target
    }

    /// Project A's `daemon.pid` is a relative link to project B's record, which
    /// names a live pid (this process). Returns A, B, A's pid path, B's pid path.
    #[cfg(unix)]
    fn link_to_another_projects_live_record(label: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let a = temp_base(&format!("{label}-a"));
        let b = temp_base(&format!("{label}-b"));
        create_rendezvous_dir(&a);
        create_rendezvous_dir(&b);
        let a_pid = pid_path_of(&a);
        let b_pid = pid_path_of(&b);
        publish_record(&b_pid, process::id(), &socket_path_of(&b));
        std::os::unix::fs::symlink(relative_target(a_pid.parent().unwrap(), &b_pid), &a_pid)
            .unwrap();
        assert_eq!(
            fs::read(&a_pid).unwrap(),
            fs::read(&b_pid).unwrap(),
            "precondition: the link resolves to B's record"
        );
        (a, b, a_pid, b_pid)
    }

    /// A daemon publishes its record as a regular file it renamed into place,
    /// so a link is no daemon's record, even one that resolves to another
    /// project's record of a live daemon: A's link is stale and is removed,
    /// and A's socket is A's own.
    #[cfg(unix)]
    #[test]
    fn a_link_to_another_projects_live_record_is_no_record() {
        let (a, b, a_pid, b_pid) = link_to_another_projects_live_record("link-record");
        let b_record = fs::read(&b_pid).unwrap();

        assert_eq!(read_pid_record(&a_pid), PidRecord::NotRegular);
        assert_eq!(live_daemon_owner(&a), None);
        let recorded = recorded_socket_path(&a).expect("resolve A's recorded socket");
        let cleared = clear_stale_daemon_lock(&a_pid, None);

        assert!(
            cleared,
            "a link to another project's live record must be cleared as stale"
        );
        assert_entry_absent(&a_pid, "the link itself is removed");
        assert_eq!(
            recorded,
            socket_path_of(&a),
            "A's socket must not come from B's record"
        );
        assert_eq!(
            fs::read(&b_pid).unwrap(),
            b_record,
            "B's record is untouched"
        );
        let _ = fs::remove_dir_all(&a);
        let _ = fs::remove_dir_all(&b);
    }

    /// A dangling link is no daemon's record: it is stale and removed.
    #[cfg(unix)]
    #[test]
    fn clear_stale_lock_removes_a_dangling_link() {
        let base = temp_base("clear-dangling");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        std::os::unix::fs::symlink(base.join("nowhere.pid"), &pid_path).unwrap();

        assert!(clear_stale_daemon_lock(&pid_path, None));
        assert_entry_absent(&pid_path, "a dangling link is removed");
        let _ = fs::remove_dir_all(&base);
    }

    /// A record longer than 64 KiB is not one a daemon wrote, even when it
    /// names a live pid (this process) padded with whitespace: it is stale and
    /// removed.
    #[cfg(unix)]
    #[test]
    fn clear_stale_lock_removes_an_oversized_record() {
        let base = temp_base("clear-oversized");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let live = DaemonLockInfo {
            pid: process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            socket_path: socket_path_of(&base),
            started_at: 1,
        };
        let mut oversized = encode_lock_info(&live).unwrap().into_bytes();
        oversized.resize(64 * 1024 + 1, b' ');
        fs::write(&pid_path, &oversized).unwrap();

        assert!(
            clear_stale_daemon_lock(&pid_path, None),
            "a record longer than 64 KiB is not one a daemon wrote"
        );
        assert_entry_absent(&pid_path, "an oversized record is removed");
        let _ = fs::remove_dir_all(&base);
    }

    /// Bytes that are not UTF-8 are no record either.
    #[cfg(unix)]
    #[test]
    fn clear_stale_lock_removes_a_record_that_is_not_utf8() {
        let base = temp_base("clear-not-utf8");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        fs::write(&pid_path, [0xff, 0xfe, b'{', b'}']).unwrap();

        assert!(
            clear_stale_daemon_lock(&pid_path, None),
            "bytes that are not UTF-8 are not a record"
        );
        assert_entry_absent(&pid_path, "a non-UTF-8 record is removed");
        let _ = fs::remove_dir_all(&base);
    }

    /// A live daemon publishes its own record again where a record of a live
    /// daemon is gone: a missing entry, a link, invalid bytes, a dead pid.
    #[test]
    fn a_live_daemon_republishes_a_record_that_no_longer_names_a_live_daemon() {
        let base = temp_base("reassert");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let tombstone = pid_path.with_file_name("uninitialized");
        let own = this_daemon_record(&socket_path_of(&base));
        let republished = |what: &str| {
            assert!(
                reassert_own_record(&pid_path, &own, &tombstone),
                "{what}: the record must be published again"
            );
            assert_eq!(
                read_pid_record(&pid_path).info(),
                Some(&own),
                "{what}: the entry is this daemon's regular record"
            );
        };

        republished("a missing entry");
        fs::remove_file(&pid_path).unwrap();
        fs::write(&pid_path, b"not-a-record").unwrap();
        republished("invalid bytes");
        publish_record(&pid_path, dead_pid(), &socket_path_of(&base));
        republished("a dead pid");
        #[cfg(unix)]
        {
            fs::remove_file(&pid_path).unwrap();
            std::os::unix::fs::symlink(base.join("nowhere.pid"), &pid_path).unwrap();
            republished("a dangling link");
            assert!(
                !base.join("nowhere.pid").exists(),
                "the link target is not created"
            );
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// Nothing is written over this daemon's own record, a claim's
    /// placeholder, or while an interrupted uninit's tombstone exists.
    #[test]
    fn a_live_daemon_leaves_its_own_record_a_placeholder_and_a_tombstoned_index() {
        let base = temp_base("reassert-leave");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let tombstone = pid_path.with_file_name("uninitialized");
        let own = this_daemon_record(&socket_path_of(&base));

        fs::write(&pid_path, encode_lock_info(&own).unwrap()).unwrap();
        let mut other_socket = own.clone();
        other_socket.socket_path = PathBuf::from("elsewhere.sock");
        assert!(!reassert_own_record(&pid_path, &other_socket, &tombstone));
        assert_eq!(read_pid_record(&pid_path).info(), Some(&own));

        fs::write(&pid_path, b"").unwrap();
        assert!(!reassert_own_record(&pid_path, &own, &tombstone));
        assert_eq!(read_pid_record(&pid_path), PidRecord::Empty);

        fs::remove_file(&pid_path).unwrap();
        fs::write(&tombstone, b"").unwrap();
        assert!(!reassert_own_record(&pid_path, &own, &tombstone));
        assert_eq!(read_pid_record(&pid_path), PidRecord::Missing);
        let _ = fs::remove_dir_all(&base);
    }

    /// Nor over the record of another live daemon: the owner question is not
    /// this daemon's to settle.
    #[cfg(unix)]
    #[test]
    fn a_live_daemon_leaves_another_live_daemons_record() {
        let base = temp_base("reassert-other");
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        let tombstone = pid_path.with_file_name("uninitialized");
        let own = this_daemon_record(&socket_path_of(&base));
        let other = std::os::unix::process::parent_id();
        assert!(is_process_alive(other), "precondition: the parent is alive");
        publish_record(&pid_path, other, &socket_path_of(&base));

        assert!(!reassert_own_record(&pid_path, &own, &tombstone));
        assert_eq!(
            read_pid_record(&pid_path).info().map(|info| info.pid),
            Some(other)
        );
        let _ = fs::remove_dir_all(&base);
    }

    /// What a repository may have put under a daemon temp record's name: a
    /// link to a file outside the index directory, or a link to a path there
    /// that does not exist.
    #[cfg(unix)]
    #[derive(Clone, Copy, Debug)]
    enum TempLink {
        Sentinel,
        Dangling,
    }

    /// Run `write` (which writes `tmp` on its way to `pid_path`) with
    /// `planted` at `tmp`, then check that nothing outside the index directory
    /// changed and that `pid_path` ends a regular record `check` accepts.
    #[cfg(unix)]
    fn assert_temp_record_never_written_through(
        label: &str,
        planted: TempLink,
        tmp_of: impl Fn(&Path) -> PathBuf,
        prepare: impl Fn(&Path),
        write: impl Fn(&Path, &Path),
        check: impl Fn(&DaemonLockInfo) -> bool,
    ) {
        let label = &format!("{label}-{planted:?}").to_lowercase();
        let base = temp_base(label);
        let outside = temp_base(&format!("{label}-outside"));
        create_rendezvous_dir(&base);
        let pid_path = pid_path_of(&base);
        prepare(&base);
        let sentinel = outside.join("sentinel");
        fs::write(&sentinel, b"SENTINEL\n").unwrap();
        let missing = outside.join("missing");
        let target = match planted {
            TempLink::Sentinel => &sentinel,
            TempLink::Dangling => &missing,
        };
        let tmp = tmp_of(&pid_path);
        std::os::unix::fs::symlink(target, &tmp).unwrap();

        write(&base, &pid_path);

        let what = format!("{label} with {} {planted:?}", tmp.display());
        assert_eq!(
            String::from_utf8_lossy(&fs::read(&sentinel).unwrap()),
            "SENTINEL\n",
            "{what}: the file outside the index directory changed"
        );
        assert!(
            fs::symlink_metadata(&missing).is_err(),
            "{what}: {} was created outside the index directory",
            missing.display()
        );
        let mut entries: Vec<_> = fs::read_dir(&outside)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        entries.sort();
        assert_eq!(entries, ["sentinel"], "{what}: new entries outside");
        match read_pid_record(&pid_path) {
            PidRecord::Record { info, .. } => assert!(
                check(&info),
                "{what}: {} holds an unexpected record {info:?}",
                pid_path.display()
            ),
            other => panic!(
                "{what}: {} is no regular record: {other:?}",
                pid_path.display()
            ),
        }
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&outside);
    }

    /// The claim's temp record `daemon.pid.<pid>.tmp` is written as a new
    /// file: a link planted under that name is neither written through nor
    /// renamed into place.
    #[cfg(unix)]
    fn assert_claim_never_writes_through(planted: TempLink) {
        assert_temp_record_never_written_through(
            "tmp-link",
            planted,
            |pid_path| pid_path.with_extension(format!("pid.{}.tmp", process::id())),
            |_| {},
            |base, _| {
                let acquired = try_acquire_daemon_lock(base).expect("acquire");
                assert!(matches!(acquired, AcquireResult::Acquired { .. }));
            },
            |info| info.pid == process::id(),
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_claim_never_writes_through_a_link_at_its_temp_record() {
        assert_claim_never_writes_through(TempLink::Sentinel);
    }

    #[cfg(unix)]
    #[test]
    fn the_claim_never_creates_the_target_of_a_dangling_temp_record() {
        assert_claim_never_writes_through(TempLink::Dangling);
    }

    /// Nor the rewrite's temp record `daemon.pid.<pid>.bound`.
    #[cfg(unix)]
    fn assert_socket_rewrite_never_writes_through(planted: TempLink) {
        let moved = PathBuf::from("moved.sock");
        assert_temp_record_never_written_through(
            "bound-link",
            planted,
            |pid_path| pid_path.with_extension(format!("pid.{}.bound", process::id())),
            |base| {
                let acquired = try_acquire_daemon_lock(base).expect("acquire");
                assert!(matches!(acquired, AcquireResult::Acquired { .. }));
            },
            |_, pid_path| {
                rewrite_lock_socket_path(pid_path, &moved).expect("rewrite");
            },
            |info| info.pid == process::id() && info.socket_path == moved,
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_socket_rewrite_never_writes_through_a_link_at_its_temp_record() {
        assert_socket_rewrite_never_writes_through(TempLink::Sentinel);
    }

    #[cfg(unix)]
    #[test]
    fn the_socket_rewrite_never_creates_the_target_of_a_dangling_temp_record() {
        assert_socket_rewrite_never_writes_through(TempLink::Dangling);
    }

    /// Nor the republish's temp record `daemon.pid.<pid>.reassert`.
    #[cfg(unix)]
    fn assert_republish_never_writes_through(planted: TempLink) {
        assert_temp_record_never_written_through(
            "reassert-link",
            planted,
            |pid_path| pid_path.with_extension(format!("pid.{}.reassert", process::id())),
            |_| {},
            |base, pid_path| {
                let own = this_daemon_record(&socket_path_of(base));
                let tombstone = pid_path.with_file_name("uninitialized");
                assert!(reassert_own_record(pid_path, &own, &tombstone));
            },
            |info| info.pid == process::id(),
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_republish_never_writes_through_a_link_at_its_temp_record() {
        assert_republish_never_writes_through(TempLink::Sentinel);
    }

    #[cfg(unix)]
    #[test]
    fn the_republish_never_creates_the_target_of_a_dangling_temp_record() {
        assert_republish_never_writes_through(TempLink::Dangling);
    }
}

/// The verdicts of [`judge_daemon_owner`], over a probe that answers from a
/// script: no socket, process or clock is involved.
#[cfg(test)]
mod owner_tests {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::*;

    const RECORD_PID: u32 = 4_100_001;
    const OTHER_PID: u32 = 4_100_002;
    const NOW: u128 = 1_800_000_000_000;

    /// Scripted answers, and the candidates asked with their budgets.
    struct Script {
        record: PidRecord,
        candidates: Vec<PathBuf>,
        answers: HashMap<PathBuf, HelloAnswer>,
        alive: Vec<u32>,
        writer_held: bool,
        descriptions: HashMap<u32, ProcessDescription>,
        asked: RefCell<Vec<(PathBuf, Duration)>>,
    }

    impl Script {
        fn new(record: PidRecord) -> Self {
            Self {
                record,
                candidates: vec![candidate(0), candidate(1)],
                answers: HashMap::new(),
                alive: Vec::new(),
                writer_held: false,
                descriptions: HashMap::new(),
                asked: RefCell::new(Vec::new()),
            }
        }

        fn answer(mut self, index: usize, answer: HelloAnswer) -> Self {
            self.answers.insert(candidate(index), answer);
            self
        }

        fn alive(mut self, pid: u32) -> Self {
            self.alive.push(pid);
            self
        }

        fn running(mut self, pid: u32, exe: &str, argv: &[&str]) -> Self {
            let description = ProcessDescription {
                pid,
                exe_name: Some(exe.to_string()),
                command_line: Some(CommandLine::Argv(
                    argv.iter().map(ToString::to_string).collect(),
                )),
                short_name: None,
                started_at: None,
                boot_start: None,
            };
            self.descriptions.insert(pid, description);
            self.alive(pid)
        }

        fn asked(&self) -> Vec<PathBuf> {
            self.asked
                .borrow()
                .iter()
                .map(|(path, _)| path.clone())
                .collect()
        }
    }

    impl OwnerProbe for Script {
        fn pid_path(&self) -> &Path {
            Path::new("/project/.codegraph/daemon.pid")
        }

        fn record(&self) -> PidRecord {
            self.record.clone()
        }

        fn candidates(&self, _record: Option<&DaemonLockInfo>) -> Vec<PathBuf> {
            self.candidates.clone()
        }

        fn hello(&self, candidate: &Path, budget: Duration) -> HelloAnswer {
            self.asked
                .borrow_mut()
                .push((candidate.to_path_buf(), budget));
            self.answers
                .get(candidate)
                .cloned()
                .unwrap_or(HelloAnswer::Nobody)
        }

        fn alive(&self, pid: u32) -> bool {
            self.alive.contains(&pid)
        }

        fn writer_held(&self) -> bool {
            self.writer_held
        }

        fn describe(&self, pid: u32) -> Option<ProcessDescription> {
            self.descriptions.get(&pid).cloned()
        }

        fn now_millis(&self) -> u128 {
            NOW
        }
    }

    fn candidate(index: usize) -> PathBuf {
        PathBuf::from(format!("/project/.codegraph/candidate-{index}.sock"))
    }

    /// A decoded record naming `pid`, published at `started_at`.
    fn record_of(pid: u32, started_at: u128) -> PidRecord {
        let info = DaemonLockInfo {
            pid,
            version: env!("CARGO_PKG_VERSION").to_string(),
            socket_path: candidate(0),
            started_at,
        };
        PidRecord::Record {
            raw: encode_lock_info(&info).unwrap(),
            info,
        }
    }

    /// A record published long ago naming `pid`.
    fn old_record(pid: u32) -> PidRecord {
        record_of(pid, 1)
    }

    fn judge(script: &Script) -> DaemonOwner {
        judge_daemon_owner(script, None)
    }

    fn stale_reason(owner: &DaemonOwner) -> Option<StaleReason> {
        match owner {
            DaemonOwner::Stale(stale) => Some(stale.reason()),
            _ => None,
        }
    }

    #[test]
    fn a_daemon_answering_as_the_recorded_pid_is_live() {
        let script = Script::new(old_record(RECORD_PID))
            .alive(RECORD_PID)
            .answer(0, HelloAnswer::Daemon { pid: RECORD_PID });
        assert_eq!(
            judge(&script),
            DaemonOwner::Live {
                pid: RECORD_PID,
                socket: candidate(0)
            }
        );
        assert_eq!(
            *script.asked.borrow(),
            vec![(candidate(0), OWNER_HELLO_BUDGET)],
            "the first candidate answered, so no other is asked"
        );
    }

    /// A daemon answering for a record that names a dead pid, another
    /// program, or nothing is live as the pid its hello names, at the
    /// candidate it answered at rather than the one the record names.
    #[test]
    fn a_daemon_answering_for_an_out_of_date_record_is_live_as_itself() {
        let records = [
            old_record(RECORD_PID),
            old_record(OTHER_PID),
            PidRecord::Missing,
            PidRecord::NotRegular,
        ];
        for record in records {
            let script = Script::new(record.clone())
                .running(OTHER_PID, "sleep", &["sleep", "300"])
                .answer(1, HelloAnswer::Daemon { pid: 4_100_003 });
            assert_eq!(
                judge(&script),
                DaemonOwner::Live {
                    pid: 4_100_003,
                    socket: candidate(1)
                },
                "{record:?}"
            );
        }
    }

    /// Only the rendezvous a client connects to makes the owner unproven: a
    /// squatter at another candidate does not keep the project's daemon out.
    #[test]
    fn an_unproven_listener_counts_only_at_the_first_candidate() {
        let first = Script::new(old_record(RECORD_PID))
            .alive(RECORD_PID)
            .answer(0, HelloAnswer::Unproven("another user".to_string()));
        assert_eq!(
            judge(&first),
            DaemonOwner::Unproven {
                reason: "another user".to_string()
            }
        );
        let later = Script::new(PidRecord::Missing)
            .answer(1, HelloAnswer::Unproven("another user".to_string()));
        assert_eq!(judge(&later), DaemonOwner::Absent);
        let behind = Script::new(PidRecord::Missing)
            .answer(0, HelloAnswer::Unproven("another user".to_string()))
            .answer(1, HelloAnswer::Daemon { pid: OTHER_PID });
        assert_eq!(
            judge(&behind),
            DaemonOwner::Live {
                pid: OTHER_PID,
                socket: candidate(1)
            },
            "a daemon of the project answering elsewhere is still live"
        );
    }

    /// A listener of this user that sends no hello proves nothing either way:
    /// the record decides.
    #[test]
    fn a_silent_listener_leaves_the_verdict_to_the_record() {
        let script = Script::new(old_record(RECORD_PID)).answer(0, HelloAnswer::Silent);
        assert_eq!(
            stale_reason(&judge(&script)),
            Some(StaleReason::Dead { pid: RECORD_PID })
        );
    }

    #[test]
    fn records_naming_no_live_process_are_stale_or_absent() {
        let cases = [
            (
                old_record(RECORD_PID),
                Some(StaleReason::Dead { pid: RECORD_PID }),
            ),
            (record_of(0, NOW), Some(StaleReason::Dead { pid: 0 })),
            (PidRecord::NotRegular, Some(StaleReason::NoRecord)),
            (PidRecord::Invalid, Some(StaleReason::NoRecord)),
        ];
        for (record, reason) in cases {
            let owner = judge(&Script::new(record.clone()));
            assert_eq!(stale_reason(&owner), reason, "{record:?}: {owner:?}");
        }
        assert_eq!(judge(&Script::new(PidRecord::Missing)), DaemonOwner::Absent);
        assert_eq!(
            judge(&Script::new(PidRecord::Empty)),
            DaemonOwner::Starting { pid: None },
            "a claim's placeholder is a daemon starting"
        );
        assert!(matches!(
            judge(&Script::new(PidRecord::Unreadable)),
            DaemonOwner::Unreadable { .. }
        ));
    }

    #[test]
    fn a_live_pid_with_the_writer_slot_held_is_busy() {
        let mut script = Script::new(old_record(OTHER_PID)).running(OTHER_PID, "sleep", &["sleep"]);
        script.writer_held = true;
        assert_eq!(judge(&script), DaemonOwner::Busy { pid: OTHER_PID });
    }

    /// A record published in `[now - 10 s, now + 1 s]` is a daemon starting,
    /// whatever its pid runs; one outside it is judged by what the pid runs.
    #[test]
    fn a_record_published_moments_ago_is_starting() {
        for started_at in [NOW - 10_000, NOW, NOW + 1_000] {
            let script = Script::new(record_of(OTHER_PID, started_at)).running(
                OTHER_PID,
                "sleep",
                &["sleep", "300"],
            );
            assert_eq!(
                judge(&script),
                DaemonOwner::Starting {
                    pid: Some(OTHER_PID)
                },
                "published at now{:+} ms",
                started_at.cast_signed() - NOW.cast_signed()
            );
        }
        for started_at in [NOW - 10_001, NOW + 1_001, u128::MAX] {
            let script = Script::new(record_of(OTHER_PID, started_at)).running(
                OTHER_PID,
                "sleep",
                &["sleep", "300"],
            );
            assert_eq!(
                stale_reason(&judge(&script)),
                Some(StaleReason::OtherProgram { pid: OTHER_PID }),
                "published at {started_at}"
            );
        }
    }

    /// A pid given to another program, as the OS shows it, is no daemon: the
    /// record is stale. The pid of another user's process whose executable
    /// cannot be read is judged by its arguments.
    #[test]
    fn a_record_naming_another_program_is_stale() {
        let running = Script::new(old_record(OTHER_PID)).running(OTHER_PID, "sleep", &["sleep"]);
        assert_eq!(
            stale_reason(&judge(&running)),
            Some(StaleReason::OtherProgram { pid: OTHER_PID })
        );
        let mut init = Script::new(old_record(1)).alive(1);
        init.descriptions.insert(
            1,
            ProcessDescription {
                pid: 1,
                exe_name: None,
                command_line: Some(CommandLine::Argv(vec!["/sbin/init".to_string()])),
                short_name: Some("systemd".to_string()),
                started_at: None,
                boot_start: None,
            },
        );
        assert_eq!(
            stale_reason(&judge(&init)),
            Some(StaleReason::OtherProgram { pid: 1 })
        );
    }

    #[test]
    fn a_codegraph_server_that_does_not_answer_is_unresponsive() {
        let argv = ["/opt/bin/codegraph", "serve", "--mcp", "--path", "/project"];
        let script = Script::new(old_record(OTHER_PID)).running(OTHER_PID, "codegraph", &argv);
        assert_eq!(
            judge(&script),
            DaemonOwner::Unresponsive(UnresponsiveOwner {
                pid: OTHER_PID,
                kind: HolderKind::CodeGraphServer,
                runs: Some(argv.join(" ")),
                pid_path: script.pid_path().to_path_buf(),
            })
        );
    }

    /// A CodeGraph server that started later than its record was published
    /// is not the daemon that published it: the OS gave the dead daemon's
    /// pid to another CodeGraph process. The record is stale. One that
    /// started no later than the slack after it is that daemon, unresponsive.
    #[test]
    fn a_codegraph_server_that_started_after_its_record_is_not_its_daemon() {
        let argv = [
            "/opt/bin/codegraph",
            "serve",
            "--mcp",
            "--path",
            "/elsewhere",
        ];
        let published = NOW - 60_000;
        let judged = |after_ms: u128| {
            let mut script =
                Script::new(record_of(OTHER_PID, published)).running(OTHER_PID, "codegraph", &argv);
            let started = u64::try_from(published + after_ms).unwrap();
            script.descriptions.get_mut(&OTHER_PID).unwrap().started_at =
                Some(UNIX_EPOCH + Duration::from_millis(started));
            judge(&script)
        };
        for after_ms in [0, 1_000, 2_000] {
            let owner = judged(after_ms);
            assert!(
                matches!(owner, DaemonOwner::Unresponsive(_)),
                "started {after_ms} ms after its record: {owner:?}"
            );
        }
        for after_ms in [2_001, 30_000] {
            let owner = judged(after_ms);
            assert_eq!(
                stale_reason(&owner),
                Some(StaleReason::StartedLater { pid: OTHER_PID }),
                "started {after_ms} ms after its record: {owner:?}"
            );
        }
    }

    /// Nothing the OS says is no evidence: the record stays.
    #[test]
    fn a_process_the_os_does_not_describe_is_unresponsive() {
        let script = Script::new(old_record(OTHER_PID)).alive(OTHER_PID);
        assert_eq!(
            judge(&script),
            DaemonOwner::Unresponsive(UnresponsiveOwner {
                pid: OTHER_PID,
                kind: HolderKind::Unknown,
                runs: None,
                pid_path: script.pid_path().to_path_buf(),
            })
        );
    }

    /// The daemon judging its own project: its own socket is not asked, and a
    /// hello naming it at another candidate is no other daemon's. A client
    /// asking the same candidates finds it live.
    #[test]
    fn this_daemons_own_socket_and_hello_are_no_other_daemon() {
        let own = process::id();
        let script = || {
            Script::new(old_record(RECORD_PID))
                .answer(0, HelloAnswer::Daemon { pid: own })
                .answer(1, HelloAnswer::Daemon { pid: own })
        };
        let as_daemon = script();
        let owner = judge_daemon_owner(&as_daemon, Some(&candidate(0)));
        assert_eq!(
            stale_reason(&owner),
            Some(StaleReason::Dead { pid: RECORD_PID }),
            "{owner:?}"
        );
        assert_eq!(
            as_daemon.asked(),
            vec![candidate(1)],
            "the daemon's own socket was asked"
        );
        let as_client = script();
        assert_eq!(
            judge(&as_client),
            DaemonOwner::Live {
                pid: own,
                socket: candidate(0)
            }
        );
    }

    #[test]
    fn no_more_candidates_are_asked_than_the_total_budget_allows() {
        let mut script = Script::new(PidRecord::Missing);
        script.candidates = (0..6).map(candidate).collect();
        assert_eq!(judge(&script), DaemonOwner::Absent);
        let asked = script.asked.borrow();
        assert_eq!(asked.len(), 4, "{asked:?}");
        assert!(
            asked
                .iter()
                .all(|(_, budget)| *budget == OWNER_HELLO_BUDGET)
        );
        let total: Duration = asked.iter().map(|(_, budget)| *budget).sum();
        assert!(total <= OWNER_HELLO_TOTAL, "{total:?}");
    }

    #[test]
    fn the_message_names_the_process_what_it_runs_and_how_to_clear_it() {
        let stop = if cfg!(windows) {
            "taskkill /PID 77 /F"
        } else {
            "kill 77"
        };
        let server = UnresponsiveOwner {
            pid: 77,
            kind: HolderKind::CodeGraphServer,
            runs: Some("codegraph serve --mcp --path /p".to_string()),
            pid_path: PathBuf::from("/p/.codegraph/daemon.pid"),
        };
        let message = server.message();
        for part in [
            "Process 77 runs a CodeGraph server",
            "`codegraph serve --mcp --path /p`",
            stop,
            "delete /p/.codegraph/daemon.pid",
        ] {
            assert!(message.contains(part), "{part:?} is missing: {message}");
        }
        let unknown = UnresponsiveOwner {
            kind: HolderKind::Unknown,
            runs: None,
            ..server
        };
        let message = unknown.message();
        for part in [
            "Process 77 holds this project's daemon record /p/.codegraph/daemon.pid",
            "could not tell what it runs",
            stop,
            "delete /p/.codegraph/daemon.pid",
        ] {
            assert!(message.contains(part), "{part:?} is missing: {message}");
        }
    }

    #[test]
    fn what_a_process_runs_is_quoted_escaped_and_bounded() {
        assert_eq!(
            printable("codegraph\u{1b}[2J serve\n"),
            "codegraph\\u{1b}[2J serve\\n"
        );
        let long = "x".repeat(RUNS_QUOTE_LIMIT + 50);
        let quoted = printable(&long);
        assert_eq!(quoted.chars().count(), RUNS_QUOTE_LIMIT + 1);
        assert!(quoted.ends_with('…'));
        let joined = ProcessDescription {
            pid: 9,
            exe_name: None,
            command_line: Some(CommandLine::Joined("codegraph serve --mcp".to_string())),
            short_name: None,
            started_at: None,
            boot_start: None,
        };
        assert_eq!(
            what_it_runs(&joined).as_deref(),
            Some("codegraph serve --mcp")
        );
        let exe_only = ProcessDescription {
            exe_name: Some("codegraph.exe".to_string()),
            command_line: None,
            ..joined
        };
        assert_eq!(what_it_runs(&exe_only).as_deref(), Some("codegraph.exe"));
    }

    /// A fresh project with its rendezvous directory, its path short enough
    /// for an in-root socket and the test sockets beside it: a runner's
    /// `TMPDIR` (macOS's is under /var/folders) can leave no room for a socket
    /// address, so Unix takes /tmp.
    fn project(label: &str) -> PathBuf {
        #[cfg(unix)]
        let parent = PathBuf::from("/tmp");
        #[cfg(not(unix))]
        let parent = std::env::temp_dir();
        let base = parent.join(format!(
            "cg-owner-{label}-{}-{}",
            process::id(),
            now_millis()
        ));
        fs::create_dir_all(&base).unwrap();
        let base = base.canonicalize().unwrap();
        fs::create_dir_all(rendezvous_dir(&base).unwrap()).unwrap();
        base
    }

    /// Publish a record naming `pid`; its bytes.
    fn write_record(project: &Path, pid: u32, started_at: u128) -> String {
        let info = DaemonLockInfo {
            pid,
            version: env!("CARGO_PKG_VERSION").to_string(),
            socket_path: daemon_socket_path(project).unwrap(),
            started_at,
        };
        let raw = encode_lock_info(&info).unwrap();
        fs::write(daemon_pid_path(project).unwrap(), &raw).unwrap();
        raw
    }

    /// A pid below `below` that no process has.
    fn dead_pid_below(below: u32) -> u32 {
        let mut candidate = below - 1;
        while candidate == process::id() || is_process_alive(candidate) {
            candidate -= 1;
        }
        candidate
    }

    #[test]
    fn a_stale_record_is_cleared_only_while_it_is_unchanged() {
        let project = project("clear");
        let pid_path = daemon_pid_path(&project).unwrap();
        let first = dead_pid_below(4_000_000_000);
        write_record(&project, first, 1);
        let Ok(DaemonOwner::Stale(stale)) = daemon_owner(&project) else {
            panic!("a dead pid's record is stale");
        };
        assert_eq!(stale.reason(), StaleReason::Dead { pid: first });
        // A pull replaces the record after it was judged.
        let replacement = write_record(&project, dead_pid_below(first), 2);
        assert!(!stale.clear(), "a record replaced since was removed");
        assert_eq!(fs::read_to_string(&pid_path).unwrap(), replacement);

        let Ok(DaemonOwner::Stale(stale)) = daemon_owner(&project) else {
            panic!("the replacement names a dead pid too");
        };
        assert!(stale.clear(), "the record judged stale goes");
        assert!(fs::symlink_metadata(&pid_path).is_err());
        assert!(stale.clear(), "a record already gone counts as cleared");
        let _ = fs::remove_dir_all(&project);
    }

    /// The system's answers: a record naming a child that runs `sleep` is
    /// stale, and one naming this process, a CodeGraph process whatever its
    /// arguments, stays while it is no older than this process.
    #[cfg(unix)]
    #[test]
    fn a_record_is_judged_by_what_its_live_process_runs() {
        let project = project("runs");
        // console-window-guard: a test's own child process.
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("start sleep");
        write_record(&project, child.id(), 1);
        let owner = daemon_owner(&project).unwrap();
        assert_eq!(
            stale_reason(&owner),
            Some(StaleReason::OtherProgram { pid: child.id() }),
            "{owner:?}"
        );
        // Published after this process started, and an hour ahead so that
        // it is no daemon starting either.
        write_record(&project, process::id(), now_millis() + 3_600_000);
        let owner = daemon_owner(&project).unwrap();
        assert!(
            matches!(
                &owner,
                DaemonOwner::Unresponsive(UnresponsiveOwner {
                    kind: HolderKind::CodeGraphServer,
                    ..
                })
            ),
            "{owner:?}"
        );
        let _ = child.kill();
        let _ = child.wait();
        let _ = fs::remove_dir_all(&project);
    }

    /// A record naming the process that judges it, published long before
    /// this process started: the dead daemon's pid is now this one's. The
    /// record is stale, so nobody is told to stop this process.
    #[test]
    fn a_record_naming_this_process_from_before_it_started_is_stale() {
        let project = project("before");
        write_record(&project, process::id(), 1);
        let owner = daemon_owner(&project).unwrap();
        assert_eq!(
            stale_reason(&owner),
            Some(StaleReason::StartedLater { pid: process::id() }),
            "{owner:?}"
        );
        let _ = fs::remove_dir_all(&project);
    }

    /// A listener at `socket` that sends `hello`, if any, on its first
    /// connection and holds it until the asker lets go.
    #[cfg(unix)]
    fn listener_saying(socket: &Path, hello: Option<String>) -> thread::JoinHandle<()> {
        let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                if let Some(hello) = hello {
                    let _ = stream.write_all(hello.as_bytes());
                }
                let _ = std::io::Read::read_to_end(&mut stream, &mut Vec::new());
            }
        })
    }

    /// A hello line naming `pid`, and `identity` unless it is `None`.
    #[cfg(unix)]
    fn hello_of(pid: u32, identity: Option<&str>) -> String {
        let mut hello = serde_json::json!({
            "codegraph": env!("CARGO_PKG_VERSION"),
            "pid": pid,
            "protocol": 1,
        });
        if let Some(identity) = identity {
            hello["projectIdentity"] = serde_json::json!(identity);
        }
        format!("{hello}\n")
    }

    #[cfg(unix)]
    #[test]
    fn a_listener_is_asked_for_its_hello_over_the_checked_connection() {
        let project = project("hello");
        let identity = crate::paths::index_paths(&project)
            .unwrap()
            .project_identity()
            .to_string();
        let cases = [
            (
                "same",
                Some(hello_of(4242, Some(&identity))),
                HelloAnswer::Daemon { pid: 4242 },
            ),
            (
                "older",
                Some(hello_of(4243, None)),
                HelloAnswer::Daemon { pid: 4243 },
            ),
            (
                "no-version",
                Some("{\"pid\":4244}\n".to_string()),
                HelloAnswer::Silent,
            ),
            ("silent", None, HelloAnswer::Silent),
        ];
        for (label, hello, expected) in cases {
            let socket = project.join(format!("{label}.sock"));
            let listener = listener_saying(&socket, hello);
            let answer = ask_for_hello(&socket, &identity, OWNER_HELLO_BUDGET);
            assert_eq!(answer, expected, "{label}");
            listener.join().unwrap();
        }
        let socket = project.join("other.sock");
        let listener = listener_saying(&socket, Some(hello_of(4245, Some("f00"))));
        let answer = ask_for_hello(&socket, &identity, OWNER_HELLO_BUDGET);
        assert!(
            matches!(&answer, HelloAnswer::Unproven(reason) if reason.contains("names project")),
            "{answer:?}"
        );
        listener.join().unwrap();
        assert_eq!(
            ask_for_hello(&project.join("none.sock"), &identity, OWNER_HELLO_BUDGET),
            HelloAnswer::Nobody
        );

        // The system probe asks the project's own rendezvous.
        let listener = listener_saying(
            &daemon_socket_path(&project).unwrap(),
            Some(hello_of(4246, Some(&identity))),
        );
        assert_eq!(
            daemon_owner(&project).unwrap(),
            DaemonOwner::Live {
                pid: 4246,
                socket: daemon_socket_path(&project).unwrap()
            }
        );
        listener.join().unwrap();
        let _ = fs::remove_dir_all(&project);
    }
}
