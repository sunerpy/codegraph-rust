//! The soft open-file limit a macOS process raises before its first watch.
//!
//! notify's FSEvents backend lets one process hold stream roots up to a
//! twelfth of its soft `RLIMIT_NOFILE`, counted across every watcher in the
//! process, and refuses a watch past that with `MaxFilesWatch`. The project
//! root is one stream root, and each followed directory link that leads out
//! of the project is another; notify's docs give 21 roots for a soft limit of
//! 256. So the first watcher a process starts raises the soft limit toward the
//! hard limit. The budget is read at every watch, so roots registered before
//! the raise still count. A soft limit already that high is left as it is.

use std::io;
use std::sync::Once;

/// `OPEN_MAX` in `<sys/syslimits.h>`; the libc crate does not define it for
/// Apple targets. Apple's getrlimit(2) says setrlimit no longer accepts
/// `RLIM_INFINITY` for `RLIMIT_NOFILE`, and to use `min(OPEN_MAX, rlim_max)`.
const OPEN_MAX: libc::rlim_t = 10_240;

/// Raises the soft limit the first time a process calls this. A failure is
/// logged at debug level and never keeps a watcher from starting.
pub(crate) fn raise_once() {
    static RAISE: Once = Once::new();
    RAISE.call_once(|| match raise() {
        Ok(Some((from, to))) => {
            tracing::debug!(from, to, "raised the soft open-file limit for FSEvents");
        }
        Ok(None) => {}
        Err(err) => tracing::debug!(error = %err, "could not raise the soft open-file limit"),
    });
}

/// The soft limit to raise to: the hard limit, at most [`OPEN_MAX`] and at most
/// `kern.maxfilesperproc`, past which the kernel opens no more files for the
/// process whatever its limit says.
fn target(hard: libc::rlim_t, max_per_process: Option<libc::rlim_t>) -> libc::rlim_t {
    let capped = hard.min(OPEN_MAX);
    max_per_process.map_or(capped, |max| capped.min(max))
}

/// Raises the soft limit to [`target`] when it is lower and gives the old and
/// new values, or `None` when it was high enough already.
fn raise() -> io::Result<Option<(libc::rlim_t, libc::rlim_t)>> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit writes one rlimit through a pointer to a live one.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let soft = target(limit.rlim_max, max_files_per_process());
    if limit.rlim_cur >= soft {
        return Ok(None);
    }
    let raised = libc::rlimit {
        rlim_cur: soft,
        rlim_max: limit.rlim_max,
    };
    // SAFETY: setrlimit reads one rlimit through a pointer to a live one.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raised) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Some((limit.rlim_cur, soft)))
}

/// `kern.maxfilesperproc`, or `None` when it cannot be read.
fn max_files_per_process() -> Option<libc::rlim_t> {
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
    if rc != 0 || size != std::mem::size_of::<libc::c_int>() {
        return None;
    }
    libc::rlim_t::try_from(value).ok().filter(|max| *max > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_target_is_the_hard_limit_capped_at_open_max_and_the_per_process_maximum() {
        assert_eq!(target(libc::RLIM_INFINITY, None), OPEN_MAX);
        assert_eq!(target(libc::RLIM_INFINITY, Some(245_760)), OPEN_MAX);
        assert_eq!(target(4_096, Some(245_760)), 4_096);
        assert_eq!(target(4_096, None), 4_096);
        assert_eq!(target(libc::RLIM_INFINITY, Some(5_000)), 5_000);
        assert_eq!(target(1_024, Some(5_000)), 1_024);
    }
}
