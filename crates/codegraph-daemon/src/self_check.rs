//! What a running daemon checks about itself on every lifecycle tick.
//!
//! A daemon serves one project from state it does not hold open: the project
//! folder, its index folder and its record (`daemon.pid`), which deleting the
//! project, `git worktree remove`, `rm -rf .codegraph` or a pull can take
//! away. Once one of them has stayed gone for the grace period ([`gone_grace`],
//! 30 s, upstream `96abf099`'s), the daemon drains and exits instead of
//! serving on until its idle timeout; state back within the grace keeps it
//! running, as a network share that dropped out for a moment does. A folder
//! that is no longer a folder is gone; a failure to look other than a missing
//! path counts as present.
//!
//! On Unix the socket clients connect to is checked too, against the device
//! and inode it had right after the bind. Once its path names another entry,
//! no client reaches this daemon: it exits at once and leaves that entry
//! alone. A missing socket counts as gone, with the grace.
//!
//! A record that names no live process is published over at once
//! ([`lock::reassert_own_record`]), so a missing record counts as gone only
//! while it cannot be published: under an interrupted `uninit`'s tombstone,
//! or when the write fails. One naming another live process is judged
//! as [`crate::daemon_owner`] judges a record, leaving this daemon out
//! ([`lock::owner_besides_this_daemon`]): another daemon of the project
//! answering makes this one step aside; otherwise it publishes its own record
//! over the one it judged, if that is still in place. A judgement connects to
//! sockets and may ask the OS what a process runs, so it runs on a blocking
//! thread, one at a time and at most every [`JUDGE_EVERY`].

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::gone::{GoneSince, gone_grace};
use crate::lock::{self, DaemonLockInfo, DaemonOwner, PidRecord};
use crate::process::is_process_alive;

/// The shortest time between the starts of two judgements of a record that
/// names another process.
pub(crate) const JUDGE_EVERY: Duration = Duration::from_secs(2);

/// The record a daemon publishes, and what it needs to judge the one in its
/// place.
#[derive(Clone, Debug)]
pub(crate) struct OwnRecord {
    pub(crate) project_root: PathBuf,
    pub(crate) project_identity: String,
    pub(crate) pid_path: PathBuf,
    pub(crate) record: DaemonLockInfo,
    /// The index's `uninit` tombstone: no record is published while it exists.
    pub(crate) tombstone: PathBuf,
    /// The socket this daemon serves at.
    pub(crate) socket: PathBuf,
}

/// Why the entry at `path` is gone, if it is: no entry there (or a path
/// component that is no folder), or, for a `folder`, an entry that is not a
/// folder. Any other failure to look counts as present.
fn gone_reason(path: &Path, folder: bool) -> Option<&'static str> {
    match fs::symlink_metadata(path) {
        Ok(entry) if folder && !entry.is_dir() => Some("is no longer a folder"),
        Ok(_) => None,
        Err(error) if is_missing(&error) => Some("was removed"),
        Err(_) => None,
    }
}

fn is_missing(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// A path the daemon serves from, and since when it has been gone.
#[derive(Debug)]
struct Needed {
    what: &'static str,
    path: PathBuf,
    folder: bool,
    gone: GoneSince,
    /// Whether the current absence was already logged.
    noted: bool,
}

impl Needed {
    fn new(what: &'static str, path: PathBuf, folder: bool) -> Self {
        Self {
            what,
            path,
            folder,
            gone: GoneSince::default(),
            noted: false,
        }
    }

    /// Look at the path at `now`; why the daemon must leave, once it has been
    /// gone at every look for `grace`.
    fn look(&mut self, now: Instant, grace: Duration) -> Option<String> {
        let reason = gone_reason(&self.path, self.folder);
        let expired = self.gone.observe(reason.is_some(), now, grace);
        let Some(reason) = reason else {
            if std::mem::take(&mut self.noted) {
                info!(path = %self.path.display(), "daemon state is back");
            }
            return None;
        };
        let why = format!("{} {} {reason}", self.what, self.path.display());
        note_gone(&mut self.noted, &why, grace);
        expired.then_some(why)
    }
}

/// Log, once per absence, that `why` and when the daemon leaves over it.
fn note_gone(noted: &mut bool, why: &str, grace: Duration) {
    if !std::mem::replace(noted, true) {
        info!(
            reason = why,
            grace_ms = grace.as_millis(),
            "daemon state looks gone; exiting if it stays gone for the grace period"
        );
    }
}

/// What the path of the socket this daemon bound holds now.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SocketLook {
    /// The socket bound there.
    Bound,
    /// Another entry: no client reaches this daemon there.
    Replaced,
    /// Nothing, or a path component that is no folder.
    Missing,
    /// It could not be looked at.
    Unknown,
}

