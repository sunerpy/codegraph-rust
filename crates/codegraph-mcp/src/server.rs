//! Stdio JSON-RPC 2.0 server loop.
//!
//! Ports the session dispatch (`upstream mcp/session.ts:117-232`)
//! and the newline-delimited stdio transport
//! (`upstream mcp/transport.ts:276-309`). One JSON object per line;
//! NOT LSP `Content-Length` framing (`transport.ts:4-5`).
//!
//! The loop is intentionally synchronous: it reads stdin line-by-line, handles
//! each message, and writes one response line. Tool logic stays sync (rusqlite)
//! — no async runtime is required (Task spec §5: async only if load-bearing).

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::engine::{AnswerOptions, CodeGraphEngine, cap_answer};
use crate::handover::AnsweredHandshake;
use crate::instructions::{instructions_for_client, server_instructions};
use crate::opencode::tools_for_client;
use crate::project_services::ProjectServiceBroker;
use crate::protocol::{
    JsonRpcRequest, JsonRpcResponse, TOOL_ARGUMENTS_NOT_OBJECT, ToolResult, error_codes,
    tool_call_arguments,
};
use crate::roots::{
    Pin, PinScope, ROOTS_LIST_REQUEST_ID, ServerRootDiscovery, WorkspaceRoots, db_path_for,
    default_refusal_notice, default_refused_message, format_tool_debug_line, has_indexed_default,
    not_indexed_message, pin_admits, pin_anchor, pin_refusal, pin_refusal_message, refusal_message,
    roots_list_request, subproject_candidates_notice,
};
use crate::schemas;
use crate::server_info::server_info;

/// `PROTOCOL_VERSION` (`session.ts:34`).
const PROTOCOL_VERSION: &str = "2024-11-05";

/// Test-only tool name whose call panics inside the tool handler, so a
/// handler panic on this server can be exercised (see `tests/golden_mcp.rs`);
/// the rmcp handler has the same seam. Gated on the `test-hooks` feature,
/// which the shipped binary never enables.
#[cfg(feature = "test-hooks")]
const PANIC_TOOL: &str = "__panic__";

/// Stable identity of the on-disk database file, used to tell a REPLACEMENT
/// (a fresh file at the same path) apart from an in-place write. Keyed on the
/// filesystem inode (unix) / a content-based signature (non-unix), NOT
/// modified-time: an in-place WAL write bumps mtime while keeping the same
/// inode, so mtime cannot discriminate a replace from a normal write.
///
/// On windows there is NO stable true-inode API (the by-handle file-index
/// accessor is nightly-only and unstable), so instead of a timestamp
/// tuple — which either misses a replace or false-fires on a WAL write — we hash
/// a small set of STABLE-under-WAL-but-changes-on-rebuild fields from the
/// SQLite database header (the fixed 100-byte header at offset 0). See
/// [`NonUnixId`] for the exact byte slices and why each is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DbIdentity {
    #[cfg(unix)]
    ino: u64,
    #[cfg(not(unix))]
    fallback: NonUnixId,
}

/// Content-based identity for non-unix targets (primarily windows). The
/// discriminator is `header_sig`: a hash of the SQLite database header bytes
/// that are STABLE across an in-place WAL write but CHANGE on an
/// `index --force` rebuild. `len` + `creation_time` are cheap corroborating
/// signals layered on top (NTFS file-system tunneling may restore
/// `creation_time` across a fast delete+recreate, so it is only a backstop).
///
/// The hashed header slices (SQLite file format §1.3):
/// - bytes `[16..24]` — page size + structural header fields (stable on WAL;
///   may change on a rebuild).
/// - bytes `[28..32]` — database page count (STABLE on a WAL write, CHANGES on
///   an `index --force` rebuild).
/// - bytes `[40..44]` — schema cookie (STABLE on a WAL write, CHANGES on a
///   schema rebuild).
///
/// Deliberately EXCLUDED:
/// - bytes `[24..28]` — file change counter: increments on EVERY transaction
///   including a plain WAL write, which would false-report a replacement.
/// - bytes `[92..100]` — version-valid-for / SQLite version: mutate on writes.
///
/// No timestamp (mtime) is involved, so a normal WAL write that
/// bumps mtime does NOT change the identity, while a rebuild deterministically
/// does. `DefaultHasher`'s per-run seed is fine: identity is only ever compared
/// within one running process, never persisted.
#[cfg(not(unix))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NonUnixId {
    len: u64,
    /// Cheap corroborating signal. On windows this is `meta.creation_time()`
    /// (NTFS may tunnel it across a fast delete+recreate, so it is only a
    /// backstop); on other non-unix targets it is `0`.
    creation_time: u64,
    /// PRIMARY discriminator: hash of the stable SQLite header slices. `0` when
    /// the file is too short to read the header (or the header read failed).
    header_sig: u64,
}

/// Hash the STABLE SQLite header slices from up to the first 100 bytes of the
/// db file, returning `0` on any open/read failure or a too-short file. Reads
/// with a short-read-tolerant loop and guards each hashed slice by the number
/// of bytes actually read, so it never panics on a short or locked file.
#[cfg(not(unix))]
fn header_sig(db_path: &std::path::Path) -> u64 {
    use std::hash::{Hash, Hasher};
    use std::io::Read;

    let Ok(mut file) = std::fs::File::open(db_path) else {
        return 0;
    };
    let mut header = [0u8; 100];
    let mut filled = 0usize;
    while filled < header.len() {
        match file.read(&mut header[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return 0,
        }
    }

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    // Only hash a slice if the short-read actually reached its end offset.
    for (start, end) in [(16usize, 24usize), (28, 32), (40, 44)] {
        if filled >= end {
            header[start..end].hash(&mut hasher);
        }
    }
    hasher.finish()
}

impl DbIdentity {
    /// Identity of the db file, or `None` when it cannot be observed. A header
    /// read error degrades `header_sig` to `0` (the slices simply do not
    /// contribute), never a panic.
    fn read(db_path: &std::path::Path) -> Option<Self> {
        let meta = std::fs::metadata(db_path).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(Self { ino: meta.ino() })
        }
        #[cfg(all(not(unix), windows))]
        {
            use std::os::windows::fs::MetadataExt;
            // No mtime signal: a WAL write bumps mtime but the hashed header
            // slices are WAL-stable. len + creation_time corroborate.
            Some(Self {
                fallback: NonUnixId {
                    len: meta.len(),
                    creation_time: meta.creation_time(),
                    header_sig: header_sig(db_path),
                },
            })
        }
        #[cfg(all(not(unix), not(windows)))]
        {
            // Best-effort: len + the same content signature; no creation_time.
            Some(Self {
                fallback: NonUnixId {
                    len: meta.len(),
                    creation_time: 0,
                    header_sig: header_sig(db_path),
                },
            })
        }
    }
}

/// Last successfully observed file identity for one project. SQLite connections
/// and leases remain request-scoped and are never retained in this map.
struct ObservedDbIdentity(DbIdentity);

