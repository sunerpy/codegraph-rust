//! Opt-in automatic initialization (sunerpy/codegraph-rust#269), the CLI's
//! part. `codegraph-mcp` decides when a stdio session builds the index of the
//! folder it started in ([`codegraph_mcp::auto_init`]); this module reads the
//! switch for it, starts each build as a detached `codegraph init`, and maps
//! how that `init` ends to its exit code.
//!
//! - [`for_stdio_session`] reads `CODEGRAPH_MCP_AUTO_INIT` (only exactly `1`
//!   turns the feature on) and `CODEGRAPH_MCP_AUTO_INIT_WAIT_MS` once, when a
//!   stdio session starts. The daemon is never started with the switch
//!   ([`codegraph_daemon::spawn_detached_daemon`]), and neither it nor
//!   `serve --http` builds a handler that could build an index.
//! - [`DetachedInit`] runs `current_exe() init <project>` with
//!   `CODEGRAPH_AUTO_INIT_INTERNAL=1` ([`codegraph_daemon::spawn_detached_auto_init`])
//!   and reports how it exited.
//! - That `init` builds as [`codegraph_store::RebuildKind::AutoInit`] and
//!   waits at most [`LEASE_TIMEOUT`] for a lease. [`outcome`] makes an index
//!   another process finished meanwhile a success, and an index another
//!   process holds or is creating a step aside, which exits
//!   [`STEPPED_ASIDE_EXIT`] so the session asks again on a later call.

use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::path::Path;
use std::process::ExitStatus;
use std::sync::Arc;
use std::time::Duration;

use codegraph_daemon::{CODEGRAPH_AUTO_INIT_INTERNAL, CODEGRAPH_MCP_AUTO_INIT, InstallIdentity};
use codegraph_mcp::rmcp_handler::{TOOL_TIMEOUT_ENV, parse_tool_timeout};
use codegraph_mcp::{AutoInit, AutoInitPolicy, AutoInitializer, BuildExit, BuildWaiter};
use codegraph_store::{IndexLeaseError, RebuildError, StoreError};

/// Env var: milliseconds the tool call that starts an automatic
/// initialization waits for the build before it answers that the index is
/// being built.
pub(crate) const CODEGRAPH_MCP_AUTO_INIT_WAIT_MS: &str = "CODEGRAPH_MCP_AUTO_INIT_WAIT_MS";

/// The first call's wait when [`CODEGRAPH_MCP_AUTO_INIT_WAIT_MS`] is unset or
/// not a whole number of milliseconds.
const DEFAULT_WAIT: Duration = Duration::from_millis(15_000);

/// The longest first-call wait.
const MAX_WAIT: Duration = Duration::from_millis(120_000);

/// How long the `init` of an automatic initialization waits for each lease on
/// the index before it steps aside: another process that holds it longer is
/// building or changing the index, and the session asks again later.
pub(crate) const LEASE_TIMEOUT: Duration = Duration::from_secs(5);

/// The exit code of an automatic `init` that stepped aside for another
/// process (`EX_TEMPFAIL`). No other exit of the CLI uses it: 0, 1, clap's 2
/// for a usage error, 101 for a panic.
pub(crate) const STEPPED_ASIDE_EXIT: i32 = 75;

/// Whether this process is the `init` an automatic initialization started.
pub(crate) fn is_internal() -> bool {
    std::env::var(CODEGRAPH_AUTO_INIT_INTERNAL).as_deref() == Ok("1")
}

/// Automatic initialization for a stdio session started in `launch_root`
/// (`--path`, or the current directory, made absolute): a policy only when
/// the MCP host set `CODEGRAPH_MCP_AUTO_INIT=1` in the server's environment.
pub(crate) fn for_stdio_session(launch_root: &Path) -> AutoInit {
    let policy = switched_on(std::env::var_os(CODEGRAPH_MCP_AUTO_INIT).as_deref()).then(|| {
        let tool_timeout = parse_tool_timeout(std::env::var(TOOL_TIMEOUT_ENV).ok().as_deref());
        AutoInitPolicy {
            launch_root: launch_root.to_path_buf(),
            wait: first_call_wait(
                std::env::var(CODEGRAPH_MCP_AUTO_INIT_WAIT_MS)
                    .ok()
                    .as_deref(),
                tool_timeout,
            ),
        }
    });
    // Without a policy the initializer is never asked, so nothing is recorded.
    let install = policy.as_ref().and_then(|_| InstallIdentity::current());
    AutoInit {
        policy,
        initializer: Arc::new(DetachedInit { install }),
    }
}

