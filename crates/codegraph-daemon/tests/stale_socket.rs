//! Fix A — daemon stale-socket robustness (rmcp-migration).
//!
//! Root-caused production bug: a stdio `serve --mcp` on a project whose daemon
//! DIED but left a stale `daemon.sock` behind hung until the MCP client timed
//! out. `daemon_already_running` correctly saw the pid as dead and spawned a
//! fresh daemon, but the residual failure was the attach path connecting to the
//! recorded socket (`socket_path.exists()` true) and reading the daemon hello
//! with NO bound — a dead/half-open/orphaned socket blocked forever.
//!
//! These tests pin the two guarantees:
//!   1. `attach_to_daemon` against a stale/orphaned unix socket RETURNS an Err
//!      within a bounded time (never hangs).
//!   2. The stale-socket self-heal helper clears the leftover `daemon.sock` +
//!      `daemon.pid` when the recorded pid is dead, so the NEXT startup spawns a
//!      fresh daemon cleanly.
//!
//! Both operate on the v2 rendezvous identities resolved through `IndexPaths`.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codegraph_core::IndexPaths;
use codegraph_daemon::{
    DaemonLockInfo, attach_to_daemon, clear_stale_daemon_socket, daemon_pid_path,
    daemon_socket_candidates, daemon_socket_path, encode_lock_info, recorded_socket_path,
};

// A pid that is not a live process on any sane Unix host.
const DEAD_PID: u32 = 999_999_999;
// Generous wall-clock ceiling: comfortably above the daemon hello timeout
// (2s) so a healthy machine never flakes, while still failing fast if the
// attach path ignores its bound entirely (the old behavior hung forever).
const ATTACH_CEILING: Duration = Duration::from_secs(4);

/// 1. A stale unix socket FILE (created by a `UnixListener` that was then
///    dropped, leaving the filesystem entry with nothing accepting) must not
///    hang the attach: `attach_to_daemon` returns an Err within the bound.
#[test]
fn attach_to_orphaned_socket_returns_err_within_bound() {
    let project = temp_project("orphaned-sock");
    let socket_path = socket_path_of(&project);

    // Bind a listener to create the .sock file, then DROP it: the filesystem
    // entry survives but nothing is accepting. A connect either refuses or
    // (on some kernels) succeeds-then-EOFs — in every case the attach MUST NOT
    // block waiting for a hello.
    {
        let listener =
            std::os::unix::net::UnixListener::bind(&socket_path).expect("bind stale unix listener");
        drop(listener);
    }
    assert!(
        socket_path.exists(),
        "the orphaned .sock file must still be present (stale artifact)"
    );

    let started = Instant::now();
    let result = attach_to_daemon(&socket_path);
    let elapsed = started.elapsed();

    assert!(
        result.is_err(),
        "attaching to an orphaned socket (no live daemon) must return Err, not a client"
    );
    assert!(
        elapsed < ATTACH_CEILING,
        "attach to a stale socket must be bounded, not hang (elapsed {elapsed:?})"
    );

    let _ = fs::remove_dir_all(project);
}

/// 1b. A plain FILE at the `.sock` path (not even a socket) must also fail fast
///     — this is the `touch <current-root>/daemon.sock` shape of the leftover.
#[test]
fn attach_to_plain_file_socket_returns_err_within_bound() {
    let project = temp_project("plain-file-sock");
    let socket_path = socket_path_of(&project);
    fs::write(&socket_path, b"not a socket").expect("write plain file at sock path");

    let started = Instant::now();
    let result = attach_to_daemon(&socket_path);
    let elapsed = started.elapsed();

    assert!(
        result.is_err(),
        "attaching to a plain file at the socket path must return Err"
    );
    assert!(
        elapsed < ATTACH_CEILING,
        "attach to a non-socket file must be bounded, not hang (elapsed {elapsed:?})"
    );

    let _ = fs::remove_dir_all(project);
}

