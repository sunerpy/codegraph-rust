//! rmcp `ServerHandler` for CodeGraph — the official-SDK stdio transport,
//! running ALONGSIDE the hand-rolled [`crate::McpServer`].
//!
//! Reuses the sync engine + rendering layer verbatim: [`CodeGraphEngine`],
//! [`crate::schemas`], [`crate::instructions::server_instructions`], and the
//! `roots` project resolution. Only the transport/session shell is rmcp.
//!
//! ## Sync engine bridge
//!
//! [`CodeGraphEngine`] wraps a `rusqlite::Connection` — `Send + !Sync` — and is
//! deliberately request-scoped so its retained shared lease spans the complete
//! query but never survives into the next request. `call_tool` therefore does
//! the WHOLE "open + execute + render to an OWNED [`ToolResult`]" inside ONE
//! `spawn_blocking` closure. No engine borrow crosses the closure boundary.
//!
//! ## Panic isolation
//!
//! With `[profile.release] panic = "unwind"`, a panic inside the
//! `spawn_blocking` closure surfaces as `JoinError::is_panic()`, which this maps
//! to an `isError` [`CallToolResult`] — a tool bug returns an error and the
//! process/runtime stays alive (parity with the sync stdio server).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::handler::server::ServerHandler;
use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CallToolResponse, CallToolResult, ClientRequest,
    ContentBlock, CustomRequest, CustomResult, DiscoverResult, ErrorCode, ErrorData,
    InitializeRequestParams, InitializeResult, JsonObject, ListToolsResult, MetaObject,
    PaginatedRequestParams, ProtocolVersion, RequestMetaObject, ServerCapabilities, ServerConfig,
    ServerResult, Tool,
};
use rmcp::service::{NotificationContext, RequestContext, RoleServer};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::auto_init::{
    Admission, AutoInit, AutoInitSession, CallFacts, Finished, RootsSeen, Unfinished,
    building_message, busy_message, did_not_run, failed_note, same_directory, shown, shown_text,
    stepped_aside_message,
};
use crate::engine::{AnswerOptions, CodeGraphEngine, cap_answer};
use crate::git_boundary::{BoundaryCache, CallOrigin};
use crate::host_output::BrokenPipeAwareWriter;
use crate::instructions::{instructions_for_client, server_instructions};
use crate::opencode::tools_for_client;
use crate::project_services::ProjectServiceBroker;
use crate::protocol::ToolResult;
use crate::roots::{
    Pin, PinScope, ServerRootDiscovery, WorkspaceRoots, about_default_project, db_exists_for,
    db_path_for, default_refused_message, has_indexed_default, not_indexed_message_noting,
    pin_admits, pin_anchor, pin_refusal, pin_refusal_message, refusal_message, reported_root_paths,
    subproject_candidates_notice,
};
use crate::schemas;
use crate::server_info::server_info;

/// Test-only tool name that forces the `spawn_blocking` closure to panic, so
/// the Q5-unwind panic→error mapping can be exercised (see `tests/rmcp_l3.rs`).
/// Gated on the `test-hooks` feature (auto-enabled for this crate's dev/test
/// builds) because `cfg!(test)` is false in the lib when linked by an
/// integration-test binary.
#[cfg(feature = "test-hooks")]
const PANIC_TOOL: &str = "__panic__";

/// Test-only tool name whose `spawn_blocking` closure SLEEPS well past any sane
/// per-call timeout, so the [`tokio::time::timeout`] wrapper in `call_tool` can
/// be exercised (see `tests/rmcp_l3.rs`). The blocking sleep intentionally
/// out-lives the timeout so the client-side `Elapsed` path fires first.
#[cfg(feature = "test-hooks")]
const SLEEP_TOOL: &str = "__sleep__";

/// Environment variable naming the per-tool-call wall-clock timeout, in whole
/// seconds. See [`parse_tool_timeout`] for the parse contract and
/// [`tool_timeout`] for the effective value.
pub const TOOL_TIMEOUT_ENV: &str = "CODEGRAPH_MCP_TOOL_TIMEOUT_SECS";

/// Default per-tool-call timeout when [`TOOL_TIMEOUT_ENV`] is unset or invalid.
/// 60s is generous — `explore` on a large repo can legitimately take a few
/// seconds — while still bounding the 2h+ wedged-call pathology.
const DEFAULT_TOOL_TIMEOUT_SECS: u64 = 60;

/// Parse a raw [`TOOL_TIMEOUT_ENV`] value into an optional timeout. Kept pure
/// (no env access) so it is unit-tested without env-race flakiness.
///
/// - `Some("0")` (after trimming) => `None`: the explicit opt-out escape hatch,
///   meaning NO timeout (unbounded, the pre-fix behavior for users who want it);
/// - `Some(n)` for a valid `u64` `n > 0` => `Some(Duration::from_secs(n))`;
/// - `None`, empty, whitespace-only, or unparseable => the
///   [`DEFAULT_TOOL_TIMEOUT_SECS`] default (a timeout, never unbounded on a typo).
///
/// The asymmetry is deliberate: unbounded is opt-in ONLY via a literal `0`, so
/// a fat-fingered value degrades to the safe bounded default rather than hanging.
pub fn parse_tool_timeout(raw: Option<&str>) -> Option<Duration> {
    let default = Some(Duration::from_secs(DEFAULT_TOOL_TIMEOUT_SECS));
    let Some(raw) = raw else {
        return default;
    };
    let trimmed = raw.trim();
    match trimmed.parse::<u64>() {
        Ok(0) => None,
        Ok(secs) => Some(Duration::from_secs(secs)),
        Err(_) => default,
    }
}

/// Effective per-tool-call timeout, read from [`TOOL_TIMEOUT_ENV`] via
/// [`parse_tool_timeout`]. `None` means unbounded (the `0` opt-out).
fn tool_timeout() -> Option<Duration> {
    parse_tool_timeout(std::env::var(TOOL_TIMEOUT_ENV).ok().as_deref())
}

/// The default project may be DISPLACED at runtime by roots adoption
/// (`on_initialized`, non-pinned mode), and adoption runs through a `&self`
/// handler, so it lives behind a `Mutex` for interior mutability. In pinned /
/// `no_roots` mode it never changes after construction.
type DefaultProject = Arc<Mutex<Option<PathBuf>>>;
type RootDiscovery = Arc<Mutex<ServerRootDiscovery>>;

/// Where the session's exchange of the client's workspace roots stands.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RootsExchange {
    /// `on_initialized` has not finished with the client's roots yet.
    Pending,
    /// The session did not ask the client for its roots.
    NotAsked,
    /// The client answered `roots/list` with `reported` roots, of which
    /// these folders are the ones that name a folder; `adopted` is the one
    /// that, being indexed, became the default project.
    Answered {
        roots: Vec<PathBuf>,
        reported: usize,
        adopted: Option<PathBuf>,
    },
    /// The `roots/list` request failed.
    Failed,
}

/// What automatic initialization makes of a tool call that found no index.
enum AutoInitCall {
    /// The not-indexed answer as it is.
    Unchanged,
    /// The not-indexed answer, with this sentence before its consent sentence.
    Note(String),
    /// This answer instead.
    Answer(String),
    /// An index appeared, or the client's indexed root was adopted: resolve
    /// the call again. A call that still finds no index gets the
    /// not-indexed answer with this sentence, when there is one, before its
    /// consent sentence.
    Resolve(Option<String>),
}

/// How a session reads a relative `projectPath`
/// ([`crate::roots::RelativeBase`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelativePaths {
    /// Against the session's working directory, its client's: a direct
    /// session.
    WorkingDirectory,
    /// Against the folder a proxied session started in; as an index root
    /// only when the session gave none.
    SessionStart,
    /// As an index root only, against the server's own folder: a
    /// streamable-HTTP session.
    ServerFolder,
}

/// rmcp handler state: the default project / cwd used to resolve a per-call
/// `projectPath`. `no_roots` mirrors the
/// [`crate::McpServer::http`] pin — when set, roots adoption is OFF (HTTP /
/// pinned mode); when clear, `on_initialized` may adopt an indexed client root.
pub struct CodeGraphHandler {
    default_project: DefaultProject,
    cwd: Option<PathBuf>,
    no_roots: bool,
    root_discovery: Option<RootDiscovery>,
    project_services: Option<ProjectServiceBroker>,
    /// Automatic initialization of the launch folder: only a stdio session
    /// the front end handed a policy has it.
    auto_init: Option<Arc<AutoInitSession>>,
    /// The project whose index this handler's process owns, as a running
    /// daemon owns its project's: a read of it that the read gate refuses for
    /// a `-wal`/`-shm` sidecar first folds back the sidecars no connection
    /// holds ([`open_engine`]). Only a daemon session sets it
    /// ([`Self::folding_own_index`]).
    own_index: Option<PathBuf>,
    /// What this session found between the folders its calls named and the
    /// index roots that answered them ([`crate::git_boundary`]).
    boundaries: Arc<BoundaryCache>,
    /// The folder the session started in, which its default project was
    /// resolved from ([`Self::started_in`]): a call without `projectPath`
    /// whose answer comes from another git worktree's index says so.
    start_path: Option<PathBuf>,
    /// What a relative `projectPath` is read against ([`Self::relative_base`]).
    relative_paths: RelativePaths,
    /// The `--path` the server was started with, which pins it to one
    /// project ([`Self::pinned_by_path`]).
    pin: Option<Pin>,
    roots_exchange: watch::Sender<RootsExchange>,
    /// What a test holds each tool call with after the call resolved its
    /// project ([`Self::hold_calls_after_resolution`]).
    #[cfg(test)]
    resolution_gate: Option<Arc<tokio::sync::Notify>>,
}

impl CodeGraphHandler {
    pub fn new(default_project: Option<PathBuf>) -> Self {
        Self::new_with_project_services(default_project, None)
    }

    /// Pinned/no-roots handler with an optional explicit-`projectPath` live
    /// service broker. The daemon and CLI integration layers supply the broker;
    /// library callers that only need request-scoped reads keep using [`Self::new`].
    pub fn new_with_project_services(
        default_project: Option<PathBuf>,
        project_services: Option<ProjectServiceBroker>,
    ) -> Self {
        Self {
            default_project: Arc::new(Mutex::new(default_project)),
            cwd: std::env::current_dir().ok(),
            no_roots: true,
            root_discovery: None,
            project_services,
            auto_init: None,
            own_index: None,
            boundaries: Arc::default(),
            start_path: None,
            relative_paths: RelativePaths::WorkingDirectory,
            pin: None,
            roots_exchange: watch::Sender::new(RootsExchange::Pending),
            #[cfg(test)]
            resolution_gate: None,
        }
    }

    /// This handler, for a session of the daemon that owns `project_root`'s
    /// index: a read of that project that the read gate refuses for a
    /// `-wal`/`-shm` sidecar runs the stale-sidecar recovery once and then
    /// opens the project again ([`open_engine`]). No other session folds:
    /// direct stdio sessions, the HTTP server and the CLI keep every read
    /// read-only.
    pub(crate) fn folding_own_index(mut self, project_root: PathBuf) -> Self {
        self.own_index = Some(project_root);
        self
    }

    /// This handler, for a session that started in `start`, the folder its
    /// default project was resolved from: a call without `projectPath` whose
    /// answer comes from the index of another git worktree than the one
    /// `start` is in says so ([`crate::git_boundary`]). A folder CodeGraph
    /// never opens as a project is not used, and nothing is asked about it.
    #[must_use]
    pub fn started_in(mut self, start: Option<PathBuf>) -> Self {
        self.start_path =
            start.filter(|start| codegraph_core::root_guard::sensitive_refusal(start).is_none());
        self
    }

    /// This handler, for a session a proxy attached to the daemon. The
    /// daemon runs in the folder of whichever process started it, which need
    /// not be the session's, so a relative `projectPath` is read against the
    /// folder the session started in ([`Self::started_in`]); in a session
    /// that gave none, it is used only when it names an index root.
    pub(crate) fn proxied(mut self) -> Self {
        self.relative_paths = RelativePaths::SessionStart;
        self
    }

    /// This handler, for a streamable-HTTP session: the server's folder is
    /// not its clients', so a relative `projectPath` is used only when it
    /// names an index root.
    fn over_http(mut self) -> Self {
        self.relative_paths = RelativePaths::ServerFolder;
        self
    }

    /// This handler, for a server started with `--path` `folder`, as given
    /// and made absolute: a `projectPath` is answered only when it names the
    /// project the session answers for, and a relative one is read against
    /// [`Pin::relative_base`] ([`crate::roots::pin_refusal`]). `None` changes
    /// nothing. It does not matter whether [`Self::proxied`] or
    /// [`Self::over_http`] came before or after.
    #[must_use]
    pub fn pinned_by_path(self, folder: Option<PathBuf>) -> Self {
        self.with_pin(folder.map(Pin::new))
    }

    /// [`Self::pinned_by_path`] with the pin made already.
    pub(crate) fn with_pin(mut self, pin: Option<Pin>) -> Self {
        if pin.is_some()
            && let Some(discovery) = &self.root_discovery
        {
            discovery
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pin();
        }
        self.pin = pin;
        self
    }

