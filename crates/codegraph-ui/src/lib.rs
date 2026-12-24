//! `codegraph ui` — the local browser viewer: a loopback HTTP server that answers
//! the viewer's JSON API from the project's index and serves the embedded web app.
//!
//! A port of upstream colbymchenry/codegraph `src/ui-server/**` (`v1.6.1`). The
//! viewer is a pure reader of an index that already exists: it never creates,
//! migrates or syncs one. Its one write is a saved trail under the index root
//! (`<IndexPaths::current_root()>/ui/trails/`), refused under `--read-only`.
//!
//! By default it listens on `127.0.0.1` only. A [`NetworkPolicy`] can bind
//! another address and answer other host names; outside that default every
//! request carries a token ([`Auth::Token`]) unless `--auth none` said
//! otherwise, which also makes the viewer read-only.

pub mod api;
pub mod assets;
pub mod browser;
pub mod caches;
pub mod events;
pub mod highlight;
pub mod respond;
pub mod security;
pub mod server;
pub mod session;

#[cfg(all(test, unix))]
#[path = "../../codegraph-core/src/test_fifo.rs"]
mod test_fifo;

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};

pub use security::{AllowedHost, FrameSource};
pub use server::{DEFAULT_PORT_ATTEMPTS, DEFAULT_UI_PORT};

/// How the viewer is started.
#[derive(Debug, Clone)]
pub struct UiOptions {
    /// The indexed project to read.
    pub project_root: PathBuf,
    /// An exact port, or `None` for the default with fallback.
    pub port: Option<u16>,
    /// Refuse every write, with the reason shown in place of Save.
    pub read_only: bool,
    /// Where the viewer listens and whom it answers.
    pub network: NetworkPolicy,
}

/// Who may use the viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Auth {
    /// The default: no token and writes allowed, for a loopback address only.
    Loopback,
    /// Every request carries the token, as the cookie the printed URL sets or
    /// as `Authorization: Bearer`.
    Token,
    /// `--auth none`: no token, and no writes.
    ExplicitNone,
}

/// Where the viewer listens and whom it answers. The default is
/// `127.0.0.1`, no other host name, `frame-ancestors 'none'` and no token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkPolicy {
    /// The address bound; `0.0.0.0` or `::` for every interface.
    pub host: IpAddr,
    /// The host names (and ports) clients may address beyond loopback and
    /// the bound address.
    pub allowed_hosts: Vec<AllowedHost>,
    /// Who may show the viewer in a frame.
    pub frame_ancestors: Vec<FrameSource>,
    pub auth: Auth,
}

impl Default for NetworkPolicy {
    fn default() -> Self {
        Self {
            host: server::LOOPBACK_ADDRESS,
            allowed_hosts: Vec::new(),
            frame_ancestors: vec![FrameSource::None],
            auth: Auth::Loopback,
        }
    }
}

impl NetworkPolicy {
    /// Why this policy cannot be served, in a sentence for the user: every
    /// interface with no host name to answer, `'none'` beside other frame
    /// sources or a source no parser made, or no token outside loopback
    /// without `--auth none`.
    pub fn check(&self) -> Result<(), String> {
        if self.host.is_unspecified() && self.allowed_hosts.is_empty() {
            return Err(format!(
                "--host {} listens on every interface; name the host names clients use with \
                 --allowed-host (for example --allowed-host viewer.example or --allowed-host \
                 192.0.2.10:4747).",
                self.host
            ));
        }
        security::check_frame_ancestors(&self.frame_ancestors)?;
        for source in &self.frame_ancestors {
            if let FrameSource::Origin(origin) = source
                && security::parse_frame_ancestor(origin).as_ref() != Ok(source)
            {
                return Err(security::parse_frame_ancestor(origin)
                    .err()
                    .unwrap_or_else(|| format!("--frame-ancestors cannot use {origin:?}.")));
            }
        }
        if self.auth == Auth::Loopback && !self.host.is_loopback() {
            return Err(format!(
                "The viewer answers without a token on a loopback address only, not on {}; \
                 use a token or --auth none.",
                self.host
            ));
        }
        Ok(())
    }
}

