//! Cross-platform IPC transport for the daemon, backed by `interprocess`
//! local sockets (Unix-domain socket on unix, named pipe on windows).
//!
//! Both arms are wired: unix binds a `.sock` filesystem path via
//! `GenericFilePath`; windows binds a bare `codegraph-<hash16>` namespaced
//! name via `GenericNamespaced` (interprocess prepends `\\.\pipe\` itself).
//! A Windows client opens the pipe itself, at the identification level (see
//! [`connect_unchecked`]).

use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

#[cfg(test)]
use interprocess::local_socket::ListenerNonblockingMode;
use interprocess::local_socket::ListenerOptions;
#[cfg(test)]
use interprocess::local_socket::traits::Listener as _;
#[cfg(unix)]
use interprocess::local_socket::traits::Stream as _;
#[cfg(unix)]
use interprocess::local_socket::{GenericFilePath, ToFsName};
#[cfg(windows)]
use interprocess::local_socket::{GenericNamespaced, ToNsName};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::peer::{self, PeerCheck};

#[cfg(test)]
pub use interprocess::local_socket::Listener;
pub use interprocess::local_socket::Stream;

/// Async (tokio) local-socket types for the daemon accept loop. `AsyncListener`
/// yields `AsyncStream`s, which a session reads and writes through [`Shared`].
pub use interprocess::local_socket::tokio::{Listener as AsyncListener, Stream as AsyncStream};

/// One local-socket stream shared by its reader and its writer.
///
/// interprocess 2.4.7 deprecated `split` in favour of this shape: `&Stream`
/// implements the I/O traits in both directions (`Read`/`Write` for the sync
/// stream, `AsyncRead`/`AsyncWrite` for the tokio one), so clones of one `Arc`
/// can read and write at the same time. The socket closes when the last clone
/// drops, and dropping one clone never half-closes it; a caller that needs a
/// half-close issues it explicitly through a live clone.
#[derive(Debug)]
pub(crate) struct Shared<T>(Arc<T>);

impl<T> Shared<T> {
    pub(crate) fn new(inner: T) -> Self {
        Self(Arc::new(inner))
    }

    /// A handle that does not keep the stream open: it upgrades only while
    /// some clone still holds the stream.
    #[cfg(unix)]
    pub(crate) fn downgrade(&self) -> std::sync::Weak<T> {
        Arc::downgrade(&self.0)
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> std::ops::Deref for Shared<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> io::Read for Shared<T>
where
    for<'a> &'a T: io::Read,
{
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&*self.0).read(buf)
    }
}

impl<T> io::Write for Shared<T>
where
    for<'a> &'a T: io::Write,
{
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&*self.0).write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&*self.0).flush()
    }
}

impl<T> AsyncRead for Shared<T>
where
    for<'a> &'a T: AsyncRead,
{
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let mut inner: &T = &self.get_mut().0;
        Pin::new(&mut inner).poll_read(cx, buf)
    }
}

impl<T> AsyncWrite for Shared<T>
where
    for<'a> &'a T: AsyncWrite,
{
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut inner: &T = &self.get_mut().0;
        Pin::new(&mut inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut inner: &T = &self.get_mut().0;
        Pin::new(&mut inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut inner: &T = &self.get_mut().0;
        Pin::new(&mut inner).poll_shutdown(cx)
    }
}

/// Half-close the write direction of a sync local-socket stream: the peer's
/// reader sees EOF while this side can still read. Unix only; named pipes have
/// no half-close.
#[cfg(unix)]
pub(crate) fn shutdown_write(stream: &Stream) -> io::Result<()> {
    // `UdSocket` is the only variant on unix, so this binding is irrefutable; a
    // new variant fails to compile here instead of silently skipping the shutdown.
    let Stream::UdSocket(uds) = stream;
    rustix::net::shutdown(uds, rustix::net::Shutdown::Write).map_err(io::Error::from)
}

/// Shut down both directions of an async local-socket stream, so whoever reads
/// it, and its peer, see EOF. Unix only. The caller passes a live stream, so the
/// shutdown reaches that socket and no other.
#[cfg(unix)]
pub(crate) fn shutdown_both(stream: &AsyncStream) -> io::Result<()> {
    // The only variant on unix; see `shutdown_write`.
    let AsyncStream::UdSocket(uds) = stream;
    rustix::net::shutdown(uds, rustix::net::Shutdown::Both).map_err(io::Error::from)
}

/// Resolved rendezvous address for a project daemon. On unix `socket_path` is
/// the `.sock` filesystem path; on windows it holds the BARE namespaced name
/// `codegraph-<hash16>` (no `\\.\pipe\` prefix — `GenericNamespaced` adds it).
#[derive(Clone, Debug)]
pub struct Rendezvous {
    pub socket_path: PathBuf,
}

impl Rendezvous {
    pub fn from_socket_path(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            socket_path: socket_path.into(),
        }
    }

    #[cfg(unix)]
    fn name(&self) -> io::Result<interprocess::local_socket::Name<'_>> {
        self.socket_path.as_os_str().to_fs_name::<GenericFilePath>()
    }

    // Windows: convert the stored BARE name (`codegraph-<hash16>`) to a
    // namespaced name. interprocess prepends `\\.\pipe\`, so storing the bare
    // name avoids double-prefixing (plan decision #8/#9).
    #[cfg(windows)]
    fn name(&self) -> io::Result<interprocess::local_socket::Name<'_>> {
        self.bare_pipe_name()?.to_ns_name::<GenericNamespaced>()
    }

    /// The full path of the Windows pipe, `\\.\pipe\<bare name>`: the path
    /// interprocess derives from [`Self::name`], for the client's own open.
    #[cfg(windows)]
    fn pipe_path(&self) -> io::Result<String> {
        Ok(format!(r"\\.\pipe\{}", self.bare_pipe_name()?))
    }

    #[cfg(windows)]
    fn bare_pipe_name(&self) -> io::Result<&str> {
        self.socket_path.to_str().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "daemon pipe name is not valid UTF-8",
            )
        })
    }

    #[cfg(unix)]
    pub fn cleanup_path(&self) -> Option<&Path> {
        Some(self.socket_path.as_path())
    }
}

/// One probe of a socket entry in a [`DeadSocketWindow`].
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Probe {
    /// The entry is still the socket the window began with, and a
    /// non-blocking connect to it was refused.
    Refused,
    /// Anything else.
    NotRefused,
}