    /// What a relative `projectPath` of this session is read against, while
    /// its default project is `default_project`.
    fn relative_base<'a>(
        &'a self,
        default_project: Option<&'a Path>,
    ) -> crate::roots::RelativeBase<'a> {
        use crate::roots::RelativeBase;
        if let Some(pin) = &self.pin {
            return RelativeBase::SessionStart(pin.relative_base(pin_anchor(default_project)));
        }
        match (self.relative_paths, self.start_path.as_deref()) {
            (RelativePaths::WorkingDirectory, _) => {
                RelativeBase::WorkingDirectory(self.cwd.as_deref())
            }
            (RelativePaths::SessionStart, Some(start)) => RelativeBase::SessionStart(start),
            (RelativePaths::SessionStart, None) | (RelativePaths::ServerFolder, _) => {
                RelativeBase::ServerFolder(self.cwd.as_deref())
            }
        }
    }

    /// What a not-indexed answer to `raw_project` notes besides
    /// `auto_init_note`: a relative path in a session that uses one only when
    /// it names an index root says so.
    fn not_indexed_note(
        &self,
        raw_project: Option<&str>,
        default_project: Option<&Path>,
        auto_init_note: Option<&str>,
    ) -> Option<String> {
        let index_root_only = raw_project.is_some_and(|raw| !Path::new(raw).is_absolute())
            && matches!(
                self.relative_base(default_project),
                crate::roots::RelativeBase::ServerFolder(_)
            );
        let relative = crate::roots::RELATIVE_AS_INDEX_ROOT_ONLY;
        match (index_root_only, auto_init_note) {
            (false, note) => note.map(str::to_owned),
            (true, None) => Some(relative.to_owned()),
            (true, Some(note)) => Some(format!("{relative} {note}")),
        }
    }

    /// Streamable-HTTP constructor: the project is PINNED via
    /// `--path` and roots adoption is OFF (`no_roots`), mirroring
    /// [`crate::McpServer::http`]. Identical state to [`Self::new`] with the
    /// default project set; named separately to make the no_roots/pinned intent
    /// explicit at the HTTP serve site.
    pub fn http(project: PathBuf) -> Self {
        Self::new(Some(project)).over_http()
    }

    pub fn http_with_project_services(
        project: PathBuf,
        project_services: Option<ProjectServiceBroker>,
    ) -> Self {
        Self::new_with_project_services(Some(project), project_services).over_http()
    }

    /// Non-pinned stdio constructor: `no_roots = false`, so
    /// `on_initialized` requests the client's roots and adopts an indexed one
    /// when the current default is displaceable (`roots::` adoption rules). This
    /// is the bare-`serve --mcp` / Zed-local case where `default_project` is a
    /// cwd-derived, possibly unindexed dir.
    pub fn serve_with_roots(default_project: Option<PathBuf>, cwd: Option<PathBuf>) -> Self {
        Self::stdio(default_project, cwd, false, None)
    }

    pub fn serve_with_roots_and_project_services(
        default_project: Option<PathBuf>,
        cwd: Option<PathBuf>,
        project_services: Option<ProjectServiceBroker>,
    ) -> Self {
        Self::stdio(default_project, cwd, false, project_services)
    }

    /// [`Self::serve_with_roots_and_project_services`] for a stdio session
    /// that builds an index for the folder it started in when
    /// `auto_init.policy` turns that on ([`crate::auto_init`]). Only the stdio
    /// front end makes one: the daemon's sessions, HTTP and the hand-rolled
    /// server never build an index.
    pub fn serve_with_roots_and_auto_init(
        default_project: Option<PathBuf>,
        cwd: Option<PathBuf>,
        project_services: Option<ProjectServiceBroker>,
        auto_init: AutoInit,
    ) -> Self {
        Self::serve_with_auto_init_under(
            default_project,
            cwd,
            project_services,
            auto_init,
            tool_timeout(),
        )
    }

    /// [`Self::serve_with_roots_and_auto_init`] whose automatic
    /// initialization counts on the tool timeout `tool_timeout` instead of
    /// the one [`TOOL_TIMEOUT_ENV`] sets, so a test can shorten it.
    pub(crate) fn serve_with_auto_init_under(
        default_project: Option<PathBuf>,
        cwd: Option<PathBuf>,
        project_services: Option<ProjectServiceBroker>,
        auto_init: AutoInit,
        tool_timeout: Option<Duration>,
    ) -> Self {
        let mut handler = Self::stdio(default_project, cwd, false, project_services);
        if let Some(policy) = auto_init.policy {
            if !db_exists_for(&policy.launch_root) {
                eprintln!(
                    "[CodeGraph MCP] Automatic initialization is on (CODEGRAPH_MCP_AUTO_INIT=1): a tool call that finds no index may build one for {}.",
                    shown(&policy.launch_root)
                );
            }
            handler.auto_init = Some(AutoInitSession::new(
                policy,
                auto_init.initializer,
                tool_timeout,
            ));
        }
        handler
    }

    /// This session's automatic initialization, so a test can change what it
    /// asks the system.
    #[cfg(all(test, unix))]
    pub(crate) fn auto_init_session_mut(&mut self) -> Option<&mut Arc<AutoInitSession>> {
        self.auto_init.as_mut()
    }

    /// Hold each tool call, once it resolved its project, until the roots
    /// exchange ended, opening `gate` first: a client that answers
    /// `roots/list` only once `gate` opens then has its indexed root adopted
    /// at that point of the call, the moment a session's own exchange may
    /// end at.
    #[cfg(test)]
    pub(crate) fn hold_calls_after_resolution(&mut self, gate: Arc<tokio::sync::Notify>) {
        self.resolution_gate = Some(gate);
    }

    /// The hold [`Self::hold_calls_after_resolution`] set, if any; it ends
    /// after 30 s whatever the exchange does, so a test fails instead of
    /// hanging.
    #[cfg(test)]
    async fn hold_after_resolution(&self) {
        let Some(gate) = &self.resolution_gate else {
            return;
        };
        gate.notify_one();
        let mut exchange = self.roots_exchange.subscribe();
        let _ = tokio::time::timeout(
            Duration::from_secs(30),
            exchange.wait_for(|exchange| *exchange != RootsExchange::Pending),
        )
        .await;
    }

    /// Test-only constructor with an explicit cwd (mirrors
    /// [`crate::McpServer::new_with_cwd`]) so the resolution candidates are
    /// exercised deterministically.
    #[doc(hidden)]
    pub fn new_with_cwd(default_project: Option<PathBuf>, cwd: Option<PathBuf>) -> Self {
        Self::stdio(default_project, cwd, true, None)
    }

    /// The handler a hand-rolled [`crate::McpServer`] hands an inline-lifecycle
    /// session to ([`crate::McpServer::serve_inline`]), carrying the state that
    /// server already resolved, so root discovery does not run a second time.
    pub(crate) fn from_hand_rolled(
        default_project: Option<PathBuf>,
        cwd: Option<PathBuf>,
        no_roots: bool,
        discovery: ServerRootDiscovery,
        project_services: Option<ProjectServiceBroker>,
    ) -> Self {
        Self {
            default_project: Arc::new(Mutex::new(default_project)),
            cwd,
            no_roots,
            root_discovery: Some(Arc::new(Mutex::new(discovery))),
            project_services,
            auto_init: None,
            own_index: None,
            boundaries: Arc::default(),
            start_path: None,
            relative_paths: RelativePaths::WorkingDirectory,
            pin: None,
            roots_exchange: watch::Sender::new(RootsExchange::Pending),
            #[cfg(test)]
            resolution_gate: None,
        }
    }

    fn stdio(
        default_project: Option<PathBuf>,
        cwd: Option<PathBuf>,
        no_roots: bool,
        project_services: Option<ProjectServiceBroker>,
    ) -> Self {
        let search_from = default_project.clone().or_else(|| cwd.clone());
        let mut discovery = ServerRootDiscovery::new(search_from);
        let mut resolved_default = default_project;
        if let Some(resolution) = discovery.startup_resolution() {
            if let Some(root) = resolution.root {
                if resolution.via_subproject_scan {
                    let relative = root
                        .strip_prefix(&resolution.search_from)
                        .unwrap_or(&root)
                        .display();
                    eprintln!(
                        "[CodeGraph MCP] No index at or above {}; adopted the single indexed sub-project {relative} as the default project.",
                        resolution.search_from.display()
                    );
                }
                resolved_default = Some(root);
            } else if let Some(refused) = &resolution.refusal {
                // A folder CodeGraph never opens: the session has no default
                // project, and a tool call without `projectPath` says why.
                if let Some(notice) = discovery.refusal_notice(refused) {
                    eprintln!("{notice}");
                }
                resolved_default = None;
            } else {
                eprintln!(
                    "[CodeGraph MCP] No index at or above {}: no default project, live sync disabled.",
                    resolution.search_from.display()
                );
                if !resolution.candidates.is_empty() {
                    eprintln!(
                        "{}",
                        subproject_candidates_notice(
                            &resolution.search_from,
                            &resolution.candidates,
                            false,
                        )
                    );
                }
            }
        }
        Self {
            default_project: Arc::new(Mutex::new(resolved_default)),
            cwd,
            no_roots,
            root_discovery: Some(Arc::new(Mutex::new(discovery))),
            project_services,
            auto_init: None,
            own_index: None,
            boundaries: Arc::default(),
            start_path: None,
            relative_paths: RelativePaths::WorkingDirectory,
            pin: None,
            roots_exchange: watch::Sender::new(RootsExchange::Pending),
            #[cfg(test)]
            resolution_gate: None,
        }
    }

    fn default_project_snapshot(&self) -> Option<PathBuf> {
        self.default_project
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Whether the default project has an on-disk index — selects the
    /// `tools/list` schema variant (`has_default_codegraph`, server.rs:249).
    fn has_default_codegraph(&self) -> bool {
        has_indexed_default(self.default_project_snapshot().as_deref())
    }

    fn retry_default_project(&self) {
        if self.has_default_codegraph() {
            return;
        }
        let Some(discovery) = &self.root_discovery else {
            return;
        };
        let mut discovery = discovery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(resolution) = discovery.retry_resolution() else {
            return;
        };
        if let Some(notice) = discovery.scan_notice(&resolution) {
            eprintln!("{notice}");
        }
        drop(discovery);
        let Some(root) = resolution.root else {
            return;
        };
        let mut default = self
            .default_project
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if has_indexed_default(default.as_deref()) {
            return;
        }
        let relative = root
            .strip_prefix(&resolution.search_from)
            .unwrap_or(&root)
            .display();
        eprintln!(
            "[CodeGraph MCP] Adopted newly indexed project {relative} from {} as the default project.",
            resolution.search_from.display()
        );
        *default = Some(root);
    }

    fn discovery_snapshot(&self) -> (Option<PathBuf>, Vec<PathBuf>, bool) {
        let Some(discovery) = &self.root_discovery else {
            return (None, Vec::new(), false);
        };
        let discovery = discovery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            discovery.search_from().map(Path::to_path_buf),
            discovery.known_candidates().to_vec(),
            discovery.scan_truncated(),
        )
    }

    /// Resolve a caller's `projectPath` through the shared
    /// [`crate::roots::resolve_project_arg`], so both front-ends agree on
    /// candidate order AND on the invalid-config vs absent-index distinction: an
    /// unsafe configured root fails closed with the real diagnostic instead of a
    /// generic miss (the Failure-B fix).
    #[cfg(test)]
    fn resolve_project_arg(&self, raw: Option<&str>) -> crate::roots::ProjectArg {
        self.resolve_project_arg_against(raw, self.default_project_snapshot().as_deref())
    }

    /// [`Self::resolve_project_arg`] against `default_project`, a snapshot
    /// of the default project the caller took.
    fn resolve_project_arg_against(
        &self,
        raw: Option<&str>,
        default_project: Option<&Path>,
    ) -> crate::roots::ProjectArg {
        let default_refusal = self.root_discovery.as_ref().and_then(|discovery| {
            discovery
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .default_refusal()
                .cloned()
        });
        crate::roots::resolve_project_arg_from(
            raw,
            self.relative_base(default_project),
            default_project,
            default_refusal.as_ref(),
        )
    }

    /// Whether the server was started with `--path`.
    fn pinned(&self) -> bool {
        self.pin.is_some()
    }

    /// The refusal a session pinned by `--path` gives a call whose
    /// `projectPath`, `raw`, did not name what it answers for
    /// ([`Pin::scope`]): before resolution, by the lexical check
    /// ([`pin_refusal`]); after it, when `resolved_root`, the index that
    /// would answer, is not the project the session answers for
    /// ([`pin_admits`]), or the session has none. `None` in a session without
    /// a pin, for a call without `projectPath`, and for a call that may go on.
    fn pin_refusal_for(
        &self,
        raw: Option<&str>,
        default_project: Option<&Path>,
        resolved_root: Option<&Path>,
    ) -> Option<ToolResult> {
        let (Some(pin), Some(raw)) = (&self.pin, raw) else {
            return None;
        };
        let scope = pin.scope(default_project, !self.discovery_snapshot().1.is_empty());
        let refusal = match resolved_root {
            None => pin_refusal(pin, scope, raw),
            Some(root) => match scope {
                PinScope::Project(anchor) if pin_admits(anchor, root) => None,
                _ => Some(pin_refusal_message(pin, scope, raw)),
            },
        };
        refusal.map(ToolResult::error)
    }

    /// Adopt an indexed client workspace root when the current default is
    /// displaceable — the Phase-B behavior. Feeds a `ListRootsResult` (already
    /// serialized to the `{"roots":[…]}` shape) through the SAME `roots::`
    /// rules the hand-rolled server uses (`should_request_roots` gate +
    /// `adopt_from_roots_result`), mutating `default_project` in place. Returns
    /// the adopted root (for the debug trace), or `None` when nothing adopts.
    fn adopt_client_roots(&self, roots_result: &Value) -> Option<PathBuf> {
        let mut guard = self
            .default_project
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let old_default = guard.clone();
        let mut roots = WorkspaceRoots::new();
        let adopted =
            roots.adopt_from_roots_result(&mut guard, self.cwd.as_deref(), Some(roots_result));
        if let Some(refused) = roots.take_refused()
            && let Some(discovery) = &self.root_discovery
            && let Some(notice) = discovery
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .refuse_client_root(refused)
        {
            eprintln!("{notice}");
        }
        if let Some(adopted) = &adopted {
            if let Some(discovery) = &self.root_discovery {
                discovery
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clear_candidates();
            }
            let was = old_default
                .as_deref()
                .map_or_else(|| "none".to_string(), |p| p.display().to_string());
            tracing::debug!(
                adopted = %adopted.display(),
                was = %was,
                "roots: adopted workspace root"
            );
        }
        adopted
    }

    /// Ask a client that declared roots for them and adopt an indexed one
    /// (the Phase-B behavior), and say where the exchange ended.
    async fn exchange_roots(&self, context: NotificationContext<RoleServer>) -> RootsExchange {
        // HTTP / pinned (`no_roots`) mode NEVER requests roots — leave the pin
        // as-is. Only the non-pinned stdio path adopts.
        if self.no_roots {
            return RootsExchange::NotAsked;
        }

        // The client's declared capabilities live in the negotiated peer info
        // (`context.peer.peer_info()`). Gate on `should_request_roots`, reusing
        // the SAME rule the hand-rolled server uses (adoptable default + the
        // client declaring `capabilities.roots`).
        let Some(peer_info) = context.peer.peer_info() else {
            return RootsExchange::NotAsked;
        };
        let capabilities = serde_json::to_value(&peer_info.capabilities).unwrap_or(Value::Null);
        let init_params = json!({ "capabilities": capabilities });
        let default_project = self.default_project_snapshot();
        if !WorkspaceRoots::new().should_request_roots(
            default_project.as_ref(),
            self.cwd.as_deref(),
            Some(&init_params),
        ) {
            return RootsExchange::NotAsked;
        }

        // `Peer::list_roots` is `#[deprecated]` (SEP-2577); it is still THE
        // mechanism in rmcp 3.5.0 for a server to ask the client for its roots and
        // still has no non-deprecated replacement, so the deprecation is allowed
        // at this one call site.
        #[allow(deprecated)]
        let roots = match context.peer.list_roots().await {
            Ok(result) => result,
            Err(_) => return RootsExchange::Failed,
        };
        let roots_value = serde_json::to_value(&roots).unwrap_or(Value::Null);
        let adopted = self.adopt_client_roots(&roots_value);
        RootsExchange::Answered {
            roots: reported_root_paths(&roots_value),
            reported: roots_value
                .get("roots")
                .and_then(Value::as_array)
                .map_or(0, Vec::len),
            adopted,
        }
    }

    /// The roots exchange as a call that may build an index, begun at
    /// `asked`, finds it. A client that declared roots in its handshake is
    /// waited for, until [`AutoInitSession::roots_deadline`]; a call without
    /// a handshake (a stateless request) has no exchange to wait for. The
    /// path is the client's indexed root, when the session adopted it.
    async fn roots_for_auto_init(
        &self,
        session: &AutoInitSession,
        context: &RequestContext<RoleServer>,
        asked: std::time::Instant,
    ) -> (RootsSeen, Option<PathBuf>) {
        let declared = context.peer.peer_info().is_some_and(|info| {
            serde_json::to_value(&info.capabilities)
                .ok()
                .is_some_and(|capabilities| capabilities.get("roots").is_some())
        });
        if !declared {
            return (RootsSeen::Settled, None);
        }
        let mut exchange = self.roots_exchange.subscribe();
        let (deadline, out_of_time) = session.roots_deadline(asked);
        let settled = tokio::time::timeout_at(
            tokio::time::Instant::from_std(deadline),
            exchange.wait_for(|exchange| *exchange != RootsExchange::Pending),
        )
        .await;
        let exchange = match settled {
            Ok(Ok(exchange)) => exchange.clone(),
            Ok(Err(_)) | Err(_) => RootsExchange::Pending,
        };
        match exchange {
            RootsExchange::Pending if out_of_time => (RootsSeen::OutOfTime, None),
            RootsExchange::Pending => (RootsSeen::Unanswered, None),
            RootsExchange::NotAsked => (RootsSeen::Settled, None),
            RootsExchange::Answered {
                roots,
                reported,
                adopted,
            } => (RootsSeen::Reported { roots, reported }, adopted),
            RootsExchange::Failed => (RootsSeen::Failed, None),
        }
    }
}

