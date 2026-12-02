//! Lazy shared-daemon ownership for repositories reached through MCP
//! `projectPath`.
//!
//! The MCP crate owns only an injectable, session-bounded broker to avoid a
//! dependency cycle. This module is the concrete integration: for an existing
//! index it starts or attaches the per-project daemon, retains one passive
//! client connection for the caller's lifetime, then performs one synchronous
//! catch-up before the first tool result is allowed to return. The daemon owns
//! the sole long-lived watcher/writer capability.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use codegraph_core::IndexPaths;
use serde_json::{Value, json};

use crate::proxy::verify_daemon_hello;
use crate::session::read_daemon_hello;
use crate::transport::{Rendezvous, Stream, connect_reporting_pid};

const CONNECT_RETRY_INTERVAL: Duration = Duration::from_millis(25);
const CONNECT_BUDGET: Duration = Duration::from_secs(8);
const CONNECT_RESULT_MARGIN: Duration = Duration::from_millis(250);

/// A passive daemon client retained by one MCP session. The daemon registry
/// counts this connection, so one session closing cannot stop the watcher while
/// another session still retains its own lease. The mutex only supplies `Sync`;
/// after the initial client hello no further bytes are written through it.
#[derive(Debug)]
pub struct ProjectDaemonLease {
    _stream: Mutex<Stream>,
    daemon: AttachedDaemon,
}

impl ProjectDaemonLease {
    #[must_use]
    pub fn project_root(&self) -> &Path {
        &self.daemon.project_root
    }
}

impl codegraph_mcp::ProjectService for ProjectDaemonLease {
    /// See [`AttachedDaemon::is_live`].
    fn is_live(&self) -> bool {
        self.daemon.is_live()
    }
}

/// The daemon a lease attached to, and the index it served then.
#[derive(Debug)]
struct AttachedDaemon {
    project_root: PathBuf,
    /// The daemon's pid by its hello, which on Linux is also the pid the
    /// kernel reported for the process listening at the rendezvous; never the
    /// pid the record named, which a pull may have replaced before the attach.
    pid: u32,
    /// The index database the lease attached to, and its identity then.
    db_path: PathBuf,
    db_identity: Option<codegraph_store::PathIdentity>,
}

impl AttachedDaemon {
    /// Live while the daemon runs, the project's record still names it, and
    /// the index database is the same file it was: a daemon crash, a record
    /// naming another process, an `uninit`, or a re-created index each make the
    /// retained connection meaningless. A record naming another process makes
    /// the session attach afresh, which then attaches to whichever daemon
    /// answers for the project or starts one.
    fn is_live(&self) -> bool {
        let daemon_runs = crate::is_process_alive(self.pid);
        let record_names_it = recorded_daemon_pid(&self.project_root) == Some(self.pid);
        let index_unchanged = self.db_identity.is_some_and(|identity| {
            codegraph_store::PathIdentity::of(&self.db_path).ok() == Some(identity)
        });
        daemon_runs && record_names_it && index_unchanged
    }
}

/// Build the concrete broker used by CLI, HTTP, and nested daemon sessions.
/// Each broker owns at most the MCP crate's bounded number of explicit projects.
#[must_use]
pub fn project_service_broker(no_watch: bool) -> codegraph_mcp::ProjectServiceBroker {
    codegraph_mcp::ProjectServiceBroker::new(Arc::new(move |project_root| {
        service_or_unavailable(project_root, retain_project_daemon(project_root, no_watch))
    }))
}

/// The service handle for a retained lease. A rendezvous whose process is not
/// proven to be this user's daemon for the project leaves the project without
/// live services for this session: the handle holds nothing and is never
/// stale, so tool calls are answered from the index as it is, and nothing is
/// sent to that process, polled, or started against it again.
fn service_or_unavailable(
    project_root: &Path,
    lease: Result<ProjectDaemonLease>,
) -> Result<codegraph_mcp::ProjectServiceHandle> {
    match lease {
        Ok(lease) => Ok(Arc::new(lease) as codegraph_mcp::ProjectServiceHandle),
        Err(error) if crate::is_unproven(&error) => {
            tracing::info!(
                project = %project_root.display(),
                error = %format!("{error:#}"),
                "no live services for this project in this session: its daemon rendezvous is \
                 not proven to be this user's"
            );
            Ok(Arc::new(()) as codegraph_mcp::ProjectServiceHandle)
        }
        Err(error) => Err(error),
    }
}

