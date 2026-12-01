//! Tests that a read does not block on a FIFO.
//!
//! A read that blocks on a FIFO with no writer never returns, so it would hang
//! the whole test binary. These helpers run the read on a worker thread and fail
//! the one test instead. The unit tests of `codegraph-daemon`,
//! `codegraph-extract`, `codegraph-resolve`, `codegraph-store`,
//! `codegraph-ui` and `codegraph-watch` include this file through `#[path]`,
//! so every crate's FIFO tests share one harness.

use std::fs::OpenOptions;
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

/// How long a read may run before the test calls it blocked.
const BLOCKED_AFTER: Duration = Duration::from_secs(2);
/// How long a blocked reader is released before the test gives up on it.
const RELEASE_FOR: Duration = Duration::from_secs(5);

/// Create a FIFO at `path`.
pub(crate) fn make_fifo(path: &Path) {
    let status = std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo {} failed", path.display());
}

/// Run `read` on a worker thread and return its result.
///
/// The test fails when `read` has not returned within [`BLOCKED_AFTER`]. The
/// worker is then released, never joined without a timeout: opening `fifo` for
/// reading and writing does not block on Linux or macOS (POSIX leaves it
/// unspecified, and these crates have no `libc` for `O_NONBLOCK`), and it lets
/// a reader waiting in `open(2)` return; closing it again leaves that reader at
/// end of file. The release repeats for [`RELEASE_FOR`], and the failure says
/// whether it freed the worker ("blocked in open") or not ("blocked after
/// release").
pub(crate) fn returns_without_blocking<T: Send + 'static>(
    what: &str,
    fifo: &Path,
    read: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(read());
    });
    match receiver.recv_timeout(BLOCKED_AFTER) {
        Ok(value) => return value,
        Err(RecvTimeoutError::Disconnected) => panic!("{what}: the read panicked"),
        Err(RecvTimeoutError::Timeout) => {}
    }
    let deadline = Instant::now() + RELEASE_FOR;
    while Instant::now() < deadline {
        if let Ok(release) = OpenOptions::new().read(true).write(true).open(fifo) {
            drop(release);
        }
        match receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(_) | Err(RecvTimeoutError::Disconnected) => panic!(
                "{what}: blocked in open on the FIFO {} for {BLOCKED_AFTER:?}; it returned only \
                 after the FIFO was released",
                fifo.display()
            ),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    panic!(
        "{what}: blocked after release: still running {RELEASE_FOR:?} after the FIFO {} was \
         released",
        fifo.display()
    );
}
