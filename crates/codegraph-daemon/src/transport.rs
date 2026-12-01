//! Cross-platform IPC transport for the daemon, backed by `interprocess`
//! local sockets (Unix-domain socket on unix, named pipe on windows).
//!
//! Both arms are wired: unix binds a `.sock` filesystem path via
//! `GenericFilePath`; windows binds a bare `codegraph-<hash16>` namespaced
//! name via `GenericNamespaced` (interprocess prepends `\\.\pipe\` itself).

use std::io;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

#[cfg(test)]
use interprocess::local_socket::ListenerNonblockingMode;
use interprocess::local_socket::ListenerOptions;
#[cfg(test)]
use interprocess::local_socket::traits::Listener as _;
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
        let bare = self.socket_path.to_str().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "daemon pipe name is not valid UTF-8",
            )
        })?;
        bare.to_ns_name::<GenericNamespaced>()
    }

    #[cfg(unix)]
    pub fn cleanup_path(&self) -> Option<&Path> {
        Some(self.socket_path.as_path())
    }
}

/// Whether the entry at `path` is provably a socket nobody listens on: the
/// entry itself (not what a link names) is a socket, and a non-blocking
/// connect to it is refused. Anything else — a successful connect, a full
/// backlog, a permission error, a path too long for an address, any other
/// error — may be a live listener, so the answer is `false` and the caller
/// leaves the entry alone. A probe that reaches a live daemon only opens a
/// session it closes at once.
#[cfg(unix)]
pub(crate) fn dead_socket_entry(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt as _;

    let is_socket =
        std::fs::symlink_metadata(path).is_ok_and(|entry| entry.file_type().is_socket());
    if !is_socket {
        return false;
    }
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
    let listener = ListenerOptions::new()
        .name(rendezvous.name()?)
        .create_sync()?;
    listener.set_nonblocking(ListenerNonblockingMode::Accept)?;
    Ok(listener)
}

/// Why [`connect`] handed back no stream.
#[derive(Debug)]
pub enum ConnectError {
    /// Nothing accepted a connection at the rendezvous.
    Io(io::Error),
    /// Something accepted it, but is not proven to be this user's daemon for
    /// this project: the operating system does not show it running as this
    /// user (the connection was closed without reading or writing a byte), or
    /// its hello names no project or another one (nothing was written to it).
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

/// Connect to the daemon at `rendezvous`, and keep the connection only if the
/// listener runs as this user. Every attach goes through here, so no hello is
/// read from, and no byte written to, a listener of another user.
pub fn connect(rendezvous: &Rendezvous) -> Result<Stream, ConnectError> {
    let stream = connect_unchecked(rendezvous).map_err(ConnectError::Io)?;
    match peer::check_listener(&stream) {
        PeerCheck::ThisUser { pid } => {
            tracing::debug!(?pid, "the daemon rendezvous listener runs as this user");
            Ok(stream)
        }
        PeerCheck::OtherUser(reason) | PeerCheck::Unknown(reason) => {
            Err(ConnectError::Unproven(reason))
        }
    }
}

/// Connect without asking who listens. Only [`connect`] and tests use it.
pub(crate) fn connect_unchecked(rendezvous: &Rendezvous) -> io::Result<Stream> {
    Stream::connect(rendezvous.name()?)
}

/// Bind the async (tokio) daemon listener at `rendezvous`. Mirrors [`bind`] but
/// produces an [`AsyncListener`] whose `accept().await` yields async streams for
/// the tokio accept loop. Must be called inside a tokio runtime context.
pub fn bind_tokio(rendezvous: &Rendezvous) -> io::Result<AsyncListener> {
    ListenerOptions::new()
        .name(rendezvous.name()?)
        .create_tokio()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn scratch(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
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

    /// Only a socket entry that refuses a connection is dead: a listening
    /// socket, a link to a dead socket, a regular file and a missing path are
    /// all left alone.
    #[test]
    fn only_a_socket_that_refuses_a_connection_is_dead() {
        let dir = scratch("dead-socket");
        let dead = dir.join("dead.sock");
        drop(std::os::unix::net::UnixListener::bind(&dead).unwrap());
        assert!(
            dead_socket_entry(&dead),
            "a socket nobody listens on is dead"
        );

        let live = dir.join("live.sock");
        let listener = std::os::unix::net::UnixListener::bind(&live).unwrap();
        assert!(!dead_socket_entry(&live), "a listening socket is not dead");
        drop(listener);

        let link = dir.join("link.sock");
        std::os::unix::fs::symlink(&dead, &link).unwrap();
        assert!(!dead_socket_entry(&link), "a link is not a socket entry");

        let file = dir.join("file.sock");
        std::fs::write(&file, b"not a socket").unwrap();
        assert!(!dead_socket_entry(&file), "a regular file is not a socket");
        assert!(!dead_socket_entry(&dir.join("missing.sock")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
