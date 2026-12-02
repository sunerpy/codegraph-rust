//! Long-lived per-project writer ownership for MCP watcher/catch-up services.
//!
//! The permanent `index.lock` serializes one mutation at a time. It does not stop
//! two long-lived direct MCP processes from alternating watcher syncs forever.
//! `writer.pid` closes that lifecycle gap: one shared daemon, or one explicit
//! direct process, holds an OS-level exclusive lock for the lifetime of its
//! background writes. The kernel lock, not PID liveness, is authority.
//!
//! Diagnostics (holder pid, mode, start time) live in the sibling
//! `writer.json`, never in the locked file: Windows `LockFileEx` locks are
//! mandatory, so no other handle — not even one in the same process — could
//! read a record kept inside the locked file while its owner is alive.
//!
//! The kernel lock sits on the file, not on the path. A pull that replaces
//! `writer.pid` leaves a live writer holding a file no path names, and lets a
//! second process lock the new one. A long-lived writer therefore checks the
//! path again ([`WriterLockGuard::revalidate`], kept by a
//! [`WriterSlotKeeper`]): it takes a new free file over, and gives the slot up
//! once another process holds the file the path names, or the path stays
//! missing for the grace period.

use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use codegraph_core::IndexPaths;
use codegraph_core::source_file::{STATE_READ_LIMIT, read_regular_file_nofollow};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::gone::{GoneSince, gone_grace};

/// How often a direct writer checks its writer slot between syncs.
pub const WRITER_SLOT_CHECK_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WriterLockInfo {
    pub pid: u32,
    pub mode: String,
    pub started_at: u128,
}

#[derive(Debug)]
pub enum WriterAcquireResult {
    Acquired(WriterLockGuard),
    Taken {
        pid_path: PathBuf,
        existing: Option<WriterLockInfo>,
    },
}

/// RAII ownership of the kernel-locked `writer.pid` handle.
///
/// The path is deliberately persistent. Drop clears the diagnostic bytes while
/// still holding the kernel lock, then unlocks and closes the handle. Never
/// unlinking the authority path avoids the classic unlock/unlink/recreate ABA
/// race and lets process death release ownership automatically on every OS.
#[derive(Debug)]
pub struct WriterLockGuard {
    file: File,
    pid_path: PathBuf,
    record_path: PathBuf,
    info: WriterLockInfo,
}

/// What [`WriterLockGuard::revalidate`] found at `writer.pid`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriterSlot {
    /// The path still names the file this guard holds.
    Held,
    /// The path named another file, now held by this guard instead: it took
    /// that file's lock, released the old file's and published its record
    /// again.
    Rebound,
    /// Another process holds the file the path names, or this guard could
    /// not take it: this process is no longer the project's writer. The text
    /// says why.
    Lost(String),
    /// Nothing is at the path, or it cannot be looked up. Nothing is created
    /// there; the guard keeps its file until the caller gives the slot up.
    Missing,
}

impl WriterLockGuard {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.pid_path
    }

    #[must_use]
    pub fn info(&self) -> &WriterLockInfo {
        &self.info
    }

    /// Check that `writer.pid` still names the file this guard holds.
    ///
    /// A regular file in its place that this process can lock is taken over
    /// ([`WriterSlot::Rebound`], logged); a link or another entry that is no
    /// regular file is first replaced the way [`try_acquire_writer_lock`]
    /// replaces one. A file another process holds, a directory, or a file
    /// that cannot be taken is [`WriterSlot::Lost`]. A missing path is
    /// [`WriterSlot::Missing`], and nothing is created there: `uninit --force`
    /// and `rm -rf .codegraph` leave it so on purpose. The guard keeps its
    /// lock in every case but `Rebound`, where it moves to the new file.
    pub fn revalidate(&mut self) -> WriterSlot {
        let Ok(entry) = fs::symlink_metadata(&self.pid_path) else {
            return WriterSlot::Missing;
        };
        if is_plain_file(&entry) {
            match codegraph_store::path_still_names_file(&self.pid_path, &self.file) {
                Ok(true) => return WriterSlot::Held,
                Ok(false) => {}
                // Gone between the two looks.
                Err(_) => return WriterSlot::Missing,
            }
        } else if is_directory_entry(&entry) {
            return WriterSlot::Lost(format!(
                "{} is now a directory, which is never replaced",
                self.pid_path.display()
            ));
        } else if let Err(error) = replace_non_regular_entry(&self.pid_path) {
            return WriterSlot::Lost(format!(
                "{} is no longer a regular file and could not be replaced ({error})",
                self.pid_path.display()
            ));
        }
        self.take_named_file()
    }

    /// Lock the regular file `writer.pid` names now in place of the held one.
    fn take_named_file(&mut self) -> WriterSlot {
        let file = match open_slot_file(&self.pid_path, false) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return WriterSlot::Missing;
            }
            Err(error) => {
                return WriterSlot::Lost(format!(
                    "{} was replaced by a file this process cannot open ({error})",
                    self.pid_path.display()
                ));
            }
        };
        if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
            return WriterSlot::Lost(format!(
                "{} was replaced by an entry that is no regular file",
                self.pid_path.display()
            ));
        }
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return WriterSlot::Lost(self.held_elsewhere());
            }
            Err(std::fs::TryLockError::Error(error)) => {
                return WriterSlot::Lost(format!(
                    "{} was replaced by a file this process cannot lock ({error})",
                    self.pid_path.display()
                ));
            }
        }
        if !codegraph_store::path_still_names_file(&self.pid_path, &file).unwrap_or(false) {
            let _ = file.unlock();
            return WriterSlot::Lost(format!(
                "{} changed again while this process was taking it over",
                self.pid_path.display()
            ));
        }
        let old = std::mem::replace(&mut self.file, file);
        let _ = old.unlock();
        drop(old);
        if let Err(error) = write_record(&self.record_path, &self.info) {
            warn!(path = %self.record_path.display(), %error, "could not publish the writer record again");
        }
        warn!(
            path = %self.pid_path.display(),
            "writer.pid was replaced; this writer took the new file over"
        );
        WriterSlot::Rebound
    }

    /// Who holds the writer slot now that another process locked the file
    /// `writer.pid` names, as its record says.
    fn held_elsewhere(&self) -> String {
        match read_record(&self.record_path).filter(|record| *record != self.info) {
            Some(record) => format!(
                "PID {} ({} mode) holds the project's writer slot now",
                record.pid, record.mode
            ),
            None => "another process holds the project's writer slot now".to_string(),
        }
    }
}