/// Whether a raw `CODEGRAPH_MCP_AUTO_INIT` turns the feature on: exactly `1`,
/// as for `CODEGRAPH_NO_DAEMON`.
fn switched_on(raw: Option<&OsStr>) -> bool {
    raw == Some(OsStr::new("1"))
}

/// The first call's wait from a raw [`CODEGRAPH_MCP_AUTO_INIT_WAIT_MS`]: its
/// whole milliseconds up to [`MAX_WAIT`], or [`DEFAULT_WAIT`] when it is unset
/// or not a number, and always shorter than the tool timeout (`None` is
/// unbounded), so the call answers before the timeout ends it.
fn first_call_wait(raw: Option<&str>, tool_timeout: Option<Duration>) -> Duration {
    let wait = raw
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map_or(DEFAULT_WAIT, Duration::from_millis)
        .min(MAX_WAIT);
    tool_timeout.map_or(wait, |timeout| {
        wait.min(timeout.saturating_sub(Duration::from_secs(1)))
    })
}

/// Starts the build of an automatic initialization: `codegraph init
/// <project>` of this install, in a process of its own.
struct DetachedInit {
    /// The install the session runs from, as it was when the session started.
    install: Option<InstallIdentity>,
}

impl AutoInitializer for DetachedInit {
    fn install_replaced(&self) -> bool {
        // An install that could not be recorded cannot be checked; it counts
        // as replaced, so no build runs a release this session may not read.
        self.install.as_ref().is_none_or(InstallIdentity::changed)
    }

    fn start(&self, project: &Path) -> io::Result<BuildWaiter> {
        let exe = std::env::current_exe()?;
        let mut child = codegraph_daemon::spawn_detached_auto_init(&exe, project)?;
        Ok(Box::new(move || build_exit(child.wait())))
    }
}

/// How a build ended, from what waiting for its process returned.
fn build_exit(waited: io::Result<ExitStatus>) -> BuildExit {
    match waited {
        Ok(status) if status.success() => BuildExit::Succeeded,
        Ok(status) if status.code() == Some(STEPPED_ASIDE_EXIT) => BuildExit::Busy,
        Ok(status) => BuildExit::Failed {
            detail: status
                .code()
                .map_or_else(|| status.to_string(), |code| format!("exit status {code}")),
        },
        Err(error) => BuildExit::Failed {
            detail: format!("its exit could not be awaited: {error}"),
        },
    }
}

/// An automatic `init` that stepped aside for another process, which holds
/// the index or is creating it. The CLI exits [`STEPPED_ASIDE_EXIT`] with it
/// and prints the cause.
#[derive(Debug)]
pub(crate) struct SteppedAside(anyhow::Error);

impl fmt::Display for SteppedAside {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:#}", self.0)
    }
}

impl std::error::Error for SteppedAside {}

/// How an automatic `init` that did not build the index ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// Another process built the index after the session looked.
    AlreadyCurrent,
    /// Another process holds the index or is creating it.
    SteppedAside,
    /// Anything else: the session does not try again.
    Failed,
}

/// What an automatic `init` of `project` that ended with `result` reports.
/// An index another process finished meanwhile is a success, as the
/// `Already initialized` of an explicit init is, and changed nothing; an
/// index another process holds or is creating makes it step aside.
pub(crate) fn outcome(result: anyhow::Result<()>, project: &Path) -> anyhow::Result<()> {
    let Err(error) = result else {
        return Ok(());
    };
    match end_of(&error) {
        End::AlreadyCurrent => {
            println!("Already initialized in {}", project.display());
            Ok(())
        }
        End::SteppedAside => Err(SteppedAside(error).into()),
        End::Failed => Err(error),
    }
}

/// The exit code of a command that failed with `error`:
/// [`STEPPED_ASIDE_EXIT`] for an automatic `init` that stepped aside, else 1.
pub(crate) fn exit_code(error: &anyhow::Error) -> i32 {
    if error.is::<SteppedAside>() {
        STEPPED_ASIDE_EXIT
    } else {
        1
    }
}