impl CodeGraphHandler {
    /// What automatic initialization makes of a call that found no index:
    /// check on a blocking thread that the call is about the launch folder,
    /// only then wait for the roots exchange, decide on a blocking thread
    /// (the checks read the disk and may wait 100 ms for the index lock), and
    /// when the call started a build, wait for it as long as the policy and
    /// the tool timeout allow. `default_project` is the default project the
    /// call was resolved against.
    async fn auto_init_call(
        &self,
        session: &Arc<AutoInitSession>,
        raw_project: Option<&str>,
        default_project: Option<&Path>,
        context: &RequestContext<RoleServer>,
    ) -> AutoInitCall {
        let asked = std::time::Instant::now();
        // Without `projectPath`, the default project the call was resolved
        // against, not the one now: the roots exchange may have adopted the
        // client's root since. Else the first `resolve_project_arg`
        // candidate, read as resolution reads it: the path itself when it is
        // absolute, else joined to the session's folder, `.` and `..`
        // folded.
        let target = match raw_project.map(Path::new) {
            None => default_project.map(Path::to_path_buf),
            Some(raw) => {
                crate::roots::named_candidate(raw, self.relative_base(default_project).folder())
            }
        };
        // A call that cannot start a build whatever the client's roots are
        // does not wait for them.
        let checking = Arc::clone(session);
        let checked = target.clone();
        match tokio::task::spawn_blocking(move || checking.launch_refusal(checked.as_deref())).await
        {
            Ok(None) => {}
            Ok(Some(note)) => return AutoInitCall::Note(note),
            Err(error) => {
                return AutoInitCall::Note(did_not_run(&format!(
                    "its checks failed: {}",
                    shown_text(&error)
                )));
            }
        }
        let (roots, adopted) = self.roots_for_auto_init(session, context, asked).await;
        if let Some(adopted) = adopted {
            // A call without `projectPath` is answered from the adopted root.
            // One about the launch folder still finds no index there, and
            // hears why none was built.
            return AutoInitCall::Resolve(Some(did_not_run(&format!(
                "this session adopted the indexed workspace root the client reported, {}, so it builds no index for {}",
                shown(&adopted),
                shown(&session.policy().launch_root)
            ))));
        }
        // A call without `projectPath` ran the retry already; this one runs
        // it so the search for indexed sub-projects below the root ran.
        if raw_project.is_some() {
            self.retry_default_project();
        }
        let (search_from, candidates, _) = self.discovery_snapshot();
        let indexed_default = self
            .has_default_codegraph()
            .then(|| self.default_project_snapshot())
            .flatten();
        let facts = CallFacts {
            target,
            explicit: raw_project.is_some(),
            roots,
            indexed_default,
            search_from,
            candidates,
        };
        let deciding = Arc::clone(session);
        let admission = match tokio::task::spawn_blocking(move || deciding.admit(&facts)).await {
            Ok(admission) => admission,
            Err(error) => {
                return AutoInitCall::Note(did_not_run(&format!(
                    "its checks failed: {}",
                    shown_text(&error)
                )));
            }
        };
        let (project, started, mut finished) = match admission {
            Admission::Unchanged => return AutoInitCall::Unchanged,
            Admission::Note(note) => return AutoInitCall::Note(note),
            Admission::Answer(answer) => return AutoInitCall::Answer(answer),
            Admission::Resolve => return AutoInitCall::Resolve(None),
            Admission::Started {
                project,
                started,
                finished,
            } => (project, started, finished),
        };
        // The build is not waited for past the tool timeout less one second,
        // counting what the call spent before.
        let mut wait = session.policy().wait;
        if let Some(budget) = session.call_budget() {
            wait = wait.min(budget.saturating_sub(asked.elapsed()));
        }
        let outcome = match tokio::time::timeout(wait, finished.wait_for(Option::is_some)).await {
            Ok(Ok(outcome)) => outcome.clone(),
            Ok(Err(_)) | Err(_) => None,
        };
        match outcome {
            Some(Finished::Built) => AutoInitCall::Resolve(None),
            Some(Finished::Busy) => AutoInitCall::Answer(stepped_aside_message(&project)),
            Some(Finished::Failed(detail)) => AutoInitCall::Note(failed_note(&project, &detail)),
            None => AutoInitCall::Answer(building_message(&project, started)),
        }
    }
}

/// A tool answer in the convention of the not-indexed one: a normal result
/// for a call without `projectPath`, an error for a call that named one.
fn answer_for(explicit_project: bool, text: String) -> ToolResult {
    if explicit_project {
        ToolResult::error(text)
    } else {
        ToolResult::text(text)
    }
}

/// The not-indexed answer to a call whose `projectPath` is `raw_project`,
/// from what the sub-project search found (`discovery`, as
/// `discovery_snapshot` returns it), with `note` about automatic
/// initialization before its consent sentence.
fn not_indexed_answer(
    raw_project: Option<&str>,
    discovery: &(Option<PathBuf>, Vec<PathBuf>, bool),
    note: Option<&str>,
    pin: Option<&Pin>,
) -> ToolResult {
    let (search_from, candidates, truncated) = discovery;
    let message = not_indexed_message_noting(
        raw_project,
        search_from.as_deref(),
        candidates,
        *truncated,
        note,
        pin,
    );
    answer_for(raw_project.is_some(), message)
}

/// Convert the raw schema JSON array into a `Vec<rmcp::model::Tool>`, feeding
/// each tool's `inputSchema` in verbatim (NO schemars derive — the `macros`
/// feature is intentionally off).
fn tools_from_schema(tools_json: Value) -> Vec<Tool> {
    let Value::Array(arr) = tools_json else {
        return Vec::new();
    };
    arr.into_iter()
        .filter_map(|mut tool| {
            let obj = tool.as_object_mut()?;
            let name = obj.get("name").and_then(Value::as_str)?.to_string();
            let description = obj
                .get("description")
                .and_then(Value::as_str)
                .map(|s| s.to_string());
            let input_schema = match obj.remove("inputSchema") {
                Some(Value::Object(map)) => map,
                _ => JsonObject::new(),
            };
            let mut built = Tool::new(
                name,
                description.unwrap_or_default(),
                Arc::new(input_schema),
            );
            if let Some(Value::Object(annotations)) = obj.remove("annotations") {
                built = built.annotate(
                    serde_json::from_value(Value::Object(annotations)).unwrap_or_default(),
                );
            }
            if let Some(Value::Object(meta)) = obj.remove("_meta") {
                built.meta = Some(MetaObject(meta));
            }
            Some(built)
        })
        .collect()
}

/// The `tools/call` result of an `isError` answer with `text` to a call of
/// `tool_name`, as a session serializes it in the `initialize` lifecycle:
/// `Error: ` before `text` ([`ToolResult::error`]), held to the answer cap of
/// this process ([`crate::mcp_env::output_cap`]) as a session's own answers
/// are ([`cap_answer`]). The daemon proxy answers a call it refuses with it,
/// so its answer is the one the daemon would give, cut at the limit the
/// proxy's own environment sets.
pub fn tool_error_call_result(tool_name: &str, text: &str) -> Value {
    let options = AnswerOptions::mcp(crate::mcp_env::output_cap());
    let result = cap_answer(ToolResult::error(text), tool_name, &options);
    serde_json::to_value(tool_result_to_call_result(&result)).unwrap_or(Value::Null)
}

/// Map an owned engine [`ToolResult`] to an rmcp [`CallToolResult`], preserving
/// the text content and the `isError` flag (parity with the hand-rolled path).
fn tool_result_to_call_result(result: &ToolResult) -> CallToolResult {
    let content: Vec<ContentBlock> = result
        .content
        .iter()
        .map(|c| ContentBlock::text(c.text.clone()))
        .collect();
    if result.is_error == Some(true) {
        CallToolResult::error(content)
    } else {
        CallToolResult::success(content)
    }
}

/// [`execute_owned_from`] for a call with no origin to check.
#[cfg(test)]
fn execute_owned(
    project_path: &Path,
    tool_name: &str,
    args: &Value,
    own_index: Option<&Path>,
) -> ToolResult {
    execute_owned_from(
        project_path,
        tool_name,
        args,
        own_index,
        None,
        &AnswerOptions::mcp(crate::engine::DEFAULT_MCP_ANSWER_BYTES),
    )
}

/// Open a request-scoped engine + execute + render inside a `spawn_blocking`
/// closure. The engine (and therefore SQLite handle + shared lease) drops only
/// after the owned result has been fully produced. `own_index` is the project
/// a daemon session owns ([`CodeGraphHandler::folding_own_index`]), `None` in
/// every other session. Once the index is open, a call from `origin` that
/// walked up from a folder in a git repository of its own that the index
/// leaves out gets the not-indexed error instead
/// ([`CallOrigin::answer_instead`]). The engine answers as `options` says.
fn execute_owned_from(
    project_path: &Path,
    tool_name: &str,
    args: &Value,
    own_index: Option<&Path>,
    origin: Option<&CallOrigin>,
    options: &AnswerOptions,
) -> ToolResult {
    #[cfg(feature = "test-hooks")]
    if tool_name == PANIC_TOOL {
        panic!("simulated tool handler panic (Q5-unwind test)");
    }

    #[cfg(feature = "test-hooks")]
    if tool_name == SLEEP_TOOL {
        let secs = args.get("seconds").and_then(Value::as_u64).unwrap_or(30);
        std::thread::sleep(Duration::from_secs(secs));
        return ToolResult::text(format!("slept {secs}s"));
    }

    let mut engine = match open_engine(project_path, own_index) {
        Ok(engine) => engine,
        Err(e) => {
            return ToolResult::error(crate::roots::open_failure_message(project_path, &e));
        }
    };
    engine.answering(*options);
    if let Some(origin) = origin {
        if let Some(answer) = origin.answer_instead(&engine, project_path) {
            return answer;
        }
        let mismatch = origin.worktree_mismatch(&engine, project_path);
        engine.noting_worktree(mismatch);
    }
    engine.execute(tool_name, args)
}

/// Whether `refusal`, a failed engine open of `project_path`, is one a daemon
/// session answers by folding sidecars back: the read gate refused a `Current`
/// index for a `-wal`/`-shm` sidecar, and `project_path` is the project the
/// daemon owns (`own_index`), compared by project identity. Any other refusal,
/// and any other project, one an explicit `projectPath` names included, is
/// answered as it is.
fn folds_own_sidecars(
    refusal: &anyhow::Error,
    project_path: &Path,
    own_index: Option<&Path>,
) -> bool {
    matches!(
        refusal.downcast_ref::<codegraph_store::StoreError>(),
        Some(codegraph_store::StoreError::CurrentWithDatabaseSidecar { .. })
    ) && own_index.is_some_and(|own| same_directory(own, project_path))
}

/// [`CodeGraphEngine::open`] of `project_path`, in a session whose daemon
/// owns `own_index`.
///
/// When the read gate refuses the daemon's own project for a `-wal`/`-shm`
/// sidecar ([`folds_own_sidecars`]), the stale-sidecar recovery runs once
/// (`codegraph_store::Store::recover_sidecars_for_refused_read`). Its waits,
/// for the exclusive index lease and for SQLite's locks, end
/// [`codegraph_store::STALE_SIDECAR_RECOVERY_WAIT`] after it starts; the
/// work it does once it holds them, reading the database again and folding
/// the log, is not bounded by that. It folds the log back only under the
/// exclusive index lease, which no other request, sync or writer of the
/// project holds meanwhile, and on a connection that proves no other SQLite
/// connection in any process has the database open; SQLite removes the
/// sidecars itself as that connection closes. The CLI's live-owner check is
/// skipped: the running daemon is that owner. When the recovery folded them,
/// or found them gone because another request's recovery folded them first
/// ([`answer_after_recovery`]), the project is opened again and the
/// unchanged read gate decides once more; otherwise the first refusal is the
/// answer, word for word. One recovery and one reopen per request at most.
fn open_engine(project_path: &Path, own_index: Option<&Path>) -> anyhow::Result<CodeGraphEngine> {
    let refusal = match CodeGraphEngine::open(project_path) {
        Ok(engine) => return Ok(engine),
        Err(refusal) => refusal,
    };
    if !folds_own_sidecars(&refusal, project_path, own_index) {
        return Err(refusal);
    }
    let Ok(paths) = CodeGraphEngine::index_paths(project_path) else {
        return Err(refusal);
    };
    let recovery = codegraph_store::Store::recover_sidecars_for_refused_read(
        &paths,
        std::time::Instant::now() + codegraph_store::STALE_SIDECAR_RECOVERY_WAIT,
        || false,
    );
    answer_after_recovery(project_path, refusal, recovery, || {
        CodeGraphEngine::open(project_path)
    })
}

/// What a read of `project_path` answers once the read gate refused it for a
/// sidecar (`refusal`) and the stale-sidecar recovery that followed reported
/// `recovery`: `reopen`, called once, when the recovery folded the sidecars
/// or found them gone, as when another request's recovery folded them
/// first; otherwise `refusal`, word for word.
fn answer_after_recovery<T>(
    project_path: &Path,
    refusal: anyhow::Error,
    recovery: Result<codegraph_store::SidecarRecovery, codegraph_store::StoreError>,
    reopen: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    match recovery {
        Ok(codegraph_store::SidecarRecovery::Folded) => {
            tracing::info!(
                project = %project_path.display(),
                "folded SQLite sidecars no connection held back into the index"
            );
            reopen()
        }
        Ok(codegraph_store::SidecarRecovery::NoSidecar) => {
            tracing::debug!(
                project = %project_path.display(),
                "the SQLite sidecars were already gone; opening the index again"
            );
            reopen()
        }
        Ok(codegraph_store::SidecarRecovery::Declined) => {
            tracing::debug!(
                project = %project_path.display(),
                "did not fold the SQLite sidecars back into the index; the read stays refused"
            );
            Err(refusal)
        }
        Err(error) => {
            tracing::warn!(
                %error,
                project = %project_path.display(),
                "could not fold SQLite sidecars back into the index; the read stays refused"
            );
            Err(refusal)
        }
    }
}

/// The `protocolVersion` [`CodeGraphHandler::get_info`] offers, which rmcp's
/// `initialize` negotiation falls back to when it cannot echo the request.
const FALLBACK_PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::V_2024_11_05;

/// The `protocolVersion` an `initialize` asking for `requested` negotiates with
/// [`CodeGraphHandler`], by the rule rmcp applies to it (the handler supports
/// every version rmcp knows): a known version that still has an `initialize`
/// handshake is echoed; 2026-07-28, which has none, an unknown version, or none
/// at all gets [`FALLBACK_PROTOCOL_VERSION`]. The daemon proxy answers a host's
/// `initialize` with this, so a proxied session negotiates what a direct one
/// does.
pub fn negotiated_initialize_version(requested: Option<&str>) -> String {
    ProtocolVersion::KNOWN_VERSIONS
        .iter()
        .find(|known| Some(known.as_str()) == requested && known.has_initialize())
        .unwrap_or(&FALLBACK_PROTOCOL_VERSION)
        .as_str()
        .to_string()
}

/// The `clientInfo.name` of the client a request comes from: the one a
/// 2026-07-28 request names in its `_meta`, or the one the session's
/// `initialize` gave ([`RequestContext::client_info`]).
fn client_name(context: &RequestContext<RoleServer>) -> Option<String> {
    context.client_info().map(|client| client.name)
}

/// Whether a JSON-RPC request names a protocol version in its `_meta`
/// (`io.modelcontextprotocol/protocolVersion`), as every request of the
/// 2026-07-28 lifecycle does. rmcp then serves it by the per-request lifecycle
/// rules (a 2026-07-28 result carries `resultType`), which only the handler
/// applies. Read the way rmcp reads it: a value that is not a version string
/// names none.
pub fn request_declares_protocol_version(request: &Value) -> bool {
    request
        .get("params")
        .and_then(|params| params.get("_meta"))
        .and_then(|meta| serde_json::from_value::<RequestMetaObject>(meta.clone()).ok())
        .is_some_and(|meta| meta.protocol_version().is_some())
}