impl Drop for WriterLockGuard {
    fn drop(&mut self) {
        // Remove diagnostics before releasing authority. Failure is
        // best-effort: closing the file still releases the kernel lock, a
        // reader only trusts the record while the lock is held, and the next
        // owner replaces the record after acquiring it. Only this guard's own
        // record goes: once `writer.pid` was replaced and another process
        // took the new file, the record there is that writer's.
        if read_record(&self.record_path).as_ref() == Some(&self.info) {
            let _ = fs::remove_file(&self.record_path);
        }
        let _ = self.file.unlock();
    }
}

pub fn writer_pid_path(project_root: &Path) -> Result<PathBuf> {
    let paths = IndexPaths::resolve(project_root, std::env::var("CODEGRAPH_DIR").ok().as_deref())?;
    Ok(paths.current_root().join("writer.pid"))
}

/// The diagnostic record beside [`writer_pid_path`].
fn writer_record_path(pid_path: &Path) -> PathBuf {
    pid_path.with_file_name("writer.json")
}

pub fn decode_writer_lock_info(raw: &str) -> Option<WriterLockInfo> {
    let info = serde_json::from_str::<WriterLockInfo>(raw.trim()).ok()?;
    (info.pid > 0 && !info.mode.trim().is_empty()).then_some(info)
}

/// Return diagnostics only when another process currently holds the kernel lock.
/// An idle persistent `writer.pid` therefore reads as `None` even if stale bytes
/// survived an unclean shutdown.
pub fn read_writer_lock(project_root: &Path) -> Option<WriterLockInfo> {
    let path = writer_pid_path(project_root).ok()?;
    let file = OpenOptions::new().read(true).write(true).open(&path).ok()?;
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            None
        }
        Err(std::fs::TryLockError::WouldBlock) => read_record(&writer_record_path(&path)),
        Err(std::fs::TryLockError::Error(_)) => None,
    }
}

/// What taking the lock of a project's `writer.pid` for a moment showed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotLock {
    /// There is no `writer.pid`, so nothing holds it.
    Missing,
    /// `writer.pid` is a regular file whose lock was free: it was taken and
    /// let go at once.
    Free,
    /// Another handle holds the lock of `writer.pid`.
    Held,
    /// `writer.pid` is no regular file, or it could not be opened or locked.
    Unknown,
}

/// Take the lock of `project_root`'s `writer.pid` for a moment, as
/// [`read_writer_lock`] does. The entry is opened read-only as itself, never
/// through a link and without waiting on what it is, and is never created.
fn probe_writer_slot(project_root: &Path) -> SlotLock {
    let Ok(path) = writer_pid_path(project_root) else {
        return SlotLock::Unknown;
    };
    match fs::symlink_metadata(&path) {
        Ok(entry) if is_plain_file(&entry) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return SlotLock::Missing,
        _ => return SlotLock::Unknown,
    }
    let file = match open_entry_read_only(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return SlotLock::Missing,
        Err(_) => return SlotLock::Unknown,
    };
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return SlotLock::Unknown;
    }
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            SlotLock::Free
        }
        Err(std::fs::TryLockError::WouldBlock) => SlotLock::Held,
        Err(std::fs::TryLockError::Error(_)) => SlotLock::Unknown,
    }
}

/// Whether a live writer holds the project's writer slot now: another handle
/// holds the kernel lock of `writer.pid`. A missing entry, one that is no
/// regular file, or one that cannot be opened or locked shows no holder.
pub(crate) fn writer_slot_held(project_root: &Path) -> bool {
    probe_writer_slot(project_root) == SlotLock::Held
}

/// Whether no process holds the project's writer slot, shown by taking the
/// lock of `writer.pid` for a moment: there is no `writer.pid`, or it is a
/// regular file whose lock was free. A held lock, an entry that is no regular
/// file (a link is never followed), and one that cannot be opened or locked
/// show nothing, so the answer is `false`. `writer.pid` is never created. A
/// writer still holding a `writer.pid` that was replaced or removed after it
/// took it is not seen here.
#[must_use]
pub fn writer_slot_free(project_root: &Path) -> bool {
    matches!(
        probe_writer_slot(project_root),
        SlotLock::Missing | SlotLock::Free
    )
}