fn end_of(error: &anyhow::Error) -> End {
    for cause in error.chain() {
        if cause.is::<crate::AnotherProcessRebuilding>() {
            return End::SteppedAside;
        }
        let lease = if let Some(rebuild) = cause.downcast_ref::<RebuildError>() {
            match rebuild {
                RebuildError::AlreadyCurrent { .. } => return End::AlreadyCurrent,
                RebuildError::Lease(lease) | RebuildError::Store(StoreError::Lease(lease)) => {
                    Some(lease)
                }
                _ => None,
            }
        } else if let Some(StoreError::Lease(lease)) = cause.downcast_ref::<StoreError>() {
            Some(lease)
        } else {
            cause.downcast_ref::<IndexLeaseError>()
        };
        if lease.is_some_and(held_elsewhere) {
            return End::SteppedAside;
        }
    }
    End::Failed
}

/// Whether a lease error means that another process holds the index or is
/// creating it: the lease stayed taken for the whole budget, or another
/// process created the new index root or its lock first.
fn held_elsewhere(error: &IndexLeaseError) -> bool {
    matches!(
        error,
        IndexLeaseError::TimedOut { .. }
            | IndexLeaseError::NamespaceAlreadyExists { .. }
            | IndexLeaseError::LockCreationConflict { .. }
    )
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::ExitStatus;
    use std::time::Duration;

    use anyhow::{Context as _, anyhow};
    use codegraph_mcp::BuildExit;
    use codegraph_store::{IndexLeaseError, RebuildError, StoreError};

    use codegraph_daemon::InstallIdentity;
    use codegraph_mcp::AutoInitializer as _;

    use super::{
        DetachedInit, STEPPED_ASIDE_EXIT, build_exit, exit_code, first_call_wait, outcome,
        switched_on,
    };

    #[test]
    fn only_exactly_1_turns_automatic_initialization_on() {
        assert!(switched_on(Some(OsStr::new("1"))));
        for raw in ["0", "true", "yes", " 1", "1 ", "01", ""] {
            assert!(!switched_on(Some(OsStr::new(raw))), "{raw:?}");
        }
        assert!(!switched_on(None));
    }

    #[test]
    fn the_first_call_waits_15_s_by_default_at_most_120_s_and_less_than_the_tool_timeout() {
        let minute = Some(Duration::from_secs(60));
        assert_eq!(first_call_wait(None, minute), Duration::from_secs(15));
        assert_eq!(first_call_wait(None, None), Duration::from_secs(15));
        for raw in ["", "  ", "soon", "-1", "1.5", "15s", "18446744073709551616"] {
            assert_eq!(
                first_call_wait(Some(raw), minute),
                Duration::from_secs(15),
                "{raw:?}"
            );
        }
        assert_eq!(first_call_wait(Some("0"), minute), Duration::ZERO);
        assert_eq!(
            first_call_wait(Some(" 2500 "), minute),
            Duration::from_millis(2500)
        );
        assert_eq!(
            first_call_wait(Some("120000"), None),
            Duration::from_secs(120)
        );
        assert_eq!(
            first_call_wait(Some("999999"), None),
            Duration::from_secs(120)
        );
        // It ends a second before the tool timeout would end the call.
        assert_eq!(
            first_call_wait(Some("120000"), minute),
            Duration::from_secs(59)
        );
        assert_eq!(
            first_call_wait(None, Some(Duration::from_secs(10))),
            Duration::from_secs(9)
        );
        assert_eq!(
            first_call_wait(None, Some(Duration::from_secs(1))),
            Duration::ZERO
        );
    }

    #[cfg(unix)]
    fn exited(code: i32) -> ExitStatus {
        use std::os::unix::process::ExitStatusExt as _;
        ExitStatus::from_raw(code << 8)
    }

    #[cfg(windows)]
    fn exited(code: i32) -> ExitStatus {
        use std::os::windows::process::ExitStatusExt as _;
        ExitStatus::from_raw(code as u32)
    }

    #[test]
    fn a_build_that_exited_75_stepped_aside_and_any_other_failure_says_how_it_ended() {
        assert_eq!(build_exit(Ok(exited(0))), BuildExit::Succeeded);
        assert_eq!(build_exit(Ok(exited(STEPPED_ASIDE_EXIT))), BuildExit::Busy);
        for code in [1, 2, 101] {
            assert_eq!(
                build_exit(Ok(exited(code))),
                BuildExit::Failed {
                    detail: format!("exit status {code}")
                }
            );
        }
        assert_eq!(
            build_exit(Err(io::Error::other("no such process"))),
            BuildExit::Failed {
                detail: "its exit could not be awaited: no such process".to_string()
            }
        );
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt as _;
            let BuildExit::Failed { detail } = build_exit(Ok(ExitStatus::from_raw(9))) else {
                panic!("a killed build failed");
            };
            assert!(detail.contains("signal: 9"), "{detail}");
        }
    }

    /// The exit code an automatic `init` that failed with `error` ends with.
    fn exit_of(error: anyhow::Error) -> i32 {
        match outcome(Err(error), Path::new("/work/repo")) {
            Ok(()) => 0,
            Err(error) => exit_code(&error),
        }
    }

    #[test]
    fn an_automatic_init_exits_0_75_or_1_by_how_it_ended() {
        let root = || PathBuf::from("/work/repo/.codegraph");
        let lock = || PathBuf::from("/work/repo/.codegraph/index.lock");
        let timed_out = || IndexLeaseError::TimedOut { path: lock() };
        assert!(outcome(Ok(()), Path::new("/work/repo")).is_ok());

        // Another process built the index after the session looked.
        assert_eq!(
            exit_of(RebuildError::AlreadyCurrent { path: root() }.into()),
            0
        );

        // Another process holds the index or is creating it.
        for stepped_aside in [
            anyhow::Error::from(RebuildError::Lease(timed_out())),
            RebuildError::Lease(IndexLeaseError::NamespaceAlreadyExists { path: root() }).into(),
            RebuildError::Lease(IndexLeaseError::LockCreationConflict { path: lock() }).into(),
            RebuildError::Store(StoreError::Lease(timed_out())).into(),
            // The shared lease of the check for a readable current index.
            StoreError::Lease(timed_out()).into(),
            timed_out().into(),
            crate::AnotherProcessRebuilding {
                project: PathBuf::from("/work/repo"),
            }
            .into(),
            Err::<(), _>(RebuildError::Lease(timed_out()))
                .context("building the index")
                .unwrap_err(),
        ] {
            let shown = format!("{stepped_aside:#}");
            assert_eq!(exit_of(stepped_aside), STEPPED_ASIDE_EXIT, "{shown}");
        }

        // Anything else fails, and the session does not try again.
        for failed in [
            anyhow::Error::from(RebuildError::TombstoneRequiresExplicitInit { path: root() }),
            RebuildError::UninitializedRequiresExplicitInit { path: root() }.into(),
            RebuildError::Lease(IndexLeaseError::LockNotFound { path: lock() }).into(),
            RebuildError::Lease(IndexLeaseError::Cancelled { path: lock() }).into(),
            StoreError::Lease(IndexLeaseError::AliasedLock { path: lock() }).into(),
            anyhow!("the scan failed"),
        ] {
            let shown = format!("{failed:#}");
            assert_eq!(exit_of(failed), 1, "{shown}");
        }
    }

    #[test]
    fn a_stepped_aside_init_prints_its_cause_and_other_commands_exit_1() {
        let busy = crate::AnotherProcessRebuilding {
            project: PathBuf::from("/work/repo"),
        };
        let shown = busy.to_string();
        let Err(stepped_aside) = outcome(Err(busy.into()), Path::new("/work/repo")) else {
            panic!("a busy index makes an automatic init step aside");
        };
        assert_eq!(format!("{stepped_aside:#}"), shown);
        // An explicit init that finds another process rebuilding exits 1.
        let explicit = anyhow::Error::from(crate::AnotherProcessRebuilding {
            project: PathBuf::from("/work/repo"),
        });
        assert_eq!(exit_code(&explicit), 1);
        assert_eq!(exit_code(&anyhow!("any other error")), 1);
    }

    #[test]
    fn a_rewritten_or_unrecorded_install_counts_as_replaced() {
        let exe = std::env::temp_dir().join(format!(
            "codegraph-auto-init-install-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&exe, b"one build").unwrap();
        let recorded = DetachedInit {
            install: InstallIdentity::of(&exe),
        };
        assert!(
            recorded.install.is_some(),
            "the stand-in install is recorded"
        );
        assert!(!recorded.install_replaced(), "the same install");
        std::fs::write(&exe, b"another, longer build").unwrap();
        assert!(recorded.install_replaced(), "a rewritten install");
        std::fs::remove_file(&exe).unwrap();
        assert!(recorded.install_replaced(), "a removed install");
        assert!(
            DetachedInit { install: None }.install_replaced(),
            "an install that could not be recorded cannot be checked"
        );
    }
}