impl CodeGraphHandler {
    /// The answer to a call of the known tool `tool_name` with `args`, which
    /// [`ServerHandler::call_tool`] then holds to the answer cap
    /// ([`cap_answer`]); `options` is how the engine answers, and an answer
    /// about the default project links into `viewer_base` too
    /// ([`about_default_project`]). An `Err` is the JSON-RPC error of a tool
    /// task that failed without panicking.
    async fn answer_tool_call(
        &self,
        tool_name: &str,
        args: Value,
        context: &RequestContext<RoleServer>,
        options: AnswerOptions,
        viewer_base: Option<&'static str>,
    ) -> Result<ToolResult, ErrorData> {
        let tool_name = tool_name.to_owned();
        let raw_project = args.get("projectPath").and_then(Value::as_str);
        // A pinned session's project is its default one, so a call naming a
        // `projectPath` looks for it as well.
        if raw_project.is_none() || self.pinned() {
            self.retry_default_project();
        }
        // The call is resolved, and checked by automatic initialization,
        // against one snapshot of the default project. The roots exchange
        // may adopt the client's indexed root between the two. Were the check
        // to read the default project again, a call that found the launch
        // folder unindexed would be checked as a call about that root, and
        // told that automatic initialization runs only for the launch folder.
        // Checked against the snapshot, it is a call about the launch folder:
        // automatic initialization waits for the roots, finds the adoption,
        // and the call is resolved again, to the adopted root.
        let default_project = self.default_project_snapshot();
        // A session pinned by `--path` refuses a `projectPath` outside its
        // project before anything is asked about the folder: no index is
        // probed or built, and no daemon started, for another project.
        if let Some(refusal) = self.pin_refusal_for(raw_project, default_project.as_deref(), None) {
            return Ok(refusal);
        }
        let mut resolved =
            self.resolve_project_arg_against(raw_project, default_project.as_deref());
        // The default project the call was resolved against last.
        let mut resolved_against = default_project.clone();
        #[cfg(test)]
        self.hold_after_resolution().await;
        // Only a call that found no index may build one, in a session the
        // stdio front end handed a policy; its wait counts against the tool
        // timeout below.
        let mut auto_init_note = None;
        let mut auto_init_spent = Duration::ZERO;
        if matches!(resolved, crate::roots::ProjectArg::NotIndexed)
            && let Some(session) = &self.auto_init
        {
            let asked = std::time::Instant::now();
            match self
                .auto_init_call(session, raw_project, default_project.as_deref(), context)
                .await
            {
                AutoInitCall::Unchanged => {}
                AutoInitCall::Note(note) => auto_init_note = Some(note),
                AutoInitCall::Answer(answer) => {
                    let result = answer_for(raw_project.is_some(), answer);
                    return Ok(result);
                }
                AutoInitCall::Resolve(note) => {
                    if raw_project.is_none() {
                        self.retry_default_project();
                    }
                    resolved_against = self.default_project_snapshot();
                    resolved =
                        self.resolve_project_arg_against(raw_project, resolved_against.as_deref());
                    auto_init_note = note;
                }
            }
            auto_init_spent = asked.elapsed();
        }
        let (project_path, walked_from) = match resolved {
            crate::roots::ProjectArg::Resolved(p) => (p, None),
            crate::roots::ProjectArg::Walked { root, start } => (root, Some(start)),
            crate::roots::ProjectArg::InvalidConfig(detail) => {
                return Ok(ToolResult::error(crate::roots::invalid_config_message(
                    &detail,
                )));
            }
            crate::roots::ProjectArg::NotIndexed => {
                let note = self.not_indexed_note(
                    raw_project,
                    resolved_against.as_deref(),
                    auto_init_note.as_deref(),
                );
                let result = not_indexed_answer(
                    raw_project,
                    &self.discovery_snapshot(),
                    note.as_deref(),
                    self.pin.as_ref(),
                );
                return Ok(result);
            }
            crate::roots::ProjectArg::Refused(refused) => {
                let result = ToolResult::error(refusal_message(&refused));
                return Ok(result);
            }
            crate::roots::ProjectArg::DefaultRefused(refused) => {
                let result = ToolResult::text(default_refused_message(&refused, self.pinned()));
                return Ok(result);
            }
        };
        // The index that would answer is checked too: a nested project with
        // an index of its own is another project.
        if let Some(refusal) = self.pin_refusal_for(
            raw_project,
            resolved_against.as_deref(),
            Some(&project_path),
        ) {
            return Ok(refusal);
        }
        // The viewer shows the default project, so only an answer about it
        // links there.
        let options = AnswerOptions {
            viewer_base: viewer_base.filter(|_| {
                about_default_project(raw_project, &project_path, resolved_against.as_deref())
            }),
            ..options
        };
        // Handler half of the debug split (paired with the `debug_log_requests`
        // middleware): logs the resolved tool + projectPath — values already in
        // hand here, so no request-body buffering is needed. Emitted at debug
        // level; the EnvFilter/RUST_LOG (and CODEGRAPH_DEBUG back-compat) gates
        // it. The result `isError` is logged after execution below.
        tracing::debug!(
            "{}",
            crate::roots::format_tool_debug_line(
                &tool_name,
                raw_project,
                Some(project_path.as_path()),
                self.cwd.as_deref(),
                self.default_project_snapshot().as_deref(),
            )
        );

        // open+execute+render entirely inside ONE spawn_blocking
        // closure returning an OWNED ToolResult; nothing borrows &self.
        //
        // Per-request timeout (Kiro 2h-hang fix): the JoinHandle is a Future, so
        // `tokio::time::timeout` bounds how long the CLIENT waits for it. CAVEAT:
        // an elapsed timeout does NOT kill the blocking OS thread — the closure
        // keeps running on the blocking pool until it finishes and its result is
        // dropped. That is intentional: we bound the client wait, not the CPU
        // work; interrupting sync SQLite mid-read is unsafe. The client is
        // unblocked fast with an isError result; the orphaned thread drains
        // on its own. `tool_timeout() == None` (env `0`) opts out entirely.
        let outcome_tool = tool_name.clone();
        let explicit_project = raw_project.is_some();
        let project_services = self.project_services.clone();
        let auto_init = self.auto_init.clone();
        let own_index = self.own_index.clone();
        let origin = CallOrigin {
            raw_project: raw_project.map(str::to_owned),
            walked_from,
            session_start: self.start_path.clone(),
            boundaries: Arc::clone(&self.boundaries),
        };
        // What a not-indexed answer lists, for a call about an index a failed
        // build of this session left.
        let discovery = auto_init.as_ref().map(|_| self.discovery_snapshot());
        let pin = self.pin.clone();
        let join_future = tokio::task::spawn_blocking(move || {
            if let Some(session) = &auto_init {
                // The index this session's build is writing is not read until
                // the build exits: the call says it is building.
                if let Some((project, started)) = session.running()
                    && same_directory(&project_path, &project)
                {
                    return answer_for(explicit_project, building_message(&project, started));
                }
                // Nor is a `building` index of the launch folder: opening it
                // would wait for the lock another process holds, or refuse
                // what a failed build of this session left without saying how
                // that build ended.
                match session.unfinished_index(&project_path) {
                    Some(Unfinished::Busy(project)) => {
                        return answer_for(explicit_project, busy_message(&project));
                    }
                    Some(Unfinished::Failed(note)) => {
                        let raw_project = args.get("projectPath").and_then(Value::as_str);
                        let discovery = discovery.unwrap_or_default();
                        return not_indexed_answer(
                            raw_project,
                            &discovery,
                            Some(&note),
                            pin.as_ref(),
                        );
                    }
                    None => {}
                }
                // The index this session built gets the live services an
                // explicit path gets, for every call that reaches it; failing
                // to start them only goes to stderr.
                if let Some(project) = session.built()
                    && same_directory(&project_path, &project)
                {
                    if let Some(project_services) = &project_services
                        && let Err(error) = project_services.ensure(&project_path)
                    {
                        session.report_services_failure(&project, &error);
                    }
                    return execute_owned_from(
                        &project_path,
                        &tool_name,
                        &args,
                        own_index.as_deref(),
                        Some(&origin),
                        &options,
                    );
                }
            }
            // Default-project reads keep the established startup lifecycle. An
            // explicit path is unambiguous and may lazily attach its EXISTING
            // index to a shared watcher owner. Keep the catch-up in this blocking
            // closure: first access waits for it, the tokio executor stays free,
            // and the existing per-tool timeout bounds the client's wait.
            if explicit_project
                && let Some(project_services) = &project_services
                && let Err(error) = project_services.ensure(&project_path)
            {
                return ToolResult::error(crate::roots::live_sync_failure_message(
                    &project_path,
                    &error,
                ));
            }
            execute_owned_from(
                &project_path,
                &tool_name,
                &args,
                own_index.as_deref(),
                Some(&origin),
                &options,
            )
        });

        let timed_out;
        let join = match tool_timeout() {
            Some(dur) => match tokio::time::timeout(
                dur.saturating_sub(auto_init_spent)
                    .max(Duration::from_secs(1)),
                join_future,
            )
            .await
            {
                Ok(join_result) => {
                    timed_out = false;
                    join_result
                }
                Err(_elapsed) => {
                    timed_out = true;
                    Ok(ToolResult::error(format!(
                        "tool call timed out after {}s (raise {TOOL_TIMEOUT_ENV} or narrow the query)",
                        dur.as_secs()
                    )))
                }
            },
            None => {
                timed_out = false;
                join_future.await
            }
        };

        // A panic inside the closure surfaces as a
        // JoinError; map it to an isError result so the process survives.
        let result = match join {
            Ok(result) => result,
            Err(join_err) if join_err.is_panic() => ToolResult::error("tool handler panicked"),
            Err(join_err) => {
                return Err(ErrorData::internal_error(
                    format!("tool task failed: {join_err}"),
                    None,
                ));
            }
        };
        // Handler-half outcome line: tool + isError, the per-call result the
        // HTTP middleware envelope cannot see. EnvFilter/RUST_LOG gates it.
        tracing::debug!(
            tool = %outcome_tool,
            is_error = result.is_error == Some(true),
            timed_out,
            "tool call complete"
        );
        Ok(result)
    }
}

impl ServerHandler for CodeGraphHandler {
    fn get_info(&self) -> ServerConfig {
        // capabilities = exactly {"tools":{}} (enable_tools, NO list_changed);
        // protocolVersion falls back to V_2024_11_05. rmcp echoes a known
        // version that has an `initialize` handshake (2024-11-05 … 2025-11-25)
        // verbatim; 2026-07-28 has none — it is served statelessly per request
        // — so an `initialize` asking for it gets this fallback too.
        // serverInfo{name,title,version=crate,icons} is the hand-rolled
        // server's and the daemon proxy's too; instructions reused verbatim.
        // `initialize` and `discover` swap in the instructions for the client.
        InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
            .with_protocol_version(FALLBACK_PROTOCOL_VERSION)
            .with_server_info(server_info())
            .with_instructions(server_instructions())
    }

    /// rmcp's default `initialize` (record the peer, then negotiate), with the
    /// instructions for the client the request names
    /// ([`instructions_for_client`]): an OpenCode client reads the tool names
    /// the way OpenCode lists them.
    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        context.peer.set_peer_info(request.clone());
        let mut result = self.negotiate_initialize(&request)?;
        result.instructions =
            Some(instructions_for_client(Some(request.client_info.name.as_str())).to_string());
        Ok(result)
    }

    /// rmcp's default `server/discover` (the supported versions plus
    /// [`ServerHandler::get_info`]), with the instructions for the client a
    /// 2026-07-28 request names in its `_meta`, as `initialize` gives them.
    async fn discover(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, ErrorData> {
        let mut info = self.get_info();
        info.instructions =
            Some(instructions_for_client(client_name(&context).as_deref()).to_string());
        Ok(DiscoverResult::from_server_info(
            self.supported_protocol_versions().into_owned(),
            info,
        ))
    }

    async fn on_initialized(&self, context: NotificationContext<RoleServer>) {
        let exchange = self.exchange_roots(context).await;
        // A call deciding whether to build an index waits for this.
        self.roots_exchange.send_replace(exchange);
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.retry_default_project();
        // A session pinned by `--path` answers no `projectPath` it would
        // otherwise need, so it never lists one as required.
        let defs = if self.pinned() || self.has_default_codegraph() {
            schemas::visible_tool_definitions()
        } else {
            schemas::visible_tool_definitions_requiring_project_path()
        };
        // An OpenCode client reads the descriptions naming the tools the way
        // OpenCode lists them; the handler a daemon shares between clients
        // is never changed, as `defs` is this answer's own copy.
        let defs = tools_for_client(defs, client_name(&context).as_deref());
        Ok(ListToolsResult::with_all_items(tools_from_schema(defs)))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let tool_name = request.name.to_string();

        // Unknown tool → JSON-RPC -32602 (keep our own lookup so rmcp's built-in
        // -32601 method-not-found never fires); `__panic__` is test-only-known.
        let known = schemas::is_known_tool(&tool_name)
            || (cfg!(feature = "test-hooks")
                && matches!(tool_name.as_str(), "__panic__" | "__sleep__"));
        if !known {
            return Err(ErrorData::invalid_params(
                format!("Unknown tool: {tool_name}"),
                None,
            ));
        }

        let args = request
            .arguments
            .map(Value::Object)
            .unwrap_or_else(|| json!({}));

        // Every answer leaves through here, held to this process's answer cap
        // with whatever was put in front of it. The node id mode and the
        // viewer address are read at every call, so a value either cannot
        // use is reported at the first one.
        let options = crate::mcp_env::answer_options();
        let viewer_base = crate::mcp_env::viewer_base();
        let result = self
            .answer_tool_call(&tool_name, args, &context, options, viewer_base)
            .await?;
        Ok(tool_result_to_call_result(&cap_answer(result, &tool_name, &options)).into())
    }

    /// rmcp reads a request it has no typed form for, which includes a
    /// `tools/call` whose params do not fit [`CallToolRequestParams`], as a
    /// [`CustomRequest`], and answers it with "method not found" by default.
    /// A `tools/call` whose `arguments` is not an object is a malformed call:
    /// it gets invalid params and runs no tool. One whose `arguments` is `""`
    /// is served as the same call without arguments. Every other request
    /// keeps rmcp's default answer.
    async fn on_custom_request(
        &self,
        request: CustomRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        match unread_tool_call(&request) {
            UnreadToolCall::NotAnObject => Err(ErrorData::invalid_params(
                crate::protocol::TOOL_ARGUMENTS_NOT_OBJECT,
                None,
            )),
            UnreadToolCall::WithoutArguments(params) => {
                // Through the dispatch a call rmcp read goes through, so the
                // answer is the one that call gets: the same result, shaped
                // for the peer's protocol version.
                let call = ClientRequest::CallToolRequest(CallToolRequest::new(params));
                let result = dispatch_request(self, call, context).await?;
                serde_json::to_value(result)
                    .map(CustomResult::new)
                    .map_err(|error| ErrorData::internal_error(error.to_string(), None))
            }
            UnreadToolCall::Other => Err(ErrorData::new(
                ErrorCode::METHOD_NOT_FOUND,
                request.method,
                None,
            )),
        }
    }
}

/// rmcp's dispatch of `request` to `handler`, as a boxed future of a named
/// type. That dispatch is what calls [`ServerHandler::on_custom_request`]; the
/// method can call it in turn only through a signature like this one, since
/// typing its future must not need the type of the dispatch's future.
fn dispatch_request<'a>(
    handler: &'a CodeGraphHandler,
    request: ClientRequest,
    context: RequestContext<RoleServer>,
) -> std::pin::Pin<Box<dyn Future<Output = Result<ServerResult, ErrorData>> + Send + 'a>> {
    Box::pin(rmcp::Service::<RoleServer>::handle_request(
        handler, request, context,
    ))
}

