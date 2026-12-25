//! Workspace-root discovery for clients that launch the MCP server globally.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use codegraph_core::root_guard::{self, Refused, RootRefusal, home_dir};
use serde_json::{Value, json};

/// Why a folder is one CodeGraph never opens as a project, or `None`. Injected
/// where a unit test refuses a folder of its own; production passes
/// [`root_guard::sensitive_refusal`].
pub(crate) type Guard = fn(&Path) -> Option<Refused>;

pub const ROOTS_LIST_REQUEST_ID: &str = "codegraph-roots-list-1";

const SUBPROJECT_SCAN_MAX_DEPTH: usize = 4;
const SUBPROJECT_SCAN_MAX_CANDIDATES: usize = 64;
/// Directory entries one downward scan may examine. Counted rather than timed,
/// so where a scan stops is deterministic; a launch directory like `/tmp`, with
/// tens of thousands of entries, used to keep `initialize` waiting.
const SUBPROJECT_SCAN_MAX_VISITS: usize = 10_000;
/// Wall-clock backstop for a filesystem slow enough (a network mount) that
/// even the counted budget takes too long.
const SUBPROJECT_SCAN_DEADLINE: Duration = Duration::from_millis(500);
const SUBPROJECT_RESCAN_TTL: Duration = Duration::from_secs(5);

const SUBPROJECT_SCAN_SKIP: &[&str] = &[
    "node_modules",
    ".git",
    ".svn",
    ".hg",
    "dist",
    "build",
    "out",
    "target",
    "vendor",
    "bin",
    "obj",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".cache",
    "coverage",
    ".venv",
    "venv",
    "__pycache__",
    ".turbo",
    ".idea",
    ".vscode",
    "tmp",
    "temp",
];

const WORKSPACE_ROOT_MANIFESTS: &[&str] = &[
    "package.json",
    "pnpm-workspace.yaml",
    "lerna.json",
    "nx.json",
    "turbo.json",
    "go.work",
    "go.mod",
    "Cargo.toml",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "pyproject.toml",
    "composer.json",
    "Gemfile",
    "rush.json",
    "WORKSPACE",
    "WORKSPACE.bazel",
];

/// Pure formatter for the per-tool `projectPath` resolution debug line
/// (unit-tested without touching process state).
pub fn format_tool_debug_line(
    tool_name: &str,
    raw_project: Option<&str>,
    resolved: Option<&Path>,
    cwd: Option<&Path>,
    default_project: Option<&Path>,
) -> String {
    let raw = raw_project.unwrap_or("(none)");
    let (resolved_str, db_str, db_exists) =
        match resolved.and_then(|p| db_path_for(p).map(|db| (p, db))) {
            Some((p, db)) => {
                let exists = db.is_file();
                (p.display().to_string(), db.display().to_string(), exists)
            }
            None => ("(unresolved)".to_string(), "(none)".to_string(), false),
        };
    let cwd_str = cwd.map_or_else(|| "(none)".to_string(), |p| p.display().to_string());
    let default_str =
        default_project.map_or_else(|| "(none)".to_string(), |p| p.display().to_string());
    format!(
        "[codegraph debug] tool={tool_name} projectPath_raw={raw} resolved={resolved_str} db={db_str} db_exists={db_exists} cwd={cwd_str} default_project={default_str}"
    )
}

/// The selected index DB path under a project root, resolved fail-closed
/// through the single `codegraph-core::IndexPaths` authority so it agrees with
/// [`crate::CodeGraphEngine::open`]. Returns `None` when the configured root is
/// unsafe/aliased/overlapping (a `resolve` failure): callers treat that as "not
/// an indexed project", which is DISTINCT from a reconstructed default path that
/// could shadow another project. This helper is for path DISPLAY only and
/// deliberately drops the reason; the authoritative fail-closed diagnostic comes
/// from the typed [`probe_root`] / [`resolve_project_arg`] states, which reject
/// an invalid configured root BEFORE any engine is opened.
pub fn db_path_for(project_path: &Path) -> Option<PathBuf> {
    codegraph_core::IndexPaths::resolve(
        project_path,
        std::env::var("CODEGRAPH_DIR").ok().as_deref(),
    )
    .ok()
    .map(|paths| paths.current_db())
}

/// Whether `project_path` resolves to an existing selected index DB.
/// `false` for both an unresolvable configured root and a resolvable-but-absent
/// index — the shared adoption / `tools/list`-schema predicate. Adoption and the
/// schema selector only ask "is there a usable index here?", so collapsing the
/// invalid-config and absent cases to `false` is correct FOR THEM. A tool CALL
/// needs the finer [`probe_root`] to tell an unsafe configured root apart from an
/// absent index and surface the actionable diagnostic instead of a generic miss.
pub fn db_exists_for(project_path: &Path) -> bool {
    matches!(probe_root(project_path), RootStatus::Indexed)
}

/// Fail-closed classification of one project-root candidate under the current
/// `CODEGRAPH_DIR`. Distinguishes an UNSAFE configured root (an
/// [`codegraph_core::IndexPaths::resolve`] failure — the actionable diagnostic
/// is carried verbatim, NEVER re-parsed from a rendered string) from a valid
/// root whose DB is merely ABSENT, so a tool call can fail closed with the real
/// configuration error rather than a generic "not indexed" miss that would let
/// an invalid root masquerade as an un-init'd one.
#[derive(Debug)]
pub enum RootStatus {
    /// Valid configured root AND its current-namespace DB exists on disk.
    Indexed,
    /// Valid configured root, but its current-namespace DB does not exist yet.
    Absent,
    /// The configured `CODEGRAPH_DIR` is unsafe/aliased/overlapping; the string
    /// is the stable `IndexPaths` diagnostic (its `Display`).
    Invalid(String),
}

/// Classify `project_path` via the single `IndexPaths` authority. NEVER
/// reconstructs a default path on a resolve failure — an invalid configured root
/// yields [`RootStatus::Invalid`], not a fabricated `.codegraph` fallback that
/// could open an unrelated project's database.
pub fn probe_root(project_path: &Path) -> RootStatus {
    classify_resolve(codegraph_core::IndexPaths::resolve(
        project_path,
        std::env::var("CODEGRAPH_DIR").ok().as_deref(),
    ))
}

/// One stdio server-root resolution. The common path is the upward walk. When
/// that misses and the launch directory is a plausible workspace root, the
/// bounded downward scan may adopt exactly one indexed child project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerRootResolution {
    pub search_from: PathBuf,
    pub root: Option<PathBuf>,
    pub via_subproject_scan: bool,
    pub candidates: Vec<PathBuf>,
    /// The downward scan stopped at its visit budget or deadline, so the
    /// candidates are incomplete and none was adopted.
    pub scan_truncated: bool,
    /// The default project was refused: the folder searched from, the root
    /// the upward walk landed on, or every sub-project the downward scan found
    /// is a folder CodeGraph never opens as a project. `root` is then `None`.
    pub refusal: Option<Refused>,
}

impl ServerRootResolution {
    fn unresolved(search_from: PathBuf, refusal: Option<Refused>) -> Self {
        Self {
            search_from,
            root: None,
            via_subproject_scan: false,
            candidates: Vec::new(),
            scan_truncated: false,
            refusal,
        }
    }
}

/// Resolve the default project for a stdio MCP server.
///
/// The downward scan is deliberately caller-controlled so long-running
/// no-default sessions can run the cheap upward walk on every request while
/// throttling the bounded workspace scan to once per five seconds.
///
/// A folder CodeGraph never opens as a project (a credential folder, a system
/// folder itself, on Windows a network or device path) is never the default
/// project: not as the folder searched from, which is then neither walked up
/// from nor scanned below, not as the root the walk lands on, and not as a
/// sub-project the scan finds.
#[must_use]
pub fn resolve_server_root(
    search_from: impl AsRef<Path>,
    scan_subprojects: bool,
) -> ServerRootResolution {
    resolve_server_root_with(
        search_from.as_ref(),
        scan_subprojects,
        root_guard::sensitive_refusal,
    )
}

fn resolve_server_root_with(
    search_from: &Path,
    scan_subprojects: bool,
    guard: Guard,
) -> ServerRootResolution {
    let search_from = absolute_search_path(search_from);
    // Checked before anything is probed: a network path is not touched.
    if let Some(refusal) = guard(&search_from) {
        return ServerRootResolution::unresolved(search_from, Some(refusal));
    }
    if let Some(root) = find_nearest_indexed_root(&search_from) {
        // `/etc/x` walks up into an index of `/etc`.
        if root != search_from
            && let Some(refusal) = guard(&root)
        {
            return ServerRootResolution::unresolved(search_from, Some(refusal));
        }
        return ServerRootResolution {
            search_from,
            root: Some(root),
            via_subproject_scan: false,
            candidates: Vec::new(),
            scan_truncated: false,
            refusal: None,
        };
    }
    if !scan_subprojects || !eligible_for_subproject_scan(&search_from) {
        return ServerRootResolution::unresolved(search_from, None);
    }

    let scan = scan_indexed_subprojects(
        &search_from,
        SubprojectScanLimits {
            max_depth: SUBPROJECT_SCAN_MAX_DEPTH,
            max_candidates: SUBPROJECT_SCAN_MAX_CANDIDATES,
            max_visits: SUBPROJECT_SCAN_MAX_VISITS,
            deadline: Instant::now() + SUBPROJECT_SCAN_DEADLINE,
        },
    );
    // A refused sub-project is neither adopted nor listed: a tool call naming
    // it would be refused.
    let found = scan.candidates.len();
    let mut refusal = None;
    let candidates: Vec<PathBuf> = scan
        .candidates
        .into_iter()
        .filter(|candidate| match guard(candidate) {
            Some(refused) => {
                refusal.get_or_insert(refused);
                false
            }
            None => true,
        })
        .collect();
    // Only a complete scan can prove a candidate is the only one.
    let adopt = !scan.truncated && found == 1 && candidates.len() == 1;
    let root = adopt.then(|| candidates[0].clone());
    ServerRootResolution {
        search_from,
        root,
        via_subproject_scan: adopt,
        // Said only when it leaves nothing to list.
        refusal: refusal.filter(|_| candidates.is_empty()),
        candidates,
        scan_truncated: scan.truncated,
    }
}

/// Stateful wrapper shared by both stdio front-ends. Construction walks upward
/// only; retries always perform the cheap upward walk and run the bounded
/// downward scan no more than once per five seconds, the first one at once.
#[derive(Debug)]
pub(crate) struct ServerRootDiscovery {
    search_from: Option<PathBuf>,
    known_candidates: Vec<PathBuf>,
    last_subproject_scan: Option<Instant>,
    /// The last downward scan stopped at its budget or deadline.
    scan_truncated: bool,
    /// The scan outcome last reported on stderr, so a retry reports a new
    /// outcome once instead of every few seconds.
    reported_scan: Option<(Vec<PathBuf>, bool)>,
    guard: Guard,
    /// The default project the last resolution refused.
    refusal: Option<Refused>,
    /// The workspace root the client reported that was refused last.
    client_refusal: Option<Refused>,
    /// The refusal last reported on stderr, so each is reported once.
    reported_refusal: Option<Refused>,
    /// The server was started with `--path` ([`Pin`]): its notices do not
    /// tell the agent to pass `projectPath`.
    pinned: bool,
}

impl ServerRootDiscovery {
    pub(crate) fn new(search_from: Option<PathBuf>) -> Self {
        Self::with_guard(search_from, root_guard::sensitive_refusal)
    }

    pub(crate) fn with_guard(search_from: Option<PathBuf>, guard: Guard) -> Self {
        Self {
            search_from,
            known_candidates: Vec::new(),
            last_subproject_scan: None,
            scan_truncated: false,
            reported_scan: None,
            guard,
            refusal: None,
            client_refusal: None,
            reported_refusal: None,
            pinned: false,
        }
    }

    /// Word this session's notices for a server started with `--path`.
    pub(crate) fn pin(&mut self) {
        self.pinned = true;
    }

    /// The resolution a server makes while it is being constructed, before it
    /// can answer `initialize`: the cheap upward walk only. The bounded
    /// downward scan is left to the first retry, so a large launch directory
    /// never delays the handshake.
    pub(crate) fn startup_resolution(&mut self) -> Option<ServerRootResolution> {
        let search_from = self.search_from.as_ref()?;
        let resolution = resolve_server_root_with(search_from, false, self.guard);
        self.refusal.clone_from(&resolution.refusal);
        Some(resolution)
    }

    pub(crate) fn retry_resolution(&mut self) -> Option<ServerRootResolution> {
        self.resolve_at(Instant::now(), false)
    }

    fn resolve_at(
        &mut self,
        now: Instant,
        force_subproject_scan: bool,
    ) -> Option<ServerRootResolution> {
        let search_from = self.search_from.as_ref()?;
        let scan_due = force_subproject_scan
            || self.last_subproject_scan.is_none_or(|last| {
                now.checked_duration_since(last)
                    .is_some_and(|elapsed| elapsed >= SUBPROJECT_RESCAN_TTL)
            });
        let resolution = resolve_server_root_with(search_from, scan_due, self.guard);
        if scan_due {
            self.last_subproject_scan = Some(now);
            self.scan_truncated = resolution.scan_truncated;
        }
        if resolution.root.is_some() {
            self.known_candidates.clear();
        } else if scan_due {
            self.known_candidates.clone_from(&resolution.candidates);
        }
        // A retry without the scan keeps what the last scan refused.
        if scan_due || resolution.root.is_some() || resolution.refusal.is_some() {
            self.refusal.clone_from(&resolution.refusal);
        }
        Some(resolution)
    }

    pub(crate) fn search_from(&self) -> Option<&Path> {
        self.search_from.as_deref()
    }

    pub(crate) fn known_candidates(&self) -> &[PathBuf] {
        &self.known_candidates
    }

    pub(crate) fn scan_truncated(&self) -> bool {
        self.scan_truncated
    }

    /// The stderr notice a retry owes when its scan resolved no default: the
    /// candidates it found and whether it stopped early, once per distinct
    /// outcome. `None` when there is nothing new to say.
    pub(crate) fn scan_notice(&mut self, resolution: &ServerRootResolution) -> Option<String> {
        if let Some(refused) = &resolution.refusal {
            return self.refusal_notice(refused);
        }
        if resolution.root.is_some()
            || (resolution.candidates.is_empty() && !resolution.scan_truncated)
        {
            return None;
        }
        let outcome = (resolution.candidates.clone(), resolution.scan_truncated);
        if self.reported_scan.as_ref() == Some(&outcome) {
            return None;
        }
        self.reported_scan = Some(outcome);
        let mut notice = if resolution.candidates.is_empty() {
            format!(
                "[CodeGraph MCP] No indexed sub-project found below {}.",
                resolution.search_from.display()
            )
        } else {
            subproject_candidates_notice(
                &resolution.search_from,
                &resolution.candidates,
                self.pinned,
            )
        };
        if resolution.scan_truncated {
            notice.push_str(&format!(
                " The search stopped after {SUBPROJECT_SCAN_MAX_VISITS} entries, so it may have missed some and adopted none."
            ));
        }
        Some(notice)
    }

    /// Forget what the last scan listed and the client root refused last, once
    /// a workspace root was adopted.
    pub(crate) fn clear_candidates(&mut self) {
        self.known_candidates.clear();
        self.client_refusal = None;
    }

    /// The stderr notice owed for the default project `refused`, once per
    /// distinct refusal.
    pub(crate) fn refusal_notice(&mut self, refused: &Refused) -> Option<String> {
        self.first_report(refused)
            .then(|| default_refusal_notice(refused, self.pinned))
    }

    /// Remember a workspace root the client reported that was refused, so a
    /// tool call without `projectPath` says why; the stderr notice it owes,
    /// once per distinct refusal.
    pub(crate) fn refuse_client_root(&mut self, refused: Refused) -> Option<String> {
        let notice = self.first_report(&refused).then(|| {
            format!(
                "[CodeGraph MCP] {}. The client's workspace root is not adopted as the default project.",
                refusal_message(&refused)
            )
        });
        self.client_refusal = Some(refused);
        notice
    }

    /// The refusal a tool call without `projectPath` explains when the session
    /// has no indexed default project.
    pub(crate) fn default_refusal(&self) -> Option<&Refused> {
        self.refusal.as_ref().or(self.client_refusal.as_ref())
    }

    fn first_report(&mut self, refused: &Refused) -> bool {
        if self.reported_refusal.as_ref() == Some(refused) {
            return false;
        }
        self.reported_refusal = Some(refused.clone());
        true
    }
}

fn absolute_search_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

fn find_nearest_indexed_root(start: &Path) -> Option<PathBuf> {
    find_nearest_indexed_root_with(start, &probe_root)
}

/// The nearest of `start` and its lexical ancestors that `probe` finds
/// indexed. The walk goes up the path as spelled: it never resolves a link
/// to carry on from where the link leads. It stops at a folder spelled with
/// `.` or `..` as its last component, which callers fold away before: `..`
/// above `../..` would be read against the current folder as a folder below
/// it.
fn find_nearest_indexed_root_with(
    start: &Path,
    probe: &dyn Fn(&Path) -> RootStatus,
) -> Option<PathBuf> {
    start
        .ancestors()
        .filter(|ancestor| !ancestor.as_os_str().is_empty())
        .take_while(|ancestor| {
            !matches!(
                ancestor.components().next_back(),
                Some(std::path::Component::CurDir | std::path::Component::ParentDir)
            )
        })
        .find(|ancestor| matches!(probe(ancestor), RootStatus::Indexed))
        .map(Path::to_path_buf)
}

fn eligible_for_subproject_scan(base: &Path) -> bool {
    if base.parent().is_none() {
        return false;
    }
    if let Some(home) = home_dir()
        && canonicalize_lenient(base) == canonicalize_lenient(&home)
    {
        return false;
    }
    WORKSPACE_ROOT_MANIFESTS
        .iter()
        .any(|manifest| base.join(manifest).exists())
        || base.join(".git").exists()
}

#[cfg(test)]
fn find_indexed_subproject_roots(
    root: &Path,
    max_depth: usize,
    max_candidates: usize,
) -> Vec<PathBuf> {
    scan_indexed_subprojects(
        root,
        SubprojectScanLimits {
            max_depth,
            max_candidates,
            max_visits: usize::MAX,
            deadline: Instant::now() + Duration::from_secs(3_600),
        },
    )
    .candidates
}

/// The bounds of one downward sub-project scan.
#[derive(Debug, Clone, Copy)]
struct SubprojectScanLimits {
    max_depth: usize,
    max_candidates: usize,
    /// Directory entries the scan may examine in all.
    max_visits: usize,
    deadline: Instant,
}

/// What a downward scan found, and whether it stopped before it was done.
#[derive(Debug, Default)]
struct SubprojectScan {
    candidates: Vec<PathBuf>,
    truncated: bool,
}

fn scan_indexed_subprojects(root: &Path, limits: SubprojectScanLimits) -> SubprojectScan {
    struct Walk {
        limits: SubprojectScanLimits,
        visits: usize,
        scan: SubprojectScan,
    }

    impl Walk {
        /// Whether the walk must stop: enough candidates, or a budget spent.
        fn done(&mut self) -> bool {
            if self.scan.candidates.len() >= self.limits.max_candidates || self.scan.truncated {
                return true;
            }
            if self.visits >= self.limits.max_visits || Instant::now() >= self.limits.deadline {
                self.scan.truncated = true;
                return true;
            }
            false
        }

        fn dir(&mut self, dir: &Path, depth: usize) {
            if depth > self.limits.max_depth || self.done() {
                return;
            }
            let Ok(read_dir) = fs::read_dir(dir) else {
                return;
            };
            let mut entries = read_dir.filter_map(Result::ok).collect::<Vec<_>>();
            entries.sort_by_key(fs::DirEntry::file_name);
            for entry in entries {
                if self.done() {
                    return;
                }
                self.visits += 1;
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                if !file_type.is_dir() {
                    continue;
                }
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with('.') || SUBPROJECT_SCAN_SKIP.contains(&name.as_ref()) {
                    continue;
                }
                let child = entry.path();
                if db_exists_for(&child) {
                    self.scan.candidates.push(child);
                    continue;
                }
                self.dir(&child, depth + 1);
            }
        }
    }

    let mut walk = Walk {
        limits,
        visits: 0,
        scan: SubprojectScan::default(),
    };
    walk.dir(root, 1);
    walk.scan.candidates.sort();
    walk.scan.candidates.dedup();
    walk.scan
}