/// Open the entry at `path` itself for reading: on Unix with `O_NOFOLLOW`, so
/// a link swapped in is refused, and `O_NONBLOCK`, so a FIFO does not wait.
#[cfg(unix)]
fn open_entry_read_only(path: &Path) -> std::io::Result<File> {
    use rustix::fs::OFlags;
    use std::os::unix::fs::OpenOptionsExt as _;

    let flags = OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
    OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits().cast_signed())
        .open(path)
}

/// Open the entry at `path` itself for reading: a link or junction opens as
/// itself (`FILE_FLAG_OPEN_REPARSE_POINT`) and then is no regular file.
#[cfg(windows)]
fn open_entry_read_only(path: &Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt as _;

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// Whether Windows marks the entry a reparse point (a link or a junction).
fn is_reparse_point(entry: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        entry.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        let _ = entry;
        false
    }
}

/// Try once to claim long-lived writer ownership. The current index root must
/// already exist; this API never initializes a project or creates `.codegraph`.
pub fn try_acquire_writer_lock(
    project_root: &Path,
    mode: impl Into<String>,
) -> Result<WriterAcquireResult> {
    let pid_path = writer_pid_path(project_root)?;
    let parent = pid_path
        .parent()
        .expect("writer.pid is always inside the resolved index root");
    let parent_metadata = fs::symlink_metadata(parent)
        .with_context(|| format!("opening existing index root {}", parent.display()))?;
    if !parent_metadata.is_dir() || parent_metadata.file_type().is_symlink() {
        bail!(
            "writer lock parent is not a physical directory: {}",
            parent.display()
        );
    }

    // A pre-existing alias or non-file is never opened. IndexPaths already
    // rejects aliased parent components; this closes the final-entry case.
    // A link or another entry that is no regular file (a FIFO, a device) is
    // replaced by a fresh regular file, renamed over the entry itself, so
    // nothing is opened or created where it points. A directory cannot be
    // replaced that way and stops the acquisition.
    if let Ok(entry) = fs::symlink_metadata(&pid_path)
        && !is_plain_file(&entry)
    {
        if is_directory_entry(&entry) {
            bail!(
                "writer lock path is not a regular physical file: {} (a directory is never \
                 replaced; remove it)",
                pid_path.display()
            );
        }
        replace_non_regular_entry(&pid_path).with_context(|| {
            format!(
                "replacing {}, which is not a regular file",
                pid_path.display()
            )
        })?;
        warn!(path = %pid_path.display(), "replaced a writer.pid that was not a regular file");
    }

    let file = open_slot_file(&pid_path, true)
        .with_context(|| format!("opening {}", pid_path.display()))?;
    if !file
        .metadata()
        .with_context(|| format!("inspecting {}", pid_path.display()))?
        .is_file()
    {
        bail!(
            "writer lock handle is not a regular file: {}",
            pid_path.display()
        );
    }

    match file.try_lock() {
        Ok(()) => {
            if !codegraph_store::path_still_names_file(&pid_path, &file)
                .with_context(|| format!("corroborating {}", pid_path.display()))?
            {
                let _ = file.unlock();
                bail!(
                    "writer lock path changed during acquisition: {}",
                    pid_path.display()
                );
            }
            let info = WriterLockInfo {
                pid: process::id(),
                mode: mode.into(),
                started_at: now_millis(),
            };
            let record_path = writer_record_path(&pid_path);
            if let Err(error) = write_record(&record_path, &info) {
                let _ = file.unlock();
                return Err(error).with_context(|| format!("publishing {}", record_path.display()));
            }
            Ok(WriterAcquireResult::Acquired(WriterLockGuard {
                file,
                pid_path,
                record_path,
                info,
            }))
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(WriterAcquireResult::Taken {
            existing: read_record(&writer_record_path(&pid_path)),
            pid_path,
        }),
        Err(std::fs::TryLockError::Error(source)) => {
            Err(source).with_context(|| format!("locking {}", pid_path.display()))
        }
    }
}

/// Whether `entry` (looked up without following it) is a regular file and no
/// alias: on Windows a reparse point is never one.
fn is_plain_file(entry: &fs::Metadata) -> bool {
    entry.file_type().is_file() && !is_reparse_point(entry)
}

/// Whether `entry` (looked up without following it) is a directory, which a
/// rename cannot replace: on Windows that includes a directory link or
/// junction.
fn is_directory_entry(entry: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
        entry.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0
    }
    #[cfg(not(windows))]
    {
        entry.is_dir()
    }
}