/// Process-global count of DB identity changes observed between successful
/// requests. Request-scoped engines open on every call, so this metric does not
/// count engine or connection opens. The first observation is not a change.
static DB_IDENTITY_CHANGE_COUNT: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Number of DB identity changes observed between successful requests since
/// process start.
pub fn db_identity_change_count() -> u64 {
    DB_IDENTITY_CHANGE_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Compatibility alias for the former cached-engine diagnostic name.
#[doc(hidden)]
pub fn reopen_count() -> u64 {
    db_identity_change_count()
}

/// How [`McpServer::run_until_adoption`] ended.
pub enum RunUntilAdoption<R> {
    Eof,
    Adopted {
        project_root: PathBuf,
        /// The handshake this loop answered, for the server that takes the
        /// session over to read first ([`AnsweredHandshake::hand_over`]).
        handshake: AnsweredHandshake,
        reader: R,
    },
    /// Before any `initialize`, a request opened MCP 2026-07-28's inline
    /// lifecycle: `server/discover`, or a request that names its protocol
    /// version in `_meta`. `first_line` is that request, unanswered;
    /// [`McpServer::serve_inline`] serves it and the rest of the session.
    Inline {
        first_line: String,
        reader: R,
    },
}

/// Holds the default project path and per-path DB identities used to observe
/// replacements (#925). Every request opens and drops its own engine.
pub struct McpServer {
    default_project: Option<PathBuf>,
    cwd: Option<PathBuf>,
    observed_identities: HashMap<PathBuf, ObservedDbIdentity>,
    workspace_roots: WorkspaceRoots,
    root_discovery: ServerRootDiscovery,
    no_roots: bool,
    project_services: Option<ProjectServiceBroker>,
    /// The session has answered an `initialize`: it is in the initialize
    /// lifecycle, and stays with this loop.
    saw_initialize: bool,
    /// The `initialize` handshake this loop answered, kept for the server an
    /// adoption hands the session to.
    handshake: AnsweredHandshake,
    /// The `clientInfo.name` of the `initialize` this loop answered: it picks
    /// the text the session's `tools/list` answers describe the tools with.
    client_name: Option<String>,
    /// How the engines this loop opens explore, when not the process's
    /// ([`Self::with_explore_settings`]).
    explore_settings: Option<crate::ExploreSettings>,
    /// What this session found between the folders its calls named and the
    /// index roots that answered them ([`crate::git_boundary`]).
    boundaries: std::sync::Arc<crate::git_boundary::BoundaryCache>,
    /// The folder the session started in ([`Self::started_in`]).
    start_path: Option<PathBuf>,
    /// The `--path` the server was started with ([`Self::pinned_by_path`]).
    pin: Option<Pin>,
    /// The default project refused at startup, whose stderr notice
    /// [`Self::run_until_adoption`] gives once it knows whether the server
    /// is pinned.
    startup_refusal: Option<codegraph_core::root_guard::Refused>,
}

impl McpServer {
    pub fn new(default_project: Option<PathBuf>) -> Self {
        Self::new_with_project_services(default_project, None)
    }

    pub fn new_with_project_services(
        default_project: Option<PathBuf>,
        project_services: Option<ProjectServiceBroker>,
    ) -> Self {
        Self::with_cwd(
            default_project,
            std::env::current_dir().ok(),
            false,
            project_services,
        )
    }

    fn with_cwd(
        default_project: Option<PathBuf>,
        cwd: Option<PathBuf>,
        use_cwd_for_discovery: bool,
        project_services: Option<ProjectServiceBroker>,
    ) -> Self {
        let search_from = default_project
            .clone()
            .or_else(|| use_cwd_for_discovery.then(|| cwd.clone()).flatten());
        let mut root_discovery = ServerRootDiscovery::new(search_from);
        let mut resolved_default = default_project;
        let mut startup_refusal = None;
        if let Some(resolution) = root_discovery.startup_resolution() {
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
                // The notice waits for the loop, which knows whether the
                // server was started with `--path`.
                if root_discovery.refusal_notice(refused).is_some() {
                    startup_refusal = Some(refused.clone());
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
            default_project: resolved_default,
            cwd,
            observed_identities: HashMap::new(),
            workspace_roots: WorkspaceRoots::new(),
            root_discovery,
            no_roots: false,
            project_services,
            saw_initialize: false,
            handshake: AnsweredHandshake::default(),
            client_name: None,
            explore_settings: None,
            boundaries: std::sync::Arc::default(),
            start_path: None,
            pin: None,
            startup_refusal,
        }
    }

    /// Whether the default project is indexed (its `.codegraph/codegraph.db`
    /// exists). Tools are ALWAYS served now (#94 / colby #964); this only
    /// selects the `tools/list` schema variant — projectPath OPTIONAL when a
    /// default project is resolved, REQUIRED when none is (`hasDefaultCodeGraph`
    /// / `session.ts:222-231`).
    fn has_default_codegraph(&self) -> bool {
        has_indexed_default(self.default_project.as_deref())
    }

    fn retry_default_project(&mut self) -> Option<PathBuf> {
        if self.has_default_codegraph() {
            return None;
        }
        let resolution = self.root_discovery.retry_resolution()?;
        if let Some(notice) = self.root_discovery.scan_notice(&resolution) {
            eprintln!("{notice}");
        }
        let root = resolution.root?;
        let relative = root
            .strip_prefix(&resolution.search_from)
            .unwrap_or(&root)
            .display();
        eprintln!(
            "[CodeGraph MCP] Adopted newly indexed project {relative} from {} as the default project.",
            resolution.search_from.display()
        );
        self.default_project = Some(root.clone());
        Some(root)
    }

    /// Run the stdio loop until the broad-root daemon handoff adopts a project
    /// (or EOF). Reads `reader` line-by-line, writes one response line per
    /// request to `writer`. Notifications (no `id`) produce no output
    /// (`session.ts:118` gates every reply on `isRequest`). This is the ONE
    /// retained hand-rolled path: the broad-root→daemon handoff
    /// needs the raw reader back mid-session, which rmcp (owning its own read
    /// loop) cannot provide. All other serve paths go through the rmcp handler.
    ///
    /// The loop knows only the `initialize` lifecycle. A session that opens with
    /// the inline one instead ends it with [`RunUntilAdoption::Inline`], so the
    /// rmcp handler answers it as it answers a direct session.
    ///
    /// An adoption hands the session to a server for the adopted project,
    /// which waits for an `initialize`; the client sent its only one to this
    /// loop. [`RunUntilAdoption::Adopted`] therefore carries the handshake this
    /// loop answered, for that server to read first.
    pub fn run_until_adoption<R: BufRead, W: Write>(
        &mut self,
        mut reader: R,
        mut writer: W,
    ) -> anyhow::Result<RunUntilAdoption<R>> {
        if let Some(refused) = self.startup_refusal.take() {
            eprintln!("{}", default_refusal_notice(&refused, self.pin.is_some()));
        }
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line)? == 0 {
                return Ok(RunUntilAdoption::Eof);
            }
            if line.trim().is_empty() {
                continue;
            }
            if !self.saw_initialize && opens_inline_lifecycle(&line) {
                return Ok(RunUntilAdoption::Inline {
                    first_line: line,
                    reader,
                });
            }
            let handled = self.handle_line(&line);
            for response in handled.responses {
                let serialized = serde_json::to_string(&response)?;
                writeln!(writer, "{serialized}")?;
                writer.flush()?;
            }
            if let Some(project_root) = handled.adopted {
                return Ok(RunUntilAdoption::Adopted {
                    project_root,
                    handshake: std::mem::take(&mut self.handshake),
                    reader,
                });
            }
        }
    }

    /// Parse + dispatch one line. Returns `Some(response)` for a request,
    /// `None` for a notification or unparseable notification.
    fn handle_line(&mut self, line: &str) -> HandledLine {
        let value: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => {
                // `transport.ts:167-171`: parse error with a null id.
                return HandledLine::responses(vec![json_response(JsonRpcResponse::error(
                    Value::Null,
                    error_codes::PARSE_ERROR,
                    "Parse error: invalid JSON",
                ))]);
            }
        };

        if value.get("method").is_none() {
            return HandledLine {
                responses: Vec::new(),
                adopted: self.handle_response(&value),
            };
        }

        let req: JsonRpcRequest = match serde_json::from_value(value) {
            Ok(r) => r,
            Err(_) => {
                return HandledLine::responses(vec![json_response(JsonRpcResponse::error(
                    Value::Null,
                    error_codes::INVALID_REQUEST,
                    "Invalid Request",
                ))]);
            }
        };
        // The handshake a server that takes the session over reads again.
        match (req.method.as_str(), &req.id) {
            ("initialize", Some(id)) => self.handshake.record_initialize(line, id.clone()),
            ("initialized" | "notifications/initialized", None) => {
                self.handshake.record_initialized(line);
            }
            _ => {}
        }
        let (responses, adopted) = self.dispatch_to_responses(&req);
        HandledLine { responses, adopted }
    }

    fn dispatch_to_responses(&mut self, req: &JsonRpcRequest) -> (Vec<Value>, Option<PathBuf>) {
        let id = req.id.clone();
        match self.dispatch(req) {
            Dispatch::Reply(value) => (
                id.map(|id| vec![json_response(JsonRpcResponse::result(id, value))])
                    .unwrap_or_default(),
                None,
            ),
            Dispatch::ReplyWithAdoption { reply, adopted } => (
                id.map(|id| vec![json_response(JsonRpcResponse::result(id, reply))])
                    .unwrap_or_default(),
                Some(adopted),
            ),
            Dispatch::ReplyAndRequest { reply, request } => (
                id.map(|id| vec![json_response(JsonRpcResponse::result(id, reply)), request])
                    .unwrap_or_default(),
                None,
            ),
            Dispatch::Err(code, msg) => (
                id.map(|id| vec![json_response(JsonRpcResponse::error(id, code, msg))])
                    .unwrap_or_default(),
                None,
            ),
            Dispatch::Notification => (Vec::new(), None),
        }
    }

    /// Method dispatch, mirroring `session.ts:119-156`.
    fn dispatch(&mut self, req: &JsonRpcRequest) -> Dispatch {
        let is_request = req.id.is_some();
        match req.method.as_str() {
            "initialize" if is_request => {
                self.saw_initialize = true;
                self.client_name = req
                    .params
                    .as_ref()
                    .and_then(|params| params.get("clientInfo"))
                    .and_then(|client| client.get("name"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let reply = initialize_result_for(
                    req.params
                        .as_ref()
                        .and_then(|params| params.get("protocolVersion"))
                        .and_then(Value::as_str),
                    self.client_name.as_deref(),
                );
                if self.no_roots {
                    return Dispatch::Reply(reply);
                }
                let cwd = self.cwd.clone();
                let old_default = self.default_project.clone();
                if let Some(adopted) = self.workspace_roots.adopt_from_initialize(
                    &mut self.default_project,
                    cwd.as_deref(),
                    req.params.as_ref(),
                ) {
                    self.root_discovery.clear_candidates();
                    self.debug_roots_adopted(&adopted, old_default.as_deref());
                    return Dispatch::ReplyWithAdoption { reply, adopted };
                }
                self.note_refused_client_root();
                if self.workspace_roots.should_request_roots(
                    self.default_project.as_ref(),
                    cwd.as_deref(),
                    req.params.as_ref(),
                ) {
                    self.workspace_roots.mark_roots_list_requested();
                    Dispatch::ReplyAndRequest {
                        reply,
                        request: roots_list_request(),
                    }
                } else {
                    Dispatch::Reply(reply)
                }
            }
            "initialized" => Dispatch::Notification,
            "notifications/initialized" => Dispatch::Notification,
            "tools/list" if is_request => {
                let adopted = self.retry_default_project();
                let reply = json!({
                    // tools/list ALWAYS exposes the visible tool surface (#94 /
                    // colby #964, PR#966). When a default project is resolved,
                    // projectPath stays OPTIONAL (byte-identical to the golden).
                    // When none is resolved (roots-less client, unindexed cwd),
                    // the SAME tools are listed with projectPath marked required
                    // (#993, PR#1007) so the agent supplies it per call. This
                    // reverses the c450fd95 "empty list when unindexed" behavior.
                    // An OpenCode client reads the descriptions naming the tools
                    // the way OpenCode lists them.
                    // A server pinned by `--path` answers no `projectPath`
                    // it would otherwise need, so it never lists one as
                    // required.
                    "tools": tools_for_client(
                        if self.pin.is_some() || self.has_default_codegraph() {
                            schemas::visible_tool_definitions()
                        } else {
                            schemas::visible_tool_definitions_requiring_project_path()
                        },
                        self.client_name.as_deref(),
                    )
                });
                adopted.map_or(Dispatch::Reply(reply.clone()), |adopted| {
                    Dispatch::ReplyWithAdoption { reply, adopted }
                })
            }
            "tools/call" if is_request => self.handle_tools_call(req),
            "ping" if is_request => Dispatch::Reply(json!({})),
            "resources/list" if is_request => Dispatch::Reply(json!({ "resources": [] })),
            "resources/templates/list" if is_request => {
                Dispatch::Reply(json!({ "resourceTemplates": [] }))
            }
            "prompts/list" if is_request => Dispatch::Reply(json!({ "prompts": [] })),
            _ if is_request => Dispatch::Err(
                error_codes::METHOD_NOT_FOUND,
                format!("Method not found: {}", req.method),
            ),
            _ => Dispatch::Notification,
        }
    }

    fn handle_response(&mut self, response: &Value) -> Option<PathBuf> {
        let is_roots_response =
            response.get("id").and_then(Value::as_str) == Some(ROOTS_LIST_REQUEST_ID);
        if !is_roots_response {
            return None;
        }
        let cwd = self.cwd.clone();
        let old_default = self.default_project.clone();
        if let Some(adopted) = self.workspace_roots.adopt_from_roots_result(
            &mut self.default_project,
            cwd.as_deref(),
            response.get("result"),
        ) {
            self.root_discovery.clear_candidates();
            self.debug_roots_adopted(&adopted, old_default.as_deref());
            return Some(adopted);
        }
        self.note_refused_client_root();
        None
    }

    /// Say once on stderr that a workspace root from the client was refused,
    /// and remember it for a tool call without `projectPath`.
    fn note_refused_client_root(&mut self) {
        if let Some(refused) = self.workspace_roots.take_refused()
            && let Some(notice) = self.root_discovery.refuse_client_root(refused)
        {
            eprintln!("{notice}");
        }
    }

    fn debug_roots_adopted(&self, adopted: &Path, old_default: Option<&Path>) {
        let was = old_default.map_or_else(|| "none".to_string(), |p| p.display().to_string());
        tracing::debug!(
            adopted = %adopted.display(),
            was = %was,
            "roots: adopted workspace root"
        );
    }

    /// `handleToolsCall` (`session.ts:304-342` at upstream fd57eaaa). Validates
    /// the tool name and the arguments; a missing name, arguments that are not
    /// an object ([`tool_call_arguments`]) and an unknown name are each a
    /// JSON-RPC `-32602` error (NOT tool content), checked in that order.
    fn handle_tools_call(&mut self, req: &JsonRpcRequest) -> Dispatch {
        let params = req.params.clone().unwrap_or(Value::Null);
        let tool_name = match params.get("name").and_then(Value::as_str) {
            Some(n) => n.to_string(),
            None => {
                return Dispatch::Err(error_codes::INVALID_PARAMS, "Missing tool name".to_string());
            }
        };
        let Some(args) = tool_call_arguments(params.get("arguments")) else {
            return Dispatch::Err(
                error_codes::INVALID_PARAMS,
                TOOL_ARGUMENTS_NOT_OBJECT.to_string(),
            );
        };
        // `__panic__` is known only to test builds, as in the rmcp handler.
        let known = schemas::is_known_tool(&tool_name)
            || (cfg!(feature = "test-hooks") && tool_name == "__panic__");
        if !known {
            return Dispatch::Err(
                error_codes::INVALID_PARAMS,
                format!("Unknown tool: {tool_name}"),
            );
        }
        let args = Value::Object(args);

        // Every answer leaves through here, held to this process's answer cap
        // with whatever was put in front of it. The node id mode and the
        // viewer address are read at every call, so a value either cannot
        // use is reported at the first one.
        let options = crate::mcp_env::answer_options();
        let viewer_base = crate::mcp_env::viewer_base();
        let (result, adopted) = self.answer_tool_call(&tool_name, &args, &options, viewer_base);
        Self::reply_adopting(cap_answer(result, &tool_name, &options), adopted)
    }

    /// The answer to a call of the known tool `tool_name` with `args`, which
    /// [`Self::handle_tools_call`] then holds to the answer cap
    /// ([`cap_answer`]), and the project the call adopted when its answer
    /// hands the session over. `options` is how the engine answers, and an
    /// answer about the default project links into `viewer_base` too
    /// ([`crate::roots::about_default_project`]).
    fn answer_tool_call(
        &mut self,
        tool_name: &str,
        args: &Value,
        options: &AnswerOptions,
        viewer_base: Option<&'static str>,
    ) -> (ToolResult, Option<PathBuf>) {
        let raw_project = args.get("projectPath").and_then(Value::as_str);
        // A pinned server's project is its default one, so a call naming a
        // `projectPath` looks for it as well.
        let adopted = (raw_project.is_none() || self.pin.is_some())
            .then(|| self.retry_default_project())
            .flatten();
        // A server pinned by `--path` refuses a `projectPath` outside its
        // project before anything is asked about the folder.
        if let Some(refusal) = self.pin_refusal_for(raw_project, None) {
            return (refusal, adopted);
        }
        let resolved = self.resolve_project_arg(raw_project);
        tracing::debug!(
            "{}",
            format_tool_debug_line(
                tool_name,
                raw_project,
                resolved.resolved(),
                self.cwd.as_deref(),
                self.default_project.as_deref(),
            )
        );
        let (project_path, walked_from) = match resolved {
            crate::roots::ProjectArg::Resolved(p) => (p, None),
            crate::roots::ProjectArg::Walked { root, start } => (root, Some(start)),
            crate::roots::ProjectArg::InvalidConfig(detail) => {
                return (
                    ToolResult::error(crate::roots::invalid_config_message(&detail)),
                    None,
                );
            }
            crate::roots::ProjectArg::NotIndexed => {
                let message = not_indexed_message(
                    raw_project,
                    self.root_discovery.search_from(),
                    self.root_discovery.known_candidates(),
                    self.root_discovery.scan_truncated(),
                    self.pin.as_ref(),
                );
                let result = if raw_project.is_some() {
                    ToolResult::error(message)
                } else {
                    ToolResult::text(message)
                };
                return (result, None);
            }
            crate::roots::ProjectArg::Refused(refused) => {
                return (ToolResult::error(refusal_message(&refused)), None);
            }
            crate::roots::ProjectArg::DefaultRefused(refused) => {
                return (
                    ToolResult::text(default_refused_message(&refused, self.pin.is_some())),
                    None,
                );
            }
        };
        // The index that would answer is checked too: a nested project with
        // an index of its own is another project.
        if let Some(refusal) = self.pin_refusal_for(raw_project, Some(&project_path)) {
            return (refusal, adopted);
        }
        if raw_project.is_some()
            && let Some(project_services) = &self.project_services
            && let Err(error) = project_services.ensure(&project_path)
        {
            return (
                ToolResult::error(crate::roots::live_sync_failure_message(
                    &project_path,
                    &error,
                )),
                None,
            );
        }

        let engine = match self.engine_for(&project_path) {
            Ok(e) => e,
            Err(e) => {
                return (
                    ToolResult::error(crate::roots::open_failure_message(&project_path, &e)),
                    None,
                );
            }
        };

        let origin = crate::git_boundary::CallOrigin {
            raw_project: raw_project.map(str::to_owned),
            walked_from,
            session_start: self.start_path.clone(),
            boundaries: std::sync::Arc::clone(&self.boundaries),
        };
        if let Some(answer) = origin.answer_instead(&engine, &project_path) {
            return (answer, None);
        }
        let mut engine = engine;
        let mismatch = origin.worktree_mismatch(&engine, &project_path);
        engine.noting_worktree(mismatch);
        // The viewer shows the default project, so only an answer about it
        // links there.
        let viewer_base = viewer_base.filter(|_| {
            crate::roots::about_default_project(
                raw_project,
                &project_path,
                self.default_project.as_deref(),
            )
        });
        engine.answering(AnswerOptions {
            viewer_base,
            ..*options
        });

        // A tool that panics answers this call with an error and the session
        // goes on, as on the rmcp paths. Each call opens its own engine, so
        // nothing the panic left half-updated serves a later call.
        let result =
            std::panic::catch_unwind(AssertUnwindSafe(|| execute_tool(&engine, tool_name, args)))
                .unwrap_or_else(|_| ToolResult::error("tool handler panicked"));
        (result, adopted)
    }

    /// Resolve a caller's `projectPath` argument to an INDEXED project dir (one
    /// whose `.codegraph/codegraph.db` exists). A Zed agent may pass a bare
    /// directory NAME ("codegraph-rust") or a relative path rather than an
    /// absolute one; feeding that verbatim to [`Self::engine_for`] opens a
    /// non-existent db and silently returns empty results. This maps such inputs
    /// back to a real indexed project by trying candidates in priority order and
    /// returning the FIRST that is indexed:
    ///
    /// - `raw = Some`: the absolute `raw`; then `cwd.join(raw)`; then bare `raw`;
    ///   and — for the reported Zed case — the `default_project` when `raw`'s
    ///   final component equals `default_project`'s basename (agent passed the
    ///   NAME of the known indexed project).
    /// - `raw = None`: the `default_project` (existing behavior).
    ///
    /// A candidate that is a file stands for its folder, and when no candidate
    /// is indexed, the nearest indexed folder above one answers: a path inside
    /// a project is that project.
    ///
    /// Honesty rule: when `raw` is given but resolves to nothing, neither by
    /// itself, by its basename matching `default_project`, nor by an indexed
    /// folder above it, this yields `NotIndexed` rather than silently falling
    /// back to `default_project` — a genuinely wrong path must surface an
    /// error, not mask itself behind the default. An unsafe configured root
    /// yields `InvalidConfig` (the Failure-B fix), not a generic miss.
    /// Delegates to the shared [`crate::roots::resolve_project_arg`] so this
    /// front-end and the rmcp handler stay byte-identical.
    ///
    /// In a server pinned by `--path`, a relative `projectPath` is read
    /// against [`Pin::relative_base`] instead of the working directory, as
    /// the lexical check reads it.
    fn resolve_project_arg(&self, raw: Option<&str>) -> crate::roots::ProjectArg {
        if let Some(pin) = &self.pin {
            let default_project = self.default_project.as_deref();
            return crate::roots::resolve_project_arg_from(
                raw,
                crate::roots::RelativeBase::SessionStart(
                    pin.relative_base(pin_anchor(default_project)),
                ),
                default_project,
                self.root_discovery.default_refusal(),
            );
        }
        crate::roots::resolve_project_arg(
            raw,
            self.cwd.as_deref(),
            self.default_project.as_deref(),
            self.root_discovery.default_refusal(),
        )
    }

    /// The refusal a server pinned by `--path` gives a call whose
    /// `projectPath`, `raw`, did not name what it answers for
    /// ([`Pin::scope`]): before resolution, by the lexical check
    /// ([`pin_refusal`]); after it, when `resolved_root`, the index that
    /// would answer, is not that project ([`pin_admits`]), or the server has
    /// none.
    fn pin_refusal_for(
        &self,
        raw: Option<&str>,
        resolved_root: Option<&Path>,
    ) -> Option<ToolResult> {
        let (Some(pin), Some(raw)) = (&self.pin, raw) else {
            return None;
        };
        let scope = pin.scope(
            self.default_project.as_deref(),
            !self.root_discovery.known_candidates().is_empty(),
        );
        let refusal = match resolved_root {
            None => pin_refusal(pin, scope, raw),
            Some(root) => match scope {
                PinScope::Project(anchor) if pin_admits(anchor, root) => None,
                _ => Some(pin_refusal_message(pin, scope, raw)),
            },
        };
        refusal.map(ToolResult::error)
    }

    /// `result` as this call's reply, handing the session over when the
    /// call adopted a project.
    fn reply_adopting(result: ToolResult, adopted: Option<PathBuf>) -> Dispatch {
        let reply = serde_json::to_value(result).expect("ToolResult serializes");
        adopted.map_or(Dispatch::Reply(reply.clone()), |adopted| {
            Dispatch::ReplyWithAdoption { reply, adopted }
        })
    }

    /// This server, started with `--path` `folder`, as given and made
    /// absolute: a `projectPath` is answered only when it names the project
    /// the session answers for ([`crate::roots::pin_refusal`]), and a
    /// session this loop hands to the rmcp handler keeps the pin. `None`
    /// changes nothing.
    #[must_use]
    pub fn pinned_by_path(mut self, folder: Option<PathBuf>) -> Self {
        if let Some(folder) = folder {
            self.root_discovery.pin();
            self.pin = Some(Pin::new(folder));
        }
        self
    }

    /// This server, for a session that started in `start`, the folder its
    /// default project was resolved from, as
    /// [`crate::rmcp_handler::CodeGraphHandler::started_in`]; a session this
    /// loop hands to the rmcp handler keeps it.
    #[must_use]
    pub fn started_in(mut self, start: Option<PathBuf>) -> Self {
        self.start_path =
            start.filter(|start| codegraph_core::root_guard::sensitive_refusal(start).is_none());
        self
    }

    /// This server with every engine its own loop opens exploring by
    /// `settings` rather than by the process's: how a test turns the
    /// one-symbol answer off without the environment, which the tests of one
    /// process share. A session this loop hands to the rmcp handler
    /// ([`Self::serve_inline`]) or to an adopted project's server explores by
    /// the process's settings.
    #[must_use]
    pub fn with_explore_settings(mut self, settings: crate::ExploreSettings) -> Self {
        self.explore_settings = Some(settings);
        self
    }

    /// Open one request-scoped engine and update the #925 identity-change
    /// observation. No SQLite handle or lease is cached.
    fn engine_for(&mut self, project_path: &PathBuf) -> anyhow::Result<CodeGraphEngine> {
        // A resolvable configured root yields its DB path. An invalid one is
        // already rejected upstream by `roots::resolve_project_arg`, which carries
        // the stable `IndexPaths` diagnostic to the caller before a tool call ever
        // reaches here; this arm is the defensive backstop for an unresolved DB
        // path (e.g. a non-tool-call caller), so it fails closed rather than
        // reconstructing a default namespace.
        let db_path = db_path_for(project_path).ok_or_else(|| {
            anyhow::anyhow!(
                "invalid CODEGRAPH_DIR configuration for project {}",
                project_path.display()
            )
        })?;
        let previous = self
            .observed_identities
            .get(project_path)
            .map(|observed| observed.0);
        let mut engine = CodeGraphEngine::open(project_path)?;
        if let Some(settings) = self.explore_settings {
            engine = engine.with_explore_settings(settings);
        }
        let identity = DbIdentity::read(&db_path).ok_or_else(|| {
            anyhow::anyhow!("database vanished after open at {}", db_path.display())
        })?;
        if previous.is_some_and(|recorded| recorded != identity) {
            DB_IDENTITY_CHANGE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        self.observed_identities
            .insert(project_path.clone(), ObservedDbIdentity(identity));
        Ok(engine)
    }

    /// Backward-compatible diagnostic seam. There are no cached handles to close;
    /// this forgets DB identity observations so the next request establishes a
    /// new baseline without reporting a synthetic identity change.
    #[doc(hidden)]
    pub fn close_cached_handles(&mut self) {
        self.observed_identities.clear();
    }

    /// Serve a session [`Self::run_until_adoption`] ended with
    /// [`RunUntilAdoption::Inline`]: `first_line`, then the rest of `reader`,
    /// through the rmcp handler a direct session uses, until EOF. The handler
    /// takes this server's default project, cwd, root discovery and
    /// explicit-`projectPath` services, so nothing is resolved or started anew.
    pub fn serve_inline<R, W>(self, first_line: String, reader: R, writer: W) -> anyhow::Result<()>
    where
        R: BufRead + Send + 'static,
        W: Write + Send + 'static,
    {
        let handler = crate::rmcp_handler::CodeGraphHandler::from_hand_rolled(
            self.default_project,
            self.cwd,
            self.no_roots,
            self.root_discovery,
            self.project_services,
        )
        .started_in(self.start_path)
        .with_pin(self.pin);
        let reader = std::io::BufReader::new(std::io::Read::chain(
            std::io::Cursor::new(first_line.into_bytes()),
            reader,
        ));
        crate::rmcp_session::serve_handler_blocking(handler, reader, writer)
    }

    /// Test/diagnostic only: the currently adopted default project path.
    #[doc(hidden)]
    pub fn default_project(&self) -> Option<&std::path::Path> {
        self.default_project.as_deref()
    }

    /// Test-only: construct with an explicit cwd instead of `current_dir()`, so
    /// the roots-adoption `default == cwd` discriminator is exercised without
    /// mutating the process-global working directory.
    #[doc(hidden)]
    pub fn new_with_cwd(default_project: Option<PathBuf>, cwd: Option<PathBuf>) -> Self {
        Self::with_cwd(default_project, cwd, true, None)
    }
}

enum Dispatch {
    Reply(Value),
    ReplyWithAdoption { reply: Value, adopted: PathBuf },
    ReplyAndRequest { reply: Value, request: Value },
    Err(i64, String),
    Notification,
}

struct HandledLine {
    responses: Vec<Value>,
    adopted: Option<PathBuf>,
}

impl HandledLine {
    fn responses(responses: Vec<Value>) -> Self {
        Self {
            responses,
            adopted: None,
        }
    }
}

/// Whether `line` is a request that opens MCP 2026-07-28's inline lifecycle:
/// `server/discover`, or any other request but `initialize` that names its
/// protocol version in `_meta`.
fn opens_inline_lifecycle(line: &str) -> bool {
    let Ok(request) = serde_json::from_str::<Value>(line) else {
        return false;
    };
    if request.get("id").is_none() {
        return false;
    }
    match request.get("method").and_then(Value::as_str) {
        Some("server/discover") => true,
        Some("initialize") | None => false,
        Some(_) => crate::rmcp_handler::request_declares_protocol_version(&request),
    }
}

/// Run one tool call on its request-scoped engine.
fn execute_tool(engine: &CodeGraphEngine, tool_name: &str, args: &Value) -> ToolResult {
    #[cfg(feature = "test-hooks")]
    if tool_name == PANIC_TOOL {
        panic!("simulated tool handler panic (hand-rolled server test)");
    }
    engine.execute(tool_name, args)
}

fn json_response(response: JsonRpcResponse) -> Value {
    match serde_json::to_value(response) {
        Ok(value) => value,
        Err(err) => json!({
            "jsonrpc": "2.0",
            "id": null,
            "error": {
                "code": error_codes::INTERNAL_ERROR,
                "message": format!("Internal error: failed to serialize response: {err}"),
            },
        }),
    }
}

/// [`initialize_result`] for an `initialize` from a client named `client`
/// asking for `requested`: the `protocolVersion` that request negotiates with
/// the rmcp handler ([`crate::rmcp_handler::negotiated_initialize_version`])
/// and the instructions that client gets
/// ([`crate::instructions::instructions_for_client`]). The hand-rolled server
/// answers with it, and so does the daemon proxy on the direct server's
/// behalf.
pub fn initialize_result_for(requested: Option<&str>, client: Option<&str>) -> Value {
    let mut result = initialize_result();
    result["protocolVersion"] = json!(crate::rmcp_handler::negotiated_initialize_version(
        requested
    ));
    result["instructions"] = json!(instructions_for_client(client));
    result
}

/// The `initialize` result (`session.ts:182-187`); its `serverInfo` is the
/// rmcp handler's (`server_info`).
pub fn initialize_result() -> Value {
    // NB: `roots` is a CLIENT capability (MCP spec) — never declared here.
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": { "tools": {} },
        "serverInfo": server_info(),
        "instructions": server_instructions(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roots::format_subproject_candidates;
    use crate::server_info::SERVER_NAME;
    use std::io::{Cursor, Read};
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempProject {
        path: PathBuf,
    }

    impl Drop for TempProject {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    impl TempProject {
        fn path(&self) -> &std::path::Path {
            &self.path
        }
    }

    fn indexed_project(tag: &str) -> TempProject {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("cg-mcp-init-{tag}-{}-{seq}", std::process::id()));
        crate::roots::write_index_fixture(&path, b"placeholder");
        TempProject { path }
    }

    fn workspace(tag: &str) -> TempProject {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "cg-mcp-workspace-{tag}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(path.join(".git")).unwrap();
        TempProject { path }
    }

    fn indexed_child(workspace: &TempProject, name: &str) -> PathBuf {
        let child = workspace.path().join(name);
        crate::roots::write_index_fixture(&child, b"placeholder");
        child
    }

    /// Drive one `initialize` frame through the retained `run_until_adoption`
    /// loop and capture every response line. `initialize` never adopts (adoption
    /// only fires on a roots/list RESPONSE), so the loop runs to EOF.
    fn run_initialize_capture(server: &mut McpServer, params: Value) -> Vec<Value> {
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": params,
        });
        let line = format!("{request}\n");
        let mut out = Vec::new();
        server
            .run_until_adoption(Cursor::new(line.into_bytes()), Cursor::new(&mut out))
            .unwrap();
        parse_json_lines(&out)
    }

    /// Feed a roots/list RESPONSE line through `run_until_adoption`; an indexed
    /// root adopts (returns `Adopted`), an all-unindexed set runs to `Eof`.
    /// Either way a JSON-RPC response produces no reply line.
    fn run_roots_list_response(server: &mut McpServer, roots: Value) {
        let response = json!({
            "jsonrpc": "2.0",
            "id": ROOTS_LIST_REQUEST_ID,
            "result": { "roots": roots },
        });
        let line = format!("{response}\n");
        let mut out = Vec::new();
        server
            .run_until_adoption(Cursor::new(line.into_bytes()), Cursor::new(&mut out))
            .unwrap();
        assert!(out.is_empty(), "JSON-RPC responses produce no reply");
    }

    fn parse_json_lines(bytes: &[u8]) -> Vec<Value> {
        String::from_utf8_lossy(bytes)
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn handwritten_stdio_adopts_single_indexed_subproject() {
        let workspace = workspace("single-child");
        let child = indexed_child(&workspace, "service-a");

        let mut server = McpServer::new_with_cwd(
            Some(workspace.path().to_path_buf()),
            Some(workspace.path().to_path_buf()),
        );
        // Construction, which precedes the `initialize` answer, walks upward
        // only; the downward scan runs on the first retry, which `tools/list`
        // and every tool call make.
        assert_eq!(server.default_project(), Some(workspace.path()));
        server.retry_default_project();

        assert_eq!(server.default_project(), Some(child.as_path()));
    }

    #[test]
    fn handwritten_stdio_keeps_ambiguous_children_explicit() {
        let workspace = workspace("ambiguous");
        let a = indexed_child(&workspace, "service-a");
        let b = indexed_child(&workspace, "service-b");
        let mut server = McpServer::new_with_cwd(
            Some(workspace.path().to_path_buf()),
            Some(workspace.path().to_path_buf()),
        );
        server.retry_default_project();

        assert_eq!(server.default_project(), Some(workspace.path()));
        assert_eq!(
            server
                .resolve_project_arg(Some(a.to_str().unwrap()))
                .resolved(),
            Some(a.as_path())
        );
        assert_eq!(
            format_subproject_candidates(
                server.root_discovery.search_from(),
                server.root_discovery.known_candidates()
            ),
            "service-a, service-b"
        );
        assert!(b.exists());
    }

    #[test]
    fn initialize_requests_roots_when_client_supports_roots_and_default_is_absent() {
        let mut server = McpServer::new(None);
        let responses = run_initialize_capture(
            &mut server,
            json!({ "capabilities": { "roots": { "listChanged": true } } }),
        );
        assert_eq!(responses.len(), 2);
        assert_eq!(responses[0]["id"], json!(1));
        assert_eq!(
            responses[0]["result"]["serverInfo"]["name"],
            json!(SERVER_NAME)
        );
        assert_eq!(responses[1]["id"], json!(ROOTS_LIST_REQUEST_ID));
        assert_eq!(responses[1]["method"], json!("roots/list"));
    }

    #[test]
    fn roots_list_response_adopts_first_indexed_workspace() {
        let project = indexed_project("roots-list");
        let unindexed = std::env::temp_dir().join("cg-mcp-roots-unindexed-never");
        let mut server = McpServer::new(None);
        let _ = run_initialize_capture(
            &mut server,
            json!({ "capabilities": { "roots": { "listChanged": true } } }),
        );

        run_roots_list_response(
            &mut server,
            json!([
                { "uri": format!("file://{}", unindexed.display()), "name": "empty" },
                { "uri": format!("file://{}", project.path().display()), "name": "proj" }
            ]),
        );

        assert_eq!(server.default_project(), Some(project.path()));
    }

    #[test]
    fn roots_list_adoption_returns_remaining_reader_for_proxy_handoff() {
        let project = indexed_project("handoff");
        let response = json!({
            "jsonrpc": "2.0",
            "id": ROOTS_LIST_REQUEST_ID,
            "result": {
                "roots": [{ "uri": format!("file://{}", project.path().display()), "name": "proj" }]
            },
        });
        let next = json!({ "jsonrpc": "2.0", "id": 99, "method": "tools/list" });
        let input = format!("{response}\n{next}\n");
        let mut out = Vec::new();
        let mut server = McpServer::new(None);

        let outcome = server
            .run_until_adoption(Cursor::new(input.into_bytes()), Cursor::new(&mut out))
            .unwrap();

        assert!(out.is_empty(), "roots/list responses are client replies");
        let RunUntilAdoption::Adopted {
            project_root,
            mut reader,
            ..
        } = outcome
        else {
            panic!("indexed roots/list response must stop the loop for handoff");
        };
        assert_eq!(project_root, project.path());

        let mut remaining = String::new();
        reader.read_to_string(&mut remaining).unwrap();
        assert_eq!(remaining, format!("{next}\n"));
    }

    /// What the server that takes the session over reads, and which of the
    /// lines it writes (`written`) reach the client.
    fn handed_over(
        handshake: AnsweredHandshake,
        reader: impl BufRead,
        written: &[Value],
    ) -> (String, Vec<Value>) {
        let mut out = Vec::new();
        let (mut reader, mut writer) = handshake.hand_over(reader, &mut out);
        let mut input = String::new();
        reader.read_to_string(&mut input).unwrap();
        for line in written {
            writeln!(writer, "{line}").unwrap();
        }
        drop(writer);
        (input, parse_json_lines(&out))
    }

    /// An `initialize` that names an indexed project adopts it at once. The
    /// server that takes the session over reads that request before the rest
    /// of the input, and its reply to it does not reach the client, which was
    /// answered here.
    #[test]
    fn an_initialize_adoption_hands_over_the_answered_request() {
        let project = indexed_project("handover-initialize");
        let initialize = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "rootUri": format!("file://{}", project.path().display()) }
        });
        let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
        let mut server = McpServer::new(None);

        let (out, outcome) = run_lines(
            &mut server,
            &[initialize.clone(), initialized.clone(), list.clone()],
        );

        assert_eq!(
            out.len(),
            1,
            "only the initialize is answered here: {out:?}"
        );
        assert_eq!(out[0]["id"], json!(1));
        let RunUntilAdoption::Adopted {
            project_root,
            handshake,
            reader,
        } = outcome
        else {
            panic!("an indexed rootUri must stop the loop for the handover");
        };
        assert_eq!(project_root, project.path());
        let reply = json!({ "jsonrpc": "2.0", "id": 1, "result": {} });
        let answer = json!({ "jsonrpc": "2.0", "id": 2, "result": { "tools": [] } });
        let (input, output) = handed_over(handshake, reader, &[reply, answer.clone()]);
        assert_eq!(input, format!("{initialize}\n{initialized}\n{list}\n"));
        assert_eq!(output, vec![answer]);
    }

    /// A `roots/list` answer adopts once the client finished its handshake:
    /// the `initialize` and the initialized notification are handed over, and
    /// a request this loop answered in between is not.
    #[test]
    fn a_roots_list_adoption_hands_over_the_whole_handshake() {
        let project = indexed_project("handover-roots");
        let initialize = json!({
            "jsonrpc": "2.0",
            "id": "init",
            "method": "initialize",
            "params": { "capabilities": { "roots": { "listChanged": true } } }
        });
        let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        let ping = json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" });
        let roots = json!({
            "jsonrpc": "2.0",
            "id": ROOTS_LIST_REQUEST_ID,
            "result": {
                "roots": [{ "uri": format!("file://{}", project.path().display()), "name": "p" }]
            }
        });
        let list = json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" });
        let mut server = McpServer::new(None);

        let (out, outcome) = run_lines(
            &mut server,
            &[
                initialize.clone(),
                initialized.clone(),
                ping,
                roots,
                list.clone(),
            ],
        );

        // The initialize reply, this loop's roots/list request, the ping reply.
        let written: Vec<&Value> = out.iter().map(|line| &line["id"]).collect();
        assert_eq!(
            written,
            [&json!("init"), &json!(ROOTS_LIST_REQUEST_ID), &json!(2)]
        );
        let RunUntilAdoption::Adopted {
            handshake, reader, ..
        } = outcome
        else {
            panic!("an indexed roots/list answer must stop the loop for the handover");
        };
        let reply = json!({ "jsonrpc": "2.0", "id": "init", "result": {} });
        let (input, output) = handed_over(handshake, reader, &[reply.clone(), reply.clone()]);
        assert_eq!(input, format!("{initialize}\n{initialized}\n{list}\n"));
        assert_eq!(
            output,
            vec![reply],
            "only the first reply to the initialize is dropped"
        );
    }

    #[test]
    fn initialize_with_no_params_returns_standard_result_without_panic() {
        let request = json!({ "jsonrpc": "2.0", "id": 7, "method": "initialize" });
        let line = format!("{request}\n");
        let mut out = Vec::new();
        let mut server = McpServer::new(None);
        server
            .run_until_adoption(Cursor::new(line.into_bytes()), Cursor::new(&mut out))
            .unwrap();
        let response: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(response["id"], json!(7));
        assert_eq!(response["result"]["serverInfo"]["name"], json!(SERVER_NAME));
        assert_eq!(server.default_project(), None);
    }

    // === projectPath resolution robustness (Zed bare-name fix) ==============

    /// Case 1: a BARE BASENAME projectPath (e.g. "mini") whose final component
    /// matches the basename of an indexed `default_project` resolves to that
    /// default_project. This is the exact Zed-agent case: the client passes the
    /// project NAME, not an absolute path.
    #[test]
    fn resolve_bare_basename_matching_default_resolves_to_default() {
        let project = indexed_project("basename");
        let name = project
            .path()
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap()
            .to_string();
        // cwd deliberately elsewhere so ONLY the basename-match path can win.
        let cwd = std::env::temp_dir().join("cg-mcp-basename-cwd-elsewhere");
        let server = McpServer::new_with_cwd(Some(project.path().to_path_buf()), Some(cwd));
        assert_eq!(
            server.resolve_project_arg(Some(&name)).resolved(),
            Some(project.path()),
        );
    }

    /// Case 2: a RELATIVE projectPath that joins with cwd to an indexed project
    /// resolves via the cwd-join candidate.
    #[test]
    fn resolve_relative_path_joined_with_cwd_resolves() {
        let project = indexed_project("relative");
        // cwd = parent, raw = the project's dir name → cwd.join(raw) == project.
        let parent = project.path().parent().unwrap().to_path_buf();
        let name = project.path().file_name().and_then(|s| s.to_str()).unwrap();
        // default_project unset so ONLY the cwd-join candidate can resolve.
        let server = McpServer::new_with_cwd(None, Some(parent));
        assert_eq!(
            server.resolve_project_arg(Some(name)).resolved(),
            Some(project.path()),
        );
    }

    /// Case 3: an ABSOLUTE indexed projectPath resolves unchanged.
    #[test]
    fn resolve_absolute_indexed_path_resolves() {
        let project = indexed_project("absolute");
        let raw = project.path().display().to_string();
        let server = McpServer::new_with_cwd(None, None);
        assert_eq!(
            server.resolve_project_arg(Some(&raw)).resolved(),
            Some(project.path()),
        );
    }

    /// Case 4: a bogus name matching NOTHING and != default_project's basename
    /// resolves to None (→ the caller emits the actionable error, NOT a silent
    /// default_project fallback). The path as given is read against this
    /// process's current folder, as upstream's `path.resolve` reads it, so an
    /// index above that folder (a checkout indexed locally) may answer it;
    /// the default project never does.
    #[test]
    fn resolve_bogus_name_does_not_fall_back_to_default() {
        let project = indexed_project("honest-default");
        let cwd = std::env::temp_dir().join("cg-mcp-bogus-cwd-elsewhere");
        let server = McpServer::new_with_cwd(Some(project.path().to_path_buf()), Some(cwd));
        let resolved = server.resolve_project_arg(Some("definitely-not-a-real-project-xyz"));
        if let Some(root) = resolved.resolved() {
            let here = std::env::current_dir().unwrap();
            assert_ne!(root, project.path());
            assert!(here.starts_with(root), "{root:?} is not above {here:?}");
        }
    }

    /// Case 5: no projectPath + an indexed default_project resolves to the
    /// default (regression: existing behavior preserved).
    #[test]
    fn resolve_none_falls_back_to_indexed_default() {
        let project = indexed_project("none-default");
        let server = McpServer::new_with_cwd(Some(project.path().to_path_buf()), None);
        assert_eq!(
            server.resolve_project_arg(None).resolved(),
            Some(project.path()),
        );
    }

    /// Guard: an unindexed default_project with raw=None resolves to None (no
    /// phantom project). Complements case 5.
    #[test]
    fn resolve_none_with_unindexed_default_resolves_none() {
        let dir = std::env::temp_dir().join(format!(
            "cg-mcp-unidx-default-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let server = McpServer::new_with_cwd(Some(dir.clone()), None);
        assert_eq!(server.resolve_project_arg(None).resolved(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn one_line(server: &mut McpServer, request: Value) -> Vec<Value> {
        let line = format!("{request}\n");
        let mut out = Vec::new();
        server
            .run_until_adoption(Cursor::new(line.into_bytes()), Cursor::new(&mut out))
            .unwrap();
        parse_json_lines(&out)
    }

    /// A server pinned by `--path` reads a relative `projectPath` against
    /// its project, not its working directory, refuses another project and a
    /// nested project with an index of its own alike, and lists
    /// `projectPath` as optional.
    #[test]
    fn a_pinned_server_answers_only_for_its_project() {
        let pinned = indexed_project("pin-server");
        let nested = indexed_child(&pinned, "inner");
        let other = indexed_project("pin-server-other");
        let elsewhere = workspace("pin-server-cwd");
        let new = || {
            McpServer::new_with_cwd(
                Some(pinned.path().to_path_buf()),
                Some(elsewhere.path.clone()),
            )
            .pinned_by_path(Some(pinned.path().to_path_buf()))
        };
        let resolved = new().resolve_project_arg(Some("src"));
        assert!(
            matches!(&resolved, crate::roots::ProjectArg::Walked { root, .. } if root == pinned.path()),
            "{resolved:?}"
        );
        let call = |raw: &str| {
            let out = one_line(
                &mut new(),
                json!({
                    "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                    "params": { "name": "codegraph_search", "arguments": { "query": "x", "projectPath": raw } }
                }),
            );
            out[0]["result"].clone()
        };
        for raw in [
            other.path().to_str().unwrap(),
            nested.to_str().unwrap(),
            "../elsewhere",
        ] {
            let result = call(raw);
            assert_eq!(result["isError"], json!(true), "{raw}: {result}");
            assert_eq!(
                result["content"][0]["text"],
                json!(format!(
                    "Error: {}",
                    crate::roots::pin_refusal_message(
                        &Pin::new(pinned.path().to_path_buf()),
                        PinScope::Project(pinned.path()),
                        raw
                    )
                )),
                "{raw}"
            );
        }
        let empty = workspace("pin-server-empty");
        let mut server = McpServer::new_with_cwd(Some(empty.path.clone()), None)
            .pinned_by_path(Some(empty.path.clone()));
        let listed = one_line(
            &mut server,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
        );
        let search = listed[0]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "codegraph_search")
            .unwrap()
            .clone();
        assert_eq!(
            search["inputSchema"]["required"],
            json!(["query"]),
            "{search}"
        );
    }

    #[test]
    fn ping_request_replies_empty_object() {
        let mut server = McpServer::new(None);
        let out = one_line(
            &mut server,
            json!({ "jsonrpc": "2.0", "id": 5, "method": "ping" }),
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["id"], json!(5));
        assert_eq!(out[0]["result"], json!({}));
    }

    #[test]
    fn resources_list_replies_empty_array() {
        let mut server = McpServer::new(None);
        let out = one_line(
            &mut server,
            json!({ "jsonrpc": "2.0", "id": 6, "method": "resources/list" }),
        );
        assert_eq!(out[0]["result"], json!({ "resources": [] }));
    }

    #[test]
    fn resources_templates_list_replies_empty_array() {
        let mut server = McpServer::new(None);
        let out = one_line(
            &mut server,
            json!({ "jsonrpc": "2.0", "id": 7, "method": "resources/templates/list" }),
        );
        assert_eq!(out[0]["result"], json!({ "resourceTemplates": [] }));
    }

    #[test]
    fn prompts_list_replies_empty_array() {
        let mut server = McpServer::new(None);
        let out = one_line(
            &mut server,
            json!({ "jsonrpc": "2.0", "id": 8, "method": "prompts/list" }),
        );
        assert_eq!(out[0]["result"], json!({ "prompts": [] }));
    }

    #[test]
    fn unknown_method_request_yields_method_not_found() {
        let mut server = McpServer::new(None);
        let out = one_line(
            &mut server,
            json!({ "jsonrpc": "2.0", "id": 9, "method": "does/not/exist" }),
        );
        assert_eq!(
            out[0]["error"]["code"],
            json!(error_codes::METHOD_NOT_FOUND)
        );
        assert!(
            out[0]["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Method not found"),
            "message should name the method"
        );
    }

    #[test]
    fn notification_without_id_produces_no_response() {
        let mut server = McpServer::new(None);
        let out = one_line(
            &mut server,
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        );
        assert!(out.is_empty(), "notification produces no output");
    }

    #[test]
    fn initialized_notification_is_swallowed() {
        let mut server = McpServer::new(None);
        let out = one_line(
            &mut server,
            json!({ "jsonrpc": "2.0", "method": "initialized" }),
        );
        assert!(out.is_empty());
    }

    #[test]
    fn unknown_notification_without_id_is_swallowed() {
        let mut server = McpServer::new(None);
        let out = one_line(
            &mut server,
            json!({ "jsonrpc": "2.0", "method": "some/random/notification" }),
        );
        assert!(out.is_empty());
    }

    #[test]
    fn parse_error_line_yields_minus_32700_with_null_id() {
        let mut server = McpServer::new(None);
        let mut out = Vec::new();
        server
            .run_until_adoption(
                Cursor::new(b"{ this is not json\n".to_vec()),
                Cursor::new(&mut out),
            )
            .unwrap();
        let responses = parse_json_lines(&out);
        assert_eq!(responses[0]["id"], Value::Null);
        assert_eq!(
            responses[0]["error"]["code"],
            json!(error_codes::PARSE_ERROR)
        );
    }

    #[test]
    fn valid_json_missing_method_is_treated_as_response_not_request() {
        let mut server = McpServer::new(None);
        let out = one_line(
            &mut server,
            json!({ "jsonrpc": "2.0", "id": 42, "result": { "anything": true } }),
        );
        assert!(out.is_empty(), "a client response yields no reply line");
    }

    #[test]
    fn blank_lines_are_skipped_then_eof() {
        let mut server = McpServer::new(None);
        let mut out = Vec::new();
        let outcome = server
            .run_until_adoption(Cursor::new(b"\n   \n".to_vec()), Cursor::new(&mut out))
            .unwrap();
        assert!(matches!(outcome, RunUntilAdoption::Eof));
        assert!(out.is_empty(), "blank lines produce no output");
    }

    #[test]
    fn tools_call_missing_name_yields_invalid_params() {
        let mut server = McpServer::new(None);
        let out = one_line(
            &mut server,
            json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": { "arguments": {} }
            }),
        );
        assert_eq!(out[0]["error"]["code"], json!(error_codes::INVALID_PARAMS));
        assert_eq!(out[0]["error"]["message"], json!("Missing tool name"));
    }

    #[test]
    fn tools_call_unknown_tool_yields_invalid_params() {
        let mut server = McpServer::new(None);
        let out = one_line(
            &mut server,
            json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": { "name": "codegraph_not_a_tool", "arguments": {} }
            }),
        );
        assert_eq!(out[0]["error"]["code"], json!(error_codes::INVALID_PARAMS));
        assert!(
            out[0]["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Unknown tool: codegraph_not_a_tool")
        );
    }

    #[test]
    fn tools_call_without_a_default_returns_success_text() {
        let mut server = McpServer::new(None);
        let out = one_line(
            &mut server,
            json!({
                "jsonrpc": "2.0",
                "id": 13,
                "method": "tools/call",
                "params": { "name": "codegraph_search", "arguments": { "query": "x" } }
            }),
        );
        assert!(
            out[0]["error"].is_null(),
            "must be a Reply, not a JSON-RPC error"
        );
        assert!(
            out[0]["result"]["isError"].is_null(),
            "an absent default is guidance, not a failed explicit project selection"
        );
        let text = out[0]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("No indexed project resolved"),
            "unresolved (raw=None) message, got: {text}"
        );
        assert!(
            text.contains("offer to run `codegraph init .`")
                && text.contains("do not run it without the user's consent"),
            "the guidance offers init and asks for the user's consent (#269), got: {text}"
        );
    }

    #[test]
    fn tools_call_bogus_project_path_returns_actionable_error_result() {
        let mut server = McpServer::new(None);
        let out = one_line(
            &mut server,
            json!({
                "jsonrpc": "2.0",
                "id": 14,
                "method": "tools/call",
                "params": {
                    "name": "codegraph_search",
                    "arguments": { "query": "x", "projectPath": "/no/such/indexed/project/xyz" }
                }
            }),
        );
        assert_eq!(out[0]["result"]["isError"], json!(true));
        let text = out[0]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("No indexed project found for projectPath"),
            "raw-project message, got: {text}"
        );
        assert!(
            text.contains("offer to run `codegraph init .`")
                && text.contains("do not run it without the user's consent"),
            "the error offers init and asks for the user's consent (#269), got: {text}"
        );
    }

    #[test]
    fn tools_call_open_failure_returns_engine_error_result() {
        let project = indexed_project("open-fail");
        let raw = project.path().display().to_string();
        let mut server = McpServer::new(None);
        let out = one_line(
            &mut server,
            json!({
                "jsonrpc": "2.0",
                "id": 15,
                "method": "tools/call",
                "params": {
                    "name": "codegraph_search",
                    "arguments": { "query": "x", "projectPath": raw }
                }
            }),
        );
        assert_eq!(out[0]["result"]["isError"], json!(true));
        let text = out[0]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("Failed to open project at"),
            "engine open-failure message, got: {text}"
        );
    }

    #[test]
    fn tools_call_open_failure_says_what_to_check_and_to_retry_once() {
        // The placeholder is not a SQLite database.
        let project = indexed_project("open-hint");
        let raw = project.path().display().to_string();
        let mut server = McpServer::new(None);
        let out = one_line(
            &mut server,
            json!({
                "jsonrpc": "2.0",
                "id": 15,
                "method": "tools/call",
                "params": {
                    "name": "codegraph_search",
                    "arguments": { "query": "x", "projectPath": raw }
                }
            }),
        );
        assert_eq!(out[0]["result"]["isError"], json!(true));
        let text = out[0]["result"]["content"][0]["text"].as_str().unwrap();
        assert_says_what_to_check_and_to_retry_once(text);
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
        ProjectServiceBroker::new(std::sync::Arc::new(|_: &Path| {
            Err(anyhow::anyhow!("the daemon did not come up"))
        }))
    }

    /// The text of one `codegraph_search` call naming `project`, which must
    /// be an error, from a server whose live services never start.
    fn live_sync_failure_text(project: &Path) -> String {
        let mut server =
            McpServer::new_with_project_services(None, Some(failing_project_services()));
        let out = one_line(
            &mut server,
            json!({
                "jsonrpc": "2.0",
                "id": 16,
                "method": "tools/call",
                "params": {
                    "name": "codegraph_search",
                    "arguments": { "query": "add", "projectPath": project.display().to_string() }
                }
            }),
        );
        assert_eq!(out[0]["result"]["isError"], json!(true), "{}", out[0]);
        out[0]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn tools_call_whose_live_sync_fails_and_whose_index_cannot_open_says_what_to_check() {
        // The placeholder is not a SQLite database.
        let project = indexed_project("live-sync-open-hint");
        let text = live_sync_failure_text(project.path());
        assert!(
            text.contains(&format!(
                "Failed to open project at {}: ",
                project.path().display()
            )),
            "the open failure, got: {text}"
        );
        assert_says_what_to_check_and_to_retry_once(&text);
    }

    #[test]
    fn tools_call_whose_live_sync_fails_but_whose_index_opens_keeps_the_live_sync_error() {
        let project = real_indexed_project("live-sync-opens");
        let text = live_sync_failure_text(project.path());
        assert!(
            text.ends_with(&format!(
                "Failed to prepare live synchronization for {}: the daemon did not come up",
                project.path().display()
            )),
            "the live-sync failure as before, got: {text}"
        );
    }

    /// How long a call whose live synchronization could not be prepared may
    /// take when its services fail at once: checking the index does not wait
    /// for a process writing it.
    const LIVE_SYNC_CHECK_WITHIN: std::time::Duration = std::time::Duration::from_secs(1);

    #[test]
    fn tools_call_whose_live_sync_fails_while_a_writer_holds_its_index_keeps_the_live_sync_error_at_once()
     {
        let project = real_indexed_project("live-sync-writer");
        let paths = codegraph_core::IndexPaths::resolve(project.path(), None).unwrap();
        // Another handle holds the index's lease exclusively, as a process
        // writing the index does.
        let _writer = codegraph_store::IndexLease::acquire_exclusive_existing(
            &paths,
            std::time::Instant::now() + std::time::Duration::from_secs(5),
            || false,
        )
        .expect("the writer's lease");
        let started = std::time::Instant::now();
        let text = live_sync_failure_text(project.path());
        let elapsed = started.elapsed();
        assert!(
            text.ends_with(&format!(
                "Failed to prepare live synchronization for {}: the daemon did not come up",
                project.path().display()
            )),
            "the live-sync failure as before, after {elapsed:?}, got: {text}"
        );
        assert!(
            elapsed < LIVE_SYNC_CHECK_WITHIN,
            "the check of the index waits for no writer: the call took {elapsed:?}"
        );
    }

    /// A real indexed project (the golden mini database and the fixture's
    /// sources), so the engine opens.
    fn real_indexed_project(tag: &str) -> TempProject {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("cg-mcp-real-{tag}-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        let db = db_path_for(&path).expect("default project resolves");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        std::fs::copy(root.join("reference/golden/mini/colby.db"), &db).unwrap();
        let fixtures = root.join("crates/codegraph-bench/fixtures/mini");
        for rel in ["src/app.ts", "src/math.ts"] {
            let dst = path.join(rel);
            std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
            std::fs::copy(fixtures.join(rel), &dst).unwrap();
        }
        let paths = codegraph_core::IndexPaths::resolve(&path, None).unwrap();
        codegraph_store::test_support::finalize_current_test_fixture(&paths).unwrap();
        TempProject { path }
    }

    #[test]
    fn tools_list_no_default_marks_project_path_required() {
        let mut server = McpServer::new(None);
        assert!(!server.has_default_codegraph());
        let out = one_line(
            &mut server,
            json!({ "jsonrpc": "2.0", "id": 16, "method": "tools/list" }),
        );
        let tools = out[0]["result"]["tools"].as_array().unwrap();
        assert!(!tools.is_empty());
        for tool in tools {
            let required = tool["inputSchema"]["required"].as_array().unwrap();
            assert!(required.iter().any(|v| v == "projectPath"));
        }
    }

    #[test]
    fn tools_list_with_indexed_default_keeps_project_path_optional() {
        let project = indexed_project("tools-list-default");
        let mut server = McpServer::new_with_cwd(Some(project.path().to_path_buf()), None);
        assert!(server.has_default_codegraph());
        let out = one_line(
            &mut server,
            json!({ "jsonrpc": "2.0", "id": 17, "method": "tools/list" }),
        );
        let tools = out[0]["result"]["tools"].as_array().unwrap();
        for tool in tools {
            let has_pp = tool["inputSchema"]["required"]
                .as_array()
                .map(|r| r.iter().any(|v| v == "projectPath"))
                .unwrap_or(false);
            assert!(!has_pp, "indexed default keeps projectPath optional");
        }
    }

    #[test]
    fn no_roots_mode_initialize_never_requests_roots() {
        let mut server = McpServer::new(None);
        server.no_roots = true;
        let out = one_line(
            &mut server,
            json!({
                "jsonrpc": "2.0",
                "id": 18,
                "method": "initialize",
                "params": { "capabilities": { "roots": { "listChanged": true } } }
            }),
        );
        assert_eq!(
            out.len(),
            1,
            "no_roots initialize replies once, no roots/list"
        );
        assert_eq!(out[0]["id"], json!(18));
        assert_eq!(out[0]["result"]["serverInfo"]["name"], json!(SERVER_NAME));
    }

    #[test]
    fn initialize_adopts_root_uri_and_returns_reply_with_adoption() {
        let project = indexed_project("init-adopt");
        let uri = format!("file://{}", project.path().display());
        let mut server = McpServer::new(None);
        let out = one_line(
            &mut server,
            json!({
                "jsonrpc": "2.0",
                "id": 19,
                "method": "initialize",
                "params": { "rootUri": uri }
            }),
        );
        assert_eq!(out.len(), 1, "adoption still replies once");
        assert_eq!(out[0]["id"], json!(19));
        assert_eq!(server.default_project(), Some(project.path()));
    }

    /// What each kind of `initialize` request is answered with, against what the
    /// rmcp handler negotiates for it.
    const NEGOTIATIONS: [(Option<&str>, &str); 5] = [
        (Some("2025-06-18"), "2025-06-18"),
        (Some("2024-11-05"), "2024-11-05"),
        (Some("2026-07-28"), "2024-11-05"),
        (Some("1999-01-01"), "2024-11-05"),
        (None, "2024-11-05"),
    ];

    fn with_version(mut params: Value, asked: Option<&str>) -> Value {
        if let Some(asked) = asked {
            params["protocolVersion"] = json!(asked);
        }
        params
    }

    fn assert_negotiated(reply: &Value, asked: Option<&str>, negotiated: &str, branch: &str) {
        assert_eq!(
            reply["result"]["protocolVersion"],
            json!(negotiated),
            "{branch}, asking for {asked:?}"
        );
        assert_eq!(
            reply["result"]["protocolVersion"],
            json!(crate::rmcp_handler::negotiated_initialize_version(asked)),
            "{branch}, asking for {asked:?}"
        );
    }

    #[test]
    fn initialize_negotiates_the_version_the_rmcp_handler_does_in_every_reply_branch() {
        let project = indexed_project("init-negotiate");
        let uri = format!("file://{}", project.path().display());
        for (asked, negotiated) in NEGOTIATIONS {
            // A plain reply.
            let mut server = McpServer::new(None);
            let out = run_initialize_capture(
                &mut server,
                with_version(json!({ "capabilities": {} }), asked),
            );
            assert_eq!(out.len(), 1, "{out:?}");
            assert_negotiated(&out[0], asked, negotiated, "reply");

            // A reply followed by a roots/list request.
            let mut server = McpServer::new(None);
            let out = run_initialize_capture(
                &mut server,
                with_version(
                    json!({ "capabilities": { "roots": { "listChanged": true } } }),
                    asked,
                ),
            );
            assert_eq!(out[1]["method"], json!("roots/list"), "{out:?}");
            assert_negotiated(&out[0], asked, negotiated, "reply and roots/list");

            // A reply that adopts the indexed project the client names.
            let mut server = McpServer::new(None);
            let out =
                run_initialize_capture(&mut server, with_version(json!({ "rootUri": uri }), asked));
            assert_eq!(server.default_project(), Some(project.path()));
            assert_negotiated(&out[0], asked, negotiated, "reply with adoption");
        }
    }

    /// The `_meta` a 2026-07-28 request carries.
    fn inline_meta() -> Value {
        json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
            "io.modelcontextprotocol/clientInfo": { "name": "inline-test", "version": "0" }
        })
    }

    /// Run `lines` through `run_until_adoption`: what it wrote, and how it ended.
    fn run_lines(
        server: &mut McpServer,
        lines: &[Value],
    ) -> (Vec<Value>, RunUntilAdoption<Cursor<Vec<u8>>>) {
        let input: String = lines.iter().map(|line| format!("{line}\n")).collect();
        let mut out = Vec::new();
        let outcome = server
            .run_until_adoption(Cursor::new(input.into_bytes()), Cursor::new(&mut out))
            .unwrap();
        (parse_json_lines(&out), outcome)
    }

    #[test]
    fn a_session_opening_with_the_inline_lifecycle_is_handed_over_unanswered() {
        let discover = json!({
            "jsonrpc": "2.0", "id": 1, "method": "server/discover",
            "params": { "_meta": inline_meta() }
        });
        let list = json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/list",
            "params": { "_meta": inline_meta() }
        });
        for opener in [&discover, &list] {
            let mut server = McpServer::new(None);
            let (written, outcome) = run_lines(&mut server, &[opener.clone(), list.clone()]);
            assert!(written.is_empty(), "{opener}: wrote {written:?}");
            let RunUntilAdoption::Inline {
                first_line,
                mut reader,
            } = outcome
            else {
                panic!("{opener} opens the inline lifecycle");
            };
            assert_eq!(first_line, format!("{opener}\n"));
            let mut remaining = String::new();
            reader.read_to_string(&mut remaining).unwrap();
            assert_eq!(remaining, format!("{list}\n"));
        }
    }

    #[test]
    fn the_initialize_lifecycle_stays_with_the_hand_rolled_loop() {
        let initialize = json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-06-18", "capabilities": {} }
        });
        let list_with_meta = json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/list",
            "params": { "_meta": inline_meta() }
        });
        let mut server = McpServer::new(None);
        let (written, outcome) = run_lines(&mut server, &[initialize, list_with_meta]);
        assert!(matches!(outcome, RunUntilAdoption::Eof));
        assert_eq!(written.len(), 2, "{written:?}");
        assert!(written[1]["result"].get("resultType").is_none());

        // A first request that names no version is the hand-rolled loop's too.
        let plain_list = json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" });
        let mut server = McpServer::new(None);
        let (written, outcome) = run_lines(&mut server, &[plain_list]);
        assert!(matches!(outcome, RunUntilAdoption::Eof));
        assert!(written[0]["result"]["tools"].is_array(), "{written:?}");
    }

    /// A writer the inline session's tokio runtime can own while the test reads it.
    #[derive(Clone, Default)]
    struct SharedBuf(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn an_inline_session_keeps_the_explicit_project_service_broker() {
        let project = indexed_project("inline-broker");
        let starts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let broker = ProjectServiceBroker::new(std::sync::Arc::new({
            let starts = std::sync::Arc::clone(&starts);
            move |_: &Path| {
                starts.fetch_add(1, Ordering::SeqCst);
                Ok(std::sync::Arc::new(()) as crate::project_services::ProjectServiceHandle)
            }
        }));
        let call = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "_meta": inline_meta(),
                "name": "codegraph_status",
                "arguments": { "projectPath": project.path() }
            }
        });
        // A pipe, so the session's input stays open until the reply is in. The
        // session runs on its own thread: whichever loop answers, the reply
        // lands in `out`, and a failed assertion drops the pipe's write end on
        // unwind, which ends the session.
        let (pipe_reader, mut pipe_writer) = std::io::pipe().unwrap();
        writeln!(pipe_writer, "{call}").unwrap();
        let out = SharedBuf::default();
        let serving = std::thread::spawn({
            let out = out.clone();
            move || -> anyhow::Result<bool> {
                let mut server = McpServer::new_with_project_services(None, Some(broker));
                match server
                    .run_until_adoption(std::io::BufReader::new(pipe_reader), out.clone())?
                {
                    RunUntilAdoption::Inline { first_line, reader } => {
                        server.serve_inline(first_line, reader, out)?;
                        Ok(true)
                    }
                    _ => Ok(false),
                }
            }
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let reply = loop {
            let bytes = out.0.lock().unwrap().clone();
            if let Some(reply) = parse_json_lines(&bytes)
                .into_iter()
                .find(|reply| reply["id"] == json!(1))
            {
                break reply;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no reply to the tools/call"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(
            reply["result"]["resultType"],
            json!("complete"),
            "the rmcp handler answers the call: {reply}"
        );
        assert_eq!(
            starts.load(Ordering::SeqCst),
            1,
            "the explicit projectPath must reach the same broker"
        );
        drop(pipe_writer);
        assert!(
            serving.join().unwrap().unwrap(),
            "the session was handed over"
        );
    }

    #[test]
    fn json_response_serialization_wraps_error_object() {
        let value = json_response(JsonRpcResponse::error(
            json!(1),
            error_codes::INTERNAL_ERROR,
            "boom",
        ));
        assert_eq!(value["error"]["code"], json!(error_codes::INTERNAL_ERROR));
        assert_eq!(value["error"]["message"], json!("boom"));
    }

    #[test]
    fn close_cached_handles_clears_only_identity_observations() {
        let project = indexed_project("close-identity-observations");
        let mut server = McpServer::new(Some(project.path().to_path_buf()));
        server.observed_identities.insert(
            project.path().to_path_buf(),
            ObservedDbIdentity(DbIdentity::read(&db_path_for(project.path()).unwrap()).unwrap()),
        );
        server.close_cached_handles();
        assert!(server.observed_identities.is_empty());
    }

    #[test]
    fn line_with_method_but_invalid_shape_yields_invalid_request() {
        let mut server = McpServer::new(None);
        let out = one_line(
            &mut server,
            json!({ "jsonrpc": "2.0", "id": 20, "method": 123 }),
        );
        assert_eq!(out[0]["id"], Value::Null);
        assert_eq!(out[0]["error"]["code"], json!(error_codes::INVALID_REQUEST));
        assert_eq!(out[0]["error"]["message"], json!("Invalid Request"));
    }

    #[test]
    fn response_with_non_roots_id_is_ignored_without_adoption() {
        let project = indexed_project("nonroots-resp");
        let mut server = McpServer::new(Some(project.path().to_path_buf()));
        let out = one_line(
            &mut server,
            json!({
                "jsonrpc": "2.0",
                "id": "some-other-request-id",
                "result": {
                    "roots": [{ "uri": format!("file://{}", project.path().display()), "name": "p" }]
                }
            }),
        );
        assert!(out.is_empty(), "a non-roots response yields no reply");
    }

    #[test]
    fn roots_response_with_no_indexed_root_returns_none_adoption() {
        let unindexed = std::env::temp_dir().join(format!(
            "cg-mcp-noidx-resp-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&unindexed).unwrap();
        let mut server = McpServer::new(None);
        let response = json!({
            "jsonrpc": "2.0",
            "id": ROOTS_LIST_REQUEST_ID,
            "result": {
                "roots": [{ "uri": format!("file://{}", unindexed.display()), "name": "empty" }]
            }
        });
        let outcome = server
            .run_until_adoption(
                Cursor::new(format!("{response}\n").into_bytes()),
                Cursor::new(&mut Vec::new()),
            )
            .unwrap();
        assert!(
            matches!(outcome, RunUntilAdoption::Eof),
            "an all-unindexed roots response adopts nothing → loop runs to EOF"
        );
        let _ = std::fs::remove_dir_all(&unindexed);
    }

    /// A session started in a system folder has no default project: a call
    /// without `projectPath` is told why, and naming the folder is refused,
    /// neither offering `codegraph init`, which would refuse the folder too.
    #[test]
    fn a_session_in_a_system_folder_has_no_default_project_and_says_why() {
        let folder = PathBuf::from(if cfg!(windows) { r"C:\Windows" } else { "/etc" });
        let refusal = format!(
            "Refusing to operate on sensitive system directory: {}",
            folder.display()
        );
        let mut server = McpServer::new_with_cwd(Some(folder.clone()), None);
        let mut search = |arguments: Value| {
            let replies = one_line(
                &mut server,
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": { "name": "codegraph_search", "arguments": arguments }
                }),
            );
            let result = replies[0]["result"].clone();
            let text = result["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            (result["isError"] == json!(true), text)
        };

        let (is_error, text) = search(json!({ "query": "x" }));
        assert!(
            !is_error && text.starts_with("No default project:") && text.contains(&refusal),
            "a call without projectPath: {text}"
        );
        assert!(!text.contains("codegraph init"), "{text}");
        let (is_error, text) = search(json!({ "query": "x", "projectPath": folder }));
        assert!(
            is_error && text == format!("Error: {refusal}"),
            "projectPath: {text}"
        );
        assert_eq!(server.default_project(), None);
    }

    /// A system folder the client reports, in `initialize` or in its
    /// `roots/list` answer, is not adopted, and a call without `projectPath`
    /// is told why.
    #[cfg(unix)]
    #[test]
    fn a_system_folder_the_client_reports_is_not_adopted_and_a_call_says_why() {
        let roots = json!([{ "uri": "file:///etc", "name": "etc" }]);
        let mut from_initialize = McpServer::new(None);
        let _ = run_initialize_capture(&mut from_initialize, json!({ "rootUri": "file:///etc" }));
        let mut from_roots_list = McpServer::new(None);
        run_roots_list_response(&mut from_roots_list, roots);
        for (how, mut server) in [
            ("initialize", from_initialize),
            ("roots/list", from_roots_list),
        ] {
            assert_eq!(server.default_project(), None, "{how}");
            let replies = one_line(
                &mut server,
                json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": { "name": "codegraph_search", "arguments": { "query": "x" } }
                }),
            );
            let text = replies[0]["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or_default();
            assert!(
                text.starts_with("No default project:")
                    && text.contains("Refusing to operate on sensitive system directory: /etc"),
                "{how}: {text}"
            );
        }
    }

    /// The SVG inside the `initialize` answer's icon, decoded here rather than
    /// with the crate that encodes it.
    fn initialize_icon_svg() -> String {
        let result = initialize_result();
        let src = result["serverInfo"]["icons"][0]["src"]
            .as_str()
            .unwrap_or_else(|| panic!("initialize names no icon: {}", result["serverInfo"]));
        let payload = src
            .strip_prefix("data:image/svg+xml;base64,")
            .unwrap_or_else(|| panic!("the icon is not an embedded SVG: {src}"));
        String::from_utf8(decode_standard_base64(payload)).expect("the icon's SVG is UTF-8")
    }

    fn decode_standard_base64(text: &str) -> Vec<u8> {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        assert_eq!(text.len() % 4, 0, "padded base64: {text}");
        let mut bytes = Vec::new();
        let (mut buffer, mut bits) = (0u32, 0u32);
        for byte in text.trim_end_matches('=').bytes() {
            let value = ALPHABET
                .iter()
                .position(|&letter| letter == byte)
                .unwrap_or_else(|| panic!("not standard base64: {:?}", char::from(byte)));
            buffer = (buffer << 6) | u32::try_from(value).unwrap();
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                bytes.push(u8::try_from(buffer >> bits).unwrap());
                buffer &= (1 << bits) - 1;
            }
        }
        bytes
    }

    #[test]
    fn initialize_icon_is_svg_shapes_with_nothing_to_run_or_fetch() {
        let svg = initialize_icon_svg();
        assert!(svg.starts_with("<svg"), "{svg}");
        let tags = regex::Regex::new(r"<(/?)([^\s/>]*)").unwrap();
        for tag in tags.captures_iter(&svg) {
            assert!(
                matches!(&tag[2], "svg" | "rect" | "path"),
                "element <{}> in {svg}",
                &tag[2]
            );
        }
        let lower = svg.to_ascii_lowercase();
        for refused in ["href", "url(", "<script", "style"] {
            assert!(!lower.contains(refused), "{refused} in {svg}");
        }
        let handler = regex::Regex::new(r"(?i)\son[\w:.-]*\s*=").unwrap();
        assert!(!handler.is_match(&svg), "an event attribute in {svg}");
    }

    #[test]
    fn initialize_icon_is_the_site_logo_without_its_comment() {
        let logo = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/site/public/codegraph-logo.svg"),
        )
        .expect("read docs/site/public/codegraph-logo.svg");
        let comment = regex::Regex::new(r"(?ms)^[ \t]*<!--.*?-->[ \t]*\n").unwrap();
        let expected = comment.replace_all(&logo, "");
        assert!(!expected.contains("<!--"), "a comment left in {expected}");
        assert_eq!(
            initialize_icon_svg(),
            expected,
            "the icon and docs/site/public/codegraph-logo.svg drifted apart"
        );
    }
}