pub(crate) fn format_subproject_candidates(base: Option<&Path>, roots: &[PathBuf]) -> String {
    let mut display = roots
        .iter()
        .map(|root| {
            base.and_then(|base| root.strip_prefix(base).ok())
                .filter(|relative| !relative.as_os_str().is_empty())
                .unwrap_or(root)
                .display()
                .to_string()
        })
        .collect::<Vec<_>>();
    display.sort();
    display.dedup();
    display.join(", ")
}

/// The stderr notice listing the indexed sub-projects found below
/// `search_from` when none was adopted. A server started with `--path`
/// (`pinned`) answers no `projectPath`, so it does not tell the agent to pass
/// one.
pub(crate) fn subproject_candidates_notice(
    search_from: &Path,
    candidates: &[PathBuf],
    pinned: bool,
) -> String {
    let listed = format_subproject_candidates(Some(search_from), candidates);
    if pinned {
        format!(
            "[CodeGraph MCP] Indexed sub-projects found: {listed}. {PINNED_ANSWERS_NO_PROJECT_PATH}"
        )
    } else {
        format!(
            "[CodeGraph MCP] Indexed sub-projects found: {listed}. Pass `projectPath` per call, or launch with --path."
        )
    }
}

/// What a tool response says about a project that may have no index yet:
/// creating one is the user's decision, so the agent offers `codegraph init .`
/// and never runs it on its own (sunerpy/codegraph-rust#269).
const ASK_BEFORE_INIT: &str = "If the project has no CodeGraph index yet, tell the user so, offer to run `codegraph init .` in the project directory, and do not run it without the user's consent.";

/// What an answer whose project SQLite could not open asks of the agent, after
/// SQLite's code and what to check (upstream #2796).
const RETRY_ONCE: &str = "Retry the call once; if it fails again, stop using CodeGraph for this and tell the user the message above.";

/// What an answer whose hint names files to remove says about them: as with
/// [`ASK_BEFORE_INIT`], the step is the user's, and the agent does not take it.
const USER_REMOVES: &str =
    "Removing those files is the user's decision: do not run that command yourself.";

/// The error text of a tool call whose project at `project_path` could not be
/// opened: the failure, then the Windows and WSL guidance for an index the two
/// share, or else SQLite's code, what to check, [`USER_REMOVES`] when that
/// names files to remove, and [`RETRY_ONCE`].
pub(crate) fn open_failure_message(project_path: &Path, error: &anyhow::Error) -> String {
    let mut message = format!(
        "Failed to open project at {}: {error}",
        project_path.display()
    );
    if let Some(guidance) = codegraph_store::wsl_shared_index_guidance(error.as_ref()) {
        message.push('\n');
        message.push_str(&guidance);
    } else if let Some(guidance) = codegraph_store::sqlite_open_guidance(error.as_ref()) {
        message.push('\n');
        message.push_str(&guidance);
        if codegraph_store::sqlite_open_guidance_removes_files(error.as_ref()) {
            message.push_str(USER_REMOVES);
            message.push('\n');
        }
        message.push_str(RETRY_ONCE);
    }
    message
}

/// The error text of a tool call whose live synchronization for the explicit
/// project at `project_path` could not be prepared. A daemon refuses to start
/// on an index it cannot open, so the failure may only be the daemon not
/// coming up: the project's index is then opened read-only once, without
/// waiting for a process that writes it. If that open fails with an error
/// that has SQLite's hint or the Windows and WSL guidance, the call answers
/// with [`open_failure_message`], which says what to check. Any other outcome
/// (the index opens, a writer holds it, some other open failure) keeps the
/// live synchronization error.
pub(crate) fn live_sync_failure_message(project_path: &Path, error: &anyhow::Error) -> String {
    match crate::engine::CodeGraphEngine::open_within(project_path, std::time::Duration::ZERO) {
        Err(open_error)
            if codegraph_store::wsl_shared_index_guidance(open_error.as_ref()).is_some()
                || codegraph_store::sqlite_open_guidance(open_error.as_ref()).is_some() =>
        {
            open_failure_message(project_path, &open_error)
        }
        _ => format!(
            "Failed to prepare live synchronization for {}: {error:#}",
            project_path.display()
        ),
    }
}

/// The not-indexed answer to a call whose `projectPath` is `raw_project`.
/// A server started with `--path` (`pin`) does not tell the agent to pass
/// one ([`pinned_not_indexed_message`]).
pub(crate) fn not_indexed_message(
    raw_project: Option<&str>,
    search_from: Option<&Path>,
    candidates: &[PathBuf],
    scan_truncated: bool,
    pin: Option<&Pin>,
) -> String {
    not_indexed_message_noting(
        raw_project,
        search_from,
        candidates,
        scan_truncated,
        None,
        pin,
    )
}

/// [`not_indexed_message`] with `note`, a sentence about automatic
/// initialization ([`crate::auto_init`]), said just before the consent
/// sentence, which stays the last thing the answer asks. An answer that lists
/// indexed sub-projects asks nothing and says no note.
pub(crate) fn not_indexed_message_noting(
    raw_project: Option<&str>,
    search_from: Option<&Path>,
    candidates: &[PathBuf],
    scan_truncated: bool,
    note: Option<&str>,
    pin: Option<&Pin>,
) -> String {
    let ask = match note {
        Some(note) => format!("{note} {ASK_BEFORE_INIT}"),
        None => ASK_BEFORE_INIT.to_string(),
    };
    if let Some(pin) = pin {
        return pinned_not_indexed_message(
            pin,
            raw_project,
            search_from,
            candidates,
            scan_truncated,
            &ask,
        );
    }
    if let Some(raw) = raw_project {
        return format!(
            "No indexed project found for projectPath {raw:?}. Pass an absolute path to an indexed project. {ask}"
        );
    }
    let mut message = if candidates.is_empty() {
        format!(
            "No indexed project resolved. Pass a `projectPath` argument, or start the server with `--path <project>`. {ask}"
        )
    } else {
        let listed = format_subproject_candidates(search_from, candidates);
        format!(
            "No indexed project resolved. Indexed sub-projects were found below the server root: {listed}. Pass one as `projectPath`, or launch the server with `--path <project>`."
        )
    };
    if scan_truncated {
        message.push_str(&scan_stopped_note());
    }
    message
}

/// [`not_indexed_message_noting`] for a server started with `--path`
/// (`pin`), which answers no `projectPath` outside its folder, so it asks
/// for none. With indexed sub-projects below the folder it lists them and
/// says so. Otherwise, at a folder CodeGraph may index, the session's one
/// project is that folder, which has no index yet, and the answer asks
/// [`ASK_BEFORE_INIT`] (`ask`) of it; at a folder CodeGraph never indexes it
/// says the server answers no `projectPath` and asks the same.
fn pinned_not_indexed_message(
    pin: &Pin,
    raw_project: Option<&str>,
    search_from: Option<&Path>,
    candidates: &[PathBuf],
    scan_truncated: bool,
    ask: &str,
) -> String {
    let first = match raw_project {
        Some(raw) => format!("No indexed project found for projectPath {raw:?}."),
        None => "No indexed project resolved.".to_string(),
    };
    let mut message = if !candidates.is_empty() {
        let listed = format_subproject_candidates(search_from, candidates);
        format!(
            "{first} Indexed sub-projects were found below the server root: {listed}. {PINNED_ANSWERS_NO_PROJECT_PATH}"
        )
    } else if pin.indexable {
        format!(
            "{first} This server was started with --path and answers only for {}, which has no CodeGraph index yet. {ask}",
            crate::auto_init::shown(&pin.folder)
        )
    } else {
        format!("{first} {PINNED_ANSWERS_NO_PROJECT_PATH} {ask}")
    };
    if scan_truncated && raw_project.is_none() {
        message.push_str(&scan_stopped_note());
    }
    message
}

/// What a not-indexed answer adds when the search for indexed sub-projects
/// stopped early.
fn scan_stopped_note() -> String {
    format!(
        " The search below the server root stopped after {SUBPROJECT_SCAN_MAX_VISITS} entries, so it may have missed indexed sub-projects and adopted none."
    )
}

/// Pure classifier for an [`codegraph_core::IndexPaths::resolve`] outcome, split
/// out so the invalid/absent decision is unit-tested WITHOUT mutating the
/// process-global `CODEGRAPH_DIR`.
fn classify_resolve(
    resolved: Result<codegraph_core::IndexPaths, codegraph_core::IndexPathsError>,
) -> RootStatus {
    use codegraph_core::IndexPathsError;
    match resolved {
        // An index is a published namespace, not merely a file: a stray, empty or
        // schema-less `codegraph.db` with no state record (an interrupted copy, a
        // stray touch) must not capture the upward walk for every project below
        // it (upstream #1895). The CLI's ancestor walk uses the same authority,
        // which reads only the state slots and never opens SQLite.
        Ok(paths) => {
            if paths.current_db().is_file()
                && codegraph_store::Store::extraction_status(&paths)
                    != codegraph_store::ExtractionStatus::Missing
            {
                RootStatus::Indexed
            } else {
                RootStatus::Absent
            }
        }
        // A project directory that cannot be canonicalized is MISSING, not a bad
        // configuration — a bogus `projectPath` must stay a generic "not indexed"
        // miss (the `codegraph init` case), never an "invalid CODEGRAPH_DIR"
        // error. Every OTHER variant is a genuinely unsafe/aliased/overlapping
        // configured root and fails closed with its stable diagnostic.
        Err(IndexPathsError::ProjectInaccessible { .. }) => RootStatus::Absent,
        Err(err) => RootStatus::Invalid(err.to_string()),
    }
}

/// The outcome of resolving a tool call's `projectPath` argument to a project
/// directory, preserving the invalid-config vs absent-index distinction the
/// caller needs to emit an actionable error rather than a generic miss.
#[derive(Debug)]
pub enum ProjectArg {
    /// Resolved to an indexed project directory.
    Resolved(PathBuf),
    /// Resolved to the indexed project at `root` by walking up from `start`,
    /// the folder the `projectPath` names (a file's folder), which is below
    /// `root`. Once the index is open, the caller asks whether `start` is in
    /// a git repository of its own that the index leaves out
    /// ([`codegraph_watch::git_boundary_below`]).
    Walked {
        /// The indexed project that answers.
        root: PathBuf,
        /// The folder the walk started from.
        start: PathBuf,
    },
    /// A candidate's configured `CODEGRAPH_DIR` is unsafe/aliased/overlapping;
    /// carries the stable `IndexPaths` diagnostic. Fail closed with this rather
    /// than masking it as a generic miss.
    InvalidConfig(String),
    /// Nothing resolved to an existing index (valid roots with absent DBs, or no
    /// candidate matched) — the genuine "run `codegraph init`" case.
    NotIndexed,
    /// A `projectPath` candidate is a folder CodeGraph never opens as a
    /// project; it was not probed. A tool error ([`refusal_message`]).
    Refused(Refused),
    /// No `projectPath`, and the default project was refused: the session has
    /// none ([`default_refused_message`]).
    DefaultRefused(Refused),
}

impl ProjectArg {
    /// The resolved indexed path, if any — for the debug trace and the existing
    /// resolution unit tests (which only assert the resolved/none outcome).
    pub fn resolved(&self) -> Option<&Path> {
        match self {
            ProjectArg::Resolved(p) | ProjectArg::Walked { root: p, .. } => Some(p.as_path()),
            _ => None,
        }
    }
}

/// Resolve a caller's `projectPath` to an INDEXED project dir, in the SAME
/// candidate order both server front-ends use: absolute raw → cwd-join → bare
/// raw, made absolute against this process's current folder →
/// default-by-basename; `None` raw → the default project. A candidate
/// that is a regular file stands for the folder holding it. An INDEXED
/// candidate wins immediately (a valid configured root is honored even if an
/// earlier candidate carried a bad config). When none is indexed, each one,
/// in the same order, is walked up from to the nearest indexed folder above
/// it ([`ProjectArg::Walked`]); otherwise the FIRST invalid-config diagnostic
/// is surfaced (fail closed); otherwise [`ProjectArg::NotIndexed`].
///
/// Each candidate has `.` and `..` folded first, without asking the file
/// system, so `proj/../other` is `other` and never walks up into `proj`.
/// Each candidate, and the default project, is then checked against the
/// folders CodeGraph never opens as a project, and a refused one is never
/// probed: the first refused candidate before an indexed one is
/// [`ProjectArg::Refused`], a refused default [`ProjectArg::DefaultRefused`].
/// A file's folder is checked the same way before it is probed, so a file in
/// a refused folder gets that folder's refusal, and so is the folder holding
/// the file's real path (a link to `/etc/hosts` gets `/etc`'s refusal) and
/// the folder a walk lands on. Walking up builds and writes nothing.
/// Before any candidate is built, a raw path that starts with two separators
/// and names no share is [`ProjectArg::Refused`] as given
/// ([`root_guard::unparsed_share_refusal`]; Windows only), and the raw path
/// as given is checked as a candidate is, so a spelling a join would change
/// (on Windows `\??\C:\x`, `+:\x`) is refused as it reads; a proxied
/// session's relative path is joined to its start for that check
/// ([`root_guard::reads_against_current_dir`]).
/// `default_refusal` is the session's own refused default (the folder it
/// started in, a client root it did not adopt), explained to a call without
/// `projectPath` when no indexed default is left.
pub fn resolve_project_arg(
    raw: Option<&str>,
    cwd: Option<&Path>,
    default_project: Option<&Path>,
    default_refusal: Option<&Refused>,
) -> ProjectArg {
    resolve_project_arg_with(
        raw,
        cwd,
        default_project,
        default_refusal,
        &probe_root,
        root_guard::sensitive_refusal,
    )
}