/// How many probes of a socket entry, how far apart, must all be refused
/// before the entry counts as a socket nobody listens on.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(
    not(unix),
    allow(dead_code, reason = "Windows has no socket entry to probe")
)]
pub(crate) struct DeadSocketWindow {
    pub(crate) probes: u32,
    pub(crate) interval: Duration,
}

/// Whether a live listener whose accept backlog is full refuses a connect,
/// the answer a socket nobody listens on gives: on every Unix but Linux and
/// Android (measured on macOS). Linux makes the connect wait (`EAGAIN`).
const A_FULL_BACKLOG_REFUSES: bool = cfg!(all(
    unix,
    not(any(target_os = "linux", target_os = "android"))
));

/// How a socket entry is probed before it counts as dead.
///
/// Linux and Android: once, as a live listener there never refuses a connect.
///
/// Other Unix: five times, 250 ms apart, one second in all. A live listener's
/// backlog stays full only for as long as it accepts nothing, and a daemon
/// accepts on every event and wakes at least every 250 ms. So only a listener
/// that accepts nothing for the whole second, its backlog full all along, is
/// taken for dead; no new connection reaches it then either.
///
/// Windows probes nothing: no cleanup removes a pipe.
pub(crate) const DEAD_SOCKET_WINDOW: DeadSocketWindow = if A_FULL_BACKLOG_REFUSES {
    DeadSocketWindow {
        probes: 5,
        interval: Duration::from_millis(250),
    }
} else {
    DeadSocketWindow {
        probes: 1,
        interval: Duration::ZERO,
    }
};

/// A socket entry that refused every probe of a [`DeadSocketWindow`], and
/// the device and inode it had at every probe.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(unix),
    allow(dead_code, reason = "Windows has no socket entry to confirm dead")
)]
pub(crate) struct ConfirmedDead {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

/// Whether `probe` answers [`Probe::Refused`] on every one of
/// `window.probes` attempts (at least one), with `sleep(window.interval)`
/// between two attempts. The first [`Probe::NotRefused`] answers `false` at
/// once; no sleep follows the last probe.
#[cfg(unix)]
pub(crate) fn confirm_dead(
    mut probe: impl FnMut() -> Probe,
    window: DeadSocketWindow,
    mut sleep: impl FnMut(Duration),
) -> bool {
    for attempt in 0..window.probes.max(1) {
        if attempt > 0 {
            sleep(window.interval);
        }
        if probe() == Probe::NotRefused {
            return false;
        }
    }
    true
}

/// Run `window` against the entry at `path`: [`Some`] when, at every probe,
/// the entry itself (not what a link names) is a socket with the device and
/// inode it had when the window began, and a non-blocking connect to it is
/// refused. An entry that is missing or is no socket answers [`None`] with no
/// probe. Any other answer to a connect may be a live listener's and ends the
/// window with [`None`]: a connect that goes through (a live daemon then sees
/// a session close at once), one that would wait, a permission error, a path
/// too long for an address, any other error. So does an entry replaced
/// during the window.
///
/// The caller must hold no claim on the project's rendezvous: outside Linux
/// and Android the window sleeps for most of a second
/// ([`DEAD_SOCKET_WINDOW`]), and a claim would hold off every start that
/// long.
#[cfg(unix)]
pub(crate) fn confirm_dead_socket(
    path: &Path,
    window: DeadSocketWindow,
    sleep: impl FnMut(Duration),
) -> Option<ConfirmedDead> {
    let (dev, ino) = socket_identity(path)?;
    let confirmed = ConfirmedDead {
        path: path.to_path_buf(),
        dev,
        ino,
    };
    confirm_dead(|| confirmed.probe(), window, sleep).then_some(confirmed)
}

/// Under a claim: remove the entry `confirmed` names when it is still a
/// socket with the same device and inode and one more non-blocking connect
/// to it is refused. Never sleeps. `true` when the entry was removed.
#[cfg(unix)]
pub(crate) fn remove_confirmed_dead(confirmed: &ConfirmedDead) -> bool {
    confirmed.probe() == Probe::Refused && std::fs::remove_file(&confirmed.path).is_ok()
}

#[cfg(unix)]
impl ConfirmedDead {
    /// The path of the socket entry confirmed dead.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the entry at the path is still the socket confirmed dead: a
    /// socket with the same device and inode. Nothing connects to it.
    pub(crate) fn still_there(&self) -> bool {
        socket_identity(&self.path) == Some((self.dev, self.ino))
    }

    /// One probe: refused when the entry is the confirmed socket both before
    /// and after a non-blocking connect is refused, so that the refusal came
    /// from this socket.
    fn probe(&self) -> Probe {
        if self.still_there() && connect_refused(&self.path) && self.still_there() {
            Probe::Refused
        } else {
            Probe::NotRefused
        }
    }
}

/// The device and inode of the entry at `path` when the entry itself, not
/// what a link names, is a socket.
#[cfg(unix)]
fn socket_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};

    std::fs::symlink_metadata(path)
        .ok()
        .filter(|entry| entry.file_type().is_socket())
        .map(|entry| (entry.dev(), entry.ino()))
}

/// Whether a non-blocking connect to `path` is refused. A path that is no
/// socket address, a probe socket that cannot be made, and every other
/// answer are not.
#[cfg(unix)]
fn connect_refused(path: &Path) -> bool {
    let Ok(address) = rustix::net::SocketAddrUnix::new(path) else {
        return false;
    };
    let Ok(probe) = nonblocking_stream_socket() else {
        return false;
    };
    matches!(
        rustix::net::connect(&probe, &address),
        Err(rustix::io::Errno::CONNREFUSED)
    )
}

/// Whether no process listens at the rendezvous `path`: there is no entry
/// there; the entry is neither a socket nor a link, and nothing listens at a
/// file, a directory, a FIFO or a device; or a non-blocking connect to it,
/// through a link as a client's goes, is refused or finds nothing. A connect
/// that goes through (whoever accepts it), one that would wait on a full
/// backlog, a permission error, a path too long for an address and any other
/// error may be a listener's, so the answer is `false`; a probe that reaches a
/// live daemon only opens a session it closes at once. Not seen here: a
/// listener whose socket entry was replaced or removed, and on macOS one whose
/// accept backlog is full, which refuses a connect there too.
#[cfg(unix)]
pub(crate) fn nobody_listens_at(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt as _;

    let file_type = match std::fs::symlink_metadata(path) {
        Ok(entry) => entry.file_type(),
        Err(error) => return error.kind() == io::ErrorKind::NotFound,
    };
    if !file_type.is_socket() && !file_type.is_symlink() {
        return true;
    }
    let Ok(address) = rustix::net::SocketAddrUnix::new(path) else {
        return false;
    };
    let Ok(probe) = nonblocking_stream_socket() else {
        return false;
    };
    // A link to something that is no socket: refused on Linux, ENOTSOCK on
    // the BSDs.
    matches!(
        rustix::net::connect(&probe, &address),
        Err(rustix::io::Errno::CONNREFUSED | rustix::io::Errno::NOENT | rustix::io::Errno::NOTSOCK)
    )
}