/// The [`Auth`] when none was asked for: a token outside loopback, and on
/// loopback too once another host name may reach the viewer (an
/// `--allowed-host`, a reverse proxy's shape) or another page may frame it (a
/// frame source other than `'none'`). With none of those, [`Auth::Loopback`]:
/// the default, as it was.
pub fn default_auth(host: IpAddr, allowed: &[AllowedHost], frames: &[FrameSource]) -> Auth {
    let framed = !matches!(frames, [] | [FrameSource::None]);
    if !host.is_loopback() || !allowed.is_empty() || framed {
        Auth::Token
    } else {
        Auth::Loopback
    }
}

/// The URLs a viewer on `port` answers, first the one to open: the bound
/// address unless it is every interface, then each allowed host's
/// ([`AllowedHost::url`]), each with the token when there is one.
pub fn viewer_urls(network: &NetworkPolicy, port: u16, token: Option<&str>) -> Vec<String> {
    let suffix = token.map(|t| format!("/?token={t}")).unwrap_or_default();
    let mut urls = Vec::new();
    if !network.host.is_unspecified() {
        urls.push(format!(
            "http://{}{suffix}",
            SocketAddr::new(network.host, port)
        ));
    }
    for entry in &network.allowed_hosts {
        let url = entry.url(port, &suffix);
        if !urls.contains(&url) {
            urls.push(url);
        }
    }
    urls
}