/// Replace the entry at `pid_path`, a link or another entry that is no
/// regular file, with a fresh empty regular file: a sibling created with
/// `create_new`, renamed over the entry. The rename replaces the entry itself
/// and never follows it. Two processes that do this at once each rename their
/// own file; the one the path names last is the one a writer can keep.
fn replace_non_regular_entry(pid_path: &Path) -> std::io::Result<()> {
    let mut attempt = 0;
    let staging = loop {
        let staging = staging_path(pid_path);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)
        {
            Ok(file) => {
                drop(file);
                break staging;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && attempt < 3 => {
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    };
    let renamed = fs::rename(&staging, pid_path);
    if renamed.is_err() {
        let _ = fs::remove_file(&staging);
    }
    renamed
}

/// A sibling name for staging a replacement of `writer.pid`, unique to this
/// process and hard to guess.
fn staging_path(pid_path: &Path) -> PathBuf {
    use std::hash::{BuildHasher as _, Hasher as _};

    let random = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    pid_path.with_file_name(format!("writer.pid.{}.{random:016x}.tmp", process::id()))
}

/// Open `writer.pid` for locking, creating it when `create` is set. On Unix
/// the entry is opened as itself (`O_NOFOLLOW`), and a FIFO or terminal
/// swapped in since it was looked at neither blocks the open nor becomes this
/// process's terminal; the caller still checks that it opened a regular file.
fn open_slot_file(pid_path: &Path, create: bool) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(create)
        .truncate(false);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt as _;

        let flags = OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
        options.custom_flags(flags.bits().cast_signed());
    }
    options.open(pid_path)
}

#[must_use]
pub fn writer_lock_held_message(existing: Option<&WriterLockInfo>, pid_path: &Path) -> String {
    let holder = existing.map_or_else(
        || "another process".to_string(),
        |info| format!("PID {} ({} mode)", info.pid, info.mode),
    );
    format!(
        "CodeGraph writer lock held by {holder}. Only one live MCP writer may own auto-sync for a project. Stop the other server, or unset CODEGRAPH_NO_DAEMON so additional clients proxy to the shared daemon. The kernel lock at {} releases automatically when its owner exits.",
        pid_path.display()
    )
}

/// A long-lived writer's hold on its project's writer slot, checked before
/// each of its syncs and on a timer.
///
/// Each check revalidates the guard. A path missing at every check for the
/// grace period ([`gone_grace`], 30 s) counts as lost; one that comes back
/// sooner is judged as usual. Once lost, the lock is released, and every
/// later check answers at once. Shared between threads.
#[derive(Debug)]
pub struct WriterSlotKeeper {
    state: Mutex<KeeperState>,
    grace: Duration,
}

#[derive(Debug)]
enum KeeperState {
    Holding {
        guard: WriterLockGuard,
        missing: GoneSince,
    },
    Lost(String),
}

impl WriterSlotKeeper {
    /// Keep `guard`, giving the slot up once `writer.pid` stays missing for
    /// [`gone_grace`].
    #[must_use]
    pub fn new(guard: WriterLockGuard) -> Self {
        Self::with_grace(guard, gone_grace())
    }

    /// Keep `guard`, giving the slot up once `writer.pid` stays missing for
    /// `grace`.
    #[must_use]
    pub fn with_grace(guard: WriterLockGuard, grace: Duration) -> Self {
        Self {
            state: Mutex::new(KeeperState::Holding {
                guard,
                missing: GoneSince::default(),
            }),
            grace,
        }
    }

    /// Check the slot now; whether this process still holds it.
    pub fn still_held(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let KeeperState::Holding { guard, missing } = &mut *state else {
            return false;
        };
        let lost = match guard.revalidate() {
            WriterSlot::Held | WriterSlot::Rebound => {
                missing.observe(false, Instant::now(), self.grace);
                return true;
            }
            WriterSlot::Missing => {
                if !missing.observe(true, Instant::now(), self.grace) {
                    return true;
                }
                format!(
                    "{} has been missing for {} s",
                    guard.path().display(),
                    self.grace.as_secs_f32()
                )
            }
            WriterSlot::Lost(reason) => reason,
        };
        // Dropping the guard releases the lock it still holds.
        *state = KeeperState::Lost(lost);
        false
    }

    /// Why the slot was given up, once it was.
    #[must_use]
    pub fn lost_reason(&self) -> Option<String> {
        match &*self.state.lock().unwrap_or_else(PoisonError::into_inner) {
            KeeperState::Holding { .. } => None,
            KeeperState::Lost(reason) => Some(reason.clone()),
        }
    }
}