/// A [`CustomRequest`] read as a `tools/call` rmcp could not read.
#[derive(Debug, PartialEq)]
enum UnreadToolCall {
    /// It names a tool, but its `arguments` is not an object.
    NotAnObject,
    /// Its `arguments` is `""`; these are its params without it.
    WithoutArguments(CallToolRequestParams),
    /// Any other request.
    Other,
}

/// Classify `request`: a `tools/call` naming a tool is judged by its
/// `arguments` ([`crate::protocol::tool_call_arguments`]), in the order the
/// hand-rolled server checks a call (name, then arguments, then the tool).
fn unread_tool_call(request: &CustomRequest) -> UnreadToolCall {
    if request.method != "tools/call" {
        return UnreadToolCall::Other;
    }
    let Some(Value::Object(params)) = &request.params else {
        return UnreadToolCall::Other;
    };
    if !params.get("name").is_some_and(Value::is_string) {
        return UnreadToolCall::Other;
    }
    let arguments = params.get("arguments");
    if crate::protocol::tool_call_arguments(arguments).is_none() {
        return UnreadToolCall::NotAnObject;
    }
    if arguments.and_then(Value::as_str) != Some("") {
        return UnreadToolCall::Other;
    }
    let mut params = params.clone();
    params.remove("arguments");
    serde_json::from_value(Value::Object(params))
        .map_or(UnreadToolCall::Other, UnreadToolCall::WithoutArguments)
}

/// Serve `CodeGraphHandler` over stdio via rmcp, building a multi-thread tokio
/// runtime (the sync engine work runs on `spawn_blocking` pool threads). Blocks
/// until the client disconnects (EOF). This is the CLI `serve --mcp` direct
/// path (the sole stdio transport): the handler runs in roots-adoption mode
/// (`no_roots = false`), so `on_initialized` requests the client's roots and
/// adopts an indexed one when the cwd-derived default is displaceable — parity
/// with the hand-rolled `McpServer::new` direct serve.
pub fn serve_stdio_rmcp(project: Option<PathBuf>) -> anyhow::Result<()> {
    serve_stdio_rmcp_with_project_services(project, None)
}

/// [`serve_stdio_rmcp`] with `project_services` for per-call projects.
///
/// The session also ends when the host stops reading: the first write its
/// closed stdout rejects ([`crate::output_reader_gone`]) cancels the serve
/// loop, and the function returns `Ok` without waiting for the stdin read in
/// flight, which only the host can end. The caller then releases what the
/// session held (a direct session's writer slot) as after stdin EOF.
pub fn serve_stdio_rmcp_with_project_services(
    project: Option<PathBuf>,
    project_services: Option<ProjectServiceBroker>,
) -> anyhow::Result<()> {
    serve_stdio(project, project_services, None, None, None)
}

/// [`serve_stdio_rmcp_with_project_services`] for a session that builds an
/// index for the folder it started in when `auto_init.policy` turns that on
/// ([`crate::auto_init`]). `start` is the folder the session started in, which
/// `project` was resolved from ([`CodeGraphHandler::started_in`]). `pin` is
/// the `--path` the server was started with, as given and made absolute
/// ([`CodeGraphHandler::pinned_by_path`]).
pub fn serve_stdio_rmcp_with_auto_init(
    project: Option<PathBuf>,
    project_services: Option<ProjectServiceBroker>,
    auto_init: AutoInit,
    start: Option<PathBuf>,
    pin: Option<PathBuf>,
) -> anyhow::Result<()> {
    serve_stdio(project, project_services, Some(auto_init), start, pin)
}

fn serve_stdio(
    project: Option<PathBuf>,
    project_services: Option<ProjectServiceBroker>,
    auto_init: Option<AutoInit>,
    start: Option<PathBuf>,
    pin: Option<PathBuf>,
) -> anyhow::Result<()> {
    use rmcp::ServiceExt;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let host_stopped_reading = tokio_util::sync::CancellationToken::new();
    let reader_gone = host_stopped_reading.clone();
    let served = runtime.block_on(async move {
        let cwd = std::env::current_dir().ok();
        let handler = match auto_init {
            Some(auto_init) => CodeGraphHandler::serve_with_roots_and_auto_init(
                project,
                cwd,
                project_services,
                auto_init,
            ),
            None => CodeGraphHandler::serve_with_roots_and_project_services(
                project,
                cwd,
                project_services,
            ),
        }
        .started_in(start)
        .pinned_by_path(pin);
        let (stdin, stdout) = rmcp::transport::stdio();
        let stdout = BrokenPipeAwareWriter::new(stdout, reader_gone.clone());
        // A child token: the running service cancels its own token when it
        // drops, so only the writer can cancel `host_stopped_reading`.
        let running = handler
            .serve_with_ct((stdin, stdout), reader_gone.child_token())
            .await
            .map_err(|e| anyhow::anyhow!("rmcp stdio serve failed: {e}"))?;
        running
            .waiting()
            .await
            .map_err(|e| anyhow::anyhow!("rmcp stdio serve join failed: {e}"))?;
        Ok::<(), anyhow::Error>(())
    });
    if !host_stopped_reading.is_cancelled() {
        return served;
    }
    tracing::info!("the MCP host stopped reading this session's output; the session ends");
    // Tokio's stdin reads on a blocking-pool thread that cancellation cannot
    // interrupt. Dropping the runtime would wait for that read, i.e. for input
    // the host may never send; leave the thread to the process exit instead.
    runtime.shutdown_background();
    Ok(())
}

/// axum middleware logging one line per HTTP request at debug level: method,
/// path, `Host` header, response status, and elapsed time. Always attached to
/// the streamable-HTTP router (see [`serve_http`]); the debug event is a no-op
/// unless the EnvFilter/RUST_LOG (or CODEGRAPH_DEBUG back-compat) enables debug,
/// so it produces no output when debug is off.
///
/// It deliberately does NOT read the request body: an axum `Request` body is a
/// stream, so parsing `projectPath` / the tool name here would mean buffering
/// the whole body and reconstructing the `Request` — added fragility for data
/// the handler ([`CodeGraphHandler::call_tool`]) already has in hand and logs
/// itself. Middleware = HTTP envelope; handler = tool + project + outcome.
pub async fn debug_log_requests(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let host = req
        .headers()
        .get(axum::http::header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("-")
        .to_string();
    let started = std::time::Instant::now();
    let resp = next.run(req).await;
    tracing::debug!(
        %method,
        %path,
        %host,
        status = resp.status().as_u16(),
        elapsed_ms = started.elapsed().as_millis(),
        "http request"
    );
    resp
}

/// Serve `CodeGraphHandler` over streamable-HTTP via rmcp's
/// [`StreamableHttpService`] in `no_roots` mode. Builds a multi-thread tokio
/// runtime, binds an axum listener on `addr`, and blocks until the process is
/// signalled.
///
/// `default_project` selects the mode: `Some(project)` PINS the server to one
/// project (the Zed-remote / single-project path), so a call without
/// `projectPath` resolves that pinned default. `None` is the GLOBAL mode: no
/// pinned default, every tool call MUST carry its own `projectPath`, and one
/// server serves many projects (the HTTP analog of the Kiro/Qoder bare global
/// entry). HTTP can never adopt client roots, so both modes stay `no_roots`.
///
/// The service runs in stateless `json_response` mode: every POST to `/mcp`
/// returns a single `application/json` body (no SSE). That is sound here because
/// no_roots mode never emits a server-initiated message — so there is nothing to
/// stream — and it is the shape a plain MCP url client (e.g. Zed's `url` entry)
/// consumes directly. The listening address is logged to STDERR (never stdout,
/// which stays pure protocol).
///
/// # DNS-rebinding host guard
///
/// The host guard is **OPEN by default** — with no environment set, any `Host`
/// header is accepted, so the MCP Inspector (`Host: code-server:12025`), Zed,
/// and curl all connect out of the box. Strictness is **opt-in** via a single
/// env var [`ALLOWED_HOSTS_ENV`] (`CODEGRAPH_HTTP_ALLOWED_HOSTS`):
///
/// - unset / empty / whitespace  => allow ALL hosts (same as `*`);
/// - a comma list containing a `*` entry => allow ALL hosts;
/// - a comma list of concrete hosts (e.g. `localhost,code-server:12025`) =>
///   STRICT: rmcp's [`StreamableHttpServerConfig`] enforces an allowlist built
///   from the loopback defaults (`localhost`, `127.0.0.1`, `::1`) PLUS the
///   actual bind authority PLUS the listed hosts; every other `Host` => 403.
///
/// The strict allowlist reuses the actual bind `addr`, so a local client that
/// sends the exact `Host: <bind>:<port>` authority is accepted while arbitrary
/// hosts are rejected — DNS-rebinding protection when you ask for it.
///
/// Back-compat: the legacy [`ALLOW_ANY_HOST_ENV`] (`CODEGRAPH_HTTP_ALLOW_ANY_HOST`)
/// is still honored but now only matters as a lower-precedence signal — see
/// [`host_guard_from_env`]. With nothing set at all the guard is OPEN.
pub fn serve_http(
    default_project: Option<PathBuf>,
    addr: std::net::SocketAddr,
) -> anyhow::Result<()> {
    serve_http_with_project_services(default_project, addr, None, None)
}

/// [`serve_http`] with `project_services` for per-call projects. `pinned` is
/// the `--path` the server was started with, as given and made absolute:
/// every session is pinned by it ([`CodeGraphHandler::pinned_by_path`]).
pub fn serve_http_with_project_services(
    default_project: Option<PathBuf>,
    addr: std::net::SocketAddr,
    project_services: Option<ProjectServiceBroker>,
    pinned: Option<PathBuf>,
) -> anyhow::Result<()> {
    use rmcp::transport::streamable_http_server::StreamableHttpService;
    use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        // Every session is pinned to the default project, and each call refuses
        // a refused one: say so once here, and do not probe the folder.
        let refused_default = default_project
            .as_deref()
            .and_then(codegraph_core::root_guard::sensitive_refusal);
        if let Some(refused) = &refused_default {
            eprintln!(
                "{}",
                crate::roots::default_refusal_notice(refused, pinned.is_some())
            );
        }
        match &default_project {
            Some(project) if refused_default.is_some() => {
                tracing::info!(
                    %addr,
                    project = %project.display(),
                    "streamable-HTTP serving on http://{addr}/mcp"
                );
            }
            Some(project) => {
                let db = db_path_for(project);
                let db_display = db
                    .as_ref()
                    .map(|d| d.display().to_string())
                    .unwrap_or_else(|| "(invalid CODEGRAPH_DIR)".to_string());
                tracing::info!(
                    %addr,
                    project = %project.display(),
                    db = %db_display,
                    db_exists = db.as_ref().is_some_and(|d| d.is_file()),
                    "streamable-HTTP serving on http://{addr}/mcp"
                );
            }
            None => {
                tracing::info!(
                    %addr,
                    "streamable-HTTP serving (global, per-call projectPath) on http://{addr}/mcp"
                );
            }
        }

        let guard = host_guard_from_env();
        match &guard {
            HostGuard::AllowAny => tracing::info!(
                "host guard: OPEN (all hosts) — set {ALLOWED_HOSTS_ENV}=localhost,<host> to restrict"
            ),
            HostGuard::Strict(hosts) => tracing::info!(
                allowed = %hosts.join(", "),
                "host guard: strict"
            ),
        }

        let handler_default = default_project.clone();
        let handler_project_services = project_services.clone();
        let handler_pin = pinned.map(crate::roots::Pin::new);
        let service: StreamableHttpService<CodeGraphHandler, LocalSessionManager> =
            StreamableHttpService::new(
                move || {
                    Ok(CodeGraphHandler::new_with_project_services(
                        handler_default.clone(),
                        handler_project_services.clone(),
                    )
                    .over_http()
                    .with_pin(handler_pin.clone()))
                },
                Arc::new(LocalSessionManager::default()),
                build_http_config(addr, guard),
            );

        let router = axum::Router::new().nest_service("/mcp", service);
        // Two-part debug split, both emitted at debug level (EnvFilter/RUST_LOG,
        // plus CODEGRAPH_DEBUG back-compat, gates them): THIS middleware logs the
        // HTTP request/response envelope (method/path/Host/status/timing);
        // `call_tool` logs the resolved tool + projectPath + isError. The layer
        // is always attached; its event is a no-op unless debug is enabled, so
        // debug-off produces no HTTP-log output.
        let router = router.layer(axum::middleware::from_fn(debug_log_requests));
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .map_err(|e| anyhow::anyhow!("binding streamable-HTTP listener on {addr}: {e}"))?;
        axum::serve(listener, router)
            .await
            .map_err(|e| anyhow::anyhow!("streamable-HTTP serve failed: {e}"))?;
        Ok::<(), anyhow::Error>(())
    })
}

/// Legacy environment name for the host-guard escape hatch. Retained for
/// back-compat and now a lower-precedence signal behind [`ALLOWED_HOSTS_ENV`].
pub const ALLOW_ANY_HOST_ENV: &str = "CODEGRAPH_HTTP_ALLOW_ANY_HOST";

/// Environment name for the opt-in host allowlist. Unset/empty (or a value
/// containing a `*`) leaves the guard OPEN; a concrete comma list turns it strict.
pub const ALLOWED_HOSTS_ENV: &str = "CODEGRAPH_HTTP_ALLOWED_HOSTS";

/// Host-guard policy resolved from the environment.
///
/// `AllowAny` accepts any `Host`; `Strict` restricts to the loopback + bind
/// defaults plus the carried hosts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostGuard {
    AllowAny,
    Strict(Vec<String>),
}

/// Parse a raw [`ALLOWED_HOSTS_ENV`] value into a [`HostGuard`]. Kept pure (no
/// env access) so parsing is unit-tested without env-race flakiness.
///
/// - `None`, empty, or whitespace-only => [`HostGuard::AllowAny`];
/// - a comma list with ANY trimmed entry equal to `*` => [`HostGuard::AllowAny`];
/// - otherwise => [`HostGuard::Strict`] carrying the trimmed, non-empty entries.
pub fn parse_allowed_hosts(raw: Option<&str>) -> HostGuard {
    let Some(raw) = raw else {
        return HostGuard::AllowAny;
    };
    let entries: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_string)
        .collect();
    if entries.is_empty() || entries.iter().any(|entry| entry == "*") {
        return HostGuard::AllowAny;
    }
    HostGuard::Strict(entries)
}