/// Start/attach the existing project's shared daemon, retain a session
/// connection, and wait for one whole-project catch-up before returning.
///
/// The existing-index check precedes every process or sync action, so this path
/// never creates `.codegraph` and never turns an arbitrary `projectPath` into a
/// default project. The daemon starts first: its watcher is already subscribed
/// while the synchronous catch-up runs, closing the scan-to-watch gap. A
/// concurrent daemon startup catch-up is harmless because the permanent index
/// lease serializes writers; this final catch-up runs after whichever pass won
/// the lease and therefore observes its result before the tool query executes.
pub fn retain_project_daemon(project_root: &Path, no_watch: bool) -> Result<ProjectDaemonLease> {
    let project_root = live_service_root(project_root)?;

    if may_start_daemon(&project_root)? {
        // Owner-gated cleanup only; a live owner's rendezvous is never
        // removed. Several racing sessions may all spawn children, but the
        // daemon pid lock and writer.pid converge them onto exactly one owner.
        let _ = crate::clear_stale_daemon_socket(&project_root);
        let executable = std::env::current_exe().context("resolving codegraph executable")?;
        crate::spawn_detached_daemon_for_project_service(&executable, &project_root, no_watch)
            .context("starting shared daemon for explicit projectPath")?;
    }

    let lease = connect_project_daemon_bounded(project_root.clone())?;
    let outcome = codegraph_watch::sync_project_once(&project_root).with_context(|| {
        format!(
            "catching up explicit projectPath {} before its first result",
            project_root.display()
        )
    })?;
    if let Some(notice) = outcome.unstorable_notice() {
        tracing::warn!("catch-up sync {notice}");
    }
    Ok(lease)
}

/// Start/attach the existing project's shared daemon and retain a passive
/// session connection, WITHOUT the synchronous catch-up
/// [`retain_project_daemon`] waits for.
///
/// A cold-start stdio session uses this after it has already answered its
/// handshake: the session reads the index the daemon writes, and this
/// connection is what keeps the daemon from idle-exiting while the session
/// lives. A daemon started here therefore runs its usual startup catch-up.
pub fn retain_project_daemon_passive(
    project_root: &Path,
    no_watch: bool,
) -> Result<ProjectDaemonLease> {
    let project_root = live_service_root(project_root)?;
    if may_start_daemon(&project_root)? {
        let _ = crate::clear_stale_daemon_socket(&project_root);
        let executable = std::env::current_exe().context("resolving codegraph executable")?;
        crate::spawn_detached_daemon(&executable, &project_root, no_watch)
            .context("starting shared daemon for a stdio session")?;
    }
    connect_project_daemon_bounded(project_root)
}

/// Retain a passive connection to a daemon this process has just spawned,
/// waiting for its socket without starting another one: a fresh daemon may not
/// have published its pid yet, and a second spawn would only lose the pid-lock
/// race.
pub fn attach_project_daemon_passive(project_root: &Path) -> Result<ProjectDaemonLease> {
    let project_root = live_service_root(project_root)?;
    connect_project_daemon_bounded(project_root)
}

/// Resolve `project_root` to its index's project and refuse an unindexed root,
/// or one no background service may run against, before any process or sync
/// action, so no live-service path ever creates `.codegraph`.
fn live_service_root(project_root: &Path) -> Result<PathBuf> {
    live_service_root_with(project_root, codegraph_watch::live_services_refusal_reason)
}

/// [`live_service_root`] with the root guard given: `refusal` says why no
/// background service may run against a root, if none may.
fn live_service_root_with(
    project_root: &Path,
    refusal: fn(&Path) -> Option<String>,
) -> Result<PathBuf> {
    // Judged before the index is resolved: a refused root is not probed, and
    // is not told to run `codegraph init`, which refuses it too. The guard
    // compares the real path as well, which is the project `resolve` yields.
    if let Some(reason) = refusal(project_root) {
        bail!(
            "refusing live services for {}: {reason}",
            project_root.display()
        );
    }
    let paths = IndexPaths::resolve(project_root, std::env::var("CODEGRAPH_DIR").ok().as_deref())?;
    let project_root = paths.project().to_path_buf();
    // Judged again on the project every service runs against, in case the
    // spelling given resolved to a folder the first check did not see.
    if let Some(reason) = refusal(&project_root) {
        bail!(
            "refusing live services for {}: {reason}",
            project_root.display()
        );
    }
    if !paths.current_root().is_dir() || !paths.current_db().is_file() {
        bail!(
            "refusing live services for unindexed project {}; run `codegraph init {}` first",
            project_root.display(),
            project_root.display()
        );
    }
    Ok(project_root)
}