/// The folder a session reads a relative `projectPath` against, and whether
/// a folder inside an index root, read that way, is answered by it.
#[derive(Clone, Copy, Debug)]
pub enum RelativeBase<'a> {
    /// The folder the session runs in, which is its client's (a direct stdio
    /// session): the path is joined to `cwd`, then to this process's current
    /// folder, and a folder inside an index root is answered by it.
    WorkingDirectory(Option<&'a Path>),
    /// The folder a session proxied to a daemon started in, from its client
    /// hello. The daemon runs in the folder of whichever process started it,
    /// so the path is joined to the start only; a folder inside an index root
    /// is answered by it.
    SessionStart(&'a Path),
    /// No folder of the session's is known (a daemon session whose client
    /// hello gave none, a streamable-HTTP session): the path is joined to
    /// `cwd`, the server's own folder, then to this process's current folder,
    /// as before the walk, and used only when it names an index root itself.
    ServerFolder(Option<&'a Path>),
}

impl<'a> RelativeBase<'a> {
    /// The folder a relative path is joined to first.
    pub fn folder(self) -> Option<&'a Path> {
        match self {
            Self::WorkingDirectory(cwd) | Self::ServerFolder(cwd) => cwd,
            Self::SessionStart(start) => Some(start),
        }
    }
}

/// What a not-indexed answer to a relative `projectPath` adds in a session
/// that uses one only when it names an index root
/// ([`RelativeBase::ServerFolder`]).
pub(crate) const RELATIVE_AS_INDEX_ROOT_ONLY: &str = "This server does not know the folder the session started in: a relative projectPath is read against the server's own folder and used only when it names an index root itself.";

/// [`resolve_project_arg`] for a session that reads a relative `projectPath`
/// as `base` says.
pub fn resolve_project_arg_from(
    raw: Option<&str>,
    base: RelativeBase<'_>,
    default_project: Option<&Path>,
    default_refusal: Option<&Refused>,
) -> ProjectArg {
    resolve_project_arg_from_with(
        raw,
        base,
        default_project,
        default_refusal,
        &probe_root,
        root_guard::sensitive_refusal,
    )
}

/// [`resolve_project_arg`] with the per-candidate classifier and the
/// sensitive-folder check injected, so the candidate ORDER and the
/// indexed/absent/invalid/refused decision are unit-tested without mutating
/// the process-global `CODEGRAPH_DIR` or depending on the home directory.
/// Production callers use [`resolve_project_arg`], which injects [`probe_root`]
/// and [`root_guard::sensitive_refusal`].
fn resolve_project_arg_with(
    raw: Option<&str>,
    cwd: Option<&Path>,
    default_project: Option<&Path>,
    default_refusal: Option<&Refused>,
    probe: &dyn Fn(&Path) -> RootStatus,
    guard: Guard,
) -> ProjectArg {
    resolve_project_arg_from_with(
        raw,
        RelativeBase::WorkingDirectory(cwd),
        default_project,
        default_refusal,
        probe,
        guard,
    )
}

/// [`resolve_project_arg_with`] for a session that reads a relative
/// `projectPath` as `base` says ([`resolve_project_arg_from`]).
fn resolve_project_arg_from_with(
    raw: Option<&str>,
    base: RelativeBase<'_>,
    default_project: Option<&Path>,
    default_refusal: Option<&Refused>,
    probe: &dyn Fn(&Path) -> RootStatus,
    guard: Guard,
) -> ProjectArg {
    let Some(raw) = raw else {
        let unresolved = || {
            default_refusal
                .cloned()
                .map_or(ProjectArg::NotIndexed, ProjectArg::DefaultRefused)
        };
        return match default_project {
            Some(p) => {
                if let Some(refused) = guard(p) {
                    return ProjectArg::DefaultRefused(refused);
                }
                match probe(p) {
                    RootStatus::Indexed => ProjectArg::Resolved(p.to_path_buf()),
                    RootStatus::Invalid(detail) => ProjectArg::InvalidConfig(detail),
                    RootStatus::Absent => unresolved(),
                }
            }
            None => unresolved(),
        };
    };

    // On Windows a spelling that starts with two separators and names no
    // share is refused as given, before `cwd.join` could read it as a folder
    // on the current drive (`\\server\` as `C:\server`).
    if let Some(refused) = root_guard::unparsed_share_refusal(Path::new(raw)) {
        return ProjectArg::Refused(refused);
    }
    // The path as given is checked next, before it is joined to a folder,
    // folded or asked about: the check reads it as Win32 does, while a join
    // could change what it names (`\??\C:\x` or `+:\x` joined to a folder is
    // a folder below it). A proxied session's path that the check would read
    // against this process's current folder, the daemon's, is joined to the
    // session's start for it, and to nothing else.
    let given = match base {
        RelativeBase::SessionStart(start)
            if root_guard::reads_against_current_dir(Path::new(raw)) =>
        {
            start.join(raw)
        }
        _ => PathBuf::from(raw),
    };
    if let Some(refused) = guard(&given) {
        return ProjectArg::Refused(refused);
    }
    let raw_path = PathBuf::from(raw);
    let relative = !raw_path.is_absolute();
    // `.` and `..` are folded before anything else, as the CLI and upstream
    // (`path.resolve`) fold them: `proj/../other` names `other`, so neither
    // the exact pass nor the walk starts inside `proj`.
    let mut candidates: Vec<PathBuf> = named_candidate(&raw_path, base.folder())
        .into_iter()
        .collect();
    // A proxied session's path is read against its start only: this
    // process's current folder is the daemon's.
    if relative && !matches!(base, RelativeBase::SessionStart(_)) {
        // The path as given is read against this process's current folder,
        // as `path.resolve` reads it, and made absolute before it is folded:
        // a leading `..` then names the folder it reads as, and the walk
        // goes up absolute folders only. It is the first candidate again
        // when the working directory is this process's, as it is outside
        // tests, and is not asked twice.
        let here = folded(&absolute_search_path(&raw_path));
        if !candidates.contains(&here) {
            candidates.push(here);
        }
    }
    if let Some(default) = default_project
        && raw_path.file_name() == default.file_name()
    {
        candidates.push(folded(default));
    }
    // Read against a folder that is not the session's, a relative path is
    // used only when it names an index root, as before the walk: the project
    // holding the server's folder would otherwise answer for a folder, or a
    // file's folder, the session never meant.
    let index_root_only = relative && matches!(base, RelativeBase::ServerFolder(_));

    let mut first_invalid: Option<String> = None;
    let mut starts: Vec<PathBuf> = Vec::with_capacity(candidates.len());
    for candidate in &candidates {
        // The folded candidate is the root that would be served, so this also
        // covers the root it resolves to: the check reads the spelling as
        // Win32 does and compares its real path too. It comes before anything
        // asks the file system about the candidate, so a network path is not
        // touched.
        if let Some(refused) = guard(candidate) {
            return ProjectArg::Refused(refused);
        }
        // A file names the folder holding it, which is checked in turn:
        // `/etc/hosts` gets the answer `/etc` gets.
        let file_folder = if index_root_only {
            None
        } else {
            folder_of_file(candidate)
        };
        let start = match file_folder {
            Some(folder) => {
                if let Some(refused) = guard(&folder) {
                    return ProjectArg::Refused(refused);
                }
                // A link names the file it leads to, and the folder holding
                // that file is checked too: a link to `/etc/hosts` gets the
                // answer `/etc` gets.
                if let Some(refused) = real_folder_of(candidate).and_then(|real| guard(&real)) {
                    return ProjectArg::Refused(refused);
                }
                folder
            }
            None => candidate.clone(),
        };
        match probe(&start) {
            RootStatus::Indexed => return ProjectArg::Resolved(start),
            RootStatus::Invalid(detail) if first_invalid.is_none() => {
                first_invalid = Some(detail);
            }
            _ => {}
        }
        starts.push(start);
    }
    // No candidate is an index root: the first one inside one is answered by
    // it. Only the folders above each start, as folded, are asked, and the
    // root the walk lands on is checked as a candidate is (`/etc/x` walks up
    // into an index of `/etc`).
    for start in starts.iter().filter(|_| !index_root_only) {
        let Some(above) = start.parent() else {
            continue;
        };
        if let Some(root) = find_nearest_indexed_root_with(above, probe) {
            if let Some(refused) = guard(&root) {
                return ProjectArg::Refused(refused);
            }
            return ProjectArg::Walked {
                root,
                start: start.clone(),
            };
        }
    }
    match first_invalid {
        Some(detail) => ProjectArg::InvalidConfig(detail),
        None => ProjectArg::NotIndexed,
    }
}

/// The folder a `projectPath` of `raw` names first: `raw` itself when it is
/// absolute, else `raw` joined to `cwd`, the server's working directory;
/// `.` and `..` folded ([`folded`]). `None` for a relative `raw` without a
/// working directory. It is the first candidate
/// [`resolve_project_arg`] tries, and the folder automatic initialization
/// compares with the launch folder, so both read a path the same way.
pub(crate) fn named_candidate(raw: &Path, cwd: Option<&Path>) -> Option<PathBuf> {
    if raw.is_absolute() {
        Some(folded(raw))
    } else {
        cwd.map(|cwd| folded(&cwd.join(raw)))
    }
}

/// `path` with `.` dropped and `..` folded into the folder before it, without
/// asking the file system: the lexical form the sensitive-folder check
/// compares ([`root_guard::fold_dots`]). A relative path that folds away
/// entirely is the current folder.
fn folded(path: &Path) -> PathBuf {
    let folded = root_guard::fold_dots(path);
    if folded.as_os_str().is_empty() && !path.as_os_str().is_empty() {
        return PathBuf::from(".");
    }
    folded
}

/// The folder holding `candidate` when it is a regular file, links followed:
/// a `projectPath` naming a file is answered as the folder holding it. `None`
/// for anything else, and for a file named with no folder.
fn folder_of_file(candidate: &Path) -> Option<PathBuf> {
    std::fs::metadata(candidate)
        .ok()
        .filter(std::fs::Metadata::is_file)?;
    candidate
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .map(Path::to_path_buf)
}

/// The folder holding the file `candidate` really is, links followed: for a
/// link, the folder of the file it leads to. `None` when its real path cannot
/// be read; the candidate's own check has then compared the real path of its
/// nearest folder that resolves.
fn real_folder_of(candidate: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(candidate)
        .ok()?
        .parent()
        .map(Path::to_path_buf)
}

/// The tool error for an explicit `projectPath` whose folder is in
/// `repository`, a git repository of its own below `index_root`, the nearest
/// index above it, which holds none of that repository's files (upstream
/// #2110): answering from that index would answer about the parent's code.
pub(crate) fn nested_repository_message(raw: &str, repository: &Path, index_root: &Path) -> String {
    format!(
        "No indexed project found for projectPath {raw:?}: it is inside its own git repository, {}, and the nearest index, at {}, holds none of that repository's files (a .gitignore may leave the repository out of it). {ASK_BEFORE_INIT}",
        crate::auto_init::shown(repository),
        crate::auto_init::shown(index_root),
    )
}

/// The actionable tool-error text for an unsafe/aliased configured root, shared
/// by both front-ends so the wording (and the "unsafe configured root" naming
/// the regressions assert) stays identical.
pub fn invalid_config_message(detail: &str) -> String {
    format!(
        "Invalid CODEGRAPH_DIR configuration: {detail}. The configured index root is \
         unsafe — fix or unset CODEGRAPH_DIR (it must be one project-local directory \
         name and must not alias the project root or a symlink/reparse component), \
         then re-run `codegraph init`."
    )
}

/// The tool error for a `projectPath` in a folder CodeGraph never opens as a
/// project, in upstream's words, with `(resolves to …)` when the refusal was
/// decided on another spelling (a link's target, a mapped drive's share).
/// Creating an index there is refused too, so `codegraph init` is not offered;
/// `codegraph init` and `codegraph index` print this same refusal.
pub fn refusal_message(refused: &Refused) -> String {
    let what = match refused.kind {
        RootRefusal::NetworkPath => "a network or device path",
        RootRefusal::SensitiveSystem => "sensitive system directory",
        _ => "sensitive directory",
    };
    let mut message = format!(
        "Refusing to operate on {what}: {}",
        refused.spelled.display()
    );
    if let Some(resolved) = &refused.resolved {
        message.push_str(&format!(" (resolves to {})", resolved.display()));
    }
    message
}

/// What a tool call without `projectPath` gets when the session's default
/// project was refused. A server started with `--path` (`pinned`) answers no
/// `projectPath` then, so it does not ask for one.
pub(crate) fn default_refused_message(refused: &Refused, pinned: bool) -> String {
    let (what, where_to) = match refused.kind {
        RootRefusal::NetworkPath => (
            "a network or device path",
            "an indexed project on a local drive",
        ),
        _ => ("a sensitive directory", "an indexed project"),
    };
    let next = if pinned {
        PINNED_ANSWERS_NO_PROJECT_PATH.to_string()
    } else {
        format!("Pass a `projectPath` argument naming {where_to}.")
    };
    format!(
        "No default project: the folder this session would serve by default is {what}, which CodeGraph does not open as a project. {}. {next}",
        refusal_message(refused)
    )
}

/// The stderr notice for a refused default project, worded for a server
/// started with `--path` when `pinned`.
pub(crate) fn default_refusal_notice(refused: &Refused, pinned: bool) -> String {
    if pinned {
        format!(
            "[CodeGraph MCP] {}. No default project. {PINNED_ANSWERS_NO_PROJECT_PATH}",
            refusal_message(refused)
        )
    } else {
        format!(
            "[CodeGraph MCP] {}. No default project; pass `projectPath` per call.",
            refusal_message(refused)
        )
    }
}

/// Whether a tool call without `projectPath` is served from `default_project`:
/// it is indexed and not a folder CodeGraph never opens as a project. Selects
/// the `tools/list` schema variant and whether discovery retries.
pub(crate) fn has_indexed_default(default_project: Option<&Path>) -> bool {
    has_indexed_default_with(default_project, root_guard::sensitive_refusal)
}

fn has_indexed_default_with(default_project: Option<&Path>, guard: Guard) -> bool {
    default_project.is_some_and(|project| guard(project).is_none() && db_exists_for(project))
}

/// What a server started with `--path` says, where it would otherwise tell
/// the agent to pass `projectPath`, when it has no project to answer for.
pub(crate) const PINNED_ANSWERS_NO_PROJECT_PATH: &str = "This server was started with --path, so it answers no projectPath either; start it in one project's folder, or without --path to pick a project per call.";

/// How many characters of a refused `projectPath` its refusal quotes.
const QUOTED_PROJECT_PATH_CHARS: usize = 200;

/// The folder a server was started in with `--path`, which pins it to one
/// project: an explicit `projectPath` is answered only when it names that
/// project ([`pin_refusal`], [`pin_admits`]).
///
/// The project, the anchor, is the session's default project when a call
/// without `projectPath` is served from it ([`pin_anchor`]): the root
/// `--path` resolves to, the one indexed sub-project found below it, or the
/// workspace root a session at a folder such as the home directory adopted.
/// A session without one answers a `projectPath` only when it names the
/// `--path` folder itself, and only when CodeGraph may index that folder
/// ([`PinScope`]).
#[derive(Debug, Clone)]
pub struct Pin {
    /// The `--path` as given, made absolute.
    folder: PathBuf,
    /// Its real path, without a Windows verbatim prefix, read once.
    folder_canonical: Option<PathBuf>,
    /// Whether CodeGraph may build an index in the `--path` folder
    /// ([`root_guard::indexable_root_refusal`]), the folder automatic
    /// initialization builds in: not the home directory, the filesystem
    /// root, a folder above the home directory or a sensitive folder.
    indexable: bool,
}

/// What a session pinned by `--path` answers for at one call
/// ([`Pin::scope`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinScope<'a> {
    /// The project a call without `projectPath` is served from, the anchor.
    Project(&'a Path),
    /// No project yet: the `--path` folder, one CodeGraph may index, has no
    /// index at or above it and holds no indexed sub-project. The session
    /// answers for that folder, and a `projectPath` naming the folder itself
    /// gets the not-indexed answer, or its build, as a call without one does.
    Unindexed,
    /// No project: the `--path` folder holds indexed sub-projects without
    /// being one project, or is a folder CodeGraph never indexes.
    NoProject,
}

impl Pin {
    /// The pin of a server started with `--path` `folder`, as given and made
    /// absolute. Its real path is read here, once; a folder CodeGraph never
    /// opens as a project is not asked about, so a network path is never
    /// touched.
    #[must_use]
    pub fn new(folder: PathBuf) -> Self {
        let folder_canonical = root_guard::sensitive_refusal(&folder)
            .is_none()
            .then(|| canonical_form(&folder))
            .flatten();
        let indexable = root_guard::indexable_root_refusal(&folder).is_none();
        Self {
            folder,
            folder_canonical,
            indexable,
        }
    }

    /// What a session pinned by this `--path` answers for while its default
    /// project is `default_project` and the search below the `--path` folder
    /// found indexed sub-projects (`sub_projects`) or not.
    pub(crate) fn scope<'a>(
        &self,
        default_project: Option<&'a Path>,
        sub_projects: bool,
    ) -> PinScope<'a> {
        match pin_anchor(default_project) {
            Some(anchor) => PinScope::Project(anchor),
            None if self.indexable && !sub_projects => PinScope::Unindexed,
            None => PinScope::NoProject,
        }
    }

    /// Whether `raw`, read against the `--path` folder with `.` and `..`
    /// folded, is that folder itself, as spelled or by its real path, and
    /// CodeGraph may index it: the one `projectPath` a session with no
    /// project answers as a call without one. A folder below it is not.
    fn names_its_folder(&self, raw: &str) -> bool {
        if !self.indexable {
            return false;
        }
        let candidate = named_candidate(Path::new(raw), Some(&self.folder))
            .unwrap_or_else(|| self.folder.clone());
        same_path(&candidate, &self.folder)
            || self
                .folder_canonical
                .as_deref()
                .is_some_and(|real| same_path(&candidate, real))
    }

    /// The `--path` folder as given.
    #[must_use]
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// Whether the `--path` folder is the anchor or inside it, as spelled
    /// or by their real paths.
    fn within(&self, anchor: &Path, anchor_canonical: Option<&Path>) -> bool {
        same_or_below(&self.folder, anchor) || self.canonical_within(anchor_canonical)
    }

    /// Whether the real path of the `--path` folder is inside the anchor's.
    fn canonical_within(&self, anchor_canonical: Option<&Path>) -> bool {
        matches!(
            (&self.folder_canonical, anchor_canonical),
            (Some(folder), Some(anchor)) if same_or_below(folder, anchor)
        )
    }

    /// The folder a relative `projectPath` is read against: the `--path`
    /// folder when it is in the anchor, or there is none; otherwise (the
    /// adopted sub-project, an adopted workspace root) the anchor. The
    /// lexical check and the resolution both read it, so they read the same
    /// path.
    pub(crate) fn relative_base<'a>(&'a self, anchor: Option<&'a Path>) -> &'a Path {
        self.base_for(anchor, anchor.and_then(canonical_form).as_deref())
    }

    fn base_for<'a>(
        &'a self,
        anchor: Option<&'a Path>,
        anchor_canonical: Option<&Path>,
    ) -> &'a Path {
        match anchor {
            Some(anchor) if !self.within(anchor, anchor_canonical) => anchor,
            _ => &self.folder,
        }
    }
}

/// The project a session pinned by `--path` answers for, from its default
/// project: that project when a call without `projectPath` is served from it
/// ([`has_indexed_default`]), else none.
pub(crate) fn pin_anchor(default_project: Option<&Path>) -> Option<&Path> {
    default_project.filter(|project| has_indexed_default(Some(project)))
}

/// The refusal a session pinned by `pin` gives a `projectPath` of `raw` that
/// does not name what it answers for, `scope`, or `None` when it may.
/// Nothing is asked about the folder `raw` names: the check is lexical, so an
/// indexed and an unindexed folder outside the project get the same text,
/// which depends only on `scope`, `pin`'s folder and `raw`.
///
/// `raw` is made absolute against [`Pin::relative_base`], with `.` and `..`
/// folded ([`named_candidate`]). With a project, the anchor, it is allowed
/// when it is the anchor or inside it, as spelled or by the anchor's real
/// path, or inside the `--path` folder when that folder's real path is in the
/// anchor's (a `--path` spelled through a link). A bare name, `proj`, is read
/// against that folder too, so it always falls inside it; `../x/proj` does
/// not. Without a project only the `--path` folder itself is allowed, as
/// spelled or by its real path and not a folder below it, when CodeGraph may
/// index that folder: such a call goes on to the not-indexed answer, or to
/// automatic initialization, which builds only there. Paths compare
/// component by component: ASCII case is ignored on Windows, nothing else is.
pub fn pin_refusal(pin: &Pin, scope: PinScope<'_>, raw: &str) -> Option<String> {
    let PinScope::Project(anchor) = scope else {
        return (!pin.names_its_folder(raw)).then(|| pin_refusal_message(pin, scope, raw));
    };
    let anchor_canonical = canonical_form(anchor);
    let base = pin.base_for(Some(anchor), anchor_canonical.as_deref());
    let candidate =
        named_candidate(Path::new(raw), Some(base)).unwrap_or_else(|| base.to_path_buf());
    let mut allowed: Vec<&Path> = vec![anchor];
    allowed.extend(anchor_canonical.as_deref());
    if pin.canonical_within(anchor_canonical.as_deref()) {
        allowed.push(&pin.folder);
        allowed.extend(pin.folder_canonical.as_deref());
    }
    if allowed
        .iter()
        .any(|prefix| same_or_below(&candidate, prefix))
    {
        return None;
    }
    Some(pin_refusal_message(pin, scope, raw))
}

/// Whether a session pinned to `anchor` may answer a call whose `projectPath`
/// resolved to the index at `resolved_root`: the same physical directory
/// ([`crate::auto_init::same_directory`]). A nested project with an index of
/// its own, or another spelling of another folder, is not.
pub(crate) fn pin_admits(anchor: &Path, resolved_root: &Path) -> bool {
    crate::auto_init::same_directory(anchor, resolved_root)
}

/// Whether a call answered from the index at `project_path` is about the
/// session's default project, `default_project`, the one its viewer shows:
/// it names no `projectPath`, or its `projectPath` resolved to that
/// project's directory ([`crate::auto_init::same_directory`]). Only such an
/// answer links to the viewer ([`crate::mcp_env::viewer_base`]); a session
/// pinned by `--path` answers no other.
pub(crate) fn about_default_project(
    raw_project: Option<&str>,
    project_path: &Path,
    default_project: Option<&Path>,
) -> bool {
    raw_project.is_none()
        || default_project
            .is_some_and(|default| crate::auto_init::same_directory(project_path, default))
}

/// The text of a pinned session's refusal of `raw`: with a project, the
/// project it answers for; with none yet, its `--path` folder, which has no
/// index yet; with none, that folder and that it has no project. `raw` is
/// quoted escaped, at most its first [`QUOTED_PROJECT_PATH_CHARS`]
/// characters.
pub(crate) fn pin_refusal_message(pin: &Pin, scope: PinScope<'_>, raw: &str) -> String {
    let raw = quoted_project_path(raw);
    match scope {
        PinScope::Project(anchor) => {
            let anchor = crate::auto_init::shown(anchor);
            format!(
                "This server was started with --path and answers only for {anchor}; projectPath {raw} names another project. Omit projectPath to query {anchor}, or start another server for that project."
            )
        }
        PinScope::Unindexed => {
            let folder = crate::auto_init::shown(&pin.folder);
            format!(
                "This server was started with --path and answers only for {folder}, which has no CodeGraph index yet; projectPath {raw} names another folder. Omit projectPath to query {folder}."
            )
        }
        PinScope::NoProject => format!(
            "This server was started with --path {} and has no project to answer for; projectPath {raw} is not served. Start a server for that project instead.",
            crate::auto_init::shown(&pin.folder)
        ),
    }
}

/// `raw` quoted and escaped as `{:?}` does, cut after its first
/// [`QUOTED_PROJECT_PATH_CHARS`] characters with `…` after the quotes.
fn quoted_project_path(raw: &str) -> String {
    match raw.char_indices().nth(QUOTED_PROJECT_PATH_CHARS) {
        Some((end, _)) => format!("{:?}…", &raw[..end]),
        None => format!("{raw:?}"),
    }
}

/// `path`'s real path, spelled without a Windows verbatim prefix, or `None`
/// when it cannot be read.
fn canonical_form(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path)
        .ok()
        .map(|real| without_verbatim_prefix(&real))
}

/// `path` with a Windows verbatim prefix spelled the ordinary way, as
/// `dunce::simplified` spells it: `\\?\C:\x` as `C:\x`, `\\?\UNC\server\share\x`
/// as `\\server\share\x`. Any other path is returned as it is.
fn without_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::path::{Component, Prefix};
        let mut components = path.components();
        if let Some(Component::Prefix(prefix)) = components.next() {
            let plain = match prefix.kind() {
                Prefix::VerbatimDisk(drive) => {
                    Some(OsString::from(format!("{}:\\", char::from(drive))))
                }
                Prefix::VerbatimUNC(server, share) => {
                    let mut unc = OsString::from(r"\\");
                    unc.push(server);
                    unc.push(r"\");
                    unc.push(share);
                    Some(unc)
                }
                _ => None,
            };
            if let Some(plain) = plain {
                let mut out = PathBuf::from(plain);
                for component in components {
                    if let Component::Normal(name) = component {
                        out.push(name);
                    }
                }
                return out;
            }
        }
    }
    path.to_path_buf()
}