/// 2. Stale self-heal: given a project with a stale `daemon.pid` (dead pid) +
///    a leftover `daemon.sock`, `clear_stale_daemon_socket` removes BOTH so a
///    subsequent spawn starts fresh. It must return `true` (healed).
#[test]
fn clear_stale_daemon_socket_removes_dead_pid_sock_and_lock() {
    let project = temp_project("self-heal-dead");
    let pid_path = pid_path_of(&project);
    let socket_path = socket_path_of(&project);

    write_lock(&pid_path, DEAD_PID, &socket_path);
    // Leave an orphaned socket file behind (the crashed daemon's residue).
    {
        let listener =
            std::os::unix::net::UnixListener::bind(&socket_path).expect("bind stale unix listener");
        drop(listener);
    }
    assert!(pid_path.exists(), "precondition: stale pid file present");
    assert!(
        socket_path.exists(),
        "precondition: stale sock file present"
    );

    let healed = clear_stale_daemon_socket(&project);

    assert!(
        healed,
        "a stale sock + dead-pid lock must be healed (report true)"
    );
    assert!(
        !pid_path.exists(),
        "the stale daemon.pid must be removed by self-heal"
    );
    assert!(
        !socket_path.exists(),
        "the stale daemon.sock must be removed by self-heal"
    );

    let _ = fs::remove_dir_all(project);
}

/// 2b. Self-heal MUST NOT touch a lock held by a LIVE pid: if the recorded pid
///     is alive (our own process), the sock/pid are left intact and it reports
///     `false` (not healed).
#[test]
fn clear_stale_daemon_socket_preserves_live_pid_lock() {
    let project = temp_project("self-heal-live");
    let pid_path = pid_path_of(&project);
    let socket_path = socket_path_of(&project);

    // Our own pid is alive — a live lock must never be cleared. A daemon
    // publishes its record after it starts; this one is an hour ahead, so it
    // postdates this process and names no daemon still starting.
    let published = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("a clock after 1970")
        .as_millis()
        + 3_600_000;
    write_lock_at(&pid_path, process::id(), &socket_path, published);
    {
        let listener =
            std::os::unix::net::UnixListener::bind(&socket_path).expect("bind unix listener");
        drop(listener);
    }

    let healed = clear_stale_daemon_socket(&project);

    assert!(!healed, "a live-pid lock must NOT be healed (report false)");
    assert!(
        pid_path.exists(),
        "a live-pid lock's pid file must be preserved"
    );

    let _ = fs::remove_dir_all(project);
}

/// 2c. Self-heal against the RECORDED socket: the socket removed is the one the
///     lock recorded (fallback-aware), not merely the default path. Proves the
///     helper reads `recorded_socket_path` rather than recomputing.
#[test]
fn clear_stale_daemon_socket_removes_recorded_fallback_socket() {
    let project = short_project();
    let pid_path = pid_path_of(&project);
    // Record a DIFFERENT socket than the default: the project's own tmpdir
    // candidate, which production falls back to when the in-root socket cannot
    // be bound. Only a candidate of this project is ever removed.
    let candidates = daemon_socket_candidates(&project).expect("resolve the socket candidates");
    let recorded = candidates[1].clone();
    assert_ne!(recorded, socket_path_of(&project));
    write_lock(&pid_path, DEAD_PID, &recorded);
    {
        let listener =
            std::os::unix::net::UnixListener::bind(&recorded).expect("bind recorded sock");
        drop(listener);
    }
    assert_eq!(
        recorded_socket_path(&project).expect("resolve recorded socket"),
        recorded,
        "precondition: lock records the fallback socket"
    );

    let healed = clear_stale_daemon_socket(&project);

    assert!(healed, "stale recorded socket + dead pid must heal");
    assert!(!recorded.exists(), "the RECORDED socket must be removed");
    assert!(!pid_path.exists(), "the stale pid must be removed");
    let _ = fs::remove_file(&recorded);

    let _ = fs::remove_dir_all(project);
}

fn write_lock(pid_path: &Path, pid: u32, socket_path: &Path) {
    write_lock_at(pid_path, pid, socket_path, 1);
}

/// [`write_lock`], published at `started_at` (epoch milliseconds).
fn write_lock_at(pid_path: &Path, pid: u32, socket_path: &Path, started_at: u128) {
    let info = DaemonLockInfo {
        pid,
        version: "test".to_string(),
        socket_path: socket_path.to_path_buf(),
        started_at,
    };
    fs::create_dir_all(pid_path.parent().expect("pid parent")).expect("create the rendezvous dir");
    fs::write(pid_path, encode_lock_info(&info).expect("serialize lock")).expect("write lock");
}

