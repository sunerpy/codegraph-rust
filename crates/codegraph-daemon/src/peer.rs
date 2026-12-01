//! Who is on the other end of a daemon connection.
//!
//! A session attaches only to a daemon that runs as the same operating-system
//! user, and a daemon serves only clients of that user. A rendezvous lives in a
//! place another user can reach (the shared tmp fallback socket on Unix, the
//! global pipe namespace on Windows), so connecting to it proves nothing about
//! who listens there. These checks ask the operating system instead:
//!
//! - Unix: the peer's effective uid from its socket credentials, compared with
//!   this process's effective uid. Linux also reports the peer's pid.
//! - Windows: a client reads the owner SID of the connected pipe; a daemon
//!   opens the connecting process's token. Either is compared with the user SID
//!   of this process's token. A pipe another account owns is still this user's
//!   when the token of its server process is: a daemon of v0.56.2 or earlier
//!   sets no descriptor, so an elevated one leaves its pipe to the
//!   Administrators group.
//!
//! Anything short of a proven match is unproven: callers treat
//! [`PeerCheck::OtherUser`] and [`PeerCheck::Unknown`] alike and fail closed.

use interprocess::local_socket::traits::StreamCommon as _;

use crate::transport::{AsyncStream, Stream};

/// What a connection's peer was proven to be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PeerCheck {
    /// The peer runs as this user. `pid` is the peer's process id where the
    /// platform reports one (Linux and Windows).
    ThisUser { pid: Option<u32> },
    /// The peer runs as another user.
    OtherUser(String),
    /// The peer's user could not be determined.
    Unknown(String),
}

/// A test build's instruction to treat this user's peer as another user's, so
/// a single-user machine can reach the refusal paths. Read once per process
/// from `CODEGRAPH_TEST_PEER_IDENTITY` in a `test-hooks` build; always
/// [`PeerOverride::Actual`] otherwise. Unit tests pass it directly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PeerOverride {
    /// Report the peer as it is.
    #[default]
    Actual,
    /// A client treats the listener it reached as another user's.
    ForeignListener,
    /// A daemon treats the client it accepted as another user's.
    ForeignClient,
}

impl PeerOverride {
    /// The override a `CODEGRAPH_TEST_PEER_IDENTITY` value names; no value, or
    /// one it does not know, leaves the check alone.
    fn from_test_value(value: Option<&str>) -> Self {
        match value {
            Some("foreign-listener") => Self::ForeignListener,
            Some("foreign-client") => Self::ForeignClient,
            _ => Self::Actual,
        }
    }

    /// This process's override: read from the environment on first use in a
    /// `test-hooks` build, and never in any other build.
    fn of_process() -> Self {
        #[cfg(feature = "test-hooks")]
        {
            static OVERRIDE: std::sync::OnceLock<PeerOverride> = std::sync::OnceLock::new();
            *OVERRIDE.get_or_init(|| {
                Self::from_test_value(
                    std::env::var("CODEGRAPH_TEST_PEER_IDENTITY")
                        .ok()
                        .as_deref(),
                )
            })
        }
        #[cfg(not(feature = "test-hooks"))]
        {
            Self::from_test_value(None)
        }
    }

    fn applied(self, side: Self, check: PeerCheck) -> PeerCheck {
        match check {
            PeerCheck::ThisUser { .. } if self == side => PeerCheck::OtherUser(
                "a test hook treats this user's peer as another user".to_string(),
            ),
            check => check,
        }
    }
}

/// Client side: whether the process listening at the other end of `stream`
/// runs as this user.
pub(crate) fn check_listener(stream: &Stream) -> PeerCheck {
    check_listener_with(stream, PeerOverride::of_process())
}

/// [`check_listener`] under an explicit override.
pub(crate) fn check_listener_with(stream: &Stream, assume: PeerOverride) -> PeerCheck {
    assume.applied(PeerOverride::ForeignListener, listener_identity(stream))
}