/// A thread that checks a [`WriterSlotKeeper`] every interval until the slot
/// is lost or this handle is dropped. Dropping it stops the thread.
#[derive(Debug)]
pub struct WriterSlotMonitor {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

/// Check `slot` every `every` on a thread of its own. Once a check finds it
/// lost (there, or earlier on another thread), `on_lost` runs once with the
/// reason, and the thread ends.
pub fn monitor_writer_slot(
    slot: Arc<WriterSlotKeeper>,
    every: Duration,
    on_lost: impl FnOnce(String) + Send + 'static,
) -> WriterSlotMonitor {
    let (stop, stopped) = mpsc::channel::<()>();
    let thread = thread::spawn(move || {
        loop {
            match stopped.recv_timeout(every) {
                Err(RecvTimeoutError::Timeout) => {}
                Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
            }
            if !slot.still_held() {
                on_lost(slot.lost_reason().unwrap_or_default());
                return;
            }
        }
    });
    WriterSlotMonitor {
        stop: Some(stop),
        thread: Some(thread),
    }
}

impl Drop for WriterSlotMonitor {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Clear stale diagnostic bytes only when no live writer holds the kernel lock.
/// The persistent authority file itself is never removed.
pub fn clear_stale_writer_lock(project_root: &Path) -> bool {
    let Ok(path) = writer_pid_path(project_root) else {
        return false;
    };
    let Ok(mut file) = OpenOptions::new().read(true).write(true).open(&path) else {
        return false;
    };
    if file.try_lock().is_err() {
        return false;
    }
    let record_path = writer_record_path(&path);
    let had_record = fs::symlink_metadata(&record_path).is_ok();
    let removed = had_record && fs::remove_file(&record_path).is_ok();
    // An older build kept the record inside the lock file itself.
    let had_bytes = file.metadata().is_ok_and(|metadata| metadata.len() > 0);
    let cleared = had_bytes && clear_file(&mut file).is_ok();
    let _ = file.unlock();
    removed || cleared
}

/// The diagnostic record, read only from the regular file a writer renamed
/// into place: a link or another kind of entry, or one larger than
/// [`STATE_READ_LIMIT`], is no record.
fn read_record(path: &Path) -> Option<WriterLockInfo> {
    let bytes = read_regular_file_nofollow(path, STATE_READ_LIMIT).ok()?;
    decode_writer_lock_info(std::str::from_utf8(&bytes).ok()?)
}

/// Publish the record atomically: write a fresh sibling, then rename it over
/// `writer.json` (a rename replaces a planted symlink rather than following it).
fn write_record(path: &Path, info: &WriterLockInfo) -> std::io::Result<()> {
    let staging = path.with_file_name(format!(
        "writer.json.{}.{}.tmp",
        process::id(),
        now_millis()
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)?;
        serde_json::to_writer_pretty(&mut file, info).map_err(std::io::Error::other)?;
        file.write_all(b"\n")?;
        file.sync_data()?;
        drop(file);
        fs::rename(&staging, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&staging);
    }
    result
}

fn clear_file(file: &mut File) -> std::io::Result<()> {
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    file.sync_data()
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
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(1);

    fn project(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "codegraph-writer-{label}-{}-{}",
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join(".codegraph")).unwrap();
        path
    }