/// A real project directory whose v2 rendezvous dir exists. `IndexPaths` derives
/// the physical project identity from the filesystem object, so the project must
/// exist before any rendezvous path resolves.
fn temp_project(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "codegraph-daemon-stale-{name}-{}-{nanos}",
        process::id()
    ));
    fs::create_dir_all(&path).expect("create project");
    let path = path.canonicalize().expect("canonicalize project");
    let pid_path = pid_path_of(&path);
    fs::create_dir_all(pid_path.parent().expect("rendezvous dir"))
        .expect("create the v2 rendezvous dir");
    path
}

/// A project like [`temp_project`] but under `/tmp/cgs-<pid>-<seq>`, short
/// enough on every Unix for the in-root socket to be a candidate whatever
/// `TMPDIR` is (macOS runners have a long one, and canonicalize `/tmp` to
/// `/private/tmp`). Fails with the path when the in-root socket is still not the
/// chosen identity.
fn short_project() -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = Path::new("/tmp").join(format!("cgs-{}-{seq}", process::id()));
    // A directory left by an earlier process that had the same pid.
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("create project");
    let path = path.canonicalize().expect("canonicalize project");
    let pid_path = pid_path_of(&path);
    let rendezvous = pid_path.parent().expect("rendezvous dir");
    fs::create_dir_all(rendezvous).expect("create the v2 rendezvous dir");
    let in_root = IndexPaths::resolve(&path, None)
        .expect("resolve index paths")
        .daemon_socket();
    assert_eq!(
        socket_path_of(&path),
        in_root,
        "precondition: the in-root socket fits the POSIX limit: {}",
        in_root.display()
    );
    path
}

fn pid_path_of(project: &Path) -> PathBuf {
    daemon_pid_path(project).expect("resolve the v2 rendezvous pid path")
}

fn socket_path_of(project: &Path) -> PathBuf {
    daemon_socket_path(project).expect("resolve the v2 rendezvous socket identity")
}

/// On Unix other than Linux and Android a live listener whose accept backlog
/// is full refuses a connect, the answer a socket nobody listens on gives: the
/// heal and the start must not take such a listener's socket for a dead one.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
mod full_backlog {
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::Arc;
    use std::thread::{self, JoinHandle};