/// Daemon side: whether the process that connected `stream` runs as this user.
pub(crate) fn check_client(stream: &AsyncStream) -> PeerCheck {
    check_client_with(stream, PeerOverride::of_process())
}

/// [`check_client`] under an explicit override.
pub(crate) fn check_client_with(stream: &AsyncStream, assume: PeerOverride) -> PeerCheck {
    assume.applied(PeerOverride::ForeignClient, client_identity(stream))
}

#[cfg(unix)]
fn listener_identity(stream: &Stream) -> PeerCheck {
    from_credentials(stream.peer_creds())
}

#[cfg(unix)]
fn client_identity(stream: &AsyncStream) -> PeerCheck {
    from_credentials(stream.peer_creds())
}

/// The peer runs as this user when its effective uid, as the kernel recorded it
/// at connect (client) or listen (server) time, is this process's effective uid.
#[cfg(unix)]
fn from_credentials(
    credentials: std::io::Result<interprocess::local_socket::PeerCreds>,
) -> PeerCheck {
    let credentials = match credentials {
        Ok(credentials) => credentials,
        Err(error) => {
            return PeerCheck::Unknown(format!("reading the peer's credentials: {error}"));
        }
    };
    let Some(peer) = credentials.euid() else {
        return PeerCheck::Unknown("the peer's credentials carry no user id".to_string());
    };
    let own = rustix::process::geteuid().as_raw();
    if peer != own {
        return PeerCheck::OtherUser(format!(
            "the peer runs as uid {peer}, this process as uid {own}"
        ));
    }
    PeerCheck::ThisUser {
        pid: credentials
            .pid()
            .and_then(|pid| u32::try_from(pid).ok())
            .filter(|&pid| pid != 0),
    }
}

#[cfg(windows)]
fn listener_identity(stream: &Stream) -> PeerCheck {
    use std::os::windows::io::AsHandle as _;

    // The only variant on Windows, so a new one fails to compile here.
    let Stream::NamedPipe(pipe) = stream;
    match windows::pipe_owner_is_this_user(pipe.as_handle()) {
        Ok(true) => PeerCheck::ThisUser {
            pid: stream
                .peer_creds()
                .ok()
                .and_then(|credentials| credentials.pid()),
        },
        Ok(false) => server_identity(pipe.as_handle()),
        Err(error) => PeerCheck::Unknown(format!("reading the pipe's owner: {error}")),
    }
}

/// Who serves a pipe another account owns, from the token of its server
/// process, the check a daemon runs on its clients. A daemon of v0.56.2 or
/// earlier creates its pipe with the default descriptor, whose owner is the
/// Administrators group when the daemon runs elevated.
#[cfg(windows)]
fn server_identity(pipe: std::os::windows::io::BorrowedHandle<'_>) -> PeerCheck {
    let pid = match windows::pipe_server_process_id(pipe) {
        Ok(pid) => pid,
        Err(error) => {
            return PeerCheck::Unknown(format!(
                "the pipe is owned by another account, and its server process is unknown: {error}"
            ));
        }
    };
    match windows::process_is_this_user(pid) {
        Ok(true) => PeerCheck::ThisUser { pid: Some(pid) },
        Ok(false) => PeerCheck::OtherUser(format!(
            "the pipe and its server process {pid} run as another account"
        )),
        Err(error) => PeerCheck::Unknown(format!(
            "the pipe is owned by another account, and the user of its server process {pid} is \
             unknown: {error}"
        )),
    }
}

#[cfg(windows)]
fn client_identity(stream: &AsyncStream) -> PeerCheck {
    let pid = match stream.peer_creds().map(|credentials| credentials.pid()) {
        Ok(Some(pid)) => pid,
        Ok(None) => return PeerCheck::Unknown("the pipe reports no client process".to_string()),
        Err(error) => {
            return PeerCheck::Unknown(format!("reading the pipe's client process: {error}"));
        }
    };
    match windows::process_is_this_user(pid) {
        Ok(true) => PeerCheck::ThisUser { pid: Some(pid) },
        Ok(false) => PeerCheck::OtherUser(format!("process {pid} runs as another account")),
        Err(error) => PeerCheck::Unknown(format!("reading the user of process {pid}: {error}")),
    }
}