/// Read the [`ALLOW_ANY_HOST_ENV`] escape hatch. `1`/`true`/`yes`/`on`
/// (case-insensitive) resolve to `true`; anything else (including unset) `false`.
pub fn http_allow_any_host_from_env() -> bool {
    matches!(
        std::env::var(ALLOW_ANY_HOST_ENV)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Resolve the effective [`HostGuard`] from the environment. Precedence:
/// [`ALLOWED_HOSTS_ENV`], when set and non-empty, wins via [`parse_allowed_hosts`].
/// Otherwise the guard is OPEN — which subsumes the legacy [`ALLOW_ANY_HOST_ENV`]
/// escape hatch (its only effect was `AllowAny`, now the default), so existing
/// `CODEGRAPH_HTTP_ALLOW_ANY_HOST=1` users keep the open behavior they had.
pub fn host_guard_from_env() -> HostGuard {
    let allowed = std::env::var(ALLOWED_HOSTS_ENV).ok();
    let raw = allowed.as_deref().map(str::trim).filter(|v| !v.is_empty());
    match raw {
        Some(value) => parse_allowed_hosts(Some(value)),
        None => HostGuard::AllowAny,
    }
}

/// Build the streamable-HTTP config for [`serve_http`], centralizing the
/// `allowed_hosts` DNS-rebinding guard so tests exercise the exact production
/// list. rmcp compares each entry as a normalized authority: a bare host matches
/// any port, a `host:port` entry matches that port exactly (IPv6 brackets/case
/// are normalized away). A [`HostGuard::Strict`] list therefore includes the bare
/// loopback hosts, the explicit `host:port` authorities for the actual bind
/// `addr`, and the user-listed hosts verbatim so `Host: <bind>:<port>` and each
/// listed host are accepted. [`HostGuard::AllowAny`] disables the guard entirely.
pub fn build_http_config(
    addr: std::net::SocketAddr,
    guard: HostGuard,
) -> rmcp::transport::streamable_http_server::StreamableHttpServerConfig {
    use rmcp::transport::streamable_http_server::StreamableHttpServerConfig;

    // This switch governs legacy protocol versions only; MCP 2026-07-28 is
    // stateless unconditionally per SEP-2567.
    let base = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None);

    let extra = match guard {
        HostGuard::AllowAny => return base.disable_allowed_hosts(),
        HostGuard::Strict(extra) => extra,
    };

    let port = addr.port();
    let defaults = [
        addr.to_string(),
        format!("localhost:{port}"),
        format!("127.0.0.1:{port}"),
        format!("[::1]:{port}"),
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
    ];
    base.with_allowed_hosts(defaults.into_iter().chain(extra))
}

#[cfg(test)]
mod timeout_tests {
    use super::{DEFAULT_TOOL_TIMEOUT_SECS, parse_tool_timeout};
    use std::time::Duration;

    #[test]
    fn unset_yields_default() {
        assert_eq!(
            parse_tool_timeout(None),
            Some(Duration::from_secs(DEFAULT_TOOL_TIMEOUT_SECS))
        );
    }

    #[test]
    fn empty_and_whitespace_yield_default() {
        let default = Some(Duration::from_secs(DEFAULT_TOOL_TIMEOUT_SECS));
        assert_eq!(parse_tool_timeout(Some("")), default);
        assert_eq!(parse_tool_timeout(Some("   ")), default);
    }

    #[test]
    fn zero_opts_out_of_timeout() {
        assert_eq!(parse_tool_timeout(Some("0")), None);
        assert_eq!(parse_tool_timeout(Some("  0  ")), None);
    }

    #[test]
    fn positive_secs_parse() {
        assert_eq!(parse_tool_timeout(Some("5")), Some(Duration::from_secs(5)));
        assert_eq!(
            parse_tool_timeout(Some(" 120 ")),
            Some(Duration::from_secs(120))
        );
    }

    #[test]
    fn invalid_falls_back_to_default() {
        let default = Some(Duration::from_secs(DEFAULT_TOOL_TIMEOUT_SECS));
        assert_eq!(parse_tool_timeout(Some("abc")), default);
        assert_eq!(parse_tool_timeout(Some("-1")), default);
        assert_eq!(parse_tool_timeout(Some("3.5")), default);
    }
}

#[cfg(test)]
mod handler_tests {
    use super::*;
    use crate::roots::{RelativeBase, format_subproject_candidates};
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn unique_dir(tag: &str) -> TempDir {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("cg-mcp-h-{tag}-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        TempDir { path }
    }

    /// Write a placeholder (non-SQLite) db file under a published namespace so
    /// `db_exists_for(p)` is true — resolution treats the dir as indexed, but a
    /// real engine open fails.
    fn placeholder_indexed(tag: &str) -> TempDir {
        let dir = unique_dir(tag);
        crate::roots::write_index_fixture(&dir.path, b"not a real sqlite db");
        dir
    }

    fn placeholder_indexed_child(workspace: &TempDir, name: &str) -> PathBuf {
        let child = workspace.path.join(name);
        crate::roots::write_index_fixture(&child, b"not a real sqlite db");
        child
    }

    #[test]
    fn host_guard_from_env_open_when_unset_or_blank() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // SAFETY: serialized by ENV_LOCK; single-threaded within this body.
        unsafe {
            std::env::remove_var(ALLOWED_HOSTS_ENV);
        }
        assert_eq!(host_guard_from_env(), HostGuard::AllowAny);
        unsafe {
            std::env::set_var(ALLOWED_HOSTS_ENV, "   ");
        }
        assert_eq!(host_guard_from_env(), HostGuard::AllowAny, "blank is open");
        unsafe {
            std::env::remove_var(ALLOWED_HOSTS_ENV);
        }
    }

    #[test]
    fn host_guard_from_env_strict_when_concrete_list() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // SAFETY: serialized by ENV_LOCK; single-threaded within this body.
        unsafe {
            std::env::set_var(ALLOWED_HOSTS_ENV, "localhost,code-server:12025");
        }
        assert_eq!(
            host_guard_from_env(),
            HostGuard::Strict(vec![
                "localhost".to_string(),
                "code-server:12025".to_string()
            ])
        );
        unsafe {
            std::env::remove_var(ALLOWED_HOSTS_ENV);
        }
    }

    #[test]
    fn host_guard_from_env_star_is_open() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // SAFETY: serialized by ENV_LOCK; single-threaded within this body.
        unsafe {
            std::env::set_var(ALLOWED_HOSTS_ENV, "a,*,b");
        }
        assert_eq!(host_guard_from_env(), HostGuard::AllowAny);
        unsafe {
            std::env::remove_var(ALLOWED_HOSTS_ENV);
        }
    }

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn build_http_config_allow_any_disables_guard() {
        let addr: std::net::SocketAddr = "127.0.0.1:9100".parse().unwrap();
        let cfg = build_http_config(addr, HostGuard::AllowAny);
        assert!(
            cfg.allowed_hosts.is_empty(),
            "AllowAny must disable the allowlist"
        );
    }

    #[test]
    fn build_http_config_strict_carries_bind_and_loopback_defaults() {
        let addr: std::net::SocketAddr = "0.0.0.0:12026".parse().unwrap();
        let cfg = build_http_config(
            addr,
            HostGuard::Strict(vec!["code-server:12025".to_string()]),
        );
        let hosts = &cfg.allowed_hosts;
        assert!(!hosts.is_empty(), "strict has an allowlist");
        assert!(hosts.iter().any(|h| h == "0.0.0.0:12026"), "bind authority");
        assert!(
            hosts.iter().any(|h| h == "localhost:12026"),
            "loopback:port"
        );
        assert!(hosts.iter().any(|h| h == "127.0.0.1:12026"));
        assert!(hosts.iter().any(|h| h == "[::1]:12026"));
        assert!(hosts.iter().any(|h| h == "localhost"));
        assert!(hosts.iter().any(|h| h == "127.0.0.1"));
        assert!(hosts.iter().any(|h| h == "::1"));
        assert!(
            hosts.iter().any(|h| h == "code-server:12025"),
            "user host preserved"
        );
    }

    #[test]
    fn tool_result_to_call_result_maps_success_and_error() {
        let ok = tool_result_to_call_result(&ToolResult::text("hello"));
        assert_ne!(ok.is_error, Some(true), "text result is not an error");
        assert_eq!(
            ok.content
                .iter()
                .filter_map(|c| c.as_text().map(|t| t.text.clone()))
                .collect::<String>(),
            "hello"
        );

        let err = tool_result_to_call_result(&ToolResult::error("boom"));
        assert_eq!(err.is_error, Some(true), "error result flags isError");
        let text: String = err
            .content
            .iter()
            .filter_map(|c| c.as_text().map(|t| t.text.clone()))
            .collect();
        assert!(text.contains("boom"), "error text preserved: {text}");
    }

    #[test]
    fn tools_from_schema_empty_on_non_array() {
        assert!(tools_from_schema(json!({ "not": "an array" })).is_empty());
        assert!(tools_from_schema(json!(null)).is_empty());
    }

    #[test]
    fn tools_from_schema_builds_tool_with_annotations() {
        let tools = tools_from_schema(json!([
            {
                "name": "t1",
                "description": "d1",
                "inputSchema": { "type": "object" },
                "annotations": { "title": "T1", "readOnlyHint": true },
                "_meta": { "anthropic/alwaysLoad": true }
            },
            { "name": "t2" }
        ]));
        assert_eq!(tools.len(), 2);
        assert_eq!(&*tools[0].name, "t1");
        assert_eq!(tools[0].description.as_deref(), Some("d1"));
        assert_eq!(
            tools[0]
                .meta
                .as_ref()
                .and_then(|meta| meta.0.get("anthropic/alwaysLoad")),
            Some(&json!(true))
        );
        assert_eq!(&*tools[1].name, "t2");
    }

    #[test]
    fn tools_from_schema_skips_entries_without_name() {
        let tools = tools_from_schema(json!([
            { "description": "no name here" },
            { "name": "keep" }
        ]));
        assert_eq!(tools.len(), 1);
        assert_eq!(&*tools[0].name, "keep");
    }

    #[test]
    fn execute_owned_open_failure_returns_error_result() {
        let project = placeholder_indexed("exec-open-fail");
        let result = execute_owned(&project.path, "codegraph_search", &json!({}), None);
        assert_eq!(result.is_error, Some(true));
        let text: String = result.content.iter().map(|c| c.text.clone()).collect();
        assert!(
            text.contains("Failed to open project at"),
            "open-failure message, got: {text}"
        );
    }

    #[test]
    fn execute_owned_open_failure_says_what_to_check_and_to_retry_once() {
        // The placeholder is not a SQLite database.
        let project = placeholder_indexed("exec-open-hint");
        let result = execute_owned(&project.path, "codegraph_search", &json!({}), None);
        assert_eq!(result.is_error, Some(true));
        let text: String = result.content.iter().map(|c| c.text.clone()).collect();
        assert_says_what_to_check_and_to_retry_once(&text);
    }

    /// The read gate's refusal of `project`'s index for its `-wal`, as
    /// `CodeGraphEngine::open` returns it.
    fn sidecar_refusal(project: &Path) -> anyhow::Error {
        codegraph_store::StoreError::CurrentWithDatabaseSidecar {
            path: project.join(".codegraph/codegraph.db-wal"),
        }
        .into()
    }

    #[test]
    fn a_session_that_owns_no_index_folds_no_sidecars() {
        let project = unique_dir("fold-no-owner");
        assert!(!folds_own_sidecars(
            &sidecar_refusal(&project.path),
            &project.path,
            None
        ));
    }

    #[test]
    fn a_daemon_session_folds_no_sidecars_of_another_project() {
        let own = unique_dir("fold-own");
        let other = unique_dir("fold-other");
        assert!(!folds_own_sidecars(
            &sidecar_refusal(&other.path),
            &other.path,
            Some(&own.path)
        ));
    }

    #[test]
    fn a_daemon_session_folds_sidecars_for_no_other_refusal() {
        let project = unique_dir("fold-other-refusal");
        let index = project.path.join(".codegraph");
        let refusals: [anyhow::Error; 4] = [
            codegraph_store::StoreError::Lease(codegraph_store::IndexLeaseError::TimedOut {
                path: index.join("index.lock"),
            })
            .into(),
            codegraph_store::StoreError::StateRejected {
                status: codegraph_store::ExtractionStatus::Replaced {
                    reason: codegraph_store::ReplacedReason::BindingMismatch,
                },
            }
            .into(),
            codegraph_store::StoreError::CurrentDatabaseMissing {
                path: index.join("codegraph.db"),
            }
            .into(),
            // The refusal's words alone are not the refusal.
            anyhow::anyhow!(
                "Current index state has an unexpected SQLite sidecar at {}",
                index.join("codegraph.db-wal").display()
            ),
        ];
        for refusal in &refusals {
            assert!(
                !folds_own_sidecars(refusal, &project.path, Some(&project.path)),
                "folds for: {refusal}"
            );
        }
    }

    #[test]
    fn a_daemon_session_folds_the_sidecars_of_its_own_project() {
        let project = unique_dir("fold-own-project");
        let refusal = sidecar_refusal(&project.path);
        assert!(folds_own_sidecars(
            &refusal,
            &project.path,
            Some(&project.path)
        ));
        // The same folder spelled another way is the same project.
        std::fs::create_dir(project.path.join("sub")).unwrap();
        let spelled = project.path.join("sub").join("..");
        assert!(folds_own_sidecars(&refusal, &spelled, Some(&project.path)));
    }

    /// After a refused read's recovery folded the sidecars, or found them
    /// gone because another request's recovery folded them first, the read
    /// opens the project again, once, and answers what that open answers.
    #[test]
    fn a_refused_read_opens_again_once_its_recovery_folded_or_found_no_sidecar() {
        let project = unique_dir("reopen-after-recovery");
        for recovery in [
            codegraph_store::SidecarRecovery::Folded,
            codegraph_store::SidecarRecovery::NoSidecar,
        ] {
            let mut opens = 0;
            let answer = answer_after_recovery(
                &project.path,
                sidecar_refusal(&project.path),
                Ok(recovery),
                || {
                    opens += 1;
                    Ok("opened")
                },
            );
            assert_eq!(answer.ok(), Some("opened"), "after {recovery:?}");
            assert_eq!(opens, 1, "after {recovery:?}");

            // The open again decides: its own refusal is the answer.
            let answer: anyhow::Result<()> = answer_after_recovery(
                &project.path,
                sidecar_refusal(&project.path),
                Ok(recovery),
                || Err(anyhow::anyhow!("the second open refused")),
            );
            assert_eq!(
                answer.unwrap_err().to_string(),
                "the second open refused",
                "after {recovery:?}"
            );
        }
    }

    /// A refused read whose recovery left the sidecars, or failed, answers
    /// the first refusal word for word and opens nothing again.
    #[test]
    fn a_refused_read_answers_its_refusal_when_its_recovery_left_the_sidecars() {
        let project = unique_dir("no-reopen-after-recovery");
        let refused = format!("{:#}", sidecar_refusal(&project.path));
        let recoveries = [
            Ok(codegraph_store::SidecarRecovery::Declined),
            Err(codegraph_store::StoreError::DatabaseInUse {
                path: project.path.join(".codegraph/codegraph.db"),
                reason: "database is locked".to_owned(),
            }),
        ];
        for recovery in recoveries {
            let what = format!("{recovery:?}");
            let answer: anyhow::Result<()> = answer_after_recovery(
                &project.path,
                sidecar_refusal(&project.path),
                recovery,
                || panic!("opened again after {what}"),
            );
            assert_eq!(
                format!("{:#}", answer.unwrap_err()),
                refused,
                "after {what}"
            );
        }
    }

    /// What the answer for a project whose database is not SQLite says, in
    /// this order: SQLite's code and what to do, that removing the files is
    /// the user's decision, and to retry once.
    #[track_caller]
    fn assert_says_what_to_check_and_to_retry_once(text: &str) {
        let hint = text
            .find("SQLITE_NOTADB: The file is not a SQLite database; ")
            .unwrap_or_else(|| panic!("SQLite's code and what to do, got: {text}"));
        let decision = text
            .find("Removing those files is the user's decision: do not run that command yourself.")
            .unwrap_or_else(|| panic!("removing the files is the user's decision, got: {text}"));
        let retry = text
            .find(
                "Retry the call once; if it fails again, stop using CodeGraph for this and \
                 tell the user the message above.",
            )
            .unwrap_or_else(|| panic!("the retry-once note, got: {text}"));
        assert!(hint < decision && decision < retry, "in order, got: {text}");
    }

    /// A broker whose live services never start, as when the project's
    /// daemon cannot come up.
    fn failing_project_services() -> ProjectServiceBroker {
        ProjectServiceBroker::new(Arc::new(|_: &Path| {
            Err(anyhow::anyhow!("the daemon did not come up"))
        }))
    }

    async fn call_text(handler: CodeGraphHandler, project: &Path) -> (Option<bool>, String) {
        let (is_error, text, _) = timed_call_text(handler, project).await;
        (is_error, text)
    }

    /// [`call_text`], with how long the `tools/call` itself took.
    async fn timed_call_text(
        handler: CodeGraphHandler,
        project: &Path,
    ) -> (Option<bool>, String, Duration) {
        let (client, task) = connect(handler).await;
        let started = std::time::Instant::now();
        let result = client
            .call_tool(call_params(
                "codegraph_search",
                json!({ "query": "add", "projectPath": project }),
            ))
            .await
            .expect("an isError result, not a transport error");
        let elapsed = started.elapsed();
        let text: String = result
            .content
            .iter()
            .filter_map(|c| c.as_text().map(|t| t.text.clone()))
            .collect();
        let _ = client.cancel().await;
        let _ = task.await;
        (result.is_error, text, elapsed)
    }

    #[test]
    fn a_project_whose_live_sync_fails_and_whose_index_cannot_open_says_what_to_check() {
        rt().block_on(async {
            // The placeholder is not a SQLite database.
            let project = placeholder_indexed("live-sync-open-hint");
            let handler =
                CodeGraphHandler::new_with_project_services(None, Some(failing_project_services()));
            let (is_error, text) = call_text(handler, &project.path).await;
            assert_eq!(is_error, Some(true), "{text}");
            assert!(
                text.contains(&format!(
                    "Failed to open project at {}: ",
                    project.path.display()
                )),
                "the open failure, got: {text}"
            );
            assert_says_what_to_check_and_to_retry_once(&text);
        });
    }

    #[test]
    fn a_project_whose_live_sync_fails_but_whose_index_opens_keeps_the_live_sync_error() {
        rt().block_on(async {
            let project = real_indexed_project("live-sync-opens");
            let handler =
                CodeGraphHandler::new_with_project_services(None, Some(failing_project_services()));
            let (is_error, text) = call_text(handler, &project.path).await;
            assert_eq!(is_error, Some(true), "{text}");
            assert!(
                text.ends_with(&format!(
                    "Failed to prepare live synchronization for {}: the daemon did not come up",
                    project.path.display()
                )),
                "the live-sync failure as before, got: {text}"
            );
        });
    }

    /// How long a call whose live synchronization could not be prepared may
    /// take when its services fail at once: checking the index does not wait
    /// for a process writing it.
    const LIVE_SYNC_CHECK_WITHIN: Duration = Duration::from_secs(1);

    #[test]
    fn a_project_whose_live_sync_fails_while_a_writer_holds_its_index_keeps_the_live_sync_error_at_once()
     {
        rt().block_on(async {
            let project = real_indexed_project("live-sync-writer");
            let paths = codegraph_core::IndexPaths::resolve(&project.path, None).unwrap();
            // Another handle holds the index's lease exclusively, as a
            // process writing the index does.
            let _writer = codegraph_store::IndexLease::acquire_exclusive_existing(
                &paths,
                std::time::Instant::now() + Duration::from_secs(5),
                || false,
            )
            .expect("the writer's lease");
            let handler =
                CodeGraphHandler::new_with_project_services(None, Some(failing_project_services()));
            let (is_error, text, elapsed) = timed_call_text(handler, &project.path).await;
            assert_eq!(is_error, Some(true), "{text}");
            assert!(
                text.ends_with(&format!(
                    "Failed to prepare live synchronization for {}: the daemon did not come up",
                    project.path.display()
                )),
                "the live-sync failure as before, after {elapsed:?}, got: {text}"
            );
            assert!(
                elapsed < LIVE_SYNC_CHECK_WITHIN,
                "the check of the index waits for no writer: the call took {elapsed:?}"
            );
        });
    }

    #[test]
    fn new_sets_no_roots_and_snapshots_default() {
        let project = placeholder_indexed("new-default");
        let handler = CodeGraphHandler::new(Some(project.path.clone()));
        assert!(handler.no_roots, "new() pins no_roots");
        assert_eq!(
            handler.default_project_snapshot().as_deref(),
            Some(project.path.as_path())
        );
        assert!(handler.has_default_codegraph(), "placeholder db is indexed");
    }

    #[test]
    fn http_constructor_pins_project() {
        let project = placeholder_indexed("http-ctor");
        let handler = CodeGraphHandler::http(project.path.clone());
        assert!(handler.no_roots);
        assert!(
            handler.root_discovery.is_none(),
            "HTTP sessions never run stdio launch-root discovery"
        );
        assert_eq!(
            handler.default_project_snapshot().as_deref(),
            Some(project.path.as_path())
        );
    }

    #[test]
    fn serve_with_roots_clears_no_roots() {
        let handler = CodeGraphHandler::serve_with_roots(None, Some(PathBuf::from("/tmp")));
        assert!(!handler.no_roots, "serve_with_roots enables adoption");
    }

    #[test]
    fn rmcp_stdio_adopts_single_indexed_subproject() {
        let workspace = unique_dir("stdio-single-child");
        std::fs::create_dir(workspace.path.join(".git")).unwrap();
        let child = placeholder_indexed_child(&workspace, "service-a");

        let handler = CodeGraphHandler::serve_with_roots(
            Some(workspace.path.clone()),
            Some(workspace.path.clone()),
        );
        // Construction, which precedes the `initialize` answer, walks upward
        // only; the downward scan runs on the first retry, which `tools/list`
        // and every tool call make before they read the default project.
        assert_eq!(
            handler.default_project_snapshot().as_deref(),
            Some(workspace.path.as_path())
        );
        handler.retry_default_project();

        assert_eq!(
            handler.default_project_snapshot().as_deref(),
            Some(child.as_path())
        );
        assert!(handler.has_default_codegraph());
    }

    #[test]
    fn rmcp_stdio_preserves_ambiguous_candidates_and_explicit_path_wins() {
        let workspace = unique_dir("stdio-ambiguous");
        std::fs::create_dir(workspace.path.join(".git")).unwrap();
        let a = placeholder_indexed_child(&workspace, "service-a");
        let b = placeholder_indexed_child(&workspace, "service-b");

        let handler = CodeGraphHandler::serve_with_roots(
            Some(workspace.path.clone()),
            Some(workspace.path.clone()),
        );
        handler.retry_default_project();
        let (base, candidates, _) = handler.discovery_snapshot();

        assert_eq!(
            handler.default_project_snapshot().as_deref(),
            Some(workspace.path.as_path())
        );
        assert_eq!(
            format_subproject_candidates(base.as_deref(), &candidates),
            "service-a, service-b"
        );
        assert_eq!(
            handler
                .resolve_project_arg(Some(a.to_str().unwrap()))
                .resolved(),
            Some(a.as_path())
        );
        assert!(b.exists());
    }

    #[test]
    fn has_default_codegraph_false_without_index() {
        let dir = unique_dir("no-index");
        let handler = CodeGraphHandler::new(Some(dir.path.clone()));
        assert!(!handler.has_default_codegraph(), "no db file → not indexed");
        let none = CodeGraphHandler::new(None);
        assert!(!none.has_default_codegraph(), "no default → not indexed");
    }

    #[test]
    fn resolve_project_arg_none_returns_indexed_default() {
        let project = placeholder_indexed("resolve-none");
        let handler = CodeGraphHandler::new_with_cwd(Some(project.path.clone()), None);
        assert_eq!(
            handler.resolve_project_arg(None).resolved(),
            Some(project.path.as_path())
        );
    }

    #[test]
    fn resolve_project_arg_none_unindexed_default_is_none() {
        let dir = unique_dir("resolve-none-unidx");
        let handler = CodeGraphHandler::new_with_cwd(Some(dir.path.clone()), None);
        assert_eq!(handler.resolve_project_arg(None).resolved(), None);
    }

    #[test]
    fn resolve_project_arg_absolute_indexed_resolves() {
        let project = placeholder_indexed("resolve-abs");
        let raw = project.path.display().to_string();
        let handler = CodeGraphHandler::new_with_cwd(None, None);
        assert_eq!(
            handler.resolve_project_arg(Some(&raw)).resolved(),
            Some(project.path.as_path())
        );
    }

    #[test]
    fn resolve_project_arg_relative_joins_cwd() {
        let project = placeholder_indexed("resolve-rel");
        let parent = project.path.parent().unwrap().to_path_buf();
        let name = project.path.file_name().and_then(|s| s.to_str()).unwrap();
        let handler = CodeGraphHandler::new_with_cwd(None, Some(parent));
        assert_eq!(
            handler.resolve_project_arg(Some(name)).resolved(),
            Some(project.path.as_path())
        );
    }

    #[test]
    fn resolve_project_arg_bare_basename_matches_default() {
        let project = placeholder_indexed("resolve-basename");
        let name = project
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap()
            .to_string();
        let cwd = std::env::temp_dir().join("cg-mcp-h-basename-elsewhere");
        let handler = CodeGraphHandler::new_with_cwd(Some(project.path.clone()), Some(cwd));
        assert_eq!(
            handler.resolve_project_arg(Some(&name)).resolved(),
            Some(project.path.as_path())
        );
    }

    /// A name that matches nothing is not answered by the default project.
    /// Read against this process's current folder, as upstream's
    /// `path.resolve` reads it, it is answered only by an index above that
    /// folder when there is one (a checkout indexed locally), else by none.
    #[test]
    fn resolve_project_arg_bogus_is_none() {
        let project = placeholder_indexed("resolve-bogus");
        let handler = CodeGraphHandler::new_with_cwd(Some(project.path.clone()), None);
        let resolved = handler.resolve_project_arg(Some("no-such-project-xyz"));
        if let Some(root) = resolved.resolved() {
            let here = std::env::current_dir().unwrap();
            assert_ne!(root, project.path.as_path());
            assert!(here.starts_with(root), "{root:?} is not above {here:?}");
        }
    }

    /// `codegraph_search` with each of `project_paths` in one session the
    /// daemon that owns `own` serves, as the daemon serves a proxied session
    /// whose client hello gave `start` ([`crate::rmcp_session::serve_daemon_session_rmcp_async`]):
    /// whether each result is an error, and its text. The daemon's current
    /// folder is this test process's.
    fn daemon_session_answers(
        own: &Path,
        start: Option<PathBuf>,
        project_paths: &[&str],
    ) -> Vec<(bool, String)> {
        use rmcp::ServiceExt;
        rt().block_on(async {
            let (client_io, server_io) = tokio::io::duplex(1024 * 1024);
            let own = own.to_path_buf();
            let server = tokio::spawn(async move {
                let _ = crate::rmcp_session::serve_daemon_session_rmcp_async(
                    server_io, own, None, start, false,
                )
                .await;
            });
            let client = rmcp::model::ClientConfig::default()
                .serve(client_io)
                .await
                .expect("rmcp client handshake");
            let mut answers = Vec::new();
            for project_path in project_paths {
                let result = client
                    .call_tool(call_params(
                        "codegraph_search",
                        json!({ "query": "anything", "projectPath": project_path }),
                    ))
                    .await
                    .expect("a tool result");
                let text: String = result
                    .content
                    .iter()
                    .filter_map(|c| c.as_text().map(|t| t.text.clone()))
                    .collect();
                answers.push((result.is_error == Some(true), text));
            }
            let _ = client.cancel().await;
            let _ = server.await;
            answers
        })
    }

    /// The answer a call that resolved to `root` gets from a placeholder
    /// index, which does not open.
    fn opened(root: &Path) -> String {
        format!("Failed to open project at {}:", root.display())
    }

    /// `target` spelled relative to this process's current folder through
    /// the root: a `..` for each of the current folder's names, then
    /// `target`'s names. `None` when `target` is on another drive.
    fn spelled_from_here(target: &Path) -> Option<String> {
        use std::path::Component;
        let here = std::env::current_dir().ok()?;
        let prefix = |path: &Path| match path.components().next() {
            Some(Component::Prefix(prefix)) => Some(prefix.as_os_str().to_ascii_lowercase()),
            _ => None,
        };
        if prefix(&here) != prefix(target) {
            return None;
        }
        let mut spelled = PathBuf::new();
        for _ in here
            .components()
            .filter(|c| matches!(c, Component::Normal(_)))
        {
            spelled.push("..");
        }
        for component in target.components() {
            if let Component::Normal(name) = component {
                spelled.push(name);
            }
        }
        spelled.to_str().map(str::to_owned)
    }

    /// A daemon session reads a relative `projectPath` against the folder
    /// its client hello says the session started in, not against the
    /// daemon's current folder, which is the folder of whichever process
    /// started the daemon: `.` is the start, a sibling of the start's
    /// project is answered by its own index or by none.
    #[test]
    fn a_daemon_session_reads_a_relative_project_path_against_its_start() {
        let workspace = unique_dir("daemon-start");
        let proj = placeholder_indexed_child(&workspace, "proj");
        let other = placeholder_indexed_child(&workspace, "other");
        std::fs::create_dir_all(proj.join("src")).unwrap();
        std::fs::create_dir_all(workspace.path.join("other3")).unwrap();
        let answers = daemon_session_answers(
            &proj,
            Some(proj.clone()),
            &[
                ".",
                "src",
                "missing/x.ts",
                "../other",
                "src/../../other",
                "../other3",
            ],
        );
        let expected = [
            (true, opened(&proj)),
            (true, opened(&proj)),
            (true, opened(&proj)),
            (true, opened(&other)),
            (true, opened(&other)),
            (true, "No indexed project found for projectPath".to_string()),
        ];
        for (index, ((is_error, text), (want_error, want))) in
            answers.iter().zip(&expected).enumerate()
        {
            assert!(
                *is_error == *want_error && text.contains(want.as_str()),
                "call {index}: wanted {want:?}, got {text:?}"
            );
        }
    }

    /// A daemon session whose client hello gave no start folder reads a
    /// relative `projectPath` against the daemon's current folder only as an
    /// index root, as before the walk: that folder is not the session's, so
    /// neither the project holding it nor a file's folder answers, and the
    /// not-indexed answer says why. An absolute path resolves as in any
    /// session.
    #[test]
    fn a_daemon_session_without_a_start_reads_a_relative_project_path_only_as_an_index_root() {
        let workspace = unique_dir("daemon-no-start");
        let proj = placeholder_indexed_child(&workspace, "proj");
        std::fs::create_dir_all(proj.join("src")).unwrap();
        std::fs::write(proj.join("a.ts"), "export const a = 1;\n").unwrap();
        let (Some(root), Some(src), Some(file)) = (
            spelled_from_here(&proj),
            spelled_from_here(&proj.join("src")),
            spelled_from_here(&proj.join("a.ts")),
        ) else {
            eprintln!("skipped: the temporary folder is on another drive than the current folder");
            return;
        };
        let absolute_src = proj.join("src");
        let answers = daemon_session_answers(
            &proj,
            None,
            &[&root, &src, &file, ".", absolute_src.to_str().unwrap()],
        );
        assert!(
            answers[0].0 && answers[0].1.contains(&opened(&proj)),
            "a relative path naming the index root: {:?}",
            answers[0]
        );
        for (what, (is_error, text)) in [
            ("a folder inside the project", &answers[1]),
            ("a file in the project root", &answers[2]),
            ("`.`", &answers[3]),
        ] {
            assert!(
                *is_error && text.contains("No indexed project found for projectPath"),
                "{what}: {text:?}"
            );
            assert!(
                text.contains("does not know the folder the session started in"),
                "{what}: the answer does not say why: {text:?}"
            );
        }
        assert!(
            answers[4].0 && answers[4].1.contains(&opened(&proj)),
            "an absolute path inside the project: {:?}",
            answers[4]
        );
    }

    #[test]
    fn adopt_client_roots_adopts_indexed_root_and_returns_it() {
        let project = placeholder_indexed("adopt-ok");
        let handler = CodeGraphHandler::serve_with_roots(None, None);
        let roots = json!({
            "roots": [
                { "uri": format!("file://{}", project.path.display()), "name": "p" }
            ]
        });
        let adopted = handler.adopt_client_roots(&roots);
        assert_eq!(adopted.as_deref(), Some(project.path.as_path()));
        assert_eq!(
            handler.default_project_snapshot().as_deref(),
            Some(project.path.as_path()),
            "default_project mutated in place"
        );
    }

    #[test]
    fn adopt_client_roots_returns_none_when_no_indexed_root() {
        let handler = CodeGraphHandler::serve_with_roots(None, None);
        let roots = json!({ "roots": [] });
        assert_eq!(handler.adopt_client_roots(&roots), None);
    }

    /// A system folder the client reports is not adopted, and a call without
    /// `projectPath` is told why.
    #[cfg(unix)]
    #[test]
    fn adopt_client_roots_refuses_a_system_folder_and_says_why() {
        let handler = CodeGraphHandler::serve_with_roots(None, None);
        let roots = json!({ "roots": [{ "uri": "file:///etc", "name": "etc" }] });
        assert_eq!(handler.adopt_client_roots(&roots), None);
        assert_eq!(handler.default_project_snapshot(), None);
        match handler.resolve_project_arg(None) {
            crate::roots::ProjectArg::DefaultRefused(refused) => {
                assert_eq!(refused.spelled, PathBuf::from("/etc"));
            }
            other => panic!("the refused client root was not explained: {other:?}"),
        }
    }

    fn workspace_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .canonicalize()
            .expect("workspace root")
    }

    /// Materialize a real indexed project (golden mini db + fixture sources) so
    /// `CodeGraphEngine::open` succeeds and `execute_owned` reaches tool dispatch.
    fn real_indexed_project(tag: &str) -> TempDir {
        let dir = unique_dir(tag);
        let db = db_path_for(&dir.path).expect("default project resolves");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let root = workspace_root();
        std::fs::copy(root.join("reference/golden/mini/colby.db"), &db).unwrap();
        let fixtures = root.join("crates/codegraph-bench/fixtures/mini");
        for rel in ["src/app.ts", "src/math.ts"] {
            let dst = dir.path.join(rel);
            std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
            std::fs::copy(fixtures.join(rel), &dst).unwrap();
        }
        let paths = codegraph_core::IndexPaths::resolve(&dir.path, None).unwrap();
        codegraph_store::test_support::finalize_current_test_fixture(&paths).unwrap();
        dir
    }

    #[test]
    fn execute_owned_success_opens_request_scoped_engine_and_runs_tool() {
        let project = real_indexed_project("exec-ok");
        let first = execute_owned(
            &project.path,
            "codegraph_search",
            &json!({ "query": "add" }),
            None,
        );
        assert_ne!(first.is_error, Some(true), "search on indexed project");
        let second = execute_owned(
            &project.path,
            "codegraph_search",
            &json!({ "query": "add" }),
            None,
        );
        assert_ne!(
            second.is_error,
            Some(true),
            "second request reopens cleanly"
        );
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime")
    }

    async fn connect(
        handler: CodeGraphHandler,
    ) -> (
        rmcp::service::RunningService<rmcp::RoleClient, rmcp::model::ClientConfig>,
        tokio::task::JoinHandle<()>,
    ) {
        use rmcp::ServiceExt;
        let (client_io, server_io) = tokio::io::duplex(1024 * 1024);
        let server_task = tokio::spawn(async move {
            if let Ok(running) = handler.serve(server_io).await {
                let _ = running.waiting().await;
            }
        });
        let client = rmcp::model::ClientConfig::default()
            .serve(client_io)
            .await
            .expect("rmcp client handshake");
        (client, server_task)
    }

    fn call_params(name: &str, args: Value) -> CallToolRequestParams {
        let params = CallToolRequestParams::new(name.to_string());
        match args.as_object().cloned() {
            Some(map) => params.with_arguments(map),
            None => params,
        }
    }

    #[test]
    fn call_tool_bad_project_path_returns_error_result() {
        rt().block_on(async {
            // A pinned indexed default keeps `list_tools` happy, but a bogus
            // absolute `projectPath` argument resolves to nothing → the
            // `Some(raw)` error-message arm of `call_tool`.
            let project = real_indexed_project("call-bad-pp");
            let handler = CodeGraphHandler::new(Some(project.path.clone()));
            let (client, task) = connect(handler).await;
            let result = client
                .call_tool(call_params(
                    "codegraph_search",
                    json!({ "query": "add", "projectPath": "/no/such/indexed/project/xyz" }),
                ))
                .await
                .expect("bad projectPath yields an isError result, not a transport error");
            assert_eq!(result.is_error, Some(true));
            let text: String = result
                .content
                .iter()
                .filter_map(|c| c.as_text().map(|t| t.text.clone()))
                .collect();
            assert!(
                text.contains("No indexed project found for projectPath"),
                "bad-projectPath message, got: {text}"
            );
            assert!(
                text.contains("offer to run `codegraph init .`")
                    && text.contains("do not run it without the user's consent"),
                "the error offers init and asks for the user's consent (#269), got: {text}"
            );
            let _ = client.cancel().await;
            let _ = task.await;
        });
    }

    #[test]
    fn call_tool_timeout_disabled_runs_unbounded_path() {
        let _env = TIMEOUT_ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rt().block_on(async {
            // `CODEGRAPH_MCP_TOOL_TIMEOUT_SECS=0` opts out of the timeout, so
            // `call_tool` takes the `None => join_future.await` (unbounded) arm.
            // SAFETY: serialized by TIMEOUT_ENV_LOCK; single-threaded here.
            unsafe {
                std::env::set_var(TOOL_TIMEOUT_ENV, "0");
            }
            let project = real_indexed_project("call-no-timeout");
            let handler = CodeGraphHandler::new(Some(project.path.clone()));
            let (client, task) = connect(handler).await;
            let ok = client
                .call_tool(call_params("codegraph_search", json!({ "query": "add" })))
                .await
                .expect("unbounded call still returns a result");
            assert_ne!(ok.is_error, Some(true), "search on indexed project");
            let _ = client.cancel().await;
            let _ = task.await;
            // SAFETY: serialized by TIMEOUT_ENV_LOCK; restore to unset.
            unsafe {
                std::env::remove_var(TOOL_TIMEOUT_ENV);
            }
        });
    }

    static TIMEOUT_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A pinned handler reads a relative `projectPath` against the pin's
    /// base whether [`CodeGraphHandler::proxied`] or
    /// [`CodeGraphHandler::over_http`] came before or after the pin.
    #[test]
    fn a_pin_reads_relative_paths_alike_in_either_builder_order() {
        let anchor = placeholder_indexed("pin-order");
        let folder = anchor.path.join("sub");
        let default = Some(anchor.path.as_path());
        let base = |handler: CodeGraphHandler| format!("{:?}", handler.relative_base(default));
        let expected = format!("{:?}", RelativeBase::SessionStart(&folder));
        let new = || CodeGraphHandler::new(Some(anchor.path.clone()));
        for (order, seen) in [
            (
                "pin, then proxied",
                base(new().pinned_by_path(Some(folder.clone())).proxied()),
            ),
            (
                "proxied, then pin",
                base(new().proxied().pinned_by_path(Some(folder.clone()))),
            ),
            (
                "pin, then over HTTP",
                base(new().pinned_by_path(Some(folder.clone())).over_http()),
            ),
            (
                "over HTTP, then pin",
                base(new().over_http().pinned_by_path(Some(folder.clone()))),
            ),
        ] {
            assert_eq!(seen, expected, "{order}");
        }
        // Without a pin, a session over HTTP reads them its own way.
        assert_ne!(base(new().over_http()), expected);
        assert_eq!(
            format!("{:?}", new().pinned_by_path(None).relative_base(default)),
            format!("{:?}", new().relative_base(default))
        );
    }

    /// A pinned handler refuses a `projectPath` naming another indexed
    /// project before it asks for that project's live services, and names
    /// the project it answers for.
    #[test]
    fn a_pinned_handler_refuses_another_project_before_its_services() {
        rt().block_on(async {
            let pinned = placeholder_indexed("pin-own");
            let other = placeholder_indexed("pin-other");
            let handler = CodeGraphHandler::new_with_project_services(
                Some(pinned.path.clone()),
                Some(failing_project_services()),
            )
            .pinned_by_path(Some(pinned.path.clone()));
            let (is_error, text) = call_text(handler, &other.path).await;
            assert_eq!(is_error, Some(true), "{text}");
            let raw = other.path.to_str().unwrap();
            assert_eq!(
                text,
                format!(
                    "Error: This server was started with --path and answers only for {anchor}; projectPath {raw:?} names another project. Omit projectPath to query {anchor}, or start another server for that project.",
                    anchor = crate::auto_init::shown(&pinned.path)
                )
            );
        });
    }

    /// A nested project with an index of its own passes the lexical check
    /// and is refused once it resolves.
    #[test]
    fn a_pinned_handler_refuses_a_nested_project() {
        rt().block_on(async {
            let pinned = placeholder_indexed("pin-nesting");
            let nested = placeholder_indexed_child(&pinned, "inner");
            let handler = CodeGraphHandler::new(Some(pinned.path.clone()))
                .pinned_by_path(Some(pinned.path.clone()));
            let (is_error, text) = call_text(handler, &nested).await;
            assert_eq!(is_error, Some(true), "{text}");
            assert!(
                text.starts_with("Error: This server was started with --path and answers only for"),
                "{text}"
            );
        });
    }

    /// A pinned handler with no project yet lets a `projectPath` naming its
    /// `--path` folder through the lexical check, and still refuses it once
    /// it resolves to an index, here the one above the folder: that index is
    /// not the session's project.
    #[test]
    fn a_pinned_handler_without_a_project_refuses_its_folder_resolved_to_an_index() {
        rt().block_on(async {
            let above = placeholder_indexed("pin-above");
            let folder = above.path.join("plain");
            std::fs::create_dir_all(&folder).unwrap();
            let pin = Pin::new(folder.clone());
            let raw = folder.to_str().unwrap();
            assert_eq!(pin_refusal(&pin, PinScope::Unindexed, raw), None);
            let handler =
                CodeGraphHandler::new(Some(folder.clone())).pinned_by_path(Some(folder.clone()));
            let (is_error, text) = call_text(handler, &folder).await;
            assert_eq!(is_error, Some(true), "{text}");
            assert_eq!(
                text,
                format!(
                    "Error: {}",
                    pin_refusal_message(&pin, PinScope::Unindexed, raw)
                )
            );
        });
    }

    /// A pinned handler with no project to answer for lists `projectPath`
    /// as optional, as it would answer none.
    #[test]
    fn a_pinned_handler_without_a_project_lists_project_path_as_optional() {
        rt().block_on(async {
            let empty = unique_dir("pin-empty");
            let required = |defs: Vec<Tool>| {
                defs.iter()
                    .find(|tool| tool.name == "codegraph_search")
                    .and_then(|tool| tool.input_schema.get("required").cloned())
            };
            let list = |handler: CodeGraphHandler| async move {
                let (client, task) = connect(handler).await;
                let tools = client.list_all_tools().await.expect("tools/list");
                let _ = client.cancel().await;
                let _ = task.await;
                tools
            };
            let unpinned = list(CodeGraphHandler::new(Some(empty.path.clone()))).await;
            let pinned = list(
                CodeGraphHandler::new(Some(empty.path.clone()))
                    .pinned_by_path(Some(empty.path.clone())),
            )
            .await;
            assert_eq!(required(unpinned), Some(json!(["query", "projectPath"])));
            assert_eq!(required(pinned), Some(json!(["query"])));
        });
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use rmcp::model::{ClientCapabilities, Implementation, InitializeRequestParams};

    /// The version rule the daemon proxy answers `initialize` with is the one
    /// rmcp's own negotiation applies to this handler, case for case.
    #[test]
    fn the_negotiated_initialize_version_is_what_rmcp_negotiates_for_the_handler() {
        let handler = CodeGraphHandler::new(None);
        for requested in [
            "2024-11-05",
            "2025-03-26",
            "2025-06-18",
            "2025-11-25",
            "2026-07-28",
            "1999-01-01",
            "2027-01-01",
        ] {
            let params = InitializeRequestParams::new(
                ClientCapabilities::default(),
                Implementation::new("probe", "0"),
            )
            .with_protocol_version(serde_json::from_value(json!(requested)).unwrap());
            let negotiated = handler
                .negotiate_initialize(&params)
                .expect("the handler negotiates every request")
                .protocol_version;
            assert_eq!(
                negotiated_initialize_version(Some(requested)),
                negotiated.as_str(),
                "{requested}"
            );
        }
        assert_eq!(
            negotiated_initialize_version(Some("2025-06-18")),
            "2025-06-18"
        );
        assert_eq!(
            negotiated_initialize_version(Some("2026-07-28")),
            "2024-11-05"
        );
        assert_eq!(negotiated_initialize_version(None), "2024-11-05");
    }

    #[test]
    fn a_request_declares_a_protocol_version_only_with_one_in_its_meta() {
        let with = |meta: Value| json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {"_meta": meta}});
        assert!(request_declares_protocol_version(&with(json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {}
        }))));
        assert!(request_declares_protocol_version(&with(json!({
            "io.modelcontextprotocol/protocolVersion": "2025-06-18"
        }))));
        assert!(!request_declares_protocol_version(&with(
            json!({"progressToken": 1})
        )));
        // rmcp reads a value that is not a version string as no version.
        assert!(!request_declares_protocol_version(&with(json!({
            "io.modelcontextprotocol/protocolVersion": 123
        }))));
        assert!(!request_declares_protocol_version(
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})
        ));
    }
}