/// Whether no process listens at the rendezvous `path`, a bare pipe name: no
/// pipe of that name exists. An open that succeeds (it is closed at once,
/// without a byte sent), a pipe whose every instance is busy, a refused open
/// and any other error may be a listener's, so the answer is `false`. The
/// open never waits for a busy pipe.
#[cfg(windows)]
pub(crate) fn nobody_listens_at(path: &Path) -> bool {
    use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;

    let Ok(pipe) = Rendezvous::from_socket_path(path).pipe_path() else {
        return false;
    };
    let Ok(pipe) = widestring::U16CString::from_str(pipe) else {
        return false;
    };
    match pipe_client::open_once(&pipe) {
        Ok(_) => false,
        Err(error) => error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32),
    }
}

/// A close-on-exec, non-blocking AF_UNIX stream socket for one probe.
#[cfg(all(unix, not(target_vendor = "apple")))]
fn nonblocking_stream_socket() -> io::Result<rustix::fd::OwnedFd> {
    use rustix::net::{AddressFamily, SocketFlags, SocketType};

    Ok(rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?)
}

/// Apple has no socket-creation flags; set them on the new descriptor.
#[cfg(target_vendor = "apple")]
fn nonblocking_stream_socket() -> io::Result<rustix::fd::OwnedFd> {
    use rustix::net::{AddressFamily, SocketType};

    let socket = rustix::net::socket(AddressFamily::UNIX, SocketType::STREAM, None)?;
    rustix::io::ioctl_fioclex(&socket)?;
    rustix::io::ioctl_fionbio(&socket, true)?;
    Ok(socket)
}

#[cfg(test)]
pub fn bind(rendezvous: &Rendezvous) -> io::Result<Listener> {
    let listener = listener_options(rendezvous)?.create_sync()?;
    #[cfg(unix)]
    make_private(rendezvous)?;
    listener.set_nonblocking(ListenerNonblockingMode::Accept)?;
    Ok(listener)
}

/// Options for a daemon listener at `rendezvous`. On Windows the pipe carries a
/// descriptor that only this user passes: owner this user, and a protected DACL
/// with one entry allowing this user. The owner is named because a process
/// with elevated rights would otherwise give the pipe to the Administrators
/// group, and a client refuses a pipe another account owns.
fn listener_options(rendezvous: &Rendezvous) -> io::Result<ListenerOptions<'_>> {
    let options = ListenerOptions::new().name(rendezvous.name()?);
    #[cfg(windows)]
    let options = {
        use interprocess::os::windows::local_socket::ListenerOptionsExt as _;
        options.security_descriptor(this_user_only()?)
    };
    Ok(options)
}

/// The SDDL of a descriptor that admits only `sid`.
#[cfg(windows)]
fn this_user_only_sddl(sid: &str) -> String {
    format!("O:{sid}D:P(A;;GA;;;{sid})")
}

#[cfg(windows)]
fn this_user_only() -> io::Result<interprocess::os::windows::security_descriptor::SecurityDescriptor>
{
    let sddl = widestring::U16CString::from_str(this_user_only_sddl(&peer::this_user_sid()?))
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
    interprocess::os::windows::security_descriptor::SecurityDescriptor::deserialize(&sddl)
}

/// The descriptor a daemon of this user gives its pipe, for a test's stand-in
/// that a client should check as it checks this user's daemon. Only in a
/// `test-hooks` build.
#[cfg(all(windows, feature = "test-hooks"))]
pub fn daemon_pipe_descriptor()
-> io::Result<interprocess::os::windows::security_descriptor::SecurityDescriptor> {
    this_user_only()
}

/// Give the socket just bound at `rendezvous` to this user alone (0600). Until
/// this runs the mode follows the umask; the daemon's check of each client
/// covers that window.
#[cfg(unix)]
fn make_private(rendezvous: &Rendezvous) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::set_permissions(
        &rendezvous.socket_path,
        std::fs::Permissions::from_mode(0o600),
    )
}

/// Why [`connect`] handed back no stream.
#[derive(Debug)]
pub enum ConnectError {
    /// Nothing accepted a connection at the rendezvous.
    Io(io::Error),
    /// Something holds the rendezvous, but is not proven to be this user's
    /// daemon for this project: the operating system does not show it running
    /// as this user (the connection was closed without reading or writing a
    /// byte), its hello names another project (nothing was written to it), or
    /// the connect timed out, so nobody could be asked (on Windows, every
    /// instance of the pipe stayed busy for the whole wait a client allows).
    Unproven(String),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::Unproven(reason) => write!(
                f,
                "the process at the daemon rendezvous is not proven to be this user's daemon for \
                 this project: {reason}"
            ),
        }
    }
}

impl std::error::Error for ConnectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => error.source(),
            Self::Unproven(_) => None,
        }
    }
}

/// Whether `error`, or any error it wraps, is [`ConnectError::Unproven`]: the
/// attach failed because the process at the rendezvous is not proven to be
/// this user's daemon for this project, which asking again is not expected to
/// change.
#[must_use]
pub fn is_unproven(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<ConnectError>(),
            Some(ConnectError::Unproven(_))
        )
    })
}

/// Connect to the daemon at `rendezvous`, and keep the connection only if the
/// listener runs as this user. Every attach goes through here, so no hello is
/// read from, and no byte written to, a listener of another user. A connect
/// that times out is unproven too: on Windows, one to a pipe whose every
/// instance stays busy for the two seconds a client waits (`BUSY_PIPE_WAIT`).
pub fn connect(rendezvous: &Rendezvous) -> Result<Stream, ConnectError> {
    connect_reporting_pid(rendezvous).map(|(stream, _)| stream)
}