/// Whether this session should start the project's daemon: only when its
/// record is stale or absent and no daemon of the project answers. A record
/// naming a process that may be a CodeGraph daemon but does not answer is an
/// error that says how to clear it, not a reason to wait for the connect
/// budget; any other owner is attached to.
fn may_start_daemon(project_root: &Path) -> Result<bool> {
    match crate::daemon_owner(project_root)? {
        crate::DaemonOwner::Stale(_) | crate::DaemonOwner::Absent => Ok(true),
        crate::DaemonOwner::Unresponsive(owner) => bail!("{}", owner.message()),
        _ => Ok(false),
    }
}

/// The pid the project's `daemon.pid` names, alive or not; `None` when it is
/// no record (missing, a link or another kind of entry, or not a record).
fn recorded_daemon_pid(project_root: &Path) -> Option<u32> {
    let pid_path = crate::daemon_pid_path(project_root).ok()?;
    crate::lock::read_pid_record_tolerant(&pid_path)
        .info()
        .map(|info| info.pid)
}

/// Whether a lease checks the pid a daemon's hello names against the pid the
/// kernel reports for the process listening at the rendezvous. Linux does: its
/// socket credentials name the process that called `listen(2)`. Elsewhere the
/// hello's pid is taken once the connection proved that the listener runs as
/// this user.
const LISTENER_PID_CHECKED: bool = cfg!(target_os = "linux");

/// The pid of the daemon whose `hello` a lease read, once
/// [`verify_daemon_hello`] accepted it. When `checked`, it must be
/// `listener_pid`, the pid the kernel reported for the listener: a hello
/// naming another process, or a listener the kernel shows no pid for (one in
/// another pid namespace), is no proven daemon of this project, and nothing is
/// written to it.
fn daemon_pid_of(
    hello: &Value,
    listener_pid: Option<u32>,
    checked: bool,
) -> Result<u32, crate::ConnectError> {
    let pid = hello
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|&pid| pid > 0);
    let Some(pid) = pid else {
        return Err(crate::ConnectError::Unproven(
            "its hello names no pid".to_string(),
        ));
    };
    if !checked || listener_pid == Some(pid) {
        return Ok(pid);
    }
    Err(crate::ConnectError::Unproven(match listener_pid {
        Some(listener) => {
            format!("its hello names pid {pid}, but the process listening there is pid {listener}")
        }
        None => format!(
            "its hello names pid {pid}, but the operating system shows no pid for the process \
             listening there"
        ),
    }))
}

/// Cross-platform bounded connect/hello. Named-pipe reads have no portable
/// socket timeout, so the whole attempt lives on a worker and the caller waits
/// on a monotonic channel deadline. A wedged peer can strand at most one worker
/// for this failed first-access attempt; it cannot wedge the MCP request thread.
fn connect_project_daemon_bounded(project_root: PathBuf) -> Result<ProjectDaemonLease> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(connect_project_daemon_until(&project_root, CONNECT_BUDGET));
    });
    match rx.recv_timeout(CONNECT_BUDGET + CONNECT_RESULT_MARGIN) {
        // The error keeps its type, so a caller can tell an unproven
        // rendezvous (`crate::is_unproven`) from a daemon that is not up yet.
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => bail!(
            "shared daemon did not become ready within {:?}",
            CONNECT_BUDGET
        ),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            bail!("shared daemon connection worker ended without a result")
        }
    }
}