/// The socket this daemon bound, as it was right after the bind.
#[cfg(unix)]
#[derive(Debug)]
pub(crate) struct BoundSocket {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

#[cfg(unix)]
impl BoundSocket {
    /// The socket at `path` now, if the entry there is one.
    pub(crate) fn at(path: &Path) -> Option<Self> {
        use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};

        let entry = fs::symlink_metadata(path)
            .ok()
            .filter(|entry| entry.file_type().is_socket())?;
        Some(Self {
            path: path.to_path_buf(),
            dev: entry.dev(),
            ino: entry.ino(),
        })
    }

    fn look(&self) -> SocketLook {
        use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};

        match fs::symlink_metadata(&self.path) {
            Ok(entry)
                if entry.file_type().is_socket()
                    && entry.dev() == self.dev
                    && entry.ino() == self.ino =>
            {
                SocketLook::Bound
            }
            Ok(_) => SocketLook::Replaced,
            Err(error) if is_missing(&error) => SocketLook::Missing,
            Err(_) => SocketLook::Unknown,
        }
    }

    /// Whether the path still names this socket, as far as it can be seen.
    pub(crate) fn still_bound(&self) -> bool {
        self.look() == SocketLook::Bound
    }
}

/// A finished judgement: the record judged, and its verdict.
#[derive(Debug)]
struct Judged {
    record: PidRecord,
    owner: DaemonOwner,
}

/// One judgement at a time of a record naming another process, run on a
/// blocking thread so the tick never waits for it.
#[derive(Debug, Default)]
struct RecordJudge {
    started: Option<Instant>,
    running: Option<JoinHandle<Judged>>,
}

impl RecordJudge {
    /// The judgement that finished since the last call, if one did. Never
    /// waits for one still running.
    async fn finished(&mut self) -> Option<Judged> {
        if !self.running.as_ref().is_some_and(JoinHandle::is_finished) {
            return None;
        }
        self.running.take()?.await.ok()
    }

    /// Judge `record` with `judge` on a blocking thread, unless a judgement
    /// is still running or the last one started less than [`JUDGE_EVERY`]
    /// before `now`. Whether one started.
    fn start(
        &mut self,
        now: Instant,
        record: PidRecord,
        judge: impl FnOnce(PidRecord) -> DaemonOwner + Send + 'static,
    ) -> bool {
        let recent = self
            .started
            .is_some_and(|at| now.saturating_duration_since(at) < JUDGE_EVERY);
        if self.running.is_some() || recent {
            return false;
        }
        self.started = Some(now);
        self.running = Some(tokio::task::spawn_blocking(move || {
            let owner = judge(record.clone());
            Judged { record, owner }
        }));
        true
    }
}

/// Whether `record` names a live process other than `own_pid`.
fn names_another_live_process(record: &PidRecord, own_pid: u32) -> bool {
    record
        .info()
        .is_some_and(|info| info.pid != own_pid && info.pid > 0 && is_process_alive(info.pid))
}

/// How a record naming another live process is judged.
type Verdict = std::sync::Arc<dyn Fn(PidRecord) -> DaemonOwner + Send + Sync>;

/// A running daemon's checks of itself; see the module docs.
pub(crate) struct SelfCheck {
    own: OwnRecord,
    grace: Duration,
    /// The project folder, the index folder and the record.
    needed: Vec<Needed>,
    #[cfg(unix)]
    socket: Option<BoundSocket>,
    #[cfg(unix)]
    socket_gone: GoneSince,
    #[cfg(unix)]
    socket_noted: bool,
    judge: RecordJudge,
    verdict: Verdict,
}