    #[test]
    fn acquire_publish_and_drop_clear_the_active_record() {
        let root = project("lifecycle");
        let guard = match try_acquire_writer_lock(&root, "direct").unwrap() {
            WriterAcquireResult::Acquired(guard) => guard,
            other => panic!("unexpected acquisition result: {other:?}"),
        };
        assert_eq!(read_writer_lock(&root).unwrap(), *guard.info());
        assert!(guard.path().is_file());
        let path = guard.path().to_path_buf();
        drop(guard);
        assert!(read_writer_lock(&root).is_none());
        assert!(
            path.is_file(),
            "authority path remains stable between owners"
        );
        assert_eq!(
            fs::metadata(&path).unwrap().len(),
            0,
            "the lock file never holds the record"
        );
        assert!(
            !writer_record_path(&path).exists(),
            "drop removes the record"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_live_owner_is_never_stolen_even_in_the_same_process() {
        let root = project("taken");
        let first = match try_acquire_writer_lock(&root, "daemon").unwrap() {
            WriterAcquireResult::Acquired(guard) => guard,
            other => panic!("unexpected acquisition result: {other:?}"),
        };
        match try_acquire_writer_lock(&root, "direct").unwrap() {
            WriterAcquireResult::Taken { existing, .. } => {
                assert_eq!(existing.unwrap().pid, process::id());
            }
            other => panic!("a second writer must be rejected: {other:?}"),
        }
        drop(first);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn stale_bytes_are_overwritten_after_kernel_ownership_is_free() {
        let root = project("stale");
        let path = writer_pid_path(&root).unwrap();
        fs::write(&path, r#"{"pid":4294967294,"mode":"direct","startedAt":1}"#).unwrap();
        fs::write(
            writer_record_path(&path),
            r#"{"pid":4294967294,"mode":"direct","startedAt":1}"#,
        )
        .unwrap();
        // A record is trusted only while the kernel lock is held.
        assert!(read_writer_lock(&root).is_none());
        assert!(clear_stale_writer_lock(&root));
        assert!(!writer_record_path(&path).exists());
        assert_eq!(fs::metadata(&path).unwrap().len(), 0);
        let guard = match try_acquire_writer_lock(&root, "daemon").unwrap() {
            WriterAcquireResult::Acquired(guard) => guard,
            other => panic!("free kernel lock should be acquired: {other:?}"),
        };
        assert_eq!(guard.info().pid, process::id());
        assert_eq!(guard.info().mode, "daemon");
        drop(guard);
        let _ = fs::remove_dir_all(root);
    }

    /// `writer.json` is read up to 64 KiB, far more than any record a writer
    /// publishes. A larger one is no record: here the live owner's record
    /// padded with whitespace past the limit.
    #[test]
    fn an_oversized_record_is_no_record() {
        let root = project("oversized");
        let first = match try_acquire_writer_lock(&root, "daemon").unwrap() {
            WriterAcquireResult::Acquired(guard) => guard,
            other => panic!("unexpected acquisition result: {other:?}"),
        };
        let record_path = writer_record_path(first.path());
        let mut oversized = fs::read(&record_path).unwrap();
        oversized.resize(64 * 1024 + 1, b' ');
        fs::write(&record_path, &oversized).unwrap();
        match try_acquire_writer_lock(&root, "direct").unwrap() {
            WriterAcquireResult::Taken { existing, .. } => assert_eq!(
                existing, None,
                "a record longer than 64 KiB is not one a writer published"
            ),
            other => panic!("a second writer must be rejected: {other:?}"),
        }
        drop(first);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn unindexed_project_is_never_initialized_by_writer_acquisition() {
        let root = std::env::temp_dir().join(format!(
            "codegraph-writer-unindexed-{}-{}",
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        assert!(try_acquire_writer_lock(&root, "direct").is_err());
        assert!(!root.join(".codegraph").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_held_slot_is_seen_held_and_a_free_one_free() {
        let root = project("held");
        let path = writer_pid_path(&root).unwrap();
        assert!(!writer_slot_held(&root), "no writer.pid holds nothing");
        assert!(!path.exists(), "asking never creates writer.pid");

        let guard = match try_acquire_writer_lock(&root, "daemon").unwrap() {
            WriterAcquireResult::Acquired(guard) => guard,
            other => panic!("unexpected acquisition result: {other:?}"),
        };
        assert!(writer_slot_held(&root), "a live writer holds the slot");
        drop(guard);
        assert!(!writer_slot_held(&root), "a released slot is free");
        match try_acquire_writer_lock(&root, "direct").unwrap() {
            WriterAcquireResult::Acquired(_) => {}
            other => panic!("asking left the slot locked: {other:?}"),
        }
        let _ = fs::remove_dir_all(root);
    }

    /// The slot is free with no `writer.pid` (asking never creates one) and
    /// with one nobody holds, and not while a writer holds it.
    #[test]
    fn a_slot_is_free_with_no_writer_pid_or_one_nobody_holds() {
        let root = project("free");
        let path = writer_pid_path(&root).unwrap();
        assert!(writer_slot_free(&root), "nobody holds a missing writer.pid");
        assert!(!path.exists(), "asking never creates writer.pid");

        let guard = acquired(&root, "daemon");
        assert!(!writer_slot_free(&root), "a live writer holds the slot");
        drop(guard);
        assert!(path.is_file(), "precondition: writer.pid stays");
        assert!(writer_slot_free(&root), "a released slot is free");
        match try_acquire_writer_lock(&root, "direct").unwrap() {
            WriterAcquireResult::Acquired(_) => {}
            other => panic!("asking left the slot locked: {other:?}"),
        }
        let _ = fs::remove_dir_all(root);
    }

    /// An entry at `writer.pid` that is no regular file cannot be locked as
    /// itself, so it never shows a free slot: a directory, and on Unix a link
    /// (even to a file nobody holds) and a FIFO.
    #[test]
    fn a_writer_pid_that_is_no_regular_file_is_never_free() {
        let root = project("free-not-file");
        let path = writer_pid_path(&root).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(!writer_slot_free(&root), "a directory showed a free slot");
        fs::remove_dir(&path).unwrap();
        #[cfg(unix)]
        {
            let target = root.join("free-target");
            fs::write(&target, b"").unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            assert!(!writer_slot_free(&root), "a link showed a free slot");
            fs::remove_file(&path).unwrap();
            crate::test_fifo::make_fifo(&path);
            assert!(!writer_slot_free(&root), "a FIFO showed a free slot");
        }
        let _ = fs::remove_dir_all(root);
    }

    /// A link at `writer.pid` is not followed, even to a file a writer holds.
    #[cfg(unix)]
    #[test]
    fn a_link_at_the_slot_shows_no_holder() {
        let root = project("held-link");
        let other = project("held-link-target");
        let guard = match try_acquire_writer_lock(&other, "daemon").unwrap() {
            WriterAcquireResult::Acquired(guard) => guard,
            other => panic!("unexpected acquisition result: {other:?}"),
        };
        let path = writer_pid_path(&root).unwrap();
        std::os::unix::fs::symlink(guard.path(), &path).unwrap();
        assert!(
            !writer_slot_held(&root),
            "the slot was judged through a link"
        );
        drop(guard);
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(other);
    }

    fn acquired(root: &Path, mode: &str) -> WriterLockGuard {
        match try_acquire_writer_lock(root, mode).unwrap() {
            WriterAcquireResult::Acquired(guard) => guard,
            other => panic!("unexpected acquisition result: {other:?}"),
        }
    }

    /// Replace `path` with a new empty regular file, as a pull replaces an
    /// ignored file.
    fn replace_with_new_file(path: &Path) {
        let staged = path.with_file_name("writer.pid.pulled");
        fs::write(&staged, b"").unwrap();
        fs::rename(&staged, path).unwrap();
    }

    /// Whether another handle holds `file`'s lock: one try, undone at once.
    fn locked_elsewhere(file: &File) -> bool {
        match file.try_lock() {
            Ok(()) => {
                file.unlock().unwrap();
                false
            }
            Err(std::fs::TryLockError::WouldBlock) => true,
            Err(std::fs::TryLockError::Error(error)) => panic!("probe the lock: {error}"),
        }
    }

    /// Whether anything other than `writer.pid` and `writer.json` is left in
    /// the index root, such as a staging file.
    fn leftovers(root: &Path) -> Vec<String> {
        fs::read_dir(root.join(".codegraph"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != "writer.pid" && name != "writer.json")
            .collect()
    }

    #[test]
    fn revalidate_finds_the_held_file_held() {
        let root = project("revalidate-held");
        let mut guard = acquired(&root, "daemon");
        assert_eq!(guard.revalidate(), WriterSlot::Held);
        assert_eq!(guard.revalidate(), WriterSlot::Held);
        assert_eq!(read_writer_lock(&root).as_ref(), Some(guard.info()));
        drop(guard);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn revalidate_takes_a_replaced_free_file_over() {
        let root = project("revalidate-rebound");
        let mut guard = acquired(&root, "daemon");
        let path = guard.path().to_path_buf();
        let old = File::open(&path).unwrap();
        replace_with_new_file(&path);
        let new = File::open(&path).unwrap();
        assert!(!locked_elsewhere(&new), "nobody holds the new file yet");

        assert_eq!(guard.revalidate(), WriterSlot::Rebound);
        assert!(locked_elsewhere(&new), "the guard holds the new file");
        assert!(!locked_elsewhere(&old), "the guard released the old file");
        assert_eq!(read_writer_lock(&root).as_ref(), Some(guard.info()));
        assert_eq!(guard.revalidate(), WriterSlot::Held);
        drop(guard);
        assert!(!locked_elsewhere(&new), "drop releases the new file");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn revalidate_loses_a_replaced_file_another_writer_holds() {
        let root = project("revalidate-lost");
        let mut first = acquired(&root, "daemon");
        let path = first.path().to_path_buf();
        let old = File::open(&path).unwrap();
        replace_with_new_file(&path);
        let second = acquired(&root, "direct");

        let WriterSlot::Lost(reason) = first.revalidate() else {
            panic!("the first writer kept a slot another writer holds");
        };
        assert!(
            reason.contains(&format!("PID {} (direct mode)", process::id())),
            "{reason}"
        );
        assert!(
            locked_elsewhere(&old),
            "the guard keeps its file until dropped"
        );
        drop(first);
        assert!(!locked_elsewhere(&old), "drop releases the old file");
        assert_eq!(
            read_writer_lock(&root).as_ref(),
            Some(second.info()),
            "the lost writer removed the record of the one that holds the slot"
        );
        drop(second);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn revalidate_finds_a_deleted_slot_missing_and_creates_nothing() {
        let root = project("revalidate-missing");
        let mut guard = acquired(&root, "daemon");
        let path = guard.path().to_path_buf();
        fs::remove_file(&path).unwrap();
        assert_eq!(guard.revalidate(), WriterSlot::Missing);
        assert_eq!(guard.revalidate(), WriterSlot::Missing);
        assert!(
            fs::symlink_metadata(&path).is_err(),
            "writer.pid was created again"
        );

        // Back within the grace: judged as any other file at the path.
        fs::write(&path, b"").unwrap();
        assert_eq!(guard.revalidate(), WriterSlot::Rebound);
        drop(guard);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn revalidate_loses_a_slot_turned_into_a_directory() {
        let root = project("revalidate-directory");
        let mut guard = acquired(&root, "daemon");
        let path = guard.path().to_path_buf();
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        let WriterSlot::Lost(reason) = guard.revalidate() else {
            panic!("a directory at writer.pid was taken for the slot");
        };
        assert!(reason.contains("directory"), "{reason}");
        assert!(fs::symlink_metadata(&path).unwrap().is_dir());
        drop(guard);
        let _ = fs::remove_dir_all(root);
    }

    /// A link swapped in under a live writer is replaced by a regular file,
    /// which the writer then holds; nothing appears where the link pointed.
    #[cfg(unix)]
    #[test]
    fn revalidate_replaces_a_link_and_takes_the_new_file() {
        let root = project("revalidate-link");
        let mut guard = acquired(&root, "daemon");
        let path = guard.path().to_path_buf();
        let absent = root.join("absent").join("writer.pid");
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&absent, &path).unwrap();
        assert_eq!(guard.revalidate(), WriterSlot::Rebound);
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_file());
        assert!(fs::symlink_metadata(root.join("absent")).is_err());
        assert_eq!(guard.revalidate(), WriterSlot::Held);
        assert!(leftovers(&root).is_empty(), "{:?}", leftovers(&root));
        drop(guard);
        let _ = fs::remove_dir_all(root);
    }

    /// A pull left `writer.pid` a link to a file outside the index root. The
    /// link itself is replaced by a regular file, which is then locked; the
    /// file it pointed at is neither written nor locked.
    #[cfg(unix)]
    #[test]
    fn a_link_at_writer_pid_is_replaced_and_taken() {
        let root = project("repair-link");
        let outside = root.join("outside.txt");
        fs::write(&outside, b"SENTINEL").unwrap();
        let path = writer_pid_path(&root).unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();

        let guard = acquired(&root, "direct");
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_file());
        assert_eq!(fs::read(&outside).unwrap(), b"SENTINEL");
        assert!(!locked_elsewhere(&File::open(&outside).unwrap()));
        assert!(locked_elsewhere(&File::open(&path).unwrap()));
        assert!(leftovers(&root).is_empty(), "{:?}", leftovers(&root));
        drop(guard);
        let _ = fs::remove_dir_all(root);
    }

    /// A dangling link is replaced too, and nothing is created where it
    /// pointed.
    #[cfg(unix)]
    #[test]
    fn a_dangling_link_at_writer_pid_creates_nothing_where_it_points() {
        let root = project("repair-dangling");
        let absent = root.join("absent");
        let path = writer_pid_path(&root).unwrap();
        std::os::unix::fs::symlink(absent.join("writer.pid"), &path).unwrap();
        let guard = acquired(&root, "direct");
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_file());
        assert!(fs::symlink_metadata(&absent).is_err());
        assert!(leftovers(&root).is_empty(), "{:?}", leftovers(&root));
        drop(guard);
        let _ = fs::remove_dir_all(root);
    }

    /// A FIFO is replaced without being opened, so the acquisition never
    /// waits on it.
    #[cfg(unix)]
    #[test]
    fn a_fifo_at_writer_pid_is_replaced_without_being_opened() {
        let root = project("repair-fifo");
        let path = writer_pid_path(&root).unwrap();
        crate::test_fifo::make_fifo(&path);
        let taken = {
            let root = root.clone();
            crate::test_fifo::returns_without_blocking("acquire over a FIFO", &path, move || {
                matches!(
                    try_acquire_writer_lock(&root, "direct"),
                    Ok(WriterAcquireResult::Acquired(_))
                )
            })
        };
        assert!(taken, "the writer slot was not taken over a FIFO");
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_file());
        let _ = fs::remove_dir_all(root);
    }

    /// A directory cannot be replaced by a rename: the acquisition stops with
    /// an error naming it, and the directory stays as it was.
    #[test]
    fn a_directory_at_writer_pid_stops_the_acquisition() {
        let root = project("repair-directory");
        let path = writer_pid_path(&root).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join("kept.txt"), b"kept").unwrap();
        let error = try_acquire_writer_lock(&root, "direct").unwrap_err();
        assert!(format!("{error:#}").contains("writer.pid"), "{error:#}");
        assert!(fs::symlink_metadata(&path).unwrap().is_dir());
        assert_eq!(fs::read(path.join("kept.txt")).unwrap(), b"kept");
        assert!(leftovers(&root).is_empty(), "{:?}", leftovers(&root));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_keeper_keeps_a_slot_missing_within_the_grace() {
        let root = project("keeper-grace");
        let guard = acquired(&root, "direct");
        let path = guard.path().to_path_buf();
        let old = File::open(&path).unwrap();
        let keeper = WriterSlotKeeper::with_grace(guard, Duration::from_secs(3600));
        fs::remove_file(&path).unwrap();
        assert!(keeper.still_held());
        assert!(keeper.still_held());
        assert_eq!(keeper.lost_reason(), None);
        assert!(
            locked_elsewhere(&old),
            "the slot was given up within the grace"
        );
        assert!(
            fs::symlink_metadata(&path).is_err(),
            "writer.pid was created again"
        );
        drop(keeper);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_keeper_gives_a_slot_up_once_missing_for_the_grace() {
        let root = project("keeper-gone");
        let guard = acquired(&root, "direct");
        let path = guard.path().to_path_buf();
        let old = File::open(&path).unwrap();
        let keeper = WriterSlotKeeper::with_grace(guard, Duration::ZERO);
        fs::remove_file(&path).unwrap();
        assert!(!keeper.still_held());
        let reason = keeper.lost_reason().unwrap();
        assert!(reason.contains("missing"), "{reason}");
        assert!(!locked_elsewhere(&old), "a lost slot keeps its lock");
        // Lost for good, even once a file is back.
        fs::write(&path, b"").unwrap();
        assert!(!keeper.still_held());
        assert!(!locked_elsewhere(&File::open(&path).unwrap()));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_keeper_gives_a_slot_up_that_another_writer_holds() {
        let root = project("keeper-lost");
        let guard = acquired(&root, "daemon");
        let path = guard.path().to_path_buf();
        let old = File::open(&path).unwrap();
        let keeper = WriterSlotKeeper::with_grace(guard, Duration::from_secs(3600));
        replace_with_new_file(&path);
        let second = acquired(&root, "direct");
        assert!(!keeper.still_held());
        assert!(keeper.lost_reason().unwrap().contains("direct mode"));
        assert!(!locked_elsewhere(&old), "a lost slot keeps its lock");
        assert!(locked_elsewhere(&File::open(&path).unwrap()));
        assert_eq!(read_writer_lock(&root).as_ref(), Some(second.info()));
        drop(second);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_monitor_reports_a_lost_slot_once() {
        let root = project("monitor");
        let guard = acquired(&root, "direct");
        let path = guard.path().to_path_buf();
        let keeper = Arc::new(WriterSlotKeeper::with_grace(guard, Duration::ZERO));
        let (lost, reports) = mpsc::channel();
        let monitor = monitor_writer_slot(
            Arc::clone(&keeper),
            Duration::from_millis(20),
            move |reason| {
                let _ = lost.send(reason);
            },
        );
        assert!(
            reports.recv_timeout(Duration::from_millis(200)).is_err(),
            "a held slot was reported lost"
        );
        fs::remove_file(&path).unwrap();
        let reason = reports.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(reason.contains("missing"), "{reason}");
        assert!(reports.recv_timeout(Duration::from_millis(200)).is_err());
        assert!(!keeper.still_held());
        drop(monitor);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn dropping_a_monitor_stops_it_at_once() {
        let root = project("monitor-drop");
        let keeper = Arc::new(WriterSlotKeeper::new(acquired(&root, "direct")));
        let monitor = monitor_writer_slot(Arc::clone(&keeper), Duration::from_secs(3600), |_| {
            panic!("a held slot was reported lost");
        });
        let started = Instant::now();
        drop(monitor);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            Arc::strong_count(&keeper),
            1,
            "the monitor thread still runs"
        );
        drop(keeper);
        let _ = fs::remove_dir_all(root);
    }
}
