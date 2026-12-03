//! macOS: the first watcher a process starts raises a low soft open-file
//! limit. notify's FSEvents backend lets a process hold stream roots up to a
//! twelfth of that limit, across all its watchers, and the project root and
//! each followed directory link outside the project are roots of their own.
//!
//! The raise happens once per process, so this file holds a single test: no
//! other watcher has started in its process when the test lowers the limit.
#![cfg(target_os = "macos")]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process;
use std::time::{SystemTime, UNIX_EPOCH};

use codegraph_watch::{ProjectWatcher, WatchOptions};

/// `OPEN_MAX` in `<sys/syslimits.h>`: Apple's getrlimit(2) says to raise
/// `RLIMIT_NOFILE` to `min(OPEN_MAX, rlim_max)`.
const OPEN_MAX: libc::rlim_t = 10_240;
/// The soft limit the test starts the watcher under, a budget of 21 roots.
const LOW: libc::rlim_t = 256;

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock must be after the Unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "codegraph-watch-open-file-limit-{}-{nonce}",
            process::id()
        ));
        fs::create_dir_all(&path).expect("create watcher test root");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open_file_limit() -> libc::rlimit {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit writes one rlimit through a pointer to a live one.
    let rc = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) };
    assert_eq!(rc, 0, "getrlimit: {}", io::Error::last_os_error());
    limit
}

fn set_open_file_limit(limit: &libc::rlimit) {
    // SAFETY: setrlimit reads one rlimit through a pointer to a live one.
    let rc = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, limit) };
    assert_eq!(rc, 0, "setrlimit: {}", io::Error::last_os_error());
}

/// `kern.maxfilesperproc`: the kernel opens no more files for a process than
/// this, whatever its limit says.
fn max_files_per_process() -> libc::rlim_t {
    let mut value: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    // SAFETY: the name is NUL-terminated, and the kernel writes at most `size`
    // bytes, one int, into `value`.
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.maxfilesperproc".as_ptr(),
            (&raw mut value).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    assert_eq!(
        rc,
        0,
        "sysctlbyname kern.maxfilesperproc: {}",
        io::Error::last_os_error()
    );
    libc::rlim_t::try_from(value).expect("kern.maxfilesperproc is not negative")
}

/// Puts back the limits the test found, however it ends.
struct RestoreLimit(libc::rlimit);

impl Drop for RestoreLimit {
    fn drop(&mut self) {
        // SAFETY: as in `set_open_file_limit`.
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &self.0) } != 0 {
            eprintln!("RLIMIT_NOFILE not put back: {}", io::Error::last_os_error());
        }
    }
}

#[test]
fn the_first_watcher_raises_a_low_soft_open_file_limit() {
    let original = open_file_limit();
    let _restore = RestoreLimit(original);
    let low = libc::rlimit {
        rlim_cur: LOW.min(original.rlim_max),
        rlim_max: original.rlim_max,
    };
    set_open_file_limit(&low);
    // The hard limit, at most OPEN_MAX and the per-process maximum; a soft
    // limit already that high is left as it is.
    let expected = original
        .rlim_max
        .min(OPEN_MAX)
        .min(max_files_per_process())
        .max(low.rlim_cur);

    let root = TestRoot::new();
    let watcher = ProjectWatcher::start(
        root.path(),
        WatchOptions::default().observe_only(|_| {}, || {}),
    )
    .expect("start project watcher")
    .expect("watching should be enabled for a temporary project");
    let after_start = open_file_limit();
    watcher.stop();

    assert_eq!(
        after_start.rlim_cur, expected,
        "a watcher started under a soft limit of {} raises it to the hard limit {}, \
         capped at {OPEN_MAX} and kern.maxfilesperproc",
        low.rlim_cur, original.rlim_max
    );
    assert_eq!(
        after_start.rlim_max, original.rlim_max,
        "the hard limit is left as it was"
    );
}