/// Whether `left` and `right` are one path, component by component, as
/// [`same_or_below`] compares them.
fn same_path(left: &Path, right: &Path) -> bool {
    same_or_below(left, right) && same_or_below(right, left)
}

/// Whether `candidate` is `prefix` or a path below it, component by
/// component: on Windows a prefix or a name compares ignoring ASCII case
/// (other case differences and 8.3 short names count as other folders),
/// elsewhere byte for byte.
fn same_or_below(candidate: &Path, prefix: &Path) -> bool {
    let mut candidate = candidate.components();
    prefix.components().all(|wanted| {
        candidate
            .next()
            .is_some_and(|given| same_component(given, wanted))
    })
}

fn same_component(left: std::path::Component<'_>, right: std::path::Component<'_>) -> bool {
    #[cfg(windows)]
    {
        use std::path::Component;
        match (left, right) {
            (Component::Prefix(left), Component::Prefix(right)) => left
                .as_os_str()
                .as_encoded_bytes()
                .eq_ignore_ascii_case(right.as_os_str().as_encoded_bytes()),
            (Component::Normal(left), Component::Normal(right)) => left
                .as_encoded_bytes()
                .eq_ignore_ascii_case(right.as_encoded_bytes()),
            _ => left == right,
        }
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

pub struct WorkspaceRoots {
    roots_list_requested: bool,
    guard: Guard,
    /// The workspace root refused last, until [`Self::take_refused`].
    refused: Option<Refused>,
}

impl WorkspaceRoots {
    pub const fn new() -> Self {
        Self::with_guard(root_guard::sensitive_refusal)
    }

    pub(crate) const fn with_guard(guard: Guard) -> Self {
        Self {
            roots_list_requested: false,
            guard,
            refused: None,
        }
    }

    /// The workspace root the client reported that was refused last: a folder
    /// CodeGraph never opens as a project, so it was neither probed nor
    /// adopted.
    pub(crate) fn take_refused(&mut self) -> Option<Refused> {
        self.refused.take()
    }

    pub fn should_request_roots(
        &self,
        default_project: Option<&PathBuf>,
        cwd: Option<&Path>,
        params: Option<&Value>,
    ) -> bool {
        if self.roots_list_requested || !default_is_adoptable(default_project, cwd) {
            return false;
        }
        params
            .and_then(|p| p.get("capabilities"))
            .and_then(|c| c.get("roots"))
            .is_some()
    }

    pub fn mark_roots_list_requested(&mut self) {
        self.roots_list_requested = true;
    }

    pub fn adopt_from_initialize(
        &mut self,
        default_project: &mut Option<PathBuf>,
        cwd: Option<&Path>,
        params: Option<&Value>,
    ) -> Option<PathBuf> {
        let params = params?;
        let path = params
            .get("rootUri")
            .and_then(Value::as_str)
            .and_then(file_uri_to_path)
            .or_else(|| {
                params
                    .get("rootPath")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| {
                params
                    .get("workspaceFolders")
                    .and_then(Value::as_array)
                    .and_then(|folders| folders.first())
                    .and_then(|folder| folder.get("uri"))
                    .and_then(Value::as_str)
                    .and_then(file_uri_to_path)
            });
        let path = path?;
        self.adopt_path(default_project, cwd, path)
    }

    pub fn adopt_from_roots_result(
        &mut self,
        default_project: &mut Option<PathBuf>,
        cwd: Option<&Path>,
        result: Option<&Value>,
    ) -> Option<PathBuf> {
        let roots = result
            .and_then(|r| r.get("roots"))
            .and_then(Value::as_array)?;
        for root in roots {
            let Some(path) = root_path(root) else {
                continue;
            };
            if let Some(adopted) = self.adopt_path(default_project, cwd, path) {
                return Some(adopted);
            }
        }
        None
    }

    fn adopt_path(
        &mut self,
        default_project: &mut Option<PathBuf>,
        cwd: Option<&Path>,
        path: PathBuf,
    ) -> Option<PathBuf> {
        if default_project.as_ref() == Some(&path) {
            return None;
        }
        if !default_is_adoptable(default_project.as_ref(), cwd) {
            return None;
        }
        // Checked before the path is probed: a network path is not touched.
        if let Some(refused) = (self.guard)(&path) {
            self.refused = Some(refused);
            return None;
        }
        if db_exists_for(&path) {
            let adopted = path.clone();
            *default_project = Some(path);
            return Some(adopted);
        }
        None
    }
}

/// The folder one entry of a `roots/list` result names: its `file://` `uri`,
/// or a `path`.
fn root_path(root: &Value) -> Option<PathBuf> {
    root.get("uri")
        .and_then(Value::as_str)
        .and_then(file_uri_to_path)
        .or_else(|| root.get("path").and_then(Value::as_str).map(PathBuf::from))
}

/// Every folder a `roots/list` result names, in its order, read as adoption
/// reads them.
pub(crate) fn reported_root_paths(result: &Value) -> Vec<PathBuf> {
    result
        .get("roots")
        .and_then(Value::as_array)
        .map(|roots| roots.iter().filter_map(root_path).collect())
        .unwrap_or_default()
}

pub fn roots_list_request() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": ROOTS_LIST_REQUEST_ID,
        "method": "roots/list",
    })
}

fn default_is_absent_or_home(default_project: Option<&PathBuf>) -> bool {
    let Some(current) = default_project else {
        return true;
    };
    let Some(home) = home_dir() else {
        return false;
    };
    canonicalize_lenient(current) == canonicalize_lenient(&home)
}

// Displaceable = absent/HOME, OR an unindexed default equal to the process cwd
// (the Zed cwd-derived case). An explicit indexed `--path X` stays protected.
fn default_is_adoptable(default_project: Option<&PathBuf>, cwd: Option<&Path>) -> bool {
    if default_is_absent_or_home(default_project) {
        return true;
    }
    let (Some(current), Some(cwd)) = (default_project, cwd) else {
        return false;
    };
    !db_exists_for(current) && canonicalize_lenient(current) == canonicalize_lenient(cwd)
}

fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    file_uri_to_path_on(uri, cfg!(windows))
}

/// The path a `file://` URI names. What follows `file://` up to the first `/`
/// is the authority, and the rest, percent-decoded, is the path; a URI with no
/// `/` after `file://` is read as the path it holds. On Windows a drive letter
/// after an empty or `localhost` authority (`file:///C:/x`, or `file:///c%3A/x`
/// as VS Code writes it) starts the path, a drive letter in the authority
/// itself (`file://C:/x`) does too, and an authority that is `.` or that
/// holds, once decoded, one of `\ / ? * : " < > |` or a control character
/// names none, since it would start a device, a verbatim or a malformed path.
/// Any other authority followed by a share name names a UNC share
/// (`file://server/share/x` is `\\server\share\x`), which the root guard then
/// refuses as a network path; with no share name (`file://server/`,
/// `file://server//x`) it names none. Elsewhere the authority is dropped, as
/// upstream does.
fn file_uri_to_path_on(uri: &str, windows: bool) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let Some(slash) = rest.find('/') else {
        let decoded = percent_decode(rest);
        return (!decoded.is_empty()).then(|| PathBuf::from(decoded));
    };
    let (authority, path_part) = rest.split_at(slash);
    let decoded = percent_decode(path_part);
    if windows {
        let authority = percent_decode(authority);
        if is_drive_designator(&authority) {
            return Some(PathBuf::from(format!("{authority}{decoded}")));
        }
        if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
            // A server name holds none of `\ / ? * : " < > |` and no control
            // character, and `.` names the device namespace: any other host
            // would start a device, a verbatim or a malformed path.
            if authority == "."
                || authority.contains(['\\', '/', '?', '*', ':', '"', '<', '>', '|'])
                || authority.chars().any(char::is_control)
            {
                return None;
            }
            let share = decoded.replace('/', "\\");
            // Win32 reads `\\server\` and `\\server\\share` as shares on
            // `server`; with no share name the URI names no root, so the
            // client's root is skipped rather than reported as refused (the
            // root guard refuses such a spelling as a network path as well).
            if matches!(share.as_bytes(), [b'\\'] | [b'\\', b'\\', ..]) {
                return None;
            }
            return Some(PathBuf::from(format!("\\\\{authority}{share}")));
        }
        if let Some(drive_path) = decoded.strip_prefix('/')
            && starts_with_drive(drive_path)
        {
            return Some(PathBuf::from(drive_path));
        }
    }
    if decoded.is_empty() {
        return None;
    }
    Some(PathBuf::from(decoded))
}