/// This process's user SID in string form, for the daemon pipe's descriptor.
#[cfg(windows)]
pub(crate) fn this_user_sid() -> std::io::Result<String> {
    windows::this_user_sid_string()
}

#[cfg(all(windows, test))]
pub(crate) use windows::sid_string;

/// The Win32 calls behind the Windows checks. Every handle and buffer they
/// return is owned and released here.
#[cfg(windows)]
mod windows {
    use std::io;
    use std::os::windows::io::{AsRawHandle as _, BorrowedHandle, FromRawHandle as _, OwnedHandle};
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, FALSE, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, GetSecurityInfo, SE_KERNEL_OBJECT,
    };
    use windows_sys::Win32::Security::{
        EqualSid, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::core::PWSTR;

    /// A token's `TOKEN_USER`, in the buffer `GetTokenInformation` filled; the
    /// SID it points to lives in the same buffer. `u64` cells keep the
    /// structure's pointer alignment.
    struct TokenUserBuffer(Vec<u64>);

    impl TokenUserBuffer {
        fn sid(&self) -> PSID {
            // SAFETY: `GetTokenInformation(TokenUser)` filled this aligned buffer,
            // which starts with a `TOKEN_USER`.
            unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
        }
    }

    /// The user of the token of `process`, a handle with query access.
    fn token_user(process: HANDLE) -> io::Result<TokenUserBuffer> {
        let mut raw: HANDLE = null_mut();
        // SAFETY: an FFI call that writes a token handle on success.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut raw) } == FALSE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `OpenProcessToken` succeeded, so `raw` is a handle nobody else owns.
        let token = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut length = 0u32;
        // SAFETY: a size query; with no buffer it writes only `length`.
        unsafe {
            GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut length)
        };
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
        // SAFETY: `buffer` holds at least `length` writable bytes.
        let filled = unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                buffer.as_mut_ptr().cast(),
                length,
                &mut length,
            )
        };
        if filled == FALSE {
            return Err(io::Error::last_os_error());
        }
        Ok(TokenUserBuffer(buffer))
    }

    /// This process's user.
    fn this_user() -> io::Result<TokenUserBuffer> {
        // SAFETY: the current-process pseudo-handle needs no closing.
        token_user(unsafe { GetCurrentProcess() })
    }

    /// This process's user SID in string form (`S-1-5-21-…`).
    pub(super) fn this_user_sid_string() -> io::Result<String> {
        let me = this_user()?;
        // SAFETY: `me` holds a valid SID while it lives.
        unsafe { sid_string(me.sid()) }
    }

    /// `sid` in string form (`S-1-5-21-…`).
    ///
    /// # Safety
    ///
    /// `sid` points to a valid SID for the duration of the call.
    pub(crate) unsafe fn sid_string(sid: PSID) -> io::Result<String> {
        let mut raw: PWSTR = null_mut();
        // SAFETY: the caller vouches for `sid`; on success `raw` is a
        // LocalAlloc string, freed below.
        if unsafe { ConvertSidToStringSidW(sid, &mut raw) } == FALSE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `ConvertSidToStringSidW` wrote a NUL-terminated string.
        let text = unsafe { widestring::U16CStr::from_ptr_str(raw) }.to_string();
        // SAFETY: `raw` came from `ConvertSidToStringSidW` and is freed once.
        unsafe { LocalFree(raw.cast()) };
        text.map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    /// Whether the owner of the pipe object behind `pipe` is this process's user.
    pub(super) fn pipe_owner_is_this_user(pipe: BorrowedHandle<'_>) -> io::Result<bool> {
        let me = this_user()?;
        let mut owner: PSID = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: an FFI call; on success `descriptor` is a LocalAlloc block that
        // `owner` points into, freed below.
        let status = unsafe {
            GetSecurityInfo(
                pipe.as_raw_handle(),
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        // SAFETY: both SIDs stay valid while `descriptor` and `me` live.
        let same = !owner.is_null() && unsafe { EqualSid(owner, me.sid()) } != FALSE;
        // SAFETY: `descriptor` came from `GetSecurityInfo` and is freed once.
        unsafe { LocalFree(descriptor) };
        Ok(same)
    }

    /// The id of the process serving the pipe behind the client handle `pipe`.
    pub(super) fn pipe_server_process_id(pipe: BorrowedHandle<'_>) -> io::Result<u32> {
        let mut pid = 0u32;
        // SAFETY: an FFI call on a live pipe handle that writes one `u32`.
        if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) } == FALSE {
            return Err(io::Error::last_os_error());
        }
        if pid == 0 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "the pipe reports no server process",
            ));
        }
        Ok(pid)
    }

    /// Whether process `pid` runs as this process's user. A process of another
    /// user usually cannot be opened at all, which is an error, not a match.
    pub(super) fn process_is_this_user(pid: u32) -> io::Result<bool> {
        let me = this_user()?;
        // SAFETY: an FFI call; null is failure, anything else a handle owned below.
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `OpenProcess` succeeded, so `raw` is a handle nobody else owns.
        let process = unsafe { OwnedHandle::from_raw_handle(raw) };
        let peer = token_user(process.as_raw_handle())?;
        // SAFETY: both SIDs stay valid while `peer` and `me` live.
        Ok(unsafe { EqualSid(peer.sid(), me.sid()) } != FALSE)
    }
}

