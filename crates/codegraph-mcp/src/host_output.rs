//! A session whose host stops reading its output ends (upstream #2991).
//!
//! A host can close its end of a stdio server's stdout while it keeps the
//! server's stdin open and stays alive. Every reply after that fails, and a
//! serve loop that only logs the failure keeps reading requests it can no
//! longer answer, holding what the session holds (a direct session's writer
//! slot) until the host also closes stdin, which it may never do.
//!
//! So a write that fails because nothing reads the other end any more ends the
//! session, as the end of its input does. A write that waits on a host that
//! reads slowly is backpressure, not failure, and is left alone. A host that
//! stops reading while the server is silent is noticed at the next write.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::AsyncWrite;
use tokio_util::sync::CancellationToken;

/// `ERROR_PIPE_NOT_CONNECTED`: a write to a named pipe whose other end
/// disconnected. The standard library has no [`io::ErrorKind`] for it.
const ERROR_PIPE_NOT_CONNECTED: i32 = 233;

/// Whether a failed write means nothing reads the other end of the output any
/// more: `EPIPE` on a pipe, a reset or aborted connection on a socket, and on
/// Windows `ERROR_BROKEN_PIPE` and `ERROR_NO_DATA` (both
/// [`io::ErrorKind::BrokenPipe`]) or `ERROR_PIPE_NOT_CONNECTED`.
#[must_use]
pub fn output_reader_gone(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
    ) || (cfg!(windows) && error.raw_os_error() == Some(ERROR_PIPE_NOT_CONNECTED))
}

/// An [`AsyncWrite`] that cancels `reader_gone` the first time a write, flush
/// or shutdown of `inner` fails with [`output_reader_gone`]. The error still
/// reaches the caller unchanged; any other result passes through as it is.
pub(crate) struct BrokenPipeAwareWriter<W> {
    inner: W,
    reader_gone: CancellationToken,
}

impl<W> BrokenPipeAwareWriter<W> {
    pub(crate) fn new(inner: W, reader_gone: CancellationToken) -> Self {
        Self { inner, reader_gone }
    }

    fn observe<T>(&self, poll: Poll<io::Result<T>>) -> Poll<io::Result<T>> {
        if let Poll::Ready(Err(error)) = &poll
            && output_reader_gone(error)
        {
            self.reader_gone.cancel();
        }
        poll
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for BrokenPipeAwareWriter<W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let poll = Pin::new(&mut this.inner).poll_write(cx, buf);
        this.observe(poll)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let poll = Pin::new(&mut this.inner).poll_write_vectored(cx, bufs);
        this.observe(poll)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let poll = Pin::new(&mut this.inner).poll_flush(cx);
        this.observe(poll)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let poll = Pin::new(&mut this.inner).poll_shutdown(cx);
        this.observe(poll)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use tokio::io::AsyncWriteExt as _;

    use super::*;

    #[test]
    fn a_reader_that_went_away_is_told_apart_from_other_write_failures() {
        for kind in [
            io::ErrorKind::BrokenPipe,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::ConnectionAborted,
        ] {
            assert!(output_reader_gone(&kind.into()), "{kind:?}");
        }
        for kind in [
            io::ErrorKind::WouldBlock,
            io::ErrorKind::Interrupted,
            io::ErrorKind::WriteZero,
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::Other,
        ] {
            assert!(!output_reader_gone(&kind.into()), "{kind:?}");
        }
    }

    /// The error the operating system itself gives a write to a pipe whose
    /// read end is closed: `EPIPE`, or `ERROR_NO_DATA` on Windows.
    #[test]
    fn a_write_to_a_pipe_whose_read_end_closed_means_the_reader_is_gone() {
        let (reader, mut writer) = io::pipe().unwrap();
        drop(reader);
        let error = writer.write_all(b"{}\n").unwrap_err();
        assert!(
            output_reader_gone(&error),
            "{error:?} (os error {:?})",
            error.raw_os_error()
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_windows_pipe_errors_mean_the_reader_is_gone() {
        // ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED.
        for code in [109, 232, ERROR_PIPE_NOT_CONNECTED] {
            assert!(
                output_reader_gone(&io::Error::from_raw_os_error(code)),
                "{code}"
            );
        }
        // ERROR_ACCESS_DENIED, ERROR_INVALID_HANDLE.
        for code in [5, 6] {
            assert!(
                !output_reader_gone(&io::Error::from_raw_os_error(code)),
                "{code}"
            );
        }
    }

    /// An output that accepts `accept` bytes, then fails every write and
    /// every flush with `kind`.
    struct Failing {
        kind: io::ErrorKind,
        accept: usize,
    }

    impl AsyncWrite for Failing {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            let this = self.get_mut();
            if this.accept == 0 {
                return Poll::Ready(Err(this.kind.into()));
            }
            let taken = buf.len().min(this.accept);
            this.accept -= taken;
            Poll::Ready(Ok(taken))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Err(self.kind.into()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    fn failing(
        kind: io::ErrorKind,
        accept: usize,
    ) -> (BrokenPipeAwareWriter<Failing>, CancellationToken) {
        let token = CancellationToken::new();
        let output = BrokenPipeAwareWriter::new(Failing { kind, accept }, token.clone());
        (output, token)
    }

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn a_write_whose_reader_is_gone_fires_the_token_and_keeps_its_error() {
        let (mut output, token) = failing(io::ErrorKind::BrokenPipe, 0);
        let error = block_on(output.write_all(b"{}\n")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert!(token.is_cancelled());
    }

    #[test]
    fn a_flush_whose_reader_is_gone_fires_the_token() {
        let (mut output, token) = failing(io::ErrorKind::BrokenPipe, usize::MAX);
        block_on(output.write_all(b"{}\n")).unwrap();
        assert!(!token.is_cancelled(), "an accepted write fired the token");
        let error = block_on(output.flush()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert!(token.is_cancelled());
    }

    #[test]
    fn other_write_failures_leave_the_session_running() {
        for kind in [io::ErrorKind::PermissionDenied, io::ErrorKind::Other] {
            let (mut output, written) = failing(kind, 0);
            assert_eq!(
                block_on(output.write_all(b"{}\n")).unwrap_err().kind(),
                kind
            );
            let (mut output, flushed) = failing(kind, usize::MAX);
            assert_eq!(block_on(output.flush()).unwrap_err().kind(), kind);
            assert!(
                !written.is_cancelled() && !flushed.is_cancelled(),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn writes_that_succeed_pass_through_unchanged() {
        let token = CancellationToken::new();
        let mut output = BrokenPipeAwareWriter::new(Vec::new(), token.clone());
        block_on(async {
            output.write_all(b"{\"jsonrpc\":\"2.0\"}\n").await?;
            output.flush().await?;
            output.shutdown().await
        })
        .unwrap();
        assert_eq!(output.inner, b"{\"jsonrpc\":\"2.0\"}\n");
        assert!(!token.is_cancelled());
    }
}