/// A running viewer: where it answers, and how to stop it.
pub struct UiServer {
    pub port: u16,
    /// The first of [`Self::urls`], the one to open.
    pub url: String,
    /// Every URL the viewer answers ([`viewer_urls`]).
    pub urls: Vec<String>,
    /// The token every request carries, under [`Auth::Token`].
    pub token: Option<String>,
    state: Arc<server::AppState>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl UiServer {
    /// The live channel's state, for tests and diagnostics.
    pub fn state(&self) -> &server::AppState {
        &self.state
    }

    /// Stop accepting, end every live stream, and wait for the server to drain.
    pub async fn close(mut self) {
        self.state.events.close();
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

/// The reason shown in place of Save when the viewer was started read-only.
pub const READ_ONLY_REASON: &str =
    "This viewer was started with --read-only, so trails cannot be saved.";

/// The reason shown in place of Save when `--auth none` made it read-only.
pub const AUTH_NONE_READ_ONLY_REASON: &str =
    "This viewer was started with --auth none, so trails cannot be saved.";

/// Bind and start the viewer. Resolves once the socket is bound, so the caller
/// can print a URL that already answers. A policy [`NetworkPolicy::check`]
/// refuses is refused before anything binds.
pub async fn start(options: UiOptions) -> anyhow::Result<UiServer> {
    options.network.check().map_err(anyhow::Error::msg)?;
    let listener = server::bind_on(options.network.host, options.port).await?;
    let port = listener.local_addr()?.port();
    let state = app_state(&options, port)?;
    let token = state.policy.token.clone();
    let urls = viewer_urls(&options.network, port, token.as_deref());
    let app = server::router(state.clone());
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    Ok(UiServer {
        port,
        url: urls[0].clone(),
        urls,
        token,
        state,
        shutdown: Some(tx),
        task: Some(task),
    })
}

/// Run the viewer until SIGINT or SIGTERM — for the CLI, which owns no async
/// runtime. `on_ready` runs once the socket is bound, with the URLs that
/// already answer (the first is the one to open) and the bound port.
pub fn serve_until_shutdown(
    options: UiOptions,
    on_ready: impl FnOnce(&[String], u16),
) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        let server = start(options).await?;
        on_ready(&server.urls, server.port);
        shutdown_signal().await;
        // Streams first: a client still attached would hold its socket open
        // against the server's own shutdown.
        server.close().await;
        Ok(())
    })
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate()).ok();
        let term = async {
            match terminate.as_mut() {
                Some(stream) => {
                    stream.recv().await;
                }
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            () = term => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// The server state for `options`, answering as if bound to `port` (the
/// `Host` and `Origin` checks compare against it). [`start`] builds one; tests
/// drive [`server::router`] over it without a socket.
pub fn app_state(options: &UiOptions, port: u16) -> anyhow::Result<Arc<server::AppState>> {
    options.network.check().map_err(anyhow::Error::msg)?;
    let requested = options.project_root.clone();
    let project_root = std::fs::canonicalize(&requested).unwrap_or(requested);
    let paths = session::resolve_paths(&project_root)?;
    let token = match options.network.auth {
        Auth::Token => Some(new_token()?),
        Auth::Loopback | Auth::ExplicitNone => None,
    };
    let policy = server::Policy::new(&options.network, token)?;
    // `--auth none` is never a writable viewer, whoever can reach it.
    let unauthenticated = options.network.auth == Auth::ExplicitNone;
    let read_only_reason = if options.read_only {
        Some(READ_ONLY_REASON.to_string())
    } else if unauthenticated {
        Some(AUTH_NONE_READ_ONLY_REASON.to_string())
    } else {
        None
    };
    let state = Arc::new(server::AppState {
        project_root: paths.project().to_path_buf(),
        paths,
        read_only: options.read_only || unauthenticated,
        read_only_reason,
        port: AtomicU16::new(port),
        policy,
        events: events::EventHub::new(),
        caches: caches::Caches::default(),
        trail_author: std::sync::OnceLock::new(),
        trail_writes: std::sync::Mutex::new(()),
    });
    state.port.store(port, Ordering::Relaxed);
    Ok(state)
}

/// A fresh token: 32 bytes from the system's random source, as 64 lower-case
/// hex digits, which no shell or `cmd /c start` reads as anything but text.
fn new_token() -> anyhow::Result<String> {
    use std::fmt::Write as _;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|err| anyhow::anyhow!("Could not draw a token for the viewer: {err}"))?;
    let mut token = String::with_capacity(64);
    for byte in bytes {
        let _ = write!(token, "{byte:02x}");
    }
    Ok(token)
}

/// Whether this binary carries the viewer bundle.
pub fn has_viewer() -> bool {
    assets::has_viewer()
}

/// The project root a `codegraph ui [path]` invocation reads: the nearest
/// directory at or above `start` holding an index, as upstream's walk-up does.
pub fn find_indexed_root(start: &Path) -> Option<PathBuf> {
    let mut current = std::fs::canonicalize(start).ok()?;
    loop {
        if let Ok(paths) = session::resolve_paths(&current)
            && paths.current_db().is_file()
        {
            return Some(current);
        }
        if !current.pop() {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts(raws: &[&str]) -> Vec<AllowedHost> {
        raws.iter()
            .map(|raw| security::parse_allowed_host(raw).unwrap())
            .collect()
    }

    fn frames(raws: &[&str]) -> Vec<FrameSource> {
        raws.iter()
            .map(|raw| security::parse_frame_ancestor(raw).unwrap())
            .collect()
    }

    fn ip(raw: &str) -> IpAddr {
        security::parse_host(raw).unwrap()
    }

    #[test]
    fn the_default_auth_wants_a_token_beyond_the_default_setup() {
        for (host, allowed, framed, expected) in [
            ("127.0.0.1", &[][..], &[][..], Auth::Loopback),
            ("127.0.0.1", &[], &["'none'"], Auth::Loopback),
            ("::1", &[], &[], Auth::Loopback),
            ("127.0.0.2", &[], &[], Auth::Loopback),
            ("::ffff:127.0.0.1", &[], &[], Auth::Loopback),
            ("127.0.0.1", &["viewer.test"], &[], Auth::Token),
            ("127.0.0.1", &["viewer.test:443"], &["'none'"], Auth::Token),
            ("127.0.0.1", &[], &["'self'"], Auth::Token),
            ("::1", &[], &["https://portal.example"], Auth::Token),
            ("192.0.2.10", &[], &[], Auth::Token),
            ("0.0.0.0", &["viewer.test"], &[], Auth::Token),
            ("::", &["viewer.test"], &["'none'"], Auth::Token),
        ] {
            assert_eq!(
                default_auth(ip(host), &hosts(allowed), &frames(framed)),
                expected,
                "{host} {allowed:?} {framed:?}"
            );
        }
    }

    #[test]
    fn a_policy_that_cannot_be_served_says_why() {
        for (given, named) in [("0.0.0.0", "0.0.0.0"), ("::ffff:0.0.0.0", "0.0.0.0")] {
            let wildcard = NetworkPolicy {
                host: ip(given),
                auth: Auth::Token,
                ..NetworkPolicy::default()
            };
            let refused = wildcard.check().unwrap_err();
            assert!(
                refused.starts_with(&format!("--host {named} listens on every interface; ")),
                "{given}: {refused}"
            );
        }
        let tokenless = NetworkPolicy {
            host: ip("192.0.2.10"),
            ..NetworkPolicy::default()
        };
        assert!(tokenless.check().unwrap_err().contains("192.0.2.10"));
        let injected = NetworkPolicy {
            frame_ancestors: vec![FrameSource::Origin(
                "https://portal.example; script-src *".to_string(),
            )],
            auth: Auth::Token,
            ..NetworkPolicy::default()
        };
        assert!(
            injected
                .check()
                .unwrap_err()
                .starts_with("--frame-ancestors takes ")
        );
        let combined = NetworkPolicy {
            frame_ancestors: vec![FrameSource::None, FrameSource::SelfOrigin],
            auth: Auth::Token,
            ..NetworkPolicy::default()
        };
        assert!(combined.check().unwrap_err().contains("cannot be combined"));
        assert_eq!(NetworkPolicy::default().check(), Ok(()));
        let none_everywhere = NetworkPolicy {
            host: ip("::"),
            allowed_hosts: hosts(&["viewer.test"]),
            auth: Auth::ExplicitNone,
            ..NetworkPolicy::default()
        };
        assert_eq!(none_everywhere.check(), Ok(()));
    }

    #[test]
    fn the_urls_name_the_bound_address_then_each_allowed_host() {
        let policy = |host: &str, allowed: &[&str]| NetworkPolicy {
            host: ip(host),
            allowed_hosts: hosts(allowed),
            auth: Auth::Token,
            ..NetworkPolicy::default()
        };
        assert_eq!(
            viewer_urls(&NetworkPolicy::default(), 4747, None),
            ["http://127.0.0.1:4747"]
        );
        assert_eq!(
            viewer_urls(&policy("::1", &[]), 4747, Some("ab")),
            ["http://[::1]:4747/?token=ab"]
        );
        assert_eq!(
            viewer_urls(&policy("::ffff:127.0.0.1", &[]), 4747, Some("ab")),
            ["http://127.0.0.1:4747/?token=ab"]
        );
        assert_eq!(
            viewer_urls(
                &policy("0.0.0.0", &["viewer.test", "viewer.test:443"]),
                4747,
                Some("ab")
            ),
            [
                "http://viewer.test:4747/?token=ab",
                "https://viewer.test/?token=ab"
            ]
        );
        assert_eq!(
            viewer_urls(
                &policy("192.0.2.10", &["192.0.2.10", "viewer.test:9000"]),
                4747,
                None
            ),
            ["http://192.0.2.10:4747", "http://viewer.test:9000"]
        );
    }

    #[test]
    fn a_token_is_64_fresh_hex_digits() {
        let first = new_token().unwrap();
        let second = new_token().unwrap();
        assert_eq!(first.len(), 64);
        assert!(
            first
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_ne!(first, second);
    }
}