    use codegraph_daemon::{DaemonOptions, StartOrAttach, start_or_attach};
    use rustix::fd::OwnedFd;
    use rustix::io::Errno;
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketType};

    use super::*;

    /// How long the listener leaves its full backlog alone before it accepts
    /// one connection: later than the one probe that took it for dead, and
    /// 700 ms before the last probe of a one-second window.
    const ACCEPT_AFTER: Duration = Duration::from_millis(300);

    /// A live listener at `path` whose backlog of one is held full by
    /// connections it has not accepted, so a non-blocking connect to it is
    /// refused, until a thread accepts one of them [`ACCEPT_AFTER`] later.
    struct FullBacklog {
        listener: Arc<UnixListener>,
        _waiting: Vec<OwnedFd>,
        accepter: Option<JoinHandle<()>>,
    }

    impl FullBacklog {
        fn bind(path: &Path) -> Self {
            let address = SocketAddrUnix::new(path).expect("a socket address");
            let listener = rustix::net::socket(AddressFamily::UNIX, SocketType::STREAM, None)
                .expect("a listening socket");
            rustix::net::bind(&listener, &address).expect("bind the listener");
            rustix::net::listen(&listener, 1).expect("listen with a backlog of one");
            let mut waiting = Vec::new();
            loop {
                let client = rustix::net::socket(AddressFamily::UNIX, SocketType::STREAM, None)
                    .expect("a client socket");
                rustix::io::ioctl_fionbio(&client, true).expect("a non-blocking client");
                match rustix::net::connect(&client, &address) {
                    Ok(()) | Err(Errno::INPROGRESS) => waiting.push(client),
                    Err(Errno::CONNREFUSED) => break,
                    Err(other) => panic!("a connect to a listener that never accepts: {other}"),
                }
                assert!(waiting.len() < 64, "the backlog never filled");
            }
            // The accepter below must find a connection waiting.
            assert!(!waiting.is_empty(), "the listener queued no connection");
            let listener = Arc::new(UnixListener::from(listener));
            let accepting = Arc::clone(&listener);
            let accepter = thread::spawn(move || {
                thread::sleep(ACCEPT_AFTER);
                let _ = accepting.accept();
            });
            Self {
                listener,
                _waiting: waiting,
                accepter: Some(accepter),
            }
        }

        /// Whether a connection made through `path` still reaches this
        /// listener, once it has accepted what was queued.
        fn still_accepts(mut self, path: &Path) -> bool {
            if let Some(accepter) = self.accepter.take() {
                let _ = accepter.join();
            }
            if self.listener.set_nonblocking(true).is_err() {
                return false;
            }
            while self.listener.accept().is_ok() {}
            let Ok(_client) = UnixStream::connect(path) else {
                return false;
            };
            self.listener.accept().is_ok()
        }
    }

    impl Drop for FullBacklog {
        fn drop(&mut self) {
            if let Some(accepter) = self.accepter.take() {
                let _ = accepter.join();
            }
        }
    }

    /// The inode of the entry at `path` when the entry itself is a socket.
    fn socket_inode(path: &Path) -> Option<u64> {
        fs::symlink_metadata(path)
            .ok()
            .filter(|entry| entry.file_type().is_socket())
            .map(|entry| entry.ino())
    }

    fn quiet_options() -> DaemonOptions {
        DaemonOptions {
            run_mcp: false,
            watch: false,
            ..DaemonOptions::default()
        }
    }

    /// A record naming a dead pid does not make the socket of a listener whose
    /// backlog is full a dead one: the heal leaves the socket where it is, and
    /// a connection made through it still reaches the listener.
    #[test]
    fn the_heal_keeps_the_socket_of_a_listener_with_a_full_backlog() {
        let project = temp_project("full-backlog-heal");
        let socket_path = socket_path_of(&project);
        let listener = FullBacklog::bind(&socket_path);
        let inode = socket_inode(&socket_path).expect("the listener's socket is bound");
        write_lock(&pid_path_of(&project), DEAD_PID, &socket_path);

        let _ = clear_stale_daemon_socket(&project);

        let kept = socket_inode(&socket_path);
        let accepts = listener.still_accepts(&socket_path);
        let _ = fs::remove_file(&socket_path);
        let _ = fs::remove_dir_all(&project);
        assert_eq!(
            kept,
            Some(inode),
            "the heal removed the socket of a live listener whose backlog was full"
        );
        assert!(
            accepts,
            "a connection through the socket no longer reaches the listener"
        );
    }

    /// With no record, as when a running daemon's record is lost, a start does
    /// not take the socket of a listener whose backlog is full for a dead one:
    /// it reports the listener and leaves its socket where it is.
    #[test]
    fn a_start_keeps_the_socket_of_a_listener_with_a_full_backlog() {
        let project = temp_project("full-backlog-start");
        let socket_path = socket_path_of(&project);
        let listener = FullBacklog::bind(&socket_path);
        let inode = socket_inode(&socket_path).expect("the listener's socket is bound");

        let outcome = start_or_attach(&project, quiet_options());
        let kept = socket_inode(&socket_path);
        let answer = match outcome {
            Err(err) => format!("{err:#}"),
            Ok(StartOrAttach::Started(handle)) => {
                let _ = handle.stop();
                "a daemon started in place of the listener".to_string()
            }
            Ok(StartOrAttach::Attached(_)) => "the start attached to the listener".to_string(),
        };
        drop(listener);
        let _ = fs::remove_file(&socket_path);
        let _ = fs::remove_dir_all(&project);
        assert!(
            answer.contains("already listening"),
            "the start did not report the listener: {answer}"
        );
        assert_eq!(
            kept,
            Some(inode),
            "the start replaced the socket of a live listener whose backlog was full"
        );
    }

    /// A socket nobody listens on still goes, but only once it has refused
    /// every probe of the heal's one-second window.
    #[test]
    fn a_dead_socket_is_removed_after_the_window() {
        let project = temp_project("dead-socket-window");
        let socket_path = socket_path_of(&project);
        write_lock(&pid_path_of(&project), DEAD_PID, &socket_path);
        drop(UnixListener::bind(&socket_path).expect("bind a socket"));

        let started = Instant::now();
        let healed = clear_stale_daemon_socket(&project);
        let elapsed = started.elapsed();
        let left = socket_inode(&socket_path);
        let _ = fs::remove_file(&socket_path);
        let _ = fs::remove_dir_all(&project);
        assert!(healed, "a dead pid's record and a dead socket heal");
        assert_eq!(left, None, "the dead socket is removed");
        assert!(
            elapsed >= Duration::from_millis(750),
            "the dead socket was removed after {elapsed:?}, before its window could end"
        );
    }
}