impl SelfCheck {
    /// The checks of the daemon publishing `own`, serving the project folder
    /// `project` from the index folder `index_root`, with the grace period in
    /// force. Made right after the bind: the socket is taken as it is now.
    pub(crate) fn new(own: OwnRecord, project: PathBuf, index_root: PathBuf) -> Self {
        let verdict: Verdict = {
            let own = own.clone();
            std::sync::Arc::new(move |record| {
                lock::owner_besides_this_daemon(
                    &own.project_root,
                    &own.pid_path,
                    &own.project_identity,
                    &own.socket,
                    record,
                )
            })
        };
        Self::with(own, project, index_root, gone_grace(), verdict)
    }

    fn with(
        own: OwnRecord,
        project: PathBuf,
        index_root: PathBuf,
        grace: Duration,
        verdict: Verdict,
    ) -> Self {
        let needed = vec![
            Needed::new("project folder", project, true),
            Needed::new("index folder", index_root, true),
            Needed::new("record", own.pid_path.clone(), false),
        ];
        Self {
            #[cfg(unix)]
            socket: BoundSocket::at(&own.socket),
            #[cfg(unix)]
            socket_gone: GoneSince::default(),
            #[cfg(unix)]
            socket_noted: false,
            own,
            grace,
            needed,
            judge: RecordJudge::default(),
            verdict,
        }
    }

    /// The record this daemon publishes.
    pub(crate) fn pid_path(&self) -> &Path {
        &self.own.pid_path
    }

    /// Whether the socket path still names the socket this daemon bound; true
    /// when that socket could not be looked at after the bind.
    #[cfg(unix)]
    pub(crate) fn socket_still_bound(&self) -> bool {
        self.socket.as_ref().is_none_or(BoundSocket::still_bound)
    }

    /// Check everything once, at `now`: why the daemon must leave, if it must.
    pub(crate) async fn tick(&mut self, now: Instant) -> Option<String> {
        #[cfg(unix)]
        if let Some(why) = self.look_at_socket(now) {
            return Some(why);
        }
        if let Some(why) = self.check_record(now).await {
            return Some(why);
        }
        let grace = self.grace;
        self.needed
            .iter_mut()
            .find_map(|needed| needed.look(now, grace))
    }

    #[cfg(unix)]
    fn look_at_socket(&mut self, now: Instant) -> Option<String> {
        let socket = self.socket.as_ref()?;
        let look = socket.look();
        let expired = self
            .socket_gone
            .observe(look == SocketLook::Missing, now, self.grace);
        let path = socket.path.display();
        match look {
            SocketLook::Replaced => Some(format!(
                "its socket {path} names another entry now, so no client reaches it"
            )),
            SocketLook::Missing => {
                let why = format!("its socket {path} was removed");
                note_gone(&mut self.socket_noted, &why, self.grace);
                expired.then_some(why)
            }
            SocketLook::Bound | SocketLook::Unknown => {
                if std::mem::take(&mut self.socket_noted) {
                    info!(path = %path, "daemon state is back");
                }
                None
            }
        }
    }