fn connect_project_daemon_until(
    project_root: &Path,
    budget: Duration,
) -> Result<ProjectDaemonLease> {
    let deadline = Instant::now() + budget;
    let mut last_error = None;
    while Instant::now() < deadline {
        let socket_path = match crate::recorded_socket_path(project_root) {
            Ok(path) => path,
            Err(error) => {
                last_error = Some(format!("resolving daemon rendezvous: {error:#}"));
                std::thread::sleep(CONNECT_RETRY_INTERVAL);
                continue;
            }
        };
        let rendezvous = Rendezvous::from_socket_path(&socket_path);
        match connect_reporting_pid(&rendezvous) {
            Ok((mut stream, listener_pid)) => {
                let hello = read_daemon_hello(&mut stream).with_context(|| {
                    format!("reading shared daemon hello at {}", socket_path.display())
                })?;
                let project_identity = crate::paths::index_paths(project_root)?
                    .project_identity()
                    .to_string();
                match verify_daemon_hello(&hello, &project_identity) {
                    Ok(None) => {}
                    Ok(Some(_)) => bail!(
                        "shared daemon at {} has an incompatible version/protocol: {}",
                        socket_path.display(),
                        hello
                    ),
                    // Like an unproven connect: give up at once, with the typed error.
                    Err(error) => {
                        return Err(anyhow::Error::new(error).context(format!(
                            "reading shared daemon hello at {}",
                            socket_path.display()
                        )));
                    }
                }
                let pid =
                    daemon_pid_of(&hello, listener_pid, LISTENER_PID_CHECKED).map_err(|error| {
                        anyhow::Error::new(error).context(format!(
                            "reading shared daemon hello at {}",
                            socket_path.display()
                        ))
                    })?;
                let client_hello = json!({ "hostPid": std::process::id() }).to_string();
                writeln!(&mut stream, "{client_hello}")
                    .context("sending retained project-service client hello")?;
                stream
                    .flush()
                    .context("flushing retained project-service client hello")?;
                let db_path = IndexPaths::resolve(
                    project_root,
                    std::env::var("CODEGRAPH_DIR").ok().as_deref(),
                )
                .map(|paths| paths.current_db())
                .unwrap_or_default();
                return Ok(ProjectDaemonLease {
                    _stream: Mutex::new(stream),
                    daemon: AttachedDaemon {
                        project_root: project_root.to_path_buf(),
                        pid,
                        db_identity: codegraph_store::PathIdentity::of(&db_path).ok(),
                        db_path,
                    },
                });
            }
            // Who listens there will not change by asking again: give up at
            // once, with the typed error, instead of polling another user's process.
            Err(error @ crate::ConnectError::Unproven(_)) => {
                return Err(anyhow::Error::new(error).context(format!(
                    "connecting to daemon socket {}",
                    socket_path.display()
                )));
            }
            Err(error) => {
                last_error = Some(format!(
                    "connecting to daemon socket {}: {error:#}",
                    socket_path.display()
                ));
                std::thread::sleep(CONNECT_RETRY_INTERVAL);
            }
        }
    }
    bail!(
        "shared daemon was not reachable within {budget:?}: {}",
        last_error.unwrap_or_else(|| "no rendezvous became available".to_string())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unproven_rendezvous_leaves_the_project_without_live_services() {
        let unproven = Err(anyhow::Error::new(crate::ConnectError::Unproven(
            "another user".to_string(),
        ))
        .context("connecting to daemon socket"));
        let handle = service_or_unavailable(Path::new("/project"), unproven)
            .expect("an unproven rendezvous is served without live services, not an error");
        assert!(handle.is_live(), "the empty handle is never re-prepared");

        let down = Err(anyhow::anyhow!("shared daemon was not reachable within 8s"));
        assert!(
            service_or_unavailable(Path::new("/project"), down).is_err(),
            "any other failure stays an error, so a later call retries"
        );
    }

    #[test]
    fn unindexed_project_is_rejected_without_creating_state() {
        let root = std::env::temp_dir().join(format!(
            "codegraph-project-service-unindexed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let error = retain_project_daemon(&root, false).expect_err("unindexed must fail");
        assert!(error.to_string().contains("unindexed project"));
        assert!(!root.join(".codegraph").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    /// A root the guard refuses gets no live services, indexed or not, and
    /// is not told to run `codegraph init`.
    #[test]
    fn a_refused_root_is_refused_before_its_index_is_looked_at() {
        let fresh = |label: &str| {
            let root = std::env::temp_dir().join(format!(
                "codegraph-project-service-refused-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&root).unwrap();
            root
        };
        let refuse = |_: &Path| Some("refused for this test".to_string());
        let indexed = fresh("indexed");
        let paths = IndexPaths::resolve(&indexed, None).unwrap();
        std::fs::create_dir_all(paths.current_root()).unwrap();
        std::fs::write(paths.current_db(), b"").unwrap();
        let bare = fresh("bare");

        for root in [&indexed, &bare] {
            let message = format!(
                "{:#}",
                live_service_root_with(root, refuse).expect_err("a refused root must fail")
            );
            assert!(
                message.contains("refusing live services")
                    && message.contains("refused for this test")
                    && !message.contains("codegraph init"),
                "unexpected error for {}: {message}",
                root.display()
            );
        }
        assert!(!bare.join(".codegraph").exists());
        assert_eq!(
            live_service_root_with(&indexed, |_| None).unwrap(),
            paths.project(),
            "an indexed root the guard lets through is served"
        );
        let _ = std::fs::remove_dir_all(indexed);
        let _ = std::fs::remove_dir_all(bare);
    }

    /// The project the index resolves to is judged as well: a spelling the
    /// guard lets through, here a link, gets no live services when the folder
    /// it names is refused.
    #[cfg(unix)]
    #[test]
    fn the_project_the_index_resolves_to_is_judged_too() {
        const REFUSED: &str = "cg-live-refused-project";
        fn refuse_the_folder(path: &Path) -> Option<String> {
            (path.file_name() == Some(std::ffi::OsStr::new(REFUSED)))
                .then(|| "refused for this test".to_string())
        }
        let base = std::env::temp_dir().join(format!(
            "codegraph-project-service-resolved-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let project = base.join(REFUSED);
        std::fs::create_dir_all(&project).unwrap();
        let paths = IndexPaths::resolve(&project, None).unwrap();
        std::fs::create_dir_all(paths.current_root()).unwrap();
        std::fs::write(paths.current_db(), b"").unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&project, &link).unwrap();

        let outcome = live_service_root_with(&link, refuse_the_folder);
        let _ = std::fs::remove_dir_all(&base);
        let message = format!(
            "{:#}",
            outcome.expect_err("the folder the link names must be refused")
        );
        assert!(
            message.contains("refusing live services")
                && message.contains("refused for this test")
                && !message.contains("codegraph init"),
            "unexpected error: {message}"
        );
    }

    /// Live services use the shared guard: a folder it refuses whatever
    /// `HOME` is (a system folder on Unix, a UNC path on Windows) is refused
    /// as such, not as an unindexed project.
    #[test]
    fn live_services_use_the_shared_guard() {
        let refused = if cfg!(windows) {
            r"\\127.0.0.1\cg-no-such-share\cg-unc-probe"
        } else {
            "/proc"
        };
        let error = live_service_root(Path::new(refused)).expect_err("must be refused");
        let message = format!("{error:#}");
        assert!(
            message.starts_with("refusing live services for")
                && !message.contains("codegraph init"),
            "unexpected error: {message}"
        );
    }

    #[cfg(unix)]
    fn temp_project(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "codegraph-project-service-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root.canonicalize().unwrap()
    }

    /// Project A's `daemon.pid` is a relative link to project B's record of a
    /// live daemon (this process). A link is no daemon's record, so A has no
    /// live owner, and a session must not be led to B's daemon.
    #[cfg(unix)]
    #[test]
    fn a_link_to_another_projects_live_record_names_no_owner() {
        let a = temp_project("link-a");
        let b = temp_project("link-b");
        let a_pid = crate::daemon_pid_path(&a).unwrap();
        let b_pid = crate::daemon_pid_path(&b).unwrap();
        std::fs::create_dir_all(a_pid.parent().unwrap()).unwrap();
        std::fs::create_dir_all(b_pid.parent().unwrap()).unwrap();
        let record = crate::DaemonLockInfo {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            socket_path: crate::daemon_socket_path(&b).unwrap(),
            started_at: 1,
        };
        std::fs::write(&b_pid, crate::encode_lock_info(&record).unwrap()).unwrap();
        let b_from_a = Path::new("..")
            .join("..")
            .join(b.file_name().unwrap())
            .join(b_pid.strip_prefix(&b).unwrap());
        assert_eq!(
            a_pid.strip_prefix(&a).unwrap().components().count(),
            2,
            "precondition: A's record sits two levels below A"
        );
        std::os::unix::fs::symlink(&b_from_a, &a_pid).unwrap();
        assert_eq!(
            std::fs::read(&a_pid).unwrap(),
            std::fs::read(&b_pid).unwrap(),
            "precondition: the link resolves to B's record"
        );

        assert_eq!(recorded_daemon_pid(&a), None);
        assert!(
            may_start_daemon(&a).unwrap(),
            "B's live daemon must not count as A's owner"
        );
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }

    /// A daemon hello of this build naming `pid`.
    fn hello_naming(pid: &Value) -> Value {
        json!({ "codegraph": env!("CARGO_PKG_VERSION"), "pid": pid, "protocol": 1 })
    }

    #[test]
    fn a_lease_takes_the_pid_its_hello_names_once_the_listener_is_that_pid() {
        let hello = hello_naming(&json!(4242));
        // Where the listener's pid is not checked, the hello's word is taken.
        for listener in [None, Some(4242), Some(77)] {
            assert_eq!(
                daemon_pid_of(&hello, listener, false).ok(),
                Some(4242),
                "{listener:?}"
            );
        }
        // Where it is, the listener must be the process the hello names.
        assert_eq!(daemon_pid_of(&hello, Some(4242), true).ok(), Some(4242));
        for listener in [Some(77), None] {
            let error = daemon_pid_of(&hello, listener, true).unwrap_err();
            assert!(
                matches!(&error, crate::ConnectError::Unproven(reason) if reason.contains("4242")),
                "{listener:?}: {error:?}"
            );
        }
        // A hello naming no pid a process can have is no daemon's anywhere.
        let mut no_pid = hello.clone();
        no_pid.as_object_mut().unwrap().remove("pid");
        let unusable = [
            json!(null),
            json!(0),
            json!(-1),
            json!("4242"),
            json!(1_u64 << 32),
        ];
        let hellos = unusable.iter().map(hello_naming).chain([no_pid]);
        for hello in hellos {
            for checked in [false, true] {
                assert!(
                    matches!(
                        daemon_pid_of(&hello, Some(4242), checked),
                        Err(crate::ConnectError::Unproven(_))
                    ),
                    "{hello} (checked: {checked})"
                );
            }
        }
        assert_eq!(LISTENER_PID_CHECKED, cfg!(target_os = "linux"));
    }

    /// A project with its index folder and an index database file; the root
    /// and the database's path.
    fn lease_project(label: &str) -> (PathBuf, PathBuf) {
        // A runner's TMPDIR (macOS's is under /var/folders) can leave no room
        // for a socket in the index folder: Unix takes /tmp.
        #[cfg(unix)]
        let parent = PathBuf::from("/tmp");
        #[cfg(not(unix))]
        let parent = std::env::temp_dir();
        let root = parent.join(format!(
            "cg-lease-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let pid_path = crate::daemon_pid_path(&root).unwrap();
        std::fs::create_dir_all(pid_path.parent().unwrap()).unwrap();
        let db = IndexPaths::resolve(&root, std::env::var("CODEGRAPH_DIR").ok().as_deref())
            .unwrap()
            .current_db();
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::write(&db, b"").unwrap();
        (root, db)
    }

    /// Publish a record naming `pid` at the project's default rendezvous.
    fn publish(root: &Path, pid: u32) {
        let record = crate::DaemonLockInfo {
            pid,
            version: env!("CARGO_PKG_VERSION").to_string(),
            socket_path: crate::daemon_socket_path(root).unwrap(),
            started_at: 1,
        };
        std::fs::write(
            crate::daemon_pid_path(root).unwrap(),
            crate::encode_lock_info(&record).unwrap(),
        )
        .unwrap();
    }

    /// The pid of a process that has exited.
    fn exited_pid() -> u32 {
        #[cfg(unix)]
        let mut command = std::process::Command::new("true");
        #[cfg(windows)]
        let mut command = {
            let mut command = std::process::Command::new("cmd");
            command.args(["/C", "exit"]);
            command
        };
        let mut child = command.spawn().expect("run a process that exits");
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    #[test]
    fn a_lease_is_live_while_its_daemon_runs_and_the_record_names_it() {
        let (root, db) = lease_project("live");
        let pid_path = crate::daemon_pid_path(&root).unwrap();
        let this = std::process::id();
        let exited = exited_pid();
        let attached = |pid| AttachedDaemon {
            project_root: root.clone(),
            pid,
            db_path: db.clone(),
            db_identity: codegraph_store::PathIdentity::of(&db).ok(),
        };
        let lease = attached(this);
        publish(&root, this);
        assert!(lease.is_live(), "its daemon runs and the record names it");
        publish(&root, exited);
        assert!(!lease.is_live(), "the record names another process");
        std::fs::remove_file(&pid_path).unwrap();
        assert!(!lease.is_live(), "there is no record");
        publish(&root, this);
        assert!(lease.is_live(), "the record names its daemon again");

        publish(&root, exited);
        assert!(
            !attached(exited).is_live(),
            "the record names the daemon, which does not run"
        );

        publish(&root, this);
        let staged = db.with_extension("replacement");
        std::fs::write(&staged, b"").unwrap();
        std::fs::rename(&staged, &db).unwrap();
        assert!(!lease.is_live(), "the index database is another file now");
        assert!(attached(this).is_live(), "a lease on the new file is live");
        std::fs::remove_file(&db).unwrap();
        assert!(!lease.is_live(), "the index database is gone");
        assert!(
            !attached(this).is_live(),
            "no database was there to attach to"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// How long a test attach may take.
    #[cfg(unix)]
    const ATTACH_WITHIN: Duration = Duration::from_secs(5);

    /// A stand-in daemon listening at `socket`: it sends a hello naming `pid`
    /// and the project `identity` to its first client and, once that client
    /// lets go, hands back what the client wrote.
    #[cfg(unix)]
    fn stand_in(socket: &Path, pid: u32, identity: &str) -> std::thread::JoinHandle<Vec<u8>> {
        let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
        let mut hello = hello_naming(&json!(pid));
        hello["projectIdentity"] = json!(identity);
        let line = format!("{hello}\n");
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(line.as_bytes()).unwrap();
            let mut written = Vec::new();
            let _ = std::io::Read::read_to_end(&mut stream, &mut written);
            written
        })
    }

    /// A pull replaced the record of the daemon a session attaches to with one
    /// naming another live process. The lease is the daemon's whose hello the
    /// connection read: it is not live while the record names the other
    /// process, and it is once the daemon's own record is back. A hello naming
    /// another process than the one listening is no proven daemon on Linux,
    /// which reports the listener's pid; elsewhere the hello's word is taken.
    #[cfg(unix)]
    #[test]
    fn a_lease_is_the_daemon_its_hello_names_not_the_one_the_record_names() {
        use codegraph_mcp::ProjectService as _;

        let (root, _db) = lease_project("hello");
        let socket = crate::daemon_socket_path(&root).unwrap();
        let identity = crate::paths::index_paths(&root)
            .unwrap()
            .project_identity()
            .to_string();
        let this = std::process::id();
        let mut other = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("start a process that is no daemon");
        publish(&root, other.id());

        let daemon = stand_in(&socket, this, &identity);
        let lease = connect_project_daemon_until(&root, ATTACH_WITHIN)
            .expect("attach to the daemon that answers");
        assert_eq!(lease.daemon.pid, this, "the daemon its hello names");
        assert!(!lease.is_live(), "the record names another process");
        publish(&root, this);
        assert!(lease.is_live(), "the daemon's own record is back");
        drop(lease);
        let written = String::from_utf8(daemon.join().unwrap()).unwrap();
        assert!(written.contains("hostPid"), "the client hello: {written:?}");
        std::fs::remove_file(&socket).unwrap();

        let daemon = stand_in(&socket, other.id(), &identity);
        let attached = connect_project_daemon_until(&root, ATTACH_WITHIN);
        #[cfg(target_os = "linux")]
        {
            let error = attached.expect_err("a hello naming another process than the listener");
            assert!(crate::is_unproven(&error), "{error:#}");
            assert!(
                format!("{error:#}")
                    .contains(&format!("the process listening there is pid {this}")),
                "{error:#}"
            );
            assert!(
                daemon.join().unwrap().is_empty(),
                "nothing is written to it"
            );
        }
        #[cfg(not(target_os = "linux"))]
        {
            let lease = attached.expect("the hello's word is taken");
            assert_eq!(lease.daemon.pid, other.id());
            drop(lease);
            daemon.join().unwrap();
        }
        let _ = other.kill();
        let _ = other.wait();
        let _ = std::fs::remove_dir_all(&root);
    }
}