/// [`connect`], also handing back the pid the operating system reports for
/// the process listening at `rendezvous`: Linux and Windows report one, other
/// platforms none, and Linux none for a process it does not show here (another
/// pid namespace).
pub(crate) fn connect_reporting_pid(
    rendezvous: &Rendezvous,
) -> Result<(Stream, Option<u32>), ConnectError> {
    let stream = connect_unchecked(rendezvous).map_err(unconnected)?;
    match peer::check_listener(&stream) {
        PeerCheck::ThisUser { pid } => {
            tracing::debug!(?pid, "the daemon rendezvous listener runs as this user");
            Ok((stream, pid))
        }
        PeerCheck::OtherUser(reason) | PeerCheck::Unknown(reason) => {
            Err(ConnectError::Unproven(reason))
        }
    }
}

/// Why a connect that made no connection failed. One that timed out found the
/// rendezvous held, but nothing there let this client in within the wait it
/// allows (on Windows, every instance of the pipe stayed busy), so nobody could
/// be asked who listens: that is unproven, not a rendezvous where nothing
/// listens.
fn unconnected(error: io::Error) -> ConnectError {
    if error.kind() == io::ErrorKind::TimedOut {
        ConnectError::Unproven(error.to_string())
    } else {
        ConnectError::Io(error)
    }
}

/// Connect without asking who listens. Only [`connect`] and tests use it.
#[cfg(unix)]
pub(crate) fn connect_unchecked(rendezvous: &Rendezvous) -> io::Result<Stream> {
    Stream::connect(rendezvous.name()?)
}

/// Connect without asking who listens. Only [`connect`] and tests use it.
///
/// The pipe is opened here rather than by interprocess, whose open asks for no
/// impersonation level and so lets whoever listens at the name act as this
/// user (`SecurityImpersonation`) before [`connect`] can check who it is. This
/// open allows identification only: a listener may learn which user connected
/// but cannot act as that user. It follows interprocess's `Stream::connect` in
/// read and write access, a byte-mode overlapped handle and blocking, but not
/// in how long it waits on a busy pipe. interprocess waits for a free instance
/// with no time limit, so a process that keeps every instance of the pipe taken
/// would hold the client there for good. This open waits [`BUSY_PIPE_WAIT`] in
/// all and then fails with [`io::ErrorKind::TimedOut`], which [`connect`]
/// counts as unproven.
#[cfg(windows)]
pub(crate) fn connect_unchecked(rendezvous: &Rendezvous) -> io::Result<Stream> {
    let path = widestring::U16CString::from_str(rendezvous.pipe_path()?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
    let handle = pipe_client::open(&path)?;
    let pipe = interprocess::os::windows::named_pipe::local_socket::Stream::try_from(handle)
        .map_err(io::Error::from)?;
    // Nothing was written, so dropping the stream need not wait for the
    // listener to read; interprocess's own client starts in the same state.
    pipe.inner().assume_flushed();
    Ok(Stream::from(pipe))
}

/// How long, in all, a Windows client waits for a free instance while every
/// instance of a daemon pipe is busy, on the monotonic clock. A daemon of this
/// user creates its next instance as soon as it accepts a client, so its pipe
/// is busy for moments; a pipe still busy after this long is held by a process
/// that lets nobody in, and may stay so for good. The limit equals the one on
/// the daemon's hello
/// ([`DAEMON_HELLO_TIMEOUT_MS`](crate::session::DAEMON_HELLO_TIMEOUT_MS)):
/// both waits stand between a warm session and its first answer to its MCP
/// host, and neither should hold the session longer than the other.
#[cfg(windows)]
const BUSY_PIPE_WAIT: std::time::Duration =
    std::time::Duration::from_millis(crate::session::DAEMON_HELLO_TIMEOUT_MS);

/// The `WaitNamedPipeW` time-out, in milliseconds, for the `remaining` part of
/// a busy-pipe wait. Never 0: that is `NMPWAIT_USE_DEFAULT_WAIT`, the default
/// the pipe's creator set, which whoever holds the name chooses. Never
/// `u32::MAX` either: that is `NMPWAIT_WAIT_FOREVER`.
#[cfg(any(windows, test))]
fn pipe_wait_millis(remaining: std::time::Duration) -> u32 {
    const LONGEST: u32 = u32::MAX - 1;
    u32::try_from(remaining.as_millis()).map_or(LONGEST, |millis| millis.clamp(1, LONGEST))
}

/// The client open of a daemon pipe, at the identification level.
#[cfg(windows)]
mod pipe_client {
    use std::io;
    use std::os::windows::io::{FromRawHandle as _, OwnedHandle};
    use std::ptr::null_mut;
    use std::time::Instant;

    use widestring::U16CStr;
    use windows_sys::Win32::Foundation::{
        ERROR_PIPE_BUSY, ERROR_SEM_TIMEOUT, FALSE, GENERIC_READ, GENERIC_WRITE,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
    };
    use windows_sys::Win32::System::Pipes::WaitNamedPipeW;

    use super::{BUSY_PIPE_WAIT, pipe_wait_millis};

    /// Overlapped, as interprocess's streams expect, and naming the
    /// impersonation level a listener may use: identification.
    const FLAGS: u32 = FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION;

    /// Open the client end of the pipe at `path`. While every instance is
    /// busy, wait for one to be free and try again, until [`BUSY_PIPE_WAIT`]
    /// has passed since the call; then fail with [`io::ErrorKind::TimedOut`].
    pub(super) fn open(path: &U16CStr) -> io::Result<OwnedHandle> {
        let deadline = Instant::now() + BUSY_PIPE_WAIT;
        loop {
            match open_once(path) {
                Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {}
                opened => return opened,
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "every instance of the pipe stayed busy for {} ms",
                        BUSY_PIPE_WAIT.as_millis()
                    ),
                ));
            }
            // SAFETY: an FFI call; `path` is NUL-terminated and outlives it.
            if unsafe { WaitNamedPipeW(path.as_ptr(), pipe_wait_millis(remaining)) } == FALSE {
                let error = io::Error::last_os_error();
                // A wait that ran out leaves the decision to the deadline above.
                if error.raw_os_error() != Some(ERROR_SEM_TIMEOUT as i32) {
                    return Err(error);
                }
            }
        }
    }

    /// Open the client end of the pipe at `path` once, never waiting: a pipe
    /// whose every instance is busy is `ERROR_PIPE_BUSY`.
    pub(super) fn open_once(path: &U16CStr) -> io::Result<OwnedHandle> {
        // SAFETY: an FFI call; `path` is NUL-terminated and outlives it.
        let raw = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null_mut(),
                OPEN_EXISTING,
                FLAGS,
                null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `CreateFileW` succeeded, so `raw` is a handle nobody else owns.
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }
}