/// `C:` alone: one ASCII letter and a colon.
fn is_drive_designator(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// `C:` alone or followed by a separator.
fn starts_with_drive(path: &str) -> bool {
    path.get(..2).is_some_and(is_drive_designator)
        && matches!(path.as_bytes().get(2), None | Some(b'/' | b'\\'))
}

fn canonicalize_lenient(path: &Path) -> PathBuf {
    path.canonicalize()
        .unwrap_or_else(|_| path.components().collect::<PathBuf>())
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Test fixture: an index in the eyes of root discovery under `paths` — the
/// namespace created and published as Current, which is what makes a directory
/// an index (#1895), around a database file holding `db_bytes`.
#[cfg(test)]
pub(crate) fn write_index_fixture_at(paths: &codegraph_core::IndexPaths, db_bytes: &[u8]) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let lease = codegraph_store::IndexLease::create_exclusive(paths, deadline, || false)
        .expect("fixture namespace lease");
    codegraph_store::publish_index_state(paths, &lease, codegraph_store::StatePhase::Building)
        .expect("publish fixture building state");
    std::fs::create_dir_all(paths.current_db().parent().unwrap()).unwrap();
    std::fs::write(paths.current_db(), db_bytes).unwrap();
    codegraph_store::publish_index_state(paths, &lease, codegraph_store::StatePhase::Current)
        .expect("publish fixture current state");
}

/// [`write_index_fixture_at`] for `project` under the current `CODEGRAPH_DIR`.
#[cfg(test)]
pub(crate) fn write_index_fixture(project: &Path, db_bytes: &[u8]) {
    std::fs::create_dir_all(project).unwrap();
    let paths = codegraph_core::IndexPaths::resolve(
        project,
        std::env::var("CODEGRAPH_DIR").ok().as_deref(),
    )
    .expect("fixture project resolves");
    write_index_fixture_at(&paths, db_bytes);
}

#[cfg(test)]
mod tests {
    use super::*;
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
        fn path(&self) -> &Path {
            &self.path
        }
    }

    fn indexed_project(tag: &str) -> TempProject {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("cg-mcp-roots-{tag}-{}-{seq}", std::process::id()));
        write_index_fixture(&path, b"placeholder");
        TempProject { path }
    }

    // Real on-disk dir (so canonicalize succeeds for the == cwd compare) with no db.
    fn unindexed_dir(tag: &str) -> TempProject {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "cg-mcp-roots-unidx-{tag}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        TempProject { path }
    }

    #[test]
    fn initialize_workspace_folders_adopts_indexed_workspace() {
        let project = indexed_project("wsfolders");
        let uri = format!("file://{}", project.path().display());
        let mut default_project = None;
        WorkspaceRoots::new().adopt_from_initialize(
            &mut default_project,
            None,
            Some(&json!({ "workspaceFolders": [{ "uri": uri, "name": "proj" }] })),
        );
        assert_eq!(default_project.as_deref(), Some(project.path()));
    }

    #[test]
    fn initialize_does_not_override_explicit_non_home_default() {
        let explicit = indexed_project("explicit");
        let hinted = indexed_project("hinted");
        let uri = format!("file://{}", hinted.path().display());
        let mut default_project = Some(explicit.path().to_path_buf());
        WorkspaceRoots::new().adopt_from_initialize(
            &mut default_project,
            None,
            Some(&json!({ "rootUri": uri })),
        );
        assert_eq!(default_project.as_deref(), Some(explicit.path()));
    }

    #[test]
    fn initialize_unindexed_workspace_does_not_displace_default() {
        let unindexed = std::env::temp_dir().join("cg-mcp-roots-unindexed-never");
        let uri = format!("file://{}", unindexed.display());
        let mut default_project = None;
        WorkspaceRoots::new().adopt_from_initialize(
            &mut default_project,
            None,
            Some(&json!({ "rootUri": uri })),
        );
        assert_eq!(default_project, None);
    }

    #[test]
    fn requests_roots_when_client_supports_roots_and_default_is_home() {
        let home = home_dir().unwrap_or_else(std::env::temp_dir);
        let roots = WorkspaceRoots::new();
        assert!(roots.should_request_roots(
            Some(&home),
            None,
            Some(&json!({ "capabilities": { "roots": { "listChanged": true } } }))
        ));
    }

    #[test]
    fn roots_list_response_adopts_first_indexed_workspace() {
        let project = indexed_project("roots-list");
        let unindexed = std::env::temp_dir().join("cg-mcp-roots-unindexed-never");
        let home = home_dir().unwrap_or_else(std::env::temp_dir);
        let mut default_project = Some(home);

        WorkspaceRoots::new().adopt_from_roots_result(
            &mut default_project,
            None,
            Some(&json!({
                "roots": [
                    { "uri": format!("file://{}", unindexed.display()), "name": "empty" },
                    { "uri": format!("file://{}", project.path().display()), "name": "proj" }
                ]
            })),
        );

        assert_eq!(default_project.as_deref(), Some(project.path()));
    }

    #[test]
    fn roots_list_response_does_not_override_explicit_non_home_default() {
        let explicit = indexed_project("roots-explicit");
        let hinted = indexed_project("roots-hinted");
        let mut default_project = Some(explicit.path().to_path_buf());

        WorkspaceRoots::new().adopt_from_roots_result(
            &mut default_project,
            None,
            Some(&json!({
                "roots": [{ "uri": format!("file://{}", hinted.path().display()), "name": "hinted" }]
            })),
        );

        assert_eq!(default_project.as_deref(), Some(explicit.path()));
    }

    #[test]
    fn roots_list_adopts_indexed_root_when_default_is_unindexed_cwd() {
        let cwd = unindexed_dir("zed-cwd");
        let project = indexed_project("zed-proj");
        let mut default_project = Some(cwd.path().to_path_buf());

        WorkspaceRoots::new().adopt_from_roots_result(
            &mut default_project,
            Some(cwd.path()),
            Some(&json!({
                "roots": [{ "uri": format!("file://{}", project.path().display()), "name": "proj" }]
            })),
        );

        assert_eq!(default_project.as_deref(), Some(project.path()));
    }

    #[test]
    fn does_not_adopt_when_unindexed_default_differs_from_cwd() {
        let explicit = unindexed_dir("explicit-path");
        let cwd = unindexed_dir("elsewhere");
        let project = indexed_project("hinted-proj");
        let mut default_project = Some(explicit.path().to_path_buf());

        WorkspaceRoots::new().adopt_from_roots_result(
            &mut default_project,
            Some(cwd.path()),
            Some(&json!({
                "roots": [{ "uri": format!("file://{}", project.path().display()), "name": "proj" }]
            })),
        );

        assert_eq!(default_project.as_deref(), Some(explicit.path()));
    }

    #[test]
    fn does_not_adopt_when_client_root_is_unindexed() {
        let cwd = unindexed_dir("zed-cwd2");
        let reported = unindexed_dir("reported-empty");
        let mut default_project = Some(cwd.path().to_path_buf());

        WorkspaceRoots::new().adopt_from_roots_result(
            &mut default_project,
            Some(cwd.path()),
            Some(&json!({
                "roots": [{ "uri": format!("file://{}", reported.path().display()), "name": "empty" }]
            })),
        );

        assert_eq!(default_project.as_deref(), Some(cwd.path()));
    }

    #[test]
    fn should_request_roots_true_when_default_is_unindexed_cwd() {
        let cwd = unindexed_dir("req-cwd");
        let roots = WorkspaceRoots::new();
        assert!(roots.should_request_roots(
            Some(&cwd.path().to_path_buf()),
            Some(cwd.path()),
            Some(&json!({ "capabilities": { "roots": { "listChanged": true } } }))
        ));
    }

    #[test]
    fn should_not_request_roots_when_indexed_non_home_default() {
        let explicit = indexed_project("req-indexed");
        let roots = WorkspaceRoots::new();
        assert!(!roots.should_request_roots(
            Some(&explicit.path().to_path_buf()),
            Some(explicit.path()),
            Some(&json!({ "capabilities": { "roots": { "listChanged": true } } }))
        ));
    }

    #[test]
    fn format_tool_debug_line_reports_resolved_project_and_db() {
        let project = indexed_project("dbgline");
        let line = format_tool_debug_line(
            "codegraph_search",
            Some("codegraph-rust"),
            Some(project.path()),
            Some(Path::new("/tmp/cwd")),
            Some(Path::new("/tmp/default")),
        );
        let expected = format!(
            "[codegraph debug] tool=codegraph_search projectPath_raw=codegraph-rust resolved={} db={} db_exists=true cwd=/tmp/cwd default_project=/tmp/default",
            project.path().display(),
            db_path_for(project.path()).unwrap().display(),
        );
        assert_eq!(line, expected);
    }

    #[test]
    fn format_tool_debug_line_marks_unresolved_and_missing() {
        let line = format_tool_debug_line("codegraph_node", None, None, None, None);
        assert_eq!(
            line,
            "[codegraph debug] tool=codegraph_node projectPath_raw=(none) resolved=(unresolved) db=(none) db_exists=false cwd=(none) default_project=(none)"
        );
    }

    #[test]
    fn adopt_from_roots_result_uses_path_key_fallback() {
        let project = indexed_project("path-key");
        let home = home_dir().unwrap_or_else(std::env::temp_dir);
        let mut default_project = Some(home);
        let adopted = WorkspaceRoots::new().adopt_from_roots_result(
            &mut default_project,
            None,
            Some(&json!({
                "roots": [{ "path": project.path().display().to_string(), "name": "p" }]
            })),
        );
        assert_eq!(adopted.as_deref(), Some(project.path()));
        assert_eq!(default_project.as_deref(), Some(project.path()));
    }

    #[test]
    fn adopt_from_roots_result_skips_root_without_uri_or_path() {
        let project = indexed_project("skip-first");
        let home = home_dir().unwrap_or_else(std::env::temp_dir);
        let mut default_project = Some(home);
        let adopted = WorkspaceRoots::new().adopt_from_roots_result(
            &mut default_project,
            None,
            Some(&json!({
                "roots": [
                    { "name": "no-locator-here" },
                    { "uri": format!("file://{}", project.path().display()), "name": "p" }
                ]
            })),
        );
        assert_eq!(adopted.as_deref(), Some(project.path()));
    }

    #[test]
    fn adopt_from_roots_result_none_when_missing_roots_array() {
        let mut default_project: Option<PathBuf> = None;
        assert_eq!(
            WorkspaceRoots::new().adopt_from_roots_result(
                &mut default_project,
                None,
                Some(&json!({ "not_roots": [] })),
            ),
            None
        );
        assert_eq!(
            WorkspaceRoots::new().adopt_from_roots_result(&mut default_project, None, None),
            None
        );
    }

    #[test]
    fn adopt_path_returns_none_when_default_already_equals_path() {
        let project = indexed_project("already");
        let mut default_project = Some(project.path().to_path_buf());
        let adopted = WorkspaceRoots::new().adopt_from_roots_result(
            &mut default_project,
            None,
            Some(&json!({
                "roots": [{ "uri": format!("file://{}", project.path().display()), "name": "p" }]
            })),
        );
        assert_eq!(adopted, None, "re-adopting the current path is a no-op");
        assert_eq!(default_project.as_deref(), Some(project.path()));
    }

    #[test]
    fn adopt_from_initialize_root_path_key_adopts() {
        let project = indexed_project("root-path");
        let home = home_dir().unwrap_or_else(std::env::temp_dir);
        let mut default_project = Some(home);
        WorkspaceRoots::new().adopt_from_initialize(
            &mut default_project,
            None,
            Some(&json!({ "rootPath": project.path().display().to_string() })),
        );
        assert_eq!(default_project.as_deref(), Some(project.path()));
    }

    #[test]
    fn adopt_from_initialize_none_params_is_none() {
        let mut default_project: Option<PathBuf> = None;
        assert_eq!(
            WorkspaceRoots::new().adopt_from_initialize(&mut default_project, None, None),
            None
        );
    }

    #[test]
    fn adopt_from_initialize_empty_root_path_is_ignored() {
        let mut default_project: Option<PathBuf> = None;
        WorkspaceRoots::new().adopt_from_initialize(
            &mut default_project,
            None,
            Some(&json!({ "rootPath": "" })),
        );
        assert_eq!(default_project, None, "empty rootPath yields no locator");
    }

    #[test]
    fn should_request_roots_false_after_marked_requested() {
        let home = home_dir().unwrap_or_else(std::env::temp_dir);
        let mut roots = WorkspaceRoots::new();
        roots.mark_roots_list_requested();
        assert!(!roots.should_request_roots(
            Some(&home),
            None,
            Some(&json!({ "capabilities": { "roots": {} } }))
        ));
    }

    #[test]
    fn should_request_roots_false_without_roots_capability() {
        let home = home_dir().unwrap_or_else(std::env::temp_dir);
        let roots = WorkspaceRoots::new();
        assert!(!roots.should_request_roots(
            Some(&home),
            None,
            Some(&json!({ "capabilities": { "sampling": {} } }))
        ));
    }

    #[test]
    fn file_uri_to_path_handles_authority_and_percent_encoding() {
        assert_eq!(
            file_uri_to_path("file://localhost/a%20b/c"),
            Some(PathBuf::from("/a b/c"))
        );
        assert_eq!(
            file_uri_to_path("file:///abs/path"),
            Some(PathBuf::from("/abs/path"))
        );
    }

    /// A Windows client names its root `file:///C:/…`, or `file:///c%3A/…` as
    /// VS Code encodes the colon; the drive letter starts the path. A host
    /// other than `localhost` or a drive letter, followed by a share name,
    /// names a UNC share, which the root guard refuses as a network path; `.`,
    /// a host that decodes to path syntax, which would make a device, a
    /// verbatim or a malformed path, and a share path with no share name name
    /// none. The bare `file://C:\…` some callers write is still read as the
    /// path it holds.
    #[test]
    fn a_windows_file_uri_names_its_drive_or_share() {
        let windows = |uri| file_uri_to_path_on(uri, true);
        assert_eq!(
            windows("file:///C:/Users/me/repo"),
            Some(PathBuf::from("C:/Users/me/repo"))
        );
        assert_eq!(
            windows("file:///c%3A/Users/me/my%20repo"),
            Some(PathBuf::from("c:/Users/me/my repo"))
        );
        assert_eq!(
            windows("file://localhost/D:/src"),
            Some(PathBuf::from("D:/src"))
        );
        assert_eq!(windows("file:///E:"), Some(PathBuf::from("E:")));
        assert_eq!(
            windows("file://C:/Users/me/repo"),
            Some(PathBuf::from("C:/Users/me/repo"))
        );
        assert_eq!(
            windows("file://fileserver/share/repo"),
            Some(PathBuf::from(r"\\fileserver\share\repo"))
        );
        // A host that would make a device, a verbatim or a malformed path
        // names no root: `.`, or one that holds, once decoded, one of
        // `\ / ? * : " < > |` or a control character.
        for uri in [
            "file://./C:/repo",
            "file://?/C:/repo",
            "file://%3F/C:/repo",
            "file://?%5CC:/Users/me/.ssh",
            "file://.%5CC:/repo",
            "file://.%2FC:/repo",
            "file://%5C%5Cserver%5Cshare/repo",
            "file://server:445/share/repo",
            "file://%00server/share/repo",
        ] {
            assert_eq!(windows(uri), None, "{uri}");
        }
        // A share path with no share name names no root either: Win32 reads
        // `\\server\` and `\\server\\share` as a share on `server`, and the
        // URI names no share to serve.
        for uri in [
            "file://fileserver/",
            "file://fileserver//share/repo",
            "file://fileserver/%5Cshare/repo",
            "file://fileserver/%2F",
        ] {
            assert_eq!(windows(uri), None, "{uri}");
        }
        assert_eq!(
            windows(r"file://C:\Users\me\repo"),
            Some(PathBuf::from(r"C:\Users\me\repo"))
        );
        assert_eq!(windows("file:///"), Some(PathBuf::from("/")));
        assert_eq!(windows("file://"), None);
    }

    /// Elsewhere a URI's path is used as it is and its host is dropped, as
    /// upstream does.
    #[test]
    fn a_unix_file_uri_keeps_its_path() {
        let unix = |uri| file_uri_to_path_on(uri, false);
        assert_eq!(unix("file:///C:/x"), Some(PathBuf::from("/C:/x")));
        assert_eq!(
            unix("file://fileserver/share/repo"),
            Some(PathBuf::from("/share/repo"))
        );
        assert_eq!(
            unix("file:///home/me/repo"),
            Some(PathBuf::from("/home/me/repo"))
        );
    }

    #[test]
    fn file_uri_to_path_rejects_non_file_and_empty() {
        assert_eq!(file_uri_to_path("http://example.com/x"), None);
        assert_eq!(
            file_uri_to_path("file://"),
            None,
            "empty path decodes to None"
        );
    }

    #[test]
    fn percent_decode_passes_through_invalid_and_trailing_percent() {
        assert_eq!(percent_decode("plain"), "plain");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("a%"), "a%");
        assert_eq!(percent_decode("a%2"), "a%2");
        assert_eq!(percent_decode("%41%42"), "AB");
    }

    #[test]
    fn db_path_for_honors_codegraph_dir_default() {
        // A real dir so `resolve` (which canonicalizes) succeeds; the default
        // current DB is `<project>/.codegraph/codegraph.db`.
        let dir = std::env::temp_dir().join(format!(
            "cg-roots-dbpath-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = db_path_for(&dir).expect("resolve default");
        assert!(
            db.ends_with(".codegraph/codegraph.db"),
            "default db is under .codegraph: {}",
            db.display()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `resolve` failure (here a nonexistent project) must yield `None`, not a
    /// reconstructed `.codegraph` default that could shadow another project.
    /// Race-free: it never mutates the process-global `CODEGRAPH_DIR`, unlike an
    /// env-set test. The invalid-`CODEGRAPH_DIR` path is covered end-to-end by
    /// the real CLI/MCP black-box regressions.
    #[test]
    fn db_path_for_returns_none_on_resolve_failure() {
        let missing = std::env::temp_dir().join(format!(
            "cg-roots-dbpath-missing-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        assert!(!missing.exists(), "sanity: the probe path must not exist");
        assert!(
            db_path_for(&missing).is_none(),
            "a resolve failure must not resolve to a reconstructed default path"
        );
        assert!(
            !db_exists_for(&missing),
            "db_exists_for must be false when resolution fails"
        );
    }

    /// `classify_resolve` on a VALID configured root whose DB is present →
    /// [`RootStatus::Indexed`]. Race-free: `IndexPaths::resolve` is called with an
    /// explicit `codegraph_dir` argument, never the process-global env.
    #[test]
    fn classify_resolve_valid_present_is_indexed() {
        let dir = std::env::temp_dir().join(format!(
            "cg-roots-classify-present-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = codegraph_core::IndexPaths::resolve(&dir, None).expect("resolve default");
        write_index_fixture_at(&paths, b"placeholder");
        assert!(matches!(
            classify_resolve(codegraph_core::IndexPaths::resolve(&dir, None)),
            RootStatus::Indexed
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A database file with no published namespace is not an index (#1895).
    #[test]
    fn classify_resolve_unpublished_database_file_is_absent() {
        let dir = std::env::temp_dir().join(format!(
            "cg-roots-classify-unpublished-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = codegraph_core::IndexPaths::resolve(&dir, None).expect("resolve default");
        let db = paths.current_db();
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::write(&db, b"placeholder").unwrap();
        assert!(matches!(
            classify_resolve(codegraph_core::IndexPaths::resolve(&dir, None)),
            RootStatus::Absent
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `classify_resolve` on a VALID configured root whose DB is ABSENT →
    /// [`RootStatus::Absent`] (the genuine un-init'd case, not an error).
    #[test]
    fn classify_resolve_valid_absent_is_absent() {
        let dir = std::env::temp_dir().join(format!(
            "cg-roots-classify-absent-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(matches!(
            classify_resolve(codegraph_core::IndexPaths::resolve(&dir, None)),
            RootStatus::Absent
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn classify_resolve_invalid_config_is_invalid_with_diagnostic() {
        let dir = std::env::temp_dir().join(format!(
            "cg-roots-classify-invalid-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        match classify_resolve(codegraph_core::IndexPaths::resolve(&dir, Some("."))) {
            RootStatus::Invalid(detail) => assert!(
                detail.contains("must be one non-empty project-local directory name"),
                "invalid diagnostic must name the directory-name constraint: {detail}"
            ),
            other => panic!("`.` alias must classify Invalid, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A MISSING project directory is not a bad configuration: it classifies
    /// [`RootStatus::Absent`] (generic "not indexed"), never `Invalid`.
    #[test]
    fn classify_resolve_missing_project_is_absent_not_invalid() {
        let missing = std::env::temp_dir().join(format!(
            "cg-roots-classify-missing-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        assert!(!missing.exists(), "sanity: probe path must not exist");
        assert!(matches!(
            classify_resolve(codegraph_core::IndexPaths::resolve(&missing, None)),
            RootStatus::Absent
        ));
    }

    /// A stub classifier keyed by path, so candidate ORDER and the three typed
    /// states are asserted without touching the filesystem or the env.
    fn stub_probe(map: Vec<(PathBuf, RootStatus)>) -> impl Fn(&Path) -> RootStatus {
        move |candidate: &Path| {
            for (path, status) in &map {
                if path == candidate {
                    return match status {
                        RootStatus::Indexed => RootStatus::Indexed,
                        RootStatus::Absent => RootStatus::Absent,
                        RootStatus::Invalid(d) => RootStatus::Invalid(d.clone()),
                    };
                }
            }
            RootStatus::Absent
        }
    }

    /// A sensitive-folder check that refuses nothing, for the tests about
    /// candidate order and index states.
    fn never_refused(_: &Path) -> Option<Refused> {
        None
    }

    /// `raw = None` + an INVALID default root ⇒ [`ProjectArg::InvalidConfig`]
    /// carrying the diagnostic — NOT `NotIndexed`. This is the exact Failure-B
    /// masking: a bad `CODEGRAPH_DIR` used to collapse into "no indexed project".
    #[test]
    fn resolve_project_arg_none_invalid_default_is_invalid_config() {
        let default = PathBuf::from("/tmp/cg-stub-default");
        let probe = stub_probe(vec![(
            default.clone(),
            RootStatus::Invalid("unsafe root: project root itself".to_string()),
        )]);
        match resolve_project_arg_with(None, None, Some(&default), None, &probe, never_refused) {
            ProjectArg::InvalidConfig(detail) => {
                assert!(detail.contains("project root itself"), "{detail}")
            }
            other => panic!("invalid default must fail closed, got {other:?}"),
        }
    }

    /// An INDEXED candidate wins over an EARLIER invalid one: a valid configured
    /// root must still resolve, so the fail-closed behavior cannot regress into
    /// refusing every call whenever any candidate happens to be misconfigured.
    #[test]
    fn resolve_project_arg_indexed_candidate_wins_over_earlier_invalid() {
        let cwd = PathBuf::from("/tmp/cg-stub-cwd");
        // The path as given, read against this process's current folder.
        let bare = std::env::current_dir().unwrap().join("proj");
        let joined = cwd.join("proj");
        let probe = stub_probe(vec![
            (joined, RootStatus::Invalid("bad".to_string())),
            (bare.clone(), RootStatus::Indexed),
        ]);
        assert_eq!(
            resolve_project_arg_with(Some("proj"), Some(&cwd), None, None, &probe, never_refused)
                .resolved(),
            Some(bare.as_path()),
            "an indexed later candidate must win over an earlier invalid one"
        );
    }

    /// With NO indexed candidate, the FIRST invalid diagnostic is surfaced (in
    /// candidate order: cwd-join before bare raw), so the reported reason belongs
    /// to the highest-priority misconfigured candidate.
    #[test]
    fn resolve_project_arg_reports_first_invalid_in_candidate_order() {
        let cwd = PathBuf::from("/tmp/cg-stub-cwd2");
        // The path as given, read against this process's current folder.
        let bare = std::env::current_dir().unwrap().join("proj");
        let joined = cwd.join("proj");
        let probe = stub_probe(vec![
            (joined, RootStatus::Invalid("first-invalid".to_string())),
            (bare, RootStatus::Invalid("second-invalid".to_string())),
        ]);
        match resolve_project_arg_with(Some("proj"), Some(&cwd), None, None, &probe, never_refused)
        {
            ProjectArg::InvalidConfig(detail) => assert_eq!(detail, "first-invalid"),
            other => panic!("expected InvalidConfig, got {other:?}"),
        }
    }

    /// All-absent candidates stay the genuine [`ProjectArg::NotIndexed`] "run
    /// `codegraph init`" case — an absent index is not a bad configuration.
    #[test]
    fn resolve_project_arg_all_absent_is_not_indexed() {
        let probe = stub_probe(vec![]);
        assert!(matches!(
            resolve_project_arg_with(
                Some("/tmp/cg-stub-absolute"),
                None,
                None,
                None,
                &probe,
                never_refused
            ),
            ProjectArg::NotIndexed
        ));
    }

    /// On Windows a `projectPath` that starts with two separators and names no
    /// share is refused as a network path, taken exactly as given, even when
    /// the folder it reads as once joined to the current directory
    /// (`\\server\` as `C:\server`) holds an index. Elsewhere the same text is
    /// an ordinary path and resolves as before.
    #[test]
    fn a_two_separator_project_path_that_names_no_share_is_refused_as_given() {
        let cwd = PathBuf::from(if cfg!(windows) {
            r"C:\cg-stub-cwd"
        } else {
            "/tmp/cg-stub-cwd"
        });
        for raw in [
            r"\\server\",
            r"\\server",
            r"\\server\\share\proj",
            "//server//share/proj",
        ] {
            let joined = cwd.join(raw);
            let probe = stub_probe(vec![(joined.clone(), RootStatus::Indexed)]);
            let resolved =
                resolve_project_arg_with(Some(raw), Some(&cwd), None, None, &probe, never_refused);
            if cfg!(windows) {
                match resolved {
                    ProjectArg::Refused(refused) => {
                        assert_eq!(refused.kind, RootRefusal::NetworkPath, "{raw}");
                        // Byte for byte: `PathBuf` equality compares
                        // components, which cannot tell `\\server\` from
                        // `\server`.
                        assert_eq!(
                            refused.spelled.as_os_str(),
                            std::ffi::OsStr::new(raw),
                            "{raw}"
                        );
                        assert_eq!(refused.resolved, None, "{raw}");
                    }
                    other => panic!("{raw} must be refused as a network path, got {other:?}"),
                }
            } else {
                assert_eq!(resolved.resolved(), Some(joined.as_path()), "{raw}");
            }
        }
    }

    /// The shared invalid-config message embeds the verbatim diagnostic AND the
    /// actionable remedy both front-ends surface.
    #[test]
    fn invalid_config_message_carries_detail_and_remedy() {
        let msg = invalid_config_message("refusing an unsafe index root /p: reason");
        assert!(
            msg.contains("refusing an unsafe index root /p: reason"),
            "{msg}"
        );
        assert!(msg.contains("CODEGRAPH_DIR"), "{msg}");
        assert!(msg.contains("unsafe"), "{msg}");
    }

    fn mark_indexed(path: &Path) {
        write_index_fixture(path, b"placeholder");
    }

    /// A stray `codegraph.db` with no published namespace — an interrupted
    /// copy, a stray touch — at a workspace root must not capture discovery:
    /// the sub-project scan still finds the real index below it (#1895).
    #[test]
    fn a_stray_database_file_does_not_capture_root_discovery() {
        let workspace = unindexed_dir("stray-db");
        std::fs::create_dir(workspace.path().join(".git")).unwrap();
        let stray = db_path_for(workspace.path()).expect("workspace resolves");
        std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
        std::fs::write(&stray, b"").unwrap();
        let child = workspace.path().join("service-a");
        mark_indexed(&child);

        assert!(!db_exists_for(workspace.path()));
        let resolved = resolve_server_root(workspace.path(), true);
        assert_eq!(resolved.root.as_deref(), Some(child.as_path()));
        assert!(resolved.via_subproject_scan);

        let nested = child.join("src");
        std::fs::create_dir_all(&nested).unwrap();
        assert_eq!(
            resolve_server_root(&nested, false).root.as_deref(),
            Some(child.as_path())
        );
        assert!(matches!(
            resolve_project_arg(workspace.path().to_str(), None, None, None),
            ProjectArg::NotIndexed
        ));
    }

    #[test]
    fn server_root_adopts_exactly_one_indexed_child_of_git_workspace() {
        let workspace = unindexed_dir("subscan-one");
        std::fs::create_dir(workspace.path().join(".git")).unwrap();
        let child = workspace.path().join("service-a");
        mark_indexed(&child);

        let resolved = resolve_server_root(workspace.path(), true);

        assert_eq!(resolved.root.as_deref(), Some(child.as_path()));
        assert!(resolved.via_subproject_scan);
        assert_eq!(resolved.candidates, vec![child]);
    }

    #[test]
    fn server_root_lists_multiple_children_in_deterministic_order_without_guessing() {
        let workspace = unindexed_dir("subscan-many");
        std::fs::write(workspace.path().join("Cargo.toml"), "[workspace]\n").unwrap();
        let b = workspace.path().join("service-b");
        let a = workspace.path().join("service-a");
        mark_indexed(&b);
        mark_indexed(&a);

        let resolved = resolve_server_root(workspace.path(), true);

        assert_eq!(resolved.root, None);
        assert_eq!(resolved.candidates, vec![a, b]);
        assert_eq!(
            format_subproject_candidates(Some(workspace.path()), resolved.candidates.as_slice()),
            "service-a, service-b"
        );
    }

    #[test]
    fn server_root_does_not_scan_a_non_workspace_or_filesystem_root() {
        let workspace = unindexed_dir("subscan-gate");
        let child = workspace.path().join("service-a");
        mark_indexed(&child);

        let no_manifest = resolve_server_root(workspace.path(), true);
        assert_eq!(no_manifest.root, None);
        assert!(no_manifest.candidates.is_empty());

        let filesystem_root = Path::new(if cfg!(windows) { r"C:\" } else { "/" });
        assert!(!eligible_for_subproject_scan(filesystem_root));
        if let Some(home) = home_dir() {
            assert!(
                !eligible_for_subproject_scan(&home),
                "the home directory is never a downward-scan root"
            );
        }
    }

    #[test]
    fn subproject_scan_honors_depth_skip_and_stop_descent_boundaries() {
        let workspace = unindexed_dir("subscan-bounds");
        std::fs::create_dir(workspace.path().join(".git")).unwrap();

        let depth_four = workspace.path().join("a/b/c/d");
        mark_indexed(&depth_four);
        mark_indexed(&workspace.path().join("x/y/z/u/v"));
        mark_indexed(&workspace.path().join("vendor/hidden"));
        mark_indexed(&workspace.path().join(".hidden/child"));
        mark_indexed(&depth_four.join("nested-index"));

        let resolved = resolve_server_root(workspace.path(), true);

        assert_eq!(resolved.root.as_deref(), Some(depth_four.as_path()));
        assert_eq!(resolved.candidates, vec![depth_four]);
    }

    #[test]
    fn truncated_scan_never_adopts() {
        // A workspace whose only indexed child sorts after more directories
        // than the scan may visit: a scan that stops early cannot know the
        // child is the only one, so it must not adopt it.
        let workspace = unindexed_dir("subscan-truncated");
        std::fs::create_dir(workspace.path().join(".git")).unwrap();
        for index in 0..10_050 {
            std::fs::create_dir(workspace.path().join(format!("a{index:05}"))).unwrap();
        }
        let only = workspace.path().join("zz-service");
        mark_indexed(&only);

        let resolved = resolve_server_root(workspace.path(), true);
        assert_eq!(resolved.root, None, "a truncated scan adopts nothing");
        assert!(!resolved.via_subproject_scan);
    }

    #[test]
    fn subproject_scan_stops_at_visit_budget() {
        let workspace = unindexed_dir("subscan-budget");
        std::fs::create_dir(workspace.path().join(".git")).unwrap();
        for index in 0..12 {
            std::fs::create_dir(workspace.path().join(format!("dir-{index:02}"))).unwrap();
        }
        mark_indexed(&workspace.path().join("dir-02"));
        mark_indexed(&workspace.path().join("dir-10"));
        let limits = |max_visits| SubprojectScanLimits {
            max_depth: 4,
            max_candidates: 64,
            max_visits,
            deadline: Instant::now() + Duration::from_secs(60),
        };

        // `.git` and dir-00 .. dir-04 are the first six entries: the budget
        // stops the walk before dir-10, and says so.
        let cut = scan_indexed_subprojects(workspace.path(), limits(6));
        assert!(cut.truncated);
        assert_eq!(cut.candidates, [workspace.path().join("dir-02")]);
        // The same budget on the same tree stops at the same entry.
        let again = scan_indexed_subprojects(workspace.path(), limits(6));
        assert_eq!(again.candidates, cut.candidates);

        let whole = scan_indexed_subprojects(workspace.path(), limits(10_000));
        assert!(!whole.truncated);
        assert_eq!(whole.candidates.len(), 2);

        let late = scan_indexed_subprojects(
            workspace.path(),
            SubprojectScanLimits {
                deadline: Instant::now(),
                ..limits(10_000)
            },
        );
        assert!(late.truncated, "the deadline stops the walk too");
    }

    #[test]
    fn a_truncated_scan_says_so_when_nothing_resolved() {
        let message = not_indexed_message(None, None, &[], true, None);
        assert!(message.contains("stopped after"), "{message}");
        assert!(
            !not_indexed_message(None, None, &[], false, None).contains("stopped after"),
            "a complete scan says nothing about stopping"
        );
    }

    /// sunerpy/codegraph-rust#269: creating an index is the user's decision.
    /// A message that mentions `codegraph init` only offers it, and tells the
    /// agent to say the project has no index and to wait for the user's
    /// consent; the rest of each message stays as it was.
    #[test]
    fn not_indexed_messages_offer_init_only_with_the_users_consent() {
        let explicit = not_indexed_message(Some("/no/such/project"), None, &[], false, None);
        let unresolved = not_indexed_message(None, None, &[], false, None);
        let truncated = not_indexed_message(None, None, &[], true, None);
        for message in [&explicit, &unresolved, &truncated] {
            assert!(
                message.contains("has no CodeGraph index yet, tell the user"),
                "{message}"
            );
            assert!(
                message.contains("offer to run `codegraph init .`"),
                "{message}"
            );
            assert!(
                message.contains("do not run it without the user's consent"),
                "{message}"
            );
            assert!(
                !message
                    .replace("offer to run `codegraph init .`", "")
                    .contains("codegraph init"),
                "every mention of `codegraph init` must be an offer: {message}"
            );
        }
        assert!(
            explicit.starts_with("No indexed project found for projectPath \"/no/such/project\"."),
            "{explicit}"
        );
        assert!(
            explicit.contains("Pass an absolute path to an indexed project"),
            "{explicit}"
        );
        assert!(
            unresolved.starts_with("No indexed project resolved."),
            "{unresolved}"
        );
        assert!(
            unresolved.contains("`projectPath`") && unresolved.contains("`--path <project>`"),
            "{unresolved}"
        );
        assert!(truncated.contains("stopped after"), "{truncated}");

        // With indexed sub-projects to choose from, the message names them and
        // does not bring up `codegraph init` at all.
        let base = Path::new("/workspace");
        let listed = not_indexed_message(None, Some(base), &[base.join("service-a")], false, None);
        assert!(!listed.contains("codegraph init"), "{listed}");
    }

    #[test]
    fn subproject_scan_caps_candidates_at_sixty_four() {
        let workspace = unindexed_dir("subscan-cap");
        std::fs::create_dir(workspace.path().join(".git")).unwrap();
        for index in 0..70 {
            mark_indexed(&workspace.path().join(format!("service-{index:02}")));
        }

        let candidates =
            find_indexed_subproject_roots(workspace.path(), 4, SUBPROJECT_SCAN_MAX_CANDIDATES);

        assert_eq!(candidates.len(), SUBPROJECT_SCAN_MAX_CANDIDATES);
        assert!(candidates[0].ends_with("service-00"));
        assert!(candidates[63].ends_with("service-63"));
    }

    #[test]
    fn discovery_retries_upward_immediately_but_throttles_child_scan_for_five_seconds() {
        let workspace = unindexed_dir("subscan-retry");
        std::fs::create_dir(workspace.path().join(".git")).unwrap();
        let started = Instant::now();
        let mut discovery = ServerRootDiscovery::new(Some(workspace.path().to_path_buf()));

        let first = discovery
            .resolve_at(started, true)
            .expect("search path configured");
        assert_eq!(first.root, None);

        let child = workspace.path().join("later");
        mark_indexed(&child);
        let too_soon = discovery
            .resolve_at(started + Duration::from_secs(4), false)
            .expect("search path configured");
        assert_eq!(too_soon.root, None);

        let due = discovery
            .resolve_at(started + Duration::from_secs(5), false)
            .expect("search path configured");
        assert_eq!(due.root.as_deref(), Some(child.as_path()));
    }

    #[test]
    fn ambiguous_subprojects_are_named_in_the_existing_tool_error_shape() {
        let base = Path::new("/workspace");
        let message = not_indexed_message(
            None,
            Some(base),
            &[base.join("service-b"), base.join("service-a")],
            false,
            None,
        );
        assert!(message.starts_with("No indexed project resolved."));
        assert!(message.contains("service-a, service-b"));
        assert!(message.contains("projectPath"));
    }

    // === Folders CodeGraph never opens as a project ==========================

    /// The folder name the checks below refuse, standing in for the home
    /// directory's credential folders and the system folders.
    const SENSITIVE: &str = "cg-sensitive";

    /// Refuses a path with a [`SENSITIVE`] component, and so everything below
    /// it, the way a credential folder is refused.
    fn refuse_tree(path: &Path) -> Option<Refused> {
        path.components()
            .any(|component| component.as_os_str() == SENSITIVE)
            .then(|| Refused {
                kind: RootRefusal::SensitiveHome,
                spelled: path.to_path_buf(),
                resolved: None,
            })
    }

    /// Refuses a path named [`SENSITIVE`] but not the folders below it, the
    /// way a system folder is refused.
    fn refuse_exact(path: &Path) -> Option<Refused> {
        (path.file_name() == Some(std::ffi::OsStr::new(SENSITIVE))).then(|| Refused {
            kind: RootRefusal::SensitiveSystem,
            spelled: path.to_path_buf(),
            resolved: None,
        })
    }

    /// A classifier that records every path it is asked about and finds an
    /// index only at the `indexed` paths.
    fn recording_probe<'a>(
        indexed: &'a [PathBuf],
        probed: &'a std::cell::RefCell<Vec<PathBuf>>,
    ) -> impl Fn(&Path) -> RootStatus + 'a {
        move |candidate: &Path| {
            probed.borrow_mut().push(candidate.to_path_buf());
            if indexed.iter().any(|path| path == candidate) {
                RootStatus::Indexed
            } else {
                RootStatus::Absent
            }
        }
    }

    #[test]
    fn a_refused_project_path_candidate_is_never_probed() {
        let refused = PathBuf::from("/home/u/cg-sensitive/tool");
        let default = PathBuf::from("/srv/cg-sensitive/app");
        let indexed = [refused.clone(), default.clone(), PathBuf::from("/work/app")];
        let probed = std::cell::RefCell::new(Vec::new());
        let probe = recording_probe(&indexed, &probed);
        let resolve = |raw: &str, cwd: &str| {
            resolve_project_arg_with(
                Some(raw),
                Some(Path::new(cwd)),
                Some(&default),
                None,
                &probe,
                refuse_tree,
            )
        };

        match resolve("/home/u/cg-sensitive/tool", "/elsewhere") {
            ProjectArg::Refused(refusal) => assert_eq!(refusal.spelled, refused),
            other => panic!("an indexed folder in a sensitive one was not refused: {other:?}"),
        }
        assert!(probed.borrow().is_empty(), "probed {:?}", probed.borrow());
        // Relative: the candidate joined to the cwd is refused before any probe.
        assert!(matches!(
            resolve("tool", "/home/u/cg-sensitive"),
            ProjectArg::Refused(_)
        ));
        assert!(probed.borrow().is_empty(), "probed {:?}", probed.borrow());
        // The default project a bare name matches is refused, and not probed.
        match resolve("app", "/elsewhere") {
            ProjectArg::Refused(refusal) => assert_eq!(refusal.spelled, default),
            other => panic!("the default matched by name was not refused: {other:?}"),
        }
        assert!(!probed.borrow().contains(&default), "{:?}", probed.borrow());
        // An indexed candidate ahead of the refused one is served.
        assert_eq!(
            resolve("app", "/work").resolved(),
            Some(Path::new("/work/app"))
        );
    }

    #[test]
    fn a_refused_default_project_is_not_served_and_says_why() {
        let sensitive = PathBuf::from("/home/u/cg-sensitive");
        let project = PathBuf::from("/work/app");
        let indexed = [sensitive.clone(), project.clone()];
        let probed = std::cell::RefCell::new(Vec::new());
        let probe = recording_probe(&indexed, &probed);
        let earlier = refuse_tree(Path::new("/home/u/cg-sensitive/zed")).unwrap();
        let resolve = |raw: Option<&str>, default: Option<&Path>, remembered: Option<&Refused>| {
            resolve_project_arg_with(raw, None, default, remembered, &probe, refuse_tree)
        };

        match resolve(None, Some(&sensitive), None) {
            ProjectArg::DefaultRefused(refusal) => assert_eq!(refusal.spelled, sensitive),
            other => panic!("a sensitive default was not refused: {other:?}"),
        }
        assert!(probed.borrow().is_empty(), "probed {:?}", probed.borrow());
        // What the session refused earlier explains a call with no default.
        for default in [None, Some(Path::new("/home/u"))] {
            match resolve(None, default, Some(&earlier)) {
                ProjectArg::DefaultRefused(refusal) => assert_eq!(refusal, earlier),
                other => panic!("the earlier refusal was not explained: {other:?}"),
            }
            assert!(matches!(
                resolve(None, default, None),
                ProjectArg::NotIndexed
            ));
        }
        // An indexed default is served, and a projectPath decides for itself.
        assert_eq!(
            resolve(None, Some(&project), Some(&earlier)).resolved(),
            Some(project.as_path())
        );
        assert!(matches!(
            resolve(Some("/work/none"), None, Some(&earlier)),
            ProjectArg::NotIndexed
        ));
    }

    #[test]
    fn refusals_name_the_folder_and_never_offer_init() {
        let refused = |kind, spelled: &str, resolved: Option<&str>| Refused {
            kind,
            spelled: PathBuf::from(spelled),
            resolved: resolved.map(PathBuf::from),
        };
        let home = refused(RootRefusal::SensitiveHome, "/home/u/.ssh", None);
        let linked = refused(
            RootRefusal::SensitiveHome,
            "/links/keys",
            Some("/home/u/.ssh"),
        );
        let system = refused(RootRefusal::SensitiveSystem, "/etc", None);
        let network = refused(
            RootRefusal::NetworkPath,
            "Z:/proj",
            Some("//server/share/proj"),
        );
        assert_eq!(
            refusal_message(&home),
            "Refusing to operate on sensitive directory: /home/u/.ssh"
        );
        assert_eq!(
            refusal_message(&linked),
            "Refusing to operate on sensitive directory: /links/keys (resolves to /home/u/.ssh)"
        );
        assert_eq!(
            refusal_message(&system),
            "Refusing to operate on sensitive system directory: /etc"
        );
        assert_eq!(
            refusal_message(&network),
            "Refusing to operate on a network or device path: Z:/proj (resolves to //server/share/proj)"
        );
        for refusal in [&home, &linked, &system, &network] {
            let explained = default_refused_message(refusal, false);
            assert!(explained.starts_with("No default project:"), "{explained}");
            assert!(explained.contains(&refusal_message(refusal)), "{explained}");
            assert!(explained.contains("`projectPath`"), "{explained}");
            let notice = default_refusal_notice(refusal, false);
            assert!(notice.starts_with("[CodeGraph MCP] Refusing to operate on"));
            for text in [refusal_message(refusal), explained, notice] {
                assert!(!text.contains("codegraph init"), "{text}");
            }
        }
        assert!(default_refused_message(&home, false).contains("is a sensitive directory"));
        let explained = default_refused_message(&network, false);
        assert!(
            explained.contains("is a network or device path"),
            "{explained}"
        );
        assert!(explained.contains("on a local drive"), "{explained}");
    }

    #[test]
    fn a_refused_folder_is_never_the_server_root() {
        // Refused where it starts: not walked up from, and not scanned below.
        let base = unindexed_dir("guard-start");
        let start = base.path().join(SENSITIVE);
        std::fs::create_dir_all(start.join(".git")).unwrap();
        mark_indexed(base.path());
        mark_indexed(&start.join("service-a"));
        let resolved = resolve_server_root_with(&start, true, refuse_tree);
        assert_eq!(resolved.root, None);
        assert!(resolved.candidates.is_empty(), "{resolved:?}");
        assert_eq!(resolved.refusal.map(|refusal| refusal.spelled), Some(start));

        // Refused where the upward walk lands.
        let base = unindexed_dir("guard-landing");
        let landing = base.path().join(SENSITIVE);
        mark_indexed(&landing);
        let below = landing.join("sub");
        std::fs::create_dir_all(&below).unwrap();
        let resolved = resolve_server_root_with(&below, true, refuse_exact);
        assert_eq!(resolved.root, None);
        assert_eq!(
            resolved.refusal.map(|refusal| refusal.spelled),
            Some(landing.clone())
        );

        // The only sub-project the scan finds is refused, so nothing is left.
        let workspace = unindexed_dir("guard-sole");
        std::fs::create_dir(workspace.path().join(".git")).unwrap();
        let sole = workspace.path().join(SENSITIVE);
        mark_indexed(&sole);
        let resolved = resolve_server_root_with(workspace.path(), true, refuse_exact);
        assert_eq!(resolved.root, None);
        assert!(resolved.candidates.is_empty(), "{resolved:?}");
        assert_eq!(resolved.refusal.map(|refusal| refusal.spelled), Some(sole));

        // Beside another, it is not listed, and neither is adopted.
        let workspace = unindexed_dir("guard-mixed");
        std::fs::create_dir(workspace.path().join(".git")).unwrap();
        mark_indexed(&workspace.path().join(SENSITIVE));
        let other = workspace.path().join("service-a");
        mark_indexed(&other);
        let resolved = resolve_server_root_with(workspace.path(), true, refuse_exact);
        assert_eq!(resolved.root, None);
        assert_eq!(resolved.candidates, vec![other]);
        assert_eq!(resolved.refusal, None);
    }

    #[test]
    fn discovery_says_once_why_it_has_no_default_project() {
        let base = unindexed_dir("guard-discovery");
        let start = base.path().join(SENSITIVE);
        std::fs::create_dir_all(&start).unwrap();
        let mut discovery = ServerRootDiscovery::with_guard(Some(start.clone()), refuse_tree);
        let resolution = discovery
            .startup_resolution()
            .expect("search path configured");
        let refused = resolution.refusal.clone().expect("the start is refused");
        let notice = discovery
            .refusal_notice(&refused)
            .expect("said the first time");
        assert!(
            notice.contains("Refusing to operate on sensitive directory")
                && notice.contains("No default project"),
            "{notice}"
        );
        assert_eq!(discovery.refusal_notice(&refused), None, "said once");
        let retried = discovery
            .retry_resolution()
            .expect("search path configured");
        assert_eq!(retried.refusal.as_ref(), Some(&refused));
        assert_eq!(
            discovery.scan_notice(&retried),
            None,
            "a retry repeats nothing"
        );
        assert_eq!(discovery.default_refusal(), Some(&refused));

        // A refused client root explains a session with no default project,
        // until a root is adopted.
        let plain = unindexed_dir("guard-discovery-plain");
        let mut discovery =
            ServerRootDiscovery::with_guard(Some(plain.path().to_path_buf()), refuse_tree);
        let _ = discovery.startup_resolution();
        assert_eq!(discovery.default_refusal(), None);
        let client = refuse_tree(&start).unwrap();
        let notice = discovery
            .refuse_client_root(client.clone())
            .expect("said the first time");
        assert!(
            notice.contains("not adopted as the default project"),
            "{notice}"
        );
        assert_eq!(discovery.refuse_client_root(client.clone()), None);
        assert_eq!(discovery.default_refusal(), Some(&client));
        discovery.clear_candidates();
        assert_eq!(discovery.default_refusal(), None);
    }

    #[test]
    fn a_refused_client_root_is_not_adopted() {
        let base = unindexed_dir("guard-client");
        let sensitive = base.path().join(SENSITIVE);
        mark_indexed(&sensitive);
        let project = indexed_project("guard-client-ok");
        let uri = |path: &Path| format!("file://{}", path.display());
        let mut roots = WorkspaceRoots::with_guard(refuse_tree);
        let mut default_project = None;

        let adopted = roots.adopt_from_initialize(
            &mut default_project,
            None,
            Some(&json!({ "rootUri": uri(&sensitive) })),
        );
        assert_eq!(adopted, None);
        assert_eq!(default_project, None);
        let refused = roots.take_refused().expect("the client root was refused");
        assert_eq!(refused.spelled, sensitive);
        assert_eq!(roots.take_refused(), None);

        // The next root the client lists is still adopted.
        let adopted = roots.adopt_from_roots_result(
            &mut default_project,
            None,
            Some(&json!({ "roots": [
                { "uri": uri(&sensitive), "name": "settings" },
                { "uri": uri(project.path()), "name": "proj" }
            ] })),
        );
        assert_eq!(adopted.as_deref(), Some(project.path()));
        assert_eq!(default_project.as_deref(), Some(project.path()));
        assert_eq!(
            roots.take_refused().map(|refusal| refusal.spelled),
            Some(sensitive)
        );
    }

    #[test]
    fn a_refused_default_is_not_an_indexed_one() {
        let base = unindexed_dir("guard-default");
        let sensitive = base.path().join(SENSITIVE);
        mark_indexed(&sensitive);
        let project = indexed_project("guard-default-ok");
        assert!(!has_indexed_default_with(Some(&sensitive), refuse_tree));
        assert!(has_indexed_default_with(Some(project.path()), refuse_tree));
        assert!(!has_indexed_default_with(None, refuse_tree));
    }

    /// `spelled`, a fixture path written from `/`, as an absolute path on
    /// this platform: as written on Unix, on drive `C:` with `\` on Windows.
    /// There a path with a root and no drive is relative: it is read against
    /// the current drive, as Win32 reads it, so a probe or a guard keyed on
    /// the bare spelling would never see the candidate resolution builds.
    fn fixture_path(spelled: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!("C:{}", spelled.replace('/', "\\")))
        } else {
            PathBuf::from(spelled)
        }
    }

    /// A `projectPath` below an indexed project, existing or not, resolves to
    /// that project by walking up its lexical parents; the folders are asked
    /// in order, from the path itself up to the project.
    #[test]
    fn a_project_path_inside_an_indexed_project_walks_up_to_it() {
        let project = fixture_path("/work/cg-walk/app");
        let indexed = [project.clone()];
        let probed = std::cell::RefCell::new(Vec::new());
        let probe = recording_probe(&indexed, &probed);
        for raw in [
            fixture_path("/work/cg-walk/app/src"),
            fixture_path("/work/cg-walk/app/src/missing/x.ts"),
        ] {
            let raw = raw.to_str().unwrap();
            probed.borrow_mut().clear();
            let resolved =
                resolve_project_arg_with(Some(raw), None, None, None, &probe, never_refused);
            assert_eq!(resolved.resolved(), Some(project.as_path()), "{raw}");
            assert_eq!(probed.borrow().last(), Some(&project), "{raw}");
        }
        // Relative to the cwd as well.
        let resolved = resolve_project_arg_with(
            Some("src/lib"),
            Some(&project),
            None,
            None,
            &probe,
            never_refused,
        );
        assert_eq!(resolved.resolved(), Some(project.as_path()));
        // Nothing indexed above: still the not-indexed answer.
        let elsewhere = fixture_path("/elsewhere/cg-walk/x");
        assert!(matches!(
            resolve_project_arg_with(
                Some(elsewhere.to_str().unwrap()),
                None,
                None,
                None,
                &probe,
                never_refused
            ),
            ProjectArg::NotIndexed
        ));
    }

    /// A candidate that is a regular file stands for the folder holding it.
    #[test]
    fn a_project_path_naming_a_file_resolves_through_its_folder() {
        let project = unindexed_dir("walk-file");
        let src = project.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.ts"), "export const a = 1;\n").unwrap();
        let indexed = [project.path().to_path_buf()];
        let probed = std::cell::RefCell::new(Vec::new());
        let probe = recording_probe(&indexed, &probed);
        let raw = src.join("a.ts");
        let resolved = resolve_project_arg_with(
            Some(raw.to_str().unwrap()),
            None,
            None,
            None,
            &probe,
            never_refused,
        );
        assert_eq!(resolved.resolved(), Some(project.path()));
        // A file whose folder is itself the indexed project.
        let at_root = project.path().join("README.md");
        std::fs::write(&at_root, "# x\n").unwrap();
        let resolved = resolve_project_arg_with(
            Some(at_root.to_str().unwrap()),
            None,
            None,
            None,
            &probe,
            never_refused,
        );
        assert_eq!(resolved.resolved(), Some(project.path()));
    }

    /// A file in a folder the guard refuses gets that folder's refusal, as
    /// `/etc/hosts` gets `/etc`'s; the folder is checked before it is probed.
    #[test]
    fn a_file_in_a_refused_folder_is_refused_as_that_folder() {
        let base = unindexed_dir("walk-refused-file");
        let refused = base.path().join(SENSITIVE);
        std::fs::create_dir_all(&refused).unwrap();
        std::fs::write(refused.join("hosts"), "127.0.0.1 localhost\n").unwrap();
        let indexed = [refused.clone()];
        let probed = std::cell::RefCell::new(Vec::new());
        let probe = recording_probe(&indexed, &probed);
        let raw = refused.join("hosts");
        match resolve_project_arg_with(
            Some(raw.to_str().unwrap()),
            None,
            None,
            None,
            &probe,
            refuse_exact,
        ) {
            ProjectArg::Refused(refusal) => assert_eq!(refusal.spelled, refused),
            other => panic!("a file in a refused folder was not refused: {other:?}"),
        }
        assert!(!probed.borrow().contains(&refused), "{:?}", probed.borrow());
    }

    /// The root the walk lands on is checked like a candidate: `/x/sys/a`
    /// walking up into an index of the refused `/x/sys` is refused.
    #[test]
    fn the_root_a_walk_lands_on_is_checked_too() {
        let refused = fixture_path("/work/cg-walk").join(SENSITIVE);
        let indexed = [refused.clone()];
        let probed = std::cell::RefCell::new(Vec::new());
        let probe = recording_probe(&indexed, &probed);
        let raw = refused.join("missing/x");
        match resolve_project_arg_with(
            Some(raw.to_str().unwrap()),
            None,
            None,
            None,
            &probe,
            refuse_exact,
        ) {
            ProjectArg::Refused(refusal) => assert_eq!(refusal.spelled, refused),
            other => panic!("the root the walk landed on was not refused: {other:?}"),
        }
    }

    /// An indexed candidate is used as it was before any walk: the default
    /// project a bare name matches wins over a folder above the cwd.
    #[test]
    fn an_indexed_candidate_wins_over_a_walk_from_an_earlier_one() {
        let above_cwd = fixture_path("/work/cg-walk/outer");
        let default = fixture_path("/srv/cg-walk/app");
        let indexed = [above_cwd.clone(), default.clone()];
        let probed = std::cell::RefCell::new(Vec::new());
        let probe = recording_probe(&indexed, &probed);
        let resolved = resolve_project_arg_with(
            Some("app"),
            Some(&above_cwd.join("inner")),
            Some(&default),
            None,
            &probe,
            never_refused,
        );
        assert_eq!(resolved.resolved(), Some(default.as_path()));
    }

    /// An unsafe `CODEGRAPH_DIR` is still the configuration error, wherever
    /// the walk goes.
    #[test]
    fn an_invalid_configuration_is_still_reported_by_a_walking_path() {
        let probe = |_: &Path| RootStatus::Invalid("unsafe root".to_string());
        let raw = fixture_path("/work/cg-walk/app/src/a.ts");
        match resolve_project_arg_with(
            Some(raw.to_str().unwrap()),
            None,
            None,
            None,
            &probe,
            never_refused,
        ) {
            ProjectArg::InvalidConfig(detail) => assert_eq!(detail, "unsafe root"),
            other => panic!("expected InvalidConfig, got {other:?}"),
        }
    }

    /// `.` and `..` are folded before anything is asked, as the CLI and
    /// upstream's `path.resolve` fold them: `proj/../other` names `other`,
    /// so neither the exact pass nor the walk starts inside `proj`, and a
    /// path folded back into `proj` is inside it.
    #[test]
    fn a_dot_dot_is_folded_before_the_project_path_resolves() {
        let project = fixture_path("/work/cg-dots/proj");
        let indexed = [project.clone()];
        let probed = std::cell::RefCell::new(Vec::new());
        let probe = recording_probe(&indexed, &probed);
        for (raw, cwd) in [
            (fixture_path("/work/cg-dots/proj/../other"), None),
            (fixture_path("/work/cg-dots/proj/../other/src/b.ts"), None),
            (fixture_path("/work/cg-dots/proj/src/../../other"), None),
            (PathBuf::from("../other"), Some(project.as_path())),
            (PathBuf::from("src/../../other/x"), Some(project.as_path())),
        ] {
            let raw = raw.to_str().unwrap();
            probed.borrow_mut().clear();
            let resolved =
                resolve_project_arg_with(Some(raw), cwd, None, None, &probe, never_refused);
            assert!(
                matches!(resolved, ProjectArg::NotIndexed),
                "{raw}: {resolved:?}"
            );
            assert!(
                !probed.borrow().contains(&project),
                "{raw}: probed {:?}",
                probed.borrow()
            );
        }
        for raw in [
            fixture_path("/work/cg-dots/other/../proj/src"),
            fixture_path("/work/cg-dots/proj/./src/."),
        ] {
            let raw = raw.to_str().unwrap();
            match resolve_project_arg_with(Some(raw), None, None, None, &probe, never_refused) {
                ProjectArg::Walked { root, start } => {
                    assert_eq!(root, project, "{raw}");
                    assert_eq!(start, project.join("src"), "{raw}");
                }
                other => panic!("{raw} did not walk up to the project: {other:?}"),
            }
        }
    }

    /// A probe that reads a relative path against this process's current
    /// folder, as the file system does, and finds an index only at `indexed`.
    /// It records every path it is asked about, as given.
    fn current_folder_probe<'a>(
        indexed: &'a Path,
        probed: &'a std::cell::RefCell<Vec<PathBuf>>,
    ) -> impl Fn(&Path) -> RootStatus + 'a {
        let here = std::env::current_dir().unwrap();
        move |candidate: &Path| {
            probed.borrow_mut().push(candidate.to_path_buf());
            if root_guard::fold_dots(&here.join(candidate)) == indexed {
                RootStatus::Indexed
            } else {
                RootStatus::Absent
            }
        }
    }

    /// The path as given is read against this process's current folder, as
    /// upstream's `path.resolve` reads it, and made absolute before it is
    /// folded: from a session in a folder inside a project, `../../other`
    /// names the project's sibling, and the walk asks only absolute folders,
    /// so `..` is never read as a folder above `../..`.
    #[test]
    fn a_relative_project_path_is_read_against_the_current_folder() {
        let here = std::env::current_dir().unwrap();
        let project = here.parent().unwrap().to_path_buf();
        let probed = std::cell::RefCell::new(Vec::new());
        let probe = current_folder_probe(&project, &probed);
        for cwd in [Some(here.as_path()), None] {
            for raw in [
                "../../cg-r2-missing-other",
                "../../cg-r2-missing-other/src/b.ts",
                "../../cg-r2-missing-other/src/missing/x.ts",
                "x/../../../cg-r2-missing-other",
            ] {
                probed.borrow_mut().clear();
                let resolved =
                    resolve_project_arg_with(Some(raw), cwd, None, None, &probe, never_refused);
                assert!(
                    matches!(resolved, ProjectArg::NotIndexed),
                    "{raw} from {cwd:?}: {resolved:?}"
                );
                assert!(
                    probed.borrow().iter().all(|path| path.is_absolute()),
                    "{raw} from {cwd:?}: probed {:?}",
                    probed.borrow()
                );
            }
        }
        // A name of an index in the current folder resolves to its absolute
        // path.
        let named = here.join("cg-r2-missing-sub");
        let probed = std::cell::RefCell::new(Vec::new());
        let probe = current_folder_probe(&named, &probed);
        let resolved = resolve_project_arg_with(
            Some("cg-r2-missing-sub"),
            None,
            None,
            None,
            &probe,
            never_refused,
        );
        assert_eq!(resolved.resolved(), Some(named.as_path()), "{resolved:?}");
    }

    /// Which folders a relative `projectPath` makes resolution ask, as each
    /// kind of session reads it. A proxied session's path is read against
    /// its start only, never against this process's current folder, which
    /// is the daemon's, and walked up from. In a session that knows no folder
    /// of its own the path is asked about as an index root only: no file's
    /// folder, no walk. An absolute path is read the same way in every
    /// session.
    #[test]
    fn a_relative_project_path_is_read_as_the_session_reads_it() {
        let here = std::env::current_dir().unwrap();
        let base = fixture_path("/work/cg-rel");
        let project = base.join("proj");
        let start = project.join("src");
        let server = base.join("elsewhere");
        let indexed = [project.clone()];
        let probed = std::cell::RefCell::new(Vec::new());
        let probe = recording_probe(&indexed, &probed);
        let resolve = |raw: &str, relative: RelativeBase<'_>| {
            probed.borrow_mut().clear();
            let resolved = resolve_project_arg_from_with(
                Some(raw),
                relative,
                None,
                None,
                &probe,
                never_refused,
            );
            (resolved, probed.borrow().clone())
        };

        // Proxied: `x` is `proj/src/x`, answered by `proj`; nothing under
        // this process's current folder is asked.
        let (resolved, asked) = resolve("x", RelativeBase::SessionStart(&start));
        match resolved {
            ProjectArg::Walked { root, start: from } => {
                assert_eq!(root, project);
                assert_eq!(from, start.join("x"));
            }
            other => panic!("`x` from the start: {other:?}"),
        }
        assert_eq!(asked.first(), Some(&start.join("x")), "{asked:?}");
        assert!(
            asked.iter().all(|path| !path.starts_with(&here)),
            "{asked:?}"
        );
        let (resolved, asked) = resolve("..", RelativeBase::SessionStart(&start));
        assert_eq!(resolved.resolved(), Some(project.as_path()), "{resolved:?}");
        assert_eq!(asked, vec![project.clone()]);

        // No folder of the session's: the server's folder and this
        // process's current folder are asked, as index roots, and nothing
        // else.
        let (resolved, asked) = resolve("x", RelativeBase::ServerFolder(Some(&server)));
        assert!(matches!(resolved, ProjectArg::NotIndexed), "{resolved:?}");
        assert_eq!(asked, vec![server.join("x"), folded(&here.join("x"))]);
        let (resolved, _) = resolve("../proj", RelativeBase::ServerFolder(Some(&server)));
        assert_eq!(resolved.resolved(), Some(project.as_path()), "{resolved:?}");

        // The working directory: walked up from, this process's current
        // folder asked too.
        let (resolved, asked) = resolve("x", RelativeBase::WorkingDirectory(Some(&start)));
        assert_eq!(resolved.resolved(), Some(project.as_path()), "{resolved:?}");
        assert!(asked.contains(&folded(&here.join("x"))), "{asked:?}");

        let inside = start.join("x");
        let absolute = inside.to_str().unwrap();
        for relative in [
            RelativeBase::SessionStart(&start),
            RelativeBase::ServerFolder(Some(&server)),
            RelativeBase::WorkingDirectory(Some(&server)),
        ] {
            let (resolved, _) = resolve(absolute, relative);
            assert_eq!(
                resolved.resolved(),
                Some(project.as_path()),
                "{relative:?}: {resolved:?}"
            );
        }
    }

    /// The walk goes up absolute folders only. Were a path spelled with `.`
    /// or `..` to reach it, the walk stops there: `..` above `../..` is a
    /// folder below it, read against the current folder.
    #[test]
    fn the_walk_stops_at_a_folder_spelled_with_dots() {
        let probe = |candidate: &Path| {
            if candidate == Path::new("..") || candidate == Path::new(".") {
                RootStatus::Indexed
            } else {
                RootStatus::Absent
            }
        };
        for start in ["../../other", "../other/src", "./x"] {
            assert_eq!(
                find_nearest_indexed_root_with(Path::new(start), &probe),
                None,
                "{start}"
            );
        }
        let indexed = [fixture_path("/work/cg-dots/proj")];
        let probed = std::cell::RefCell::new(Vec::new());
        let probe = recording_probe(&indexed, &probed);
        assert_eq!(
            find_nearest_indexed_root_with(&fixture_path("/work/cg-dots/proj/src/x"), &probe),
            Some(indexed[0].clone())
        );
    }

    /// The folded candidate is the one checked: `<refused>/x/..` is the
    /// refused folder itself, refused before anything is probed.
    #[test]
    fn the_folded_candidate_is_the_one_checked() {
        let refused = fixture_path("/work/cg-dots").join(SENSITIVE);
        let probed = std::cell::RefCell::new(Vec::new());
        let probe = recording_probe(&[], &probed);
        let raw = refused.join("x").join("..");
        match resolve_project_arg_with(
            Some(raw.to_str().unwrap()),
            None,
            None,
            None,
            &probe,
            refuse_exact,
        ) {
            ProjectArg::Refused(refusal) => assert_eq!(refusal.spelled, refused),
            other => panic!(
                "{} was not refused as {}: {other:?}",
                raw.display(),
                refused.display()
            ),
        }
        assert!(probed.borrow().is_empty(), "probed {:?}", probed.borrow());
    }

    /// A link to a file names the file it leads to, and the folder holding
    /// that file is checked too: a link in a project to a file in a refused
    /// folder is refused for that folder, as a link to `/etc/hosts` is for
    /// `/etc`, before anything is probed. A link to an ordinary file is
    /// answered as the folder holding the link.
    #[cfg(unix)]
    #[test]
    fn a_link_to_a_file_in_a_refused_folder_is_refused_for_its_target() {
        let base = unindexed_dir("walk-link-target");
        let refused = base.path().join(SENSITIVE);
        std::fs::create_dir_all(&refused).unwrap();
        std::fs::write(refused.join("hosts"), "127.0.0.1 localhost\n").unwrap();
        std::fs::write(base.path().join("notes.txt"), "notes\n").unwrap();
        let project = base.path().join("proj");
        let src = project.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::os::unix::fs::symlink(refused.join("hosts"), src.join("hosts-link")).unwrap();
        std::os::unix::fs::symlink(base.path().join("notes.txt"), src.join("notes-link")).unwrap();
        let indexed = [project.clone()];
        let probed = std::cell::RefCell::new(Vec::new());
        let probe = recording_probe(&indexed, &probed);
        let link = src.join("hosts-link");
        match resolve_project_arg_with(
            Some(link.to_str().unwrap()),
            None,
            None,
            None,
            &probe,
            refuse_exact,
        ) {
            ProjectArg::Refused(refusal) => {
                assert_eq!(refusal.spelled, std::fs::canonicalize(&refused).unwrap());
            }
            other => panic!("a link to a file in a refused folder was answered: {other:?}"),
        }
        assert!(probed.borrow().is_empty(), "probed {:?}", probed.borrow());
        let ordinary = src.join("notes-link");
        let resolved = resolve_project_arg_with(
            Some(ordinary.to_str().unwrap()),
            None,
            None,
            None,
            &probe,
            refuse_exact,
        );
        assert_eq!(resolved.resolved(), Some(project.as_path()));
    }

    /// On Windows a network path is refused before anything asks the file
    /// system about it: no probe, and no look at whether it names a file.
    #[cfg(windows)]
    #[test]
    fn a_network_project_path_is_refused_before_any_probe() {
        let probed = std::cell::RefCell::new(Vec::new());
        let probe = recording_probe(&[], &probed);
        for raw in [r"\\server\share\proj\a.ts", r"\\?\UNC\server\share\proj"] {
            match resolve_project_arg_with(
                Some(raw),
                Some(Path::new(r"C:\cg-walk")),
                None,
                None,
                &probe,
                root_guard::sensitive_refusal,
            ) {
                ProjectArg::Refused(refusal) => {
                    assert_eq!(refusal.kind, RootRefusal::NetworkPath, "{raw}");
                }
                other => panic!("{raw} was not refused as a network path: {other:?}"),
            }
        }
        assert!(probed.borrow().is_empty(), "probed {:?}", probed.borrow());
    }

    thread_local! {
        /// Every path [`recording_guard`] was asked about, in order, and the
        /// one spelling it refuses.
        static GUARD_LOG: std::cell::RefCell<(Vec<PathBuf>, PathBuf)> =
            const { std::cell::RefCell::new((Vec::new(), PathBuf::new())) };
    }

    /// A sensitive-folder check that records every path it is asked about
    /// and refuses only the spelling set in [`GUARD_LOG`], byte for byte: the
    /// same path joined to a folder or folded is not refused.
    fn recording_guard(path: &Path) -> Option<Refused> {
        GUARD_LOG.with(|log| {
            let mut log = log.borrow_mut();
            log.0.push(path.to_path_buf());
            (path.as_os_str() == log.1.as_os_str()).then(|| Refused {
                kind: RootRefusal::SensitiveHome,
                spelled: path.to_path_buf(),
                resolved: None,
            })
        })
    }

    /// The path as given is checked before it is joined to a folder, folded
    /// or probed, in every kind of session: a spelling that a join or a fold
    /// changes is checked as it was given (on Windows `\??\C:\x` joined to a
    /// folder is a folder below it, which no longer reads as `C:\x`). A
    /// proxied session's relative path is joined to its start only, since
    /// the check reads a relative path against this process's current
    /// folder, which is the daemon's. A refused path is the only path
    /// checked, so nothing else is checked or stat'ed, and nothing is probed.
    #[test]
    fn the_path_as_given_is_checked_before_it_is_joined_or_folded() {
        let cwd = fixture_path("/work/cg-given/cwd");
        let start = fixture_path("/work/cg-given/start");
        let nt = PathBuf::from(r"\??\D:\cg-given\home\.ssh");
        let dotted_absolute = fixture_path("/work/cg-given/x/../cg-sensitive");
        let dotted = PathBuf::from("x/../cg-sensitive");
        let mut cases = Vec::new();
        for base in [
            RelativeBase::WorkingDirectory(Some(&cwd)),
            RelativeBase::ServerFolder(Some(&cwd)),
        ] {
            for raw in [&nt, &dotted_absolute, &dotted] {
                cases.push((base, raw.clone(), raw.clone()));
            }
        }
        let proxied = RelativeBase::SessionStart(&start);
        cases.push((proxied, dotted_absolute.clone(), dotted_absolute.clone()));
        cases.push((proxied, dotted.clone(), start.join(&dotted)));
        for (base, raw, checked) in cases {
            GUARD_LOG.with(|log| *log.borrow_mut() = (Vec::new(), checked.clone()));
            let probed = std::cell::RefCell::new(Vec::new());
            let probe = recording_probe(&[], &probed);
            let raw = raw.to_str().unwrap();
            let resolved =
                resolve_project_arg_from_with(Some(raw), base, None, None, &probe, recording_guard);
            let guarded = GUARD_LOG.with(|log| std::mem::take(&mut log.borrow_mut().0));
            assert!(
                matches!(&resolved, ProjectArg::Refused(refusal)
                    if refusal.spelled.as_os_str() == checked.as_os_str()),
                "{base:?} {raw}: {resolved:?}; checked {guarded:?}"
            );
            assert_eq!(
                guarded
                    .iter()
                    .map(|path| path.as_os_str())
                    .collect::<Vec<_>>(),
                [checked.as_os_str()],
                "{base:?} {raw}: checked"
            );
            assert!(
                probed.borrow().is_empty(),
                "{base:?} {raw}: probed {:?}",
                probed.borrow()
            );
        }
    }

    /// On Windows a spelling that Rust's `Path` reads as relative while Win32
    /// reads it as an absolute path, an NT-namespace path or a drive
    /// designator that is not a letter, is refused as Win32 reads it in every
    /// kind of session, before it is joined to the session's folder; so are
    /// the verbatim and device spellings of a share or a system folder.
    /// Nothing is probed.
    #[cfg(windows)]
    #[test]
    fn a_windows_spelling_is_refused_as_win32_reads_it_in_every_session() {
        let folder = Path::new(r"C:\cg-given");
        let mut spellings = vec![
            (r"\??\C:\Windows".to_owned(), RootRefusal::SensitiveSystem),
            (r"\\.\C:\Windows".to_owned(), RootRefusal::SensitiveSystem),
            (
                r"\??\UNC\127.0.0.1\cg-no-such-share\cg-given".to_owned(),
                RootRefusal::NetworkPath,
            ),
            (
                r"\\?\UNC\127.0.0.1\cg-no-such-share\cg-given".to_owned(),
                RootRefusal::NetworkPath,
            ),
            (r"\\.\pipe\cg-given".to_owned(), RootRefusal::NetworkPath),
            (r"+:\cg-given".to_owned(), RootRefusal::NetworkPath),
        ];
        if let Some(home) = home_dir() {
            spellings.push((
                format!(r"\??\{}", home.join(".ssh").display()),
                RootRefusal::SensitiveHome,
            ));
        }
        for base in [
            RelativeBase::WorkingDirectory(Some(folder)),
            RelativeBase::SessionStart(folder),
            RelativeBase::ServerFolder(Some(folder)),
        ] {
            for (raw, kind) in &spellings {
                let probed = std::cell::RefCell::new(Vec::new());
                let probe = recording_probe(&[], &probed);
                match resolve_project_arg_from_with(
                    Some(raw),
                    base,
                    None,
                    None,
                    &probe,
                    root_guard::sensitive_refusal,
                ) {
                    ProjectArg::Refused(refusal) => {
                        assert_eq!(refusal.kind, *kind, "{base:?} {raw}: {refusal:?}");
                    }
                    other => panic!("{base:?} {raw} was not refused: {other:?}"),
                }
                assert!(
                    probed.borrow().is_empty(),
                    "{base:?} {raw}: probed {:?}",
                    probed.borrow()
                );
            }
        }
    }
}

#[cfg(test)]
mod pin_tests {
    use super::*;

    /// An absolute path below this platform's root, for checks that never
    /// ask the file system about it.
    fn root(relative: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!("C:\\{}", relative.replace('/', "\\")))
        } else {
            PathBuf::from(format!("/{relative}"))
        }
    }

    fn shown_root(relative: &str) -> String {
        root(relative).to_str().unwrap().to_string()
    }

    fn refused(pin: &Pin, anchor: &Path, raw: &str) -> bool {
        pin_refusal(pin, PinScope::Project(anchor), raw).is_some()
    }

    #[test]
    fn the_project_its_folders_and_its_name_are_admitted() {
        let anchor = root("cg-pin-none/work/proj");
        let pin = Pin::new(anchor.clone());
        for raw in [
            shown_root("cg-pin-none/work/proj"),
            shown_root("cg-pin-none/work/proj/src/a.ts"),
            shown_root("cg-pin-none/work/proj/src/../lib"),
            ".".to_string(),
            "src".to_string(),
            "proj".to_string(),
            "src/..".to_string(),
            String::new(),
        ] {
            assert_eq!(
                pin_refusal(&pin, PinScope::Project(&anchor), &raw),
                None,
                "{raw:?}"
            );
        }
    }

    #[test]
    fn another_folder_is_refused_however_it_is_spelled() {
        let anchor = root("cg-pin-none/work/proj");
        let pin = Pin::new(anchor.clone());
        for raw in [
            shown_root("cg-pin-none/work/other"),
            shown_root("cg-pin-none/work/proj/src/../../other"),
            shown_root("cg-pin-none/work/proj-two"),
            // The same name elsewhere is another folder.
            shown_root("cg-pin-none/elsewhere/proj"),
            "..".to_string(),
            "../other".to_string(),
            "../x/proj".to_string(),
            "src/../../proj-two".to_string(),
        ] {
            assert!(refused(&pin, &anchor, &raw), "{raw:?}");
        }
    }

    /// The refusal depends on the project and the path as given only, so
    /// two outside paths get one text once the quoted path is taken out.
    #[test]
    fn every_outside_path_gets_one_text() {
        let anchor = root("cg-pin-none/work/proj");
        let pin = Pin::new(anchor.clone());
        let texts: Vec<String> = [shown_root("cg-pin-none/indexed"), "../plain".to_string()]
            .iter()
            .map(|raw| {
                pin_refusal(&pin, PinScope::Project(&anchor), raw)
                    .unwrap()
                    .replace(&format!("{raw:?}"), "<raw>")
            })
            .collect();
        assert_eq!(texts[0], texts[1]);
        assert_eq!(
            texts[0],
            format!(
                "This server was started with --path and answers only for {a}; projectPath <raw> names another project. Omit projectPath to query {a}, or start another server for that project.",
                a = crate::auto_init::shown(&anchor)
            )
        );
    }

    /// A session with no project answers a `projectPath` only when it
    /// names the `--path` folder itself, which CodeGraph may index: the
    /// folder, `.`, the empty path and any spelling that folds to it. A
    /// folder below it, its name and any other folder are refused, with the
    /// text of a session whose folder has no index yet, or of one with no
    /// project.
    #[test]
    fn without_a_project_only_the_folder_itself_is_admitted() {
        let folder = root("cg-pin-none/ws");
        let pin = Pin::new(folder.clone());
        assert_eq!(pin.scope(None, false), PinScope::Unindexed);
        assert_eq!(pin.scope(None, true), PinScope::NoProject);
        let shown = crate::auto_init::shown(&folder);
        for scope in [PinScope::Unindexed, PinScope::NoProject] {
            for raw in [
                shown_root("cg-pin-none/ws"),
                format!(
                    "{}{}",
                    shown_root("cg-pin-none/ws"),
                    std::path::MAIN_SEPARATOR
                ),
                shown_root("cg-pin-none/ws/a/.."),
                ".".to_string(),
                String::new(),
                "a/..".to_string(),
                "../ws".to_string(),
            ] {
                assert_eq!(pin_refusal(&pin, scope, &raw), None, "{scope:?} {raw:?}");
            }
            for raw in [
                shown_root("cg-pin-none/ws/a"),
                shown_root("cg-pin-none"),
                shown_root("cg-pin-none/other"),
                "a".to_string(),
                "ws".to_string(),
                "..".to_string(),
                "../other".to_string(),
            ] {
                let expected = match scope {
                    PinScope::Unindexed => format!(
                        "This server was started with --path and answers only for {shown}, which has no CodeGraph index yet; projectPath {raw:?} names another folder. Omit projectPath to query {shown}."
                    ),
                    _ => format!(
                        "This server was started with --path {shown} and has no project to answer for; projectPath {raw:?} is not served. Start a server for that project instead."
                    ),
                };
                assert_eq!(
                    pin_refusal(&pin, scope, &raw),
                    Some(expected),
                    "{scope:?} {raw:?}"
                );
            }
        }
    }

    /// A `--path` folder CodeGraph never indexes, such as the filesystem
    /// root, is no project even with no index or sub-project in it: every
    /// `projectPath` is refused, the folder itself included.
    #[test]
    fn a_folder_codegraph_never_indexes_admits_nothing() {
        let folder = root("");
        let pin = Pin::new(folder.clone());
        assert_eq!(pin.scope(None, false), PinScope::NoProject);
        for raw in [shown_root(""), ".".to_string(), String::new()] {
            assert!(
                pin_refusal(&pin, PinScope::NoProject, &raw)
                    .is_some_and(|text| text.contains("has no project to answer for")),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn a_long_path_is_quoted_to_its_first_200_characters() {
        let anchor = root("cg-pin-none/proj");
        let pin = Pin::new(anchor.clone());
        let fitting = format!("../{}", "é".repeat(197));
        let text = pin_refusal(&pin, PinScope::Project(&anchor), &fitting).unwrap();
        assert!(text.contains(&format!("{fitting:?} names")), "{text}");
        let long = format!("{fitting}xyz");
        let text = pin_refusal(&pin, PinScope::Project(&anchor), &long).unwrap();
        assert!(
            text.contains(&format!("{fitting:?}… names")) && !text.contains("xyz"),
            "{text}"
        );
        let quoted = format!("../{}", "\"\n".repeat(150));
        let head: String = quoted.chars().take(200).collect();
        let text = pin_refusal(&pin, PinScope::Project(&anchor), &quoted).unwrap();
        assert!(
            text.contains(&format!("{head:?}… names")),
            "escaped, then cut: {text}"
        );
    }

    /// A `--path` folder outside the project (a workspace whose one indexed
    /// sub-project, or a client's root, was adopted) adds nothing: only the
    /// project is admitted, and a relative path is read against it.
    #[test]
    fn a_folder_outside_the_project_reads_against_the_project() {
        let folder = root("cg-pin-none/ws");
        let anchor = root("cg-pin-none/ws/one");
        let pin = Pin::new(folder.clone());
        assert_eq!(pin.relative_base(Some(&anchor)), anchor.as_path());
        assert!(refused(&pin, &anchor, &shown_root("cg-pin-none/ws/plain")));
        assert!(refused(&pin, &anchor, "../plain"));
        assert!(!refused(
            &pin,
            &anchor,
            &shown_root("cg-pin-none/ws/one/src")
        ));
        assert!(!refused(&pin, &anchor, "src"));
    }

    /// A `--path` folder inside the project reads a relative path against
    /// itself; so does one with no project.
    #[test]
    fn a_folder_inside_the_project_reads_against_itself() {
        let folder = root("cg-pin-none/proj/pkg");
        let anchor = root("cg-pin-none/proj");
        let pin = Pin::new(folder.clone());
        assert_eq!(pin.relative_base(Some(&anchor)), folder.as_path());
        assert_eq!(pin.relative_base(None), folder.as_path());
        assert!(!refused(&pin, &anchor, "../lib"));
        assert!(refused(&pin, &anchor, "../../other"));
    }

    #[test]
    fn only_the_same_directory_is_admitted_after_resolution() {
        let base = std::env::temp_dir().join(format!("cg-pin-admits-{}", std::process::id()));
        let nested = base.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        assert!(pin_admits(&base, &base));
        assert!(pin_admits(&base, &base.join("nested").join("..")));
        assert!(!pin_admits(&base, &nested));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A `--path` spelled through a link to a folder in the project is
    /// admitted under both spellings, and so is the project's real path.
    #[cfg(unix)]
    #[test]
    fn a_folder_spelled_through_a_link_is_admitted_by_its_real_path() {
        let base = std::env::temp_dir().join(format!("cg-pin-link-{}", std::process::id()));
        let project = base.join("real").join("proj");
        std::fs::create_dir_all(project.join("pkg")).unwrap();
        let link = base.join("link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(project.join("pkg"), &link).unwrap();
        let real = std::fs::canonicalize(&project).unwrap();
        let pin = Pin::new(link.clone());
        assert_eq!(pin.relative_base(Some(&real)), link.as_path());
        for raw in [
            link.join("x").to_str().unwrap().to_string(),
            real.join("x").to_str().unwrap().to_string(),
            "x".to_string(),
        ] {
            assert!(!refused(&pin, &real, &raw), "{raw:?}");
        }
        assert!(refused(&pin, &real, base.join("other").to_str().unwrap()));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Without a project, the `--path` folder is admitted by its real path
    /// too; a folder below either spelling is not.
    #[cfg(unix)]
    #[test]
    fn without_a_project_the_folder_is_admitted_by_its_real_path() {
        let base =
            std::env::temp_dir().join(format!("cg-pin-unindexed-link-{}", std::process::id()));
        let project = base.join("real").join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let link = base.join("link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&project, &link).unwrap();
        let real = std::fs::canonicalize(&project).unwrap();
        let pin = Pin::new(link.clone());
        for raw in [&link, &real] {
            let raw = raw.to_str().unwrap();
            assert_eq!(pin_refusal(&pin, PinScope::Unindexed, raw), None, "{raw}");
        }
        for raw in [link.join("src"), real.join("src"), base.join("real")] {
            let raw = raw.to_str().unwrap();
            assert!(
                pin_refusal(&pin, PinScope::Unindexed, raw).is_some(),
                "{raw}"
            );
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn windows_ignores_ascii_case_only() {
        let anchor = PathBuf::from(r"C:\Work\Proj");
        let pin = Pin::new(anchor.clone());
        for raw in [r"c:\work\proj\src", r"C:\WORK\PROJ", r"c:/work/proj/src"] {
            assert!(!refused(&pin, &anchor, raw), "{raw}");
        }
        let accented = PathBuf::from(r"C:\Work\Ä");
        let pin = Pin::new(accented.clone());
        assert!(refused(&pin, &accented, r"C:\Work\ä\src"));
        assert!(!refused(&pin, &accented, r"c:\work\Ä\src"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_verbatim_prefixes_compare_as_plain_ones() {
        assert_eq!(
            without_verbatim_prefix(Path::new(r"\\?\C:\Work\Proj")),
            PathBuf::from(r"C:\Work\Proj")
        );
        assert_eq!(
            without_verbatim_prefix(Path::new(r"\\?\UNC\server\share\Proj")),
            PathBuf::from(r"\\server\share\Proj")
        );
        assert_eq!(
            without_verbatim_prefix(Path::new(r"C:\Work")),
            PathBuf::from(r"C:\Work")
        );
        assert!(same_or_below(
            Path::new(r"c:\work\proj\src"),
            &without_verbatim_prefix(Path::new(r"\\?\C:\Work\Proj"))
        ));
        assert!(same_or_below(
            Path::new(r"\\SERVER\Share\proj\x"),
            &without_verbatim_prefix(Path::new(r"\\?\UNC\server\share\Proj"))
        ));
        // A verbatim spelling given by the caller is another spelling.
        assert!(!same_or_below(
            Path::new(r"\\?\C:\Work\Proj\src"),
            Path::new(r"C:\Work\Proj")
        ));
    }

    #[test]
    fn pinned_sessions_do_not_ask_for_a_project_path() {
        let base = root("cg-pin-none/ws");
        let listed = [base.join("a"), base.join("b")];
        let pin = Pin::new(base.clone());
        let never_indexed = Pin::new(root(""));
        for message in [
            not_indexed_message(None, Some(&base), &[], false, Some(&never_indexed)),
            not_indexed_message(None, Some(&base), &listed, false, Some(&pin)),
            not_indexed_message(Some("."), Some(&base), &listed, false, Some(&pin)),
            subproject_candidates_notice(&base, &listed, true),
        ] {
            assert!(
                message.contains(PINNED_ANSWERS_NO_PROJECT_PATH)
                    && !message.contains("Pass a `projectPath`")
                    && !message.contains("Pass one as `projectPath`")
                    && !message.contains("Pass `projectPath` per call"),
                "{message}"
            );
        }
        let refused = Refused {
            kind: RootRefusal::SensitiveHome,
            spelled: base.clone(),
            resolved: None,
        };
        for message in [
            default_refused_message(&refused, true),
            default_refusal_notice(&refused, true),
        ] {
            assert!(
                message.ends_with(PINNED_ANSWERS_NO_PROJECT_PATH)
                    && !message.to_lowercase().contains("pass `projectpath`")
                    && !message.contains("Pass a `projectPath`"),
                "{message}"
            );
        }
        // Every unpinned answer is unchanged.
        assert_eq!(
            not_indexed_message(Some("x"), None, &[], false, None),
            format!(
                "No indexed project found for projectPath \"x\". Pass an absolute path to an indexed project. {ASK_BEFORE_INIT}"
            )
        );
        assert!(
            not_indexed_message(None, Some(&base), &listed, false, None)
                .contains("Pass one as `projectPath`")
        );
    }

    /// A session pinned to a folder CodeGraph may index, with no index and
    /// no indexed sub-project, answers for that folder: its not-indexed
    /// answers, with `projectPath` naming the folder or without one, name the
    /// folder, keep the consent sentence, and say nothing a session with no
    /// project says.
    #[test]
    fn an_unindexed_pinned_folder_is_the_project_its_answers_name() {
        let base = root("cg-pin-none/proj");
        let pin = Pin::new(base.clone());
        let says = format!(
            "This server was started with --path and answers only for {}, which has no CodeGraph index yet. {ASK_BEFORE_INIT}",
            crate::auto_init::shown(&base)
        );
        assert_eq!(
            not_indexed_message(None, Some(&base), &[], false, Some(&pin)),
            format!("No indexed project resolved. {says}")
        );
        assert_eq!(
            not_indexed_message(Some("."), Some(&base), &[], false, Some(&pin)),
            format!("No indexed project found for projectPath \".\". {says}")
        );
        let noted =
            not_indexed_message_noting(None, Some(&base), &[], true, Some("A note."), Some(&pin));
        assert!(
            noted.contains(
                "no CodeGraph index yet. A note. If the project has no CodeGraph index yet"
            ) && noted.contains("stopped after"),
            "{noted}"
        );
        for message in [&says, &noted] {
            assert!(
                !message.contains(PINNED_ANSWERS_NO_PROJECT_PATH)
                    && !message.contains("Start a server for that project")
                    && !message.contains("`projectPath`"),
                "{message}"
            );
        }
    }
}