#[cfg(test)]
mod tests {
    use interprocess::local_socket::traits::tokio::Listener as _;

    use super::*;
    use crate::transport::{Rendezvous, bind_tokio, connect_unchecked};

    /// A rendezvous nobody else uses: a short socket path under the temp dir on
    /// Unix (well inside `sun_path`), a bare pipe name on Windows. The returned
    /// directory, if any, is the caller's to remove.
    fn scratch_rendezvous(label: &str) -> (Rendezvous, Option<std::path::PathBuf>) {
        let unique = format!(
            "{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        #[cfg(unix)]
        {
            let dir = std::env::temp_dir().join(format!("cg-peer-{unique}"));
            std::fs::create_dir_all(&dir).unwrap();
            (Rendezvous::from_socket_path(dir.join("p.sock")), Some(dir))
        }
        #[cfg(windows)]
        {
            (
                Rendezvous::from_socket_path(format!("codegraph-peer-test-{unique}")),
                None,
            )
        }
    }

    /// Connect to a fresh listener of this process: the client's stream and the
    /// daemon side's accepted stream.
    async fn connected_pair(label: &str) -> (Stream, AsyncStream) {
        let (rendezvous, dir) = scratch_rendezvous(label);
        let listener = bind_tokio(&rendezvous).expect("bind a scratch listener");
        let client = {
            let rendezvous = rendezvous.clone();
            tokio::task::spawn_blocking(move || connect_unchecked(&rendezvous))
        };
        let accepted = tokio::time::timeout(std::time::Duration::from_secs(10), listener.accept())
            .await
            .expect("the scratch listener accepts within 10 s")
            .expect("accept the scratch connection");
        let client = client
            .await
            .expect("the connecting task finishes")
            .expect("connect to the scratch listener");
        if let Some(dir) = dir {
            let _ = std::fs::remove_dir_all(dir);
        }
        (client, accepted)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_peer_of_this_process_runs_as_this_user() {
        let (client, accepted) = connected_pair("this-user").await;
        let listener = check_listener_with(&client, PeerOverride::Actual);
        let connecting = check_client_with(&accepted, PeerOverride::Actual);
        assert!(
            matches!(listener, PeerCheck::ThisUser { .. }),
            "the listener is this user: {listener:?}"
        );
        assert!(
            matches!(connecting, PeerCheck::ThisUser { .. }),
            "the client is this user: {connecting:?}"
        );
        #[cfg(any(target_os = "linux", windows))]
        {
            let own = Some(std::process::id());
            assert_eq!(
                listener,
                PeerCheck::ThisUser { pid: own },
                "the listener's pid is this process"
            );
            assert_eq!(
                connecting,
                PeerCheck::ThisUser { pid: own },
                "the client's pid is this process"
            );
        }
    }

    /// A daemon of v0.56.2 or earlier creates its pipe without a descriptor.
    /// Elevated, as on GitHub's Windows runners, it leaves the pipe to the
    /// Administrators group; the client still proves the listener through the
    /// token of the pipe's server process.
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pipe_of_this_user_without_a_descriptor_runs_as_this_user() {
        use std::os::windows::io::AsHandle as _;

        use interprocess::local_socket::{GenericNamespaced, ListenerOptions, ToNsName as _};

        let (rendezvous, _) = scratch_rendezvous("no-descriptor");
        let name = rendezvous
            .socket_path
            .to_str()
            .unwrap()
            .to_ns_name::<GenericNamespaced>()
            .unwrap();
        let listener = ListenerOptions::new()
            .name(name)
            .create_tokio()
            .expect("bind a pipe with the default descriptor");
        let client = {
            let rendezvous = rendezvous.clone();
            tokio::task::spawn_blocking(move || connect_unchecked(&rendezvous))
        };
        let accepted = tokio::time::timeout(std::time::Duration::from_secs(10), listener.accept())
            .await
            .expect("the pipe accepts within 10 s")
            .expect("accept the connection");
        let client = client
            .await
            .expect("the connecting task finishes")
            .expect("connect to the pipe");

        let Stream::NamedPipe(pipe) = &client;
        // Not asserted: a process that is not elevated owns the pipe itself,
        // and the check then never needs the server process.
        eprintln!(
            "the default pipe's owner is this user: {:?}",
            windows::pipe_owner_is_this_user(pipe.as_handle())
        );
        assert_eq!(
            check_listener_with(&client, PeerOverride::Actual),
            PeerCheck::ThisUser {
                pid: Some(std::process::id())
            },
            "a pipe this user serves runs as this user, whoever owns it"
        );
        drop(accepted);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_override_treats_this_user_as_another_user_on_its_side_only() {
        let (client, accepted) = connected_pair("override").await;
        assert!(matches!(
            check_listener_with(&client, PeerOverride::ForeignListener),
            PeerCheck::OtherUser(_)
        ));
        assert!(matches!(
            check_client_with(&accepted, PeerOverride::ForeignClient),
            PeerCheck::OtherUser(_)
        ));
        assert!(
            matches!(
                check_listener_with(&client, PeerOverride::ForeignClient),
                PeerCheck::ThisUser { .. }
            ),
            "a client-side override leaves the listener check alone"
        );
        assert!(
            matches!(
                check_client_with(&accepted, PeerOverride::ForeignListener),
                PeerCheck::ThisUser { .. }
            ),
            "a listener-side override leaves the client check alone"
        );
    }

    #[test]
    fn only_the_two_named_test_values_override_a_check() {
        assert_eq!(
            PeerOverride::from_test_value(Some("foreign-listener")),
            PeerOverride::ForeignListener
        );
        assert_eq!(
            PeerOverride::from_test_value(Some("foreign-client")),
            PeerOverride::ForeignClient
        );
        for value in [None, Some(""), Some("foreign"), Some("FOREIGN-LISTENER")] {
            assert_eq!(
                PeerOverride::from_test_value(value),
                PeerOverride::Actual,
                "{value:?}"
            );
        }
    }
}