/// Bind the async (tokio) daemon listener at `rendezvous`, admitting only this
/// user: a 0600 socket on Unix, a pipe only this user may open on Windows. The
/// listener yields async streams for the tokio accept loop. Must be called
/// inside a tokio runtime context. A socket whose mode cannot be set is not
/// kept: dropping the listener removes it.
pub fn bind_tokio(rendezvous: &Rendezvous) -> io::Result<AsyncListener> {
    let listener = listener_options(rendezvous)?.create_tokio()?;
    #[cfg(unix)]
    make_private(rendezvous)?;
    Ok(listener)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A directory under `/tmp`, so the sockets a test binds there fit a Unix
    /// socket address wherever the temporary directory is (macOS allows 104
    /// bytes and puts it under `/var/folders/...`).
    fn scratch(label: &str) -> PathBuf {
        let dir = Path::new("/tmp").join(format!(
            "cg-transport-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The window of Unix other than Linux and Android, injected so a test
    /// sees the same probes and sleeps on every platform.
    const FIVE_PROBES: DeadSocketWindow = DeadSocketWindow {
        probes: 5,
        interval: Duration::from_millis(250),
    };

    /// A sleep for a window that must not run.
    fn never_sleeps(pause: Duration) {
        panic!("a probe that should end the window at once slept {pause:?}");
    }

    /// [`confirm_dead`] over `answers`, one per probe asked: the verdict, how
    /// many probes were asked and every sleep, in order.
    fn run_window(window: DeadSocketWindow, answers: &[Probe]) -> (bool, usize, Vec<Duration>) {
        let mut asked = 0;
        let mut slept = Vec::new();
        let dead = confirm_dead(
            || {
                let answer = answers[asked];
                asked += 1;
                answer
            },
            window,
            |pause| slept.push(pause),
        );
        (dead, asked, slept)
    }

    /// Five refusals confirm a socket dead, with a 250 ms sleep between two
    /// probes and none after the last.
    #[test]
    fn a_window_is_dead_when_every_probe_is_refused() {
        assert_eq!(
            run_window(FIVE_PROBES, &[Probe::Refused; 5]),
            (true, 5, vec![Duration::from_millis(250); 4])
        );
    }

    /// The first probe that is not refused ends the window: nothing more is
    /// probed and nothing more slept. A window of no probes still asks one.
    #[test]
    fn a_window_ends_at_the_first_probe_not_refused() {
        assert_eq!(
            run_window(
                FIVE_PROBES,
                &[Probe::Refused, Probe::Refused, Probe::NotRefused]
            ),
            (false, 3, vec![Duration::from_millis(250); 2])
        );
        assert_eq!(
            run_window(FIVE_PROBES, &[Probe::NotRefused]),
            (false, 1, Vec::new())
        );
        let none = DeadSocketWindow {
            probes: 0,
            interval: Duration::from_millis(250),
        };
        assert_eq!(
            run_window(none, &[Probe::NotRefused]),
            (false, 1, Vec::new())
        );
    }

    /// Linux and Android probe once; other Unix five times, 250 ms apart.
    #[test]
    fn the_window_is_one_probe_only_where_a_full_backlog_waits() {
        let (probes, interval) = (DEAD_SOCKET_WINDOW.probes, DEAD_SOCKET_WINDOW.interval);
        if cfg!(any(target_os = "linux", target_os = "android")) {
            assert_eq!(probes, 1);
        } else {
            assert_eq!((probes, interval), (5, Duration::from_millis(250)));
        }
    }

    /// Only a socket entry that refuses every probe is confirmed dead, with the
    /// device and inode of the entry, and is then removed. A listening socket,
    /// a link to a dead socket, a regular file and a missing path are not, and
    /// none of them runs a window.
    #[test]
    fn only_a_socket_that_refuses_a_connection_is_dead() {
        use std::os::unix::fs::MetadataExt as _;

        let dir = scratch("dead-socket");
        let dead = dir.join("dead.sock");
        drop(std::os::unix::net::UnixListener::bind(&dead).unwrap());
        let mut slept = Vec::new();
        let confirmed = confirm_dead_socket(&dead, FIVE_PROBES, |pause| slept.push(pause));
        let entry = std::fs::symlink_metadata(&dead).unwrap();
        assert_eq!(
            confirmed,
            Some(ConfirmedDead {
                path: dead.clone(),
                dev: entry.dev(),
                ino: entry.ino(),
            }),
            "a socket nobody listens on is dead"
        );
        assert_eq!(slept.len(), 4, "every probe of the window was refused");

        let live = dir.join("live.sock");
        let listener = std::os::unix::net::UnixListener::bind(&live).unwrap();
        let at_live = confirm_dead_socket(&live, FIVE_PROBES, never_sleeps);
        drop(listener);
        assert_eq!(at_live, None, "a listening socket is not dead");

        let link = dir.join("link.sock");
        std::os::unix::fs::symlink(&dead, &link).unwrap();
        assert_eq!(
            confirm_dead_socket(&link, FIVE_PROBES, never_sleeps),
            None,
            "a link is not a socket entry"
        );
        let file = dir.join("file.sock");
        std::fs::write(&file, b"not a socket").unwrap();
        assert_eq!(
            confirm_dead_socket(&file, FIVE_PROBES, never_sleeps),
            None,
            "a regular file is not a socket"
        );
        let missing = dir.join("missing.sock");
        assert_eq!(
            confirm_dead_socket(&missing, FIVE_PROBES, never_sleeps),
            None
        );

        let confirmed = confirmed.expect("the dead socket was confirmed");
        assert!(
            remove_confirmed_dead(&confirmed),
            "the confirmed socket is removed"
        );
        assert!(
            std::fs::symlink_metadata(&dead).is_err(),
            "the dead socket is gone"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Bind a socket at `path` and drop its listener: a socket nobody
    /// listens on.
    fn dead_socket_at(path: &Path) {
        drop(std::os::unix::net::UnixListener::bind(path).unwrap());
    }

    /// Put another dead socket at `path`, moving the one there aside first so
    /// that its inode stays taken and cannot come back as the new one's.
    fn replace_with_another_dead_socket(path: &Path) {
        std::fs::rename(path, path.with_extension("moved")).unwrap();
        dead_socket_at(path);
    }

    /// A socket confirmed dead and then replaced by another, dead too, is not
    /// the socket confirmed: it is left where it is.
    #[test]
    fn a_socket_replaced_after_its_confirmation_is_not_removed() {
        let dir = scratch("replaced-after");
        let path = dir.join("d.sock");
        dead_socket_at(&path);
        let confirmed =
            confirm_dead_socket(&path, FIVE_PROBES, |_| {}).expect("the dead socket is confirmed");
        replace_with_another_dead_socket(&path);
        let replacement = socket_identity(&path).expect("the replacement is a socket");

        let removed = remove_confirmed_dead(&confirmed);
        let left = socket_identity(&path);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            !removed,
            "a socket that replaced the confirmed one was removed"
        );
        assert_eq!(left, Some(replacement), "the replacement is still there");
    }

    /// A window that sees two sockets at the path confirms neither: the entry
    /// replaced in the first sleep ends it.
    #[test]
    fn a_socket_replaced_during_the_window_is_not_dead() {
        let dir = scratch("replaced-during");
        let path = dir.join("d.sock");
        dead_socket_at(&path);
        let mut replaced = false;
        let confirmed = confirm_dead_socket(&path, FIVE_PROBES, |_| {
            if !replaced {
                replaced = true;
                replace_with_another_dead_socket(&path);
            }
        });
        let _ = std::fs::remove_dir_all(&dir);
        assert!(replaced, "the window slept at least once");
        assert_eq!(
            confirmed, None,
            "a window that saw two sockets confirmed one dead"
        );
    }

    /// Nobody listens where there is no entry, at a socket that refuses a
    /// connection, at an entry that is no socket, or through a link to one of
    /// those. A listening socket that never accepts, and a link to it, are
    /// listened at.
    #[test]
    fn nobody_listens_only_where_a_connect_cannot_go_through() {
        let dir = scratch("nobody");
        assert!(nobody_listens_at(&dir.join("missing.sock")), "no entry");

        let dead = dir.join("dead.sock");
        drop(std::os::unix::net::UnixListener::bind(&dead).unwrap());
        assert!(nobody_listens_at(&dead), "a socket nobody listens on");
        let file = dir.join("file.sock");
        std::fs::write(&file, b"not a socket").unwrap();
        assert!(nobody_listens_at(&file), "a regular file");
        let folder = dir.join("folder.sock");
        std::fs::create_dir(&folder).unwrap();
        assert!(nobody_listens_at(&folder), "a directory");
        for (name, target) in [
            ("dangling", dir.join("gone")),
            ("to-dead", dead.clone()),
            ("to-file", file.clone()),
        ] {
            let link = dir.join(format!("{name}.sock"));
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(nobody_listens_at(&link), "a link, {name}");
        }

        let live = dir.join("live.sock");
        let listener = std::os::unix::net::UnixListener::bind(&live).unwrap();
        let to_live = dir.join("to-live.sock");
        std::os::unix::fs::symlink(&live, &to_live).unwrap();
        let at_socket = nobody_listens_at(&live);
        let through_link = nobody_listens_at(&to_live);
        drop(listener);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!at_socket, "a listening socket was taken for nobody");
        assert!(
            !through_link,
            "a link to a listening socket was taken for nobody"
        );
    }

    /// On Linux a listener whose accept backlog is full makes a connect wait
    /// (EAGAIN) rather than refuse, so it is still listened at.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_listener_with_a_full_backlog_is_listened_at_on_linux() {
        let dir = scratch("full-backlog");
        let path = dir.join("full.sock");
        let address = rustix::net::SocketAddrUnix::new(&path).unwrap();
        let listener = nonblocking_stream_socket().unwrap();
        rustix::net::bind(&listener, &address).unwrap();
        rustix::net::listen(&listener, 1).unwrap();
        let mut waiting = Vec::new();
        loop {
            let client = nonblocking_stream_socket().unwrap();
            match rustix::net::connect(&client, &address) {
                Ok(()) => waiting.push(client),
                Err(rustix::io::Errno::AGAIN) => break,
                Err(other) => panic!("a connect to a listener that never accepts: {other}"),
            }
            assert!(waiting.len() < 64, "the backlog never filled");
        }
        let listened = !nobody_listens_at(&path);
        drop(waiting);
        drop(listener);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            listened,
            "a listener with a full backlog was taken for nobody"
        );
    }

    /// A daemon socket admits only this user once bound: another user who can
    /// reach its directory (the shared tmp fallback) cannot connect to it.
    #[tokio::test]
    async fn a_bound_daemon_socket_is_private_to_this_user() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = scratch("private");
        let socket = dir.join("d.sock");
        let listener = bind_tokio(&Rendezvous::from_socket_path(&socket)).unwrap();
        let mode = std::fs::symlink_metadata(&socket)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        drop(listener);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(mode, 0o600, "the bound socket's mode is {mode:o}");
    }
}