    /// Act on a finished judgement, publish over a record naming no live
    /// process, and start judging one that names another live process.
    async fn check_record(&mut self, now: Instant) -> Option<String> {
        let own = &self.own;
        if let Some(Judged { record, owner }) = self.judge.finished().await {
            if let DaemonOwner::Live { pid, .. } = owner {
                return Some(format!(
                    "its record {} names pid {pid}, another daemon of this project, which answers",
                    own.pid_path.display()
                ));
            }
            if lock::republish_over(&own.pid_path, &own.record, &own.tombstone, &record) {
                warn!(
                    pid_path = %own.pid_path.display(),
                    named = ?record.info().map(|info| info.pid),
                    verdict = ?owner,
                    "daemon republished its record over one naming a process that is no other \
                     daemon of this project"
                );
            }
        }
        if lock::reassert_own_record(&own.pid_path, &own.record, &own.tombstone) {
            info!(pid_path = %own.pid_path.display(), "daemon republished its replaced record");
        }
        let record = lock::read_pid_record(&own.pid_path);
        if names_another_live_process(&record, own.record.pid) {
            let verdict = std::sync::Arc::clone(&self.verdict);
            self.judge.start(now, record, move |record| verdict(record));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread;

    use super::*;

    const GRACE: Duration = Duration::from_secs(30);

    /// A project with its index folder and this process's record, under a
    /// short temp path so a socket in the index folder fits `AF_UNIX`.
    struct Layout {
        base: PathBuf,
        project: PathBuf,
        own: OwnRecord,
    }

    impl Layout {
        fn new(label: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            // A runner's TMPDIR (macOS's is under /var/folders) can leave no
            // room for a socket path: Unix takes /tmp.
            #[cfg(unix)]
            let parent = PathBuf::from("/tmp");
            #[cfg(not(unix))]
            let parent = std::env::temp_dir();
            let base = parent.join(format!(
                "cg-sc-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = fs::remove_dir_all(&base);
            let project = base.join("project");
            let index_root = project.join(".codegraph");
            fs::create_dir_all(&index_root).unwrap();
            let socket = index_root.join("daemon.sock");
            let own = OwnRecord {
                project_root: project.clone(),
                project_identity: "self-check-test".to_string(),
                pid_path: index_root.join("daemon.pid"),
                record: lock::this_daemon_record(&socket),
                tombstone: index_root.join("uninitialized"),
                socket,
            };
            let layout = Self { base, project, own };
            layout.publish(&layout.own.record);
            layout
        }

        fn index_root(&self) -> PathBuf {
            self.project.join(".codegraph")
        }

        fn publish(&self, record: &DaemonLockInfo) {
            fs::write(&self.own.pid_path, lock::encode_lock_info(record).unwrap()).unwrap();
        }

        /// A record naming `pid`, written long ago.
        fn record_of(&self, pid: u32) -> DaemonLockInfo {
            DaemonLockInfo {
                pid,
                version: env!("CARGO_PKG_VERSION").to_string(),
                socket_path: self.own.socket.clone(),
                started_at: 1,
            }
        }

        fn recorded_pid(&self) -> Option<u32> {
            lock::read_pid_record(&self.own.pid_path)
                .info()
                .map(|info| info.pid)
        }

        fn check(&self, verdict: Verdict) -> SelfCheck {
            SelfCheck::with(
                self.own.clone(),
                self.project.clone(),
                self.index_root(),
                GRACE,
                verdict,
            )
        }

        /// Checks whose judgements must never run.
        fn check_judging_nothing(&self) -> SelfCheck {
            self.check(Arc::new(|record| panic!("judged {record:?}")))
        }
    }

    impl Drop for Layout {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    /// A long-lived process that is not CodeGraph, killed and reaped on drop.
    struct Unrelated(Child);

    impl Unrelated {
        fn start() -> Self {
            #[cfg(unix)]
            let mut command = Command::new("sleep");
            #[cfg(unix)]
            command.arg("60");
            #[cfg(windows)]
            let mut command = Command::new("ping");
            #[cfg(windows)]
            command.args(["-n", "60", "127.0.0.1"]);
            let child = command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("start an unrelated process");
            Self(child)
        }

        fn pid(&self) -> u32 {
            self.0.id()
        }
    }

    impl Drop for Unrelated {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// The reason `check` gives at `now`, asserting it gives none just before.
    async fn leaves_exactly_after_the_grace(check: &mut SelfCheck, gone_at: Instant) -> String {
        assert_eq!(check.tick(gone_at).await, None, "gone: first look");
        let almost = gone_at + GRACE - Duration::from_millis(1);
        assert_eq!(check.tick(almost).await, None, "gone: within the grace");
        check
            .tick(gone_at + GRACE)
            .await
            .expect("gone for the whole grace period")
    }

    #[tokio::test]
    async fn a_project_folder_gone_for_the_grace_makes_the_daemon_leave() {
        let layout = Layout::new("project-gone");
        let mut check = layout.check_judging_nothing();
        let start = Instant::now();
        assert_eq!(check.tick(start).await, None, "everything is there");
        fs::rename(&layout.project, layout.base.join("away")).unwrap();

        let why = leaves_exactly_after_the_grace(&mut check, start + Duration::from_secs(1)).await;
        assert!(
            why.contains("project folder") && why.contains("was removed"),
            "{why}"
        );
    }

    #[tokio::test]
    async fn a_project_folder_that_is_no_longer_a_folder_is_gone() {
        let layout = Layout::new("project-file");
        let mut check = layout.check_judging_nothing();
        fs::rename(&layout.project, layout.base.join("away")).unwrap();
        fs::write(&layout.project, b"a file now").unwrap();

        let why = leaves_exactly_after_the_grace(&mut check, Instant::now()).await;
        assert!(
            why.contains("project folder") && why.contains("is no longer a folder"),
            "{why}"
        );
    }

    #[tokio::test]
    async fn an_index_folder_gone_for_the_grace_makes_the_daemon_leave() {
        let layout = Layout::new("index-gone");
        let mut check = layout.check_judging_nothing();
        fs::remove_dir_all(layout.index_root()).unwrap();

        let why = leaves_exactly_after_the_grace(&mut check, Instant::now()).await;
        assert!(why.contains("index folder"), "{why}");
    }

    /// A record that stays missing (an interrupted `uninit` keeps the daemon
    /// from publishing it again) makes the daemon leave after the grace.
    #[tokio::test]
    async fn a_record_missing_for_the_grace_makes_the_daemon_leave() {
        let layout = Layout::new("record-gone");
        let mut check = layout.check_judging_nothing();
        fs::write(&layout.own.tombstone, b"").unwrap();
        fs::remove_file(&layout.own.pid_path).unwrap();

        let why = leaves_exactly_after_the_grace(&mut check, Instant::now()).await;
        assert!(
            why.contains("record") && why.contains("was removed"),
            "{why}"
        );
        assert_eq!(layout.recorded_pid(), None, "nothing was published");
    }

    /// State back within the grace keeps the daemon, and the next absence
    /// is counted from its own start.
    #[tokio::test]
    async fn state_back_within_the_grace_keeps_the_daemon() {
        let layout = Layout::new("back");
        let mut check = layout.check_judging_nothing();
        let away = layout.base.join("away");
        let start = Instant::now();
        fs::rename(&layout.project, &away).unwrap();
        assert_eq!(check.tick(start).await, None);
        fs::rename(&away, &layout.project).unwrap();
        assert_eq!(check.tick(start + Duration::from_secs(20)).await, None);
        fs::rename(&layout.project, &away).unwrap();
        let again = start + Duration::from_secs(40);
        assert_eq!(check.tick(again).await, None, "gone again: first look");
        assert_eq!(
            check.tick(start + Duration::from_secs(60)).await,
            None,
            "gone 20 s since it went again, not 60 s"
        );
        assert!(check.tick(again + GRACE).await.is_some());
    }

    /// A path that cannot be looked at (a folder above it denies the lookup)
    /// counts as present.
    #[cfg(unix)]
    #[tokio::test]
    async fn state_that_cannot_be_looked_at_counts_as_present() {
        use std::os::unix::fs::PermissionsExt as _;

        let layout = Layout::new("denied");
        let mut check = layout.check_judging_nothing();
        fs::set_permissions(&layout.base, fs::Permissions::from_mode(0o000)).unwrap();
        let start = Instant::now();
        let first = check.tick(start).await;
        let later = check.tick(start + GRACE * 2).await;
        fs::set_permissions(&layout.base, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!((first, later), (None, None));
    }

    /// A record naming no live process is published over at once, without
    /// a judgement: a missing one and one naming a dead pid.
    #[tokio::test]
    async fn a_record_naming_no_live_process_is_published_over_at_once() {
        let layout = Layout::new("no-owner");
        let mut check = layout.check_judging_nothing();
        fs::remove_file(&layout.own.pid_path).unwrap();
        assert_eq!(check.tick(Instant::now()).await, None);
        assert_eq!(layout.recorded_pid(), Some(std::process::id()), "missing");

        let dead = {
            let mut gone = Unrelated::start();
            let pid = gone.pid();
            let _ = gone.0.kill();
            let _ = gone.0.wait();
            pid
        };
        layout.publish(&layout.record_of(dead));
        assert_eq!(check.tick(Instant::now()).await, None);
        assert_eq!(layout.recorded_pid(), Some(std::process::id()), "dead pid");
    }

    /// The calls a verdict got, and the threads it ran on.
    #[derive(Clone, Default)]
    struct Calls {
        count: Arc<AtomicUsize>,
        threads: Arc<Mutex<Vec<thread::ThreadId>>>,
    }

    impl Calls {
        fn count(&self) -> usize {
            self.count.load(Ordering::SeqCst)
        }
    }

    /// A verdict answering `owner`, once `release` lets each call through
    /// (at once when there is none), noting its calls.
    fn verdict(owner: DaemonOwner, release: Option<mpsc::Receiver<()>>) -> (Verdict, Calls) {
        let calls = Calls::default();
        let release = release.map(Mutex::new);
        let noted = calls.clone();
        let verdict: Verdict = Arc::new(move |_| {
            noted.threads.lock().unwrap().push(thread::current().id());
            noted.count.fetch_add(1, Ordering::SeqCst);
            if let Some(release) = &release {
                let _ = release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10));
            }
            owner.clone()
        });
        (verdict, calls)
    }

    /// Tick at `now` until the running judgement has been acted on; what the
    /// tick that acted on it said.
    async fn until_judged(check: &mut SelfCheck, now: Instant) -> Option<String> {
        assert!(check.judge.running.is_some(), "no judgement is running");
        for _ in 0..500 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let said = check.tick(now).await;
            if said.is_some() || check.judge.running.is_none() {
                return said;
            }
        }
        panic!("the judgement did not finish within 5 s");
    }

    #[tokio::test]
    async fn a_record_naming_another_daemon_makes_this_one_step_aside() {
        let layout = Layout::new("other-daemon");
        let other = Unrelated::start();
        let answered = layout.project.join("other.sock");
        let (verdict, calls) = verdict(
            DaemonOwner::Live {
                pid: other.pid(),
                socket: answered,
            },
            None,
        );
        let mut check = layout.check(verdict);
        let theirs = layout.record_of(other.pid());
        layout.publish(&theirs);
        let now = Instant::now();

        assert_eq!(
            check.tick(now).await,
            None,
            "the judgement runs off the tick"
        );
        let why = until_judged(&mut check, now)
            .await
            .expect("this daemon steps aside");
        assert!(
            why.contains("another daemon of this project")
                && why.contains(&other.pid().to_string()),
            "{why}"
        );
        assert_eq!(
            lock::read_pid_record(&layout.own.pid_path).info(),
            Some(&theirs),
            "the other daemon's record stays"
        );
        assert_eq!(calls.count(), 1);
        let tick_thread = thread::current().id();
        assert!(
            calls
                .threads
                .lock()
                .unwrap()
                .iter()
                .all(|id| *id != tick_thread),
            "the judgement ran on the tick's thread"
        );
    }

    #[tokio::test]
    async fn a_record_naming_a_process_that_is_no_daemon_is_published_over() {
        let layout = Layout::new("no-daemon");
        let other = Unrelated::start();
        let (verdict, calls) = verdict(DaemonOwner::Busy { pid: other.pid() }, None);
        let mut check = layout.check(verdict);
        layout.publish(&layout.record_of(other.pid()));
        let now = Instant::now();

        assert_eq!(check.tick(now).await, None);
        assert_eq!(until_judged(&mut check, now).await, None);
        assert_eq!(layout.recorded_pid(), Some(std::process::id()));
        assert_eq!(calls.count(), 1);
    }

    /// A record replaced while it was judged is not the one judged: nothing
    /// is published over it.
    #[tokio::test]
    async fn a_record_replaced_while_it_was_judged_is_left_alone() {
        let layout = Layout::new("replaced");
        let other = Unrelated::start();
        let (release, held) = mpsc::channel();
        let (verdict, _) = verdict(DaemonOwner::Busy { pid: other.pid() }, Some(held));
        let mut check = layout.check(verdict);
        layout.publish(&layout.record_of(other.pid()));
        let now = Instant::now();

        assert_eq!(check.tick(now).await, None);
        let mut newer = layout.record_of(other.pid());
        newer.started_at = 2;
        layout.publish(&newer);
        release.send(()).unwrap();
        assert_eq!(until_judged(&mut check, now).await, None);
        assert_eq!(
            lock::read_pid_record(&layout.own.pid_path).info(),
            Some(&newer)
        );
    }

    /// A judgement still running when the next is due keeps the next from
    /// starting: that tick is skipped.
    #[tokio::test]
    async fn a_judgement_still_running_is_not_started_again() {
        let layout = Layout::new("one-at-a-time");
        let other = Unrelated::start();
        let (release, held) = mpsc::channel();
        let (verdict, calls) = verdict(DaemonOwner::Busy { pid: other.pid() }, Some(held));
        let mut check = layout.check(verdict);
        layout.publish(&layout.record_of(other.pid()));
        let start = Instant::now();

        assert_eq!(check.tick(start).await, None);
        assert_eq!(check.tick(start + JUDGE_EVERY * 3).await, None, "due again");
        tokio::time::sleep(Duration::from_millis(200)).await;
        let running = calls.count();
        release.send(()).unwrap();
        let _ = release.send(());
        assert_eq!(running, 1, "a second judgement started while one ran");
        assert_eq!(
            until_judged(&mut check, start + JUDGE_EVERY * 3).await,
            None
        );
        assert_eq!(layout.recorded_pid(), Some(std::process::id()));
    }

    /// One judgement runs at a time, and the next starts no sooner than two
    /// seconds after the last one started.
    #[tokio::test]
    async fn judgements_run_one_at_a_time_and_two_seconds_apart() {
        let layout = Layout::new("cadence");
        let other = Unrelated::start();
        // The tombstone keeps the record naming the other process throughout.
        fs::write(&layout.own.tombstone, b"").unwrap();
        let (release, held) = mpsc::channel();
        let (verdict, calls) = verdict(DaemonOwner::Busy { pid: other.pid() }, Some(held));
        let mut check = layout.check(verdict);
        layout.publish(&layout.record_of(other.pid()));
        let start = Instant::now();

        assert_eq!(check.tick(start).await, None);
        assert_eq!(check.tick(start + Duration::from_secs(1)).await, None);
        release.send(()).unwrap();
        assert_eq!(
            until_judged(&mut check, start + Duration::from_millis(1500)).await,
            None
        );
        assert_eq!(check.tick(start + Duration::from_millis(1999)).await, None);
        assert!(check.judge.running.is_none(), "a judgement within 2 s");
        assert_eq!(calls.count(), 1, "a second judgement while one ran");

        assert_eq!(check.tick(start + JUDGE_EVERY).await, None);
        assert!(check.judge.running.is_some(), "no judgement 2 s on");
        release.send(()).unwrap();
        assert_eq!(until_judged(&mut check, start + JUDGE_EVERY).await, None);
        assert_eq!(calls.count(), 2);
        assert_eq!(layout.recorded_pid(), Some(other.pid()), "tombstoned");
    }

    #[cfg(unix)]
    fn bind(layout: &Layout) -> std::os::unix::net::UnixListener {
        std::os::unix::net::UnixListener::bind(&layout.own.socket).expect("bind the socket")
    }

    /// The socket path naming another entry: no client reaches the daemon,
    /// which leaves at once, whatever the grace.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_socket_path_naming_another_entry_makes_the_daemon_leave_at_once() {
        let layout = Layout::new("sock-replaced");
        let _listener = bind(&layout);
        let mut check = layout.check_judging_nothing();
        let now = Instant::now();
        assert_eq!(check.tick(now).await, None);
        assert!(check.socket_still_bound());

        let staged = layout.own.socket.with_extension("pulled");
        fs::write(&staged, b"pulled").unwrap();
        fs::rename(&staged, &layout.own.socket).unwrap();
        let why = check.tick(now).await.expect("the daemon leaves at once");
        assert!(why.contains("names another entry"), "{why}");
        assert!(!check.socket_still_bound());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_socket_missing_for_the_grace_makes_the_daemon_leave() {
        let layout = Layout::new("sock-gone");
        let _listener = bind(&layout);
        let mut check = layout.check_judging_nothing();
        fs::remove_file(&layout.own.socket).unwrap();

        let why = leaves_exactly_after_the_grace(&mut check, Instant::now()).await;
        assert!(
            why.contains("socket") && why.contains("was removed"),
            "{why}"
        );
        assert!(!check.socket_still_bound());
    }

    /// A socket moved away and back is the socket that was bound.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_socket_back_within_the_grace_keeps_the_daemon() {
        let layout = Layout::new("sock-back");
        let _listener = bind(&layout);
        let mut check = layout.check_judging_nothing();
        let away = layout.own.socket.with_extension("away");
        let start = Instant::now();
        fs::rename(&layout.own.socket, &away).unwrap();
        assert_eq!(check.tick(start).await, None, "moved away");
        assert!(!check.socket_still_bound());
        fs::rename(&away, &layout.own.socket).unwrap();
        assert_eq!(
            check.tick(start + GRACE - Duration::from_millis(1)).await,
            None
        );
        assert_eq!(check.tick(start + GRACE * 2).await, None, "back");
        assert!(check.socket_still_bound());
    }
}
