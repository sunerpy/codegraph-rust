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

use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use codegraph_core::IndexPaths;
use codegraph_core::source_file::{STATE_READ_LIMIT, read_regular_file_nofollow};
use serde::{Deserialize, Serialize};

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

impl WriterLockGuard {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.pid_path
    }

    #[must_use]
    pub fn info(&self) -> &WriterLockInfo {
        &self.info
    }
}

impl Drop for WriterLockGuard {
    fn drop(&mut self) {
        // Remove diagnostics before releasing authority. Failure is
        // best-effort: closing the file still releases the kernel lock, a
        // reader only trusts the record while the lock is held, and the next
        // owner replaces the record after acquiring it.
        let _ = fs::remove_file(&self.record_path);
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

/// Whether a live writer holds the project's writer slot now: another handle
/// holds the kernel lock of `writer.pid`. The entry is opened read-only as
/// itself, never through a link and without waiting on what it is, and is
/// never created. A missing entry, one that is no regular file, or one that
/// cannot be opened or locked shows no holder. Finding the slot free takes the
/// lock for a moment, as [`read_writer_lock`] does.
pub(crate) fn writer_slot_held(project_root: &Path) -> bool {
    let Ok(path) = writer_pid_path(project_root) else {
        return false;
    };
    let is_plain_file = fs::symlink_metadata(&path)
        .is_ok_and(|entry| entry.file_type().is_file() && !is_reparse_point(&entry));
    if !is_plain_file {
        return false;
    }
    let Ok(file) = open_entry_read_only(&path) else {
        return false;
    };
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return false;
    }
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(std::fs::TryLockError::WouldBlock) => true,
        Err(std::fs::TryLockError::Error(_)) => false,
    }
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

    // Reject a pre-existing alias/non-file before opening it. IndexPaths already
    // rejects aliased parent components; this closes the final-entry case.
    if let Ok(metadata) = fs::symlink_metadata(&pid_path)
        && (!metadata.is_file() || metadata.file_type().is_symlink())
    {
        bail!(
            "writer lock path is not a regular physical file: {}",
            pid_path.display()
        );
    }

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&pid_path)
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
}