/// The rules a Windows client follows on a busy pipe, as plain values, so they
/// are checked on every platform.
#[cfg(test)]
mod busy_pipe_tests {
    use std::time::Duration;

    use super::*;

    /// A connect that timed out is unproven, like a listener of another user,
    /// and never "nothing listens", which a session would heal and retry.
    #[test]
    fn a_connect_that_timed_out_is_unproven() {
        let busy = io::Error::new(
            io::ErrorKind::TimedOut,
            "every instance of the pipe stayed busy for 2000 ms",
        );
        assert!(
            matches!(unconnected(busy), ConnectError::Unproven(reason) if reason.contains("busy")),
            "a timed-out connect is unproven, with its reason"
        );
        let wrapped = anyhow::Error::new(unconnected(io::Error::from(io::ErrorKind::TimedOut)))
            .context("connecting to daemon socket");
        assert!(is_unproven(&wrapped), "callers see it through context");
        assert!(
            matches!(
                unconnected(io::Error::from(io::ErrorKind::NotFound)),
                ConnectError::Io(_)
            ),
            "a pipe that is not there stays a plain connect error"
        );
    }

    /// Each wait on a busy pipe is a real, finite time-out: at least 1 ms,
    /// since 0 asks for the default the pipe's creator set, and never the
    /// value that waits forever, however much of the limit is left.
    #[test]
    fn a_busy_pipe_wait_is_never_the_creators_default_nor_endless() {
        assert_eq!(pipe_wait_millis(Duration::ZERO), 1);
        assert_eq!(pipe_wait_millis(Duration::from_micros(999)), 1);
        assert_eq!(pipe_wait_millis(Duration::from_millis(1)), 1);
        assert_eq!(pipe_wait_millis(Duration::from_millis(1999)), 1999);
        assert_eq!(
            pipe_wait_millis(Duration::from_millis(u64::from(u32::MAX))),
            u32::MAX - 1
        );
        assert_eq!(pipe_wait_millis(Duration::MAX), u32::MAX - 1);
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use std::os::windows::io::{AsHandle as _, AsRawHandle as _, FromRawHandle as _, OwnedHandle};
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, FALSE, HANDLE, LocalFree, TRUE};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
        SE_KERNEL_OBJECT,
    };
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        DACL_SECURITY_INFORMATION, GetAce, GetAclInformation, GetSecurityDescriptorControl,
        GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, RevertToSelf,
        SE_DACL_PROTECTED, SECURITY_IMPERSONATION_LEVEL, SecurityIdentification, TOKEN_QUERY,
        TokenImpersonationLevel,
    };
    use windows_sys::Win32::System::Pipes::ImpersonateNamedPipeClient;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

    use super::*;

    /// `ACCESS_ALLOWED_ACE_TYPE` (winnt.h), which windows-sys keeps behind a
    /// feature this crate does not otherwise need.
    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;

    fn scratch_pipe(label: &str) -> Rendezvous {
        Rendezvous::from_socket_path(format!(
            "codegraph-transport-test-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    /// What the pipe behind a connected client says about who may use it.
    struct PipeSecurity {
        sddl: String,
        owner: String,
        protected: bool,
        /// Each DACL entry: its type and the SID it names.
        entries: Vec<(u8, String)>,
    }

    fn pipe_security(client: &Stream) -> PipeSecurity {
        let Stream::NamedPipe(pipe) = client;
        let handle = pipe.as_handle().as_raw_handle();
        let mut owner: PSID = null_mut();
        let mut dacl: *mut ACL = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        let wanted = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        // SAFETY: an FFI call; on success `descriptor` is a LocalAlloc block
        // that `owner` and `dacl` point into, freed at the end.
        let status = unsafe {
            GetSecurityInfo(
                handle,
                SE_KERNEL_OBJECT,
                wanted,
                &mut owner,
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut descriptor,
            )
        };
        assert_eq!(status, ERROR_SUCCESS, "GetSecurityInfo on the pipe");

        let mut text: windows_sys::core::PWSTR = null_mut();
        // SAFETY: `descriptor` is valid; on success `text` is a LocalAlloc string.
        let converted = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor,
                SDDL_REVISION_1,
                wanted,
                &mut text,
                null_mut(),
            )
        };
        assert_ne!(converted, FALSE, "the pipe's descriptor converts to SDDL");
        // SAFETY: the conversion wrote a NUL-terminated string.
        let sddl = unsafe { widestring::U16CStr::from_ptr_str(text) }.to_string_lossy();
        // SAFETY: `text` came from the conversion and is freed once.
        unsafe { LocalFree(text.cast()) };

        assert!(!owner.is_null(), "the pipe has an owner: {sddl}");
        // SAFETY: `owner` points into `descriptor`, still alive.
        let owner_sid = unsafe { peer::sid_string(owner) }.expect("the owner SID as a string");

        let mut control = 0u16;
        let mut revision = 0u32;
        // SAFETY: `descriptor` is valid; both outputs are plain integers.
        let read = unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) };
        assert_ne!(read, FALSE, "the descriptor's control bits");

        assert!(!dacl.is_null(), "the pipe has a DACL: {sddl}");
        let mut size = ACL_SIZE_INFORMATION::default();
        // SAFETY: `dacl` points into `descriptor`; `size` is the requested class.
        let sized = unsafe {
            GetAclInformation(
                dacl,
                (&raw mut size).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        };
        assert_ne!(sized, FALSE, "the DACL's size");
        let entries = (0..size.AceCount)
            .map(|index| {
                let mut ace: *mut std::ffi::c_void = null_mut();
                // SAFETY: `index` is below the DACL's entry count.
                let got = unsafe { GetAce(dacl, index, &mut ace) };
                assert_ne!(got, FALSE, "DACL entry {index}");
                let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
                // SAFETY: every ACE starts with an `ACE_HEADER`.
                let kind = unsafe { (*ace).Header.AceType };
                let sid = if kind == ACCESS_ALLOWED_ACE_TYPE {
                    // SAFETY: an allowed ACE's SID starts at `SidStart`.
                    unsafe { peer::sid_string((&raw mut (*ace).SidStart).cast()) }
                        .expect("the entry's SID as a string")
                } else {
                    String::new()
                };
                (kind, sid)
            })
            .collect();
        // SAFETY: `descriptor` came from `GetSecurityInfo` and is freed once.
        unsafe { LocalFree(descriptor) };
        PipeSecurity {
            sddl,
            owner: owner_sid,
            protected: control & SE_DACL_PROTECTED != 0,
            entries,
        }
    }

    /// The daemon pipe names this user as its owner and allows this user
    /// alone, through a protected DACL nothing inherited can widen.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_daemon_pipe_admits_only_this_user() {
        let rendezvous = scratch_pipe("admits");
        let listener = bind_tokio(&rendezvous).expect("bind the daemon pipe");
        let client = {
            let rendezvous = rendezvous.clone();
            tokio::task::spawn_blocking(move || connect_unchecked(&rendezvous))
        }
        .await
        .expect("the connecting task finishes")
        .expect("this user connects to the daemon pipe");
        let security = pipe_security(&client);
        drop(client);
        drop(listener);

        let me = peer::this_user_sid().expect("this user's SID");
        let sddl = &security.sddl;
        assert_eq!(security.owner, me, "the pipe's owner is this user: {sddl}");
        assert!(security.protected, "the pipe's DACL is protected: {sddl}");
        assert_eq!(
            security.entries,
            vec![(ACCESS_ALLOWED_ACE_TYPE, me)],
            "the pipe's DACL allows this user and nobody else: {sddl}"
        );
    }

    /// Nobody listens at a pipe name no listener bound; a bound one is listened
    /// at, and finding out never waits for the listener to accept.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn nobody_listens_only_at_a_pipe_nobody_bound() {
        let rendezvous = scratch_pipe("nobody");
        let name = rendezvous.socket_path.clone();
        assert!(nobody_listens_at(&name), "a pipe nobody bound");
        let listener = bind_tokio(&rendezvous).expect("bind the daemon pipe");
        let listened = !nobody_listens_at(&name);
        drop(listener);
        assert!(listened, "a bound pipe was taken for nobody");
    }

    /// While a daemon listens at a pipe name, a second listener cannot bind it:
    /// the first instance's `FILE_FLAG_FIRST_PIPE_INSTANCE` reserves the name,
    /// so whoever binds first, a squatter or this user's daemon, keeps it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_second_listener_cannot_take_a_bound_pipe_name() {
        let rendezvous = scratch_pipe("second");
        let first = bind_tokio(&rendezvous).expect("bind the daemon pipe");
        let second = bind_tokio(&rendezvous);
        drop(first);
        assert!(
            second.is_err(),
            "a second listener bound a pipe name already in use"
        );
    }

    /// The level at which the listener behind `server` may act as its client:
    /// the listener impersonates the client on this thread, reads the level
    /// of the token it was given, and reverts before returning.
    fn impersonation_level_of_client(server: &AsyncStream) -> SECURITY_IMPERSONATION_LEVEL {
        let AsyncStream::NamedPipe(pipe) = server;
        let handle = pipe.as_handle().as_raw_handle();
        // SAFETY: an FFI call on the live server end of a connected pipe.
        let impersonating = unsafe { ImpersonateNamedPipeClient(handle) };
        assert_ne!(
            impersonating,
            FALSE,
            "the listener impersonates its client: {}",
            io::Error::last_os_error()
        );
        let mut raw: HANDLE = null_mut();
        // SAFETY: an FFI call that writes a token handle on success. Opening
        // as self works at every level, Identification included.
        let opened = unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, TRUE, &mut raw) };
        let open_error = io::Error::last_os_error();
        // SAFETY: undoes the impersonation above, on the same thread.
        let reverted = unsafe { RevertToSelf() };
        assert_ne!(reverted, FALSE, "the listener reverts to itself");
        assert_ne!(opened, FALSE, "open the impersonation token: {open_error}");
        // SAFETY: `OpenThreadToken` succeeded, so `raw` is a handle nobody else owns.
        let token = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut level: SECURITY_IMPERSONATION_LEVEL = -1;
        let mut length = 0u32;
        // SAFETY: `level` is a writable cell of the size passed.
        let read = unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenImpersonationLevel,
                (&raw mut level).cast(),
                std::mem::size_of::<SECURITY_IMPERSONATION_LEVEL>() as u32,
                &mut length,
            )
        };
        assert_ne!(
            read,
            FALSE,
            "read the token's impersonation level: {}",
            io::Error::last_os_error()
        );
        level
    }

    /// A client opens the daemon pipe at the identification level: whoever
    /// listens at the name, a squatter included, may learn which user
    /// connected but cannot act as that user. Without the client's quality
    /// of service the level is `SecurityImpersonation`. The listener reads a
    /// byte first, so the check does not depend on whether a listener may
    /// impersonate before it has read anything.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_listener_can_identify_but_not_impersonate_a_client() {
        use std::io::Write as _;
        use std::time::Duration;

        use interprocess::local_socket::traits::tokio::Listener as _;
        use tokio::io::AsyncReadExt as _;

        let rendezvous = scratch_pipe("sqos");
        let listener = bind_tokio(&rendezvous).expect("bind the daemon pipe");
        let client = {
            let rendezvous = rendezvous.clone();
            tokio::task::spawn_blocking(move || connect(&rendezvous))
        };
        let mut server = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .expect("the daemon pipe accepts within 10 s")
            .expect("accept the client");
        let client = client
            .await
            .expect("the connecting task finishes")
            .expect("this user connects to the daemon pipe");
        (&client).write_all(b"?").expect("the client writes a byte");
        let mut byte = [0u8; 1];
        tokio::time::timeout(Duration::from_secs(10), server.read_exact(&mut byte))
            .await
            .expect("the listener reads within 10 s")
            .expect("the listener reads the client's byte");

        let level = impersonation_level_of_client(&server);
        drop(client);
        drop(server);
        drop(listener);
        assert_eq!(
            level, SecurityIdentification,
            "the listener got the client's token at level {level} \
             (1 = SecurityIdentification, 2 = SecurityImpersonation)"
        );
    }

    /// A pipe whose every instance stays busy, as when the process holding
    /// the name keeps its only instance taken, is given up once the busy-pipe
    /// limit has passed and counts as unproven, so a session serves in-process
    /// rather than wait for a free instance without end. The pipe carries this
    /// user's daemon descriptor, so only the wait, not the owner check, can
    /// make the connect unproven. Its creator's default wait is far past the
    /// limit: a client that asked for the default would wait that long.
    #[test]
    fn a_pipe_whose_every_instance_stays_busy_is_unproven_within_the_limit() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        use interprocess::os::windows::security_descriptor::AsSecurityDescriptor as _;
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
        };
        use windows_sys::Win32::System::Pipes::{
            CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
            PIPE_WAIT,
        };

        let rendezvous = scratch_pipe("busy");
        let path = widestring::U16CString::from_str(rendezvous.pipe_path().expect("the pipe path"))
            .expect("the pipe path in UTF-16");
        let descriptor = this_user_only().expect("this user's daemon pipe descriptor");
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.as_sd().cast_mut(),
            bInheritHandle: FALSE,
        };
        // SAFETY: an FFI call; `path`, `attributes` and the descriptor it
        // points to outlive it.
        let raw = unsafe {
            CreateNamedPipeW(
                path.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                512,
                512,
                600_000,
                &attributes,
            )
        };
        assert_ne!(
            raw,
            INVALID_HANDLE_VALUE,
            "create a pipe of one instance: {}",
            io::Error::last_os_error()
        );
        // SAFETY: `CreateNamedPipeW` succeeded, so `raw` is a handle nobody else owns.
        let server = unsafe { OwnedHandle::from_raw_handle(raw) };
        let occupant = connect_unchecked(&rendezvous).expect("take the pipe's only instance");

        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        std::thread::spawn(move || {
            let _ = tx.send(connect(&rendezvous));
        });
        // Bounded, so a wait without end fails the test instead of hanging it.
        let outcome = rx.recv_timeout(Duration::from_secs(10));
        let elapsed = started.elapsed();
        drop(occupant);
        drop(server);

        match outcome.expect("a connect to a busy pipe returns within 10 s") {
            Err(ConnectError::Unproven(reason)) => assert!(
                reason.contains("busy"),
                "unproven for another reason than the busy pipe: {reason}"
            ),
            Err(ConnectError::Io(error)) => {
                panic!("a busy pipe counted as one nobody listens at: {error}")
            }
            Ok(_) => panic!("connected to a pipe whose only instance was taken"),
        }
        assert!(
            elapsed >= BUSY_PIPE_WAIT,
            "gave up after {elapsed:?}, before the {BUSY_PIPE_WAIT:?} limit"
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "gave up after {elapsed:?}, well past the {BUSY_PIPE_WAIT:?} limit"
        );
    }
}