#[cfg(test)]
mod unread_tool_call_tests {
    use super::*;

    fn custom(method: &str, params: Option<Value>) -> CustomRequest {
        CustomRequest::new(method, params)
    }

    fn tools_call(params: Value) -> UnreadToolCall {
        unread_tool_call(&custom("tools/call", Some(params)))
    }

    #[test]
    fn a_call_naming_a_tool_with_non_object_arguments_is_not_an_object() {
        for arguments in [json!("alpha"), json!(42), json!(true), json!([1])] {
            for name in ["codegraph_explore", "not_a_tool"] {
                let params = json!({ "name": name, "arguments": arguments });
                assert_eq!(
                    tools_call(params.clone()),
                    UnreadToolCall::NotAnObject,
                    "{params}"
                );
            }
        }
    }

    #[test]
    fn empty_string_arguments_are_the_call_without_them() {
        let read = tools_call(json!({ "name": "codegraph_status", "arguments": "" }));
        assert_eq!(
            read,
            UnreadToolCall::WithoutArguments(CallToolRequestParams::new("codegraph_status"))
        );
    }

    #[test]
    fn every_other_request_keeps_the_default_answer() {
        let others = [
            custom(
                "codegraph/unknown",
                Some(json!({ "name": "x", "arguments": "alpha" })),
            ),
            custom("tools/call", None),
            custom("tools/call", Some(json!(["codegraph_status"]))),
            // No tool name: the arguments are not judged.
            custom("tools/call", Some(json!({ "arguments": "alpha" }))),
            custom(
                "tools/call",
                Some(json!({ "name": 7, "arguments": "alpha" })),
            ),
            // Arguments rmcp could read: the call failed on something else.
            custom(
                "tools/call",
                Some(json!({ "name": "x", "arguments": {}, "requestState": 1 })),
            ),
            custom(
                "tools/call",
                Some(json!({ "name": "x", "arguments": "", "requestState": 1 })),
            ),
        ];
        for request in others {
            assert_eq!(
                unread_tool_call(&request),
                UnreadToolCall::Other,
                "{request:?}"
            );
        }
    }
}
