use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use notify::event::{
    AccessKind, AccessMode, CreateKind, EventKind, MetadataKind, ModifyKind, RemoveKind,
};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};

use codegraph_core::IndexPaths;
use codegraph_core::config::Config;
use codegraph_core::display::{escape_name, escape_path};
use codegraph_extract::engine::{LinkKind, MetLink, NamePrune, NamePruning, ScanProjectResult};
use codegraph_extract::{ExtensionOverrides, ExtractOptions};

use crate::policy::{WatchPolicy, watch_disabled_reason};
use crate::sync::{
    ProjectScope, SyncCancellation, SyncOutcome, sync_changed_paths_cancellable,
    sync_project_once_cancellable,
};

type SyncCallback = Arc<dyn Fn(SyncOutcome) + Send + Sync>;
type SyncFn = Arc<dyn Fn(Vec<String>) -> Result<SyncOutcome> + Send + Sync>;
/// Whole-project sync, used when an event changes the effective project scope
/// or cannot be expressed as a path list (see [`RemovalHint`]).
type FullSyncFn = Arc<dyn Fn() -> Result<SyncOutcome> + Send + Sync>;
type NoticeCallback = Arc<dyn Fn(String) + Send + Sync>;
/// Asked before each sync: whether this process still owns the project's
/// writer slot.
type WriterGate = Arc<dyn Fn() -> bool + Send + Sync>;
/// The drift sentinel's check: `Some(detail)` when the disk holds changes the
/// index never recorded, `None` when it is current or cannot be read right now.
type DriftCheckFn = Arc<dyn Fn() -> Result<Option<String>> + Send + Sync>;
/// Tests: the error the watch of one start target gets in place of the
/// backend's answer, or `None` to register it with the backend.
#[cfg(test)]
type WatchFaultFn = Arc<dyn Fn(&Path) -> Option<notify::Error> + Send + Sync>;
/// Tests: told of each unwatch and watch a relink, or the drift sentinel's
/// re-watch, asks of the backend, with its path, in order, before it asks. An
/// inert watcher asks the backend nothing and is told of all the same.
#[cfg(test)]
type WatchCallFn = Arc<dyn Fn(WatchCall, &Path) + Send + Sync>;

/// What a relink or a re-watch asks of the backend, for [`WatchCallFn`].
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchCall {
    Unwatch,
    Watch,
}

/// The OS watcher, shared between [`ProjectWatcher`] (which owns its lifetime)
/// and the event-loop thread (which registers watches for a directory that
/// arrives after start). Because Linux watches are NON-recursive per-dir (see
/// [`collect_watch_dirs`]), a directory created, moved or copied in would
/// otherwise hold no watch until a server restart; on its event the loop
/// watches each of its directories just before reading that directory for the
/// files already in it ([`collect_arrived_tree`]).
type SharedWatcher = Arc<Mutex<Option<RecommendedWatcher>>>;

#[derive(Debug, Clone)]
struct RuntimeWatchScope {
    policy: WatchPolicy,
    ignore_dirs: Vec<String>,
    ignore_paths: Vec<String>,
    include: Vec<String>,
    exclude: Vec<String>,
    extensions: Arc<ExtensionOverrides>,
    debounce: Duration,
    enabled: bool,
}

impl RuntimeWatchScope {
    fn from_options(project_root: &Path, options: &WatchOptions) -> Self {
        let policy = WatchPolicy::with_config(
            project_root,
            &options.ignore_dirs,
            &options.ignore_paths,
            &options.include,
            &options.exclude,
        )
        .with_extension_overrides(Arc::clone(&options.extensions));
        Self {
            policy,
            ignore_dirs: options.ignore_dirs.clone(),
            ignore_paths: options.ignore_paths.clone(),
            include: options.include.clone(),
            exclude: options.exclude.clone(),
            extensions: Arc::clone(&options.extensions),
            debounce: options.debounce,
            enabled: !options.no_watch,
        }
    }

    fn rebuild_policy(&mut self, project_root: &Path) {
        self.policy = WatchPolicy::with_config(
            project_root,
            &self.ignore_dirs,
            &self.ignore_paths,
            &self.include,
            &self.exclude,
        )
        .with_extension_overrides(Arc::clone(&self.extensions));
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct ControlChanges {
    config_toml: bool,
    codegraph_json: bool,
    /// The root `.gitignore` or the repository's `.git/info/exclude`: the two
    /// files [`RootGitignore`](codegraph_extract::RootGitignore) reads.
    root_gitignore: bool,
}

impl ControlChanges {
    fn any(self) -> bool {
        self.config_toml || self.codegraph_json || self.root_gitignore
    }
}

#[derive(Debug, Clone)]
struct ControlFiles {
    config_toml: String,
    codegraph_json: String,
    root_gitignore: String,
    repository_exclude: &'static str,
}

impl ControlFiles {
    fn new(project_root: &Path, paths: &IndexPaths) -> Self {
        Self {
            config_toml: relative_path(project_root, &paths.config_toml()),
            codegraph_json: relative_path(project_root, &paths.extension_config()),
            root_gitignore: ".gitignore".to_string(),
            repository_exclude: codegraph_extract::engine::REPOSITORY_EXCLUDE,
        }
    }

    fn classify(&self, relative: &str, changes: &mut ControlChanges) -> bool {
        if relative == self.config_toml {
            changes.config_toml = true;
            true
        } else if relative == self.codegraph_json {
            changes.codegraph_json = true;
            true
        } else if relative == self.root_gitignore || relative == self.repository_exclude {
            changes.root_gitignore = true;
            true
        } else {
            false
        }
    }
}

fn relative_path(project_root: &Path, path: &Path) -> String {
    if let Ok(relative) = path.strip_prefix(project_root) {
        return relative.to_string_lossy().replace('\\', "/");
    }
    if let Ok(canonical_root) = project_root.canonicalize()
        && let Ok(relative) = path.strip_prefix(canonical_root)
    {
        return relative.to_string_lossy().replace('\\', "/");
    }

    // `IndexPaths` keeps canonical physical paths. On Windows canonicalization
    // commonly adds the verbatim `\\?\` prefix, while a caller may still hold
    // the equivalent ordinary `C:\...` spelling. Compare their slash-normalized
    // forms after removing that prefix so project-control files remain relative.
    let root = native_path_string(project_root);
    let candidate = native_path_string(path);
    let prefix = format!("{}/", root.trim_end_matches('/'));
    candidate
        .strip_prefix(&prefix)
        .unwrap_or(&candidate)
        .to_string()
}

fn native_path_string(path: &Path) -> String {
    let normalized = path.to_string_lossy().replace('\\', "/");
    if let Some(rest) = normalized.strip_prefix("//?/UNC/") {
        format!("//{rest}")
    } else if let Some(rest) = normalized.strip_prefix("//?/") {
        rest.to_string()
    } else {
        normalized
    }
}

fn reload_runtime_scope(
    project_root: &Path,
    paths: &IndexPaths,
    previous: &RuntimeWatchScope,
    changes: ControlChanges,
) -> (RuntimeWatchScope, bool, Option<String>) {
    let mut next = previous.clone();
    let mut applied = changes.root_gitignore;
    let mut error = None;

    if changes.config_toml {
        match Config::load_for_paths(None, paths) {
            Ok(config) => {
                next.ignore_dirs = config.indexing.ignore_dirs.clone();
                next.ignore_paths = config.indexing.ignore_paths.clone();
                next.include = config.indexing.include.clone();
                next.exclude = config.indexing.exclude.clone();
                next.debounce = debounce_from_env_or(config.watch.debounce_ms);
                next.enabled = config.watch.enabled;
                applied = true;
            }
            Err(err) => {
                error = Some(format!(
                    "watch config reload failed; keeping the last valid config: {err}"
                ));
            }
        }
    }
    if changes.codegraph_json {
        // JSON is deliberately tolerant: malformed content produces empty
        // overrides plus its existing warning, matching every other loader.
        next.extensions = ExtensionOverrides::load_for_paths(paths);
        applied = true;
    }
    if applied {
        next.rebuild_policy(project_root);
    }
    (next, applied, error)
}

// libc errnos used to classify a backend watch failure. Hard-coded (rather than
// pulling in `libc`) because these three values are stable across every Unix the
// project targets. Only a Unix build reads `raw_os_error()` as an errno: on
// Windows it returns a Win32 code, and 23, 24 and 28 there are ERROR_CRC,
// ERROR_BAD_LENGTH and ERROR_OUT_OF_PAPER, so a Windows build classifies every
// io error as `Other`.
const EMFILE: i32 = 24; // per-process fd table exhausted
const ENFILE: i32 = 23; // system-wide file table exhausted
const ENOSPC: i32 = 28; // inotify max_user_watches exhausted (Linux)

/// Upper bound for the lock-contention retry backoff (upstream
/// `sync/watcher.ts` caps the retry sleep at 30s before degrading).
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// How many CONSECUTIVE non-contention sync errors are tolerated before
/// auto-sync is disabled (upstream #1127). A repeatable persistent error (schema
/// mismatch, permission denied, corrupt DB) would otherwise retry forever every
/// debounce; after this many in a row the watcher degrades with an actionable
/// message. A single success resets the count, so a transient hiccup is
/// unaffected.
const MAX_CONSECUTIVE_SYNC_ERRORS: u32 = 5;

/// How a backend watch error is handled.
///
/// * `Degrade` — fd / file-table exhaustion (`EMFILE`/`ENFILE`): the watcher can
///   never recover on its own, so it degrades permanently and the index falls
///   back to manual sync.
/// * `Warn` — a watch limit the user can raise: inotify watch-count exhaustion
///   (`ENOSPC`, #893) or the FSEvents stream-root budget; warn but keep running.
/// * `Other` — any error without one of those errnos: surfaced as a
///   non-degrading sync error.
///
/// A start whose own watch of the project root is refused with `Warn` or
/// `Other` fails instead, since the project would have no watch of its root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchErrorClass {
    Degrade,
    Warn,
    Other,
}

/// Classify a raw `io::Error` from the watch backend into a handling decision.
///
/// Pure and total over `raw_os_error()`, so the degraded machinery can be unit
/// tested with `io::Error::from_raw_os_error(..)` without real fd exhaustion.
pub fn classify_watch_error(err: &io::Error) -> WatchErrorClass {
    classify_watch_error_on(err, cfg!(unix))
}

/// [`classify_watch_error`] with the platform given: `unix` says whether
/// `raw_os_error()` holds a Unix errno (on Windows it holds a Win32 code), so a
/// test can classify a code as either build would. Without errnos every io
/// error is `Other`.
fn classify_watch_error_on(err: &io::Error, unix: bool) -> WatchErrorClass {
    if !unix {
        return WatchErrorClass::Other;
    }
    match err.raw_os_error() {
        Some(EMFILE) | Some(ENFILE) => WatchErrorClass::Degrade,
        Some(ENOSPC) => WatchErrorClass::Warn,
        _ => WatchErrorClass::Other,
    }
}

/// Classify a `notify::Error` by extracting its underlying `io::Error`.
///
/// `notify` wraps OS failures in `ErrorKind::Io`. Its `MaxFilesWatch` variant
/// is a limit the user can raise, so it maps to `Warn`: inotify reports
/// watch-count exhaustion (`ENOSPC`) with it, and the FSEvents backend refuses
/// a stream root past a twelfth of the process's soft open-file limit with it.
/// Any other kind has no recoverable errno and is treated as `Other`.
fn classify_notify_error(err: &notify::Error) -> WatchErrorClass {
    match &err.kind {
        notify::ErrorKind::Io(io_err) => classify_watch_error(io_err),
        notify::ErrorKind::MaxFilesWatch => WatchErrorClass::Warn,
        _ => WatchErrorClass::Other,
    }
}

/// Whether the backend's stream did not start. notify's FSEvents backend runs
/// one stream for all of a watcher's paths and builds it again on each watch
/// and unwatch that changes them; when it cannot create or start that stream
/// it returns this error and leaves every path, the root's too, without
/// events. Other backends never return it.
fn stream_failed_to_start(err: &notify::Error) -> bool {
    matches!(err.kind, notify::ErrorKind::WatchStartFailed)
}

/// How many more times a start or a relink asks for a watch whose stream did
/// not start, and the first wait before it does, which doubles each time:
/// notify's own tests ask FSEvents five more times from 50 ms
/// (notify-9.0.0 `src/test.rs`).
const STREAM_START_RETRIES: u32 = 5;
const STREAM_START_FIRST_WAIT: Duration = Duration::from_millis(50);

/// The retries one start or one relink has left for a stream that did not
/// start. They are counted for the whole start or relink, not per path: the
/// one stream serves every path, so a failure leaves them all without events
/// alike, and five retries per path would hold a start with many followed
/// links for minutes.
#[derive(Debug, Default)]
struct StreamRetries {
    spent: u32,
}

impl StreamRetries {
    /// Wait before the next retry, and say whether one is left.
    fn wait(&mut self) -> bool {
        if self.spent >= STREAM_START_RETRIES {
            return false;
        }
        thread::sleep(STREAM_START_FIRST_WAIT * (1 << self.spent));
        self.spent += 1;
        true
    }
}

/// Run `watch`, and again while it fails because the stream did not start and
/// `retries` has a retry left. Watching a path whose entry is unchanged while
/// the stream is down builds the stream again with every registered path.
fn watch_retrying(
    retries: &mut StreamRetries,
    mut watch: impl FnMut() -> notify::Result<()>,
) -> notify::Result<()> {
    loop {
        match watch() {
            Err(err) if stream_failed_to_start(&err) && retries.wait() => {}
            result => return result,
        }
    }
}

/// A stream that never started leaves the watcher without events: stop
/// reporting it healthy, as when it runs out of file descriptors (DISABLED,
/// until a restart). A recovery under way is a stop like any other.
fn disable_for_a_stream_that_never_started(
    err: &notify::Error,
    degraded: &DegradedState,
    on_degraded: &Option<NoticeCallback>,
) {
    if degraded.is_degraded() && !degraded.is_recovering() {
        return;
    }
    let reason = format!("file watcher could not start watching: {err}");
    degraded.mark(reason.clone());
    if let Some(callback) = on_degraded {
        callback(reason);
    }
}

/// Whether the stream is down partway through one start or one relink. A
/// watch whose stream still did not start after the retries stops it, but
/// FSEvents builds its one stream again, with every registered path, the
/// failed one's too, at each later watch that changes the paths: a later
/// watch that succeeds started it again. Only a stream still stopped once
/// every watch was asked for leaves the watcher without events.
#[derive(Debug, Default)]
struct StreamState {
    stopped_by: Option<notify::Error>,
}

impl StreamState {
    fn stopped(&mut self, err: notify::Error) {
        self.stopped_by = Some(err);
    }

    fn started(&mut self) {
        self.stopped_by = None;
    }

    /// The error of the watch that stopped the stream, if no later watch
    /// started it again.
    fn still_stopped(self) -> Option<notify::Error> {
        self.stopped_by
    }
}

// Each production target constructs exactly one variant; unit tests exercise both.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchBackend {
    NativeRecursive,
    PerDirNonRecursive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchRegistration {
    SingleRootRecursive,
    PerDirNonRecursive,
}

#[cfg(windows)]
fn platform_watch_backend() -> WatchBackend {
    WatchBackend::NativeRecursive
}

#[cfg(target_os = "macos")]
fn platform_watch_backend() -> WatchBackend {
    WatchBackend::NativeRecursive
}

#[cfg(not(any(windows, target_os = "macos")))]
fn platform_watch_backend() -> WatchBackend {
    WatchBackend::PerDirNonRecursive
}

fn watch_registration(backend: WatchBackend) -> WatchRegistration {
    match backend {
        WatchBackend::NativeRecursive => WatchRegistration::SingleRootRecursive,
        WatchBackend::PerDirNonRecursive => WatchRegistration::PerDirNonRecursive,
    }
}

/// Walk `root` and collect every directory that should be watched, PRUNING any
/// subtree the [`WatchPolicy`] excludes.
///
/// # Why this exists (inotify exhaustion)
///
/// On Linux `notify`'s `RecursiveMode::Recursive` registers one inotify watch
/// per subdirectory. A blanket recursive watch on a large root (e.g. a home dir
/// holding Python `site-packages`, `node_modules`, `.venv`, `__pycache__`,
/// `.godot`, …) registers tens of thousands of watches at startup: it exhausts
/// the kernel's `max_user_watches` limit (the "OS file watch limit reached"
/// warning) AND stalls MCP startup while every watch is registered. By pruning
/// ignored subtrees here and registering a NON-recursive watch per surviving
/// directory, we only ever hold inotify watches for source directories the index
/// actually cares about — and we never even `stat` into `site-packages`.
///
/// The walk reuses the SAME [`WatchPolicy`] already built in
/// [`ProjectWatcher::start`] (its `normalize_relative` + `should_watch_dir`), so
/// the watch-registration set matches the extract-side ignore set exactly. When a
/// directory is ignored, the walk does not descend into it at all; an ignored
/// `config/` or `layout/` is still watched itself, for a Shopify theme marker
/// (W4-LIQ-01).
///
/// Pure and deterministic: the result is sorted, always includes `root` itself,
/// and `read_dir`/metadata errors on any subdir are tolerated (that subdir is
/// skipped, the walk continues) so a transient FS error never panics startup.
fn collect_watch_dirs(root: &Path, policy: &WatchPolicy) -> Vec<PathBuf> {
    collect_watch_tree(root, policy).0
}

/// [`collect_watch_dirs`], also listing every symlink in a walked directory,
/// sorted. Symlinks are never followed here: which ones the index follows,
/// and under which logical path, is the scan's decision (#935), which
/// [`LinkState::load`] reads. The link recheck reads each of them again
/// ([`LinkRecheck`]).
fn collect_watch_tree(root: &Path, policy: &WatchPolicy) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut dirs = Vec::new();
    let mut links = Vec::new();
    // Explicit stack DFS (no recursion) so a deep tree can't blow the stack.
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        dirs.push(dir.clone());
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            // Tolerate permission / transient errors: skip this dir, keep going.
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // Only directories add inotify watches. Use `file_type()` (no extra
            // stat syscall via DirEntry); a symlink is only noted.
            let is_dir = match entry.file_type() {
                Ok(ft) if ft.is_symlink() => {
                    links.push(path);
                    continue;
                }
                Ok(ft) => ft.is_dir(),
                Err(_) => continue,
            };
            if !is_dir {
                continue;
            }
            match policy.normalize_relative(&path) {
                // PRUNE: do not descend into an ignored subtree at all. This is
                // what keeps us out of node_modules/.venv/__pycache__/.git/etc.
                // An ignored `config/` or `layout/` is still watched, not below
                // it, for a Shopify theme marker, which counts wherever it is
                // (W4-LIQ-01), and a nested linked worktree for its `.git`,
                // whose going brings it back.
                Some(relative) if !policy.should_watch_dir(&relative) => {
                    if policy.watches_for_theme_markers(&relative)
                        || policy.watches_for_git_pointer(&relative)
                    {
                        dirs.push(path);
                    }
                    continue;
                }
                // A path that doesn't normalize (escape / root) is not pushed.
                None => continue,
                Some(_) => stack.push(path),
            }
        }
    }
    dirs.sort();
    links.sort();
    (dirs, links)
}

/// What one walk of a directory the event loop was told of found.
#[derive(Debug, Default, PartialEq, Eq)]
struct TreeWalk {
    /// Every directory the walk listed, sorted: the set [`collect_watch_tree`]
    /// lists, however many files there were.
    dirs: Vec<PathBuf>,
    /// The files to hand to the sync, by project path, sorted: at most one
    /// past the walk's limit.
    files: Vec<String>,
    /// More files than the limit were to be handed on, so the walk stopped
    /// taking them.
    overflowed: bool,
    /// A listed directory holds a symlink.
    saw_link: bool,
}

/// Walk `root`, a directory that arrived whole (created, moved or copied in),
/// for its directories and for the files already in them, which no backend
/// reports: the regular files `accept` keeps, by project path.
///
/// Directories are pruned exactly as [`collect_watch_tree`] prunes them, and
/// `register` is called with each one just before it is read, so a file or
/// directory created in it afterwards has an event of its own and one created
/// earlier is listed (upstream's `watchTree(dir, markExisting)` before #2025).
/// An ignored `config/` or `layout/` is read for its files, which may mark a
/// Shopify theme (W4-LIQ-01), and nothing below it; a nested linked worktree
/// is registered for its `.git` and nothing below it. Symlinks are only noted,
/// as there. Once it has taken one file past `limit`, the walk takes no more
/// and only lists the remaining directories. A directory that cannot be read
/// is skipped.
fn collect_arrived_tree(
    root: &Path,
    policy: &WatchPolicy,
    mut register: impl FnMut(&Path),
    mut accept: impl FnMut(&str) -> bool,
    limit: usize,
) -> TreeWalk {
    let mut walk = TreeWalk::default();
    // Each directory, with whether the walk goes below it: a theme marker
    // folder is read for its files only.
    let mut stack = vec![(root.to_path_buf(), true)];
    while let Some((dir, descend)) = stack.pop() {
        register(&dir);
        let entries = fs::read_dir(&dir);
        walk.dirs.push(dir);
        let Ok(entries) = entries else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                walk.saw_link |= descend;
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                if !descend {
                    continue;
                }
                match policy.normalize_relative(&path) {
                    Some(relative) if !policy.should_watch_dir(&relative) => {
                        if policy.watches_for_theme_markers(&relative)
                            || policy.watches_for_git_pointer(&relative)
                        {
                            stack.push((path, false));
                        }
                    }
                    Some(_) => stack.push((path, true)),
                    None => {}
                }
            } else if file_type.is_file()
                && walk.files.len() <= limit
                && let Some(relative) = policy.normalize_relative(&path)
                && accept(&relative)
            {
                walk.files.push(relative);
            }
        }
    }
    walk.dirs.sort();
    walk.files.sort();
    walk.overflowed = walk.files.len() > limit;
    walk
}

/// The directories of `dirs`, a walk's listing of a known directory, that
/// arrived before their own events were handled: those `known_dirs` lacks,
/// read before the walk merges into it, whose parent it holds. A new directory
/// below a new parent is the parent's walk's, so no file is handed on twice. A
/// theme marker folder is no arrival: its own event reads it, known or not
/// (W4-LIQ-01).
fn arrival_roots(
    dirs: &[PathBuf],
    known_dirs: &BTreeSet<String>,
    policy: &WatchPolicy,
) -> Vec<(String, PathBuf)> {
    dirs.iter()
        .filter_map(|dir| Some((policy.normalize_relative(dir)?, dir)))
        .filter(|(relative, _)| {
            !known_dirs.contains(relative)
                && policy.should_watch_dir(relative)
                && relative
                    .rsplit_once('/')
                    .is_none_or(|(parent, _)| known_dirs.contains(parent))
        })
        .map(|(relative, dir)| (relative, dir.clone()))
        .collect()
}

/// The symlinks the index follows (upstream #770), exactly as the scan chose
/// them, narrowed to what the stricter watch policy watches. The watcher never
/// watches a directory the scan did not walk through that very logical path,
/// so an incremental sync can only ever be handed a path `index --force` keeps.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct LinkState {
    /// Logical paths of every followed link, files and directories.
    link_paths: BTreeSet<String>,
    /// Directories scanned through a link whose whole logical chain is watched.
    watched_dirs: BTreeSet<String>,
    /// Watched directory links: logical path → canonical target.
    dir_links: Vec<(String, PathBuf)>,
    /// A file link's indexed target → the links aliasing it.
    aliases: BTreeMap<String, Vec<String>>,
}

impl LinkState {
    fn load(project_root: &Path, paths: &IndexPaths, policy: &WatchPolicy) -> Self {
        let Ok(scope) = ProjectScope::load(project_root, paths) else {
            return Self::default();
        };
        match codegraph_extract::engine::scan_project_with_stats(project_root, &scope.options) {
            Ok(scan) => Self::from_scan(&scan, policy),
            Err(_) => Self::default(),
        }
    }

    fn from_scan(scan: &ScanProjectResult, policy: &WatchPolicy) -> Self {
        let watched = |relative: &str| {
            let mut prefix = String::new();
            relative.split('/').all(|segment| {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(segment);
                policy.should_watch_dir(&prefix)
            })
        };
        Self {
            link_paths: scan
                .links
                .iter()
                .map(|link| link.relative.clone())
                .collect(),
            watched_dirs: scan
                .linked_dirs
                .iter()
                .filter(|dir| watched(dir))
                .cloned()
                .collect(),
            dir_links: scan
                .links
                .iter()
                .filter(|link| link.kind == LinkKind::Dir && watched(&link.relative))
                .map(|link| (link.relative.clone(), link.canonical.clone()))
                .collect(),
            aliases: scan.file_aliases.clone(),
        }
    }

    /// Whether an event at `relative` may change which links the index
    /// follows: a path that is a symlink now, was a followed link, or was a
    /// watched linked directory and no longer is one. Reading the links again
    /// says whether it did.
    fn is_topology_event(&self, path: &Path, relative: &str) -> bool {
        fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
            || self.link_paths.contains(relative)
            || (self.watched_dirs.contains(relative) && !path.is_dir())
            // A file link's target turned into a directory: the link now
            // reaches a tree the scan must follow.
            || (self.aliases.contains_key(relative) && path.is_dir())
    }

    /// The physical identity of each watched directory link's target, in
    /// `dir_links` order: a watch stays on the directory it was added for,
    /// so a target replaced by another directory at the same path must be
    /// watched again though the links read the same. `None` when one cannot
    /// be read.
    fn target_identities(&self) -> Option<Vec<Vec<u8>>> {
        self.dir_links
            .iter()
            .map(|(_, target)| codegraph_core::index_paths::physical_identity_of(target))
            .collect()
    }
}

/// How often an idle watcher on Linux or macOS reads each link it knows again
/// ([`LinkRecheck`]). Windows runs the drift sentinel instead, whose inventory
/// finds the files such a link adds or drops as well.
const LINK_RECHECK_INTERVAL: Duration = Duration::from_secs(60);

fn link_recheck_default() -> Option<Duration> {
    (!cfg!(windows)).then_some(LINK_RECHECK_INTERVAL)
}

/// One link as the scan reads it where it meets the link
/// ([`NamePrune::read_link`]): for a link the scan's prune by name keeps, its
/// kind and canonical target, as [`codegraph_extract::resolve_link`] reads
/// them, with the physical identity of a directory target; for one it prunes,
/// what it leads to, a file or a directory, and how it is pruned, and no
/// more. A kept directory replaced by another at the same path is watched
/// again, as [`LinkState::target_identities`] has it; a directory that gains
/// or loses a linked worktree's `.git` is left or followed by the scan though
/// the link leads to it as before. The scan reads no further of a link it
/// prunes for what it leads to, so neither does the recheck: such a link led
/// to a target made again, or to another one the scan prunes alike, reads the
/// same and costs no reload.
type LinkRead = Option<(MetLink, Option<Vec<u8>>)>;

/// What the link recheck last read of each link the watcher knows, by logical
/// path, sorted: every link the scan met, followed or not (below a followed
/// link too), and every link the watch walk of the real tree met that the scan
/// does not prune by its name alone. A link can stop or start resolving
/// through a directory no watch covers (the one above the target of a link
/// that leads outside the project loses its search bit, or is renamed), and
/// no event reports that; so an idle watcher reads each link again every
/// [`LINK_RECHECK_INTERVAL`], and re-reads the links from the scan when one
/// reads differently. A link the scan prunes by its name alone, such as a
/// `node_modules` link, is never read: the scan never reads where it leads
/// either. A link the scan prunes for what it leads to
/// ([`NamePruning::ByTarget`]: a JVM package `build` or a `build` below
/// `src/` that leads to no directory, a directory a default glob names, a
/// linked worktree) is read as far as the scan reads it, what it leads to and
/// that prune, and each read holds the prune ([`LinkRead`]). Kept in memory
/// only.
#[derive(Debug, Default, Clone)]
struct LinkRecheck {
    reads: Vec<(String, LinkRead)>,
    /// The project's scan options the links were read under: a recheck
    /// reads them under the same prune ([`NamePrune`]).
    options: ExtractOptions,
}

impl LinkRecheck {
    /// Read each link at the logical paths `relatives`, as `prune` prunes it.
    fn read(
        reader: &LinkReader<'_>,
        prune: &NamePrune<'_>,
        relatives: impl IntoIterator<Item = String>,
    ) -> Self {
        let mut relatives = relatives.into_iter().collect::<Vec<_>>();
        relatives.sort();
        relatives.dedup();
        let reads = relatives
            .into_iter()
            .map(|relative| {
                let read = reader.read(prune, &relative);
                (relative, read)
            })
            .collect();
        Self {
            reads,
            options: prune.options().clone(),
        }
    }

    fn is_empty(&self) -> bool {
        self.reads.is_empty()
    }

    /// What was last read of the link at `relative`, when it was read.
    fn get(&self, relative: &str) -> Option<&LinkRead> {
        self.reads
            .binary_search_by(|(known, _)| known.as_str().cmp(relative))
            .ok()
            .map(|at| &self.reads[at].1)
    }

    /// Each link read again: the logical paths of those that read
    /// differently, or `None` when every one reads as before.
    fn changed(&self, reader: &LinkReader<'_>) -> Option<Vec<String>> {
        let prune = NamePrune::new(reader.project_root, &self.options);
        let changed = self
            .reads
            .iter()
            .filter(|(relative, read)| reader.read(&prune, relative) != *read)
            .map(|(relative, _)| relative.clone())
            .collect::<Vec<_>>();
        (!changed.is_empty()).then_some(changed)
    }
}

/// Reads the links of one project for the recheck ([`read_link`]); in tests
/// it counts each read.
struct LinkReader<'a> {
    project_root: &'a Path,
    #[cfg(test)]
    counts: Option<&'a LinkRecheckCounts>,
}

impl LinkReader<'_> {
    fn read(&self, prune: &NamePrune<'_>, relative: &str) -> LinkRead {
        #[cfg(test)]
        if let Some(counts) = self.counts {
            *counts
                .reads
                .lock()
                .unwrap()
                .entry(relative.to_string())
                .or_default() += 1;
        }
        read_link(prune, relative)
    }
}

/// The link at `relative` read as [`LinkRead`] has it, under the project's
/// `prune`: the physical identity only of the directory a kept link leads to.
fn read_link(prune: &NamePrune<'_>, relative: &str) -> LinkRead {
    let met = prune.read_link(relative)?;
    let identity = match &met {
        MetLink::Kept(LinkKind::Dir, target) => {
            codegraph_core::index_paths::physical_identity_of(target)
        }
        MetLink::Kept(LinkKind::File, _) | MetLink::Pruned(..) => None,
    };
    Some((met, identity))
}

/// What reading the links found.
#[derive(Debug, Default)]
struct LoadedLinks {
    /// The links the index follows.
    links: LinkState,
    /// What the next recheck compares each link with.
    recheck: LinkRecheck,
    /// A followed link read otherwise than the scan found it: it changed
    /// while the scan ran, so the next recheck is due at once.
    unsettled: bool,
}

/// Read the links again, as a possible link topology change does. With the
/// recheck on (`previous` holds what it read last), walk the real tree for
/// the links in it and [`load_links`]; with it off (Windows), read the links
/// from the scan alone, with no walk and no link read.
fn reload_links(
    reader: &LinkReader<'_>,
    index_paths: &IndexPaths,
    policy: &WatchPolicy,
    previous: Option<&LinkRecheck>,
) -> LoadedLinks {
    let Some(previous) = previous else {
        return LoadedLinks {
            links: LinkState::load(reader.project_root, index_paths, policy),
            ..LoadedLinks::default()
        };
    };
    #[cfg(test)]
    if let Some(counts) = reader.counts {
        counts.walks.fetch_add(1, Ordering::SeqCst);
    }
    let (_, walked) = collect_watch_tree(reader.project_root, policy);
    load_links(reader, index_paths, policy, &walked, previous)
}

/// The links the index follows, from the scan as [`LinkState::load`] reads
/// them, with what the next recheck compares each link with. `walked` holds
/// the links a walk of the real tree met, `previous` what the recheck read
/// last. Each link is read once, in this order:
///
/// 1. Before the scan, the links `walked` met and those `previous` read
///    ([`read_before_scan`]): a link that changes from then on reads
///    differently at a later recheck, whatever the scan found.
/// 2. After the scan, each link it met that step 1 did not read, such as one
///    below a followed link that resolves now ([`settle_reads`]). A change to
///    one of these between the scan's visit and the read would pass for what
///    the scan found, so each read is compared with the scan's own, with no
///    system call: for a followed link its kind and canonical target, and
///    that the prune keeps it; for a link it did not follow the kind it
///    read, if any, and for one it left as a linked worktree
///    ([`ScanProjectResult::linked_worktrees`]) that the prune still leaves
///    it as one. When they differ, the link changed while the scan ran, the
///    recheck compares with what the scan found (for a link it did not
///    follow, nothing it followed), and the next recheck is due at once. The
///    scan keeps no target of a link it did not follow, so for such a link
///    read only after the scan one window stays: a change to another target
///    of the same kind, which matters for a link the scan skipped for its
///    target (a directory scanned already, or one no link may lead into). A
///    target that gains a linked worktree's `.git` in between leaves such a
///    link unfollowed all the same.
///
/// No link the scan prunes by its name alone ([`NamePrune`]) is read; without
/// the project's scan options, which say which those are, no link is read at
/// all.
fn load_links(
    reader: &LinkReader<'_>,
    index_paths: &IndexPaths,
    policy: &WatchPolicy,
    walked: &[PathBuf],
    previous: &LinkRecheck,
) -> LoadedLinks {
    let project_root = reader.project_root;
    let Ok(scope) = ProjectScope::load(project_root, index_paths) else {
        return LoadedLinks::default();
    };
    let prune = NamePrune::new(project_root, &scope.options);
    let walked = walked
        .iter()
        .filter_map(|link| policy.normalize_relative(link))
        .filter(|relative| !prune.prunes(relative))
        .collect::<Vec<_>>();
    let before = read_before_scan(reader, &prune, &walked, previous);
    match codegraph_extract::engine::scan_project_with_stats(project_root, &scope.options) {
        Ok(scan) => {
            #[cfg(test)]
            if let Some(counts) = reader.counts {
                counts.after_scan.run();
            }
            let (recheck, unsettled) = settle_reads(reader, &prune, &before, &walked, &scan);
            LoadedLinks {
                links: LinkState::from_scan(&scan, policy),
                recheck,
                unsettled,
            }
        }
        // No link is followed, as `LinkState::load` has it; the walked links
        // stay read, so a later change to one reads the links again.
        Err(_) => LoadedLinks {
            recheck: LinkRecheck {
                reads: before
                    .reads
                    .into_iter()
                    .filter(|(relative, _)| walked.contains(relative))
                    .collect(),
                options: before.options,
            },
            ..LoadedLinks::default()
        },
    }
}

/// Step 1 of [`load_links`]: read, before the scan, the links `walked` met
/// and those `previous` read, none the scan prunes by its name alone.
fn read_before_scan(
    reader: &LinkReader<'_>,
    prune: &NamePrune<'_>,
    walked: &[String],
    previous: &LinkRecheck,
) -> LinkRecheck {
    let known = previous
        .reads
        .iter()
        .map(|(relative, _)| relative.clone())
        .filter(|relative| !prune.prunes(relative));
    LinkRecheck::read(reader, prune, walked.iter().cloned().chain(known))
}

/// Step 2 of [`load_links`]: what the next recheck compares with, for every
/// link the scan met and every link `walked` met, the read `before` the scan
/// where there is one, and whether a link reads otherwise than the scan found
/// it.
fn settle_reads(
    reader: &LinkReader<'_>,
    prune: &NamePrune<'_>,
    before: &LinkRecheck,
    walked: &[String],
    scan: &ScanProjectResult,
) -> (LinkRecheck, bool) {
    let mut kept = walked
        .iter()
        .cloned()
        .chain(scan.links.iter().map(|link| link.relative.clone()))
        .chain(
            scan.unfollowed_links
                .iter()
                .map(|link| link.relative.clone()),
        )
        .collect::<Vec<_>>();
    kept.sort();
    kept.dedup();
    let mut reads = kept
        .into_iter()
        .map(|relative| {
            let read = match before.get(&relative) {
                Some(read) => read.clone(),
                None => reader.read(prune, &relative),
            };
            (relative, read)
        })
        .collect::<Vec<_>>();
    let mut unsettled = false;
    for link in &scan.links {
        let Ok(at) = reads.binary_search_by(|(known, _)| known.as_str().cmp(&link.relative)) else {
            continue;
        };
        let read = &mut reads[at].1;
        let as_scanned = matches!(
            read,
            Some((MetLink::Kept(kind, target), _)) if *kind == link.kind && *target == link.canonical
        );
        if as_scanned {
            continue;
        }
        unsettled = true;
        if before.get(&link.relative).is_none() {
            // Read after the scan only, the read may hold the change already:
            // the next recheck compares with what the scan found instead.
            *read = Some((MetLink::Kept(link.kind, link.canonical.clone()), None));
        }
    }
    // A link the scan met and did not follow, read after the scan only, that
    // now resolves, and not to the kind the scan read (it led nowhere then,
    // or to the other kind), changed after the scan's visit: the scan might
    // follow it now. So did one the scan left as a linked worktree
    // (`linked_worktrees`, sorted) that the prune no longer leaves as one.
    // The next recheck compares with what the scan followed of it, nothing,
    // so it finds the change. One that leads nowhere now agrees with the
    // scan not following it.
    for link in &scan.unfollowed_links {
        if before.get(&link.relative).is_some() {
            continue;
        }
        let Ok(at) = reads.binary_search_by(|(known, _)| known.as_str().cmp(&link.relative)) else {
            continue;
        };
        let read = &mut reads[at].1;
        let Some((met, _)) = read else {
            continue;
        };
        let left_as_worktree = scan.linked_worktrees.binary_search(&link.relative).is_ok();
        let still_left = matches!(
            met,
            MetLink::Pruned(
                _,
                NamePruning::ByTarget {
                    linked_worktree: true
                }
            )
        );
        if Some(met.kind()) == link.kind && (!left_as_worktree || still_left) {
            continue;
        }
        unsettled = true;
        *read = None;
    }
    (
        LinkRecheck {
            reads,
            options: prune.options().clone(),
        },
        unsettled,
    )
}

/// The followed links of `links` that lead to another file than when
/// `previous` read them: those `next` reads as file links, each read
/// otherwise than in `previous`. While the links the index follows are as
/// they were, such a link was made to lead elsewhere beside the project (a
/// link it leads through was made again), so the file the index holds at its
/// path is another, though no event says so. Shared by the idle recheck and
/// a reload of the links an event runs, which both then run one full
/// reconcile; with the recheck off nothing is read, and none is found.
fn retargeted_file_links(
    previous: &LinkRecheck,
    next: &LinkRecheck,
    links: &LinkState,
) -> Vec<String> {
    links
        .link_paths
        .iter()
        .filter(|relative| {
            let read = next.get(relative);
            matches!(read, Some(Some((met, _))) if met.kind() == LinkKind::File)
                && read != previous.get(relative)
        })
        .cloned()
        .collect()
}

/// When the next link recheck is due: never while the watcher knows no link
/// or the recheck is off; otherwise at once when `at_once` (a link changed
/// while the scan read the links), else kept as `due`, or a whole interval
/// from now when the watcher starts to know a link.
fn link_recheck_due(
    due: Option<Instant>,
    every: Option<Duration>,
    recheck: &LinkRecheck,
    at_once: bool,
) -> Option<Instant> {
    match every {
        Some(_) if !recheck.is_empty() && at_once => Some(Instant::now()),
        Some(every) if !recheck.is_empty() => Some(due.unwrap_or_else(|| Instant::now() + every)),
        _ => None,
    }
}

/// Tests: what the link recheck did.
#[cfg(test)]
#[derive(Debug, Default)]
struct LinkRecheckCounts {
    /// Whether a recheck is due: the watcher knows a link.
    armed: AtomicBool,
    /// Rounds that read every link again.
    rounds: AtomicUsize,
    /// Rounds in which a link read differently, so the links were read from
    /// the scan again.
    changes: AtomicUsize,
    /// Every read of a link, by logical path.
    reads: Mutex<BTreeMap<String, usize>>,
    /// Walks of the real tree that reading the links again made.
    walks: AtomicUsize,
    /// Run once, the first time the links are read from a scan, between the
    /// scan and the reads after it: a change made while the scan runs.
    after_scan: AfterScan,
}

/// Tests: a change [`load_links`] makes between its scan and the reads after
/// it, once.
#[cfg(test)]
#[derive(Default)]
struct AfterScan(Mutex<Option<Box<dyn FnOnce() + Send>>>);

#[cfg(test)]
impl AfterScan {
    /// Only the Linux live case sets one.
    #[cfg(target_os = "linux")]
    fn set(&self, change: impl FnOnce() + Send + 'static) {
        *self.0.lock().unwrap() = Some(Box::new(change));
    }

    fn run(&self) {
        let change = self.0.lock().unwrap().take();
        if let Some(change) = change {
            change();
        }
    }
}

#[cfg(test)]
impl std::fmt::Debug for AfterScan {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("AfterScan")
    }
}

/// Native-recursive backends' root watch does not traverse a symlinked
/// directory, so each watched directory link gets its own recursive watch, up
/// to this many.
const MAX_SUPPLEMENTAL_WATCHES: usize = 256;

/// The single warning a watcher gives when its supplemental watches were
/// capped, however often its link set is re-read.
fn supplemental_cap_warning(truncated: bool, warned: &mut bool) -> Option<String> {
    if !truncated || *warned {
        return None;
    }
    *warned = true;
    Some(format!(
        "watching only the first {MAX_SUPPLEMENTAL_WATCHES} symlinked directories; \
         changes below the rest are picked up by the next full sync"
    ))
}

/// The supplemental recursive watches for `dir_links`: the first
/// [`MAX_SUPPLEMENTAL_WATCHES`] in logical order, and whether the cap cut any.
fn supplemental_watches(dir_links: &[(String, PathBuf)]) -> (Vec<(String, PathBuf)>, bool) {
    let mut links = dir_links.to_vec();
    links.sort();
    let truncated = links.len() > MAX_SUPPLEMENTAL_WATCHES;
    links.truncate(MAX_SUPPLEMENTAL_WATCHES);
    (links, truncated)
}

/// Map an event a supplemental watch reported under its canonical target back
/// to the logical path the index uses; the longest matching target wins, and
/// any other path is returned unchanged. notify 8's FSEvents backend reported
/// real paths; notify 9 reports every backend's events under the registered
/// path, so this is a guard that normally leaves the path as it is.
fn logical_event_path(
    path: &Path,
    project_root: &Path,
    supplemental: &[(String, PathBuf)],
) -> PathBuf {
    supplemental
        .iter()
        .filter_map(|(relative, canonical)| {
            path.strip_prefix(canonical)
                .ok()
                .map(|rest| (canonical.components().count(), relative, rest))
        })
        .max_by_key(|(depth, _, _)| *depth)
        .map_or_else(
            || path.to_path_buf(),
            |(_, relative, rest)| project_root.join(relative).join(rest),
        )
}

/// What to unwatch and watch when the followed links change. Everything is
/// re-registered: a retarget keeps a logical path but changes what it resolves
/// to, and a watch keeps the inode it resolved when it was added.
fn relink_plan(old: &BTreeSet<String>, new: &BTreeSet<String>) -> (Vec<String>, Vec<String>) {
    (old.iter().cloned().collect(), new.iter().cloned().collect())
}

/// The removal hint an event really carries. inotify reports a deleted symlink
/// as a file removal and a directory moved away as a rename, so a known
/// directory that no longer is one is a removed directory whatever the hint.
fn effective_removal(
    hint: RemovalHint,
    relative: &str,
    known_dirs: &BTreeSet<String>,
    is_dir_now: bool,
) -> RemovalHint {
    if hint == RemovalHint::None && !is_dir_now && known_dirs.contains(relative) {
        RemovalHint::Directory
    } else {
        hint
    }
}

fn known_directory_paths(root: &Path, policy: &WatchPolicy) -> BTreeSet<String> {
    collect_watch_dirs(root, policy)
        .into_iter()
        .filter_map(|dir| policy.normalize_relative(dir))
        .collect()
}

fn initial_watch_targets(
    backend: WatchBackend,
    project_root: &Path,
    policy: &WatchPolicy,
) -> Vec<(PathBuf, RecursiveMode)> {
    match watch_registration(backend) {
        WatchRegistration::SingleRootRecursive => {
            vec![(project_root.to_path_buf(), RecursiveMode::Recursive)]
        }
        WatchRegistration::PerDirNonRecursive => collect_watch_dirs(project_root, policy)
            .into_iter()
            .map(|dir| (dir, RecursiveMode::NonRecursive))
            .collect(),
    }
}

fn register_new_dirs_with(
    backend: WatchBackend,
    policy: &WatchPolicy,
    new_dir: &Path,
    mut register: impl FnMut(&Path, RecursiveMode),
) {
    if watch_registration(backend) == WatchRegistration::SingleRootRecursive {
        return;
    }
    for dir in collect_watch_dirs(new_dir, policy) {
        register(&dir, RecursiveMode::NonRecursive);
    }
}

/// Register a NonRecursive watch for the directory `dir` alone on
/// per-directory backends, ignoring a failure as [`register_new_dirs`] does; a
/// no-op on the recursive ones. `dir` is a directory the walk of an arriving
/// tree is about to read ([`collect_arrived_tree`]), or a new ignored one
/// watched for a Shopify theme marker (W4-LIQ-01) or a new nested linked
/// worktree watched for its `.git`.
fn register_dir_alone(watcher: &SharedWatcher, dir: &Path) {
    if watch_registration(platform_watch_backend()) == WatchRegistration::SingleRootRecursive {
        return;
    }
    let Ok(mut guard) = watcher.lock() else {
        return;
    };
    if let Some(watcher) = guard.as_mut() {
        let _ = watcher.watch(dir, RecursiveMode::NonRecursive);
    }
}

/// Register a NonRecursive watch for `new_dir`, a directory the watcher already
/// knows, and all of its non-ignored descendants again, on per-directory
/// backends: an event naming a known directory can mean it was replaced in
/// place, which keeps the path but not the watch. This lists the whole tree
/// before it adds any watch, so a directory that arrives is registered by
/// [`collect_arrived_tree`] instead, each just before it is read. Windows and
/// macOS use one native recursive root watch, so this is intentionally a no-op
/// there.
fn register_new_dirs(watcher: &SharedWatcher, policy: &WatchPolicy, new_dir: &Path) {
    let backend = platform_watch_backend();
    if watch_registration(backend) == WatchRegistration::SingleRootRecursive {
        return;
    }
    let Ok(mut guard) = watcher.lock() else {
        return;
    };
    let Some(watcher) = guard.as_mut() else {
        return;
    };
    register_new_dirs_with(backend, policy, new_dir, |dir, mode| {
        let _ = watcher.watch(dir, mode);
    });
}

fn reconcile_watch_dirs(
    watcher: &SharedWatcher,
    project_root: &Path,
    policy: &WatchPolicy,
    known_dirs: &mut BTreeSet<String>,
    degraded: &Arc<DegradedState>,
    on_degraded: &Option<NoticeCallback>,
    on_sync_error: &Option<NoticeCallback>,
) -> bool {
    let desired = known_directory_paths(project_root, policy);
    if watch_registration(platform_watch_backend()) == WatchRegistration::SingleRootRecursive {
        *known_dirs = desired;
        return true;
    }

    let Ok(mut guard) = watcher.lock() else {
        if let Some(callback) = on_sync_error {
            callback("watch scope reload could not lock the watcher".to_string());
        }
        return true;
    };
    let Some(watcher) = guard.as_mut() else {
        *known_dirs = desired;
        return true;
    };

    for relative in known_dirs.difference(&desired) {
        // A removed directory often no longer exists by the time this runs;
        // unwatch is best-effort in that case because the backend has already
        // dropped the path. The desired set remains authoritative.
        let _ = watcher.unwatch(&project_root.join(relative));
    }
    for relative in desired.difference(known_dirs) {
        let path = project_root.join(relative);
        if let Err(err) = watcher.watch(&path, RecursiveMode::NonRecursive) {
            match handle_watch_error(&err, degraded, on_degraded, on_sync_error) {
                WatchErrorClass::Degrade => return false,
                WatchErrorClass::Warn | WatchErrorClass::Other => {}
            }
        }
    }
    *known_dirs = desired;
    true
}

/// [`LinkState::target_identities`] of the links a watcher watches.
type TargetIdentities = Option<Vec<Vec<u8>>>;

/// Watch the links again as `next` reads them, and make them the loop's: the
/// link-reached watches are registered again ([`relink`]), and the known
/// directories, the targets' identities and the supplemental watches follow.
/// `false` when the relink stopped the watcher. The caller owes the full sync
/// that applies the links.
#[cfg_attr(test, allow(clippy::too_many_arguments))]
fn adopt_links(
    watcher: &SharedWatcher,
    project_root: &Path,
    (link_state, link_targets, supplemental): (
        &mut LinkState,
        &mut TargetIdentities,
        &mut Vec<(String, PathBuf)>,
    ),
    (next_links, next_targets): (LinkState, TargetIdentities),
    known_dirs: &mut BTreeSet<String>,
    supplemental_cap_warned: &mut bool,
    (degraded, on_degraded, on_sync_error): (
        &Arc<DegradedState>,
        &Option<NoticeCallback>,
        &Option<NoticeCallback>,
    ),
    #[cfg(test)] watch_calls: Option<&WatchCallFn>,
    #[cfg(test)] faults: (Option<&WatchFaultFn>, Option<&WatchFaultFn>),
) -> bool {
    let Some((next_supplemental, truncated)) = relink(
        watcher,
        project_root,
        (&*link_state, supplemental.as_slice()),
        &next_links,
        degraded,
        on_degraded,
        on_sync_error,
        #[cfg(test)]
        watch_calls,
        #[cfg(test)]
        faults,
    ) else {
        return false;
    };
    if let Some(warning) = supplemental_cap_warning(truncated, supplemental_cap_warned)
        && let Some(callback) = on_sync_error
    {
        callback(warning);
    }
    known_dirs.retain(|dir| !link_state.watched_dirs.contains(dir));
    known_dirs.extend(next_links.watched_dirs.iter().cloned());
    *link_state = next_links;
    *link_targets = next_targets;
    *supplemental = next_supplemental;
    true
}

/// Apply a link topology change to the OS watcher: unwatch every previously
/// link-reached watch and watch the new set (see [`relink_plan`]). A watch
/// whose stream did not start is asked again ([`StreamRetries`]), and an
/// unwatch that left the stream stopped watches the root again. Returns the
/// new supplemental watches and whether their cap truncated them, or `None`
/// when a watch failure degraded the watcher or the stream was still stopped
/// once the relink had asked for every watch ([`StreamState`]).
#[cfg_attr(test, allow(clippy::too_many_arguments))]
fn relink(
    watcher: &SharedWatcher,
    project_root: &Path,
    (old, old_supplemental): (&LinkState, &[(String, PathBuf)]),
    new: &LinkState,
    degraded: &Arc<DegradedState>,
    on_degraded: &Option<NoticeCallback>,
    on_sync_error: &Option<NoticeCallback>,
    #[cfg(test)] watch_calls: Option<&WatchCallFn>,
    #[cfg(test)] (watch_fault, unwatch_fault): (Option<&WatchFaultFn>, Option<&WatchFaultFn>),
) -> Option<(Vec<(String, PathBuf)>, bool)> {
    let registration = watch_registration(platform_watch_backend());
    let (new_supplemental, truncated) = match registration {
        WatchRegistration::SingleRootRecursive => supplemental_watches(&new.dir_links),
        WatchRegistration::PerDirNonRecursive => (Vec::new(), false),
    };
    let (old_set, new_set, mode) = match registration {
        WatchRegistration::PerDirNonRecursive => (
            old.watched_dirs.clone(),
            new.watched_dirs.clone(),
            RecursiveMode::NonRecursive,
        ),
        WatchRegistration::SingleRootRecursive => (
            old_supplemental
                .iter()
                .map(|(dir, _)| dir.clone())
                .collect(),
            new_supplemental
                .iter()
                .map(|(dir, _)| dir.clone())
                .collect(),
            RecursiveMode::Recursive,
        ),
    };
    #[cfg(test)]
    if let Some(told) = watch_calls {
        let (unwatch, watch) = relink_plan(&old_set, &new_set);
        for dir in unwatch {
            told(WatchCall::Unwatch, &project_root.join(dir));
        }
        for dir in watch {
            told(WatchCall::Watch, &project_root.join(dir));
        }
    }
    let Ok(mut guard) = watcher.lock() else {
        return Some((new_supplemental, truncated));
    };
    let Some(watcher) = guard.as_mut() else {
        return Some((new_supplemental, truncated));
    };
    let (unwatch, watch) = relink_plan(&old_set, &new_set);
    let mut retries = StreamRetries::default();
    let mut stream = StreamState::default();
    let mut stream_stopped = false;
    for dir in unwatch {
        let path = project_root.join(dir);
        // A test may refuse the unwatch in place of the backend.
        #[cfg(test)]
        let unwatched = match unwatch_fault.and_then(|fault| fault(&path)) {
            Some(err) => Err(err),
            None => watcher.unwatch(&path),
        };
        #[cfg(not(test))]
        let unwatched = watcher.unwatch(&path);
        // Best effort: a removed link's watch is often already gone. But an
        // unwatch builds FSEvents' one stream again too, and one that did not
        // start leaves every path without events.
        if let Err(err) = unwatched
            && stream_failed_to_start(&err)
        {
            stream_stopped = true;
            stream.stopped(err);
        }
    }
    if stream_stopped {
        // The root's entry is unchanged, so watching it again only builds
        // the stream again, with every path still registered.
        #[cfg(test)]
        if let Some(told) = watch_calls {
            told(WatchCall::Watch, project_root);
        }
        let root_mode = match registration {
            WatchRegistration::SingleRootRecursive => RecursiveMode::Recursive,
            WatchRegistration::PerDirNonRecursive => RecursiveMode::NonRecursive,
        };
        let rewatched = watch_retrying(&mut retries, || {
            // A test may refuse the watch in place of the backend.
            #[cfg(test)]
            if let Some(err) = watch_fault.and_then(|fault| fault(project_root)) {
                return Err(err);
            }
            watcher.watch(project_root, root_mode)
        });
        match rewatched {
            Ok(()) => stream.started(),
            Err(err) if stream_failed_to_start(&err) => stream.stopped(err),
            Err(err) => match handle_watch_error(&err, degraded, on_degraded, on_sync_error) {
                WatchErrorClass::Degrade => return None,
                WatchErrorClass::Warn | WatchErrorClass::Other => {}
            },
        }
    }
    for dir in watch {
        let path = project_root.join(dir);
        let registered = watch_retrying(&mut retries, || {
            // A test may refuse the watch in place of the backend.
            #[cfg(test)]
            if let Some(err) = watch_fault.and_then(|fault| fault(&path)) {
                return Err(err);
            }
            watcher.watch(&path, mode)
        });
        match registered {
            Ok(()) => stream.started(),
            Err(err) if stream_failed_to_start(&err) => stream.stopped(err),
            Err(err) => match handle_watch_error(&err, degraded, on_degraded, on_sync_error) {
                WatchErrorClass::Degrade => return None,
                WatchErrorClass::Warn | WatchErrorClass::Other => {}
            },
        }
    }
    if let Some(err) = stream.still_stopped() {
        disable_for_a_stream_that_never_started(&err, degraded, on_degraded);
        return None;
    }
    Some((new_supplemental, truncated))
}

/// Double `prev` for the next backoff step, saturating at [`MAX_BACKOFF`].
///
/// A zero/sub-ms `prev` seeds the schedule at 1ms so the doubling progresses; the
/// result is guaranteed never to exceed 30s.
pub fn next_backoff(prev: Duration) -> Duration {
    let seed = if prev.is_zero() {
        Duration::from_millis(1)
    } else {
        prev
    };
    seed.saturating_mul(2).min(MAX_BACKOFF)
}

/// Shared degraded flag + reason, readable by [`ProjectWatcher`] accessors while
/// the event loop / setup path mutate it.
#[derive(Default)]
struct DegradedState {
    degraded: AtomicBool,
    /// Set while lock contention paused auto-sync: the watcher still collects
    /// changes and retries a full reconcile, which clears the whole state.
    recovering: AtomicBool,
    reason: Mutex<Option<String>>,
}

impl DegradedState {
    /// Auto-sync stopped for good (until a restart).
    fn mark(&self, reason: String) {
        if let Ok(mut guard) = self.reason.lock() {
            *guard = Some(reason);
        }
        self.recovering.store(false, Ordering::SeqCst);
        self.degraded.store(true, Ordering::SeqCst);
    }

    /// Auto-sync paused by lock contention, recovering on its own.
    fn mark_recovering(&self, reason: String) {
        if let Ok(mut guard) = self.reason.lock() {
            *guard = Some(reason);
        }
        self.recovering.store(true, Ordering::SeqCst);
        self.degraded.store(true, Ordering::SeqCst);
    }

    /// A committed full reconcile ends a recovery; a stopped watcher stays stopped.
    fn recover(&self) {
        if self.recovering.swap(false, Ordering::SeqCst) {
            if let Ok(mut guard) = self.reason.lock() {
                *guard = None;
            }
            self.degraded.store(false, Ordering::SeqCst);
        }
    }

    fn is_degraded(&self) -> bool {
        self.degraded.load(Ordering::SeqCst)
    }

    fn is_recovering(&self) -> bool {
        self.recovering.load(Ordering::SeqCst)
    }

    fn reason(&self) -> Option<String> {
        self.reason.lock().ok().and_then(|guard| guard.clone())
    }

    fn health(&self) -> WatchHealth {
        let reason = self.reason().unwrap_or_default();
        if !self.is_degraded() {
            WatchHealth::Healthy
        } else if self.is_recovering() {
            WatchHealth::Recovering { reason }
        } else {
            WatchHealth::Disabled { reason }
        }
    }
}

/// Auto-sync health of a project's live watcher in this process, for the hosts
/// that answer from its index (upstream #876, #1959).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchHealth {
    /// Watching, and every change is synced or queued for a retry.
    Healthy,
    /// Another writer held the index past the contention budget. Changes are
    /// still collected and a full reconcile is retried, but until one commits
    /// the index may be stale.
    Recovering { reason: String },
    /// Watching stopped (watch resources exhausted, or sync failing
    /// persistently): the index is frozen until `codegraph sync` and a restart.
    Disabled { reason: String },
}

type HealthRegistry = Mutex<HashMap<PathBuf, std::sync::Weak<DegradedState>>>;

fn health_registry() -> &'static HealthRegistry {
    static REGISTRY: OnceLock<HealthRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The auto-sync health of the live watcher this process runs for
/// `project_root`, or `None` when it runs none.
pub fn watch_health(project_root: &Path) -> Option<WatchHealth> {
    let key = project_root
        .canonicalize()
        .unwrap_or_else(|_| project_root.to_path_buf());
    let registry = health_registry().lock().ok()?;
    registry
        .get(&key)
        .and_then(std::sync::Weak::upgrade)
        .map(|state| state.health())
}

/// Test seam: publish `health` for `project_root` as a watcher there would,
/// for as long as the returned guard lives.
#[cfg(feature = "test-hooks")]
pub fn register_watch_health_for_tests(
    project_root: &Path,
    health: WatchHealth,
) -> WatchHealthGuard {
    let key = project_root
        .canonicalize()
        .unwrap_or_else(|_| project_root.to_path_buf());
    let state = Arc::new(DegradedState::default());
    match health {
        WatchHealth::Healthy => {}
        WatchHealth::Recovering { reason } => state.mark_recovering(reason),
        WatchHealth::Disabled { reason } => state.mark(reason),
    }
    register_health(&key, &state);
    WatchHealthGuard { key, state }
}

/// Keeps a [`register_watch_health_for_tests`] registration alive.
#[cfg(feature = "test-hooks")]
pub struct WatchHealthGuard {
    key: PathBuf,
    state: Arc<DegradedState>,
}

#[cfg(feature = "test-hooks")]
impl Drop for WatchHealthGuard {
    fn drop(&mut self) {
        unregister_health(&self.key, &self.state);
    }
}

fn register_health(project_root: &Path, state: &Arc<DegradedState>) {
    if let Ok(mut registry) = health_registry().lock() {
        registry.insert(project_root.to_path_buf(), Arc::downgrade(state));
    }
}

fn unregister_health(project_root: &Path, state: &Arc<DegradedState>) {
    if let Ok(mut registry) = health_registry().lock()
        && registry
            .get(project_root)
            .is_some_and(|registered| std::ptr::eq(registered.as_ptr(), Arc::as_ptr(state)))
    {
        registry.remove(project_root);
    }
}

#[derive(Clone)]
pub struct WatchOptions {
    pub debounce: Duration,
    pub no_watch: bool,
    pub db_path: Option<PathBuf>,
    pub inert_for_tests: bool,
    pub on_sync_complete: Option<SyncCallback>,
    /// Called ONCE when the watcher degrades permanently (fd/file-table
    /// exhaustion). The argument is a human-readable reason for STDERR.
    pub on_degraded: Option<NoticeCallback>,
    /// Called for a non-degrading watch/sync error (e.g. inotify watch-count
    /// exhaustion). May fire more than once; the watcher keeps running.
    pub on_sync_error: Option<NoticeCallback>,
    /// Asked before each sync. `false` means this process no longer owns the
    /// project's writer slot: the watcher stops for good, without syncing.
    /// `None` (the default) syncs unasked.
    pub writer_gate: Option<WriterGate>,
    /// The addressed project's `config.toml` indexing scope. Threaded into the
    /// [`WatchPolicy`] and default sync functions so watcher scope matches scan.
    pub ignore_dirs: Vec<String>,
    pub ignore_paths: Vec<String>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    /// The addressed project's custom extension→language overrides (its
    /// current-root `codegraph.json`), so the watcher HANDLES a file the project
    /// declared as source. Empty = built-in detection only.
    pub extensions: Arc<ExtensionOverrides>,
    sync_fn: Option<SyncFn>,
    /// Override for the whole-project sync a removed directory escalates to.
    /// Defaults to [`crate::sync::sync_project_once`]; tests inject a counter.
    full_sync_fn: Option<FullSyncFn>,
    /// Cooperative cancellation shared with the default sync closures, so a
    /// shutdown can refuse queued lease loops and interrupt a running one
    /// (frozen plan lines 598-601).
    cancel: SyncCancellation,
    /// Cumulative backoff a sync spends waiting out another writer before
    /// auto-sync pauses as RECOVERING. Defaults to [`MAX_BACKOFF`].
    pub lock_contention_budget: Duration,
    /// How often a RECOVERING watcher retries its full reconcile. Defaults to
    /// [`LOCK_RECOVERY_INTERVAL`].
    pub lock_recovery_interval: Duration,
    /// How often an idle watcher checks the index for changes its events never
    /// reported (the drift sentinel). `None` turns it off. Defaults to
    /// [`CODEGRAPH_WATCH_SENTINEL_MS`] on Windows and `None` elsewhere. notify's
    /// Windows backend reports a change buffer that overflowed, or one holding a
    /// record it cannot decode, as a rescan; but when a read of directory
    /// changes fails it reports the error and ends the watch, so no later change
    /// under that watch is reported.
    pub drift_sentinel: Option<Duration>,
    /// Override for the sentinel's check. Defaults to the delta `codegraph
    /// status` reports; tests inject a script.
    drift_check_fn: Option<DriftCheckFn>,
    /// How long a burst of at most [`QUICK_SYNC_MAX_PENDING`] files waits
    /// before its sync, when that is shorter than the debounce (upstream
    /// #1397's quick fire, [`quiet_window`]). Defaults to
    /// [`QUICK_SYNC_QUIET`]; `None` makes every burst wait the whole debounce,
    /// for tests that hold their events pending.
    quick_window: Option<Duration>,
    /// Tests: refuses a start target's or a relink's watch with the error it
    /// returns, in place of the backend, so a refused root or link watch
    /// needs no spent OS limit.
    #[cfg(test)]
    watch_fault: Option<WatchFaultFn>,
    /// Tests: told of what each relink and each re-watch after drift
    /// unwatches and watches.
    #[cfg(test)]
    watch_calls: Option<WatchCallFn>,
    /// Tests: refuses a relink's unwatch of a path with the error it returns,
    /// in place of the backend.
    #[cfg(test)]
    unwatch_fault: Option<WatchFaultFn>,
    /// Tests: how often an idle watcher reads each link it knows again, in
    /// place of [`LINK_RECHECK_INTERVAL`]; `None` turns the recheck off.
    #[cfg(test)]
    link_recheck: Option<Duration>,
    /// Tests: counts what the link recheck does.
    #[cfg(test)]
    link_recheck_counts: Option<Arc<LinkRecheckCounts>>,
}

/// How often a watcher paused by lock contention retries its full reconcile,
/// so a long-lived writer is not polled in a loop (upstream #1959's re-arm
/// cooldown).
pub const LOCK_RECOVERY_INTERVAL: Duration = Duration::from_secs(30);

/// Above this many pending paths a burst syncs the whole project instead of
/// path by path (upstream #1397's `SCOPED_SYNC_MAX_PENDING`). A branch switch or
/// mass rename is cheaper to diff once, and the full scan also repairs anything
/// the burst's events failed to report.
const SCOPED_SYNC_MAX_PENDING: usize = 500;

/// At most this many pending files sync after the quick window instead of
/// the whole debounce (upstream #1397's `QUICK_SYNC_MAX_PENDING`): a save of
/// one or two files.
const QUICK_SYNC_MAX_PENDING: usize = 2;

/// The quick window (upstream #1397's `QUICK_SYNC_QUIET_MS`).
const QUICK_SYNC_QUIET: Duration = Duration::from_millis(300);

/// How long the watcher waits after an event before it syncs: a burst of at
/// most [`QUICK_SYNC_MAX_PENDING`] files waits `quick` or the debounce,
/// whichever is shorter; a larger burst, a burst that owes a full
/// reconcile, or a watcher without a quick window waits the whole debounce.
/// Every event that queues a change restarts the wait either way, so the sync
/// still follows the burst's last change; an event the index keeps nothing of
/// restarts nothing. KEEP-RUST: upstream's 100 ms floor is not applied,
/// so the wait never exceeds a debounce configured below it (the env and
/// config values are clamped to at least 100 ms already).
fn quiet_window(
    pending: usize,
    full_sync_pending: bool,
    debounce: Duration,
    quick: Option<Duration>,
) -> Duration {
    match quick {
        Some(quick) if pending <= QUICK_SYNC_MAX_PENDING && !full_sync_pending => {
            debounce.min(quick)
        }
        _ => debounce,
    }
}

/// Env var name: milliseconds between drift-sentinel checks of an idle watcher
/// on Windows (default 60000); `0` turns the sentinel off. Windows runs it
/// because its backend ends a watch whose read of directory changes failed;
/// other platforms run none.
pub const CODEGRAPH_WATCH_SENTINEL_MS: &str = "CODEGRAPH_WATCH_SENTINEL_MS";
const DEFAULT_SENTINEL_MS: u64 = 60_000;
const MIN_SENTINEL_MS: u64 = 1_000;
const MAX_SENTINEL_MS: u64 = 3_600_000;

/// How long one sentinel check waits for a shared index lease before skipping
/// the round: a writer holding the index is already syncing it.
const DRIFT_READ_BUDGET: Duration = Duration::from_millis(250);

fn drift_sentinel_from_env() -> Option<Duration> {
    if cfg!(windows) {
        parse_sentinel_ms(std::env::var(CODEGRAPH_WATCH_SENTINEL_MS).ok().as_deref())
    } else {
        None
    }
}

/// Unset, empty or malformed gives the default; `0` disables; anything else is
/// clamped to [`MIN_SENTINEL_MS`, `MAX_SENTINEL_MS`].
fn parse_sentinel_ms(raw: Option<&str>) -> Option<Duration> {
    let millis = raw
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
        .and_then(|raw| raw.parse::<u64>().ok())
        .unwrap_or(DEFAULT_SENTINEL_MS);
    (millis > 0).then(|| Duration::from_millis(millis.clamp(MIN_SENTINEL_MS, MAX_SENTINEL_MS)))
}

impl Default for WatchOptions {
    fn default() -> Self {
        let indexing = codegraph_core::config::IndexingConfig::default();
        Self {
            // Upstream default debounce is 2000ms (`watch-policy.ts` notes and
            // `watcher.ts:86-90,220-223`); env override is clamped [100ms, 60s].
            debounce: debounce_from_env(),
            no_watch: false,
            db_path: None,
            inert_for_tests: false,
            on_sync_complete: None,
            on_degraded: None,
            on_sync_error: None,
            writer_gate: None,
            ignore_dirs: indexing.ignore_dirs,
            ignore_paths: indexing.ignore_paths,
            include: indexing.include,
            exclude: indexing.exclude,
            extensions: ExtensionOverrides::empty(),
            sync_fn: None,
            full_sync_fn: None,
            cancel: SyncCancellation::new(),
            lock_contention_budget: MAX_BACKOFF,
            lock_recovery_interval: LOCK_RECOVERY_INTERVAL,
            drift_sentinel: drift_sentinel_from_env(),
            drift_check_fn: None,
            quick_window: Some(QUICK_SYNC_QUIET),
            #[cfg(test)]
            watch_fault: None,
            #[cfg(test)]
            watch_calls: None,
            #[cfg(test)]
            unwatch_fault: None,
            #[cfg(test)]
            link_recheck: link_recheck_default(),
            #[cfg(test)]
            link_recheck_counts: None,
        }
    }
}

impl WatchOptions {
    /// Build watch options from ONE project's immutable [`Config`] and its own
    /// extension overrides.
    ///
    /// Indexing scope and the debounce window come from that project, and
    /// `watch.enabled = false` disables watching for it. An explicit
    /// `CODEGRAPH_WATCH_DEBOUNCE_MS` still wins over config.
    /// Share `cancel` with this watcher's default sync closures so a shutdown
    /// can cancel queued and running lease loops.
    #[must_use]
    pub fn with_cancellation(mut self, cancel: SyncCancellation) -> Self {
        self.cancel = cancel;
        self
    }

    /// A watcher that OBSERVES and never syncs.
    ///
    /// `on_paths` receives each settled batch of root-relative logical paths —
    /// exactly the set a syncing watcher would hand its incremental sync — and
    /// `on_scan` is called when the change cannot be described path by path (a
    /// removed or renamed directory, a link topology or control-file change):
    /// the case a syncing watcher escalates to a full sync. Both replace the
    /// two sync closures and report an empty [`SyncOutcome`], so the default
    /// closures, which open the index for writing, are never constructed.
    /// Registration, scope, symlink mapping, debounce and the degrade latch are
    /// the watcher's own. Used by the browser viewer's live channel.
    #[must_use]
    pub fn observe_only(
        mut self,
        on_paths: impl Fn(Vec<String>) + Send + Sync + 'static,
        on_scan: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        self.sync_fn = Some(Arc::new(move |paths| {
            on_paths(paths);
            Ok(SyncOutcome::default())
        }));
        self.full_sync_fn = Some(Arc::new(move || {
            on_scan();
            Ok(SyncOutcome::default())
        }));
        // Index drift is the syncing watcher's to repair, not an observer's.
        self.drift_sentinel = None;
        self
    }

    #[must_use]
    pub fn for_project(config: &Config, extensions: Arc<ExtensionOverrides>) -> Self {
        Self {
            debounce: debounce_from_env_or(config.watch.debounce_ms),
            no_watch: !config.watch.enabled,
            ignore_dirs: config.indexing.ignore_dirs.clone(),
            ignore_paths: config.indexing.ignore_paths.clone(),
            include: config.indexing.include.clone(),
            exclude: config.indexing.exclude.clone(),
            extensions,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingFile {
    pub path: String,
    pub first_seen_ms: u128,
    pub last_seen_ms: u128,
}

pub struct ProjectWatcher {
    tx: Sender<LoopMessage>,
    thread: Option<JoinHandle<()>>,
    watcher: SharedWatcher,
    degraded: Arc<DegradedState>,
    /// The canonical project root its health is registered under.
    health_key: PathBuf,
    cancel: SyncCancellation,
    /// Set by the event-loop thread as its LAST action. Lets a caller observe
    /// completion without joining, so a bounded shutdown never blocks on a
    /// still-running sync (see [`Self::begin_shutdown`]).
    finished: Arc<AtomicBool>,
}

pub fn start_serve_watcher(
    project_root: impl AsRef<Path>,
    options: WatchOptions,
) -> Result<Option<ProjectWatcher>> {
    ProjectWatcher::start(project_root, options)
}

/// Build [`WatchOptions`] from the ADDRESSED project's own immutable config.
///
/// Loads `<current_root>/config.toml` and `<current_root>/codegraph.json` through
/// the resolved [`IndexPaths`], so a caller that serves several projects in one
/// process (a shared daemon, a global HTTP server) gives each watcher that
/// project's include/exclude, debounce, enable flag, and extension overrides —
/// never another project's and never a process-global value.
pub fn watch_options_for_project(project_root: impl AsRef<Path>) -> Result<WatchOptions> {
    let paths = IndexPaths::resolve(
        project_root.as_ref(),
        std::env::var("CODEGRAPH_DIR").ok().as_deref(),
    )?;
    let config = Config::load_for_paths(None, &paths)?;
    let extensions = ExtensionOverrides::load_for_paths(&paths);
    Ok(WatchOptions::for_project(&config, extensions))
}

impl ProjectWatcher {
    pub fn start(project_root: impl AsRef<Path>, options: WatchOptions) -> Result<Option<Self>> {
        let requested_root = project_root.as_ref().to_path_buf();
        if watch_disabled_reason(&requested_root, options.no_watch).is_some() {
            return Ok(None);
        }
        let index_paths = Arc::new(IndexPaths::resolve(
            &requested_root,
            std::env::var("CODEGRAPH_DIR").ok().as_deref(),
        )?);
        // Keep every watcher path in the same physical namespace as IndexPaths.
        // This matters on Windows, where canonical paths carry a `\\?\` prefix:
        // mixing that spelling with the requested root makes absolute control
        // events fail `WatchPolicy::normalize_relative` before classification.
        let project_root = index_paths.project().to_path_buf();
        let control_files = ControlFiles::new(&project_root, &index_paths);
        // The control inputs the index records (W5-06): their events reach the
        // sync though they are no source files. An index that cannot be read
        // yet records none; the first sync refreshes the list.
        let control_paths = codegraph_store::Store::open_for_read(
            &index_paths,
            Instant::now() + Duration::from_secs(2),
            || false,
        )
        .ok()
        .and_then(|store| crate::control_inputs::recorded_paths(&store).ok())
        .unwrap_or_default();
        let runtime_scope = RuntimeWatchScope::from_options(&project_root, &options);
        let policy = runtime_scope.policy.clone();
        let db_path = match options.db_path.clone() {
            Some(db) => db,
            None => index_paths.current_db(),
        };
        let cancel = options.cancel.clone();
        let sync_fn = options.sync_fn.clone().unwrap_or_else(|| {
            let project_root = project_root.clone();
            let db_path = db_path.clone();
            let cancel = cancel.clone();
            Arc::new(move |paths| {
                sync_changed_paths_cancellable(&project_root, &db_path, paths, &cancel)
            })
        });
        // A removed directory cannot be expressed as a path list (its tracked
        // descendants are only discoverable by diffing the whole index against
        // disk), so it escalates to the SAME full sync `codegraph sync` runs.
        let full_sync_fn = options.full_sync_fn.clone().unwrap_or_else(|| {
            let project_root = project_root.clone();
            let cancel = cancel.clone();
            Arc::new(move || sync_project_once_cancellable(&project_root, &cancel))
        });
        let drift_sentinel = options.drift_sentinel;
        let drift_check_fn = options.drift_check_fn.clone().unwrap_or_else(|| {
            let project_root = project_root.clone();
            let index_paths = Arc::clone(&index_paths);
            let cancel = cancel.clone();
            Arc::new(move || index_drift(&project_root, &index_paths, &cancel))
        });
        let (tx, rx) = mpsc::channel();
        let degraded = Arc::new(DegradedState::default());
        let health_key = project_root.clone();
        let lock_contention_budget = options.lock_contention_budget;
        let lock_recovery_interval = options.lock_recovery_interval;
        let quick_window = options.quick_window;
        // Capture directory identity before registering the backend. Windows emits
        // `RemoveKind::Any` after deletion, so this pre-event snapshot is the only
        // deterministic way to distinguish a known directory from an extensionless
        // file without inspecting a path that no longer exists.
        let (real_dirs, walked_links) = collect_watch_tree(&project_root, &policy);
        #[cfg(test)]
        let link_recheck = options.link_recheck;
        #[cfg(not(test))]
        let link_recheck = link_recheck_default();
        #[cfg(test)]
        let link_recheck_counts = options.link_recheck_counts.clone();
        // The links the index follows, as the scan chose them (#770), and,
        // with the recheck on, each link read for it (see `load_links`). A
        // tree without a single symlink never pays for that second walk, and
        // with the recheck off no link is read.
        let LoadedLinks {
            links: link_state,
            recheck,
            unsettled: recheck_at_once,
        } = if walked_links.is_empty() {
            LoadedLinks::default()
        } else if link_recheck.is_none() {
            LoadedLinks {
                links: LinkState::load(&project_root, &index_paths, &policy),
                ..LoadedLinks::default()
            }
        } else {
            let reader = LinkReader {
                project_root: &project_root,
                #[cfg(test)]
                counts: link_recheck_counts.as_deref(),
            };
            load_links(
                &reader,
                &index_paths,
                &policy,
                &walked_links,
                &LinkRecheck::default(),
            )
        };
        #[cfg(test)]
        if let Some(counts) = &link_recheck_counts {
            counts.armed.store(
                link_recheck_due(None, link_recheck, &recheck, false).is_some(),
                Ordering::SeqCst,
            );
        }
        // The directories the links lead to, as the watches below are added.
        let link_targets = link_state.target_identities();
        let mut known_dirs = real_dirs
            .iter()
            .filter_map(|dir| policy.normalize_relative(dir))
            .collect::<BTreeSet<_>>();
        known_dirs.extend(link_state.watched_dirs.iter().cloned());
        let (supplemental, supplemental_truncated) = if watch_registration(platform_watch_backend())
            == WatchRegistration::SingleRootRecursive
        {
            supplemental_watches(&link_state.dir_links)
        } else {
            (Vec::new(), false)
        };
        let mut supplemental_cap_warned = false;
        if let Some(warning) =
            supplemental_cap_warning(supplemental_truncated, &mut supplemental_cap_warned)
            && let Some(callback) = &options.on_sync_error
        {
            callback(warning);
        }

        // Build the OS watcher and register the pruned watch set BEFORE spawning
        // the loop, so its create-event handler can share the same watcher to add
        // watches for newly-created directories (Linux NonRecursive — see below).
        let watcher: SharedWatcher = if options.inert_for_tests {
            Arc::new(Mutex::new(None))
        } else {
            // FSEvents allows a process stream roots up to a twelfth of its soft
            // open-file limit: the first watcher raises a low one, once per
            // process, before it registers anything.
            #[cfg(target_os = "macos")]
            crate::open_file_limit::raise_once();
            let callback_tx = tx.clone();
            let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
                forward_notify(&callback_tx, event);
            })?;
            // Windows ReadDirectoryChangesW and macOS FSEvents cover descendants
            // with one recursive root watch. Registering every directory separately
            // is both redundant and expensive on Windows (one 64 KiB buffer plus OS
            // handles per registration in notify 9). Other targets retain the
            // pruned per-directory NonRecursive strategy that prevents Linux
            // inotify exhaustion.
            let backend = platform_watch_backend();
            let mut targets = initial_watch_targets(backend, &project_root, &policy);
            // Directories reached through a followed link: one NonRecursive
            // watch per logical directory, or one Recursive supplemental watch
            // per directory link where the root watch is recursive.
            match watch_registration(backend) {
                WatchRegistration::PerDirNonRecursive => targets.extend(
                    link_state
                        .watched_dirs
                        .iter()
                        .map(|dir| (project_root.join(dir), RecursiveMode::NonRecursive)),
                ),
                WatchRegistration::SingleRootRecursive => targets.extend(
                    supplemental
                        .iter()
                        .map(|(dir, _)| (project_root.join(dir), RecursiveMode::Recursive)),
                ),
            }
            // The index root is structurally ignored source, but its two
            // project-control files must still be observed. Per-directory
            // backends therefore add one explicit non-recursive control watch.
            if watch_registration(backend) == WatchRegistration::PerDirNonRecursive
                && index_paths.current_root().is_dir()
                && !targets
                    .iter()
                    .any(|(dir, _)| dir == index_paths.current_root())
            {
                targets.push((
                    index_paths.current_root().to_path_buf(),
                    RecursiveMode::NonRecursive,
                ));
            }
            // `.git/` is never watched as source either, yet the repository's
            // `.git/info/exclude` decides scan membership like the root
            // `.gitignore` (upstream #1728), so its directory gets the same
            // explicit control watch. A recursive root watch already reports it.
            if watch_registration(backend) == WatchRegistration::PerDirNonRecursive
                && let Some(info) = codegraph_extract::engine::repository_exclude_dir(&project_root)
            {
                targets.push((info, RecursiveMode::NonRecursive));
            }
            let mut watch_err: Option<notify::Error> = None;
            let mut retries = StreamRetries::default();
            let mut stream = StreamState::default();
            for (dir, mode) in &targets {
                let registered = watch_retrying(&mut retries, || {
                    // A test may refuse a target in place of the backend.
                    #[cfg(test)]
                    if let Some(err) = options.watch_fault.as_ref().and_then(|fault| fault(dir)) {
                        return Err(err);
                    }
                    watcher.watch(dir, *mode)
                });
                if registered.is_ok() {
                    stream.started();
                }
                if let Err(err) = registered {
                    let is_root = dir == &project_root;
                    match classify_notify_error(&err) {
                        // fd/file-table exhaustion can never recover: degrade once.
                        // A failure on the root is fatal to coverage; on a subdir we
                        // still degrade (the watch is incomplete and won't recover).
                        WatchErrorClass::Degrade => {
                            let reason = format!("watch {} failed: {err}", escape_path(dir));
                            if !degraded.is_degraded() {
                                degraded.mark(reason.clone());
                                if let Some(cb) = &options.on_degraded {
                                    cb(reason);
                                }
                            }
                        }
                        // Without the ROOT's own watch no change in the root
                        // directory is seen, and on a recursive backend none outside
                        // the followed links' own watches: its refusal fails the
                        // start, for a user-raisable limit as for anything else. A
                        // host logs the error as one line, so its message carries
                        // the backend's reason.
                        WatchErrorClass::Warn | WatchErrorClass::Other if is_root => {
                            return Err(anyhow::anyhow!("watch {}: {err}", escape_path(dir)));
                        }
                        // A stream that still did not start after the retries
                        // leaves every path without events, whichever path it
                        // was asked for, until a later watch starts it again.
                        WatchErrorClass::Other if stream_failed_to_start(&err) => {
                            stream.stopped(err);
                        }
                        // A user-raisable watch limit below the root: inotify's watch
                        // count or the FSEvents stream-root budget. Warn and keep the
                        // watches we did manage to register.
                        WatchErrorClass::Warn => {
                            if let Some(cb) = &options.on_sync_error {
                                cb(format!("watch {} warning: {err}", escape_path(dir)));
                            }
                        }
                        // Any other error on a subdir: remember the first one but keep
                        // going so a single bad dir doesn't sink the whole watcher.
                        WatchErrorClass::Other => {
                            watch_err.get_or_insert(err);
                        }
                    }
                }
            }
            if let Some(err) = stream.still_stopped() {
                disable_for_a_stream_that_never_started(&err, &degraded, &options.on_degraded);
            }
            if let (Some(err), Some(cb)) = (&watch_err, &options.on_sync_error) {
                cb(format!("watch (partial) warning: {err}"));
            }
            Arc::new(Mutex::new(Some(watcher)))
        };

        let on_sync_complete = options.on_sync_complete.clone();
        let on_degraded = options.on_degraded.clone();
        let on_sync_error = options.on_sync_error.clone();
        let writer_gate = options.writer_gate.clone();
        let loop_degraded = Arc::clone(&degraded);
        let loop_watcher = Arc::clone(&watcher);
        let finished = Arc::new(AtomicBool::new(false));
        let loop_finished = Arc::clone(&finished);
        #[cfg(test)]
        let watch_calls = options.watch_calls.clone();
        #[cfg(test)]
        let watch_fault = options.watch_fault.clone();
        #[cfg(test)]
        let unwatch_fault = options.unwatch_fault.clone();
        let thread = thread::spawn(move || {
            event_loop(EventLoopCtx {
                rx,
                project_root,
                index_paths,
                control_files,
                runtime_scope,
                sync_fn,
                full_sync_fn,
                on_sync_complete,
                on_degraded,
                on_sync_error,
                writer_gate,
                degraded: loop_degraded,
                watcher: loop_watcher,
                known_dirs,
                link_state,
                link_targets,
                supplemental,
                supplemental_cap_warned,
                recheck,
                recheck_at_once,
                link_recheck,
                lock_contention_budget,
                lock_recovery_interval,
                drift_sentinel,
                drift_check_fn,
                control_paths,
                quick_window,
                #[cfg(test)]
                watch_calls,
                #[cfg(test)]
                watch_fault,
                #[cfg(test)]
                unwatch_fault,
                #[cfg(test)]
                link_recheck_counts,
            });
            loop_finished.store(true, Ordering::SeqCst);
        });

        register_health(&health_key, &degraded);
        Ok(Some(Self {
            tx,
            thread: Some(thread),
            watcher,
            degraded,
            health_key,
            cancel,
            finished,
        }))
    }

    /// Begin shutdown WITHOUT joining: stop delivering new OS events, refuse
    /// queued lease loops, interrupt a running one, and ask the event loop to
    /// exit. Idempotent and never blocks.
    ///
    /// The join is deliberately separated from this signal. A running sync can
    /// hold the event-loop thread for the whole extraction pass, so joining here
    /// (as `stop`/`Drop` do) would block past any caller-side deadline and make a
    /// bounded drain unbounded. Callers poll [`Self::is_finished`] against their
    /// own budget and then either [`Self::stop`] (an instant join) or
    /// [`Self::detach`].
    pub fn begin_shutdown(&self) {
        self.cancel.cancel();
        if let Ok(mut guard) = self.watcher.lock() {
            let _ = guard.take();
        }
        let _ = self.tx.send(LoopMessage::Stop);
    }

    /// Whether the event-loop thread has run to completion.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    /// Give up ownership of the event-loop thread without joining it.
    ///
    /// Used only after a bounded shutdown deadline elapsed: the loop is already
    /// cancelled and will exit on its own, and the caller has already reported an
    /// INCOMPLETE drain, so nothing destructive proceeds behind it. Dropping the
    /// `JoinHandle` detaches the thread, and the subsequent `Drop` finds no handle
    /// to join.
    pub fn detach(mut self) {
        let _ = self.thread.take();
    }

    /// The watcher's cooperative cancellation handle. A shutdown cancels it so
    /// queued lease loops refuse immediately and a running one returns a typed
    /// error, then waits for [`SyncCancellation::active_syncs`] to reach zero
    /// before considering the watcher drained.
    #[must_use]
    pub fn cancellation(&self) -> SyncCancellation {
        self.cancel.clone()
    }

    pub fn is_degraded(&self) -> bool {
        self.degraded.is_degraded()
    }

    pub fn degraded_reason(&self) -> Option<String> {
        self.degraded.reason()
    }

    /// Auto-sync health; [`WatchHealth::Recovering`] while lock contention
    /// paused it and a full reconcile has not committed yet.
    pub fn health(&self) -> WatchHealth {
        self.degraded.health()
    }

    pub fn ingest_event_for_tests(&self, relative: impl Into<PathBuf>) {
        let _ = self.tx.send(LoopMessage::Event(WatchEventBatch::paths(vec![
            relative.into(),
        ])));
    }

    /// Feed one notify callback result exactly as the OS watcher would, so a
    /// test can produce the `Rescan` and path-less shapes no runner emits on
    /// demand.
    pub fn ingest_notify_event_for_tests(&self, event: notify::Result<Event>) {
        forward_notify(&self.tx, event);
    }

    /// Feed a REMOVED-DIRECTORY event, the notify `Remove(RemoveKind::Folder)`
    /// shape, without needing a real OS watcher.
    pub fn ingest_removed_dir_for_tests(&self, relative: impl Into<PathBuf>) {
        let _ = self.tx.send(LoopMessage::Event(WatchEventBatch::from_event(
            &EventKind::Remove(RemoveKind::Folder),
            vec![relative.into()],
        )));
    }

    /// Feed the ambiguous removal shape emitted by Windows
    /// `ReadDirectoryChangesW`, without requiring a native Windows runner.
    pub fn ingest_ambiguous_remove_for_tests(&self, relative: impl Into<PathBuf>) {
        let _ = self.tx.send(LoopMessage::Event(WatchEventBatch::from_event(
            &EventKind::Remove(RemoveKind::Any),
            vec![relative.into()],
        )));
    }

    #[cfg(test)]
    fn flush_for_tests(&self) {
        let (tx, rx) = mpsc::channel();
        let _ = self.tx.send(LoopMessage::Flush(tx));
        rx.recv_timeout(Duration::from_secs(1))
            .expect("event loop accepted deterministic flush");
    }

    pub fn pending_files(&self) -> Vec<PendingFile> {
        let (tx, rx) = mpsc::channel();
        let _ = self.tx.send(LoopMessage::Snapshot(tx));
        rx.recv_timeout(Duration::from_secs(1)).unwrap_or_default()
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        // Signal first (never join without cancelling: the event-loop thread may be
        // inside a bounded lease acquisition), then join.
        self.begin_shutdown();
        unregister_health(&self.health_key, &self.degraded);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ProjectWatcher {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

enum LoopMessage {
    Event(WatchEventBatch),
    WatchError(notify::Error),
    Snapshot(Sender<Vec<PendingFile>>),
    #[cfg(test)]
    Flush(Sender<()>),
    Stop,
}

/// One notify event, reduced to exactly what the debounce loop needs: the paths,
/// plus the backend's removal classification.
///
/// The distinction has to travel with the event because it cannot be recovered
/// later: a removed directory is already gone from disk, so `path.is_dir()` is
/// false and its extensionless name is indistinguishable from a deleted
/// extensionless file. Carrying the notify `EventKind` forward keeps the
/// escalation deterministic instead of guessing from a missing path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct WatchEventBatch {
    paths: Vec<PathBuf>,
    removal: RemovalHint,
    /// The backend may have dropped events: it flagged the event `Rescan`
    /// (inotify queue overflow, an FSEvents drop) or reported a change without
    /// naming any path. Only a full sync can find what was lost.
    rescan: bool,
    /// The file system mounted at the event's directory was unmounted:
    /// notify's inotify backend reports `IN_UNMOUNT` as `Remove(Other)`
    /// tagged `unmount`, its FSEvents backend reports an unmount as
    /// `Remove(Other)` tagged `mount`. The files it held went without an
    /// event each.
    unmount: bool,
    /// A file system was mounted at the event's directory: notify's FSEvents
    /// backend reports it as `Create(Other)` tagged `mount`. The files it
    /// brings come without an event each.
    mount: bool,
    /// The event may have changed its paths' mode or owner: notify's
    /// `Modify(Metadata)` of kind `Any`, `Permissions` or `Ownership`. For a
    /// directory it may let the index read the files in it, or stop it, and
    /// names none of them. inotify reports every attribute change as `Any`,
    /// a chmod, chown, utime or extended attribute write alike. The other
    /// kinds change no one's access, such as the extended attributes and the
    /// Finder information FSEvents reports apart.
    metadata: bool,
    /// The event only created its paths or changed them in place. A removal,
    /// a rename or a changed watched root may each take a link away or put
    /// another in its place, and an event of no known kind may be any of
    /// them: only a creation or a change in place can be a late or repeated
    /// report that changed none of the links.
    creates_or_modifies: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum RemovalHint {
    #[default]
    None,
    Directory,
    Ambiguous,
}

impl WatchEventBatch {
    fn paths(paths: Vec<PathBuf>) -> Self {
        Self {
            paths,
            removal: RemovalHint::None,
            rescan: false,
            unmount: false,
            mount: false,
            metadata: false,
            creates_or_modifies: false,
        }
    }

    fn from_event(kind: &EventKind, paths: Vec<PathBuf>) -> Self {
        let removal = match kind {
            EventKind::Remove(RemoveKind::Folder) => RemovalHint::Directory,
            EventKind::Remove(RemoveKind::Any) => RemovalHint::Ambiguous,
            _ => RemovalHint::None,
        };
        // Only a close after writing gets this far as an access.
        let creates_or_modifies = match kind {
            EventKind::Create(_) | EventKind::Access(_) => true,
            EventKind::Modify(modify) => !matches!(modify, ModifyKind::Name(_)),
            _ => false,
        };
        Self {
            paths,
            removal,
            rescan: false,
            unmount: false,
            mount: false,
            metadata: matches!(
                kind,
                EventKind::Modify(ModifyKind::Metadata(
                    MetadataKind::Any | MetadataKind::Permissions | MetadataKind::Ownership
                ))
            ),
            creates_or_modifies,
        }
    }

    /// The batch for one notify event that [`changes_content`] let through.
    fn from_notify(event: Event) -> Self {
        let rescan = event.need_rescan() || event.paths.is_empty();
        let unmount = matches!(event.kind, EventKind::Remove(RemoveKind::Other))
            && matches!(event.info(), Some("unmount" | "mount"));
        let mount = matches!(event.kind, EventKind::Create(CreateKind::Other))
            && event.info() == Some("mount");
        // FSEvents reports a watched root that changed as a removal or a
        // rename tagged `root changed`; the tag alone counts as well.
        let root_changed = event.info() == Some("root changed");
        let batch = Self::from_event(&event.kind, event.paths);
        Self {
            rescan,
            unmount,
            mount,
            creates_or_modifies: batch.creates_or_modifies && !root_changed,
            ..batch
        }
    }
}

/// Hand one notify callback result to the event loop: content changes as a
/// batch, errors as errors, and opens/reads not at all.
fn forward_notify(tx: &Sender<LoopMessage>, event: notify::Result<Event>) {
    match event {
        Ok(event) if !changes_content(&event.kind) => {}
        Ok(event) => {
            let _ = tx.send(LoopMessage::Event(WatchEventBatch::from_notify(event)));
        }
        Err(err) => {
            let _ = tx.send(LoopMessage::WatchError(err));
        }
    }
}

/// Whether an event can mean a file or directory changed. notify's default
/// event kinds still include opens, so its inotify backend reports every open
/// (`IN_OPEN`) as an access event, which notify 6 never did. An open changes
/// nothing, and the loop's own directory scans and the sync's own reads would
/// feed it back as pending changes forever. Only a close after writing is an
/// access worth a sync.
fn changes_content(kind: &EventKind) -> bool {
    match kind {
        EventKind::Access(access) => *access == AccessKind::Close(AccessMode::Write),
        _ => true,
    }
}

/// Drop from `known_dirs` each known directory that is gone above a pending
/// path that is gone, with its descendants, and say whether one of them is
/// watched, so that its removal owes the full sync. ReFS, a Dev Drive
/// included, reports a directory tree removed with `std::fs::remove_dir_all`
/// as the removals of its files alone, with no event for the directories
/// (run 46800335637). The check runs when the batch goes out rather than when
/// an event arrives: `remove_dir_all` removes the files before their
/// directories, so a directory may still be there when its first file's event
/// is read. Where the directories' removals are reported, they have already
/// left `known_dirs` and this finds nothing.
///
/// Every batch is checked, a burst past [`SCOPED_SYNC_MAX_PENDING`] too: it
/// runs the full sync anyway, but a directory left known would make a tree
/// that later arrives at its path look already watched. Each directory is
/// looked up once however many pending paths sit below it, so a burst costs
/// one look-up per directory, not per path.
fn vanished_known_dirs<'a>(
    root: &Path,
    pending: impl IntoIterator<Item = &'a String>,
    known_dirs: &mut BTreeSet<String>,
    policy: &WatchPolicy,
) -> bool {
    let mut present: HashMap<&'a str, bool> = HashMap::new();
    let mut owes_full_sync = false;
    for relative in pending {
        // The topmost known directory that is gone: walk up until an
        // ancestor exists. A path whose parent exists has none.
        let mut topmost = None;
        let mut current = relative.as_str();
        while let Some((parent, _)) = current.rsplit_once('/') {
            let exists = *present
                .entry(parent)
                .or_insert_with(|| fs::symlink_metadata(root.join(parent)).is_ok());
            if exists {
                break;
            }
            if known_dirs.contains(parent) {
                topmost = Some(parent);
            }
            current = parent;
        }
        let Some(removed) = topmost else {
            continue;
        };
        owes_full_sync |= policy.should_watch_dir(removed);
        let descendant_prefix = format!("{removed}/");
        known_dirs.retain(|known| known != removed && !known.starts_with(&descendant_prefix));
    }
    owes_full_sync
}

fn classify_removed_directory(
    hint: RemovalHint,
    relative: &str,
    known_dirs: &mut BTreeSet<String>,
) -> bool {
    let removed_dir = match hint {
        RemovalHint::Directory => true,
        RemovalHint::Ambiguous => known_dirs.contains(relative),
        RemovalHint::None => false,
    };
    if removed_dir {
        let descendant_prefix = format!("{relative}/");
        known_dirs.retain(|known| known != relative && !known.starts_with(&descendant_prefix));
    }
    removed_dir
}

#[derive(Debug, Clone)]
struct PendingInfo {
    first_seen_ms: u128,
    last_seen_ms: u128,
}

/// Whether a change at `relative`, a directory when `is_dir`, goes to the next
/// sync: a source file, or a path that may have been one. So does a Shopify
/// theme marker, which need not be source nor in scope, yet its coming or
/// going reclassifies the theme's JSON templates: the sync it is handed to
/// reads the theme (W4-LIQ-01). A control file or an input the index records
/// is no source either, yet resolution reads it (W5-06). The event path and
/// the walk of a directory that arrived ([`collect_arrived_tree`]) share this
/// gate, so the two never drift.
fn hands_to_sync(
    policy: &WatchPolicy,
    control_paths: &crate::control_inputs::RecordedInputs,
    relative: &str,
    is_dir: bool,
) -> bool {
    policy.should_handle_file(relative)
        || (policy.allows_file_path(relative) && maybe_deleted_source(relative))
        || policy.may_mark_a_theme(relative)
        || policy.is_project_control_file(relative)
        || control_paths.may_move(relative, is_dir)
}

/// Queue `relative` for the next sync, or note that it changed again, and
/// set `scheduled`: the batch recorded a change the index keeps, so the sync
/// waits for the burst to end (upstream's `handleChange`, which filters an
/// event before `scheduleSync` restarts the timer).
fn queue_path(
    pending: &mut BTreeMap<String, PendingInfo>,
    relative: String,
    now: u128,
    scheduled: &mut bool,
) {
    pending
        .entry(relative)
        .and_modify(|info| info.last_seen_ms = now)
        .or_insert(PendingInfo {
            first_seen_ms: now,
            last_seen_ms: now,
        });
    *scheduled = true;
}

/// Queue `relative` for the next sync, with every file link aliasing it: the
/// same content under another indexed path, so it is re-indexed too.
fn queue_with_aliases(
    pending: &mut BTreeMap<String, PendingInfo>,
    link_state: &LinkState,
    policy: &WatchPolicy,
    relative: String,
    now: u128,
    scheduled: &mut bool,
) {
    let aliases = link_state
        .aliases
        .get(&relative)
        .into_iter()
        .flatten()
        .filter(|alias| policy.should_handle_file(alias))
        .cloned()
        .collect::<Vec<_>>();
    for path in std::iter::once(relative).chain(aliases) {
        queue_path(pending, path, now, scheduled);
    }
}

struct EventLoopCtx {
    rx: mpsc::Receiver<LoopMessage>,
    project_root: PathBuf,
    index_paths: Arc<IndexPaths>,
    control_files: ControlFiles,
    runtime_scope: RuntimeWatchScope,
    sync_fn: SyncFn,
    full_sync_fn: FullSyncFn,
    on_sync_complete: Option<SyncCallback>,
    on_degraded: Option<NoticeCallback>,
    on_sync_error: Option<NoticeCallback>,
    writer_gate: Option<WriterGate>,
    degraded: Arc<DegradedState>,
    watcher: SharedWatcher,
    known_dirs: BTreeSet<String>,
    link_state: LinkState,
    /// [`LinkState::target_identities`] of `link_state` when its watches were
    /// added.
    link_targets: Option<Vec<Vec<u8>>>,
    supplemental: Vec<(String, PathBuf)>,
    supplemental_cap_warned: bool,
    /// What the link recheck last read of each link the watcher knows.
    recheck: LinkRecheck,
    /// A link changed while the watcher read the links at its start: the
    /// first recheck is due at once.
    recheck_at_once: bool,
    /// How often an idle watcher reads each link again; `None` turns the
    /// recheck off.
    link_recheck: Option<Duration>,
    lock_contention_budget: Duration,
    lock_recovery_interval: Duration,
    drift_sentinel: Option<Duration>,
    drift_check_fn: DriftCheckFn,
    /// The control inputs the index records (W5-06), refreshed by each sync.
    control_paths: crate::control_inputs::RecordedInputs,
    /// [`WatchOptions::quick_window`].
    quick_window: Option<Duration>,
    /// [`WatchOptions::watch_calls`].
    #[cfg(test)]
    watch_calls: Option<WatchCallFn>,
    /// [`WatchOptions::watch_fault`].
    #[cfg(test)]
    watch_fault: Option<WatchFaultFn>,
    /// [`WatchOptions::unwatch_fault`].
    #[cfg(test)]
    unwatch_fault: Option<WatchFaultFn>,
    /// [`WatchOptions::link_recheck_counts`].
    #[cfg(test)]
    link_recheck_counts: Option<Arc<LinkRecheckCounts>>,
}

fn event_loop(ctx: EventLoopCtx) {
    let EventLoopCtx {
        rx,
        project_root,
        index_paths,
        control_files,
        mut runtime_scope,
        sync_fn,
        full_sync_fn,
        on_sync_complete,
        on_degraded,
        on_sync_error,
        writer_gate,
        degraded,
        watcher,
        mut known_dirs,
        mut link_state,
        mut link_targets,
        mut supplemental,
        mut supplemental_cap_warned,
        mut recheck,
        recheck_at_once,
        link_recheck,
        lock_contention_budget,
        lock_recovery_interval,
        drift_sentinel,
        drift_check_fn,
        mut control_paths,
        quick_window,
        #[cfg(test)]
        watch_calls,
        #[cfg(test)]
        watch_fault,
        #[cfg(test)]
        unwatch_fault,
        #[cfg(test)]
        link_recheck_counts,
    } = ctx;
    let mut pending = BTreeMap::<String, PendingInfo>::new();
    let mut deadline = None::<Instant>;
    let mut consecutive_sync_errors = 0u32;
    // Set by a removed-directory event in the current burst. It DOMINATES the
    // per-path list (one full sync instead of N incremental ones) yet still
    // flushes exactly once, on the same debounce deadline.
    let mut full_sync_pending = false;
    // When an idle watcher next asks the drift sentinel whether the disk holds
    // changes its events never reported. Only consulted while nothing is
    // pending; every sync pushes it a whole interval out.
    let mut sentinel_due = drift_sentinel.map(|every| Instant::now() + every);
    let mut drift_error_reported = false;
    // When an idle watcher next reads each link it knows again. Only
    // consulted while nothing is pending, and only while it knows a link.
    let mut recheck_due = link_recheck_due(None, link_recheck, &recheck, recheck_at_once);
    let reader = LinkReader {
        project_root: &project_root,
        #[cfg(test)]
        counts: link_recheck_counts.as_deref(),
    };
    loop {
        let wake = deadline.or(match (sentinel_due, recheck_due) {
            (Some(sentinel), Some(recheck)) => Some(sentinel.min(recheck)),
            (sentinel, recheck) => sentinel.or(recheck),
        });
        let message = match wake {
            Some(when) => match rx.recv_timeout(when.saturating_duration_since(Instant::now())) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match rx.recv() {
                Ok(message) => Some(message),
                Err(_) => break,
            },
        };

        match message {
            Some(LoopMessage::Event(batch)) => {
                let WatchEventBatch {
                    paths,
                    removal,
                    rescan,
                    unmount,
                    mount,
                    metadata,
                    creates_or_modifies,
                } = batch;
                let mut control_changes = ControlChanges::default();
                let mut normalized = Vec::new();
                // Set when this batch queued a change the index keeps: only
                // such a batch restarts the wait before the sync. An event the
                // index keeps nothing of, a log written at the root or the
                // index's own files, leaves the sync when it was due.
                let mut scheduled = false;
                // Set when this batch may change which links the index follows.
                let mut link_topology_changed = false;
                // Set when the links must be watched again and fully synced
                // whatever reading them again finds.
                let mut relink_owed = false;
                // The paths that may have changed the links: they join the
                // pending ones only when the links did change.
                let mut topology_paths = Vec::new();
                // Set when the file system mounted at the project root itself
                // was unmounted: the root has no relative path of its own.
                let mut root_unmounted = false;
                for path in paths {
                    let path = logical_event_path(&path, &project_root, &supplemental);
                    if let Some(relative) = runtime_scope.policy.normalize_relative(&path) {
                        let is_control = control_files.classify(&relative, &mut control_changes);
                        normalized.push((path, relative, is_control));
                    } else if path == project_root {
                        root_unmounted |= unmount;
                    } else if path.starts_with(&project_root) {
                        tracing::debug!(
                            path = ?path,
                            "watcher skipped a path whose name the index cannot store exactly"
                        );
                    }
                }

                // Project control files are recognized BEFORE ordinary
                // include/exclude filtering. A successful reload swaps the
                // complete runtime scope at once, reconciles the OS watch set,
                // and makes one full scan dominate every queued path delta.
                if control_changes.any() {
                    let (next, applied, reload_error) = reload_runtime_scope(
                        &project_root,
                        &index_paths,
                        &runtime_scope,
                        control_changes,
                    );
                    if let Some(reason) = reload_error
                        && let Some(callback) = &on_sync_error
                    {
                        callback(reason);
                    }
                    if applied {
                        if !reconcile_watch_dirs(
                            &watcher,
                            &project_root,
                            &next.policy,
                            &mut known_dirs,
                            &degraded,
                            &on_degraded,
                            &on_sync_error,
                        ) {
                            break;
                        }
                        runtime_scope = next;
                        full_sync_pending = true;
                        // The reconcile above dropped every link-reached watch;
                        // re-read the links under the new scope and watch them
                        // again, changed or not.
                        link_topology_changed = true;
                        relink_owed = true;
                        let now = epoch_millis();
                        for (_, relative, is_control) in &normalized {
                            if *is_control {
                                queue_path(&mut pending, relative.clone(), now, &mut scheduled);
                            }
                        }
                    }
                }

                // A `.git` below the root that came, went or changed as a
                // file may make the directory holding it a linked worktree,
                // pruned whole, or no longer one (upstream #848, #945), though
                // none of its files changed: the `.git` goes to the sync,
                // which reclassifies the directory's files. A `.git`
                // directory created or changed in place, an embedded clone at
                // work, moves nothing.
                let git_pointers = normalized
                    .iter()
                    .filter(|(path, _, is_control)| {
                        !is_control && !(creates_or_modifies && path.is_dir())
                    })
                    .filter_map(|(_, relative, _)| {
                        let dir = runtime_scope.policy.git_pointer_dir(relative)?;
                        Some((relative.clone(), dir))
                    })
                    .collect::<BTreeMap<_, _>>();
                // A `project.godot` that came or went moves the `addons/`
                // beside it in or out of scope (OD-B17), and such a `.git` its
                // directory: the folder is met as if it had an event of its
                // own, so a folder back in scope is watched again, and walked
                // when the watcher does not know it; the sync handed the
                // `project.godot` or the `.git` reclassifies its files. Met
                // with none of the batch's removal hint, mount, unmount or
                // metadata change: the folder is there or not whatever
                // removed the file, and what came to the file came to it
                // alone.
                let moved_folders = normalized
                    .iter()
                    .filter(|(_, _, is_control)| !is_control)
                    .filter_map(|(_, relative, _)| {
                        runtime_scope.policy.godot_addons_beside(relative)
                    })
                    .chain(git_pointers.values().cloned())
                    .filter(|folder| normalized.iter().all(|(_, relative, _)| relative != folder))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .map(|folder| (project_root.join(&folder), folder, false, true))
                    .collect::<Vec<_>>();
                for (path, relative, is_control, moved_folder) in normalized
                    .into_iter()
                    .map(|(path, relative, is_control)| (path, relative, is_control, false))
                    .chain(moved_folders)
                {
                    if is_control || !runtime_scope.enabled {
                        continue;
                    }

                    // A removed DIRECTORY bypasses extension filtering: it has
                    // no source extension, so the file gate below would drop it
                    // and every tracked descendant would linger in the index
                    // forever. The watch policy still applies (an ignored dir is
                    // still ignored), and the removal escalates the burst to one
                    // full sync — the only pass that can find those descendants.
                    if link_state.is_topology_event(&path, &relative) {
                        link_topology_changed = true;
                        topology_paths.push(relative.clone());
                    }
                    // An unmount takes away every file the file system mounted
                    // at a watched directory held, without an event for each,
                    // and leaves the directory beneath in its place: as when a
                    // backend drops events, only a full scan finds the change.
                    // The directory stays known, so below it is watched again
                    // when still there, and is a removed directory when gone.
                    if unmount && !moved_folder && known_dirs.contains(&relative) {
                        full_sync_pending = true;
                        begin_lost_event_recovery(
                            &degraded,
                            &mut deadline,
                            runtime_scope.debounce,
                            &format!(
                                "the file system mounted at {} was unmounted",
                                escape_name(&relative)
                            ),
                        );
                    }
                    // A file system mounted at a watched directory brings the
                    // files it holds without an event each, and covers what
                    // was there: only a full scan finds either change.
                    if mount && !moved_folder && known_dirs.contains(&relative) {
                        full_sync_pending = true;
                        begin_lost_event_recovery(
                            &degraded,
                            &mut deadline,
                            runtime_scope.debounce,
                            &format!("a file system was mounted at {}", escape_name(&relative)),
                        );
                    }
                    let removal = if moved_folder {
                        RemovalHint::None
                    } else {
                        effective_removal(removal, &relative, &known_dirs, path.is_dir())
                    };
                    if classify_removed_directory(removal, &relative, &mut known_dirs) {
                        if runtime_scope.policy.should_watch_dir(&relative) {
                            full_sync_pending = true;
                            queue_path(&mut pending, relative, epoch_millis(), &mut scheduled);
                        } else if runtime_scope.policy.watches_for_theme_markers(&relative) {
                            // An ignored `config/` or `layout/` removed or moved
                            // away takes its theme marker with it, though no
                            // event may name the marker (W4-LIQ-01).
                            let now = epoch_millis();
                            for marker in
                                codegraph_extract::embedded::shopify::shopify_markers_in_folder(
                                    &relative,
                                )
                            {
                                queue_path(&mut pending, marker, now, &mut scheduled);
                            }
                        }
                        continue;
                    }
                    // A watched directory whose mode or owner may have
                    // changed may let the index read the files in it, or stop
                    // it, and inotify and FSEvents name the directory alone: as
                    // for a removed directory, only the full scan finds what
                    // changed. No event was lost, so this is no recovery.
                    if metadata
                        && !moved_folder
                        && known_dirs.contains(&relative)
                        && runtime_scope.policy.should_watch_dir(&relative)
                    {
                        full_sync_pending = true;
                        queue_path(
                            &mut pending,
                            relative.clone(),
                            epoch_millis(),
                            &mut scheduled,
                        );
                    }
                    // A new ignored `config/` or `layout/` is watched for a theme
                    // marker alone; a marker written before the watch counts as
                    // seen (W4-LIQ-01).
                    if path.is_dir()
                        && !runtime_scope.policy.should_watch_dir(&relative)
                        && runtime_scope.policy.watches_for_theme_markers(&relative)
                        && !fs::symlink_metadata(&path)
                            .is_ok_and(|meta| meta.file_type().is_symlink())
                    {
                        register_dir_alone(&watcher, &path);
                        known_dirs.insert(relative.clone());
                        let now = epoch_millis();
                        for entry in fs::read_dir(&path).into_iter().flatten().flatten() {
                            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                                continue;
                            };
                            let marker = format!("{relative}/{name}");
                            if runtime_scope.policy.may_mark_a_theme(&marker) {
                                queue_path(&mut pending, marker, now, &mut scheduled);
                            }
                        }
                    }
                    // A new nested linked worktree is watched for its `.git`
                    // alone, whose going brings the worktree back into scope.
                    if path.is_dir()
                        && !runtime_scope.policy.should_watch_dir(&relative)
                        && runtime_scope.policy.watches_for_git_pointer(&relative)
                        && !known_dirs.contains(&relative)
                        && !fs::symlink_metadata(&path)
                            .is_ok_and(|meta| meta.file_type().is_symlink())
                    {
                        register_dir_alone(&watcher, &path);
                        known_dirs.insert(relative.clone());
                    }
                    if path.is_dir() && runtime_scope.policy.should_watch_dir(&relative) {
                        // A new link is the scan's to follow (above); a new real
                        // directory holding a link is a topology change too.
                        let is_link = fs::symlink_metadata(&path)
                            .is_ok_and(|meta| meta.file_type().is_symlink());
                        if !is_link {
                            // A directory the watcher does not know arrived
                            // whole: created, moved or copied in. It holds no
                            // watch yet (Linux watches are per-dir NonRecursive,
                            // see `collect_watch_dirs`), and no backend reports
                            // the files already in it, so the walk watches each
                            // of its directories and then hands the files there
                            // to the sync, as their own events would. An event
                            // naming a known directory registers its watches
                            // again and hands on nothing of its own.
                            let register = |dir: &Path| register_dir_alone(&watcher, dir);
                            let gate = |file: &str| {
                                hands_to_sync(&runtime_scope.policy, &control_paths, file, false)
                            };
                            let mut walks = Vec::new();
                            if known_dirs.contains(&relative) {
                                register_new_dirs(&watcher, &runtime_scope.policy, &path);
                                let (dirs, links) =
                                    collect_watch_tree(&path, &runtime_scope.policy);
                                // A directory this walk finds that the watcher
                                // does not know arrived before its own event was
                                // handled (Windows reports a directory whose
                                // entries changed as modified, and nothing orders
                                // that after the new directory's own event): it
                                // is walked as an arrival all the same.
                                for (arrived, dir) in
                                    arrival_roots(&dirs, &known_dirs, &runtime_scope.policy)
                                {
                                    let walk = collect_arrived_tree(
                                        &dir,
                                        &runtime_scope.policy,
                                        register,
                                        gate,
                                        SCOPED_SYNC_MAX_PENDING,
                                    );
                                    walks.push((arrived, walk));
                                }
                                // A link below a known directory may be new, or
                                // reach another target; reading the links again
                                // says whether it changed them.
                                if !links.is_empty() {
                                    link_topology_changed = true;
                                    topology_paths.push(relative.clone());
                                }
                                walks.push((
                                    relative.clone(),
                                    TreeWalk {
                                        dirs,
                                        ..TreeWalk::default()
                                    },
                                ));
                            } else {
                                let walk = collect_arrived_tree(
                                    &path,
                                    &runtime_scope.policy,
                                    register,
                                    gate,
                                    SCOPED_SYNC_MAX_PENDING,
                                );
                                walks.push((relative.clone(), walk));
                            }
                            for (arrived, walk) in walks {
                                known_dirs.extend(walk.dirs.iter().filter_map(|dir| {
                                    runtime_scope.policy.normalize_relative(dir)
                                }));
                                if walk.saw_link {
                                    // A directory that arrived holding a link
                                    // hands on none of its files: the full sync
                                    // that follows the links finds them, so it
                                    // is owed whatever the links read. The
                                    // directory may add no pending file, yet that
                                    // full sync must still run on the deadline.
                                    link_topology_changed = true;
                                    relink_owed = true;
                                    queue_path(
                                        &mut pending,
                                        relative.clone(),
                                        epoch_millis(),
                                        &mut scheduled,
                                    );
                                } else if walk.overflowed {
                                    // Too many to hand on path by path: one full
                                    // reconcile instead, reported as RECOVERING
                                    // like a burst past the ceiling until it
                                    // commits.
                                    full_sync_pending = true;
                                    begin_lost_event_recovery(
                                        &degraded,
                                        &mut deadline,
                                        runtime_scope.debounce,
                                        &format!(
                                            "a directory arrived with more than \
                                             {SCOPED_SYNC_MAX_PENDING} files: {arrived}"
                                        ),
                                    );
                                } else {
                                    let now = epoch_millis();
                                    for file in walk.files {
                                        queue_with_aliases(
                                            &mut pending,
                                            &link_state,
                                            &runtime_scope.policy,
                                            file,
                                            now,
                                            &mut scheduled,
                                        );
                                    }
                                }
                            }
                        }
                    }
                    if hands_to_sync(
                        &runtime_scope.policy,
                        &control_paths,
                        &relative,
                        path.is_dir(),
                    ) || git_pointers.contains_key(&relative)
                    {
                        queue_with_aliases(
                            &mut pending,
                            &link_state,
                            &runtime_scope.policy,
                            relative,
                            epoch_millis(),
                            &mut scheduled,
                        );
                    }
                }
                // An unmount at the project root takes every file away without
                // an event each, as one at a watched directory does, and the
                // kernel ends the root's watches with it: one full scan finds
                // the change, and per-directory backends watch the root's
                // directories again (a no-op where the root watch is
                // recursive).
                if root_unmounted && runtime_scope.enabled {
                    full_sync_pending = true;
                    begin_lost_event_recovery(
                        &degraded,
                        &mut deadline,
                        runtime_scope.debounce,
                        "the file system mounted at the project root was unmounted",
                    );
                    register_new_dirs(&watcher, &runtime_scope.policy, &project_root);
                }
                if link_topology_changed && runtime_scope.enabled {
                    // Re-read the links from the scan. When the report was a
                    // creation or a change in place, and the links and the
                    // directories they lead to are as they were, it changed
                    // nothing: notify 9's FSEvents backend reports a link's
                    // target directory being created at the link's path, and
                    // replays its stream from the event its first watch began
                    // at, so a link made just before the watcher started can be
                    // reported after it. Then the links keep their watches and
                    // the batch's other paths sync as usual. A scope reload, or
                    // a directory arriving with a link in it, owes the relink
                    // and the full sync whatever the links read.
                    let LoadedLinks {
                        links: next_links,
                        recheck: next_recheck,
                        unsettled,
                    } = reload_links(
                        &reader,
                        &index_paths,
                        &runtime_scope.policy,
                        link_recheck.is_some().then_some(&recheck),
                    );
                    let next_targets = next_links.target_identities();
                    let unchanged = !relink_owed
                        && creates_or_modifies
                        && next_links == link_state
                        && next_targets.is_some()
                        && next_targets == link_targets;
                    if unchanged {
                        // The links read as they were, but a followed file
                        // link may lead to another file since the recheck
                        // last read it (`retargeted_file_links`): the reads
                        // below become what the next recheck compares with,
                        // so this reload runs the full reconcile the recheck
                        // would have run for it.
                        let queued = epoch_millis();
                        for relative in retargeted_file_links(&recheck, &next_recheck, &link_state)
                        {
                            if hands_to_sync(
                                &runtime_scope.policy,
                                &control_paths,
                                &relative,
                                false,
                            ) {
                                full_sync_pending = true;
                                queue_with_aliases(
                                    &mut pending,
                                    &link_state,
                                    &runtime_scope.policy,
                                    relative,
                                    queued,
                                    &mut scheduled,
                                );
                            }
                        }
                    }
                    // The recheck reads the links as they are now, followed
                    // or not, whatever the watches need.
                    recheck = next_recheck;
                    recheck_due = link_recheck_due(recheck_due, link_recheck, &recheck, unsettled);
                    #[cfg(test)]
                    if let Some(counts) = &link_recheck_counts {
                        counts.armed.store(recheck_due.is_some(), Ordering::SeqCst);
                    }
                    if !unchanged {
                        // Re-register every link-reached watch, and let one
                        // full sync apply the links.
                        if !adopt_links(
                            &watcher,
                            &project_root,
                            (&mut link_state, &mut link_targets, &mut supplemental),
                            (next_links, next_targets),
                            &mut known_dirs,
                            &mut supplemental_cap_warned,
                            (&degraded, &on_degraded, &on_sync_error),
                            #[cfg(test)]
                            watch_calls.as_ref(),
                            #[cfg(test)]
                            (watch_fault.as_ref(), unwatch_fault.as_ref()),
                        ) {
                            break;
                        }
                        full_sync_pending = true;
                        let now = epoch_millis();
                        for relative in topology_paths {
                            queue_path(&mut pending, relative, now, &mut scheduled);
                        }
                    }
                }
                // The backend may have dropped events (upstream #2025's
                // `filename == null`, an inotify overflow, an FSEvents drop, a
                // Windows buffer overflow or unreadable notification): only a
                // full scan finds what they would have reported.
                if rescan && runtime_scope.enabled {
                    full_sync_pending = true;
                    begin_lost_event_recovery(
                        &degraded,
                        &mut deadline,
                        runtime_scope.debounce,
                        "the OS watcher reported dropped events or a change without a path",
                    );
                }
                // While lock contention paused auto-sync, the recovery retry keeps
                // its own cadence; a burst of edits must not poll the other writer.
                if scheduled && !pending.is_empty() && !degraded.is_recovering() {
                    // Resetting the timer on every event that queued a change ports
                    // the upstream exactly-once burst semantics (`upstream
                    // sync/watcher.ts:529-540`, where `handleChange` filters an event
                    // before `scheduleSync`); a save of one or two files waits only
                    // the quick window (#1397). Every change the batch made is queued
                    // through `queue_path`, so a full sync or relink it now owes, or a
                    // control file it reloaded, restarts the wait too.
                    deadline = Some(
                        Instant::now()
                            + quiet_window(
                                pending.len(),
                                full_sync_pending,
                                runtime_scope.debounce,
                                quick_window,
                            ),
                    );
                }
            }
            Some(LoopMessage::WatchError(err)) => {
                match handle_watch_error(&err, &degraded, &on_degraded, &on_sync_error) {
                    WatchErrorClass::Degrade => break,
                    WatchErrorClass::Warn | WatchErrorClass::Other => {}
                }
            }
            Some(LoopMessage::Snapshot(reply)) => {
                let _ = reply.send(snapshot(&pending));
            }
            #[cfg(test)]
            Some(LoopMessage::Flush(reply)) => {
                if !pending.is_empty() || full_sync_pending {
                    deadline = Some(Instant::now());
                }
                let _ = reply.send(());
            }
            Some(LoopMessage::Stop) => break,
            None if deadline.is_none() => {
                // An idle tick: the link recheck's, the drift sentinel's, or
                // both. A recovery already owes a full reconcile, and a
                // disabled scope syncs nothing.
                let now = Instant::now();
                if recheck_due.is_some_and(|due| due <= now) {
                    recheck_due = link_recheck.map(|every| now + every);
                    let mut at_once = false;
                    if !degraded.is_recovering() && runtime_scope.enabled {
                        #[cfg(test)]
                        if let Some(counts) = &link_recheck_counts {
                            counts.rounds.fetch_add(1, Ordering::SeqCst);
                        }
                        // A link that reads differently may have changed
                        // which links the index follows, though no watched
                        // directory changed: read the links from the scan
                        // again and, when they or the directories they lead
                        // to differ, watch them again and run the full sync
                        // that applies them, as a link topology change does.
                        // Links that read as before change nothing. Each
                        // costs about a dozen system calls, more the deeper
                        // its path: resolving it reads each directory on the
                        // way as a possible link. One the scan prunes for
                        // what it leads to is not resolved and costs a few.
                        if let Some(changed) = recheck.changed(&reader) {
                            #[cfg(test)]
                            if let Some(counts) = &link_recheck_counts {
                                counts.changes.fetch_add(1, Ordering::SeqCst);
                            }
                            let LoadedLinks {
                                links: next_links,
                                recheck: next_recheck,
                                unsettled,
                            } = reload_links(
                                &reader,
                                &index_paths,
                                &runtime_scope.policy,
                                Some(&recheck),
                            );
                            let next_targets = next_links.target_identities();
                            let unchanged = next_links == link_state
                                && next_targets.is_some()
                                && next_targets == link_targets;
                            if unchanged {
                                // The links are as they were, but a followed
                                // file link may lead to another file now
                                // (`retargeted_file_links`). As for a link
                                // retargeted in a watched directory, that runs
                                // one full reconcile, the sync that also
                                // records the file the link now leads to; no
                                // watch changes.
                                let mut scheduled = false;
                                let queued = epoch_millis();
                                for relative in
                                    retargeted_file_links(&recheck, &next_recheck, &link_state)
                                {
                                    if hands_to_sync(
                                        &runtime_scope.policy,
                                        &control_paths,
                                        &relative,
                                        false,
                                    ) {
                                        full_sync_pending = true;
                                        queue_with_aliases(
                                            &mut pending,
                                            &link_state,
                                            &runtime_scope.policy,
                                            relative,
                                            queued,
                                            &mut scheduled,
                                        );
                                    }
                                }
                                if scheduled {
                                    deadline = Some(
                                        Instant::now()
                                            + quiet_window(
                                                pending.len(),
                                                full_sync_pending,
                                                runtime_scope.debounce,
                                                quick_window,
                                            ),
                                    );
                                }
                            } else {
                                if !adopt_links(
                                    &watcher,
                                    &project_root,
                                    (&mut link_state, &mut link_targets, &mut supplemental),
                                    (next_links, next_targets),
                                    &mut known_dirs,
                                    &mut supplemental_cap_warned,
                                    (&degraded, &on_degraded, &on_sync_error),
                                    #[cfg(test)]
                                    watch_calls.as_ref(),
                                    #[cfg(test)]
                                    (watch_fault.as_ref(), unwatch_fault.as_ref()),
                                ) {
                                    break;
                                }
                                full_sync_pending = true;
                                let mut scheduled = false;
                                let queued = epoch_millis();
                                for relative in changed {
                                    queue_path(&mut pending, relative, queued, &mut scheduled);
                                }
                                deadline = Some(
                                    Instant::now()
                                        + quiet_window(
                                            pending.len(),
                                            full_sync_pending,
                                            runtime_scope.debounce,
                                            quick_window,
                                        ),
                                );
                            }
                            recheck = next_recheck;
                            at_once = unsettled;
                        }
                    }
                    recheck_due = link_recheck_due(recheck_due, link_recheck, &recheck, at_once);
                    #[cfg(test)]
                    if let Some(counts) = &link_recheck_counts {
                        counts.armed.store(recheck_due.is_some(), Ordering::SeqCst);
                    }
                }
                if !sentinel_due.is_some_and(|due| due <= now) {
                    continue;
                }
                // The drift sentinel's idle tick.
                sentinel_due = drift_sentinel.map(|every| Instant::now() + every);
                if degraded.is_recovering() || !runtime_scope.enabled {
                    continue;
                }
                match drift_check_fn() {
                    Ok(Some(detail)) => {
                        // A backend that lost events may also have dropped its
                        // watches: notify's Windows backend reports a failed read
                        // and then stops that watch, a followed link's as the
                        // root's, and the loop only logs the error. The sentinel
                        // stays the backstop: register the root and each link
                        // again.
                        rewatch_after_drift(
                            &watcher,
                            &project_root,
                            &supplemental,
                            &on_sync_error,
                            #[cfg(test)]
                            watch_calls.as_ref(),
                        );
                        full_sync_pending = true;
                        begin_lost_event_recovery(
                            &degraded,
                            &mut deadline,
                            Duration::ZERO,
                            &format!("the drift sentinel found {detail}"),
                        );
                    }
                    Ok(None) => {}
                    Err(err) => {
                        if !drift_error_reported && let Some(callback) = &on_sync_error {
                            callback(format!("watch drift check failed: {err:#}"));
                        }
                        drift_error_reported = true;
                    }
                }
            }
            None => {
                // A process that lost the project's writer slot writes no more:
                // stop watching for good.
                if let Some(gate) = &writer_gate
                    && !gate()
                {
                    tracing::info!("watcher stopping: this process no longer owns the writer slot");
                    if let Ok(mut guard) = watcher.lock() {
                        let _ = guard.take();
                    }
                    break;
                }
                // A removal whose known directory is gone stands for that
                // directory's removal, reported or not (see
                // `vanished_known_dirs`).
                if vanished_known_dirs(
                    &project_root,
                    pending.keys(),
                    &mut known_dirs,
                    &runtime_scope.policy,
                ) && !full_sync_pending
                {
                    full_sync_pending = true;
                    // A batch that owes the full sync waits the whole debounce
                    // (`quiet_window`). One found to owe it only now may have
                    // waited the quick window: wait out the rest first.
                    let waited =
                        quiet_window(pending.len(), false, runtime_scope.debounce, quick_window);
                    let owed =
                        quiet_window(pending.len(), true, runtime_scope.debounce, quick_window);
                    if waited < owed {
                        deadline = Some(Instant::now() + (owed - waited));
                        continue;
                    }
                }
                // Taken for the attempt; a failed or paused sync puts it back.
                let mut batch = Some(std::mem::take(&mut pending));
                let paths = batch
                    .as_ref()
                    .map(|batch| batch.keys().cloned().collect::<Vec<_>>())
                    .unwrap_or_default();
                deadline = None;
                sentinel_due = drift_sentinel.map(|every| Instant::now() + every);
                // A burst past the ceiling is diffed whole: cheaper than path by
                // path, and it also repairs whatever its events failed to report,
                // so it reports RECOVERING like any other possible event loss
                // until that full sync commits.
                let burst = paths.len() > SCOPED_SYNC_MAX_PENDING;
                if burst && !degraded.is_recovering() {
                    degraded.mark_recovering(format!(
                        "events may have been lost: {} paths changed at once",
                        paths.len()
                    ));
                }
                let full_sync = std::mem::take(&mut full_sync_pending) || burst;
                let attempt = if full_sync {
                    run_full_sync_with_backoff(&full_sync_fn, lock_contention_budget)
                } else {
                    run_sync_with_backoff(&sync_fn, paths.clone(), lock_contention_budget)
                };
                let decision = classify_persistent_failure(&attempt, &mut consecutive_sync_errors);
                match attempt {
                    SyncAttempt::Done(outcome) => {
                        // A committed full reconcile is what ends a recovery: the
                        // edits missed while another writer held the index are in.
                        if full_sync {
                            degraded.recover();
                        }
                        if let Some(paths) = &outcome.control_paths {
                            control_paths.clone_from(paths);
                        }
                        if let Some(notice) = outcome.unstorable_notice() {
                            tracing::debug!("watcher sync {notice}");
                        }
                        // Preserve the event batch independently of actual DB
                        // mutations. Startup catch-up can win the writer lease and
                        // index the same file first; the watcher still handled this
                        // event and its callback must be able to report that fact.
                        let outcome = with_trigger_paths(*outcome, paths);
                        if let Some(callback) = &on_sync_complete {
                            callback(outcome);
                        }
                    }
                    SyncAttempt::Error(reason) => {
                        if let Some(cb) = &on_sync_error {
                            cb(reason);
                        }
                        // The failed batch is still unindexed: keep its paths
                        // and any full reconcile it owed (a directory removal
                        // adds no pending file), and retry after a backoff
                        // rather than drop them (upstream #1964).
                        pending = batch.take().unwrap_or_default();
                        full_sync_pending |= full_sync;
                        deadline = Some(
                            Instant::now()
                                + sync_retry_delay(runtime_scope.debounce, consecutive_sync_errors),
                        );
                    }
                    SyncAttempt::Degraded(_) => {}
                }
                if let PersistentFailure::Degrade(reason) = decision {
                    // Another writer held the index past the contention budget.
                    // Keep watching and collecting changes, report RECOVERING, and
                    // retry a FULL reconcile on a slow cadence until one commits
                    // (upstream #1959).
                    if !degraded.is_recovering()
                        && let Some(cb) = &on_sync_error
                    {
                        cb(format!(
                            "auto-sync paused: {reason}; retrying a full reconcile every {}s",
                            lock_recovery_interval.as_secs()
                        ));
                    }
                    degraded.mark_recovering(reason);
                    pending = batch.take().unwrap_or_default();
                    full_sync_pending = true;
                    deadline = Some(Instant::now() + lock_recovery_interval);
                    continue;
                }
                if let PersistentFailure::Disable(reason) = decision {
                    // A recovery that keeps failing is a stop like any other.
                    if !degraded.is_degraded() || degraded.is_recovering() {
                        degraded.mark(reason.clone());
                        if let Some(cb) = &on_degraded {
                            cb(reason);
                        }
                    }
                    break;
                }
            }
        }
    }
}

fn with_trigger_paths(mut outcome: SyncOutcome, trigger_paths: Vec<String>) -> SyncOutcome {
    outcome.trigger_paths = trigger_paths;
    outcome
}

/// Events may have been lost: report RECOVERING, naming `cause`, until the full
/// sync the caller owes commits, and schedule that sync `delay` from now. A
/// recovery already under way (lock contention) owes the same full reconcile,
/// so it keeps its own reason and retry cadence.
fn begin_lost_event_recovery(
    degraded: &DegradedState,
    deadline: &mut Option<Instant>,
    delay: Duration,
    cause: &str,
) {
    if degraded.is_recovering() {
        return;
    }
    degraded.mark_recovering(format!("events may have been lost: {cause}"));
    *deadline = Some(Instant::now() + delay);
}

/// Register the recursive root watch again, and each followed link's
/// supplemental watch. Only single-root backends need it: when a read of
/// directory changes fails, notify's Windows backend reports the error and then
/// ends that watch, whichever it was, and the loop only logs the error. The
/// sentinel's own cadence bounds how often this runs; re-watching on the error
/// itself would loop while the read keeps failing.
fn rewatch_after_drift(
    watcher: &SharedWatcher,
    project_root: &Path,
    supplemental: &[(String, PathBuf)],
    on_sync_error: &Option<NoticeCallback>,
    #[cfg(test)] watch_calls: Option<&WatchCallFn>,
) {
    if watch_registration(platform_watch_backend()) != WatchRegistration::SingleRootRecursive {
        return;
    }
    let paths = std::iter::once(project_root.to_path_buf())
        .chain(supplemental.iter().map(|(dir, _)| project_root.join(dir)))
        .collect::<Vec<_>>();
    #[cfg(test)]
    if let Some(told) = watch_calls {
        for path in &paths {
            told(WatchCall::Unwatch, path);
            told(WatchCall::Watch, path);
        }
    }
    let Ok(mut guard) = watcher.lock() else {
        return;
    };
    let Some(watcher) = guard.as_mut() else {
        return;
    };
    for path in &paths {
        let _ = watcher.unwatch(path);
        if let Err(err) = watcher.watch(path, RecursiveMode::Recursive)
            && let Some(callback) = on_sync_error
        {
            callback(format!(
                "re-watching {} after drift failed: {err}",
                path.display()
            ));
        }
    }
}

/// The drift sentinel's default check: the same delta `codegraph status`
/// reports (git's fast path when it can vouch for the tree, the full inventory
/// otherwise). A writer holding the index is already syncing it, and an index
/// that is not current is the catch-up's to rebuild, so both skip the round.
fn index_drift(
    project_root: &Path,
    index_paths: &IndexPaths,
    cancel: &SyncCancellation,
) -> Result<Option<String>> {
    let deadline = Instant::now() + DRIFT_READ_BUDGET;
    let Ok(store) =
        codegraph_store::Store::open_for_read(index_paths, deadline, || cancel.is_cancelled())
    else {
        return Ok(None);
    };
    let pending = crate::sync::pending_project_changes(project_root, &store)?;
    Ok((!pending.is_empty()).then(|| {
        format!(
            "{} added, {} modified and {} removed path(s) the watcher never reported",
            pending.added.len(),
            pending.modified.len(),
            pending.removed.len()
        )
    }))
}

/// Apply the EMFILE/ENFILE → degrade-once, ENOSPC → warn classification to a
/// backend watch error. Returns the class so the event loop can stop the watch
/// on `Degrade`. `on_degraded` fires at most once across the watcher's life.
fn handle_watch_error(
    err: &notify::Error,
    degraded: &Arc<DegradedState>,
    on_degraded: &Option<NoticeCallback>,
    on_sync_error: &Option<NoticeCallback>,
) -> WatchErrorClass {
    let class = classify_notify_error(err);
    match class {
        WatchErrorClass::Degrade => {
            if !degraded.is_degraded() {
                let reason = format!("file watcher backend error: {err}");
                degraded.mark(reason.clone());
                if let Some(cb) = on_degraded {
                    cb(reason);
                }
            }
        }
        WatchErrorClass::Warn | WatchErrorClass::Other => {
            if let Some(cb) = on_sync_error {
                cb(format!("file watcher warning: {err}"));
            }
        }
    }
    class
}

enum SyncAttempt {
    Done(Box<SyncOutcome>),
    Degraded(String),
    Error(String),
}

/// What the event loop should do with a completed [`SyncAttempt`], after the
/// consecutive-error counter has been folded in (upstream #1127).
#[derive(Debug)]
enum PersistentFailure {
    /// Keep running: report the outcome via the usual callbacks, if any.
    Surface,
    /// Lock-contention degrade — pass the reason straight through unchanged.
    Degrade(String),
    /// Auto-sync has failed persistently; degrade with this actionable message.
    Disable(String),
}

/// Fold a [`SyncAttempt`] into the consecutive-error counter and decide the
/// event loop's next move (upstream #1127). A `Done` resets the counter; an
/// `Error` increments it and, once [`MAX_CONSECUTIVE_SYNC_ERRORS`] in a row is
/// reached, escalates to [`PersistentFailure::Disable`] with a message that
/// names the underlying error and points at `codegraph sync`. Contention
/// (`Degraded`) is passed through untouched and never counts as a failure.
fn classify_persistent_failure(
    attempt: &SyncAttempt,
    consecutive_errors: &mut u32,
) -> PersistentFailure {
    match attempt {
        SyncAttempt::Done(_) => {
            *consecutive_errors = 0;
            PersistentFailure::Surface
        }
        SyncAttempt::Degraded(reason) => PersistentFailure::Degrade(reason.clone()),
        SyncAttempt::Error(reason) => {
            *consecutive_errors += 1;
            if *consecutive_errors >= MAX_CONSECUTIVE_SYNC_ERRORS {
                PersistentFailure::Disable(format!(
                    "auto-sync disabled after {MAX_CONSECUTIVE_SYNC_ERRORS} consecutive failures \
                     ({reason}); run `codegraph sync` to reindex once the cause is fixed"
                ))
            } else {
                PersistentFailure::Surface
            }
        }
    }
}

/// Run `sync_fn`, retrying on write-lock contention with bounded exponential
/// backoff capped at [`MAX_BACKOFF`]. Once the cumulative sleep budget is spent
/// the watcher degrades; any non-contention error is surfaced as a sync error.
fn run_sync_with_backoff(sync_fn: &SyncFn, paths: Vec<String>, budget: Duration) -> SyncAttempt {
    run_sync_with_backoff_inner(sync_fn, paths, budget, thread::sleep)
}

/// Same bounded-backoff contract as [`run_sync_with_backoff`], for the
/// whole-project sync a removed directory escalates to.
fn run_full_sync_with_backoff(full_sync_fn: &FullSyncFn, budget: Duration) -> SyncAttempt {
    run_with_backoff(budget, thread::sleep, || full_sync_fn())
}

/// Inner retry loop with an injectable budget and sleeper so the cap can be
/// unit-tested without sleeping a real 30 seconds.
fn run_sync_with_backoff_inner(
    sync_fn: &SyncFn,
    paths: Vec<String>,
    budget: Duration,
    sleeper: impl FnMut(Duration),
) -> SyncAttempt {
    run_with_backoff(budget, sleeper, || sync_fn(paths.clone()))
}

/// The shared retry policy: retry on write-lock contention with bounded
/// exponential backoff capped at [`MAX_BACKOFF`], degrade once the cumulative
/// sleep budget is spent, and surface any non-contention error immediately.
fn run_with_backoff(
    budget: Duration,
    mut sleeper: impl FnMut(Duration),
    mut run: impl FnMut() -> Result<SyncOutcome>,
) -> SyncAttempt {
    let mut backoff = Duration::ZERO;
    let mut slept = Duration::ZERO;
    loop {
        match run() {
            Ok(outcome) => return SyncAttempt::Done(Box::new(outcome)),
            Err(err) => {
                if !is_lock_contention(&err) {
                    return SyncAttempt::Error(format!("sync failed: {err}"));
                }
                if slept >= budget {
                    return SyncAttempt::Degraded(format!(
                        "sync write-lock contention exceeded {}s budget: {err}",
                        MAX_BACKOFF.as_secs()
                    ));
                }
                backoff = next_backoff(backoff);
                sleeper(backoff);
                slept = slept.saturating_add(backoff);
            }
        }
    }
}

/// A sync error is "lock contention" iff another writer holds the index: its
/// chain mentions a busy/locked DB, or the bounded permanent-index-lock
/// acquisition timed out behind a long foreground `index`. Only contention is
/// retried in place with backoff; a timed-out lease counted as a sync failure
/// would drop the batch and push auto-sync toward being disabled.
fn is_lock_contention(err: &anyhow::Error) -> bool {
    use codegraph_store::{IndexLeaseError, StoreError};
    let lease_timed_out = err.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<IndexLeaseError>(),
            Some(IndexLeaseError::TimedOut { .. })
        ) || matches!(
            cause.downcast_ref::<StoreError>(),
            Some(StoreError::Lease(IndexLeaseError::TimedOut { .. }))
        )
    });
    let text = format!("{err:#}").to_ascii_lowercase();
    lease_timed_out || text.contains("locked") || text.contains("busy")
}

/// How long the event loop waits before retrying a batch whose sync failed:
/// the debounce doubled per consecutive failure, capped at [`MAX_BACKOFF`]
/// (upstream `debounceMs * 2 ** (n - 1)`).
fn sync_retry_delay(debounce: Duration, consecutive_errors: u32) -> Duration {
    let doublings = consecutive_errors.saturating_sub(1).min(16);
    debounce.saturating_mul(1_u32 << doublings).min(MAX_BACKOFF)
}

fn snapshot(pending: &BTreeMap<String, PendingInfo>) -> Vec<PendingFile> {
    pending
        .iter()
        .map(|(path, info)| PendingFile {
            path: path.clone(),
            first_seen_ms: info.first_seen_ms,
            last_seen_ms: info.last_seen_ms,
        })
        .collect()
}

fn maybe_deleted_source(relative: &str) -> bool {
    relative.rsplit_once('.').is_some_and(|(_, ext)| {
        codegraph_extract::engine::builtin_language_for_ext(&ext.to_ascii_lowercase()).is_some()
    })
}

fn debounce_from_env() -> Duration {
    debounce_from_env_or(2_000)
}

/// The debounce window: `CODEGRAPH_WATCH_DEBOUNCE_MS` when set (the documented
/// env escape hatch), else `fallback_ms` (a project's `watch.debounce_ms`, or the
/// upstream 2000ms default). Always clamped to [100ms, 60s].
fn debounce_from_env_or(fallback_ms: u64) -> Duration {
    let millis = std::env::var("CODEGRAPH_WATCH_DEBOUNCE_MS")
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .unwrap_or(fallback_ms)
        .clamp(100, 60_000);
    Duration::from_millis(millis)
}

fn epoch_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_content_changes_reach_the_loop() {
        use notify::event::{CreateKind, DataChange, ModifyKind};
        // notify's default event kinds still include opens; an open, a read or
        // a read-only close changes nothing. A close after writing, and every
        // other kind, can.
        for (kind, expected) in [
            (EventKind::Access(AccessKind::Open(AccessMode::Any)), false),
            (EventKind::Access(AccessKind::Read), false),
            (
                EventKind::Access(AccessKind::Close(AccessMode::Read)),
                false,
            ),
            (EventKind::Access(AccessKind::Any), false),
            (
                EventKind::Access(AccessKind::Close(AccessMode::Write)),
                true,
            ),
            (EventKind::Create(CreateKind::Folder), true),
            (EventKind::Modify(ModifyKind::Data(DataChange::Any)), true),
            (EventKind::Remove(RemoveKind::Any), true),
            (EventKind::Any, true),
        ] {
            assert_eq!(changes_content(&kind), expected, "{kind:?}");
        }
    }
    use std::fs;
    use std::sync::{Arc, Mutex};

    fn write_current_config(project_root: &Path, contents: &str) -> IndexPaths {
        let paths = IndexPaths::resolve(project_root, None).unwrap();
        fs::create_dir_all(paths.current_root()).unwrap();
        fs::write(paths.config_toml(), contents).unwrap();
        paths
    }

    fn live_project_options(project_root: &Path) -> WatchOptions {
        let paths = IndexPaths::resolve(project_root, None).unwrap();
        let config = Config::load_for_paths(None, &paths).unwrap();
        let extensions = ExtensionOverrides::load_for_paths(&paths);
        WatchOptions::for_project(&config, extensions)
    }

    #[test]
    fn noop_watcher_completion_preserves_trigger_paths() {
        let outcome = with_trigger_paths(
            SyncOutcome::default(),
            vec!["src/brand_new_symbol.ts".to_string()],
        );

        assert_eq!(outcome.files_reindexed, 0);
        assert!(outcome.changed_paths.is_empty());
        assert_eq!(
            outcome.trigger_paths,
            vec!["src/brand_new_symbol.ts".to_string()]
        );
    }

    #[test]
    fn relative_path_equates_windows_verbatim_and_regular_drive_paths() {
        assert_eq!(
            relative_path(
                Path::new("C:/Users/test/project"),
                Path::new("//?/C:/Users/test/project/.codegraph/config.toml"),
            ),
            ".codegraph/config.toml"
        );
        assert_eq!(
            native_path_string(Path::new("//?/UNC/server/share/project")),
            "//server/share/project"
        );
    }

    #[test]
    fn relative_path_uses_the_physical_root_for_lexical_aliases() {
        let dir = crate::sync::tests::TestDir::new("watch-relative-physical");
        fs::create_dir_all(dir.path().join("alias")).unwrap();
        let physical = dir.path().canonicalize().unwrap();
        assert_eq!(
            relative_path(
                &dir.path().join("alias/.."),
                &physical.join(".codegraph/config.toml"),
            ),
            ".codegraph/config.toml"
        );
    }

    #[test]
    fn rapid_save_burst_triggers_exactly_one_reindex() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-debounce");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let db = crate::sync::default_db_path(dir.path()).unwrap();
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&outcomes);
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(50),
                inert_for_tests: true,
                db_path: Some(db),
                on_sync_complete: Some(Arc::new(move |outcome| {
                    seen.lock().unwrap().push(outcome);
                })),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        fs::write(
            dir.path().join("src/app.ts.__tmp"),
            "export function one() { return 1; }\n",
        )
        .unwrap();
        fs::rename(
            dir.path().join("src/app.ts.__tmp"),
            dir.path().join("src/app.ts"),
        )
        .unwrap();
        fs::write(
            dir.path().join("src/app.ts"),
            "export function one() { return 1; }\n",
        )
        .unwrap();
        watcher.ingest_event_for_tests("src/app.ts.__tmp");
        watcher.ingest_event_for_tests("src/app.ts");
        watcher.ingest_event_for_tests("src/app.ts");
        std::thread::sleep(Duration::from_millis(220));
        watcher.stop();

        let outcomes = outcomes.lock().unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].files_reindexed, 1);
        assert_eq!(outcomes[0].files_checked, 1);
    }

    #[test]
    fn deleted_directory_event_schedules_one_full_sync() {
        let _env = crate::test_env::env_guard();
        // A removed DIRECTORY has no source extension, so extension-based event
        // filtering drops it and every tracked descendant lingers in the index
        // forever. The watcher must escalate the removal to exactly ONE
        // full-project sync — the only pass that discovers every absent tracked
        // descendant — instead of an incremental path-scoped sync.
        let dir = crate::sync::tests::TestDir::new("watch-deleted-dir");
        fs::write(dir.path().join(".gitignore"), "Tools/\n").unwrap();
        let index_paths = IndexPaths::resolve(dir.path(), None).unwrap();
        fs::write(
            index_paths.config_toml(),
            "[app]\nname = \"watch-deleted-dir\"\n\n[indexing]\ninclude = [\"Tools/\"]\n",
        )
        .unwrap();
        fs::create_dir_all(dir.path().join("Tools/feature")).unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("Tools/feature/alpha.ts"),
            "export function alpha() { return 1; }\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("Tools/feature/beta.ts"),
            "export function beta() { return 2; }\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("Tools/keep.ts"),
            "export function includedBefore() { return 3; }\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/excluded.ts"),
            "export function excludedBefore() { return 4; }\n",
        )
        .unwrap();
        let db = crate::sync::default_db_path(dir.path()).unwrap();
        let indexed = crate::sync::sync_changed_paths(
            dir.path(),
            &db,
            [
                "Tools/feature/alpha.ts",
                "Tools/feature/beta.ts",
                "Tools/keep.ts",
                "src/excluded.ts",
            ],
        )
        .unwrap();
        assert_eq!(
            indexed.files_reindexed, 4,
            "all fixture files indexed first"
        );

        // Both surviving files change before the directory removal so the
        // resulting stored symbols prove the full sync reloaded the project's
        // authoritative current config rather than a frozen startup snapshot.
        fs::write(
            dir.path().join("Tools/keep.ts"),
            "export function includedAfter() { return 30; }\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/excluded.ts"),
            "export function excludedAfter() { return 40; }\n",
        )
        .unwrap();

        let (outcome_tx, outcome_rx) = mpsc::channel();
        // An injected INCREMENTAL sync_fn that must never run: a directory
        // removal is not a per-path event.
        let incremental_calls = Arc::new(AtomicUsize::new(0));
        let incremental = Arc::clone(&incremental_calls);
        let sync_fn: SyncFn = Arc::new(move |_paths| {
            incremental.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(SyncOutcome::default())
        });
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_secs(30),
                quick_window: None,
                inert_for_tests: true,
                db_path: Some(db.clone()),
                sync_fn: Some(sync_fn),
                include: vec!["Tools/".to_string()],
                on_sync_complete: Some(Arc::new(move |outcome| {
                    outcome_tx.send(outcome).unwrap();
                })),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        // When: the directory disappears and the backend reports the ambiguous
        // Windows removal shape. The watcher must recover directory identity from
        // its startup registration state rather than inspecting the missing path.
        fs::remove_dir_all(dir.path().join("Tools/feature")).unwrap();
        watcher.ingest_ambiguous_remove_for_tests("Tools/feature");
        watcher.flush_for_tests();
        let outcome = outcome_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("removed-directory sync completion");
        watcher.stop();

        // Then: exactly one sync fired, it was the FULL sync (not the injected
        // incremental one), it removed both tracked descendants, and the removed
        // directory is reported as the trigger path.
        assert!(outcome_rx.try_recv().is_err(), "only one sync may complete");
        assert_eq!(
            incremental_calls.load(AtomicOrdering::SeqCst),
            0,
            "a directory removal must NOT take the incremental per-path sync"
        );
        assert_eq!(
            outcome.files_removed, 2,
            "the full sync must drop every tracked descendant of the missing dir"
        );
        assert_eq!(outcome.trigger_paths, vec!["Tools/feature".to_string()]);
        let store = codegraph_store::Store::open(&db).unwrap();
        for gone in ["Tools/feature/alpha.ts", "Tools/feature/beta.ts"] {
            assert!(
                store.file_by_path(gone).unwrap().is_none(),
                "{gone} must be gone from the store after the directory removal"
            );
        }
        let included_names = store
            .nodes_by_file_path("Tools/keep.ts")
            .unwrap()
            .into_iter()
            .map(|node| node.name)
            .collect::<Vec<_>>();
        assert!(
            included_names.iter().any(|name| name == "includedAfter"),
            "watcher-local include must let full sync refresh Tools/keep.ts: {included_names:?}"
        );
        let excluded_names = store
            .nodes_by_file_path("src/excluded.ts")
            .unwrap()
            .into_iter()
            .map(|node| node.name)
            .collect::<Vec<_>>();
        assert!(
            excluded_names.iter().any(|name| name == "excludedAfter"),
            "the current config must let full sync refresh src/excluded.ts: {excluded_names:?}"
        );
    }

    #[test]
    fn config_reload_reconciles_scope_and_dominates_queued_paths() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-config-reload");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::create_dir_all(dir.path().join("generated")).unwrap();
        fs::write(
            dir.path().join("src/keep.ts"),
            "export function keep() { return 1; }\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("generated/drop.ts"),
            "export function drop() { return 2; }\n",
        )
        .unwrap();
        let paths = write_current_config(dir.path(), "[app]\nname = \"watch-config\"\n");
        let initial = crate::sync::sync_project_once(dir.path()).unwrap();
        assert_eq!(initial.files_reindexed, 2);

        let (outcome_tx, outcome_rx) = mpsc::channel();
        let mut options = live_project_options(dir.path());
        options.debounce = Duration::from_secs(30);
        options.quick_window = None;
        options.inert_for_tests = true;
        options.on_sync_complete = Some(Arc::new(move |outcome| {
            outcome_tx.send(outcome).unwrap();
        }));
        let watcher = ProjectWatcher::start(dir.path(), options).unwrap().unwrap();
        let control = relative_path(dir.path(), &paths.config_toml());

        fs::write(
            paths.config_toml(),
            "[app]\nname = \"watch-config\"\n\n[indexing]\nexclude = [\"generated/\"]\n",
        )
        .unwrap();
        watcher.ingest_event_for_tests(&control);
        watcher.ingest_event_for_tests("generated/drop.ts");
        watcher.flush_for_tests();
        let excluded = outcome_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("scope-removal full sync");
        assert_eq!(excluded.files_removed, 1);
        assert_eq!(excluded.trigger_paths, vec![control.clone()]);
        assert!(
            codegraph_store::Store::open(&paths.current_db())
                .unwrap()
                .file_by_path("generated/drop.ts")
                .unwrap()
                .is_none(),
            "the full reconcile must remove a file excluded by the new scope"
        );

        fs::write(paths.config_toml(), "[app]\nname = \"watch-config\"\n").unwrap();
        watcher.ingest_event_for_tests(&control);
        watcher.flush_for_tests();
        let readmitted = outcome_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("scope-readmission full sync");
        assert_eq!(readmitted.files_reindexed, 1);
        assert!(
            codegraph_store::Store::open(&paths.current_db())
                .unwrap()
                .file_by_path("generated/drop.ts")
                .unwrap()
                .is_some(),
            "removing the exclusion must readmit the existing source file"
        );
        watcher.stop();
    }

    #[test]
    fn malformed_toml_keeps_last_valid_scope_and_reports_error() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-config-invalid");
        fs::create_dir_all(dir.path().join("generated")).unwrap();
        fs::write(
            dir.path().join("generated/drop.ts"),
            "export function drop() { return 1; }\n",
        )
        .unwrap();
        let paths = write_current_config(
            dir.path(),
            "[app]\nname = \"watch-config\"\n\n[indexing]\nexclude = [\"generated/\"]\n",
        );
        let control = relative_path(dir.path(), &paths.config_toml());
        let incremental_calls = Arc::new(AtomicUsize::new(0));
        let incremental_counter = Arc::clone(&incremental_calls);
        let full_calls = Arc::new(AtomicUsize::new(0));
        let full_counter = Arc::clone(&full_calls);
        let (error_tx, error_rx) = mpsc::channel();
        let mut options = live_project_options(dir.path());
        options.debounce = Duration::from_secs(30);
        options.quick_window = None;
        options.inert_for_tests = true;
        options.sync_fn = Some(Arc::new(move |_| {
            incremental_counter.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(SyncOutcome::default())
        }));
        options.full_sync_fn = Some(Arc::new(move || {
            full_counter.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(SyncOutcome::default())
        }));
        options.on_sync_error = Some(Arc::new(move |error| {
            error_tx.send(error).unwrap();
        }));
        let watcher = ProjectWatcher::start(dir.path(), options).unwrap().unwrap();

        fs::write(paths.config_toml(), "[app\nthis is not toml").unwrap();
        watcher.ingest_event_for_tests(&control);
        watcher.flush_for_tests();
        let error = error_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("malformed config warning");
        assert!(error.contains("keeping the last valid config"), "{error}");

        watcher.ingest_event_for_tests("generated/drop.ts");
        watcher.flush_for_tests();
        assert!(watcher.pending_files().is_empty());
        watcher.stop();
        assert_eq!(incremental_calls.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(full_calls.load(AtomicOrdering::SeqCst), 0);
    }

    #[test]
    fn extension_config_reload_handles_and_then_drops_custom_source() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-extension-reload");
        fs::write(
            dir.path().join("plugin.zz"),
            "local function plugin()\n  return 1\nend\n",
        )
        .unwrap();
        let paths = IndexPaths::resolve(dir.path(), None).unwrap();
        let control = relative_path(dir.path(), &paths.extension_config());
        let (outcome_tx, outcome_rx) = mpsc::channel();
        let mut options = live_project_options(dir.path());
        options.debounce = Duration::from_secs(30);
        options.quick_window = None;
        options.inert_for_tests = true;
        options.on_sync_complete = Some(Arc::new(move |outcome| {
            outcome_tx.send(outcome).unwrap();
        }));
        let watcher = ProjectWatcher::start(dir.path(), options).unwrap().unwrap();

        fs::write(paths.extension_config(), r#"{"extensions":{".zz":"lua"}}"#).unwrap();
        watcher.ingest_event_for_tests(&control);
        watcher.ingest_event_for_tests("plugin.zz");
        watcher.flush_for_tests();
        let added = outcome_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("extension-add full sync");
        assert_eq!(added.files_reindexed, 1);
        assert_eq!(
            added.trigger_paths,
            vec![control.clone(), "plugin.zz".to_string()]
        );
        assert!(
            codegraph_store::Store::open(&paths.current_db())
                .unwrap()
                .file_by_path("plugin.zz")
                .unwrap()
                .is_some()
        );

        fs::write(paths.extension_config(), "{ malformed").unwrap();
        watcher.ingest_event_for_tests(&control);
        watcher.flush_for_tests();
        let removed = outcome_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("tolerant extension reset full sync");
        assert_eq!(removed.files_removed, 1);
        assert!(
            codegraph_store::Store::open(&paths.current_db())
                .unwrap()
                .file_by_path("plugin.zz")
                .unwrap()
                .is_none(),
            "malformed JSON keeps the existing tolerant empty-override semantics"
        );
        watcher.stop();
    }

    /// How long a test waits for a full reconcile to report.
    const FULL_SYNC_WAIT: Duration = Duration::from_secs(10);

    #[test]
    fn root_gitignore_reload_reconciles_and_readmits_sources() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-gitignore-reload");
        fs::create_dir_all(dir.path().join("generated")).unwrap();
        fs::write(
            dir.path().join("generated/drop.ts"),
            "export function drop() { return 1; }\n",
        )
        .unwrap();
        let paths = IndexPaths::resolve(dir.path(), None).unwrap();
        let initial = crate::sync::sync_project_once(dir.path()).unwrap();
        assert_eq!(initial.files_reindexed, 1);
        let (outcome_tx, outcome_rx) = mpsc::channel();
        let mut options = live_project_options(dir.path());
        options.debounce = Duration::from_secs(30);
        options.quick_window = None;
        options.inert_for_tests = true;
        options.on_sync_complete = Some(Arc::new(move |outcome| {
            outcome_tx.send(outcome).unwrap();
        }));
        let watcher = ProjectWatcher::start(dir.path(), options).unwrap().unwrap();

        fs::write(dir.path().join(".gitignore"), "generated/\n").unwrap();
        watcher.ingest_event_for_tests(".gitignore");
        watcher.ingest_event_for_tests("generated/drop.ts");
        watcher.flush_for_tests();
        // A full reconcile rescans and rewrites the index; a loaded Windows
        // runner has taken over two seconds for it.
        let removed = outcome_rx
            .recv_timeout(FULL_SYNC_WAIT)
            .expect("gitignore-removal full sync");
        assert_eq!(removed.files_removed, 1);
        assert_eq!(removed.trigger_paths, vec![".gitignore".to_string()]);

        fs::write(dir.path().join(".gitignore"), "").unwrap();
        watcher.ingest_event_for_tests(".gitignore");
        watcher.flush_for_tests();
        let readmitted = outcome_rx
            .recv_timeout(FULL_SYNC_WAIT)
            .expect("gitignore-readmission full sync");
        assert_eq!(readmitted.files_reindexed, 1);
        assert!(
            codegraph_store::Store::open(&paths.current_db())
                .unwrap()
                .file_by_path("generated/drop.ts")
                .unwrap()
                .is_some()
        );
        watcher.stop();
    }

    /// The repository's `.git/info/exclude` decides scan membership like the
    /// root `.gitignore` (upstream #1728), so an edit to it reloads the scope
    /// and reconciles, although the rest of `.git/` is always ignored.
    #[test]
    fn repository_exclude_reload_reconciles_and_readmits_sources() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-exclude-reload");
        fs::create_dir_all(dir.path().join(".git/info")).unwrap();
        fs::create_dir_all(dir.path().join("generated")).unwrap();
        fs::write(
            dir.path().join("generated/drop.ts"),
            "export function drop() { return 1; }\n",
        )
        .unwrap();
        let paths = IndexPaths::resolve(dir.path(), None).unwrap();
        let initial = crate::sync::sync_project_once(dir.path()).unwrap();
        assert_eq!(initial.files_reindexed, 1);
        let (outcome_tx, outcome_rx) = mpsc::channel();
        let mut options = live_project_options(dir.path());
        options.debounce = Duration::from_secs(30);
        options.quick_window = None;
        options.inert_for_tests = true;
        options.on_sync_complete = Some(Arc::new(move |outcome| {
            outcome_tx.send(outcome).unwrap();
        }));
        let watcher = ProjectWatcher::start(dir.path(), options).unwrap().unwrap();

        fs::write(dir.path().join(".git/info/exclude"), "generated/\n").unwrap();
        watcher.ingest_event_for_tests(".git/info/exclude");
        watcher.ingest_event_for_tests("generated/drop.ts");
        watcher.flush_for_tests();
        let removed = outcome_rx
            .recv_timeout(FULL_SYNC_WAIT)
            .expect("exclude-removal full sync");
        assert_eq!(removed.files_removed, 1);
        assert_eq!(removed.trigger_paths, vec![".git/info/exclude".to_string()]);

        fs::write(dir.path().join(".git/info/exclude"), "").unwrap();
        watcher.ingest_event_for_tests(".git/info/exclude");
        watcher.flush_for_tests();
        let readmitted = outcome_rx
            .recv_timeout(FULL_SYNC_WAIT)
            .expect("exclude-readmission full sync");
        assert_eq!(readmitted.files_reindexed, 1);
        assert!(
            codegraph_store::Store::open(&paths.current_db())
                .unwrap()
                .file_by_path("generated/drop.ts")
                .unwrap()
                .is_some()
        );
        watcher.stop();
    }

    #[test]
    fn ambiguous_remove_of_known_directory_keeps_directory_semantics() {
        // Windows ReadDirectoryChangesW reports directory deletion as Any. The
        // current dirty implementation loses that identity unconditionally;
        // the corrected classifier must corroborate it from the watcher's known
        // directory state rather than from extension or the now-missing path.
        let dir = crate::sync::tests::TestDir::new("watch-ambiguous-remove");
        fs::create_dir_all(dir.path().join("src/feature")).unwrap();
        fs::write(dir.path().join("src/README"), "extensionless file\n").unwrap();
        let policy = WatchPolicy::new(dir.path());
        let mut known_dirs = known_directory_paths(dir.path(), &policy);
        fs::remove_dir_all(dir.path().join("src/feature")).unwrap();
        fs::remove_file(dir.path().join("src/README")).unwrap();

        let directory_batch = WatchEventBatch::from_event(
            &EventKind::Remove(RemoveKind::Any),
            vec![PathBuf::from("src/feature")],
        );
        assert!(
            classify_removed_directory(directory_batch.removal, "src/feature", &mut known_dirs,),
            "an ambiguous removal of a watcher-known directory must remain a directory removal"
        );

        let file_batch = WatchEventBatch::from_event(
            &EventKind::Remove(RemoveKind::Any),
            vec![PathBuf::from("src/README")],
        );
        assert!(
            !classify_removed_directory(file_batch.removal, "src/README", &mut known_dirs),
            "an extensionless deleted file must not be guessed to be a directory"
        );
    }

    #[test]
    fn real_watcher_classifies_a_removed_directory_as_a_full_sync() {
        let _env = crate::test_env::env_guard();
        // End-to-end with a REAL notify watcher: proves the OS actually delivers
        // either an explicit Folder removal or Windows' ambiguous Any removal,
        // and that the watcher escalates the known directory to a full sync.
        let dir = crate::sync::tests::TestDir::new("watch-real-deleted-dir");
        fs::create_dir_all(dir.path().join("src/feature")).unwrap();
        fs::write(
            dir.path().join("src/feature/mod.ts"),
            "export const x = 1;\n",
        )
        .unwrap();

        let full_calls = Arc::new(AtomicUsize::new(0));
        let full_counter = Arc::clone(&full_calls);
        let full_sync_fn: FullSyncFn = Arc::new(move || {
            full_counter.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(SyncOutcome::default())
        });
        let sync_fn: SyncFn = Arc::new(|_paths| Ok(SyncOutcome::default()));
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(50),
                sync_fn: Some(sync_fn),
                full_sync_fn: Some(full_sync_fn),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        std::thread::sleep(Duration::from_millis(150));
        fs::remove_dir_all(dir.path().join("src/feature")).unwrap();

        let mut saw_full = false;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(50));
            if full_calls.load(AtomicOrdering::SeqCst) > 0 {
                saw_full = true;
                break;
            }
        }
        watcher.stop();
        assert!(
            saw_full,
            "removing a watched directory must escalate to the full sync"
        );
    }

    /// An inert watcher whose incremental syncs record their paths, whose full
    /// syncs are counted, and whose completed syncs arrive on the receiver, so a
    /// test drives every event itself.
    fn inert_recording_watcher(
        root: &Path,
    ) -> (
        ProjectWatcher,
        Recorded,
        Arc<AtomicUsize>,
        mpsc::Receiver<SyncOutcome>,
    ) {
        let synced: Recorded = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&synced);
        let full = Arc::new(AtomicUsize::new(0));
        let full_counter = Arc::clone(&full);
        let (outcome_tx, outcome_rx) = mpsc::channel();
        let watcher = ProjectWatcher::start(
            root,
            WatchOptions {
                debounce: Duration::from_secs(30),
                quick_window: None,
                inert_for_tests: true,
                sync_fn: Some(Arc::new(move |paths| {
                    sink.lock().unwrap().push(paths);
                    Ok(SyncOutcome::default())
                })),
                full_sync_fn: Some(Arc::new(move || {
                    full_counter.fetch_add(1, AtomicOrdering::SeqCst);
                    Ok(SyncOutcome::default())
                })),
                on_sync_complete: Some(Arc::new(move |outcome| {
                    let _ = outcome_tx.send(outcome);
                })),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();
        (watcher, synced, full, outcome_rx)
    }

    /// ReFS, a Dev Drive included, reports a directory tree that
    /// `std::fs::remove_dir_all` removes as the removals of its files alone,
    /// with no event for the directories (run 46800335637). A reported removal
    /// whose known directory is gone stands for that directory's removal and
    /// owes the full sync, as a reported directory removal does.
    #[test]
    fn a_removal_under_a_vanished_directory_escalates_to_one_full_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-vanished-dir");
        fs::create_dir_all(dir.path().join("src/feature")).unwrap();
        fs::write(
            dir.path().join("src/feature/mod.ts"),
            "export const x = 1;\n",
        )
        .unwrap();
        fs::write(dir.path().join("src/keep.ts"), "export const y = 1;\n").unwrap();
        let (watcher, synced, full, outcomes) = inert_recording_watcher(dir.path());

        fs::remove_dir_all(dir.path().join("src/feature")).unwrap();
        watcher.ingest_ambiguous_remove_for_tests("src/feature/mod.ts");
        watcher.flush_for_tests();
        outcomes
            .recv_timeout(Duration::from_secs(2))
            .expect("the batch syncs");
        watcher.stop();

        assert_eq!(
            full.load(AtomicOrdering::SeqCst),
            1,
            "a removal under a removed directory owes the full sync"
        );
        assert!(
            synced.lock().unwrap().is_empty(),
            "the full sync replaces the path sync: {:?}",
            synced.lock().unwrap()
        );
    }

    /// The same in observe-only mode, two levels deep: removing `pkg` reports
    /// only `pkg/inner/a.ts`, and the observer is asked for a scan.
    #[test]
    fn an_observer_is_asked_for_a_scan_when_a_vanished_directory_held_a_removed_file() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-vanished-observe");
        fs::create_dir_all(dir.path().join("pkg/inner")).unwrap();
        fs::write(dir.path().join("pkg/inner/a.ts"), "export const a = 1;\n").unwrap();
        let seen: Recorded = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let scans = Arc::new(AtomicUsize::new(0));
        let scan_counter = Arc::clone(&scans);
        let (outcome_tx, outcome_rx) = mpsc::channel();
        let mut options = WatchOptions {
            debounce: Duration::from_secs(30),
            quick_window: None,
            inert_for_tests: true,
            ..WatchOptions::default()
        }
        .observe_only(
            move |paths| sink.lock().unwrap().push(paths),
            move || {
                scan_counter.fetch_add(1, AtomicOrdering::SeqCst);
            },
        );
        options.on_sync_complete = Some(Arc::new(move |outcome| {
            let _ = outcome_tx.send(outcome);
        }));
        let watcher = ProjectWatcher::start(dir.path(), options).unwrap().unwrap();

        fs::remove_dir_all(dir.path().join("pkg")).unwrap();
        watcher.ingest_ambiguous_remove_for_tests("pkg/inner/a.ts");
        watcher.flush_for_tests();
        outcome_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the batch is handed out");
        watcher.stop();

        assert_eq!(
            scans.load(AtomicOrdering::SeqCst),
            1,
            "one scan is asked for"
        );
        assert!(
            seen.lock().unwrap().is_empty(),
            "{:?}",
            seen.lock().unwrap()
        );
    }

    /// The directory is judged when the batch goes out, not when the event
    /// arrives: `remove_dir_all` removes the files before their directories, so
    /// the directory may still be there when its first file's event is read.
    #[test]
    fn a_directory_that_vanishes_before_its_batch_goes_out_counts_as_removed() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-vanished-late");
        fs::create_dir_all(dir.path().join("src/feature")).unwrap();
        fs::write(
            dir.path().join("src/feature/mod.ts"),
            "export const x = 1;\n",
        )
        .unwrap();
        let (watcher, synced, full, outcomes) = inert_recording_watcher(dir.path());

        fs::remove_file(dir.path().join("src/feature/mod.ts")).unwrap();
        watcher.ingest_ambiguous_remove_for_tests("src/feature/mod.ts");
        // A snapshot round-trip proves the loop has read the event while the
        // directory is still there.
        assert_eq!(watcher.pending_files().len(), 1);
        fs::remove_dir(dir.path().join("src/feature")).unwrap();
        watcher.flush_for_tests();
        outcomes
            .recv_timeout(Duration::from_secs(2))
            .expect("the batch syncs");
        watcher.stop();

        assert_eq!(full.load(AtomicOrdering::SeqCst), 1);
        assert!(
            synced.lock().unwrap().is_empty(),
            "{:?}",
            synced.lock().unwrap()
        );
    }

    /// A removed file whose directory is still there is a path change: no
    /// full sync.
    #[test]
    fn a_removal_whose_directory_remains_stays_a_path_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-vanished-guard");
        fs::create_dir_all(dir.path().join("src/feature")).unwrap();
        fs::write(
            dir.path().join("src/feature/mod.ts"),
            "export const x = 1;\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/feature/keep.ts"),
            "export const y = 1;\n",
        )
        .unwrap();
        let (watcher, synced, full, outcomes) = inert_recording_watcher(dir.path());

        fs::remove_file(dir.path().join("src/feature/mod.ts")).unwrap();
        watcher.ingest_ambiguous_remove_for_tests("src/feature/mod.ts");
        watcher.flush_for_tests();
        outcomes
            .recv_timeout(Duration::from_secs(2))
            .expect("the batch syncs");
        watcher.stop();

        assert_eq!(full.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(
            *synced.lock().unwrap(),
            vec![vec!["src/feature/mod.ts".to_string()]]
        );
    }

    /// Feed the `Create(Folder)` shape for `relative`, as a backend reports a
    /// directory that arrives at that path.
    fn ingest_created_dir(watcher: &ProjectWatcher, root: &Path, relative: &str) {
        use notify::event::CreateKind;
        watcher
            .ingest_notify_event_for_tests(Ok(Event::new(EventKind::Create(CreateKind::Folder))
                .add_path(w729_root(root).join(relative))));
    }

    /// A directory found gone when its batch goes out leaves the known
    /// directories, so a tree that later arrives at the same path is walked as
    /// an arrival and its files reach the sync.
    #[test]
    fn a_vanished_directory_that_comes_back_is_walked_as_it_arrives() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-vanished-back");
        fs::create_dir_all(dir.path().join("src/feature")).unwrap();
        fs::write(
            dir.path().join("src/feature/mod.ts"),
            "export const x = 1;\n",
        )
        .unwrap();
        let (watcher, synced, full, outcomes) = inert_recording_watcher(dir.path());

        fs::remove_dir_all(dir.path().join("src/feature")).unwrap();
        watcher.ingest_ambiguous_remove_for_tests("src/feature/mod.ts");
        watcher.flush_for_tests();
        outcomes
            .recv_timeout(Duration::from_secs(2))
            .expect("the removal syncs");
        assert_eq!(full.load(AtomicOrdering::SeqCst), 1);

        fs::create_dir_all(dir.path().join("src/feature")).unwrap();
        fs::write(
            dir.path().join("src/feature/new.ts"),
            "export const z = 1;\n",
        )
        .unwrap();
        ingest_created_dir(&watcher, dir.path(), "src/feature");
        watcher.flush_for_tests();
        outcomes
            .recv_timeout(Duration::from_secs(2))
            .expect("the arrival syncs");
        watcher.stop();

        assert_eq!(full.load(AtomicOrdering::SeqCst), 1, "a path sync follows");
        assert_eq!(
            *synced.lock().unwrap(),
            vec![vec!["src/feature/new.ts".to_string()]]
        );
    }

    /// A burst past the path ceiling runs the full sync anyway, but a directory
    /// that vanished in it still leaves the known directories: a tree that
    /// later arrives at the same path is walked as an arrival.
    #[test]
    fn a_directory_that_vanished_in_a_burst_is_forgotten_too() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-vanished-burst");
        fs::create_dir_all(dir.path().join("src/gen")).unwrap();
        let count = SCOPED_SYNC_MAX_PENDING + 1;
        for index in 0..count {
            fs::write(
                dir.path().join(format!("src/gen/f{index}.ts")),
                "export {};\n",
            )
            .unwrap();
        }
        let (watcher, synced, full, outcomes) = inert_recording_watcher(dir.path());

        fs::remove_dir_all(dir.path().join("src/gen")).unwrap();
        for index in 0..count {
            watcher.ingest_ambiguous_remove_for_tests(format!("src/gen/f{index}.ts"));
        }
        watcher.flush_for_tests();
        outcomes
            .recv_timeout(Duration::from_secs(10))
            .expect("the burst syncs");
        assert_eq!(full.load(AtomicOrdering::SeqCst), 1);

        fs::create_dir_all(dir.path().join("src/gen")).unwrap();
        fs::write(dir.path().join("src/gen/index.ts"), "export const n = 1;\n").unwrap();
        ingest_created_dir(&watcher, dir.path(), "src/gen");
        watcher.flush_for_tests();
        outcomes
            .recv_timeout(Duration::from_secs(2))
            .expect("the arrival syncs");
        watcher.stop();

        assert_eq!(full.load(AtomicOrdering::SeqCst), 1, "a path sync follows");
        assert_eq!(
            *synced.lock().unwrap(),
            vec![vec!["src/gen/index.ts".to_string()]]
        );
    }

    /// A removal that turns out to stand for a vanished directory only when its
    /// batch goes out owes the full sync, and a batch that owes one waits the
    /// whole debounce, as a reported directory removal does, not the quick
    /// window of a one-file save.
    #[test]
    fn a_directory_found_gone_at_dispatch_waits_the_whole_debounce() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-vanished-debounce");
        fs::create_dir_all(dir.path().join("src/feature")).unwrap();
        fs::write(
            dir.path().join("src/feature/mod.ts"),
            "export const x = 1;\n",
        )
        .unwrap();
        let (tx, rx) = mpsc::channel();
        let path_tx = Mutex::new(tx.clone());
        let full_tx = Mutex::new(tx);
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(1500),
                inert_for_tests: true,
                sync_fn: Some(Arc::new(move |paths| {
                    path_tx
                        .lock()
                        .unwrap()
                        .send(format!("paths {paths:?}"))
                        .unwrap();
                    Ok(SyncOutcome::default())
                })),
                full_sync_fn: Some(Arc::new(move || {
                    full_tx.lock().unwrap().send("full".to_string()).unwrap();
                    Ok(SyncOutcome::default())
                })),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        fs::remove_dir_all(dir.path().join("src/feature")).unwrap();
        watcher.ingest_ambiguous_remove_for_tests("src/feature/mod.ts");
        assert!(
            rx.recv_timeout(Duration::from_millis(900)).is_err(),
            "a batch that owes the full sync must not go out in the quick window"
        );
        let first = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the batch syncs once the debounce passes");
        assert_eq!(first, "full");
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "one sync only"
        );
        watcher.stop();
    }

    #[test]
    fn directory_removal_burst_deduplicates_to_one_full_sync() {
        let _env = crate::test_env::env_guard();
        // A `rm -rf` burst surfaces the folder removal AND each child removal.
        // The full-sync escalation must dominate the per-file paths yet still
        // collapse to ONE sync, with every event path retained as a trigger.
        let dir = crate::sync::tests::TestDir::new("watch-deleted-dir-burst");
        let full_calls = Arc::new(AtomicUsize::new(0));
        let full_counter = Arc::clone(&full_calls);
        let full_sync_fn: FullSyncFn = Arc::new(move || {
            full_counter.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(SyncOutcome {
                files_removed: 2,
                ..Default::default()
            })
        });
        let incremental_calls = Arc::new(AtomicUsize::new(0));
        let incremental = Arc::clone(&incremental_calls);
        let sync_fn: SyncFn = Arc::new(move |_paths| {
            incremental.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(SyncOutcome::default())
        });
        let (outcome_tx, outcome_rx) = mpsc::channel();
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_secs(30),
                quick_window: None,
                inert_for_tests: true,
                sync_fn: Some(sync_fn),
                full_sync_fn: Some(full_sync_fn),
                on_sync_complete: Some(Arc::new(move |outcome| {
                    outcome_tx.send(outcome).unwrap();
                })),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        watcher.ingest_event_for_tests("src/feature/beta.ts");
        watcher.ingest_removed_dir_for_tests("src/feature");
        watcher.ingest_event_for_tests("src/feature/alpha.ts");
        watcher.ingest_event_for_tests("src/feature/beta.ts");
        watcher.flush_for_tests();
        let outcome = outcome_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("burst sync completion");
        assert!(watcher.pending_files().is_empty());
        watcher.stop();

        assert!(
            outcome_rx.try_recv().is_err(),
            "the burst must collapse to one sync"
        );
        assert_eq!(
            full_calls.load(AtomicOrdering::SeqCst),
            1,
            "the full sync must run exactly once for the burst"
        );
        assert_eq!(
            incremental_calls.load(AtomicOrdering::SeqCst),
            0,
            "a full-sync burst must not also run the incremental sync"
        );
        assert_eq!(
            outcome.trigger_paths,
            vec![
                "src/feature".to_string(),
                "src/feature/alpha.ts".to_string(),
                "src/feature/beta.ts".to_string(),
            ],
            "every event path in the burst stays a sorted, deduped trigger path"
        );
    }

    #[test]
    fn removed_ignored_directory_does_not_schedule_a_full_sync() {
        let _env = crate::test_env::env_guard();
        // The escalation honors the watch policy: an ignored directory removal
        // is still dropped, so no sync is scheduled at all.
        let dir = crate::sync::tests::TestDir::new("watch-deleted-dir-ignored");
        let full_calls = Arc::new(AtomicUsize::new(0));
        let full_counter = Arc::clone(&full_calls);
        let full_sync_fn: FullSyncFn = Arc::new(move || {
            full_counter.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(SyncOutcome::default())
        });
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_secs(30),
                quick_window: None,
                inert_for_tests: true,
                full_sync_fn: Some(full_sync_fn),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        watcher.ingest_removed_dir_for_tests("node_modules/pkg");
        watcher.flush_for_tests();
        watcher.stop();
        assert_eq!(full_calls.load(AtomicOrdering::SeqCst), 0);
    }

    #[test]
    fn ignored_directory_event_does_not_schedule_reindex() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-ignore");
        fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
        fs::write(
            dir.path().join("node_modules/pkg/index.ts"),
            "export const ignored = 1;\n",
        )
        .unwrap();
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&outcomes);
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(50),
                inert_for_tests: true,
                on_sync_complete: Some(Arc::new(move |outcome| {
                    seen.lock().unwrap().push(outcome);
                })),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        watcher.ingest_event_for_tests("node_modules/pkg/index.ts");
        std::thread::sleep(Duration::from_millis(150));
        watcher.stop();
        assert!(outcomes.lock().unwrap().is_empty());
    }

    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    fn notify_io(errno: i32) -> notify::Error {
        notify::Error::io(io::Error::from_raw_os_error(errno))
    }

    // The errno tests run on Unix, where these codes are errnos; the next test
    // reads the same numbers both ways on every build.
    #[cfg(unix)]
    #[test]
    fn classify_maps_errnos_to_handling_classes() {
        assert_eq!(
            classify_watch_error(&io::Error::from_raw_os_error(EMFILE)),
            WatchErrorClass::Degrade
        );
        assert_eq!(
            classify_watch_error(&io::Error::from_raw_os_error(ENFILE)),
            WatchErrorClass::Degrade
        );
        assert_eq!(
            classify_watch_error(&io::Error::from_raw_os_error(ENOSPC)),
            WatchErrorClass::Warn
        );
        assert_eq!(
            classify_watch_error(&io::Error::from_raw_os_error(2)),
            WatchErrorClass::Other
        );
    }

    /// On Windows `raw_os_error()` holds a Win32 code, and notify 9's Windows
    /// backend hands the loop the code of a failed read as it is. 23
    /// (ERROR_CRC), 24 (ERROR_BAD_LENGTH) and 28 (ERROR_OUT_OF_PAPER) share
    /// their numbers with ENFILE, EMFILE and ENOSPC, yet none of them means a
    /// file table or a watch limit ran out: none may stop the watcher or read
    /// as the inotify limit.
    #[test]
    fn a_windows_error_code_is_never_read_as_an_errno() {
        let codes = [23, 24, 28];
        let read = |unix| {
            codes.map(|code| classify_watch_error_on(&io::Error::from_raw_os_error(code), unix))
        };
        assert_eq!(
            read(false),
            [WatchErrorClass::Other; 3],
            "ERROR_CRC, ERROR_BAD_LENGTH and ERROR_OUT_OF_PAPER on Windows"
        );
        assert_eq!(
            read(true),
            [
                WatchErrorClass::Degrade,
                WatchErrorClass::Degrade,
                WatchErrorClass::Warn
            ],
            "ENFILE, EMFILE and ENOSPC on Unix"
        );
        // The build picks the reading, here for a backend's notify error.
        let expected = if cfg!(unix) {
            WatchErrorClass::Degrade
        } else {
            WatchErrorClass::Other
        };
        assert_eq!(classify_notify_error(&notify_io(24)), expected);
    }

    #[test]
    fn classify_notify_error_maps_kinds() {
        // An errno, which only a Unix build reads.
        #[cfg(unix)]
        assert_eq!(
            classify_notify_error(&notify_io(EMFILE)),
            WatchErrorClass::Degrade
        );
        assert_eq!(
            classify_notify_error(&notify::Error::new(notify::ErrorKind::MaxFilesWatch)),
            WatchErrorClass::Warn
        );
        assert_eq!(
            classify_notify_error(&notify::Error::new(notify::ErrorKind::WatchNotFound)),
            WatchErrorClass::Other
        );
        // What notify 9's backends report besides exhaustion: a missing path
        // (Windows reported it as Generic before), an opaque backend failure, a
        // malformed Windows notification, and an FSEvents stream that would not
        // start. None has an errno the loop can act on.
        for err in [
            notify::Error::path_not_found(),
            notify::Error::generic("backend failure"),
            notify::Error::io(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid directory notification record",
            )),
            notify::Error::new(notify::ErrorKind::WatchStartFailed),
        ] {
            assert_eq!(
                classify_notify_error(&err),
                WatchErrorClass::Other,
                "{err:?}"
            );
        }
        // The FSEvents root budget and inotify's watch limit share one kind.
        assert_eq!(
            classify_notify_error(
                &notify::Error::new(notify::ErrorKind::MaxFilesWatch)
                    .add_path(PathBuf::from("/project/linked"))
            ),
            WatchErrorClass::Warn
        );
    }

    #[test]
    fn start_returns_none_when_watch_disabled_by_flag() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-nowatch-flag");
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                no_watch: true,
                inert_for_tests: true,
                ..WatchOptions::default()
            },
        )
        .unwrap();
        assert!(
            watcher.is_none(),
            "no_watch=true must disable the watcher (start returns None)"
        );
    }

    #[cfg(unix)]
    #[test]
    fn emfile_degrades_and_fires_on_degraded_exactly_once() {
        let state = Arc::new(DegradedState::default());
        let degraded_calls = Arc::new(AtomicUsize::new(0));
        let sync_err_calls = Arc::new(AtomicUsize::new(0));
        let dc = Arc::clone(&degraded_calls);
        let sc = Arc::clone(&sync_err_calls);
        let on_degraded: Option<NoticeCallback> = Some(Arc::new(move |_| {
            dc.fetch_add(1, AtomicOrdering::SeqCst);
        }));
        let on_sync_error: Option<NoticeCallback> = Some(Arc::new(move |_| {
            sc.fetch_add(1, AtomicOrdering::SeqCst);
        }));

        for _ in 0..3 {
            let class =
                handle_watch_error(&notify_io(EMFILE), &state, &on_degraded, &on_sync_error);
            assert_eq!(class, WatchErrorClass::Degrade);
        }

        assert!(state.is_degraded());
        assert!(state.reason().is_some());
        assert_eq!(degraded_calls.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(sync_err_calls.load(AtomicOrdering::SeqCst), 0);
    }

    #[cfg(unix)]
    #[test]
    fn enospc_warns_but_does_not_degrade() {
        let state = Arc::new(DegradedState::default());
        let degraded_calls = Arc::new(AtomicUsize::new(0));
        let sync_err_calls = Arc::new(AtomicUsize::new(0));
        let dc = Arc::clone(&degraded_calls);
        let sc = Arc::clone(&sync_err_calls);
        let on_degraded: Option<NoticeCallback> = Some(Arc::new(move |_| {
            dc.fetch_add(1, AtomicOrdering::SeqCst);
        }));
        let on_sync_error: Option<NoticeCallback> = Some(Arc::new(move |_| {
            sc.fetch_add(1, AtomicOrdering::SeqCst);
        }));

        let class = handle_watch_error(&notify_io(ENOSPC), &state, &on_degraded, &on_sync_error);

        assert_eq!(class, WatchErrorClass::Warn);
        assert!(!state.is_degraded());
        assert_eq!(degraded_calls.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(sync_err_calls.load(AtomicOrdering::SeqCst), 1);
    }

    /// The notices a test's watcher gave.
    type Notices = Arc<Mutex<Vec<String>>>;

    /// A refusal a test's backend gives: its name, how to make it, and the
    /// words of it that the start's error must carry.
    type Refusal = (&'static str, fn() -> notify::Error, &'static str);

    /// A real-backend watcher over `root` whose syncs only record their
    /// paths and whose backend refuses each start target `refuse` returns an
    /// error for, with the notices it gave.
    fn refusing_watcher(
        root: &Path,
        refuse: impl Fn(&Path) -> Option<notify::Error> + Send + Sync + 'static,
    ) -> (Result<Option<ProjectWatcher>>, Recorded, Notices) {
        let synced: Recorded = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&synced);
        let sync_fn: SyncFn = Arc::new(move |paths| {
            sink.lock().unwrap().push(paths);
            Ok(SyncOutcome::default())
        });
        let full_sync_fn: FullSyncFn = Arc::new(|| Ok(SyncOutcome::default()));
        let notices = Arc::new(Mutex::new(Vec::new()));
        let notice_sink = Arc::clone(&notices);
        let started = ProjectWatcher::start(
            root,
            WatchOptions {
                debounce: Duration::from_millis(50),
                sync_fn: Some(sync_fn),
                full_sync_fn: Some(full_sync_fn),
                on_sync_error: Some(Arc::new(move |notice| {
                    notice_sink.lock().unwrap().push(notice);
                })),
                watch_fault: Some(Arc::new(refuse)),
                ..WatchOptions::default()
            },
        );
        (started, synced, notices)
    }

    /// Without the project root's own watch no change in the root directory
    /// is seen, and on a recursive backend none outside the followed links'
    /// own watches: the backend refusing it fails the start, whether for a
    /// limit the user can raise (inotify's watch count, the FSEvents
    /// stream-root budget) or for anything else. The error's own message
    /// names the root and the backend's reason, since a host logs that one
    /// line.
    #[test]
    fn a_refused_root_watch_fails_the_start() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-root-refused");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let root = w729_root(dir.path());
        let refusals: [Refusal; 2] = [
            (
                "MaxFilesWatch",
                || notify::Error::new(notify::ErrorKind::MaxFilesWatch),
                "OS file watch limit reached.",
            ),
            (
                "Generic",
                || notify::Error::generic("backend failure"),
                "backend failure",
            ),
        ];
        for (kind, refusal, reason) in refusals {
            let refused_root = root.clone();
            let (started, _, notices) = refusing_watcher(dir.path(), move |target| {
                (target == refused_root.as_path()).then(|| refusal().add_path(target.to_path_buf()))
            });
            match started {
                Err(err) => {
                    let message = err.to_string();
                    let named = format!("watch {}: ", escape_path(&root));
                    assert!(
                        message.starts_with(&named) && message.contains(reason),
                        "{kind}: the error names the root and the reason: {message}"
                    );
                }
                Ok(Some(watcher)) => {
                    let health = watcher.health();
                    watcher.stop();
                    panic!(
                        "{kind}: the start went on without the root's watch, health {health:?}, \
                         notices {:?}",
                        notices.lock().unwrap()
                    );
                }
                Ok(None) => panic!("{kind}: watching is not disabled for this project"),
            }
            assert_eq!(
                watch_health(&root),
                None,
                "{kind}: a watcher that did not start registers no health"
            );
        }
    }

    /// A refused watch below the root, here a followed link's to a directory
    /// outside the project as past the FSEvents stream-root budget, only
    /// warns: the start goes on, healthy, and an edit at the root syncs.
    #[test]
    fn a_refused_link_watch_only_warns() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-link-refused");
        let outside = LinkTarget::new("link-refused");
        fs::write(outside.0.join("x.ts"), "export const x = 1;\n").unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        if !symlink_at(&outside.0, &dir.path().join("ext"), true) {
            return;
        }
        let link = w729_root(dir.path()).join("ext");
        let refused_link = link.clone();
        let (started, synced, notices) = refusing_watcher(dir.path(), move |target| {
            (target == refused_link.as_path()).then(|| {
                notify::Error::new(notify::ErrorKind::MaxFilesWatch).add_path(target.to_path_buf())
            })
        });
        let watcher = started
            .expect("a refused link watch does not fail the start")
            .expect("watching is on for this project");
        // Native backends (FSEvents) need a moment before streams report.
        std::thread::sleep(Duration::from_millis(300));
        let healthy = watcher.health() == WatchHealth::Healthy;
        fs::write(dir.path().join("src/app.ts"), "export const app = 1;\n").unwrap();
        let edit_synced = wait_until(|| saw_path(&synced, "src/app.ts"));
        watcher.stop();

        let warning = format!("watch {} warning: ", escape_path(&link));
        let notices = notices.lock().unwrap();
        assert!(
            notices.iter().any(|notice| {
                notice.starts_with(&warning) && notice.contains("OS file watch limit reached.")
            }),
            "a warning names the refused link: {notices:?}"
        );
        assert!(healthy, "a refused link watch leaves the watcher healthy");
        assert!(
            edit_synced,
            "an edit at the root still syncs: {:?}",
            synced.lock().unwrap()
        );
    }

    #[test]
    fn backoff_doubles_and_caps_at_thirty_seconds() {
        let mut backoff = Duration::ZERO;
        let mut last = Duration::ZERO;
        for _ in 0..64 {
            backoff = next_backoff(backoff);
            assert!(backoff <= MAX_BACKOFF, "backoff {backoff:?} exceeded cap");
            assert!(backoff >= last || backoff == MAX_BACKOFF);
            last = backoff;
        }
        assert_eq!(backoff, MAX_BACKOFF);
    }

    #[test]
    fn lock_contention_retries_then_degrades_after_budget() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&attempts);
        let sync_fn: SyncFn = Arc::new(move |_paths: Vec<String>| {
            counter.fetch_add(1, AtomicOrdering::SeqCst);
            Err(anyhow::anyhow!("database is locked"))
        });
        let slept = Arc::new(Mutex::new(Vec::<Duration>::new()));
        let recorder = Arc::clone(&slept);
        let outcome = run_sync_with_backoff_inner(
            &sync_fn,
            vec!["src/app.ts".to_string()],
            Duration::from_millis(10),
            move |d| recorder.lock().unwrap().push(d),
        );
        match outcome {
            SyncAttempt::Degraded(reason) => assert!(reason.contains("contention")),
            SyncAttempt::Done(_) => panic!("expected degrade, got Done"),
            SyncAttempt::Error(reason) => panic!("expected degrade, got Error: {reason}"),
        }
        assert!(attempts.load(AtomicOrdering::SeqCst) >= 2);
        assert!(slept.lock().unwrap().iter().all(|d| *d <= MAX_BACKOFF));
    }

    #[test]
    fn non_contention_sync_error_surfaces_without_degrading() {
        let sync_fn: SyncFn =
            Arc::new(|_paths: Vec<String>| Err(anyhow::anyhow!("parse error in file")));
        let outcome = run_sync_with_backoff_inner(
            &sync_fn,
            vec!["src/app.ts".to_string()],
            Duration::from_millis(10),
            |_| {},
        );
        match outcome {
            SyncAttempt::Error(reason) => assert!(reason.contains("parse error")),
            SyncAttempt::Done(_) => panic!("expected non-degrading Error, got Done"),
            SyncAttempt::Degraded(_) => panic!("expected non-degrading Error, got Degraded"),
        }
    }

    #[test]
    fn persistent_errors_disable_auto_sync_after_threshold() {
        // #1127: a repeatable non-contention error retries a bounded number of
        // times, then escalates to a disabled state with an actionable message.
        let mut consecutive = 0u32;
        let outcome = SyncAttempt::Error("sync failed: schema mismatch".to_string());
        for _ in 1..MAX_CONSECUTIVE_SYNC_ERRORS {
            match classify_persistent_failure(&outcome, &mut consecutive) {
                PersistentFailure::Surface => {}
                PersistentFailure::Disable(_) => {
                    panic!("must not disable before {MAX_CONSECUTIVE_SYNC_ERRORS} errors")
                }
                PersistentFailure::Degrade(_) => {
                    panic!("non-contention must not report contention")
                }
            }
        }
        match classify_persistent_failure(&outcome, &mut consecutive) {
            PersistentFailure::Disable(message) => {
                assert!(
                    message.contains("schema mismatch"),
                    "message must name the underlying error: {message}"
                );
                assert!(
                    message.contains("codegraph sync"),
                    "message must point at the manual recovery command: {message}"
                );
            }
            other => panic!("expected Disable at the threshold, got {other:?}"),
        }
    }

    #[test]
    fn a_single_success_resets_the_error_counter() {
        // #1127: a transient hiccup must not accumulate toward disable — one
        // successful sync resets the consecutive-error count.
        let mut consecutive = 0u32;
        let err = SyncAttempt::Error("sync failed: transient".to_string());
        for _ in 0..(MAX_CONSECUTIVE_SYNC_ERRORS - 1) {
            classify_persistent_failure(&err, &mut consecutive);
        }
        assert_eq!(consecutive, MAX_CONSECUTIVE_SYNC_ERRORS - 1);

        let outcome = SyncOutcome::default();
        let done = SyncAttempt::Done(Box::new(outcome));
        assert!(matches!(
            classify_persistent_failure(&done, &mut consecutive),
            PersistentFailure::Surface
        ));
        assert_eq!(consecutive, 0, "one success must reset the counter");

        // After the reset the very next error is surfaced, NOT disabled.
        assert!(matches!(
            classify_persistent_failure(&err, &mut consecutive),
            PersistentFailure::Surface
        ));
    }

    #[test]
    fn contention_degrade_path_is_unchanged_by_persistent_failure() {
        // #1127 must not touch the lock-contention degrade path: a Degraded
        // outcome passes straight through and never counts as a persistent error.
        let mut consecutive = 7u32;
        let outcome = SyncAttempt::Degraded("sync write-lock contention exceeded".to_string());
        match classify_persistent_failure(&outcome, &mut consecutive) {
            PersistentFailure::Degrade(reason) => assert!(reason.contains("contention")),
            other => panic!("contention must map to Degrade, got {other:?}"),
        }
        assert_eq!(
            consecutive, 7,
            "the contention path must not disturb the error counter"
        );
    }

    #[test]
    fn fresh_watcher_is_not_degraded_and_has_no_reason() {
        let _env = crate::test_env::env_guard();
        // Given: an inert watcher that never hits a backend error.
        let dir = crate::sync::tests::TestDir::new("watch-not-degraded");
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                inert_for_tests: true,
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        // Then: the degraded accessors report a healthy watcher.
        assert!(!watcher.is_degraded());
        assert!(watcher.degraded_reason().is_none());
        watcher.stop();
    }

    #[test]
    fn start_serve_watcher_returns_none_when_watching_is_disabled() {
        let _env = crate::test_env::env_guard();
        // Given: a normal project but the no_watch flag forced on.
        let dir = crate::sync::tests::TestDir::new("watch-serve-disabled");
        // Then: the public wrapper returns Ok(None) (no watcher started).
        let watcher = start_serve_watcher(
            dir.path(),
            WatchOptions {
                no_watch: true,
                inert_for_tests: true,
                ..WatchOptions::default()
            },
        )
        .unwrap();
        assert!(
            watcher.is_none(),
            "start_serve_watcher must not start a watcher when disabled"
        );
    }

    #[test]
    fn start_serve_watcher_starts_an_inert_watcher_for_a_normal_project() {
        let _env = crate::test_env::env_guard();
        // Given: a normal project directory.
        let dir = crate::sync::tests::TestDir::new("watch-serve-start");
        // Then: the public wrapper starts and returns an inert watcher.
        let watcher = start_serve_watcher(
            dir.path(),
            WatchOptions {
                inert_for_tests: true,
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .expect("watcher should start for a normal project");
        assert!(!watcher.is_degraded());
        watcher.stop();
    }

    // Table 9.1 row 7 (upstream c74e8b0, #1397): one or two pending files
    // wait the quick window, or the debounce when that is shorter; more files,
    // a burst owing a full reconcile, or no quick window wait the debounce.
    #[test]
    fn quiet_window_is_quick_for_one_or_two_files_only() {
        let debounce = Duration::from_secs(2);
        let quick = Some(QUICK_SYNC_QUIET);
        assert_eq!(quiet_window(1, false, debounce, quick), QUICK_SYNC_QUIET);
        assert_eq!(quiet_window(2, false, debounce, quick), QUICK_SYNC_QUIET);
        assert_eq!(quiet_window(3, false, debounce, quick), debounce);
        assert_eq!(quiet_window(1, true, debounce, quick), debounce);
        assert_eq!(quiet_window(1, false, debounce, None), debounce);
        let short = Duration::from_millis(150);
        assert_eq!(quiet_window(1, false, short, quick), short);
    }

    /// A watcher whose sync reports each call's paths on a channel, with
    /// `debounce` and the default quick window.
    fn quick_fire_watcher(
        dir: &crate::sync::tests::TestDir,
        debounce: Duration,
    ) -> (ProjectWatcher, mpsc::Receiver<Vec<String>>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let sync_fn: SyncFn = Arc::new(move |paths| {
            tx.lock().unwrap().send(paths).unwrap();
            Ok(SyncOutcome::default())
        });
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce,
                inert_for_tests: true,
                sync_fn: Some(sync_fn),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();
        (watcher, rx)
    }

    // A single saved file syncs after the quick window, long before a 30 s
    // debounce would let it.
    #[test]
    fn one_saved_file_syncs_after_the_quick_window() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-quick-fire");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let (watcher, synced) = quick_fire_watcher(&dir, Duration::from_secs(30));
        watcher.ingest_event_for_tests("src/alpha.ts");
        let paths = synced
            .recv_timeout(Duration::from_secs(10))
            .expect("one pending file syncs after the quick window");
        assert_eq!(paths, vec!["src/alpha.ts".to_string()]);
        watcher.stop();
    }

    /// A watcher whose sync reports each call's paths on a channel and that
    /// asks a gate answering `owns_slot` before each sync, counting the asks.
    fn gated_watcher(
        dir: &crate::sync::tests::TestDir,
        owns_slot: bool,
    ) -> (
        ProjectWatcher,
        mpsc::Receiver<Vec<String>>,
        Arc<AtomicUsize>,
    ) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let sync_fn: SyncFn = Arc::new(move |paths| {
            tx.lock().unwrap().send(paths).unwrap();
            Ok(SyncOutcome::default())
        });
        let asked = Arc::new(AtomicUsize::new(0));
        let gate_asked = Arc::clone(&asked);
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_secs(30),
                inert_for_tests: true,
                sync_fn: Some(sync_fn),
                writer_gate: Some(Arc::new(move || {
                    gate_asked.fetch_add(1, Ordering::SeqCst);
                    owns_slot
                })),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();
        (watcher, rx, asked)
    }

    // A writer that owns the slot syncs each batch, and is asked first.
    #[test]
    fn a_gated_watcher_syncs_while_its_writer_owns_the_slot() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-gate-open");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let (watcher, synced, asked) = gated_watcher(&dir, true);
        watcher.ingest_event_for_tests("src/alpha.ts");
        let paths = synced
            .recv_timeout(Duration::from_secs(10))
            .expect("the batch syncs");
        assert_eq!(paths, vec!["src/alpha.ts".to_string()]);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert!(!watcher.is_finished());
        watcher.stop();
    }

    // A writer that lost the slot syncs nothing more: the watcher stops.
    #[test]
    fn a_gated_watcher_stops_without_syncing_once_its_writer_lost_the_slot() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-gate-closed");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let (watcher, synced, asked) = gated_watcher(&dir, false);
        watcher.ingest_event_for_tests("src/alpha.ts");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !watcher.is_finished() {
            assert!(Instant::now() < deadline, "the watcher kept running");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            synced.try_recv().is_err(),
            "a batch synced past a closed gate"
        );
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        watcher.stop();
    }

    // Three pending files are a burst: they wait the whole debounce, so no
    // sync comes in the quick window's time.
    #[test]
    fn three_saved_files_wait_the_whole_debounce() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-quick-burst");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let (watcher, synced) = quick_fire_watcher(&dir, Duration::from_millis(1500));
        watcher.ingest_event_for_tests("src/alpha.ts");
        watcher.ingest_event_for_tests("src/beta.ts");
        watcher.ingest_event_for_tests("src/gamma.ts");
        assert!(
            synced.recv_timeout(Duration::from_millis(900)).is_err(),
            "three pending files must not sync in the quick window"
        );
        let paths = synced
            .recv_timeout(Duration::from_secs(10))
            .expect("the burst syncs once the debounce passes");
        assert_eq!(
            paths,
            vec![
                "src/alpha.ts".to_string(),
                "src/beta.ts".to_string(),
                "src/gamma.ts".to_string(),
            ]
        );
        watcher.stop();
    }

    #[test]
    fn pending_files_snapshot_reflects_ingested_events_before_debounce() {
        let _env = crate::test_env::env_guard();
        // Given: an inert watcher with a long debounce so events stay pending.
        let dir = crate::sync::tests::TestDir::new("watch-pending");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let db = crate::sync::default_db_path(dir.path()).unwrap();
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_secs(30),
                quick_window: None,
                inert_for_tests: true,
                db_path: Some(db),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        // When: two distinct source events are ingested.
        watcher.ingest_event_for_tests("src/alpha.ts");
        watcher.ingest_event_for_tests("src/beta.ts");
        // Then: poll the snapshot until both land (the loop processes async).
        let mut paths = Vec::new();
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(25));
            paths = watcher
                .pending_files()
                .into_iter()
                .map(|p| p.path)
                .collect::<Vec<_>>();
            if paths.len() == 2 {
                break;
            }
        }
        assert_eq!(
            paths,
            vec!["src/alpha.ts".to_string(), "src/beta.ts".to_string()]
        );
        for entry in watcher.pending_files() {
            assert!(entry.first_seen_ms <= entry.last_seen_ms);
        }
        watcher.stop();
    }

    /// A watcher whose event loop is INSIDE a sync must not be forced to a join:
    /// `begin_shutdown` returns immediately, `is_finished` truthfully stays false
    /// while the sync runs, and `detach` releases the handle without blocking. This
    /// is what lets the daemon's bounded drain report an INCOMPLETE result instead
    /// of blocking past its budget inside `Drop`. The sync blocks on a barrier, so
    /// "still running" is deterministic rather than timed.
    #[test]
    fn begin_shutdown_and_detach_never_block_on_a_running_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-running-sync");
        let release = Arc::new(std::sync::Barrier::new(2));
        let entered = Arc::new(AtomicBool::new(false));
        let sync_release = Arc::clone(&release);
        let sync_entered = Arc::clone(&entered);
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(1),
                inert_for_tests: true,
                sync_fn: Some(Arc::new(move |_paths| {
                    sync_entered.store(true, AtomicOrdering::SeqCst);
                    sync_release.wait();
                    Ok(SyncOutcome::default())
                })),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        watcher.ingest_event_for_tests("src/app.ts");
        while !entered.load(AtomicOrdering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }

        let started = Instant::now();
        watcher.begin_shutdown();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "begin_shutdown must not join a running sync"
        );
        assert!(
            !watcher.is_finished(),
            "a watcher inside a sync must report itself unfinished"
        );

        let started = Instant::now();
        watcher.detach();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "detach must not join a running sync"
        );
        release.wait();
    }

    #[test]
    fn begin_shutdown_is_nonblocking_and_detach_skips_the_join() {
        let _env = crate::test_env::env_guard();
        // Given: an inert watcher whose event loop is idle.
        let dir = crate::sync::tests::TestDir::new("watch-begin-shutdown");
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                inert_for_tests: true,
                sync_fn: Some(Arc::new(|_paths| Ok(SyncOutcome::default()))),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        // When: shutdown begins.
        let cancel = watcher.cancellation();
        watcher.begin_shutdown();

        // Then: cancellation is observable immediately and the call did not join.
        assert!(cancel.is_cancelled());
        watcher.begin_shutdown();
        for _ in 0..200 {
            if watcher.is_finished() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            watcher.is_finished(),
            "the event loop must exit after begin_shutdown"
        );
        watcher.detach();
    }

    #[test]
    fn event_loop_reports_non_degrading_sync_error_through_callback() {
        let _env = crate::test_env::env_guard();
        // Given: an inert watcher whose injected sync_fn always fails with a
        // non-contention error, plus recorders for both notice callbacks.
        let dir = crate::sync::tests::TestDir::new("watch-loop-error");
        let sync_errors = Arc::new(Mutex::new(Vec::<String>::new()));
        let degraded_calls = Arc::new(AtomicUsize::new(0));
        let se = Arc::clone(&sync_errors);
        let dc = Arc::clone(&degraded_calls);
        let sync_fn: SyncFn =
            Arc::new(|_paths| Err(anyhow::anyhow!("parse error while re-extracting")));
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(40),
                inert_for_tests: true,
                sync_fn: Some(sync_fn),
                on_sync_error: Some(Arc::new(move |msg| se.lock().unwrap().push(msg))),
                on_degraded: Some(Arc::new(move |_| {
                    dc.fetch_add(1, AtomicOrdering::SeqCst);
                })),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        // When: a source event flushes through the debounce into the failing sync.
        watcher.ingest_event_for_tests("src/app.ts");
        let mut saw_error = false;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(25));
            if !sync_errors.lock().unwrap().is_empty() {
                saw_error = true;
                break;
            }
        }
        watcher.stop();

        // Then: the sync-error callback fired, the watcher did NOT degrade, and
        // the error text is surfaced.
        assert!(
            saw_error,
            "on_sync_error must fire for a non-contention error"
        );
        assert_eq!(degraded_calls.load(AtomicOrdering::SeqCst), 0);
        assert!(
            sync_errors.lock().unwrap()[0].contains("parse error"),
            "the surfaced message must carry the underlying error"
        );
    }

    /// A failed sync leaves its batch unindexed. A directory removal owes a
    /// full reconcile and adds no pending file, so dropping the batch on the
    /// failure lost the reconcile and the removed files kept their nodes
    /// (upstream #1964): both the paths and the owed full sync are kept and
    /// retried after a backoff.
    #[test]
    fn a_failed_sync_keeps_its_batch_and_owed_full_reconcile_and_retries() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-retry-owed-full");
        let full_calls = Arc::new(AtomicUsize::new(0));
        let full_counter = Arc::clone(&full_calls);
        let full_sync_fn: FullSyncFn = Arc::new(move || {
            if full_counter.fetch_add(1, AtomicOrdering::SeqCst) == 0 {
                return Err(anyhow::anyhow!("disk full while removing nodes"));
            }
            Ok(SyncOutcome {
                files_removed: 2,
                ..Default::default()
            })
        });
        let incremental_paths = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
        let recorded = Arc::clone(&incremental_paths);
        let sync_fn: SyncFn = Arc::new(move |paths| {
            let mut calls = recorded.lock().unwrap();
            calls.push(paths);
            if calls.len() == 1 {
                return Err(anyhow::anyhow!("parse error while re-extracting"));
            }
            Ok(SyncOutcome::default())
        });
        let (outcome_tx, outcome_rx) = mpsc::channel();
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(20),
                inert_for_tests: true,
                sync_fn: Some(sync_fn),
                full_sync_fn: Some(full_sync_fn),
                on_sync_complete: Some(Arc::new(move |outcome| {
                    outcome_tx.send(outcome).unwrap();
                })),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        watcher.ingest_removed_dir_for_tests("src/feature");
        watcher.flush_for_tests();
        let outcome = outcome_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the owed full reconcile is retried");
        assert_eq!(outcome.files_removed, 2);
        assert_eq!(full_calls.load(AtomicOrdering::SeqCst), 2);
        assert!(incremental_paths.lock().unwrap().is_empty());

        watcher.ingest_event_for_tests("src/app.ts");
        watcher.flush_for_tests();
        outcome_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the failed batch is retried");
        assert_eq!(
            *incremental_paths.lock().unwrap(),
            vec![
                vec!["src/app.ts".to_string()],
                vec!["src/app.ts".to_string()]
            ]
        );
        assert!(watcher.pending_files().is_empty());
        watcher.stop();
    }

    /// Lock contention past the budget pauses auto-sync as RECOVERING rather
    /// than stopping it: changes are still collected, a FULL reconcile is
    /// retried on a slow cadence, and the one that commits restores health
    /// (upstream #1959).
    #[test]
    fn lock_contention_pauses_auto_sync_until_a_full_reconcile_commits() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-recover-lock");
        let held = Arc::new(AtomicBool::new(true));
        let full_calls = Arc::new(AtomicUsize::new(0));
        let full_held = Arc::clone(&held);
        let full_counter = Arc::clone(&full_calls);
        let full_sync_fn: FullSyncFn = Arc::new(move || {
            full_counter.fetch_add(1, AtomicOrdering::SeqCst);
            if full_held.load(AtomicOrdering::SeqCst) {
                return Err(anyhow::anyhow!("database is locked"));
            }
            Ok(SyncOutcome {
                files_reindexed: 2,
                ..Default::default()
            })
        });
        let held_for_sync = Arc::clone(&held);
        let sync_fn: SyncFn = Arc::new(move |_paths| {
            if held_for_sync.load(AtomicOrdering::SeqCst) {
                return Err(anyhow::anyhow!("database is locked"));
            }
            Ok(SyncOutcome::default())
        });
        let notices = Arc::new(Mutex::new(Vec::<String>::new()));
        let recorded = Arc::clone(&notices);
        let stops = Arc::new(AtomicUsize::new(0));
        let stop_counter = Arc::clone(&stops);
        let (outcome_tx, outcome_rx) = mpsc::channel();
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(20),
                inert_for_tests: true,
                sync_fn: Some(sync_fn),
                full_sync_fn: Some(full_sync_fn),
                lock_contention_budget: Duration::from_millis(1),
                lock_recovery_interval: Duration::from_millis(50),
                on_sync_error: Some(Arc::new(move |msg| recorded.lock().unwrap().push(msg))),
                on_degraded: Some(Arc::new(move |_| {
                    stop_counter.fetch_add(1, AtomicOrdering::SeqCst);
                })),
                on_sync_complete: Some(Arc::new(move |outcome| {
                    outcome_tx.send(outcome).unwrap();
                })),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(watch_health(dir.path()), Some(WatchHealth::Healthy));

        watcher.ingest_event_for_tests("src/app.ts");
        watcher.flush_for_tests();
        let mut recovering = false;
        for _ in 0..80 {
            if matches!(watcher.health(), WatchHealth::Recovering { .. }) {
                recovering = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(recovering, "contention must pause auto-sync as recovering");
        assert!(matches!(
            watch_health(dir.path()),
            Some(WatchHealth::Recovering { .. })
        ));
        assert!(watcher.is_degraded());
        assert_eq!(
            stops.load(AtomicOrdering::SeqCst),
            0,
            "recovering is not a stop"
        );
        assert!(
            notices.lock().unwrap()[0].contains("auto-sync paused"),
            "{:?}",
            notices.lock().unwrap()
        );
        watcher.ingest_event_for_tests("src/other.ts");
        // Free the lock only once the loop holds the edit. A recovery attempt
        // takes the pending batch when it starts, so if the lock is freed
        // while one is under way, its retry commits that batch without the
        // edit, and the edit is still pending after the commit awaited below.
        assert!(
            wait_until(|| watcher
                .pending_files()
                .iter()
                .any(|file| file.path == "src/other.ts")),
            "a paused watcher still collects changes"
        );

        held.store(false, AtomicOrdering::SeqCst);
        let outcome = outcome_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the full reconcile commits once the writer is gone");
        assert_eq!(outcome.files_reindexed, 2);
        assert_eq!(watcher.health(), WatchHealth::Healthy);
        assert_eq!(watch_health(dir.path()), Some(WatchHealth::Healthy));
        assert!(
            full_calls.load(AtomicOrdering::SeqCst) >= 1,
            "the recovery ran the full reconcile"
        );
        assert!(watcher.pending_files().is_empty());
        watcher.stop();
        assert_eq!(
            watch_health(dir.path()),
            None,
            "a stopped watcher is unregistered"
        );
    }

    /// A long foreground `index` holds the permanent index lock past a sync's
    /// bounded acquisition: that is contention to back off from, not a sync
    /// failure counted toward disabling auto-sync.
    #[test]
    fn an_index_lease_timeout_is_lock_contention() {
        let timed_out = codegraph_store::IndexLeaseError::TimedOut {
            path: std::path::PathBuf::from("/p/.codegraph/codegraph.lock"),
        };
        assert!(is_lock_contention(&anyhow::Error::new(
            codegraph_store::StoreError::Lease(timed_out)
        )));
        assert!(is_lock_contention(
            &anyhow::Error::new(codegraph_store::IndexLeaseError::TimedOut {
                path: std::path::PathBuf::from("/p/.codegraph/codegraph.lock"),
            })
            .context("opening the sync writer")
        ));
        assert!(!is_lock_contention(&anyhow::anyhow!(
            "schema version mismatch"
        )));
    }

    #[test]
    fn event_loop_disables_auto_sync_after_persistent_errors() {
        let _env = crate::test_env::env_guard();
        // #1127: an injected sync_fn that always fails with the SAME
        // non-contention error must, after MAX_CONSECUTIVE_SYNC_ERRORS flushes,
        // degrade the watcher with an actionable message and stop retrying.
        let dir = crate::sync::tests::TestDir::new("watch-loop-disable");
        let degrade_msgs = Arc::new(Mutex::new(Vec::<String>::new()));
        let dm = Arc::clone(&degrade_msgs);
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&attempts);
        let sync_fn: SyncFn = Arc::new(move |_paths| {
            counter.fetch_add(1, AtomicOrdering::SeqCst);
            Err(anyhow::anyhow!("schema version mismatch"))
        });
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(20),
                inert_for_tests: true,
                sync_fn: Some(sync_fn),
                on_degraded: Some(Arc::new(move |msg| dm.lock().unwrap().push(msg))),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        for i in 0..MAX_CONSECUTIVE_SYNC_ERRORS {
            watcher.ingest_event_for_tests(format!("src/app{i}.ts"));
            std::thread::sleep(Duration::from_millis(60));
        }
        let mut degraded = false;
        for _ in 0..40 {
            if watcher.is_degraded() {
                degraded = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        watcher.stop();

        assert!(degraded, "watcher must degrade after persistent failures");
        let msgs = degrade_msgs.lock().unwrap();
        assert_eq!(msgs.len(), 1, "on_degraded must fire exactly once");
        assert!(
            msgs[0].contains("schema version mismatch") && msgs[0].contains("codegraph sync"),
            "disable message must name the error and point at the fix: {}",
            msgs[0]
        );
    }

    #[test]
    fn maybe_deleted_source_tracks_builtin_language_table() {
        // A deleted file is "source" iff its extension maps to a builtin
        // language in `builtin_language_for_ext` (the single source of truth).
        // GDScript (`gd`) regression: the prior hardcoded SOURCE_EXTENSIONS list
        // omitted it, so a deleted `.gd` file was wrongly skipped on cleanup.
        assert!(
            maybe_deleted_source("foo.gd"),
            "gd is a builtin source language"
        );
        assert!(
            maybe_deleted_source("foo.ts"),
            "ts is a builtin source language"
        );
        assert!(
            !maybe_deleted_source("foo.unknownxyz"),
            "unknown extension is not a source language"
        );
        assert!(
            !maybe_deleted_source("README.md"),
            "md is not a builtin source language"
        );
    }

    #[test]
    fn collect_watch_dirs_prunes_ignored_subtrees() {
        let dir = crate::sync::tests::TestDir::new("watch-collect-dirs");
        let root = dir.path();
        // A realistic tree: source dirs to keep, and one TOP-LEVEL dir per ignore
        // family the WatchPolicy recognizes (node_modules / .venv / __pycache__ /
        // .git / .codegraph), each with a descendant that must also be excluded.
        // The policy's ignore rules anchor at the relative-path root, so a
        // top-level ignored dir prunes its whole subtree — that is exactly the
        // existing semantics we must honor (not extend) at watch-registration time.
        for keep in ["src", "src/inner", "lib"] {
            fs::create_dir_all(root.join(keep)).unwrap();
        }
        for ignored in [
            "node_modules/pkg",
            ".venv/lib/site-packages",
            "__pycache__/sub",
            ".git/objects",
            ".codegraph/cache",
        ] {
            fs::create_dir_all(root.join(ignored)).unwrap();
        }

        let policy = WatchPolicy::new(root);
        let dirs = collect_watch_dirs(root, &policy);

        let rels = |dirs: &[PathBuf]| -> Vec<String> {
            dirs.iter()
                .map(|d| {
                    d.strip_prefix(root)
                        .map(normalize_relative_for_test)
                        .unwrap_or_default()
                })
                .collect()
        };
        let got = rels(&dirs);

        // Root and every real source dir are watched.
        assert!(dirs.iter().any(|d| d == root), "root must be watched");
        for keep in ["src", "src/inner", "lib"] {
            assert!(got.contains(&keep.to_string()), "missing source dir {keep}");
        }
        // No ignored dir OR descendant survives — the walk never descended.
        for bad in [
            "node_modules",
            "node_modules/pkg",
            ".venv",
            ".venv/lib",
            ".venv/lib/site-packages",
            "__pycache__",
            "__pycache__/sub",
            ".git",
            ".git/objects",
            ".codegraph",
            ".codegraph/cache",
        ] {
            assert!(
                !got.contains(&bad.to_string()),
                "ignored subtree {bad} must be pruned, got {got:?}"
            );
        }
        // Deterministic: output is sorted.
        let mut sorted = dirs.clone();
        sorted.sort();
        assert_eq!(dirs, sorted, "collect_watch_dirs must be sorted");
    }

    #[test]
    fn native_recursive_backend_registers_only_the_root() {
        // Given: a backend whose OS watcher covers descendants natively.
        let dir = crate::sync::tests::TestDir::new("watch-native-targets");
        fs::create_dir_all(dir.path().join("src/nested")).unwrap();
        let policy = WatchPolicy::new(dir.path());

        // When: the initial watch targets are calculated.
        let targets = initial_watch_targets(WatchBackend::NativeRecursive, dir.path(), &policy);

        // Then: exactly one recursive root registration is selected.
        assert_eq!(
            targets,
            vec![(dir.path().to_path_buf(), RecursiveMode::Recursive)]
        );
    }

    #[test]
    fn per_dir_backend_registers_the_pruned_non_recursive_set() {
        // Given: retained source directories and an ignored subtree.
        let dir = crate::sync::tests::TestDir::new("watch-per-dir-targets");
        fs::create_dir_all(dir.path().join("src/nested")).unwrap();
        fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
        let policy = WatchPolicy::new(dir.path());

        // When: the initial watch targets are calculated.
        let targets = initial_watch_targets(WatchBackend::PerDirNonRecursive, dir.path(), &policy);

        // Then: every retained directory is non-recursive and ignored dirs are absent.
        assert_eq!(
            targets,
            vec![
                (dir.path().to_path_buf(), RecursiveMode::NonRecursive),
                (dir.path().join("src"), RecursiveMode::NonRecursive),
                (dir.path().join("src/nested"), RecursiveMode::NonRecursive),
            ]
        );
    }

    #[test]
    fn native_recursive_registration_does_not_top_up_new_directories() {
        // Given: a new directory under a native-recursive watch and an injected
        // registration callback that records every attempted `.watch()` call.
        let dir = crate::sync::tests::TestDir::new("watch-native-new-dir");
        let new_dir = dir.path().join("feature");
        fs::create_dir_all(new_dir.join("nested")).unwrap();
        let policy = WatchPolicy::new(dir.path());
        let mut registrations = Vec::new();

        // When: the create-event top-up path runs for the new directory.
        register_new_dirs_with(
            WatchBackend::NativeRecursive,
            &policy,
            &new_dir,
            |path, mode| registrations.push((path.to_path_buf(), mode)),
        );

        // Then: the native root watch grows by zero registrations.
        assert!(registrations.is_empty());
    }

    fn normalize_relative_for_test(relative: &Path) -> String {
        relative.to_string_lossy().replace('\\', "/")
    }

    #[test]
    fn collect_watch_dirs_prunes_nested_ignored_subtrees() {
        let dir = crate::sync::tests::TestDir::new("watch-collect-nested");
        let root = dir.path();
        // A project nested 3+ levels under root, with a `.pnpm`-style nested
        // node_modules tree. The whole nested ignore subtree (and its
        // descendants) must be pruned while real source dirs are kept.
        for keep in [
            "workspace/team/app/src",
            "workspace/team/app/src/components",
            "workspace/team/lib",
        ] {
            fs::create_dir_all(root.join(keep)).unwrap();
        }
        for ignored in [
            "workspace/team/app/node_modules/pkg",
            "workspace/team/app/node_modules/.pnpm/vue-demi@1/node_modules/vue-demi/bin",
            "workspace/team/app/src/.venv/lib",
        ] {
            fs::create_dir_all(root.join(ignored)).unwrap();
        }

        let policy = WatchPolicy::new(root);
        let dirs = collect_watch_dirs(root, &policy);
        let got: Vec<String> = dirs
            .iter()
            .filter_map(|d| d.strip_prefix(root).ok().map(normalize_relative_for_test))
            .collect();

        for keep in [
            "workspace/team/app/src",
            "workspace/team/app/src/components",
            "workspace/team/lib",
        ] {
            assert!(got.contains(&keep.to_string()), "missing source dir {keep}");
        }
        for bad in [
            "workspace/team/app/node_modules",
            "workspace/team/app/node_modules/pkg",
            "workspace/team/app/node_modules/.pnpm",
            "workspace/team/app/src/.venv",
            "workspace/team/app/src/.venv/lib",
        ] {
            assert!(
                !got.iter()
                    .any(|p| p == bad || p.starts_with(&format!("{bad}/"))),
                "nested ignored subtree {bad} must be pruned, got {got:?}"
            );
        }
    }

    #[test]
    fn collect_watch_dirs_honors_gitignore_pruning() {
        // `.generated/` is deliberately absent from the default ignores. This
        // proves the watch set is pruned by the SAME merged policy (not a second
        // hardcoded list), so project-specific ignores keep us out of generated
        // trees too.
        let dir = crate::sync::tests::TestDir::new("watch-collect-gitignore");
        let root = dir.path();
        fs::write(root.join(".gitignore"), ".generated/\n").unwrap();
        fs::create_dir_all(root.join("scenes")).unwrap();
        fs::create_dir_all(root.join(".generated/cache")).unwrap();

        let policy = WatchPolicy::new(root);
        let dirs = collect_watch_dirs(root, &policy);
        let got: Vec<String> = dirs
            .iter()
            .filter_map(|d| d.strip_prefix(root).ok().map(normalize_relative_for_test))
            .collect();

        assert!(got.contains(&"scenes".to_string()), "source dir kept");
        assert!(
            !got.iter().any(|p| p.starts_with(".generated")),
            ".generated subtree must be pruned via .gitignore, got {got:?}"
        );
    }

    #[test]
    fn editing_a_real_source_file_still_triggers_sync() {
        let _env = crate::test_env::env_guard();
        // End-to-end with a REAL notify watcher (inert_for_tests = false), proving
        // the per-dir NonRecursive registration still delivers source edits to the
        // sync pipeline. `sync_fn` is injected so no real index is needed.
        let dir = crate::sync::tests::TestDir::new("watch-real-sync");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src/app.ts"),
            "export function one() { return 1; }\n",
        )
        .unwrap();

        let synced = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
        let recorder = Arc::clone(&synced);
        let sync_fn: SyncFn = Arc::new(move |paths| {
            recorder.lock().unwrap().push(paths.clone());
            Ok(SyncOutcome {
                files_checked: paths.len(),
                files_reindexed: paths.len(),
                ..Default::default()
            })
        });

        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(50),
                sync_fn: Some(sync_fn),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        // Give the OS watch registration a moment, then edit the source file.
        std::thread::sleep(Duration::from_millis(150));
        fs::write(
            dir.path().join("src/app.ts"),
            "export function two() { return 2; }\n",
        )
        .unwrap();

        // Poll for the sync to land (debounce + OS delivery latency).
        let mut seen = false;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(50));
            if synced
                .lock()
                .unwrap()
                .iter()
                .any(|paths| paths.iter().any(|p| p == "src/app.ts"))
            {
                seen = true;
                break;
            }
        }
        watcher.stop();
        assert!(
            seen,
            "editing src/app.ts should trigger a sync of that path"
        );
    }

    /// W5-06: a control file a resolver reads is no source file, yet its
    /// event reaches the sync: a JS, C#, Rust or Dart control file and a
    /// Tauri marker by name; an input the index records (an `extends` target named
    /// like no control file) by its path, and a directory coming into a
    /// workspace glob's listing, as the watcher read them at start; and an
    /// input the rows come to record, as a sync reports them. JSON no reader
    /// reads, and a file in a listed folder, are not handed on.
    #[test]
    fn control_files_and_recorded_inputs_reach_the_sync_though_they_are_not_source() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-control-inputs");
        let write = |relative: &str, text: &str| {
            let path = dir.path().join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let initial = [
            (
                "package.json",
                "{\"name\":\"root\",\"workspaces\":[\"packages/*\"]}\n",
            ),
            (
                "tsconfig.json",
                "{\"extends\":\"./configs/base-settings.json\"}\n",
            ),
            ("packages/core/package.json", "{\"name\":\"@acme/core\"}\n"),
            ("src/main.ts", "export const one = 1;\n"),
        ];
        for (relative, text) in initial {
            write(relative, text);
        }
        for folder in ["App", "configs", "notes", "shared", "src-tauri"] {
            fs::create_dir_all(dir.path().join(folder)).unwrap();
        }
        let db = crate::sync::default_db_path(dir.path()).unwrap();
        crate::sync::sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path))
            .unwrap();

        let synced = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
        let recorder = Arc::clone(&synced);
        let sync_fn: SyncFn = Arc::new(move |paths| {
            let mut synced = recorder.lock().unwrap();
            synced.push(paths.clone());
            // Once the `extends` target is heard of, the rows a sync writes
            // come to record another input, and only it.
            let recorded = synced
                .iter()
                .flatten()
                .any(|path| path == "configs/base-settings.json")
                .then(|| crate::control_inputs::RecordedInputs {
                    paths: ["shared/settings.cfg".to_string()].into(),
                    member_listings: Default::default(),
                });
            Ok(SyncOutcome {
                files_checked: paths.len(),
                control_paths: recorded,
                ..Default::default()
            })
        });
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(50),
                sync_fn: Some(sync_fn),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();
        let reached = |path: &str| {
            for _ in 0..40 {
                std::thread::sleep(Duration::from_millis(50));
                if synced
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|paths| paths.iter().any(|p| p == path))
                {
                    return true;
                }
            }
            false
        };

        // Give the OS watch registration a moment.
        std::thread::sleep(Duration::from_millis(150));
        let mut missed = Vec::new();
        for (relative, text) in [
            (
                "package.json",
                "{\"name\":\"root\",\"workspaces\":[\"packages/*\",\"apps/*\"]}\n",
            ),
            (
                "tsconfig.json",
                "{\"extends\":\"./configs/base-settings.json\"}\n\n",
            ),
            ("App/App.csproj", "<Project Sdk=\"Microsoft.NET.Sdk\" />\n"),
            ("Cargo.toml", "[package]\nname = \"app\"\n"),
            ("src-tauri/tauri.conf.json", "{}\n"),
            ("packages/core/pubspec.yaml", "name: core\n"),
        ] {
            write(relative, text);
            if !reached(relative) {
                missed.push(relative.to_string());
            }
        }
        let staging = crate::sync::tests::TestDir::new("watch-control-inputs-staging");
        fs::create_dir_all(staging.path().join("ui")).unwrap();
        fs::write(
            staging.path().join("ui/package.json"),
            "{\"name\":\"@acme/ui\"}\n",
        )
        .unwrap();
        fs::rename(staging.path().join("ui"), dir.path().join("packages/ui")).unwrap();
        if !reached("packages/ui") {
            missed.push("packages/ui".to_string());
        }
        write("configs/base-settings.json", "{}\n");
        if !reached("configs/base-settings.json") {
            missed.push("configs/base-settings.json".to_string());
        }
        write("shared/settings.cfg", "shared\n");
        if !reached("shared/settings.cfg") {
            missed.push("shared/settings.cfg".to_string());
        }
        // What no reader reads, then a source file the batch must reach
        // after them.
        write("notes/settings.json", "{}\n");
        write("packages/readme.txt", "members\n");
        write("src/fence.ts", "export const fence = 1;\n");
        let fenced = reached("src/fence.ts");
        watcher.stop();
        let synced = synced.lock().unwrap().clone();
        assert!(missed.is_empty(), "missed {missed:?}: {synced:?}");
        assert!(fenced, "the fence should reach a sync: {synced:?}");
        for unread in ["notes/settings.json", "packages/readme.txt"] {
            assert!(
                !synced.iter().any(|paths| paths.iter().any(|p| p == unread)),
                "{unread} is not handed on: {synced:?}"
            );
        }
    }

    /// W4-LIQ-01: a Shopify theme marker is no source file here, yet its
    /// coming reaches the sync, which reclassifies the theme's JSON
    /// templates; other JSON beside it does not.
    #[test]
    fn a_shopify_theme_marker_reaches_the_sync_though_it_is_not_source() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-shopify-marker");
        fs::create_dir_all(dir.path().join("config")).unwrap();
        fs::create_dir_all(dir.path().join("templates")).unwrap();
        fs::write(dir.path().join("templates/product.json"), "{}").unwrap();

        let synced = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
        let recorder = Arc::clone(&synced);
        let sync_fn: SyncFn = Arc::new(move |paths| {
            recorder.lock().unwrap().push(paths.clone());
            Ok(SyncOutcome {
                files_checked: paths.len(),
                ..Default::default()
            })
        });
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(50),
                sync_fn: Some(sync_fn),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        // Give the OS watch registration a moment, then write the theme's
        // settings data (no marker) and its settings schema (a marker).
        std::thread::sleep(Duration::from_millis(150));
        fs::write(dir.path().join("config/settings_data.json"), "{}").unwrap();
        fs::write(dir.path().join("config/settings_schema.json"), "[]").unwrap();

        let mut seen = false;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(50));
            if synced
                .lock()
                .unwrap()
                .iter()
                .any(|paths| paths.iter().any(|p| p == "config/settings_schema.json"))
            {
                seen = true;
                break;
            }
        }
        watcher.stop();
        let synced = synced.lock().unwrap().clone();
        assert!(seen, "the marker should reach a sync: {synced:?}");
        assert!(
            !synced
                .iter()
                .any(|paths| paths.iter().any(|p| p == "config/settings_data.json")),
            "JSON that marks no theme is not handed on: {synced:?}"
        );
    }

    /// Upstream #848: a linked worktree nested in the project is no part of
    /// it, so the watcher watches nothing below it and an edit there reaches
    /// no sync, while one beside it does.
    #[test]
    fn an_edit_in_a_nested_linked_worktree_reaches_no_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-nested-worktree");
        fs::create_dir_all(dir.path().join("wt/src")).unwrap();
        fs::write(
            dir.path().join("wt/.git"),
            format!("gitdir: {}/.git/worktrees/wt\n", dir.path().display()),
        )
        .unwrap();
        fs::write(dir.path().join("wt/src/a.ts"), "export const a = 1;\n").unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/a.ts"), "export const a = 1;\n").unwrap();
        let (watcher, synced) = pointer_watcher(dir.path());

        std::thread::sleep(Duration::from_millis(150));
        fs::write(dir.path().join("wt/src/a.ts"), "export const a = 2;\n").unwrap();
        fs::write(dir.path().join("wt/src/b.ts"), "export const b = 2;\n").unwrap();
        std::thread::sleep(Duration::from_millis(150));
        fs::write(dir.path().join("src/a.ts"), "export const a = 2;\n").unwrap();
        let mut seen = false;
        for _ in 0..60 {
            if synced
                .lock()
                .unwrap()
                .iter()
                .any(|paths| paths.iter().any(|p| p == "src/a.ts"))
            {
                seen = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(200));
        watcher.stop();
        let synced = synced.lock().unwrap().clone();
        assert!(
            seen,
            "the edit beside the worktree reaches a sync: {synced:?}"
        );
        assert!(
            !synced
                .iter()
                .any(|paths| paths.iter().any(|p| p.starts_with("wt/"))),
            "no edit in the worktree reaches a sync: {synced:?}"
        );
    }

    /// Starts a watcher on `root` whose sync records the paths it is handed,
    /// with a wait for a path to reach one. It has handled its setup's events
    /// ([`fence_setup_events`]), with what it recorded until then cleared:
    /// FSEvents can report a file the setup wrote after the start.
    fn pointer_watcher(root: &Path) -> (ProjectWatcher, Arc<Mutex<Vec<Vec<String>>>>) {
        let (completed, on_sync_complete) = sync_completions();
        let synced = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
        let recorder = Arc::clone(&synced);
        let sync_fn: SyncFn = Arc::new(move |paths| {
            recorder.lock().unwrap().push(paths.clone());
            Ok(SyncOutcome {
                files_checked: paths.len(),
                ..Default::default()
            })
        });
        let watcher = ProjectWatcher::start(
            root,
            WatchOptions {
                debounce: Duration::from_millis(50),
                sync_fn: Some(sync_fn),
                on_sync_complete: Some(on_sync_complete),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();
        fence_setup_events(root, &completed);
        synced.lock().unwrap().clear();
        (watcher, synced)
    }

    /// Whether `file` reaches a sync `synced` records within three seconds.
    fn pointer_reaches_sync(synced: &Mutex<Vec<Vec<String>>>, file: &str) -> bool {
        for _ in 0..60 {
            if synced
                .lock()
                .unwrap()
                .iter()
                .any(|paths| paths.iter().any(|p| p == file))
            {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// Upstream #848: when only the `.git` pointer of a nested linked
    /// worktree goes, the folder is no worktree any more, though none of its
    /// files changed: the pointer reaches the sync, which reclassifies the
    /// folder's files, the watcher walks the folder's directories, and a file
    /// written there later reaches a sync.
    #[test]
    fn a_nested_worktree_whose_pointer_goes_is_watched_again() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-worktree-pointer-goes");
        fs::create_dir_all(dir.path().join("wt/src")).unwrap();
        fs::write(
            dir.path().join("wt/.git"),
            format!("gitdir: {}/.git/worktrees/wt\n", dir.path().display()),
        )
        .unwrap();
        fs::write(dir.path().join("wt/src/only.ts"), "export const o = 1;\n").unwrap();
        fs::write(dir.path().join("main.ts"), "export const m = 1;\n").unwrap();
        let (watcher, synced) = pointer_watcher(dir.path());

        std::thread::sleep(Duration::from_millis(150));
        fs::remove_file(dir.path().join("wt/.git")).unwrap();
        let pointer_seen = pointer_reaches_sync(&synced, "wt/.git");
        let walked = pointer_reaches_sync(&synced, "wt/src/only.ts");
        std::thread::sleep(Duration::from_millis(150));
        fs::write(dir.path().join("wt/src/later.ts"), "export const l = 1;\n").unwrap();
        let later_seen = pointer_reaches_sync(&synced, "wt/src/later.ts");
        watcher.stop();
        let synced = synced.lock().unwrap().clone();
        assert!(
            pointer_seen,
            "the removed pointer reaches a sync: {synced:?}"
        );
        assert!(walked, "the folder's files reach a sync: {synced:?}");
        assert!(
            later_seen,
            "a file written there later reaches a sync: {synced:?}"
        );
    }

    /// Upstream #848: a `.git` pointer naming a worktree written into a
    /// watched folder makes it a linked worktree, though none of its files
    /// changed: the pointer reaches the sync, which drops the folder's files,
    /// and an edit there afterwards reaches none.
    #[test]
    fn a_pointer_written_into_a_watched_folder_reaches_a_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-worktree-pointer-arrives");
        fs::create_dir_all(dir.path().join("wt/src")).unwrap();
        fs::write(dir.path().join("wt/src/a.ts"), "export const a = 1;\n").unwrap();
        fs::write(dir.path().join("main.ts"), "export const m = 1;\n").unwrap();
        let (watcher, synced) = pointer_watcher(dir.path());

        std::thread::sleep(Duration::from_millis(150));
        fs::write(
            dir.path().join("wt/.git"),
            format!("gitdir: {}/.git/worktrees/wt\n", dir.path().display()),
        )
        .unwrap();
        let pointer_seen = pointer_reaches_sync(&synced, "wt/.git");
        std::thread::sleep(Duration::from_millis(150));
        fs::write(dir.path().join("wt/src/a.ts"), "export const a = 2;\n").unwrap();
        std::thread::sleep(Duration::from_millis(150));
        fs::write(dir.path().join("main.ts"), "export const m = 2;\n").unwrap();
        let beside_seen = pointer_reaches_sync(&synced, "main.ts");
        watcher.stop();
        let synced = synced.lock().unwrap().clone();
        assert!(
            pointer_seen,
            "the written pointer reaches a sync: {synced:?}"
        );
        assert!(beside_seen, "an edit beside it reaches a sync: {synced:?}");
        assert!(
            !synced
                .iter()
                .any(|paths| paths.iter().any(|p| p == "wt/src/a.ts")),
            "no edit in the worktree reaches a sync: {synced:?}"
        );
    }

    /// Upstream #848: a nested linked worktree that arrives whole, its
    /// pointer in place, by itself or inside a folder that arrives, is
    /// watched for its `.git` alone, so the pointer's going later reaches a
    /// sync and the worktree's files with it; a `.git` directory made in a
    /// watched folder, an embedded clone, hands nothing on.
    #[test]
    fn a_nested_worktree_that_arrives_whole_is_watched_for_its_pointer() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-worktree-arrives-whole");
        let staging = dir.path().join(".codegraph-staging");
        for worktree in ["wt", "group/inner"] {
            fs::create_dir_all(staging.join(worktree).join("src")).unwrap();
            fs::write(
                staging.join(worktree).join(".git"),
                format!(
                    "gitdir: {}/.git/worktrees/{}\n",
                    dir.path().display(),
                    worktree.rsplit('/').next().unwrap()
                ),
            )
            .unwrap();
            fs::write(
                staging.join(worktree).join("src/only.ts"),
                "export const o = 1;\n",
            )
            .unwrap();
        }
        fs::create_dir_all(dir.path().join("vendored")).unwrap();
        fs::write(dir.path().join("vendored/lib.ts"), "export const v = 1;\n").unwrap();
        fs::write(dir.path().join("main.ts"), "export const m = 1;\n").unwrap();
        let (watcher, synced) = pointer_watcher(dir.path());

        std::thread::sleep(Duration::from_millis(150));
        fs::rename(staging.join("wt"), dir.path().join("wt")).unwrap();
        fs::rename(staging.join("group"), dir.path().join("group")).unwrap();
        fs::create_dir_all(dir.path().join("vendored/.git/objects")).unwrap();
        fs::write(dir.path().join("main.ts"), "export const m = 2;\n").unwrap();
        let arrival_handled = pointer_reaches_sync(&synced, "main.ts");
        std::thread::sleep(Duration::from_millis(150));
        fs::remove_file(dir.path().join("wt/.git")).unwrap();
        fs::remove_file(dir.path().join("group/inner/.git")).unwrap();
        let seen = [
            "wt/.git",
            "wt/src/only.ts",
            "group/inner/.git",
            "group/inner/src/only.ts",
        ]
        .map(|file| (file, pointer_reaches_sync(&synced, file)));
        watcher.stop();
        let synced = synced.lock().unwrap().clone();
        assert!(
            arrival_handled,
            "the edit beside it reaches a sync: {synced:?}"
        );
        for (file, reached) in seen {
            assert!(reached, "{file} reaches a sync: {synced:?}");
        }
        assert!(
            !synced
                .iter()
                .any(|paths| paths.iter().any(|p| p.starts_with("vendored/"))),
            "an embedded clone's `.git` hands nothing on: {synced:?}"
        );
    }

    /// OD-B17: the default `addons` is skipped only beside a `project.godot`,
    /// so once a Godot project's `project.godot` goes, the `addons/` beside
    /// it is first-party code: the watcher walks it, hands its files to the
    /// sync and watches it, so a file written there later reaches a sync.
    #[test]
    fn addons_is_watched_once_its_project_godot_goes() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-godot-addons");
        fs::write(dir.path().join("project.godot"), "config_version=5\n").unwrap();
        fs::create_dir_all(dir.path().join("addons/tool")).unwrap();
        fs::write(
            dir.path().join("addons/tool/plugin.ts"),
            "export const p = 1;\n",
        )
        .unwrap();
        fs::write(dir.path().join("main.ts"), "export const m = 1;\n").unwrap();

        let (watcher, synced) = pointer_watcher(dir.path());
        fs::write(
            dir.path().join("addons/tool/vendored.ts"),
            "export const v = 1;\n",
        )
        .unwrap();
        fs::remove_file(dir.path().join("project.godot")).unwrap();
        let removal_seen = pointer_reaches_sync(&synced, "project.godot");
        let walked = pointer_reaches_sync(&synced, "addons/tool/plugin.ts");
        std::thread::sleep(Duration::from_millis(150));
        fs::write(
            dir.path().join("addons/tool/later.ts"),
            "export const l = 1;\n",
        )
        .unwrap();
        let later_seen = pointer_reaches_sync(&synced, "addons/tool/later.ts");
        watcher.stop();
        let synced = synced.lock().unwrap().clone();
        assert!(
            removal_seen,
            "the removed project.godot reaches a sync: {synced:?}"
        );
        assert!(walked, "the folder's files reach a sync: {synced:?}");
        assert!(
            later_seen,
            "a file written there later reaches a sync: {synced:?}"
        );
    }

    /// W4-LIQ-01: a Shopify theme marker counts though ignored, so an ignored
    /// `config/` is still watched for one (itself, not below it, on
    /// per-directory backends), whether it exists at start or comes later,
    /// and its marker reaches the sync.
    #[test]
    fn an_ignored_shopify_marker_folder_is_watched_for_its_marker() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-shopify-ignored-marker");
        fs::write(dir.path().join(".gitignore"), "config/\n").unwrap();
        fs::create_dir_all(dir.path().join("config")).unwrap();
        fs::create_dir_all(dir.path().join("templates")).unwrap();
        fs::create_dir_all(dir.path().join("shop/templates")).unwrap();

        let synced = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
        let recorder = Arc::clone(&synced);
        let sync_fn: SyncFn = Arc::new(move |paths| {
            recorder.lock().unwrap().push(paths.clone());
            Ok(SyncOutcome {
                files_checked: paths.len(),
                ..Default::default()
            })
        });
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(50),
                sync_fn: Some(sync_fn),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();
        // Whether a batch after the first `since` names `path`.
        let reached = |path: &str, since: usize| {
            for _ in 0..40 {
                std::thread::sleep(Duration::from_millis(50));
                if synced
                    .lock()
                    .unwrap()
                    .iter()
                    .skip(since)
                    .any(|paths| paths.iter().any(|p| p == path))
                {
                    return true;
                }
            }
            false
        };
        let batches = || synced.lock().unwrap().len();

        // Give the OS watch registration a moment, then mark the root theme.
        std::thread::sleep(Duration::from_millis(150));
        fs::write(dir.path().join("config/settings_schema.json"), "[]").unwrap();
        let root_marker = reached("config/settings_schema.json", 0);
        // An ignored `config/` made after start is watched too.
        fs::create_dir_all(dir.path().join("shop/config")).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        fs::write(dir.path().join("shop/config/settings_schema.json"), "[]").unwrap();
        let folder_marker = reached("shop/config/settings_schema.json", 0);
        // A marker folder moved away, or removed whole, takes its marker with
        // it, though no event need name the marker.
        let since = batches();
        fs::rename(
            dir.path().join("shop/config"),
            dir.path().join("shop/config-old"),
        )
        .unwrap();
        let moved_away = reached("shop/config/settings_schema.json", since);
        let since = batches();
        fs::remove_dir_all(dir.path().join("config")).unwrap();
        let removed = reached("config/settings_schema.json", since);
        watcher.stop();
        let synced = synced.lock().unwrap().clone();
        assert!(
            root_marker,
            "the root theme's marker should reach a sync: {synced:?}"
        );
        assert!(
            folder_marker,
            "the folder theme's marker should reach a sync: {synced:?}"
        );
        assert!(
            moved_away,
            "a marker moved away with its folder should reach a sync: {synced:?}"
        );
        assert!(
            removed,
            "a marker removed with its folder should reach a sync: {synced:?}"
        );
    }

    #[test]
    fn newly_created_source_dir_is_watched_after_start() {
        let _env = crate::test_env::env_guard();
        // A directory created AFTER start must be picked up (Linux NonRecursive:
        // the event loop registers a watch on the create event) so edits inside
        // it sync without a server restart.
        let dir = crate::sync::tests::TestDir::new("watch-new-dir");
        fs::create_dir_all(dir.path().join("src")).unwrap();

        let synced = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
        let recorder = Arc::clone(&synced);
        let sync_fn: SyncFn = Arc::new(move |paths| {
            recorder.lock().unwrap().push(paths.clone());
            Ok(SyncOutcome {
                files_checked: paths.len(),
                files_reindexed: paths.len(),
                ..Default::default()
            })
        });

        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(50),
                sync_fn: Some(sync_fn),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        std::thread::sleep(Duration::from_millis(150));
        // Create a brand-new dir, let the create event register its watch, then
        // edit a file inside it.
        fs::create_dir_all(dir.path().join("feature")).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        fs::write(dir.path().join("feature/mod.ts"), "export const x = 1;\n").unwrap();

        let mut seen = false;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(50));
            if synced
                .lock()
                .unwrap()
                .iter()
                .any(|paths| paths.iter().any(|p| p == "feature/mod.ts"))
            {
                seen = true;
                break;
            }
        }
        watcher.stop();
        assert!(
            seen,
            "editing a file in a dir created after start should trigger a sync"
        );
    }

    // ---- #770: symlinked directories and file links -------------------------

    /// A plain temp directory for link targets: unlike `TestDir`, it holds no
    /// index namespace that a followed link would lead into.
    struct LinkTarget(PathBuf);

    impl LinkTarget {
        fn new(name: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "codegraph-link-target-{name}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for LinkTarget {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Create a symlink. Without the privilege (Windows) a local run skips the
    /// test, but CI must exercise it, so there a refusal fails loudly.
    fn symlink_at(target: &Path, at: &Path, dir: bool) -> bool {
        #[cfg(unix)]
        let made = {
            let _ = dir;
            std::os::unix::fs::symlink(target, at)
        };
        #[cfg(windows)]
        let made = if dir {
            std::os::windows::fs::symlink_dir(target, at)
        } else {
            std::os::windows::fs::symlink_file(target, at)
        };
        match made {
            Ok(()) => true,
            Err(error) if std::env::var_os("CI").is_some() => {
                panic!("CI must be able to create symlinks: {error}")
            }
            Err(_) => false,
        }
    }

    fn remove_symlink(at: &Path) {
        // A directory symlink is a directory entry on Windows, a file on Unix.
        if fs::remove_file(at).is_err() {
            fs::remove_dir(at).expect("remove symlink");
        }
    }

    fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
        for _ in 0..100 {
            std::thread::sleep(Duration::from_millis(50));
            if condition() {
                return true;
            }
        }
        false
    }

    type Recorded = Arc<Mutex<Vec<Vec<String>>>>;

    /// A real watcher whose syncs only record their paths and count full syncs.
    fn recording_watcher(root: &Path) -> (ProjectWatcher, Recorded, Arc<AtomicUsize>) {
        recording_watcher_with(root, WatchOptions::default())
    }

    /// [`recording_watcher`] over `options`, whose debounce and syncs it
    /// replaces.
    fn recording_watcher_with(
        root: &Path,
        options: WatchOptions,
    ) -> (ProjectWatcher, Recorded, Arc<AtomicUsize>) {
        let synced: Recorded = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&synced);
        let sync_fn: SyncFn = Arc::new(move |paths| {
            sink.lock().unwrap().push(paths);
            Ok(SyncOutcome::default())
        });
        let full = Arc::new(AtomicUsize::new(0));
        let full_counter = Arc::clone(&full);
        let full_sync_fn: FullSyncFn = Arc::new(move || {
            full_counter.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(SyncOutcome::default())
        });
        let watcher = ProjectWatcher::start(
            root,
            WatchOptions {
                debounce: Duration::from_millis(50),
                sync_fn: Some(sync_fn),
                full_sync_fn: Some(full_sync_fn),
                ..options
            },
        )
        .unwrap()
        .unwrap();
        // Native backends (FSEvents) need a moment before streams report.
        std::thread::sleep(Duration::from_millis(300));
        (watcher, synced, full)
    }

    fn saw_path(synced: &Recorded, wanted: &str) -> bool {
        synced
            .lock()
            .unwrap()
            .iter()
            .any(|paths| paths.iter().any(|path| path == wanted))
    }

    /// The file a fenced watcher writes at the project root first
    /// ([`fence_setup_events`]).
    const SETUP_FENCE: &str = "fence.ts";

    /// Every sync a watcher ran, scoped or full, by the paths that triggered
    /// it, with the `on_sync_complete` callback that records them.
    fn sync_completions() -> (Recorded, SyncCallback) {
        let completed: Recorded = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&completed);
        let callback: SyncCallback = Arc::new(move |outcome: SyncOutcome| {
            sink.lock().unwrap().push(outcome.trigger_paths);
        });
        (completed, callback)
    }

    /// Wait until a just-started watcher has handled every event the test's
    /// own setup caused, so that what it records afterwards is the test's
    /// doing alone: write [`SETUP_FENCE`] at the project root and wait for a
    /// sync, scoped or full, that it triggered. The setup's events still to
    /// come when the watcher started are ahead of the fence's in the stream
    /// that reports them, so by then the loop has synced them too: notify 9's
    /// FSEvents backend runs one stream for all of a watcher's watches and
    /// replays it from the event its first watch began at, and fseventsd can
    /// number an event well after it happened.
    fn fence_setup_events(root: &Path, completed: &Recorded) {
        fs::write(root.join(SETUP_FENCE), "export const fence = 1;\n").unwrap();
        let fenced = wait_until(|| saw_path(completed, SETUP_FENCE));
        assert!(
            fenced,
            "a sync handed on the setup fence: {:?}",
            completed.lock().unwrap()
        );
    }

    /// A [`recording_watcher_with`] that has handled its setup's events
    /// ([`fence_setup_events`]), with what it recorded until then cleared.
    fn fenced_recording_watcher(
        root: &Path,
        options: WatchOptions,
    ) -> (ProjectWatcher, Recorded, Arc<AtomicUsize>) {
        let (completed, on_sync_complete) = sync_completions();
        let (watcher, synced, full) = recording_watcher_with(
            root,
            WatchOptions {
                on_sync_complete: Some(on_sync_complete),
                ..options
            },
        );
        fence_setup_events(root, &completed);
        synced.lock().unwrap().clear();
        full.store(0, AtomicOrdering::SeqCst);
        (watcher, synced, full)
    }

    #[test]
    fn symlink_supplemental_watches_keep_the_first_256_in_logical_order() {
        let links = (0..300)
            .rev()
            .map(|n| (format!("l{n:03}"), PathBuf::from(format!("/t/{n}"))))
            .collect::<Vec<_>>();
        let (selected, truncated) = supplemental_watches(&links);
        assert!(truncated);
        assert_eq!(selected.len(), MAX_SUPPLEMENTAL_WATCHES);
        assert_eq!(selected.first().unwrap().0, "l000");
        assert_eq!(selected.last().unwrap().0, "l255");
        let (few, truncated) = supplemental_watches(&links[..3]);
        assert!(!truncated);
        assert_eq!(
            few.iter().map(|(dir, _)| dir.as_str()).collect::<Vec<_>>(),
            vec!["l297", "l298", "l299"]
        );
    }

    #[test]
    fn symlink_event_paths_map_back_through_the_longest_canonical_target() {
        let root = Path::new("/proj");
        let supplemental = vec![
            ("ext".to_string(), PathBuf::from("/real/lib")),
            ("ext/inner".to_string(), PathBuf::from("/real/lib/deep")),
            ("other".to_string(), PathBuf::from("/elsewhere")),
        ];
        assert_eq!(
            logical_event_path(Path::new("/real/lib/a.ts"), root, &supplemental),
            PathBuf::from("/proj/ext/a.ts")
        );
        assert_eq!(
            logical_event_path(Path::new("/real/lib/deep/b.ts"), root, &supplemental),
            PathBuf::from("/proj/ext/inner/b.ts")
        );
        assert_eq!(
            logical_event_path(Path::new("/proj/src/c.ts"), root, &supplemental),
            PathBuf::from("/proj/src/c.ts"),
            "a path no supplemental watch covers is unchanged"
        );
        assert_eq!(
            logical_event_path(Path::new("/real/library/d.ts"), root, &supplemental),
            PathBuf::from("/real/library/d.ts"),
            "a prefix must end on a path component"
        );
    }

    #[test]
    fn symlink_relink_plan_rewatches_every_link_reached_directory() {
        let old = ["kept", "gone"].map(String::from).into_iter().collect();
        let new = ["kept", "added"].map(String::from).into_iter().collect();
        let (unwatch, watch) = relink_plan(&old, &new);
        assert_eq!(unwatch, vec!["gone".to_string(), "kept".to_string()]);
        assert_eq!(
            watch,
            vec!["added".to_string(), "kept".to_string()],
            "an unchanged logical path is re-watched: its link may now resolve elsewhere"
        );
    }

    #[test]
    fn symlink_vanished_known_directory_is_a_removal_whatever_the_hint() {
        let known = ["lib".to_string()].into_iter().collect::<BTreeSet<_>>();
        assert_eq!(
            effective_removal(RemovalHint::None, "lib", &known, false),
            RemovalHint::Directory,
            "inotify reports a deleted symlink as a file removal"
        );
        assert_eq!(
            effective_removal(RemovalHint::None, "lib", &known, true),
            RemovalHint::None
        );
        assert_eq!(
            effective_removal(RemovalHint::None, "a.ts", &known, false),
            RemovalHint::None
        );
        assert_eq!(
            effective_removal(RemovalHint::Ambiguous, "lib", &known, true),
            RemovalHint::Ambiguous
        );
    }

    /// The scan alone decides which links the index follows; the watcher only
    /// narrows that set with its stricter policy and never adds to it.
    #[test]
    fn symlink_link_state_follows_the_scan_and_never_widens_it() {
        let dir = crate::sync::tests::TestDir::new("watch-symlink-parity");
        let outside = LinkTarget::new("parity");
        fs::create_dir_all(outside.0.join("sub")).unwrap();
        fs::write(outside.0.join("sub/o.ts"), "export const o = 1;\n").unwrap();
        fs::create_dir_all(dir.path().join(".cache")).unwrap();
        fs::write(dir.path().join(".cache/c.ts"), "export const c = 1;\n").unwrap();
        fs::create_dir_all(dir.path().join(".codegraph-sources")).unwrap();
        fs::write(
            dir.path().join(".codegraph-sources/s.ts"),
            "export const s = 1;\n",
        )
        .unwrap();
        if !symlink_at(&dir.path().join(".cache"), &dir.path().join("l"), true)
            || !symlink_at(
                &dir.path().join(".codegraph-sources"),
                &dir.path().join("cs"),
                true,
            )
            || !symlink_at(&outside.0, &dir.path().join("ext"), true)
        {
            return;
        }
        let paths = crate::sync::index_paths(dir.path()).unwrap();
        let policy = WatchPolicy::new(dir.path());
        let state = LinkState::load(dir.path(), &paths, &policy);
        assert_eq!(
            state.link_paths,
            ["ext".to_string()].into_iter().collect(),
            "the real `.cache` and `.codegraph-sources` win, so `l` and `cs` are not followed"
        );
        assert_eq!(
            state.watched_dirs,
            ["ext".to_string(), "ext/sub".to_string()]
                .into_iter()
                .collect()
        );
        assert_eq!(state.dir_links.len(), 1);
    }

    /// The watcher handles the setup's own events first: otherwise a late
    /// report of writing `x.ts` or of creating the link could sync `ext/x.ts`
    /// before the edit, or fold the edit into a full sync.
    #[test]
    fn symlink_edit_inside_a_linked_directory_syncs_its_logical_path() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-symlink-edit");
        let outside = LinkTarget::new("edit");
        fs::write(outside.0.join("x.ts"), "export const x = 1;\n").unwrap();
        if !symlink_at(&outside.0, &dir.path().join("ext"), true) {
            return;
        }
        let (watcher, synced, full) = fenced_recording_watcher(dir.path(), WatchOptions::default());
        fs::write(outside.0.join("x.ts"), "export const x = 2;\n").unwrap();
        let seen = wait_until(|| saw_path(&synced, "ext/x.ts"));
        watcher.stop();
        assert!(
            seen,
            "an edit behind a followed link syncs its logical path: scoped {:?}, full syncs {}",
            synced.lock().unwrap(),
            full.load(AtomicOrdering::SeqCst)
        );
    }

    type Scans = Arc<AtomicUsize>;

    /// A real watcher in observe-only mode: what it reports, and how often it
    /// asked for a scan.
    fn observing_watcher(root: &Path) -> (ProjectWatcher, Recorded, Scans) {
        observing_watcher_with(root, WatchOptions::default())
    }

    /// [`observing_watcher`] over `options`, whose debounce it replaces.
    fn observing_watcher_with(
        root: &Path,
        options: WatchOptions,
    ) -> (ProjectWatcher, Recorded, Scans) {
        let seen: Recorded = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let scans = Arc::new(AtomicUsize::new(0));
        let scan_counter = Arc::clone(&scans);
        let watcher = ProjectWatcher::start(
            root,
            WatchOptions {
                debounce: Duration::from_millis(50),
                ..options
            }
            .observe_only(
                move |paths| sink.lock().unwrap().push(paths),
                move || {
                    scan_counter.fetch_add(1, AtomicOrdering::SeqCst);
                },
            ),
        )
        .unwrap()
        .unwrap();
        // Native backends (FSEvents) need a moment before streams report.
        std::thread::sleep(Duration::from_millis(300));
        (watcher, seen, scans)
    }

    /// An [`observing_watcher`] that has handled its setup's events
    /// ([`fence_setup_events`]), with what it reported until then cleared.
    fn fenced_observing_watcher(root: &Path) -> (ProjectWatcher, Recorded, Scans) {
        let (completed, on_sync_complete) = sync_completions();
        let (watcher, seen, scans) = observing_watcher_with(
            root,
            WatchOptions {
                on_sync_complete: Some(on_sync_complete),
                ..WatchOptions::default()
            },
        );
        fence_setup_events(root, &completed);
        seen.lock().unwrap().clear();
        scans.store(0, AtomicOrdering::SeqCst);
        (watcher, seen, scans)
    }

    #[test]
    fn observe_only_reports_an_edit_by_its_root_relative_path_and_writes_nothing() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-observe-edit");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/a.ts"), "export const a = 1;\n").unwrap();
        // Every byte of the index namespace, so a write anywhere in it shows.
        let snapshot = |root: &Path| -> Vec<(String, Vec<u8>)> {
            let mut files: Vec<(String, Vec<u8>)> = fs::read_dir(root.join(".codegraph"))
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.path().is_file())
                .map(|e| {
                    (
                        e.file_name().to_string_lossy().into_owned(),
                        fs::read(e.path()).unwrap(),
                    )
                })
                .collect();
            files.sort();
            files
        };
        let before = snapshot(dir.path());
        let (watcher, seen, scans) = observing_watcher(dir.path());
        fs::write(dir.path().join("src/a.ts"), "export const a = 2;\n").unwrap();
        let reported = wait_until(|| saw_path(&seen, "src/a.ts"));
        watcher.stop();
        assert!(reported, "an edit is reported by its root-relative path");
        assert_eq!(
            scans.load(AtomicOrdering::SeqCst),
            0,
            "a file edit needs no scan"
        );
        // The default sync closures would have indexed the edit.
        assert_eq!(
            snapshot(dir.path()),
            before,
            "an observing watcher never writes the index"
        );
    }

    /// Fenced like [`symlink_edit_inside_a_linked_directory_syncs_its_logical_path`]:
    /// a late report of the setup could report `ext/x.ts` before the edit,
    /// or fold the edit into a scan.
    #[test]
    fn symlink_edit_is_observed_by_its_logical_path_without_a_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-observe-link");
        let outside = LinkTarget::new("observe");
        fs::write(outside.0.join("x.ts"), "export const x = 1;\n").unwrap();
        if !symlink_at(&outside.0, &dir.path().join("ext"), true) {
            return;
        }
        let (watcher, seen, scans) = fenced_observing_watcher(dir.path());
        fs::write(outside.0.join("x.ts"), "export const x = 2;\n").unwrap();
        let reported = wait_until(|| saw_path(&seen, "ext/x.ts"));
        watcher.stop();
        assert!(
            reported,
            "the logical path is reported, not the link target: reported {:?}, scans {}",
            seen.lock().unwrap(),
            scans.load(AtomicOrdering::SeqCst)
        );
    }

    #[test]
    fn observe_only_asks_for_a_scan_when_an_ancestor_directory_goes() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-observe-remove");
        fs::create_dir_all(dir.path().join("pkg/inner")).unwrap();
        fs::write(dir.path().join("pkg/inner/a.ts"), "export const a = 1;\n").unwrap();
        let (watcher, _, scans) = observing_watcher(dir.path());
        fs::remove_dir_all(dir.path().join("pkg")).unwrap();
        let removed = wait_until(|| scans.load(AtomicOrdering::SeqCst) >= 1);
        let before_rename = scans.load(AtomicOrdering::SeqCst);
        fs::create_dir_all(dir.path().join("lib/deep")).unwrap();
        fs::write(dir.path().join("lib/deep/b.ts"), "export const b = 1;\n").unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let settled = scans.load(AtomicOrdering::SeqCst);
        fs::rename(dir.path().join("lib"), dir.path().join("lib2")).unwrap();
        let renamed = wait_until(|| scans.load(AtomicOrdering::SeqCst) > settled);
        watcher.stop();
        assert!(
            removed,
            "removing an ancestor of watched files asks for a scan"
        );
        assert!(before_rename >= 1);
        assert!(renamed, "renaming an ancestor directory asks for a scan");
    }

    /// Fenced like [`symlink_edit_inside_a_linked_directory_syncs_its_logical_path`]:
    /// a late report of writing `a.ts` would sync both paths before the edit,
    /// and one of creating `src` or the link could fold the edit into a full
    /// sync.
    #[test]
    fn symlink_alias_is_reindexed_with_its_target() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-symlink-alias");
        fs::create_dir_all(dir.path().join("src/real")).unwrap();
        fs::write(dir.path().join("src/real/a.ts"), "export const a = 1;\n").unwrap();
        if !symlink_at(
            &dir.path().join("src/real/a.ts"),
            &dir.path().join("src/afile.ts"),
            false,
        ) {
            return;
        }
        let (watcher, synced, full) = fenced_recording_watcher(dir.path(), WatchOptions::default());
        fs::write(dir.path().join("src/real/a.ts"), "export const a = 2;\n").unwrap();
        let seen =
            wait_until(|| saw_path(&synced, "src/real/a.ts") && saw_path(&synced, "src/afile.ts"));
        watcher.stop();
        assert!(
            seen,
            "a file link is re-indexed with the file it aliases: scoped {:?}, full syncs {}",
            synced.lock().unwrap(),
            full.load(AtomicOrdering::SeqCst)
        );
    }

    #[test]
    fn symlink_creation_retarget_and_removal_each_schedule_a_full_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-symlink-topology");
        let first = LinkTarget::new("topology-first");
        let second = LinkTarget::new("topology-second");
        fs::write(dir.path().join("app.ts"), "export const app = 1;\n").unwrap();
        fs::write(first.0.join("x.ts"), "export const x = 1;\n").unwrap();
        fs::write(second.0.join("y.ts"), "export const y = 1;\n").unwrap();
        let (watcher, synced, full) = recording_watcher(dir.path());
        let link = dir.path().join("lib");

        if !symlink_at(&first.0, &link, true) {
            watcher.stop();
            return;
        }
        let created = wait_until(|| full.load(AtomicOrdering::SeqCst) >= 1);
        std::thread::sleep(Duration::from_millis(300));
        fs::write(first.0.join("x.ts"), "export const x = 2;\n").unwrap();
        let watched_first = wait_until(|| saw_path(&synced, "lib/x.ts"));

        let before_retarget = full.load(AtomicOrdering::SeqCst);
        remove_symlink(&link);
        assert!(symlink_at(&second.0, &link, true));
        let retargeted = wait_until(|| full.load(AtomicOrdering::SeqCst) > before_retarget);
        std::thread::sleep(Duration::from_millis(300));
        fs::write(second.0.join("y.ts"), "export const y = 2;\n").unwrap();
        let watched_second = wait_until(|| saw_path(&synced, "lib/y.ts"));

        let before_removal = full.load(AtomicOrdering::SeqCst);
        remove_symlink(&link);
        let removed = wait_until(|| full.load(AtomicOrdering::SeqCst) > before_removal);
        watcher.stop();

        assert!(created, "creating a directory link schedules a full sync");
        assert!(watched_first, "the new link's target is watched");
        assert!(retargeted, "retargeting a link schedules a full sync");
        assert!(
            watched_second,
            "the retargeted link resolves to its new target"
        );
        assert!(removed, "removing a link schedules a full sync");
    }

    #[test]
    fn symlink_cap_warning_is_given_once_per_watcher() {
        let mut warned = false;
        assert!(supplemental_cap_warning(false, &mut warned).is_none());
        assert!(supplemental_cap_warning(true, &mut warned).is_some());
        assert!(supplemental_cap_warning(true, &mut warned).is_none());
        // A watcher that warned at startup never warns again in its loop.
        let mut warned_at_startup = true;
        assert!(supplemental_cap_warning(true, &mut warned_at_startup).is_none());
    }

    /// A real directory moved in with a link (and sources) inside adds no
    /// pending file of its own; the full sync it owes must still run.
    #[test]
    fn symlink_moved_in_directory_holding_a_link_schedules_a_full_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-symlink-moved-in");
        let staging = LinkTarget::new("moved-in-staging");
        let target = LinkTarget::new("moved-in-target");
        fs::write(target.0.join("t.ts"), "export const t = 1;\n").unwrap();
        fs::create_dir_all(staging.0.join("pkg")).unwrap();
        fs::write(staging.0.join("pkg/a.ts"), "export const a = 1;\n").unwrap();
        if !symlink_at(&target.0, &staging.0.join("pkg/linked"), true) {
            return;
        }
        let (watcher, _, full) = recording_watcher(dir.path());
        fs::rename(staging.0.join("pkg"), dir.path().join("pkg")).unwrap();
        let scheduled = wait_until(|| full.load(AtomicOrdering::SeqCst) >= 1);
        watcher.stop();
        assert!(
            scheduled,
            "a moved-in directory holding a link schedules a full sync"
        );
    }

    /// W7-24a1: an ohpm manifest moved into the project with its directory
    /// sends no event of its own, yet the JavaScript kind's walk reads every
    /// one, at any depth: the watcher hands each to the sync, and no other
    /// file the directory brings for it.
    #[test]
    fn w724a1_ohpm_manifests_moved_in_with_their_directory_reach_the_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-ohpm-moved-in");
        fs::create_dir_all(dir.path().join("feature")).unwrap();
        let staging = crate::sync::tests::TestDir::new("watch-ohpm-moved-in-staging");
        for (relative, text) in [
            ("goods/oh-package.json5", "{ \"dependencies\": {} }\n"),
            ("goods/nested/deep/oh-package.json5", "{}\n"),
            ("goods/nested/notes.json5", "{}\n"),
        ] {
            let path = staging.path().join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let (watcher, synced, _) = recording_watcher(dir.path());
        fs::rename(
            staging.path().join("goods"),
            dir.path().join("feature/goods"),
        )
        .unwrap();
        let reached = wait_until(|| {
            saw_path(&synced, "feature/goods/oh-package.json5")
                && saw_path(&synced, "feature/goods/nested/deep/oh-package.json5")
        });
        // A fence written after the move, which every earlier event precedes.
        fs::write(dir.path().join("fence.ets"), "export const f = 1;\n").unwrap();
        let fenced = wait_until(|| saw_path(&synced, "fence.ets"));
        watcher.stop();
        assert!(reached, "{:?}", synced.lock().unwrap());
        assert!(fenced, "{:?}", synced.lock().unwrap());
        assert!(
            !saw_path(&synced, "feature/goods/nested/notes.json5"),
            "{:?}",
            synced.lock().unwrap()
        );
    }

    /// Fenced like [`symlink_edit_inside_a_linked_directory_syncs_its_logical_path`]:
    /// a late report of creating `src` or the link could run the full sync
    /// before the target changes.
    #[test]
    fn symlink_file_target_turning_into_a_directory_schedules_a_full_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-symlink-retype");
        fs::create_dir_all(dir.path().join("src/real")).unwrap();
        fs::write(dir.path().join("src/real/a.ts"), "export const a = 1;\n").unwrap();
        if !symlink_at(
            &dir.path().join("src/real/a.ts"),
            &dir.path().join("src/afile.ts"),
            false,
        ) {
            return;
        }
        let (watcher, _, full) = fenced_recording_watcher(dir.path(), WatchOptions::default());
        fs::remove_file(dir.path().join("src/real/a.ts")).unwrap();
        fs::create_dir_all(dir.path().join("src/real/a.ts")).unwrap();
        fs::write(
            dir.path().join("src/real/a.ts/inner.ts"),
            "export const i = 1;\n",
        )
        .unwrap();
        let scheduled = wait_until(|| full.load(AtomicOrdering::SeqCst) >= 1);
        watcher.stop();
        assert!(
            scheduled,
            "a file link whose target became a directory now reaches a tree the scan follows"
        );
    }

    // ---- lost events (upstream #1397, #2025; sunerpy/codegraph-rust#269) ----

    /// What an injected watcher's syncs did: every incremental batch, and one
    /// channel message per full sync.
    struct SyncLog {
        incremental: Recorded,
        full: mpsc::Receiver<()>,
    }

    /// An inert watcher whose syncs only record what they were asked to do. The
    /// full sync runs `full_sync` first, so a test can fail or hold it.
    fn logging_watcher(
        root: &Path,
        options: WatchOptions,
        full_sync: impl Fn() -> Result<()> + Send + Sync + 'static,
    ) -> (ProjectWatcher, SyncLog) {
        let incremental: Recorded = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&incremental);
        let sync_fn: SyncFn = Arc::new(move |paths| {
            sink.lock().unwrap().push(paths);
            Ok(SyncOutcome::default())
        });
        let (full_tx, full) = mpsc::channel();
        let full_sync_fn: FullSyncFn = Arc::new(move || {
            full_sync()?;
            let _ = full_tx.send(());
            Ok(SyncOutcome::default())
        });
        let watcher = ProjectWatcher::start(
            root,
            WatchOptions {
                inert_for_tests: true,
                sync_fn: Some(sync_fn),
                full_sync_fn: Some(full_sync_fn),
                drift_sentinel: None,
                ..options
            },
        )
        .unwrap()
        .unwrap();
        (watcher, SyncLog { incremental, full })
    }

    fn quiet_options() -> WatchOptions {
        WatchOptions {
            debounce: Duration::from_secs(30),
            ..WatchOptions::default()
        }
    }

    #[test]
    fn rescan_flag_forces_full_sync() {
        use notify::event::{Flag, ModifyKind};
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-rescan-flag");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let (watcher, log) = logging_watcher(dir.path(), quiet_options(), || Ok(()));

        // inotify reports a queue overflow as a path-less `Other` event flagged
        // Rescan; FSEvents flags a dropped stream the same way, with a path.
        watcher
            .ingest_notify_event_for_tests(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
        watcher.flush_for_tests();
        log.full
            .recv_timeout(Duration::from_secs(2))
            .expect("an overflow schedules a full sync");
        watcher.ingest_notify_event_for_tests(Ok(Event::new(EventKind::Modify(ModifyKind::Any))
            .add_path(PathBuf::from("src/app.ts"))
            .set_flag(Flag::Rescan)));
        watcher.flush_for_tests();
        log.full
            .recv_timeout(Duration::from_secs(2))
            .expect("a Rescan flag on a named path also schedules a full sync");
        watcher.stop();

        assert!(
            log.incremental.lock().unwrap().is_empty(),
            "a possible event loss never takes the path-scoped sync"
        );
    }

    #[test]
    fn empty_path_event_forces_full_sync() {
        use notify::event::{CreateKind, ModifyKind};
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-empty-path");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let (watcher, log) = logging_watcher(dir.path(), quiet_options(), || Ok(()));

        // An open or a read names no change and still never reaches the loop.
        watcher.ingest_notify_event_for_tests(Ok(Event::new(EventKind::Access(AccessKind::Open(
            AccessMode::Any,
        )))));
        watcher.flush_for_tests();
        assert!(log.full.try_recv().is_err(), "an open schedules nothing");

        // A change the backend could not attribute to any path (libuv's
        // `filename == null`) can only be found by a full scan.
        for kind in [
            EventKind::Modify(ModifyKind::Any),
            EventKind::Create(CreateKind::Any),
        ] {
            watcher.ingest_notify_event_for_tests(Ok(Event::new(kind)));
            watcher.flush_for_tests();
            log.full
                .recv_timeout(Duration::from_secs(2))
                .unwrap_or_else(|_| panic!("a path-less {kind:?} schedules a full sync"));
        }
        watcher.stop();
        assert!(log.incremental.lock().unwrap().is_empty());
    }

    #[test]
    fn burst_over_500_paths_forces_full_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-burst-ceiling");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        // The full sync is held until the test lets it commit, so the health
        // while it runs is observable.
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Mutex::new(release_rx);
        let full_started = Arc::new(AtomicUsize::new(0));
        let started = Arc::clone(&full_started);
        let (watcher, log) = logging_watcher(dir.path(), quiet_options(), move || {
            started.fetch_add(1, AtomicOrdering::SeqCst);
            release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .map_err(|_| anyhow::anyhow!("test never released the sync"))
        });

        // At the ceiling the burst is still synced path by path...
        for n in 0..SCOPED_SYNC_MAX_PENDING {
            watcher.ingest_event_for_tests(format!("src/f{n:04}.ts"));
        }
        watcher.flush_for_tests();
        let deadline = Instant::now() + Duration::from_secs(2);
        while log.incremental.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        {
            let batches = log.incremental.lock().unwrap();
            assert_eq!(batches.len(), 1, "one scoped sync at the ceiling");
            assert_eq!(batches[0].len(), SCOPED_SYNC_MAX_PENDING);
        }
        assert!(log.full.try_recv().is_err());

        assert_eq!(watcher.health(), WatchHealth::Healthy);

        // ...and one path more makes it one full sync instead, during which the
        // watcher reports RECOVERING: such a burst may have lost events too.
        for n in 0..=SCOPED_SYNC_MAX_PENDING {
            watcher.ingest_event_for_tests(format!("src/g{n:04}.ts"));
        }
        watcher.flush_for_tests();
        assert!(
            wait_until(|| full_started.load(AtomicOrdering::SeqCst) == 1),
            "a burst past the ceiling runs a full sync"
        );
        match watcher.health() {
            WatchHealth::Recovering { reason } => assert!(
                reason.contains("events may have been lost")
                    && reason.contains(&format!("{} paths", SCOPED_SYNC_MAX_PENDING + 1)),
                "the reason names the burst: {reason}"
            ),
            other => panic!("RECOVERING while the burst is reconciled, got {other:?}"),
        }
        release_tx.send(()).unwrap();
        log.full
            .recv_timeout(Duration::from_secs(2))
            .expect("the full sync commits");
        let healthy = wait_until(|| watcher.health() == WatchHealth::Healthy);
        watcher.stop();
        assert!(healthy, "the committed full sync ends the recovery");
        assert_eq!(
            log.incremental.lock().unwrap().len(),
            1,
            "the burst past the ceiling never takes the path-scoped sync"
        );
    }

    #[test]
    fn lost_events_report_recovering_until_committed() {
        use notify::event::Flag;
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-lost-recovering");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        // The first full sync fails; the retry is held until the test lets it
        // commit, so the health in between is observable.
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempt_counter = Arc::clone(&attempts);
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Mutex::new(release_rx);
        let (watcher, log) = logging_watcher(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(20),
                ..WatchOptions::default()
            },
            move || {
                if attempt_counter.fetch_add(1, AtomicOrdering::SeqCst) == 0 {
                    anyhow::bail!("disk unavailable");
                }
                release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10))
                    .map_err(|_| anyhow::anyhow!("test never released the sync"))
            },
        );
        assert_eq!(watcher.health(), WatchHealth::Healthy);

        watcher
            .ingest_notify_event_for_tests(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
        let recovering = wait_until(|| attempts.load(AtomicOrdering::SeqCst) >= 2);
        assert!(recovering, "the failed full sync is retried");
        match watcher.health() {
            WatchHealth::Recovering { reason } => assert!(
                reason.contains("events may have been lost"),
                "the reason names the cause: {reason}"
            ),
            other => panic!("RECOVERING until a full sync commits, got {other:?}"),
        }

        release_tx.send(()).unwrap();
        log.full
            .recv_timeout(Duration::from_secs(2))
            .expect("the retried full sync commits");
        let healthy = wait_until(|| watcher.health() == WatchHealth::Healthy);
        watcher.stop();
        assert!(healthy, "a committed full sync ends the recovery");
    }

    #[test]
    fn sentinel_drift_triggers_full_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-sentinel-drift");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let checks = Arc::new(AtomicUsize::new(0));
        let check_counter = Arc::clone(&checks);
        let drift_check_fn: DriftCheckFn = Arc::new(move || {
            // Only the second check finds drift: the first proves a clean check
            // schedules nothing.
            Ok((check_counter.fetch_add(1, AtomicOrdering::SeqCst) == 1)
                .then(|| "1 added path the watcher never reported".to_string()))
        });
        let incremental: Recorded = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&incremental);
        let (full_tx, full_rx) = mpsc::channel();
        let full_checks = Arc::clone(&checks);
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(20),
                inert_for_tests: true,
                sync_fn: Some(Arc::new(move |paths| {
                    sink.lock().unwrap().push(paths);
                    Ok(SyncOutcome::default())
                })),
                full_sync_fn: Some(Arc::new(move || {
                    let _ = full_tx.send(full_checks.load(AtomicOrdering::SeqCst));
                    Ok(SyncOutcome::default())
                })),
                drift_sentinel: Some(Duration::from_millis(30)),
                drift_check_fn: Some(drift_check_fn),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        let checks_before_sync = full_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("drift found by the sentinel schedules a full sync");
        assert_eq!(
            checks_before_sync, 2,
            "the full sync follows the check that found drift, not the clean one"
        );
        let checked_again = wait_until(|| checks.load(AtomicOrdering::SeqCst) >= 4);
        let healthy = watcher.health() == WatchHealth::Healthy;
        watcher.stop();
        assert!(checked_again, "the sentinel keeps checking while idle");
        assert!(healthy, "the committed full sync ends the recovery");
        assert!(full_rx.try_recv().is_err(), "clean checks schedule nothing");
        assert!(incremental.lock().unwrap().is_empty());
    }

    #[test]
    fn sentinel_interval_parses_its_env_value() {
        assert_eq!(parse_sentinel_ms(None), Some(Duration::from_secs(60)));
        assert_eq!(parse_sentinel_ms(Some("")), Some(Duration::from_secs(60)));
        assert_eq!(
            parse_sentinel_ms(Some("soon")),
            Some(Duration::from_secs(60))
        );
        assert_eq!(parse_sentinel_ms(Some("0")), None);
        assert_eq!(parse_sentinel_ms(Some("5")), Some(Duration::from_secs(1)));
        assert_eq!(
            parse_sentinel_ms(Some("90000")),
            Some(Duration::from_secs(90))
        );
        assert_eq!(
            parse_sentinel_ms(Some("99999999")),
            Some(Duration::from_secs(3_600))
        );
        assert_eq!(
            WatchOptions::default().drift_sentinel.is_some(),
            cfg!(windows),
            "only Windows runs the sentinel by default"
        );
        assert_eq!(
            WatchOptions::default()
                .observe_only(|_| {}, || {})
                .drift_sentinel,
            None
        );
    }

    // ---- W7-29 red seeds: a directory that arrives whole -----------------
    //
    // Appended to `mod tests` in crates/codegraph-watch/src/watcher.rs. The
    // inert seeds feed the exact notify shape each backend gives a directory
    // that arrives with its files already inside, so they are deterministic on
    // every platform; R4 uses the real backend.

    /// The canonical project root the watcher's policy strips, so an injected
    /// absolute path normalizes on every platform (macOS `/var` → `/private/var`,
    /// Windows short names and the `\\?\` prefix).
    fn w729_root(dir: &Path) -> PathBuf {
        IndexPaths::resolve(dir, None)
            .unwrap()
            .project()
            .to_path_buf()
    }

    fn w729_write(root: &Path, files: &[(&str, &str)]) {
        for (relative, text) in files {
            let path = root.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }

    /// What each backend reports for a directory that arrives whole, by notify
    /// kind: inotify's `IN_MOVED_TO` (also Windows' `FILE_ACTION_RENAMED_NEW_NAME`),
    /// inotify's `IN_CREATE` of a directory filled before its watch exists,
    /// FSEvents' `ItemRenamed` and Windows' `FILE_ACTION_ADDED`, which notify 9
    /// reports as `Create(Folder)` when it can tell and `Create(Any)` otherwise.
    fn w729_arrival_shapes() -> Vec<(&'static str, EventKind)> {
        use notify::event::{CreateKind, ModifyKind, RenameMode};
        vec![
            (
                "inotify moved-to / windows renamed-new-name",
                EventKind::Modify(ModifyKind::Name(RenameMode::To)),
            ),
            (
                "inotify create / windows added",
                EventKind::Create(CreateKind::Folder),
            ),
            (
                "fsevents renamed",
                EventKind::Modify(ModifyKind::Name(RenameMode::Any)),
            ),
            (
                "windows added, kind unknown",
                EventKind::Create(CreateKind::Any),
            ),
        ]
    }

    /// The tree R1 moves in: three sources at two depths, two control files,
    /// and what the scan (or the watch policy) leaves out.
    const W729_GOODS: &[(&str, &str)] = &[
        ("src/goods/a.ts", "export const a = 1;\n"),
        ("src/goods/b.ts", "export const b = 2;\n"),
        ("src/goods/nested/c.ts", "export const c = 3;\n"),
        ("src/goods/package.json", "{ \"name\": \"goods\" }\n"),
        ("src/goods/oh-package.json5", "{}\n"),
        ("src/goods/notes.txt", "notes\n"),
        (
            "src/goods/node_modules/dep/index.ts",
            "export const dep = 1;\n",
        ),
        ("src/goods/gen/out.ts", "export const out = 1;\n"),
        ("src/goods/.cache/cached.ts", "export const cached = 1;\n"),
    ];

    /// R1: a directory that arrives whole hands the sync its source and
    /// control files, under the scan's ignore rules, in one incremental batch.
    #[test]
    fn w729_a_directory_arriving_whole_hands_its_files_to_the_sync() {
        let _env = crate::test_env::env_guard();
        for (shape, kind) in w729_arrival_shapes() {
            let dir = crate::sync::tests::TestDir::new("watch-w729-arrives");
            fs::create_dir_all(dir.path().join("src")).unwrap();
            fs::write(dir.path().join(".gitignore"), "gen/\n").unwrap();
            let (watcher, log) = logging_watcher(dir.path(), quiet_options(), || Ok(()));
            // The directory is on disk with its files before its one event.
            w729_write(dir.path(), W729_GOODS);
            watcher.ingest_notify_event_for_tests(Ok(
                Event::new(kind).add_path(w729_root(dir.path()).join("src/goods"))
            ));
            watcher.flush_for_tests();
            let synced = wait_until(|| !log.incremental.lock().unwrap().is_empty());
            watcher.stop();
            let batches = log.incremental.lock().unwrap().clone();
            assert!(synced, "[{shape}] no sync for the arriving directory");
            assert_eq!(
                batches,
                vec![vec![
                    "src/goods/a.ts".to_string(),
                    "src/goods/b.ts".to_string(),
                    "src/goods/nested/c.ts".to_string(),
                    "src/goods/oh-package.json5".to_string(),
                    "src/goods/package.json".to_string(),
                ]],
                "[{shape}] the directory's source and control files, nothing the \
                 scan or the watch policy leaves out"
            );
            assert!(
                log.full.try_recv().is_err(),
                "[{shape}] a directory under the ceiling stays incremental"
            );
        }
    }

    /// R2 (guard, green before and after): an event that names a directory
    /// the watcher already knows hands none of its files. Windows reports a
    /// directory whose entries changed as modified, so walking known
    /// directories would hand a whole subtree to every sync.
    #[test]
    fn w729_an_event_naming_a_known_directory_hands_none_of_its_files() {
        use notify::event::{CreateKind, ModifyKind};
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-w729-known");
        w729_write(
            dir.path(),
            &[
                ("src/a.ts", "export const a = 1;\n"),
                ("src/lib/b.ts", "export const b = 2;\n"),
            ],
        );
        let (watcher, log) = logging_watcher(dir.path(), quiet_options(), || Ok(()));
        let root = w729_root(dir.path());
        watcher.ingest_notify_event_for_tests(Ok(
            Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join("src"))
        ));
        watcher
            .ingest_notify_event_for_tests(Ok(
                Event::new(EventKind::Create(CreateKind::Folder)).add_path(root.join("src/lib"))
            ));
        watcher.ingest_event_for_tests("src/fence.ts");
        watcher.flush_for_tests();
        let synced = wait_until(|| !log.incremental.lock().unwrap().is_empty());
        watcher.stop();
        assert!(synced, "the fence reaches a sync");
        assert_eq!(
            *log.incremental.lock().unwrap(),
            vec![vec!["src/fence.ts".to_string()]],
            "a known directory's files are not handed again"
        );
    }

    /// R3: at the ceiling a directory still syncs path by path; one file more
    /// and it is one full sync instead (the walk stops there), reported as
    /// RECOVERING until it commits.
    #[test]
    fn w729_a_directory_arriving_with_more_files_than_the_ceiling_runs_one_full_sync() {
        use notify::event::{ModifyKind, RenameMode};
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-w729-ceiling");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Mutex::new(release_rx);
        let full_started = Arc::new(AtomicUsize::new(0));
        let started = Arc::clone(&full_started);
        let (watcher, log) = logging_watcher(dir.path(), quiet_options(), move || {
            started.fetch_add(1, AtomicOrdering::SeqCst);
            release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .map_err(|_| anyhow::anyhow!("test never released the sync"))
        });
        let root = w729_root(dir.path());
        let moved_in = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::To)));

        for n in 0..SCOPED_SYNC_MAX_PENDING {
            let path = dir.path().join(format!("src/at/f{n:04}.ts"));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("export const f{n} = {n};\n")).unwrap();
        }
        watcher.ingest_notify_event_for_tests(Ok(moved_in.clone().add_path(root.join("src/at"))));
        watcher.flush_for_tests();
        let scoped = wait_until(|| !log.incremental.lock().unwrap().is_empty());
        assert!(scoped, "a directory at the ceiling syncs path by path");
        assert_eq!(
            log.incremental.lock().unwrap()[0].len(),
            SCOPED_SYNC_MAX_PENDING
        );
        assert!(log.full.try_recv().is_err());
        assert_eq!(watcher.health(), WatchHealth::Healthy);

        for n in 0..=SCOPED_SYNC_MAX_PENDING {
            let path = dir.path().join(format!("src/over/g{n:04}.ts"));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("export const g{n} = {n};\n")).unwrap();
        }
        watcher.ingest_notify_event_for_tests(Ok(moved_in.add_path(root.join("src/over"))));
        watcher.flush_for_tests();
        assert!(
            wait_until(|| full_started.load(AtomicOrdering::SeqCst) == 1),
            "a directory past the ceiling runs a full sync"
        );
        match watcher.health() {
            // OD (owner question 3), option 甲: the cause names the directory.
            WatchHealth::Recovering { reason } => assert!(
                reason.contains("events may have been lost") && reason.contains("src/over"),
                "the reason names the arriving directory: {reason}"
            ),
            other => panic!("RECOVERING while the directory is reconciled, got {other:?}"),
        }
        release_tx.send(()).unwrap();
        log.full
            .recv_timeout(Duration::from_secs(2))
            .expect("the full sync commits");
        let healthy = wait_until(|| watcher.health() == WatchHealth::Healthy);
        watcher.stop();
        assert!(healthy, "the committed full sync ends the recovery");
        assert_eq!(
            log.incremental.lock().unwrap().len(),
            1,
            "the directory past the ceiling never takes the path-scoped sync"
        );
    }

    /// R4 (real backend): a directory created and filled at once, as `cp -r`
    /// or a checkout does, reaches the sync with its files. On Linux the files
    /// are written before the new directory's watch exists; FSEvents and
    /// ReadDirectoryChangesW report each file anyway.
    #[test]
    fn w729_a_directory_created_and_filled_at_once_reaches_the_sync_with_its_files() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-w729-filled");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let (watcher, synced, _) = recording_watcher(dir.path());
        w729_write(
            dir.path(),
            &[
                ("src/fresh/a.ts", "export const a = 1;\n"),
                ("src/fresh/deep/b.ts", "export const b = 2;\n"),
            ],
        );
        let reached = wait_until(|| {
            saw_path(&synced, "src/fresh/a.ts") && saw_path(&synced, "src/fresh/deep/b.ts")
        });
        watcher.stop();
        assert!(reached, "{:?}", synced.lock().unwrap());
    }

    /// R5: the walk follows the watcher's scope: an `include` that forces a
    /// gitignored directory back in, and an `exclude`.
    #[test]
    fn w729_the_walk_of_an_arriving_directory_follows_include_and_exclude() {
        use notify::event::{ModifyKind, RenameMode};
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-w729-scope");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join(".gitignore"), "gen/\n").unwrap();
        let (watcher, log) = logging_watcher(
            dir.path(),
            WatchOptions {
                include: vec!["src/goods/gen/".to_string()],
                exclude: vec!["src/goods/b.ts".to_string()],
                ..quiet_options()
            },
            || Ok(()),
        );
        w729_write(dir.path(), W729_GOODS);
        watcher.ingest_notify_event_for_tests(Ok(Event::new(EventKind::Modify(ModifyKind::Name(
            RenameMode::To,
        )))
        .add_path(w729_root(dir.path()).join("src/goods"))));
        watcher.flush_for_tests();
        let synced = wait_until(|| !log.incremental.lock().unwrap().is_empty());
        watcher.stop();
        assert!(synced);
        let batch = log.incremental.lock().unwrap()[0].clone();
        assert!(
            batch.contains(&"src/goods/gen/out.ts".to_string()),
            "include forces the gitignored file in: {batch:?}"
        );
        assert!(
            !batch.contains(&"src/goods/b.ts".to_string()),
            "exclude keeps b.ts out: {batch:?}"
        );
        assert!(batch.contains(&"src/goods/a.ts".to_string()), "{batch:?}");
    }

    // ---- W7-29: the walk of an arriving directory ----------------------------

    /// The walk takes one file past its limit and no more, yet lists every
    /// directory: `known_dirs` must stay whole, or a later removal of one of
    /// them would not be told apart.
    #[test]
    fn w729_the_walk_takes_one_file_past_its_limit_and_lists_every_directory() {
        let dir = crate::sync::tests::TestDir::new("watch-w729-walk-limit");
        let bulk = dir.path().join("src").join("bulk");
        let deep = bulk.join("deep");
        let deeper = deep.join("deeper");
        fs::create_dir_all(&deeper).unwrap();
        for n in 0..600 {
            fs::write(bulk.join(format!("m{n:03}.ts")), "export {};\n").unwrap();
        }
        fs::write(deep.join("d.ts"), "export {};\n").unwrap();
        fs::write(deeper.join("e.ts"), "export {};\n").unwrap();
        let policy = WatchPolicy::new(dir.path());
        let walk = |limit| collect_arrived_tree(&bulk, &policy, |_| {}, |_| true, limit);
        let every_dir = vec![bulk.clone(), deep.clone(), deeper.clone()];

        let past = walk(SCOPED_SYNC_MAX_PENDING);
        assert_eq!(
            past.dirs, every_dir,
            "every directory is listed past the limit"
        );
        assert_eq!(past.files.len(), SCOPED_SYNC_MAX_PENDING + 1);
        assert!(past.overflowed);
        assert!(past.files.is_sorted(), "{:?}", &past.files[..5]);

        // The bounds: one file past the limit overflows, a limit that holds
        // every file does not.
        let one_past = walk(601);
        assert_eq!((one_past.files.len(), one_past.overflowed), (602, true));
        let all = walk(602);
        assert_eq!((all.files.len(), all.overflowed), (602, false));
        assert_eq!(all.dirs, every_dir);
        assert!(all.files.contains(&"src/bulk/deep/deeper/e.ts".to_string()));
    }

    /// The walk lists the directories `collect_watch_tree` lists, and hands on
    /// only what the event path's gate passes: an ignored `config/` is read
    /// for its theme marker and nothing below it, a control file inside an
    /// ignored subtree stays out with the subtree, and a link is noted, not
    /// taken. A link in a marker folder is not noted, as the watch tree never
    /// reads that folder.
    #[test]
    fn w729_the_walk_prunes_as_the_watch_tree_does() {
        let dir = crate::sync::tests::TestDir::new("watch-w729-walk-prune");
        fs::write(dir.path().join(".gitignore"), "gen/\nconfig/\n").unwrap();
        w729_write(
            dir.path(),
            &[
                ("src/goods/a.ts", "export const a = 1;\n"),
                ("src/goods/package.json", "{}\n"),
                ("src/goods/notes.txt", "notes\n"),
                ("src/goods/nested/c.ts", "export const c = 3;\n"),
                ("src/goods/node_modules/dep/index.ts", "export {};\n"),
                ("src/goods/node_modules/dep/package.json", "{}\n"),
                ("src/goods/gen/out.ts", "export {};\n"),
                ("src/goods/.cache/cached.ts", "export {};\n"),
                ("src/goods/config/settings_schema.json", "[]\n"),
                ("src/goods/config/helper.ts", "export {};\n"),
                ("src/goods/config/below/config/settings_schema.json", "[]\n"),
                ("src/marked/config/settings_schema.json", "[]\n"),
            ],
        );
        let policy = WatchPolicy::new(dir.path());
        let none_recorded = crate::control_inputs::RecordedInputs::default();
        let gate = |relative: &str| hands_to_sync(&policy, &none_recorded, relative, false);
        let goods = dir.path().join("src").join("goods");
        let linked = symlink_at(
            &goods.join("a.ts"),
            &goods.join("nested").join("link.ts"),
            false,
        );

        let walk = collect_arrived_tree(&goods, &policy, |_| {}, gate, SCOPED_SYNC_MAX_PENDING);
        let (dirs, links) = collect_watch_tree(&goods, &policy);
        assert_eq!(
            (walk.dirs.clone(), walk.saw_link),
            (dirs, !links.is_empty()),
            "the same directories, pruned the same way"
        );
        assert_eq!(
            links,
            if linked {
                vec![goods.join("nested").join("link.ts")]
            } else {
                Vec::new()
            },
            "the walk lists the link it met"
        );
        assert!(walk.dirs.contains(&goods.join("config")));
        assert_eq!(walk.saw_link, linked);
        assert_eq!(
            walk.files,
            vec![
                "src/goods/a.ts".to_string(),
                "src/goods/config/settings_schema.json".to_string(),
                "src/goods/nested/c.ts".to_string(),
                "src/goods/package.json".to_string(),
            ],
            "only what the gate passes, nothing below an ignored directory"
        );
        assert!(!walk.overflowed);

        let marked = dir.path().join("src").join("marked");
        if symlink_at(
            &goods.join("a.ts"),
            &marked.join("config").join("l.ts"),
            false,
        ) {
            let walk =
                collect_arrived_tree(&marked, &policy, |_| {}, gate, SCOPED_SYNC_MAX_PENDING);
            let (dirs, links) = collect_watch_tree(&marked, &policy);
            assert_eq!(
                (walk.dirs.clone(), walk.saw_link),
                (dirs, !links.is_empty())
            );
            assert!(!walk.saw_link, "a marker folder's link is not noted");
            assert_eq!(walk.files, vec!["src/marked/config/settings_schema.json"]);
        }
    }

    /// D1: the walk registers each directory of an arriving tree just before
    /// it reads that directory. A subdirectory made right after its parent's
    /// watch exists is registered, listed, and its file handed on; a file
    /// written right after the subdirectory's own watch exists is listed too.
    /// `register_new_dirs`' order (list the whole tree, then register it)
    /// would leave that subdirectory with no watch, though the walk lists it.
    #[test]
    fn w729_the_walk_registers_each_directory_just_before_reading_it() {
        let dir = crate::sync::tests::TestDir::new("watch-w729-walk-order");
        let arrived = dir.path().join("src").join("arrived");
        fs::create_dir_all(&arrived).unwrap();
        let sub = arrived.join("sub");
        let policy = WatchPolicy::new(dir.path());
        let mut registered = Vec::new();
        let walk = collect_arrived_tree(
            &arrived,
            &policy,
            |dir| {
                registered.push(dir.to_path_buf());
                if dir == arrived {
                    // A mkdir and a write that land right after the watch.
                    fs::create_dir_all(&sub).unwrap();
                    fs::write(sub.join("early.ts"), "export const early = 1;\n").unwrap();
                } else if dir == sub {
                    fs::write(sub.join("late.ts"), "export const late = 1;\n").unwrap();
                }
            },
            |_| true,
            SCOPED_SYNC_MAX_PENDING,
        );
        assert_eq!(
            registered,
            vec![arrived.clone(), sub.clone()],
            "each directory is registered, the parent first"
        );
        assert_eq!(walk.dirs, vec![arrived.clone(), sub.clone()]);
        assert_eq!(
            walk.files,
            vec![
                "src/arrived/sub/early.ts".to_string(),
                "src/arrived/sub/late.ts".to_string(),
            ],
            "a directory is read only after its watch is registered"
        );
    }

    /// The tree D3's order tests move in, at two depths.
    const W729_ORDER_GOODS: &[(&str, &str)] = &[
        ("src/goods/a.ts", "export const a = 1;\n"),
        ("src/goods/nested/c.ts", "export const c = 3;\n"),
    ];

    /// Feed the parent's and the arriving directory's events in `order` and
    /// return every incremental batch, and whether a full sync ran.
    fn w729_feed_in_order(label: &str, parent_first: bool) -> (Vec<Vec<String>>, bool) {
        use notify::event::{CreateKind, ModifyKind};
        let dir = crate::sync::tests::TestDir::new(label);
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let (watcher, log) = logging_watcher(dir.path(), quiet_options(), || Ok(()));
        let root = w729_root(dir.path());
        w729_write(dir.path(), W729_ORDER_GOODS);
        // Windows reports a directory whose entries changed as modified
        // (`FILE_NOTIFY_CHANGE_LAST_WRITE`), and nothing orders that event
        // after the new directory's own.
        let parent = Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join("src"));
        let arrived =
            Event::new(EventKind::Create(CreateKind::Any)).add_path(root.join("src/goods"));
        let events = if parent_first {
            [parent, arrived]
        } else {
            [arrived, parent]
        };
        for event in events {
            watcher.ingest_notify_event_for_tests(Ok(event));
        }
        watcher.flush_for_tests();
        wait_until(|| !log.incremental.lock().unwrap().is_empty());
        watcher.stop();
        let batches = log.incremental.lock().unwrap().clone();
        (batches, log.full.try_recv().is_ok())
    }

    /// D3 (a): an event naming a known parent that is handled after a
    /// directory arrived in it, and before that directory's own event, finds
    /// the directory first. The directory still arrived: its files reach the
    /// sync once, in one incremental batch.
    #[test]
    fn w729_a_directory_its_parents_event_finds_first_hands_its_files_once() {
        let _env = crate::test_env::env_guard();
        let (batches, full) = w729_feed_in_order("watch-w729-parent-first", true);
        assert_eq!(
            batches,
            vec![vec![
                "src/goods/a.ts".to_string(),
                "src/goods/nested/c.ts".to_string(),
            ]],
            "the arriving directory's files, once, whichever event finds it first"
        );
        assert!(!full, "a small arrival stays incremental");
    }

    /// D3 (b): the arriving directory's own event first, then its parent's:
    /// the parent's walk finds nothing new, and each file is handed once.
    #[test]
    fn w729_a_directory_whose_own_event_comes_first_hands_its_files_once() {
        let _env = crate::test_env::env_guard();
        let (batches, full) = w729_feed_in_order("watch-w729-child-first", false);
        assert_eq!(
            batches,
            vec![vec![
                "src/goods/a.ts".to_string(),
                "src/goods/nested/c.ts".to_string(),
            ]]
        );
        assert!(!full);
    }

    /// D3: of a known directory's walk, only the topmost directories the
    /// watcher does not know arrive. One below a new parent is that parent's
    /// to walk, and an ignored theme marker folder is no arrival.
    #[test]
    fn w729_only_the_topmost_unknown_directories_of_a_known_walk_arrive() {
        let dir = crate::sync::tests::TestDir::new("watch-w729-arrival-roots");
        fs::write(dir.path().join(".gitignore"), "config/\n").unwrap();
        for sub in ["src/old/inner", "src/new/inner", "src/also", "src/config"] {
            fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        let policy = WatchPolicy::new(dir.path());
        let src = dir.path().join("src");
        let (dirs, _) = collect_watch_tree(&src, &policy);
        assert!(
            dirs.contains(&src.join("config")),
            "the marker folder is listed"
        );
        let known = ["src", "src/old", "src/old/inner"]
            .map(str::to_string)
            .into_iter()
            .collect::<BTreeSet<_>>();
        assert_eq!(
            arrival_roots(&dirs, &known, &policy),
            vec![
                ("src/also".to_string(), src.join("also")),
                ("src/new".to_string(), src.join("new")),
            ]
        );
    }

    /// D3: the ceiling applies to a directory the parent's walk finds first
    /// as it does on the direct path: one full sync, never the path-scoped
    /// one, RECOVERING with that directory named until the sync commits.
    #[test]
    fn w729_a_directory_its_parents_event_finds_first_past_the_ceiling_runs_one_full_sync() {
        use notify::event::{CreateKind, ModifyKind};
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-w729-parent-first-ceiling");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Mutex::new(release_rx);
        let full_started = Arc::new(AtomicUsize::new(0));
        let started = Arc::clone(&full_started);
        let (watcher, log) = logging_watcher(dir.path(), quiet_options(), move || {
            started.fetch_add(1, AtomicOrdering::SeqCst);
            release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .map_err(|_| anyhow::anyhow!("test never released the sync"))
        });
        let root = w729_root(dir.path());
        for n in 0..=SCOPED_SYNC_MAX_PENDING {
            let path = dir.path().join(format!("src/over/g{n:04}.ts"));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("export const g{n} = {n};\n")).unwrap();
        }
        watcher.ingest_notify_event_for_tests(Ok(
            Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join("src"))
        ));
        watcher.ingest_notify_event_for_tests(Ok(
            Event::new(EventKind::Create(CreateKind::Any)).add_path(root.join("src/over"))
        ));
        watcher.flush_for_tests();
        assert!(
            wait_until(|| full_started.load(AtomicOrdering::SeqCst) == 1),
            "a directory past the ceiling runs a full sync"
        );
        match watcher.health() {
            WatchHealth::Recovering { reason } => assert!(
                reason.contains("events may have been lost") && reason.contains("src/over"),
                "the reason names the arriving directory: {reason}"
            ),
            other => panic!("RECOVERING while the directory is reconciled, got {other:?}"),
        }
        release_tx.send(()).unwrap();
        log.full
            .recv_timeout(Duration::from_secs(2))
            .expect("the full sync commits");
        let healthy = wait_until(|| watcher.health() == WatchHealth::Healthy);
        watcher.stop();
        assert!(healthy, "the committed full sync ends the recovery");
        assert!(
            log.incremental.lock().unwrap().is_empty(),
            "the directory past the ceiling never takes the path-scoped sync"
        );
    }

    /// Real backend: an `ignore_dirs` entry holding a `/` names no directory,
    /// so the scan indexes what is below `a/b`. A file that arrives there
    /// after the watcher started must reach a sync, as a file in `src` does.
    #[test]
    fn a_file_arriving_under_a_slashed_ignore_dirs_entry_syncs_live() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-slashed-ignore-dir");
        write_current_config(
            dir.path(),
            "[app]\nname = \"watch-slashed\"\n\n[indexing]\nignore_dirs = [\"a/b\"]\n",
        );
        fs::create_dir_all(dir.path().join("a/b")).unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let mut options = live_project_options(dir.path());
        assert_eq!(options.ignore_dirs, ["a/b"], "the project's list is read");
        let synced: Recorded = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&synced);
        let sync_fn: SyncFn = Arc::new(move |paths| {
            sink.lock().unwrap().push(paths);
            Ok(SyncOutcome::default())
        });
        let full_sync_fn: FullSyncFn = Arc::new(|| Ok(SyncOutcome::default()));
        options.debounce = Duration::from_millis(50);
        options.sync_fn = Some(sync_fn);
        options.full_sync_fn = Some(full_sync_fn);
        let watcher = ProjectWatcher::start(dir.path(), options).unwrap().unwrap();
        // Native backends (FSEvents) need a moment before streams report.
        std::thread::sleep(Duration::from_millis(300));

        fs::write(dir.path().join("a/b/new.ts"), "export const fresh = 1;\n").unwrap();
        fs::write(dir.path().join("src/control.ts"), "export const c = 1;\n").unwrap();
        let reached =
            wait_until(|| saw_path(&synced, "a/b/new.ts") && saw_path(&synced, "src/control.ts"));
        watcher.stop();
        assert!(
            reached,
            "a/b/new.ts and src/control.ts must both reach a sync: {:?}",
            synced.lock().unwrap()
        );
    }

    // ---- what each backend reports for a lost event or a changed root -------
    //
    // notify's backends report an event loss above the watched roots, a
    // backend error followed by a rescan, and a watched root that changed in
    // shapes no runner produces on demand. The inert tests feed each shape to
    // the loop as the backend would and pin what the loop does with it.

    /// Flush the loop, wait for the full sync `shape` owes, and check that a
    /// second flush finds nothing left to sync.
    fn expect_one_full_sync(watcher: &ProjectWatcher, log: &SyncLog, shape: &str) {
        watcher.flush_for_tests();
        log.full
            .recv_timeout(Duration::from_secs(2))
            .unwrap_or_else(|_| panic!("{shape} schedules a full sync"));
        watcher.flush_for_tests();
        assert!(
            log.full.recv_timeout(Duration::from_millis(300)).is_err(),
            "{shape} runs one full sync, not two"
        );
    }

    /// FSEvents reports `MustScanSubDirs` at an ancestor of the watched roots,
    /// often `/` or their common parent, and notify passes it on there as an
    /// `Other` event flagged `Rescan` (notify #1021), with the cause of the
    /// drop when FSEvents gave one. It names no path below the root, so only
    /// the full sync can find what was lost.
    #[test]
    fn a_rescan_reported_above_the_root_runs_a_full_sync() {
        use notify::event::Flag;
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-rescan-above-root");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let parent = w729_root(dir.path())
            .parent()
            .expect("a temp directory has a parent")
            .to_path_buf();
        let (watcher, log) = logging_watcher(dir.path(), quiet_options(), || Ok(()));

        for event in [
            Event::new(EventKind::Other)
                .add_path(PathBuf::from("/"))
                .set_flag(Flag::Rescan),
            Event::new(EventKind::Other)
                .add_path(parent)
                .set_flag(Flag::Rescan)
                .set_info("rescan: kernel dropped"),
        ] {
            let shape = format!("a rescan at {:?}", event.paths);
            watcher.ingest_notify_event_for_tests(Ok(event));
            expect_one_full_sync(&watcher, &log, &shape);
        }
        let healthy = wait_until(|| watcher.health() == WatchHealth::Healthy);
        watcher.stop();
        assert!(healthy, "the committed full sync ends the recovery");
        assert!(
            log.incremental.lock().unwrap().is_empty(),
            "a rescan above the root never takes the path-scoped sync"
        );
    }

    /// notify's Windows backend reports a change record it cannot decode as
    /// an `InvalidData` error on the watched root, then a path-less rescan
    /// (notify #1077). The error carries none of the errnos that exhaust a
    /// resource, so it is one warning; the rescan is one full sync; and the
    /// watcher keeps watching.
    #[test]
    fn a_backend_error_then_a_rescan_warns_without_degrading() {
        use notify::event::Flag;
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-error-then-rescan");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let root = w729_root(dir.path());
        let notices = Arc::new(Mutex::new(Vec::<String>::new()));
        let degraded_calls = Arc::new(AtomicUsize::new(0));
        let notice_sink = Arc::clone(&notices);
        let degraded_sink = Arc::clone(&degraded_calls);
        let (watcher, log) = logging_watcher(
            dir.path(),
            WatchOptions {
                on_sync_error: Some(Arc::new(move |notice| {
                    notice_sink.lock().unwrap().push(notice);
                })),
                on_degraded: Some(Arc::new(move |_| {
                    degraded_sink.fetch_add(1, AtomicOrdering::SeqCst);
                })),
                ..quiet_options()
            },
            || Ok(()),
        );

        let record = io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid directory notification record",
        );
        watcher.ingest_notify_event_for_tests(Err(notify::Error::io(record).add_path(root)));
        watcher
            .ingest_notify_event_for_tests(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
        expect_one_full_sync(&watcher, &log, "a rescan after a backend error");
        let healthy = wait_until(|| watcher.health() == WatchHealth::Healthy);
        watcher.stop();

        let notices = notices.lock().unwrap();
        assert_eq!(notices.len(), 1, "one notice, for the error: {notices:?}");
        assert!(
            notices[0].starts_with("file watcher warning: ")
                && notices[0].contains("invalid directory notification record"),
            "the warning carries the backend's error: {}",
            notices[0]
        );
        assert_eq!(
            degraded_calls.load(AtomicOrdering::SeqCst),
            0,
            "an error without a resource errno never degrades"
        );
        assert!(
            healthy,
            "the committed full sync leaves the watcher healthy"
        );
        assert!(log.incremental.lock().unwrap().is_empty());
    }

    /// The shapes a watched root that changed is reported in, at `path`, the
    /// path its watch was registered at: FSEvents tags the removal or the
    /// rename away of a stream root `root changed`, and notify's Windows
    /// backend reports a watched directory deleted as a folder removal.
    fn root_change_events(path: &Path) -> Vec<Event> {
        use notify::event::{ModifyKind, RenameMode};
        let at = |kind| Event::new(kind).add_path(path.to_path_buf());
        vec![
            at(EventKind::Remove(RemoveKind::Any)).set_info("root changed"),
            at(EventKind::Remove(RemoveKind::Folder)).set_info("root changed"),
            at(EventKind::Modify(ModifyKind::Name(RenameMode::From))).set_info("root changed"),
            at(EventKind::Remove(RemoveKind::Folder)),
        ]
    }

    /// Where the root watch is recursive, a followed directory link gets a
    /// watch of its own, on the link's target. FSEvents reports that watch's
    /// root changed when the target, or a directory above it, is renamed or
    /// deleted, and notify's Windows backend reports the target deleted as a
    /// folder removal. Removing or retargeting the link itself changes
    /// nothing that watch sees; the project root's watch reports it. Each
    /// shape is a change to the links the index follows and runs one full
    /// sync.
    #[test]
    fn symlink_root_change_on_a_followed_link_runs_a_full_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-symlink-root-change");
        let outside = LinkTarget::new("root-change");
        fs::write(outside.0.join("x.ts"), "export const x = 1;\n").unwrap();
        if !symlink_at(&outside.0, &dir.path().join("ext"), true) {
            return;
        }
        let link = w729_root(dir.path()).join("ext");
        let (watcher, log) = logging_watcher(dir.path(), quiet_options(), || Ok(()));

        for event in root_change_events(&link) {
            let shape = format!("{:?} ({:?}) on the link", event.kind, event.info());
            watcher.ingest_notify_event_for_tests(Ok(event));
            expect_one_full_sync(&watcher, &log, &shape);
        }
        let healthy = wait_until(|| watcher.health() == WatchHealth::Healthy);
        watcher.stop();
        assert!(
            healthy,
            "a root change on a link leaves the watcher healthy"
        );
        assert!(
            log.incremental.lock().unwrap().is_empty(),
            "a root change on a link never takes the path-scoped sync"
        );
    }

    /// The same shapes at the project root name no path the index stores: the
    /// loop drops them, syncs nothing, keeps its health, and syncs the next
    /// edit as usual.
    #[test]
    fn a_root_change_on_the_project_root_changes_nothing() {
        use notify::event::{DataChange, ModifyKind};
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-project-root-change");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/app.ts"), "export const app = 1;\n").unwrap();
        let root = w729_root(dir.path());
        let degraded_calls = Arc::new(AtomicUsize::new(0));
        let degraded_sink = Arc::clone(&degraded_calls);
        let (watcher, log) = logging_watcher(
            dir.path(),
            WatchOptions {
                on_degraded: Some(Arc::new(move |_| {
                    degraded_sink.fetch_add(1, AtomicOrdering::SeqCst);
                })),
                ..quiet_options()
            },
            || Ok(()),
        );

        for event in root_change_events(&root) {
            watcher.ingest_notify_event_for_tests(Ok(event));
        }
        watcher.flush_for_tests();
        assert!(
            log.full.recv_timeout(Duration::from_millis(300)).is_err(),
            "a root change on the project root schedules no full sync"
        );
        assert!(
            log.incremental.lock().unwrap().is_empty(),
            "a root change on the project root schedules no path-scoped sync"
        );
        assert_eq!(watcher.health(), WatchHealth::Healthy);

        watcher.ingest_notify_event_for_tests(Ok(Event::new(EventKind::Modify(ModifyKind::Data(
            DataChange::Content,
        )))
        .add_path(root.join("src/app.ts"))));
        watcher.flush_for_tests();
        let synced = wait_until(|| !log.incremental.lock().unwrap().is_empty());
        let healthy = watcher.health() == WatchHealth::Healthy;
        watcher.stop();
        assert!(synced, "an edit after the root change still syncs");
        assert_eq!(
            *log.incremental.lock().unwrap(),
            vec![vec!["src/app.ts".to_string()]],
            "the edit alone, path by path"
        );
        assert!(log.full.try_recv().is_err(), "the edit owes no full sync");
        assert!(healthy, "a root change on the project root never degrades");
        assert_eq!(degraded_calls.load(AtomicOrdering::SeqCst), 0);
    }

    // ---- reports at a followed link that change none of the links ----------
    //
    // notify 9's FSEvents backend replays its stream from the event its first
    // watch began at, so a link made just before the watcher started can be
    // reported after it, and it reports a followed link's target directory
    // being created at the link's own path, as a created folder. Windows
    // reports a directory whose entries changed as modified. Each such report
    // makes the loop read the links again; these tests pin when it then
    // watches them again and runs the full sync.

    /// What the relinks were told to unwatch and watch, in order.
    type HeardCalls = Arc<Mutex<Vec<(WatchCall, PathBuf)>>>;

    /// A [`WatchCallFn`] that records what it is told, and the record.
    fn heard_watch_calls() -> (HeardCalls, WatchCallFn) {
        let heard: HeardCalls = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&heard);
        let told: WatchCallFn = Arc::new(move |call, path: &Path| {
            sink.lock().unwrap().push((call, path.to_path_buf()));
        });
        (heard, told)
    }

    /// What a relink of the one followed link at `link` asks: to unwatch the
    /// link and watch it again.
    fn relink_of(link: &Path) -> Vec<(WatchCall, PathBuf)> {
        vec![
            (WatchCall::Unwatch, link.to_path_buf()),
            (WatchCall::Watch, link.to_path_buf()),
        ]
    }

    /// The creation of a followed link's target directory, reported late at
    /// the link's path, changed none of the links: the watcher keeps the
    /// link's watches, owes no full sync, and syncs an edit behind the link
    /// path by path.
    #[test]
    fn symlink_late_creation_reported_at_a_followed_link_keeps_its_watches() {
        use notify::event::CreateKind;
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-symlink-late-create");
        let outside = LinkTarget::new("late-create");
        fs::write(outside.0.join("x.ts"), "export const x = 1;\n").unwrap();
        if !symlink_at(&outside.0, &dir.path().join("ext"), true) {
            return;
        }
        let (heard, watch_calls) = heard_watch_calls();
        let (watcher, synced, full) = fenced_recording_watcher(
            dir.path(),
            WatchOptions {
                watch_calls: Some(watch_calls),
                ..WatchOptions::default()
            },
        );
        heard.lock().unwrap().clear();
        let link = w729_root(dir.path()).join("ext");
        watcher
            .ingest_notify_event_for_tests(Ok(
                Event::new(EventKind::Create(CreateKind::Folder)).add_path(link)
            ));
        watcher.flush_for_tests();
        fs::write(outside.0.join("x.ts"), "export const x = 2;\n").unwrap();
        let edited = wait_until(|| saw_path(&synced, "ext/x.ts"));
        watcher.stop();
        let calls = heard.lock().unwrap().clone();
        let full = full.load(AtomicOrdering::SeqCst);
        let state = format!(
            "relinked {calls:?}, full syncs {full}, scoped {:?}",
            synced.lock().unwrap()
        );
        assert!(calls.is_empty(), "the link's watches are kept: {state}");
        assert_eq!(full, 0, "no full sync is owed: {state}");
        assert!(
            edited,
            "the edit behind the link syncs path by path: {state}"
        );
    }

    /// The same report relinks and runs one full sync when it did change
    /// the links: the link retargeted, its target directory replaced in
    /// place by another at the same path, or a file link added. Reading the
    /// links again tells the first and the last from no change; only the
    /// target directory's identity tells the second.
    #[test]
    fn symlink_creation_reported_at_a_changed_link_relinks_and_runs_a_full_sync() {
        use notify::event::CreateKind;
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-symlink-changed-create");
        let first = LinkTarget::new("changed-create-first");
        let second = LinkTarget::new("changed-create-second");
        let parked = LinkTarget::new("changed-create-parked");
        fs::write(first.0.join("x.ts"), "export const x = 1;\n").unwrap();
        fs::write(second.0.join("y.ts"), "export const y = 1;\n").unwrap();
        fs::create_dir_all(dir.path().join("src/real")).unwrap();
        fs::write(dir.path().join("src/real/a.ts"), "export const a = 1;\n").unwrap();
        let ext = dir.path().join("ext");
        if !symlink_at(&first.0, &ext, true) {
            return;
        }
        let (heard, watch_calls) = heard_watch_calls();
        let (watcher, log) = logging_watcher(
            dir.path(),
            WatchOptions {
                watch_calls: Some(watch_calls),
                ..quiet_options()
            },
            || Ok(()),
        );
        let root = w729_root(dir.path());
        let link = root.join("ext");
        let created_folder =
            || Ok(Event::new(EventKind::Create(CreateKind::Folder)).add_path(link.clone()));
        let relinked = |shape: &str| {
            expect_one_full_sync(&watcher, &log, shape);
            let calls = std::mem::take(&mut *heard.lock().unwrap());
            assert_eq!(calls, relink_of(&link), "{shape} watches the link again");
        };

        remove_symlink(&ext);
        assert!(symlink_at(&second.0, &ext, true));
        watcher.ingest_notify_event_for_tests(created_folder());
        relinked("a creation reported at a retargeted link");

        // The directory it replaces is kept, at another path, so that the
        // new one cannot take over its identity.
        fs::remove_dir(&parked.0).unwrap();
        fs::rename(&second.0, &parked.0).unwrap();
        fs::create_dir(&second.0).unwrap();
        fs::write(second.0.join("y.ts"), "export const y = 2;\n").unwrap();
        watcher.ingest_notify_event_for_tests(created_folder());
        relinked("a creation reported at a link whose target was replaced in place");

        assert!(symlink_at(
            &dir.path().join("src/real/a.ts"),
            &dir.path().join("src/afile.ts"),
            false,
        ));
        watcher.ingest_notify_event_for_tests(Ok(Event::new(EventKind::Create(CreateKind::Other))
            .set_info("is: symlink")
            .add_path(root.join("src/afile.ts"))));
        relinked("the creation of a file link");
        watcher.stop();
        let incremental = log.incremental.lock().unwrap().clone();
        assert!(
            incremental.is_empty(),
            "each change ran the full sync: {incremental:?}"
        );
    }

    /// Whether a report at an unchanged followed link relinks depends on its
    /// kind. A creation or a change in place is a late or repeated report:
    /// the watcher keeps the link's watches and syncs nothing. A mode or
    /// owner change keeps them too, but runs the one full sync such a change
    /// of any watched directory runs, since it may change what the index can
    /// read below it. A removal, a rename, a changed watched root, or a report
    /// of no known kind may have taken the link away or put another in its
    /// place, so the watcher watches it again and runs one full sync, whatever
    /// the links read.
    #[test]
    fn symlink_report_at_an_unchanged_link_relinks_only_when_it_may_have_moved_it() {
        use notify::event::{CreateKind, DataChange, MetadataKind, ModifyKind, RenameMode};
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-symlink-report-kinds");
        let outside = LinkTarget::new("report-kinds");
        fs::write(outside.0.join("x.ts"), "export const x = 1;\n").unwrap();
        if !symlink_at(&outside.0, &dir.path().join("ext"), true) {
            return;
        }
        let (heard, watch_calls) = heard_watch_calls();
        let (watcher, log) = logging_watcher(
            dir.path(),
            WatchOptions {
                watch_calls: Some(watch_calls),
                ..quiet_options()
            },
            || Ok(()),
        );
        let link = w729_root(dir.path()).join("ext");
        let at = |kind| Event::new(kind).add_path(link.clone());

        for event in [
            at(EventKind::Create(CreateKind::Folder)),
            at(EventKind::Create(CreateKind::Other)).set_info("is: symlink"),
            at(EventKind::Create(CreateKind::Any)),
            at(EventKind::Modify(ModifyKind::Data(DataChange::Content))),
            at(EventKind::Modify(ModifyKind::Any)),
            at(EventKind::Access(AccessKind::Close(AccessMode::Write))),
        ] {
            let shape = format!("{:?} ({:?})", event.kind, event.info());
            watcher.ingest_notify_event_for_tests(Ok(event));
            watcher.flush_for_tests();
            let calls = heard.lock().unwrap().clone();
            assert!(
                calls.is_empty(),
                "{shape} at an unchanged link keeps its watches: {calls:?}"
            );
        }
        assert!(
            log.full.recv_timeout(Duration::from_millis(300)).is_err(),
            "a creation or a change in place at an unchanged link owes no full sync"
        );
        let incremental = log.incremental.lock().unwrap().clone();
        assert!(
            incremental.is_empty(),
            "nor a sync path by path: {incremental:?}"
        );

        let shape = "a metadata change at an unchanged link";
        watcher.ingest_notify_event_for_tests(Ok(at(EventKind::Modify(ModifyKind::Metadata(
            MetadataKind::Any,
        )))));
        expect_one_full_sync(&watcher, &log, shape);
        let calls = std::mem::take(&mut *heard.lock().unwrap());
        assert!(calls.is_empty(), "{shape} keeps its watches: {calls:?}");

        for event in [
            at(EventKind::Modify(ModifyKind::Name(RenameMode::Any))),
            at(EventKind::Modify(ModifyKind::Name(RenameMode::To))),
            at(EventKind::Remove(RemoveKind::Other)).set_info("is: symlink"),
            at(EventKind::Create(CreateKind::Folder)).set_info("root changed"),
            at(EventKind::Any),
        ] {
            let shape = format!("{:?} ({:?}) at an unchanged link", event.kind, event.info());
            watcher.ingest_notify_event_for_tests(Ok(event));
            expect_one_full_sync(&watcher, &log, &shape);
            let calls = std::mem::take(&mut *heard.lock().unwrap());
            assert_eq!(calls, relink_of(&link), "{shape} watches the link again");
        }
        watcher.stop();
    }

    /// A reload of the project's scope drops the watches the per-directory
    /// backends hold through a link, so it watches every followed link again
    /// whatever the links read, though the edit to `.gitignore` that caused
    /// it is only a change in place.
    #[test]
    fn symlink_scope_reload_watches_the_followed_links_again() {
        use notify::event::{DataChange, ModifyKind};
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-symlink-scope-reload");
        let outside = LinkTarget::new("scope-reload");
        fs::write(outside.0.join("x.ts"), "export const x = 1;\n").unwrap();
        if !symlink_at(&outside.0, &dir.path().join("ext"), true) {
            return;
        }
        let (heard, watch_calls) = heard_watch_calls();
        let (watcher, log) = logging_watcher(
            dir.path(),
            WatchOptions {
                watch_calls: Some(watch_calls),
                ..quiet_options()
            },
            || Ok(()),
        );
        let root = w729_root(dir.path());
        fs::write(dir.path().join(".gitignore"), "generated/\n").unwrap();
        watcher.ingest_notify_event_for_tests(Ok(Event::new(EventKind::Modify(ModifyKind::Data(
            DataChange::Content,
        )))
        .add_path(root.join(".gitignore"))));
        expect_one_full_sync(&watcher, &log, "an edit to the root .gitignore");
        watcher.stop();
        assert_eq!(
            *heard.lock().unwrap(),
            relink_of(&root.join("ext")),
            "the scope reload watches the followed link again"
        );
    }

    /// A directory that arrives holding a link has its files found by the
    /// full sync that follows the links, not handed on one by one, so it runs
    /// that full sync even when the index follows no link in it: here a
    /// dangling one.
    #[test]
    fn symlink_directory_arriving_with_a_link_the_index_does_not_follow_runs_a_full_sync() {
        use notify::event::CreateKind;
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-symlink-arrival-dangling");
        let (watcher, log) = logging_watcher(dir.path(), quiet_options(), || Ok(()));
        fs::create_dir_all(dir.path().join("pkg")).unwrap();
        fs::write(dir.path().join("pkg/a.ts"), "export const a = 1;\n").unwrap();
        if !symlink_at(
            &dir.path().join("pkg/missing"),
            &dir.path().join("pkg/dangling"),
            true,
        ) {
            watcher.stop();
            return;
        }
        watcher
            .ingest_notify_event_for_tests(Ok(Event::new(EventKind::Create(CreateKind::Folder))
                .add_path(w729_root(dir.path()).join("pkg"))));
        expect_one_full_sync(&watcher, &log, "a directory arriving with a dangling link");
        watcher.stop();
        let incremental = log.incremental.lock().unwrap().clone();
        assert!(
            incremental.is_empty(),
            "its files are not handed on one by one: {incremental:?}"
        );
    }

    /// A report naming a known directory makes the watcher walk it again, and
    /// a link below it makes that walk a possible change to the links: notify
    /// 9's FSEvents backend can report the directory's creation late, and
    /// Windows reports a directory whose entries changed as modified. With
    /// the links as they were, the watcher keeps their watches and syncs
    /// nothing, and an edit behind the link syncs path by path.
    #[test]
    fn symlink_report_at_a_directory_holding_an_unchanged_link_runs_no_full_sync() {
        use notify::event::{CreateKind, DataChange, ModifyKind};
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-symlink-known-dir");
        let outside = LinkTarget::new("known-dir");
        fs::write(outside.0.join("x.ts"), "export const x = 1;\n").unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/a.ts"), "export const a = 1;\n").unwrap();
        if !symlink_at(&outside.0, &dir.path().join("src/ext"), true) {
            return;
        }
        let (heard, watch_calls) = heard_watch_calls();
        let (watcher, log) = logging_watcher(
            dir.path(),
            WatchOptions {
                watch_calls: Some(watch_calls),
                ..quiet_options()
            },
            || Ok(()),
        );
        let root = w729_root(dir.path());
        for kind in [
            EventKind::Create(CreateKind::Folder),
            EventKind::Modify(ModifyKind::Any),
        ] {
            let shape = format!("{kind:?} at the directory holding the link");
            watcher.ingest_notify_event_for_tests(Ok(Event::new(kind).add_path(root.join("src"))));
            watcher.flush_for_tests();
            let calls = heard.lock().unwrap().clone();
            assert!(
                calls.is_empty(),
                "{shape} keeps the link's watches: {calls:?}"
            );
        }
        assert!(
            log.full.recv_timeout(Duration::from_millis(300)).is_err(),
            "a report at a directory holding an unchanged link owes no full sync"
        );
        let incremental = log.incremental.lock().unwrap().clone();
        assert!(
            incremental.is_empty(),
            "nor a sync path by path: {incremental:?}"
        );

        watcher.ingest_notify_event_for_tests(Ok(Event::new(EventKind::Modify(ModifyKind::Data(
            DataChange::Content,
        )))
        .add_path(root.join("src/ext/x.ts"))));
        watcher.flush_for_tests();
        let synced = wait_until(|| !log.incremental.lock().unwrap().is_empty());
        watcher.stop();
        assert!(synced, "the edit behind the link syncs");
        assert_eq!(
            *log.incremental.lock().unwrap(),
            vec![vec!["src/ext/x.ts".to_string()]],
            "the edit alone, path by path"
        );
        assert!(log.full.try_recv().is_err(), "the edit owes no full sync");
    }

    /// What notify's inotify backend reports when the file system mounted at
    /// a watched directory is unmounted (`IN_UNMOUNT`), at the path the
    /// directory was watched at.
    fn unmount_event(path: PathBuf) -> Event {
        Event::new(EventKind::Remove(RemoveKind::Other))
            .add_path(path)
            .set_info("unmount")
    }

    /// An unmount leaves the mount point a directory, so nothing else in the
    /// event says that anything changed, yet the files the mount held are
    /// gone without an event each. One full sync runs, reported as RECOVERING
    /// naming the directory until it commits. The directory stays known:
    /// moved away later, it is a removed directory.
    #[test]
    fn an_unmounted_directory_runs_a_full_sync() {
        use notify::event::{ModifyKind, RenameMode};
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-unmount");
        fs::create_dir_all(dir.path().join("mnt")).unwrap();
        fs::write(dir.path().join("mnt/a.ts"), "export const a = 1;\n").unwrap();
        let root = w729_root(dir.path());
        // The first full sync is held until the test lets it commit, so the
        // health while it runs is observable.
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Mutex::new(release_rx);
        let full_started = Arc::new(AtomicUsize::new(0));
        let started = Arc::clone(&full_started);
        let (watcher, log) = logging_watcher(dir.path(), quiet_options(), move || {
            if started.fetch_add(1, AtomicOrdering::SeqCst) == 0 {
                release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10))
                    .map_err(|_| anyhow::anyhow!("test never released the sync"))?;
            }
            Ok(())
        });

        // The mount is gone: what is left at the mount point is the empty
        // directory beneath it.
        fs::remove_file(dir.path().join("mnt/a.ts")).unwrap();
        watcher.ingest_notify_event_for_tests(Ok(unmount_event(root.join("mnt"))));
        watcher.flush_for_tests();
        let ran = wait_until(|| full_started.load(AtomicOrdering::SeqCst) == 1);
        let health = watcher.health();
        let _ = release_tx.send(());
        assert!(
            ran,
            "an unmount of a watched directory runs a full sync; health {health:?}, \
             incremental {:?}",
            log.incremental.lock().unwrap()
        );
        match &health {
            WatchHealth::Recovering { reason } => assert!(
                reason.contains("events may have been lost")
                    && reason.contains("mnt")
                    && reason.contains("unmounted"),
                "the reason names the unmount: {reason}"
            ),
            other => panic!("RECOVERING while the unmount is reconciled, got {other:?}"),
        }
        log.full
            .recv_timeout(Duration::from_secs(2))
            .expect("the full sync commits");
        assert!(
            wait_until(|| watcher.health() == WatchHealth::Healthy),
            "the committed full sync ends the recovery"
        );

        fs::rename(dir.path().join("mnt"), dir.path().join("moved")).unwrap();
        watcher.ingest_notify_event_for_tests(Ok(Event::new(EventKind::Modify(ModifyKind::Name(
            RenameMode::From,
        )))
        .add_path(root.join("mnt"))));
        expect_one_full_sync(&watcher, &log, "the unmounted directory moved away");
        watcher.stop();
        assert!(
            log.incremental.lock().unwrap().is_empty(),
            "neither change takes the path-scoped sync"
        );
    }

    /// The kernel ends every watch on a file system it unmounts, so the
    /// directory left at the mount point is watched again once the unmount
    /// reaches the loop: a file written there afterwards syncs. Only the
    /// per-directory backend registers it; elsewhere the root watch is
    /// recursive.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_unmounted_directory_is_watched_again() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-unmount-rewatch");
        fs::create_dir_all(dir.path().join("mnt")).unwrap();
        let root = w729_root(dir.path());
        let (watcher, synced, full) = recording_watcher(dir.path());
        // What the unmount does to the directory's watch.
        watcher
            .watcher
            .lock()
            .unwrap()
            .as_mut()
            .expect("a real backend")
            .unwatch(&root.join("mnt"))
            .expect("the directory was watched");
        watcher.ingest_notify_event_for_tests(Ok(unmount_event(root.join("mnt"))));
        // Answered only once the loop has handled the unmount before it.
        watcher.flush_for_tests();
        // The unmount owes one full sync. Let it run first: a file written
        // while it is still owed can be taken by it, and then only the new
        // watch can bring the next file to a path-scoped sync.
        let reconciled = wait_until(|| full.load(AtomicOrdering::SeqCst) > 0);
        assert!(reconciled, "the unmount runs its full sync");
        fs::write(dir.path().join("mnt/b.ts"), "export const b = 1;\n").unwrap();
        let written_synced = wait_until(|| saw_path(&synced, "mnt/b.ts"));
        watcher.stop();
        assert!(
            written_synced,
            "the directory at the mount point is watched again: {:?}",
            synced.lock().unwrap()
        );
    }

    /// Reading a watched file opens and closes it. inotify reports the open
    /// under notify's default event kinds, which [`changes_content`] drops;
    /// FSEvents and Windows report nothing. So three reads, left three
    /// debounce windows to fire, schedule no sync, while an edit made after
    /// them still syncs. The edit follows the reads in the backend's event
    /// order, so once it is synced every event the reads caused has reached
    /// the loop.
    #[test]
    fn reading_a_watched_file_schedules_no_sync() {
        // `recording_watcher`'s debounce.
        const WINDOW: Duration = Duration::from_millis(50);
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-real-reads");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let read = dir.path().join("src/read.ts");
        fs::write(&read, "export const read = 1;\n").unwrap();
        let (watcher, synced, full) = recording_watcher(dir.path());
        // A backend may still report what happened just before its watch
        // began: an edit made after the start, once synced, follows all of it.
        fs::write(dir.path().join("src/settle.ts"), "export const s = 1;\n").unwrap();
        let settled = wait_until(|| saw_path(&synced, "src/settle.ts"));
        synced.lock().unwrap().clear();
        let full_before = full.load(AtomicOrdering::SeqCst);

        for _ in 0..3 {
            assert_eq!(
                fs::read_to_string(&read).unwrap(),
                "export const read = 1;\n"
            );
        }
        std::thread::sleep(WINDOW * 3);
        let queued = watcher.pending_files();
        fs::write(dir.path().join("src/edit.ts"), "export const e = 1;\n").unwrap();
        let edited = wait_until(|| saw_path(&synced, "src/edit.ts"));
        let full_after = full.load(AtomicOrdering::SeqCst);
        watcher.stop();

        assert!(
            settled,
            "the real watcher syncs an edit made after its start"
        );
        assert!(edited, "an edit after the reads still syncs");
        assert!(
            !queued.iter().any(|file| file.path == "src/read.ts"),
            "three reads queue nothing: {queued:?}"
        );
        assert!(
            !saw_path(&synced, "src/read.ts"),
            "reading a file never syncs it: {:?}",
            synced.lock().unwrap()
        );
        assert_eq!(full_after, full_before, "reading a file runs no full sync");
    }

    /// The kinds of the events on `rx` that name `path`: read until `quiet`
    /// after the first one `last` accepts, or for `wait` when none does, and
    /// whether one did.
    fn kinds_naming(
        rx: &mpsc::Receiver<Event>,
        path: &Path,
        wait: Duration,
        quiet: Duration,
        last: impl Fn(&EventKind) -> bool,
    ) -> (bool, Vec<EventKind>) {
        let mut kinds = Vec::new();
        let mut arrived = false;
        let mut until = Instant::now() + wait;
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            let Ok(event) = rx.recv_timeout(left) else {
                break;
            };
            if !event.paths.iter().any(|named| named == path) {
                continue;
            }
            if !arrived && last(&event.kind) {
                arrived = true;
                until = Instant::now() + quiet;
            }
            kinds.push(event.kind);
        }
        (arrived, kinds)
    }

    /// The watcher registers a directory it already watches again, with the
    /// same mode and path: `register_dir_alone` and `register_new_dirs` on the
    /// per-directory backends, and `rewatch_after_drift`'s unwatch and watch on the
    /// recursive ones. One watch must stay live: a change arrives once for each
    /// kind and path, and a single unwatch stops the events. Real backend;
    /// FSEvents gets up to 5 s to deliver.
    #[test]
    fn rewatching_a_watched_directory_keeps_one_watch() {
        const ARRIVAL: Duration = Duration::from_secs(5);
        const QUIET: Duration = Duration::from_secs(1);
        let dir = crate::sync::tests::TestDir::new("watch-rewatch-one");
        let root = w729_root(dir.path());
        let (tx, rx) = mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            if let Ok(event) = event {
                let _ = tx.send(event);
            }
        })
        .expect("the platform watcher starts");
        let per_dir =
            watch_registration(platform_watch_backend()) == WatchRegistration::PerDirNonRecursive;
        let mode = if per_dir {
            RecursiveMode::NonRecursive
        } else {
            RecursiveMode::Recursive
        };
        watcher.watch(&root, mode).expect("first watch");
        if per_dir {
            watcher.watch(&root, mode).expect("the same watch again");
        } else {
            watcher.unwatch(&root).expect("the re-watch's unwatch");
            watcher.watch(&root, mode).expect("the re-watch's watch");
        }
        // inotify reports a write as create, open, modify and close-write;
        // FSEvents and Windows report a new directory once.
        let change = |name: &str| {
            if per_dir {
                let path = root.join(format!("{name}.txt"));
                fs::write(&path, "x").unwrap();
                path
            } else {
                let path = root.join(name);
                fs::create_dir(&path).unwrap();
                path
            }
        };
        let last = |kind: &EventKind| {
            if per_dir {
                *kind == EventKind::Access(AccessKind::Close(AccessMode::Write))
            } else {
                matches!(kind, EventKind::Create(_))
            }
        };

        let first = change("first");
        let (arrived, kinds) = kinds_naming(&rx, &first, ARRIVAL, QUIET, last);
        assert!(
            arrived,
            "the re-registered watch reports {first:?}: {kinds:?}"
        );
        let repeated: Vec<_> = kinds
            .iter()
            .filter(|kind| kinds.iter().filter(|other| other == kind).count() > 1)
            .collect();
        assert!(
            repeated.is_empty(),
            "each kind arrives once for {first:?}: {kinds:?}"
        );

        watcher.unwatch(&root).expect("one unwatch");
        let second = change("second");
        let (_, after) = kinds_naming(&rx, &second, QUIET, QUIET, |_| false);
        assert!(
            after.is_empty(),
            "one unwatch stops the events: {second:?} reported {after:?}"
        );
    }

    /// A measurement for the docs, not a gate. The watcher gives each followed
    /// directory link a recursive watch of its own, and one whose link leads
    /// outside the project is a stream root of its own to notify 9's FSEvents
    /// backend, which refuses a root past a twelfth of the process's soft
    /// open-file limit with `MaxFilesWatch` and keeps the roots it has. The
    /// test sets the soft limit to 256 for the start it measures, a budget of
    /// 21 roots, so at most 20 of the 40 links fit beside the project root;
    /// the limit is put back when the test ends. It prints, on lines starting
    /// `fsevents budget:`, the limits, each notice the start gave and how many
    /// of them are `watch <path> warning`, and expects at least one such
    /// warning and an edit at the project root to sync as usual. Every watcher
    /// in the process shares the budget, so it runs alone: `cargo test -p
    /// codegraph-watch --lib <name> -- --ignored --exact --test-threads=1
    /// --nocapture`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "a macOS measurement; run alone with --ignored --exact --test-threads=1"]
    fn symlink_dirs_past_the_fsevents_root_budget_warn_and_the_root_still_syncs() {
        const LINKS: usize = 40;
        const SOFT: libc::rlim_t = 256;
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-fsevents-budget");
        fs::write(dir.path().join("app.ts"), "export const app = 1;\n").unwrap();
        let outside = LinkTarget::new("fsevents-budget");
        for n in 0..LINKS {
            let target = outside.0.join(format!("d{n:02}"));
            fs::create_dir_all(&target).unwrap();
            fs::write(target.join("m.ts"), "export const m = 1;\n").unwrap();
            assert!(
                symlink_at(&target, &dir.path().join(format!("l{n:02}")), true),
                "link {n} must be created"
            );
        }
        let initial = open_file_limit();
        // The first watcher a process starts raises a low soft limit, once per
        // process, so the limit is set only after a first watcher has started
        // and stopped: the start measured below runs under it.
        let first = crate::sync::tests::TestDir::new("watch-fsevents-budget-first");
        let (first_watcher, _, _) = recording_watcher(first.path());
        first_watcher.stop();
        let limit = SoftOpenFileLimit::set(SOFT);

        let synced: Recorded = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&synced);
        let sync_fn: SyncFn = Arc::new(move |paths| {
            sink.lock().unwrap().push(paths);
            Ok(SyncOutcome::default())
        });
        let full_sync_fn: FullSyncFn = Arc::new(|| Ok(SyncOutcome::default()));
        let notices = Arc::new(Mutex::new(Vec::<String>::new()));
        let notice_sink = Arc::clone(&notices);
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(50),
                sync_fn: Some(sync_fn),
                full_sync_fn: Some(full_sync_fn),
                on_sync_error: Some(Arc::new(move |notice| {
                    notice_sink.lock().unwrap().push(notice);
                })),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();
        let soft_after_start = open_file_limit().rlim_cur;
        // Native backends (FSEvents) need a moment before streams report.
        std::thread::sleep(Duration::from_millis(300));
        fs::write(dir.path().join("app.ts"), "export const app = 2;\n").unwrap();
        let root_synced = wait_until(|| saw_path(&synced, "app.ts"));
        watcher.stop();

        let notices = notices.lock().unwrap();
        let warnings = notices
            .iter()
            .filter(|notice| notice.starts_with("watch ") && notice.contains(" warning: "))
            .count();
        let shown = |value: libc::rlim_t| {
            if value == libc::RLIM_INFINITY {
                "unlimited".to_string()
            } else {
                value.to_string()
            }
        };
        let budget = limit.soft / 12;
        // libtest has already printed this test's name on the current line.
        println!();
        println!(
            "fsevents budget: RLIMIT_NOFILE soft={} hard={} when the test began, soft={} once a first watcher had started; soft set to {} for the start, soft/12 = {budget} roots",
            shown(initial.rlim_cur),
            shown(initial.rlim_max),
            shown(limit.original.rlim_cur),
            limit.soft
        );
        println!(
            "fsevents budget: soft limit once the start returned: {}",
            shown(soft_after_start)
        );
        for notice in notices.iter() {
            println!("fsevents budget: notice: {notice}");
        }
        println!(
            "fsevents budget: {LINKS} directory links, {warnings} `watch <path> warning` notices, {} notices in all",
            notices.len()
        );
        println!("fsevents budget: an edit at the project root synced: {root_synced}");
        assert_eq!(
            soft_after_start, limit.soft,
            "the measured start ran under the soft limit this test set"
        );
        assert!(
            warnings > 0,
            "{LINKS} links past a budget of {budget} roots give a `watch <path> warning`: {notices:?}"
        );
        assert!(
            root_synced,
            "an edit at the project root syncs with {LINKS} directory links: {notices:?}"
        );
    }

    /// This process's open-file limits.
    #[cfg(target_os = "macos")]
    fn open_file_limit() -> libc::rlimit {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: getrlimit writes one rlimit through a pointer to a live one.
        let rc = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) };
        assert_eq!(rc, 0, "getrlimit: {}", io::Error::last_os_error());
        limit
    }

    /// The soft open-file limit set for one measurement, the hard limit left
    /// as it is; dropping this puts back the limits it found.
    #[cfg(target_os = "macos")]
    struct SoftOpenFileLimit {
        original: libc::rlimit,
        soft: libc::rlim_t,
    }

    #[cfg(target_os = "macos")]
    impl SoftOpenFileLimit {
        fn set(soft: libc::rlim_t) -> Self {
            let original = open_file_limit();
            let soft = soft.min(original.rlim_max);
            let limit = libc::rlimit {
                rlim_cur: soft,
                rlim_max: original.rlim_max,
            };
            // SAFETY: setrlimit reads one rlimit through a pointer to a live one.
            let rc = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) };
            assert_eq!(rc, 0, "setrlimit: {}", io::Error::last_os_error());
            Self { original, soft }
        }
    }

    #[cfg(target_os = "macos")]
    impl Drop for SoftOpenFileLimit {
        fn drop(&mut self) {
            // SAFETY: as in `set`.
            if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &self.original) } != 0 {
                eprintln!(
                    "fsevents budget: RLIMIT_NOFILE not put back: {}",
                    io::Error::last_os_error()
                );
            }
        }
    }

    // ---- what postpones a pending sync, and coverage after a failed start, a
    // failed read, a mount and a permission change -----------------------------

    /// A stream of events the index keeps nothing of, here a log appended at
    /// the project root and the index's own shared-memory file written, as a
    /// reader of the index does, does not hold back the sync a source edit
    /// owes: it runs while the stream goes on. The stream lasts until that
    /// sync or for ten seconds.
    #[test]
    fn an_event_stream_outside_the_index_does_not_postpone_a_pending_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-foreign-stream");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src/app.ts"),
            "export function app() { return 1; }\n",
        )
        .unwrap();
        let shm = w729_root(dir.path()).join(".codegraph/codegraph.db-shm");
        let db = crate::sync::default_db_path(dir.path()).unwrap();
        let (done_tx, done) = mpsc::channel();
        let watcher = ProjectWatcher::start(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(100),
                inert_for_tests: true,
                db_path: Some(db),
                drift_sentinel: None,
                on_sync_complete: Some(Arc::new(move |outcome| {
                    let _ = done_tx.send(outcome);
                })),
                ..WatchOptions::default()
            },
        )
        .unwrap()
        .unwrap();

        watcher.ingest_event_for_tests("src/app.ts");
        let until = Instant::now() + Duration::from_secs(10);
        let mut foreign_events = 0;
        let mut synced = None;
        while synced.is_none() && Instant::now() < until {
            watcher.ingest_event_for_tests("notes.log");
            watcher.ingest_notify_event_for_tests(Ok(Event::new(EventKind::Access(
                AccessKind::Close(AccessMode::Write),
            ))
            .add_path(shm.clone())));
            foreign_events += 2;
            synced = done.recv_timeout(Duration::from_millis(20)).ok();
        }
        watcher.stop();
        let outcome = synced.unwrap_or_else(|| {
            panic!("no sync ran while {foreign_events} events outside the index went on for 10 s")
        });
        assert_eq!(
            outcome.files_reindexed, 1,
            "the sync reindexes the edited file: {outcome:?}"
        );
        assert_eq!(outcome.trigger_paths, vec!["src/app.ts".to_string()]);
    }

    /// The error notify's FSEvents backend gives when it cannot create or
    /// start its stream.
    fn stream_start_failed() -> notify::Error {
        notify::Error::new(notify::ErrorKind::WatchStartFailed)
    }

    /// FSEvents runs one stream for all of a watcher's paths, and a watch
    /// whose stream fails to start leaves every path without events. A
    /// followed link's watch refused that way twice is asked again until the
    /// stream starts: the start is healthy and gives no partial warning.
    #[test]
    fn symlink_watch_stream_that_fails_to_start_is_retried() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-link-stream-retried");
        let outside = LinkTarget::new("link-stream-retried");
        fs::write(outside.0.join("x.ts"), "export const x = 1;\n").unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        if !symlink_at(&outside.0, &dir.path().join("ext"), true) {
            return;
        }
        let link = w729_root(dir.path()).join("ext");
        let asked = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&asked);
        let refused_link = link.clone();
        let (started, _, notices) = refusing_watcher(dir.path(), move |target| {
            (target == refused_link.as_path() && counter.fetch_add(1, AtomicOrdering::SeqCst) < 2)
                .then(stream_start_failed)
        });
        let watcher = started
            .expect("a link watch refused twice does not fail the start")
            .expect("watching is on for this project");
        let health = watcher.health();
        watcher.stop();
        let notices = notices.lock().unwrap().clone();
        assert_eq!(
            asked.load(AtomicOrdering::SeqCst),
            3,
            "the link's watch is asked until its stream starts; health {health:?}, \
             notices {notices:?}"
        );
        assert_eq!(health, WatchHealth::Healthy, "notices {notices:?}");
        assert!(
            !notices.iter().any(|notice| notice.contains("partial")),
            "a watch that started on a retry gives no partial warning: {notices:?}"
        );
    }

    /// A watch whose stream never starts leaves the watcher without events,
    /// so it reports DISABLED, as when it runs out of file descriptors,
    /// rather than healthy. Here the stream stops at the first watch after
    /// the root's and no later watch of the start starts it again; together
    /// they spend one budget of retries.
    #[test]
    fn a_watch_stream_that_never_starts_is_not_healthy() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-link-stream-never");
        let outside = LinkTarget::new("link-stream-never");
        fs::write(outside.0.join("x.ts"), "export const x = 1;\n").unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        if !symlink_at(&outside.0, &dir.path().join("ext"), true) {
            return;
        }
        let root = w729_root(dir.path());
        let asked: Asked = Arc::default();
        let sink = Arc::clone(&asked);
        let (started, _, notices) = refusing_watcher(dir.path(), move |target| {
            if target == root.as_path() {
                return None;
            }
            sink.lock().unwrap().push(target.to_path_buf());
            Some(stream_start_failed())
        });
        let watcher = started
            .expect("a link watch whose stream never starts does not fail the start")
            .expect("watching is on for this project");
        let health = watcher.health();
        watcher.stop();
        match &health {
            WatchHealth::Disabled { reason } => assert!(
                reason.contains("Failed to start watching"),
                "the reason says the stream did not start: {reason}"
            ),
            other => panic!(
                "a watcher whose stream never started reports DISABLED, got {other:?}; \
                 notices {:?}",
                notices.lock().unwrap()
            ),
        }
        let asked = asked.lock().unwrap().clone();
        assert!(
            asked_with_one_budget(&asked),
            "the start's watches spend one budget of retries: {asked:?}"
        );
    }

    /// FSEvents restarts its one stream on an unwatch as on a watch. A
    /// relink whose unwatch fails because that stream did not start again
    /// leaves every path without events, so it watches the project root
    /// again, which starts the stream with all the paths still registered.
    #[test]
    fn symlink_relink_whose_unwatch_finds_the_stream_stopped_watches_the_root_again() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-relink-stream-stopped");
        let first = LinkTarget::new("relink-stream-first");
        let second = LinkTarget::new("relink-stream-second");
        fs::write(first.0.join("x.ts"), "export const x = 1;\n").unwrap();
        fs::write(second.0.join("y.ts"), "export const y = 1;\n").unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        if !symlink_at(&first.0, &dir.path().join("ext"), true) {
            return;
        }
        let root = w729_root(dir.path());
        let link = root.join("ext");
        let refused = link.clone();
        let (heard, watch_calls) = heard_watch_calls();
        let (watcher, _, full) = fenced_recording_watcher(
            dir.path(),
            WatchOptions {
                watch_calls: Some(watch_calls),
                unwatch_fault: Some(Arc::new(move |path| {
                    (path == refused.as_path()).then(stream_start_failed)
                })),
                ..WatchOptions::default()
            },
        );
        heard.lock().unwrap().clear();
        // A second followed link changes the links: the relink unwatches
        // the first one's watch, and that unwatch finds the stream stopped.
        if !symlink_at(&second.0, &dir.path().join("lib"), true) {
            watcher.stop();
            return;
        }
        let relinked = wait_until(|| full.load(AtomicOrdering::SeqCst) > 0);
        let health = watcher.health();
        watcher.stop();
        let calls = heard.lock().unwrap().clone();
        assert!(
            relinked,
            "the new link is relinked and fully synced: {calls:?}"
        );
        assert!(
            calls.contains(&(WatchCall::Unwatch, link.clone())),
            "the relink unwatches the first link: {calls:?}"
        );
        assert!(
            calls.contains(&(WatchCall::Watch, root.clone())),
            "an unwatch that found the stream stopped watches the root again: {calls:?}"
        );
        assert_eq!(health, WatchHealth::Healthy, "calls {calls:?}");
    }

    /// Every target a start or a relink asked the backend to watch, once per
    /// ask, retries included.
    type Asked = Arc<Mutex<Vec<PathBuf>>>;

    /// Whether the asks spent one budget of retries: each target asked once,
    /// and the retries on top, however many of the targets failed.
    fn asked_with_one_budget(asked: &[PathBuf]) -> bool {
        let targets = asked.iter().collect::<BTreeSet<_>>();
        asked.len() == targets.len() + STREAM_START_RETRIES as usize
    }

    /// How often `target` was asked, and whether `later` was asked after the
    /// last of those asks.
    fn asks_then_later(asked: &[PathBuf], target: &Path, later: &Path) -> (usize, bool) {
        let asks = asked.iter().filter(|ask| ask.as_path() == target).count();
        let last = asked.iter().rposition(|ask| ask.as_path() == target);
        let after = asked.iter().rposition(|ask| ask.as_path() == later);
        (
            asks,
            matches!((last, after), (Some(last), Some(after)) if after > last),
        )
    }

    /// Wait up to twenty seconds for `condition`: a relink that spends its
    /// retries sleeps for one and a half seconds before it goes on.
    fn wait_long_until(mut condition: impl FnMut() -> bool) -> bool {
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until {
            if condition() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        condition()
    }

    /// FSEvents builds its one stream again, with every registered path, at
    /// each watch that changes the paths. A followed link's watch whose
    /// stream still did not start after the retries leaves no path without
    /// events once a later watch of the same start starts the stream: the
    /// start is healthy.
    #[test]
    fn symlink_watch_stream_a_later_watch_starts_leaves_the_start_healthy() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-link-stream-later");
        let first = LinkTarget::new("link-stream-later-first");
        let second = LinkTarget::new("link-stream-later-second");
        fs::write(first.0.join("x.ts"), "export const x = 1;\n").unwrap();
        fs::write(second.0.join("y.ts"), "export const y = 1;\n").unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        if !symlink_at(&first.0, &dir.path().join("ext"), true)
            || !symlink_at(&second.0, &dir.path().join("lib"), true)
        {
            return;
        }
        let root = w729_root(dir.path());
        let refused = root.join("ext");
        let asked: Asked = Arc::default();
        let sink = Arc::clone(&asked);
        let refused_link = refused.clone();
        let (started, _, notices) = refusing_watcher(dir.path(), move |target| {
            sink.lock().unwrap().push(target.to_path_buf());
            (target == refused_link.as_path()).then(stream_start_failed)
        });
        let watcher = started
            .expect("a link watch whose stream did not start does not fail the start")
            .expect("watching is on for this project");
        let health = watcher.health();
        watcher.stop();
        let asked = asked.lock().unwrap().clone();
        let (asks, later) = asks_then_later(&asked, &refused, &root.join("lib"));
        assert_eq!(
            asks,
            1 + STREAM_START_RETRIES as usize,
            "the refused link's watch spends the retries: {asked:?}"
        );
        assert!(
            later,
            "the other link's watch comes after the refused one's: {asked:?}"
        );
        assert_eq!(
            health,
            WatchHealth::Healthy,
            "a later watch started the stream again; notices {:?}",
            notices.lock().unwrap()
        );
    }

    /// A start's or a relink's fault that refuses nothing until `armed`, then
    /// records each target it is asked for and refuses those `refuse` picks
    /// with [`stream_start_failed`].
    fn armed_stream_fault(
        armed: &Arc<AtomicBool>,
        asked: &Asked,
        refuse: impl Fn(&Path) -> bool + Send + Sync + 'static,
    ) -> WatchFaultFn {
        let armed = Arc::clone(armed);
        let sink = Arc::clone(asked);
        Arc::new(move |target| {
            if !armed.load(AtomicOrdering::SeqCst) {
                return None;
            }
            sink.lock().unwrap().push(target.to_path_buf());
            refuse(target).then(stream_start_failed)
        })
    }

    /// A relink's watch whose stream still did not start after the retries
    /// leaves no path without events once a later watch of the same relink
    /// starts the stream again: the watcher stays healthy and its loop goes
    /// on, running the relink's full sync and syncing a later edit.
    #[test]
    fn symlink_relink_whose_stream_a_later_watch_starts_keeps_watching() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-relink-stream-later");
        let first = LinkTarget::new("relink-later-first");
        let second = LinkTarget::new("relink-later-second");
        fs::write(first.0.join("x.ts"), "export const x = 1;\n").unwrap();
        fs::write(second.0.join("y.ts"), "export const y = 1;\n").unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        if !symlink_at(&first.0, &dir.path().join("ext"), true) {
            return;
        }
        let root = w729_root(dir.path());
        let refused = root.join("ext");
        let armed = Arc::new(AtomicBool::new(false));
        let asked: Asked = Arc::default();
        let refused_link = refused.clone();
        let (watcher, synced, full) = fenced_recording_watcher(
            dir.path(),
            WatchOptions {
                watch_fault: Some(armed_stream_fault(&armed, &asked, move |target| {
                    target == refused_link.as_path()
                })),
                ..WatchOptions::default()
            },
        );
        armed.store(true, AtomicOrdering::SeqCst);
        // A second followed link changes the links: the relink watches the
        // first link again, refused, and then the second.
        if !symlink_at(&second.0, &dir.path().join("lib"), true) {
            watcher.stop();
            return;
        }
        let relinked = wait_long_until(|| full.load(AtomicOrdering::SeqCst) > 0);
        fs::write(dir.path().join("src/after.ts"), "export const after = 1;\n").unwrap();
        let edit_synced = wait_long_until(|| saw_path(&synced, "src/after.ts"));
        let health = watcher.health();
        watcher.stop();
        let asked = asked.lock().unwrap().clone();
        assert!(
            relinked,
            "the relink goes on to its full sync; health {health:?}, asked {asked:?}"
        );
        let (asks, later) = asks_then_later(&asked, &refused, &root.join("lib"));
        assert_eq!(
            asks,
            1 + STREAM_START_RETRIES as usize,
            "the refused link's watch spends the retries: {asked:?}"
        );
        assert!(
            later,
            "the new link's watch comes after the refused one's: {asked:?}"
        );
        assert!(
            edit_synced,
            "the loop goes on and syncs a later edit: {:?}",
            synced.lock().unwrap()
        );
        assert_eq!(health, WatchHealth::Healthy, "asked {asked:?}");
    }

    /// A relink none of whose watches starts the stream again leaves every
    /// path without events: the watcher reports DISABLED and its loop stops.
    /// The relink's watches together spend one budget of retries.
    /// A relink whose unwatch stopped the stream, and whose root re-watch and
    /// later watches then fail with another error (FSEvents refuses a watch
    /// over its root budget before it builds the stream again), leaves the
    /// stream down with no watch that started it: the watcher must not stay
    /// healthy.
    #[test]
    fn symlink_relink_whose_unwatch_stopped_the_stream_is_not_healthy_when_no_watch_starts_it() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("relink-unwatch-stopped-other");
        let first = LinkTarget::new("relink-unwatch-stopped-first");
        let second = LinkTarget::new("relink-unwatch-stopped-second");
        fs::write(first.0.join("x.ts"), "export const x = 1;\n").unwrap();
        fs::write(second.0.join("y.ts"), "export const y = 1;\n").unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        if !symlink_at(&first.0, &dir.path().join("ext"), true) {
            return;
        }
        let root = w729_root(dir.path());
        let refused = root.join("ext");
        let armed = Arc::new(AtomicBool::new(false));
        let arm = Arc::clone(&armed);
        let (heard, watch_calls) = heard_watch_calls();
        let (watcher, _, full) = fenced_recording_watcher(
            dir.path(),
            WatchOptions {
                watch_calls: Some(watch_calls),
                unwatch_fault: Some(Arc::new(move |path: &Path| {
                    (path == refused.as_path()).then(stream_start_failed)
                })),
                watch_fault: Some(Arc::new(move |_path: &Path| {
                    arm.load(AtomicOrdering::SeqCst)
                        .then(|| notify::Error::new(notify::ErrorKind::MaxFilesWatch))
                })),
                ..WatchOptions::default()
            },
        );
        armed.store(true, AtomicOrdering::SeqCst);
        heard.lock().unwrap().clear();
        if !symlink_at(&second.0, &dir.path().join("lib"), true) {
            watcher.stop();
            return;
        }
        let done =
            wait_long_until(|| full.load(AtomicOrdering::SeqCst) > 0 || watcher.is_finished());
        let health = watcher.health();
        watcher.stop();
        let calls = heard.lock().unwrap().clone();
        assert!(done, "the relink ran");
        assert!(
            calls.contains(&(WatchCall::Watch, root.clone())),
            "the root re-watch was asked: {calls:?}"
        );
        assert_ne!(
            health,
            WatchHealth::Healthy,
            "no watch started the stream the unwatch stopped"
        );
    }

    #[test]
    fn symlink_relink_whose_stream_never_starts_disables_the_watcher() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-relink-stream-never");
        let first = LinkTarget::new("relink-never-first");
        let second = LinkTarget::new("relink-never-second");
        fs::write(first.0.join("x.ts"), "export const x = 1;\n").unwrap();
        fs::write(second.0.join("y.ts"), "export const y = 1;\n").unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        if !symlink_at(&first.0, &dir.path().join("ext"), true) {
            return;
        }
        let armed = Arc::new(AtomicBool::new(false));
        let asked: Asked = Arc::default();
        let (watcher, _, _) = fenced_recording_watcher(
            dir.path(),
            WatchOptions {
                watch_fault: Some(armed_stream_fault(&armed, &asked, |_| true)),
                ..WatchOptions::default()
            },
        );
        armed.store(true, AtomicOrdering::SeqCst);
        if !symlink_at(&second.0, &dir.path().join("lib"), true) {
            watcher.stop();
            return;
        }
        let stopped = wait_long_until(|| watcher.is_finished());
        let health = watcher.health();
        watcher.stop();
        let asked = asked.lock().unwrap().clone();
        assert!(
            stopped,
            "the loop stops; health {health:?}, asked {asked:?}"
        );
        match &health {
            WatchHealth::Disabled { reason } => assert!(
                reason.contains("Failed to start watching"),
                "the reason says the stream did not start: {reason}"
            ),
            other => panic!("a relink whose stream never started reports DISABLED, got {other:?}"),
        }
        assert!(
            asked_with_one_budget(&asked),
            "the relink's watches spend one budget of retries: {asked:?}"
        );
    }

    /// notify's Windows backend reports a failed read of directory changes and
    /// then ends that watch, a followed link's as the root's. The drift
    /// sentinel that finds the missed changes registers the root watch again,
    /// and each followed link's watch with it.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn symlink_watches_are_registered_again_when_the_sentinel_finds_drift() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-sentinel-relinks");
        let outside = LinkTarget::new("sentinel-relinks");
        fs::write(outside.0.join("x.ts"), "export const x = 1;\n").unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        if !symlink_at(&outside.0, &dir.path().join("ext"), true) {
            return;
        }
        let root = w729_root(dir.path());
        // Drift is found once, after the setup's events are handled.
        let armed = Arc::new(AtomicBool::new(false));
        let arm = Arc::clone(&armed);
        let drift_check_fn: DriftCheckFn = Arc::new(move || {
            Ok(arm
                .swap(false, Ordering::SeqCst)
                .then(|| "1 modified path the watcher never reported".to_string()))
        });
        let (heard, watch_calls) = heard_watch_calls();
        let (watcher, _, full) = fenced_recording_watcher(
            dir.path(),
            WatchOptions {
                watch_calls: Some(watch_calls),
                drift_sentinel: Some(Duration::from_millis(30)),
                drift_check_fn: Some(drift_check_fn),
                ..WatchOptions::default()
            },
        );
        heard.lock().unwrap().clear();
        armed.store(true, Ordering::SeqCst);
        let reconciled = wait_until(|| full.load(AtomicOrdering::SeqCst) > 0);
        watcher.stop();
        let calls = heard.lock().unwrap().clone();
        assert!(reconciled, "the drift runs a full sync: {calls:?}");
        for path in [root.clone(), root.join("ext")] {
            for call in [WatchCall::Unwatch, WatchCall::Watch] {
                assert!(
                    calls.contains(&(call, path.clone())),
                    "the re-watch after drift asks {call:?} of {}: {calls:?}",
                    path.display()
                );
            }
        }
    }

    /// A full sync the loop runs while the test holds it, so the health
    /// while it runs is observable, and the channel that releases it.
    type HeldFullSync = (mpsc::Sender<()>, Arc<AtomicUsize>);

    /// [`logging_watcher`] over [`quiet_options`] whose first full sync waits
    /// for the test to release it.
    fn held_logging_watcher(root: &Path) -> (ProjectWatcher, SyncLog, HeldFullSync) {
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Mutex::new(release_rx);
        let full_started = Arc::new(AtomicUsize::new(0));
        let started = Arc::clone(&full_started);
        let (watcher, log) = logging_watcher(root, quiet_options(), move || {
            if started.fetch_add(1, AtomicOrdering::SeqCst) == 0 {
                release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10))
                    .map_err(|_| anyhow::anyhow!("test never released the sync"))?;
            }
            Ok(())
        });
        (watcher, log, (release_tx, full_started))
    }

    /// Feed `event`, and check that one full sync runs, reported while it
    /// runs as RECOVERING for a reason holding each of `cause`, and that its
    /// commit ends the recovery.
    fn expect_recovering_full_sync(root: &Path, event: Event, cause: &[&str]) {
        let (watcher, log, (release, full_started)) = held_logging_watcher(root);
        watcher.ingest_notify_event_for_tests(Ok(event));
        watcher.flush_for_tests();
        let ran = wait_until(|| full_started.load(AtomicOrdering::SeqCst) == 1);
        let health = watcher.health();
        let _ = release.send(());
        assert!(
            ran,
            "the event runs a full sync; health {health:?}, incremental {:?}",
            log.incremental.lock().unwrap()
        );
        match &health {
            WatchHealth::Recovering { reason } => assert!(
                reason.contains("events may have been lost")
                    && cause.iter().all(|word| reason.contains(word)),
                "the reason names {cause:?}: {reason}"
            ),
            other => panic!("RECOVERING while the full sync runs, got {other:?}"),
        }
        log.full
            .recv_timeout(Duration::from_secs(2))
            .expect("the full sync commits");
        let healthy = wait_until(|| watcher.health() == WatchHealth::Healthy);
        watcher.flush_for_tests();
        let second = log.full.recv_timeout(Duration::from_millis(300)).is_ok();
        watcher.stop();
        assert!(healthy, "the committed full sync ends the recovery");
        assert!(!second, "the event runs one full sync, not two");
        assert!(
            log.incremental.lock().unwrap().is_empty(),
            "the event takes no path-scoped sync"
        );
    }

    /// notify's FSEvents backend reports an unmount as `Remove(Other)`
    /// tagged `mount`, not `unmount` as inotify does. At a watched directory
    /// it takes the files the mount held away without an event each, as
    /// inotify's does: one full sync runs, RECOVERING until it commits.
    #[test]
    fn an_fsevents_unmount_of_a_watched_directory_runs_a_full_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-fsevents-unmount");
        fs::create_dir_all(dir.path().join("mnt")).unwrap();
        let root = w729_root(dir.path());
        expect_recovering_full_sync(
            dir.path(),
            Event::new(EventKind::Remove(RemoveKind::Other))
                .add_path(root.join("mnt"))
                .set_info("mount"),
            &["mnt", "was unmounted"],
        );
    }

    /// A file system mounted at a watched directory brings files no event
    /// names, each of them new to the index: FSEvents reports the mount as
    /// `Create(Other)` tagged `mount`, and one full sync runs.
    #[test]
    fn a_volume_mounted_at_a_watched_directory_runs_a_full_sync() {
        use notify::event::CreateKind;
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-fsevents-mount");
        fs::create_dir_all(dir.path().join("mnt")).unwrap();
        let root = w729_root(dir.path());
        expect_recovering_full_sync(
            dir.path(),
            Event::new(EventKind::Create(CreateKind::Other))
                .add_path(root.join("mnt"))
                .set_info("mount"),
            &["was mounted at", "mnt"],
        );
    }

    /// An unmount of the file system at the project root itself names the
    /// root, which no relative path stands for; it takes every file away
    /// without an event each all the same. Both backends' shapes run one
    /// full sync.
    #[test]
    fn an_unmount_of_the_project_root_runs_a_full_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-root-unmount");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let root = w729_root(dir.path());
        for info in ["unmount", "mount"] {
            expect_recovering_full_sync(
                dir.path(),
                Event::new(EventKind::Remove(RemoveKind::Other))
                    .add_path(root.clone())
                    .set_info(info),
                &["project root", "was unmounted"],
            );
        }
    }

    /// The kernel ends the watch of the project root when the file system
    /// there is unmounted, so the root is watched again once the unmount
    /// reaches the loop: a file written there afterwards syncs.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_unmounted_project_root_is_watched_again() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-root-unmount-rewatch");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let root = w729_root(dir.path());
        let (watcher, synced, full) = recording_watcher(dir.path());
        // What the unmount does to the root's watch.
        watcher
            .watcher
            .lock()
            .unwrap()
            .as_mut()
            .expect("a real backend")
            .unwatch(&root)
            .expect("the root was watched");
        watcher.ingest_notify_event_for_tests(Ok(unmount_event(root.clone())));
        // Answered only once the loop has handled the unmount before it.
        watcher.flush_for_tests();
        // A file written while the full sync is owed would go to that sync.
        let reconciled = wait_until(|| {
            full.load(AtomicOrdering::SeqCst) == 1 && watcher.health() == WatchHealth::Healthy
        });
        assert!(reconciled, "the unmount of the root runs a full sync");
        fs::write(dir.path().join("b.ts"), "export const b = 1;\n").unwrap();
        let written_synced = wait_until(|| saw_path(&synced, "b.ts"));
        watcher.stop();
        assert!(
            written_synced,
            "the project root is watched again: {:?}",
            synced.lock().unwrap()
        );
    }

    /// A watched directory whose permissions change may let the index read
    /// the files in it, or stop it, with no event for any file: notify
    /// reports a chmod of a directory as `Modify(Metadata)` naming the
    /// directory alone. One full sync runs, and the watcher does not report
    /// RECOVERING: no event was lost.
    #[test]
    fn a_permission_change_of_a_watched_directory_runs_a_full_sync() {
        use notify::event::MetadataKind;
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-dir-metadata");
        fs::create_dir_all(dir.path().join("src/sub")).unwrap();
        fs::write(dir.path().join("src/sub/c.ts"), "export const c = 1;\n").unwrap();
        let root = w729_root(dir.path());
        let (watcher, log, (release, full_started)) = held_logging_watcher(dir.path());
        // inotify reports it at the directory's own watch and its parent's.
        for _ in 0..2 {
            watcher.ingest_notify_event_for_tests(Ok(Event::new(EventKind::Modify(
                ModifyKind::Metadata(MetadataKind::Any),
            ))
            .add_path(root.join("src/sub"))));
        }
        watcher.flush_for_tests();
        let ran = wait_until(|| full_started.load(AtomicOrdering::SeqCst) == 1);
        let health = watcher.health();
        let _ = release.send(());
        assert!(
            ran,
            "a permission change of a watched directory runs a full sync; incremental {:?}",
            log.incremental.lock().unwrap()
        );
        assert_eq!(
            health,
            WatchHealth::Healthy,
            "a permission change loses no event"
        );
        log.full
            .recv_timeout(Duration::from_secs(2))
            .expect("the full sync commits");
        watcher.flush_for_tests();
        let second = log.full.recv_timeout(Duration::from_millis(300)).is_ok();
        watcher.stop();
        assert!(!second, "one full sync, not two");
        assert!(
            log.incremental.lock().unwrap().is_empty(),
            "the change takes no path-scoped sync: {:?}",
            log.incremental.lock().unwrap()
        );
    }

    /// Only a watched directory's own metadata change, or a mount, runs the
    /// full sync: a file's metadata change syncs that file alone, and a
    /// creation or a data change reported at a watched directory, or a
    /// creation of no known kind there that is no mount, runs none.
    #[test]
    fn a_file_metadata_change_or_another_event_at_a_watched_directory_runs_no_full_sync() {
        use notify::event::{CreateKind, DataChange, MetadataKind};
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-dir-metadata-guard");
        fs::create_dir_all(dir.path().join("src/sub")).unwrap();
        fs::write(dir.path().join("src/sub/c.ts"), "export const c = 1;\n").unwrap();
        let root = w729_root(dir.path());
        let (watcher, log) = logging_watcher(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(50),
                ..WatchOptions::default()
            },
            || Ok(()),
        );
        for (shape, event) in [
            (
                "a file's permission change",
                Event::new(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)))
                    .add_path(root.join("src/sub/c.ts")),
            ),
            (
                "a creation reported at a watched directory",
                Event::new(EventKind::Create(CreateKind::Folder)).add_path(root.join("src/sub")),
            ),
            (
                "a data change reported at a watched directory",
                Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Any)))
                    .add_path(root.join("src/sub")),
            ),
            (
                "a creation of no known kind at a watched directory",
                Event::new(EventKind::Create(CreateKind::Other)).add_path(root.join("src/sub")),
            ),
        ] {
            watcher.ingest_notify_event_for_tests(Ok(event));
            watcher.flush_for_tests();
            assert!(
                log.full.recv_timeout(Duration::from_millis(300)).is_err(),
                "{shape} runs no full sync"
            );
        }
        watcher.stop();
        let incremental = log.incremental.lock().unwrap().clone();
        assert_eq!(
            incremental,
            vec![vec!["src/sub/c.ts".to_string()]],
            "the file's permission change syncs that file alone"
        );
    }

    /// A `.git` file's metadata change is a file's: the folder holding it is
    /// met as if it had an event of its own, but that is no metadata change
    /// of the folder, so the `.git` goes to a path-scoped sync and no full
    /// sync runs.
    #[test]
    fn a_git_pointer_metadata_change_runs_no_full_sync() {
        use notify::event::MetadataKind;
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-git-pointer-metadata");
        fs::create_dir_all(dir.path().join("lib/src")).unwrap();
        fs::write(dir.path().join("lib/src/a.ts"), "export const a = 1;\n").unwrap();
        fs::write(dir.path().join("lib/.git"), "gitdir: ../.git/modules/lib\n").unwrap();
        let root = w729_root(dir.path());
        let (watcher, log) = logging_watcher(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(50),
                ..WatchOptions::default()
            },
            || Ok(()),
        );
        for (shape, kind) in [
            ("a `.git` file's metadata change", MetadataKind::Any),
            (
                "a `.git` file's permission change",
                MetadataKind::Permissions,
            ),
            ("a `.git` file's owner change", MetadataKind::Ownership),
        ] {
            watcher.ingest_notify_event_for_tests(Ok(Event::new(EventKind::Modify(
                ModifyKind::Metadata(kind),
            ))
            .add_path(root.join("lib/.git"))));
            watcher.flush_for_tests();
            assert!(
                log.full.recv_timeout(Duration::from_millis(300)).is_err(),
                "{shape} runs no full sync"
            );
        }
        watcher.stop();
        let incremental = log.incremental.lock().unwrap().clone();
        assert!(
            incremental
                .iter()
                .any(|paths| paths.iter().any(|p| p == "lib/.git")),
            "the `.git` reaches a path-scoped sync: {incremental:?}"
        );
    }

    /// A mount or an unmount reported at a `.git` file, a file bind-mounted
    /// in place or taken away, changes that file alone: the folder holding it
    /// is met as if it had an event of its own, but no file system came to
    /// or went from the folder, so no full sync runs.
    #[test]
    fn a_mount_or_unmount_at_a_git_pointer_runs_no_full_sync() {
        use notify::event::CreateKind;
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-git-pointer-mount");
        fs::create_dir_all(dir.path().join("lib/src")).unwrap();
        fs::write(dir.path().join("lib/src/a.ts"), "export const a = 1;\n").unwrap();
        fs::write(dir.path().join("lib/.git"), "gitdir: ../.git/modules/lib\n").unwrap();
        let root = w729_root(dir.path());
        let (watcher, log) = logging_watcher(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(50),
                ..WatchOptions::default()
            },
            || Ok(()),
        );
        for (shape, event) in [
            (
                "an inotify unmount at a `.git` file",
                unmount_event(root.join("lib/.git")),
            ),
            (
                "an FSEvents unmount at a `.git` file",
                Event::new(EventKind::Remove(RemoveKind::Other))
                    .add_path(root.join("lib/.git"))
                    .set_info("mount"),
            ),
            (
                "a mount at a `.git` file",
                Event::new(EventKind::Create(CreateKind::Other))
                    .add_path(root.join("lib/.git"))
                    .set_info("mount"),
            ),
        ] {
            watcher.ingest_notify_event_for_tests(Ok(event));
            watcher.flush_for_tests();
            assert!(
                log.full.recv_timeout(Duration::from_millis(300)).is_err(),
                "{shape} runs no full sync"
            );
        }
        watcher.stop();
        let incremental = log.incremental.lock().unwrap().clone();
        assert!(
            incremental
                .iter()
                .any(|paths| paths.iter().any(|p| p == "lib/.git")),
            "the `.git` reaches a path-scoped sync: {incremental:?}"
        );
    }

    /// Each metadata change notify may report at a watched directory that can
    /// change what the index reads below it runs the one full sync: inotify
    /// reports a chmod, chown or utime as `Metadata(Any)`; FSEvents reports a
    /// directory's chmod, chown and ACL change as `Metadata(Ownership)` and
    /// its utime as `Metadata(Any)`; and `Metadata(Permissions)` names a mode
    /// change outright.
    #[test]
    fn a_mode_or_owner_change_of_a_watched_directory_runs_a_full_sync_as_each_kind() {
        use notify::event::MetadataKind;
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-dir-mode-kinds");
        fs::create_dir_all(dir.path().join("src/sub")).unwrap();
        fs::write(dir.path().join("src/sub/c.ts"), "export const c = 1;\n").unwrap();
        let root = w729_root(dir.path());
        let (watcher, log) = logging_watcher(dir.path(), quiet_options(), || Ok(()));
        for (shape, kind) in [
            ("a directory's metadata change", MetadataKind::Any),
            ("a directory's permission change", MetadataKind::Permissions),
            ("a directory's owner change", MetadataKind::Ownership),
        ] {
            watcher.ingest_notify_event_for_tests(Ok(Event::new(EventKind::Modify(
                ModifyKind::Metadata(kind),
            ))
            .add_path(root.join("src/sub"))));
            expect_one_full_sync(&watcher, &log, shape);
        }
        watcher.stop();
        assert!(
            log.incremental.lock().unwrap().is_empty(),
            "the changes take no path-scoped sync: {:?}",
            log.incremental.lock().unwrap()
        );
    }

    /// The metadata changes FSEvents reports at a directory that change no
    /// one's access to it: its extended attributes (`Metadata(Extended)`) and
    /// its Finder information (`Metadata(Other)`), or a time only
    /// (`Metadata(AccessTime)`, `Metadata(WriteTime)`).
    fn directory_metadata_changes_that_keep_access(at: &Path) -> Vec<(&'static str, Event)> {
        use notify::event::MetadataKind;
        let change = |kind| {
            Event::new(EventKind::Modify(ModifyKind::Metadata(kind))).add_path(at.to_path_buf())
        };
        vec![
            (
                "a directory's extended attribute change",
                change(MetadataKind::Extended),
            ),
            (
                "a directory's Finder information change",
                change(MetadataKind::Other).set_info("meta: finder info"),
            ),
            (
                "a directory's access time change",
                change(MetadataKind::AccessTime),
            ),
            (
                "a directory's write time change",
                change(MetadataKind::WriteTime),
            ),
        ]
    }

    /// A metadata change at a watched directory that changes no one's access
    /// to it, such as an extended attribute or Finder information a sync
    /// client writes, queues nothing and runs no full sync.
    #[test]
    fn an_attribute_change_of_a_watched_directory_that_keeps_its_access_runs_no_full_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-dir-xattr");
        fs::create_dir_all(dir.path().join("src/sub")).unwrap();
        fs::write(dir.path().join("src/sub/c.ts"), "export const c = 1;\n").unwrap();
        let root = w729_root(dir.path());
        let (watcher, log) = logging_watcher(dir.path(), quiet_options(), || Ok(()));
        for (shape, event) in directory_metadata_changes_that_keep_access(&root.join("src/sub")) {
            watcher.ingest_notify_event_for_tests(Ok(event));
            let pending = watcher.pending_files();
            assert!(pending.is_empty(), "{shape} queues nothing: {pending:?}");
            watcher.flush_for_tests();
            assert!(
                log.full.recv_timeout(Duration::from_millis(300)).is_err(),
                "{shape} runs no full sync"
            );
        }
        watcher.stop();
        assert!(
            log.incremental.lock().unwrap().is_empty(),
            "nor a path-scoped sync: {:?}",
            log.incremental.lock().unwrap()
        );
    }

    /// A stream of such attribute changes at a watched directory, as a sync
    /// client gives, does not hold back the sync a source edit owes: it runs
    /// while the stream goes on, as the edit's own sync. The stream lasts
    /// until that sync or for ten seconds.
    #[test]
    fn an_attribute_change_stream_at_a_watched_directory_does_not_postpone_a_pending_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-dir-xattr-stream");
        fs::create_dir_all(dir.path().join("src/sub")).unwrap();
        fs::write(dir.path().join("src/sub/c.ts"), "export const c = 1;\n").unwrap();
        fs::write(
            dir.path().join("src/app.ts"),
            "export function app() { return 1; }\n",
        )
        .unwrap();
        let root = w729_root(dir.path());
        let (watcher, log) = logging_watcher(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(100),
                ..WatchOptions::default()
            },
            || Ok(()),
        );
        watcher.ingest_event_for_tests("src/app.ts");
        let until = Instant::now() + Duration::from_secs(10);
        let mut changes = 0;
        while log.incremental.lock().unwrap().is_empty() && Instant::now() < until {
            for (_, event) in directory_metadata_changes_that_keep_access(&root.join("src/sub")) {
                watcher.ingest_notify_event_for_tests(Ok(event));
                changes += 1;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        watcher.stop();
        let incremental = log.incremental.lock().unwrap().clone();
        assert!(
            !incremental.is_empty(),
            "no sync ran while {changes} attribute changes went on for 10 s"
        );
        assert_eq!(
            incremental,
            vec![vec!["src/app.ts".to_string()]],
            "the edit's own sync runs"
        );
        assert!(
            log.full.try_recv().is_err(),
            "the attribute changes run no full sync"
        );
    }

    /// Editing files in a watched directory changes the directory's own
    /// modification time, yet no backend may report that as the directory's
    /// metadata change, or every edit would run a full sync. Ten seconds of
    /// creating, writing, replacing and removing files in one run none.
    #[test]
    fn editing_files_in_a_watched_directory_runs_no_full_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-edits-no-full-sync");
        let sub = dir.path().join("src/sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("keep.ts"), "export const keep = 0;\n").unwrap();
        let (watcher, synced, full) = fenced_recording_watcher(
            dir.path(),
            WatchOptions {
                drift_sentinel: None,
                ..WatchOptions::default()
            },
        );
        let until = Instant::now() + Duration::from_secs(10);
        let mut round = 0;
        while Instant::now() < until {
            round += 1;
            let made = sub.join(format!("made{}.ts", round % 4));
            fs::write(&made, format!("export const made = {round};\n")).unwrap();
            fs::write(
                sub.join("keep.ts"),
                format!("export const keep = {round};\n"),
            )
            .unwrap();
            let staged = sub.join("saved.ts.tmp");
            fs::write(&staged, format!("export const saved = {round};\n")).unwrap();
            fs::rename(&staged, sub.join("saved.ts")).unwrap();
            if round % 2 == 0 {
                fs::remove_file(&made).unwrap();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        // Every event the edits caused comes before this file's.
        fs::write(sub.join("final.ts"), "export const last = 1;\n").unwrap();
        let settled = wait_until(|| saw_path(&synced, "src/sub/final.ts"));
        let full = full.load(AtomicOrdering::SeqCst);
        watcher.stop();
        assert!(settled, "the last edit syncs: {:?}", synced.lock().unwrap());
        assert_eq!(full, 0, "{round} rounds of edits run no full sync");
    }

    /// What one change, with no event and no flush after it, made an inert
    /// watcher sync within ten seconds: whether it ran a full sync, and the
    /// paths it synced one by one. The project holds a watched `src/sub` and
    /// ignores `config/`.
    fn syncs_after_one_change(
        label: &str,
        change: impl FnOnce(&ProjectWatcher, &Path, &Path),
    ) -> (bool, Vec<Vec<String>>) {
        let dir = crate::sync::tests::TestDir::new(label);
        fs::write(dir.path().join(".gitignore"), "config/\n").unwrap();
        fs::create_dir_all(dir.path().join("src/sub")).unwrap();
        fs::write(dir.path().join("src/sub/c.ts"), "export const c = 1;\n").unwrap();
        let (watcher, log) = logging_watcher(
            dir.path(),
            WatchOptions {
                debounce: Duration::from_millis(100),
                ..WatchOptions::default()
            },
            || Ok(()),
        );
        change(&watcher, dir.path(), &w729_root(dir.path()));
        let until = Instant::now() + Duration::from_secs(10);
        let mut full = false;
        while !full && log.incremental.lock().unwrap().is_empty() && Instant::now() < until {
            full = log.full.recv_timeout(Duration::from_millis(50)).is_ok();
        }
        watcher.stop();
        let incremental = log.incremental.lock().unwrap().clone();
        (full, incremental)
    }

    /// Each kind of change that queues a path restarts the wait before the
    /// sync, so each runs its sync on its own, with no later event or flush:
    /// a reloaded control file, a removed watched directory and a watched
    /// directory's permission change run the full sync they owe, and a new
    /// ignored `config/` already holding a theme marker hands the marker on.
    #[test]
    fn each_kind_of_queued_change_runs_its_sync_on_its_own() {
        use notify::event::{CreateKind, MetadataKind};
        let _env = crate::test_env::env_guard();

        let (full, incremental) =
            syncs_after_one_change("watch-alone-control", |watcher, dir, _| {
                fs::write(dir.join(".gitignore"), "config/\ndist/\n").unwrap();
                watcher.ingest_event_for_tests(".gitignore");
            });
        assert!(
            full,
            "a reloaded control file runs its full sync: {incremental:?}"
        );

        let (full, incremental) =
            syncs_after_one_change("watch-alone-removed-dir", |watcher, dir, _| {
                fs::remove_dir_all(dir.join("src/sub")).unwrap();
                watcher.ingest_removed_dir_for_tests("src/sub");
            });
        assert!(
            full,
            "a removed watched directory runs its full sync: {incremental:?}"
        );

        let (full, incremental) =
            syncs_after_one_change("watch-alone-dir-metadata", |watcher, _, root| {
                watcher.ingest_notify_event_for_tests(Ok(Event::new(EventKind::Modify(
                    ModifyKind::Metadata(MetadataKind::Any),
                ))
                .add_path(root.join("src/sub"))));
            });
        assert!(
            full,
            "a watched directory's permission change runs its full sync: {incremental:?}"
        );

        let (full, incremental) =
            syncs_after_one_change("watch-alone-theme-folder", |watcher, dir, root| {
                fs::create_dir_all(dir.join("config")).unwrap();
                fs::write(dir.join("config/settings_schema.json"), "[]").unwrap();
                watcher.ingest_notify_event_for_tests(Ok(Event::new(EventKind::Create(
                    CreateKind::Folder,
                ))
                .add_path(root.join("config"))));
            });
        assert!(!full, "a new theme folder owes no full sync");
        assert_eq!(
            incremental,
            vec![vec!["config/settings_schema.json".to_string()]],
            "a new ignored config/ hands on the marker it already holds"
        );
    }

    // ---- a followed link that stops or starts resolving (IDX-D2) ------------

    /// The rows that make up an index's graph, each table's rows sorted:
    /// nodes, edges, unresolved references and files, without timestamps or
    /// row ids, then the record of the links the index was built through
    /// ([`FOLLOWED_LINKS_KEY`](crate::link_state::FOLLOWED_LINKS_KEY)), each
    /// target under `beside` written as `<beside>/…`, so that two projects
    /// beside directories of their own compare. Read under a shared lease, so
    /// a live watcher's sync is never read half done.
    #[cfg(target_os = "linux")]
    fn graph_rows(root: &Path, beside: &Path) -> Vec<String> {
        let paths = crate::sync::index_paths(root).unwrap();
        let store = codegraph_store::Store::open_for_read(
            &paths,
            Instant::now() + Duration::from_secs(30),
            || false,
        )
        .expect("open the index for reading");
        let connection = store.connection();
        let mut rows = Vec::new();
        for (table, query) in [
            (
                "nodes",
                "SELECT id, kind, name, qualified_name, file_path, language, start_line, end_line, \
                 start_column, end_column, docstring, signature, visibility, is_exported, is_async, \
                 is_static, is_abstract, decorators, type_parameters, return_type FROM nodes",
            ),
            (
                "edges",
                "SELECT source, target, kind, metadata, line, col, provenance FROM edges",
            ),
            (
                "unresolved_refs",
                "SELECT from_node_id, reference_name, reference_kind, line, col, candidates, \
                 file_path, language, reference_subkind FROM unresolved_refs",
            ),
            (
                "files",
                "SELECT path, content_hash, language, size, node_count, errors, generated FROM files",
            ),
        ] {
            let mut statement = connection.prepare(query).unwrap();
            let columns = statement.column_count();
            let mut table_rows = statement
                .query_map([], |row| {
                    (0..columns)
                        .map(|column| row.get::<_, rusqlite::types::Value>(column))
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .unwrap()
                .map(|row| format!("{table} {:?}", row.unwrap()))
                .collect::<Vec<_>>();
            table_rows.sort();
            rows.extend(table_rows);
        }
        let beside = fs::canonicalize(beside).unwrap();
        let record = store
            .get_project_metadata(crate::link_state::FOLLOWED_LINKS_KEY)
            .unwrap()
            .map(|record| {
                serde_json::from_str::<Vec<(String, String, String)>>(&record)
                    .unwrap()
                    .into_iter()
                    .map(|(relative, canonical, kind)| {
                        let canonical = match Path::new(&canonical).strip_prefix(&beside) {
                            Ok(rest) => format!("<beside>/{}", rest.display()),
                            Err(_) => canonical,
                        };
                        (relative, canonical, kind)
                    })
                    .collect::<Vec<_>>()
            });
        rows.push(format!(
            "project_metadata {} {record:?}",
            crate::link_state::FOLLOWED_LINKS_KEY
        ));
        rows
    }

    /// Whether a directory's mode can keep this process out of it: not when
    /// its effective user, the owner of a file it creates, is root.
    #[cfg(target_os = "linux")]
    fn modes_apply(dir: &Path) -> bool {
        use std::os::unix::fs::MetadataExt as _;
        let probe = dir.join("owner-probe");
        fs::write(&probe, "").unwrap();
        let root = fs::metadata(&probe).unwrap().uid() == 0;
        fs::remove_file(&probe).unwrap();
        if root {
            eprintln!("running as root, whom no directory mode keeps out: the mode cases skip");
        }
        !root
    }

    /// Which link of a [`LinkedProject`] leads outside it.
    #[cfg(target_os = "linux")]
    #[derive(Debug, Clone, Copy)]
    enum OutsideLink {
        /// `src/lib`, a directory link to `priv/lib`, which holds `shared.ts`.
        Dir,
        /// `src/x.ts`, a file link to `priv/x.ts`.
        File,
        /// `src/lib` as in [`Dir`](Self::Dir), and in `priv/lib` the link
        /// `deep` to `q/deep`, which holds `b.ts`: the scan reaches it as
        /// `src/lib/deep`, and the watch walk never meets it.
        NestedDir,
        /// `src/lib` as in [`Dir`](Self::Dir); in `priv/lib` the link `mid`
        /// to `pm/mid`, which holds `c.ts`, and in `pm/mid` the link `deep`
        /// to `q/deep`, which holds `b.ts`: `src/lib/mid/deep`, two links
        /// below the followed one.
        NestedTwice,
        /// `src/x.ts`, a file link to the link `priv/cur.ts`, which leads to
        /// `priv/v1.ts`, the file that defines `shared`; `priv/v2.ts` defines
        /// another function.
        FileChain,
    }

    /// A change to the directories beside a [`LinkedProject`], by their
    /// names there, or a link made in the project.
    #[cfg(target_os = "linux")]
    #[derive(Debug, Clone, Copy)]
    enum OutsideChange {
        Mode(&'static str, u32),
        Rename(&'static str, &'static str),
        /// The link at the first name made again, to lead to the second.
        Retarget(&'static str, &'static str),
        /// A link made in the project at the first name, to lead to the
        /// second name beside it, which need not exist.
        Link(&'static str, &'static str),
    }

    /// A project whose `app.ts` imports a file behind a link to `priv/`, a
    /// directory beside the project ([`OutsideLink`]). Puts the directories
    /// beside it back to 0755 on drop, so they can be removed.
    #[cfg(target_os = "linux")]
    struct LinkedProject {
        dir: crate::sync::tests::TestDir,
        outside: LinkTarget,
    }

    #[cfg(target_os = "linux")]
    impl LinkedProject {
        const SHARED: &'static str = "export function shared(): number {\n  return 2;\n}\n";
        const OTHER: &'static str = "export function other(): number {\n  return 3;\n}\n";

        /// `None` when no symlink can be made here.
        fn new(name: &str, link: OutsideLink) -> Option<Self> {
            let dir = crate::sync::tests::TestDir::new(name);
            let outside = LinkTarget::new(name);
            for (file, text) in [
                ("priv/lib/shared.ts", Self::SHARED),
                ("priv/x.ts", Self::SHARED),
                ("priv/v1.ts", Self::SHARED),
                ("priv/v2.ts", Self::OTHER),
                ("priv/notes.txt", "notes\n"),
                ("pm/mid/c.ts", Self::OTHER),
                ("q/deep/b.ts", Self::OTHER),
            ] {
                let file = outside.0.join(file);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
            fs::create_dir_all(dir.path().join("src")).unwrap();
            let (target, at, import) = match link {
                OutsideLink::Dir | OutsideLink::NestedDir | OutsideLink::NestedTwice => {
                    ("priv/lib", "src/lib", "./src/lib/shared")
                }
                OutsideLink::File => ("priv/x.ts", "src/x.ts", "./src/x"),
                OutsideLink::FileChain => ("priv/cur.ts", "src/x.ts", "./src/x"),
            };
            // The links beside the project: (target, link, to a directory).
            let beside: &[(&str, &str, bool)] = match link {
                OutsideLink::Dir | OutsideLink::File => &[],
                OutsideLink::NestedDir => &[("q/deep", "priv/lib/deep", true)],
                OutsideLink::NestedTwice => &[
                    ("pm/mid", "priv/lib/mid", true),
                    ("q/deep", "pm/mid/deep", true),
                ],
                OutsideLink::FileChain => &[("priv/v1.ts", "priv/cur.ts", false)],
            };
            fs::write(
                dir.path().join("app.ts"),
                format!("import {{ shared }} from '{import}';\nexport const app = shared();\n"),
            )
            .unwrap();
            let linked = beside.iter().all(|&(target, at, is_dir)| {
                symlink_at(&outside.0.join(target), &outside.0.join(at), is_dir)
            }) && symlink_at(
                &outside.0.join(target),
                &dir.path().join(at),
                !matches!(link, OutsideLink::File | OutsideLink::FileChain),
            );
            linked.then_some(Self { dir, outside })
        }

        fn root(&self) -> &Path {
            self.dir.path()
        }

        fn change(&self, changes: &[OutsideChange]) {
            use std::os::unix::fs::PermissionsExt as _;
            for change in changes {
                match *change {
                    OutsideChange::Mode(name, mode) => fs::set_permissions(
                        self.outside.0.join(name),
                        fs::Permissions::from_mode(mode),
                    )
                    .unwrap(),
                    OutsideChange::Rename(from, to) => {
                        fs::rename(self.outside.0.join(from), self.outside.0.join(to)).unwrap();
                    }
                    OutsideChange::Retarget(link, to) => {
                        let link = self.outside.0.join(link);
                        fs::remove_file(&link).unwrap();
                        assert!(symlink_at(&self.outside.0.join(to), &link, false));
                    }
                    OutsideChange::Link(at, to) => {
                        assert!(symlink_at(
                            &self.outside.0.join(to),
                            &self.root().join(at),
                            false
                        ));
                    }
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for LinkedProject {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt as _;
            for name in ["priv", "priv0", "priv2", "priv/lib", "pm", "q"] {
                let _ = fs::set_permissions(
                    self.outside.0.join(name),
                    fs::Permissions::from_mode(0o755),
                );
            }
        }
    }

    /// How long a live watcher may take, after a link case's change, to bring
    /// its index level with a fresh index of the changed disk.
    #[cfg(target_os = "linux")]
    const LINK_CASE_WITHIN: Duration = Duration::from_secs(5);

    /// A link case's watcher options: the links read again every 200 ms.
    #[cfg(target_os = "linux")]
    fn rechecking() -> WatchOptions {
        WatchOptions {
            link_recheck: Some(Duration::from_millis(200)),
            ..WatchOptions::default()
        }
    }

    /// A live watcher (inotify) over a [`LinkedProject`]: `before` is applied
    /// before the index is built and the watcher starts, `change` once the
    /// watcher has handled its setup. Within [`LINK_CASE_WITHIN`] of the
    /// change, the watched index must equal a fresh index of the changed disk,
    /// its graph and its record of the links it follows ([`graph_rows`]); the
    /// wait ends as soon as a sync the watcher ran leaves it so.
    #[cfg(target_os = "linux")]
    fn link_case(
        case: &str,
        link: OutsideLink,
        before: &[OutsideChange],
        change: &[OutsideChange],
        options: WatchOptions,
    ) {
        let Some(watch) = LinkedProject::new(&format!("link-{case}-watch"), link) else {
            return;
        };
        let modes = before
            .iter()
            .chain(change)
            .any(|change| matches!(change, OutsideChange::Mode(..)));
        if modes && !modes_apply(watch.root()) {
            return;
        }
        watch.change(before);
        crate::sync::sync_project_once(watch.root()).expect("index the watched project");
        let (completed, on_sync_complete) = sync_completions();
        let watcher = ProjectWatcher::start(
            watch.root(),
            WatchOptions {
                debounce: Duration::from_millis(50),
                // No periodic full reconcile: the case is what the watcher
                // notices of the change itself.
                drift_sentinel: None,
                on_sync_complete: Some(on_sync_complete),
                ..options
            },
        )
        .unwrap()
        .unwrap();
        fence_setup_events(watch.root(), &completed);

        let fresh = LinkedProject::new(&format!("link-{case}-fresh"), link)
            .expect("the watched project's links could be made");
        fs::copy(
            watch.root().join(SETUP_FENCE),
            fresh.root().join(SETUP_FENCE),
        )
        .unwrap();
        fresh.change(before);
        fresh.change(change);
        crate::sync::sync_project_once(fresh.root()).expect("index the fresh project");
        let fresh = graph_rows(fresh.root(), &fresh.outside.0);
        assert_ne!(
            graph_rows(watch.root(), &watch.outside.0),
            fresh,
            "[{case}] the change is one the index must follow"
        );

        completed.lock().unwrap().clear();
        watch.change(change);
        let deadline = Instant::now() + LINK_CASE_WITHIN;
        let mut checked = 0;
        let converged = loop {
            let syncs = completed.lock().unwrap().len();
            if syncs > checked {
                checked = syncs;
                if graph_rows(watch.root(), &watch.outside.0) == fresh {
                    break true;
                }
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let syncs = completed.lock().unwrap().clone();
        watcher.stop();
        if !converged {
            let rows = graph_rows(watch.root(), &watch.outside.0);
            let watch_only = rows
                .iter()
                .filter(|row| !fresh.contains(row))
                .collect::<Vec<_>>();
            let fresh_only = fresh
                .iter()
                .filter(|row| !rows.contains(row))
                .collect::<Vec<_>>();
            panic!(
                "[{case}] {LINK_CASE_WITHIN:?} after the change the watched index is not a fresh \
                 index of the disk; syncs run: {syncs:?}; watch-only rows: {watch_only:#?}; \
                 fresh-only rows: {fresh_only:#?}"
            );
        }
    }

    /// `priv`, the directory above the target of the followed directory link
    /// `src/lib`, loses its search bit (0644, then in a case of its own 0000):
    /// the link no longer resolves, so a fresh index holds nothing behind it.
    /// `priv` is in no watch, so no event reports the change.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_whose_target_parent_loses_its_search_bit_leaves_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        for mode in [0o644, 0o000] {
            link_case(
                &format!("parent-{mode:04o}"),
                OutsideLink::Dir,
                &[],
                &[OutsideChange::Mode("priv", mode)],
                rechecking(),
            );
        }
    }

    /// `priv`, above the target of the followed directory link `src/lib`, is
    /// renamed: the link dangles. No event reports it.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_whose_target_parent_is_renamed_leaves_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        link_case(
            "parent-renamed",
            OutsideLink::Dir,
            &[],
            &[OutsideChange::Rename("priv", "priv2")],
            rechecking(),
        );
    }

    /// `priv` had no search bit when the index was built and the watcher
    /// started, so the scan did not follow `src/lib`; it gets the bit back,
    /// and a fresh index holds `src/lib/shared.ts`. No event reports it.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_whose_target_parent_gets_its_search_bit_back_returns_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        link_case(
            "parent-restored",
            OutsideLink::Dir,
            &[OutsideChange::Mode("priv", 0o644)],
            &[OutsideChange::Mode("priv", 0o755)],
            rechecking(),
        );
    }

    /// `priv` was renamed away when the index was built, so `src/lib`
    /// dangled; it is renamed back, and the link resolves again. No event
    /// reports it.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_whose_target_parent_is_renamed_back_returns_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        link_case(
            "parent-renamed-back",
            OutsideLink::Dir,
            &[OutsideChange::Rename("priv", "priv0")],
            &[OutsideChange::Rename("priv0", "priv")],
            rechecking(),
        );
    }

    /// The file link `src/x.ts` leads to `priv/x.ts`, in a directory no index
    /// path covers; `priv` loses its search bit, so the link no longer
    /// resolves. No event reports it.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_file_link_whose_target_parent_loses_its_search_bit_leaves_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        link_case(
            "file-parent-0644",
            OutsideLink::File,
            &[],
            &[OutsideChange::Mode("priv", 0o644)],
            rechecking(),
        );
    }

    /// `q`, the directory above the target of `priv/lib/deep`, a link below
    /// the followed directory link `src/lib`, had no search bit when the index
    /// was built and the watcher started, so the scan did not follow
    /// `src/lib/deep`; it gets the bit back, and a fresh index holds
    /// `src/lib/deep/b.ts`. The watch walk never meets that link, and no event
    /// reports the change.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_nested_whose_target_parent_gets_its_search_bit_back_returns_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        link_case(
            "nested-restored",
            OutsideLink::NestedDir,
            &[OutsideChange::Mode("q", 0o644)],
            &[OutsideChange::Mode("q", 0o755)],
            rechecking(),
        );
    }

    /// The same two links further down: `src/lib/mid` is followed, and
    /// `src/lib/mid/deep`, below it, did not resolve when the watcher started
    /// (`q` had no search bit); `q` gets the bit back.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_nested_twice_whose_target_parent_gets_its_bit_back_returns_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        link_case(
            "nested-twice-restored",
            OutsideLink::NestedTwice,
            &[OutsideChange::Mode("q", 0o644)],
            &[OutsideChange::Mode("q", 0o755)],
            rechecking(),
        );
    }

    /// Guard: the link below the followed one resolved when the watcher
    /// started; `q` loses its search bit, so `src/lib/deep` no longer
    /// resolves.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_nested_whose_target_parent_loses_its_search_bit_leaves_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        link_case(
            "nested-left",
            OutsideLink::NestedDir,
            &[],
            &[OutsideChange::Mode("q", 0o644)],
            rechecking(),
        );
    }

    /// The file link `src/x.ts` leads through `priv/cur.ts`, a link beside the
    /// project, to the file the index holds as `src/x.ts`. `priv/cur.ts` is
    /// made again to lead to another file: `src/x.ts` is still a followed file
    /// link, but it holds another file, and the index's record of the links
    /// it follows names that file as a fresh index's does. No event reports
    /// it.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_file_link_whose_outside_chain_is_retargeted_follows_it_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        link_case(
            "file-chain-away",
            OutsideLink::FileChain,
            &[],
            &[OutsideChange::Retarget("priv/cur.ts", "priv/v2.ts")],
            rechecking(),
        );
    }

    /// The same chain the other way: `priv/cur.ts` led to `priv/v2.ts` when
    /// the index was built and the watcher started, and is made again to lead
    /// back to `priv/v1.ts`.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_file_link_whose_outside_chain_is_retargeted_back_follows_it_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        link_case(
            "file-chain-back",
            OutsideLink::FileChain,
            &[OutsideChange::Retarget("priv/cur.ts", "priv/v2.ts")],
            &[OutsideChange::Retarget("priv/cur.ts", "priv/v1.ts")],
            rechecking(),
        );
    }

    /// A link case's watcher options with the recheck on but not due within
    /// the case's wait: what reads the links again is a reload an event runs.
    #[cfg(target_os = "linux")]
    fn rechecking_late() -> WatchOptions {
        WatchOptions {
            link_recheck: Some(Duration::from_secs(3600)),
            ..WatchOptions::default()
        }
    }

    /// `priv/cur.ts`, beside the project, is made again to lead to another
    /// file, and right after it `src/notes.txt`, a link to a text file that
    /// the scan meets and does not follow, is made in the project. Making it
    /// reads the links again, and they read as they were, but `src/x.ts`
    /// leads to another file: that reload must run the full reconcile the
    /// recheck would have run, before any recheck is due.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_file_chain_retargeted_then_a_text_link_made_follows_it_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        link_case(
            "file-chain-then-unfollowed",
            OutsideLink::FileChain,
            &[],
            &[
                OutsideChange::Retarget("priv/cur.ts", "priv/v2.ts"),
                OutsideChange::Link("src/notes.txt", "priv/notes.txt"),
            ],
            rechecking_late(),
        );
    }

    /// The same with `src/gone.ts`, a link that leads nowhere, made after the
    /// retarget.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_file_chain_retargeted_then_a_dangling_link_made_follows_it_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        link_case(
            "file-chain-then-dangling",
            OutsideLink::FileChain,
            &[],
            &[
                OutsideChange::Retarget("priv/cur.ts", "priv/v2.ts"),
                OutsideChange::Link("src/gone.ts", "priv/gone.ts"),
            ],
            rechecking_late(),
        );
    }

    /// `src/lib/deep`, below the followed `src/lib`, leads nowhere when the
    /// watcher starts (`q`, above its target, has no search bit), so the
    /// start's scan meets it and does not follow it; `q` gets the bit back
    /// between that scan and the reads after it. The watcher must not take
    /// the read after the scan for what the scan found: within
    /// [`LINK_CASE_WITHIN`] its index equals a fresh index of the disk, and
    /// an edit behind the link then syncs as the watched directory's own.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_nested_link_that_resolves_during_the_start_scan_is_followed_under_a_live_watcher() {
        use std::os::unix::fs::PermissionsExt as _;
        let _env = crate::test_env::env_guard();
        let Some(watch) = LinkedProject::new("link-start-scan-watch", OutsideLink::NestedDir)
        else {
            return;
        };
        if !modes_apply(watch.root()) {
            return;
        }
        watch.change(&[OutsideChange::Mode("q", 0o644)]);
        crate::sync::sync_project_once(watch.root()).expect("index the watched project");
        let fresh_index = |edited: bool| {
            let fresh = LinkedProject::new(
                &format!("link-start-scan-fresh-{edited}"),
                OutsideLink::NestedDir,
            )
            .expect("the watched project's links could be made");
            if edited {
                fs::write(fresh.outside.0.join("q/deep/b.ts"), LinkedProject::SHARED).unwrap();
            }
            crate::sync::sync_project_once(fresh.root()).expect("index the fresh project");
            graph_rows(fresh.root(), &fresh.outside.0)
        };
        let fresh = fresh_index(false);
        assert_ne!(
            graph_rows(watch.root(), &watch.outside.0),
            fresh,
            "the change is one the index must follow"
        );

        let counts = Arc::new(LinkRecheckCounts::default());
        let q = watch.outside.0.join("q");
        counts.after_scan.set(move || {
            fs::set_permissions(&q, fs::Permissions::from_mode(0o755)).unwrap();
        });
        let (completed, on_sync_complete) = sync_completions();
        let watcher = ProjectWatcher::start(
            watch.root(),
            WatchOptions {
                debounce: Duration::from_millis(50),
                drift_sentinel: None,
                on_sync_complete: Some(on_sync_complete),
                link_recheck_counts: Some(Arc::clone(&counts)),
                ..rechecking()
            },
        )
        .unwrap()
        .unwrap();
        assert!(
            counts.after_scan.0.lock().unwrap().is_none(),
            "the start read the links from a scan"
        );
        // Whether, within LINK_CASE_WITHIN, a sync the watcher ran from the
        // `seen`-th on leaves the watched index equal to `want`.
        let converges = |want: &[String], seen: usize| {
            let deadline = Instant::now() + LINK_CASE_WITHIN;
            let mut checked = seen;
            loop {
                let syncs = completed.lock().unwrap().len();
                if syncs > checked {
                    checked = syncs;
                    if graph_rows(watch.root(), &watch.outside.0) == want {
                        return true;
                    }
                }
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        let followed = converges(&fresh, 0);
        let syncs = completed.lock().unwrap().len();
        fs::write(watch.outside.0.join("q/deep/b.ts"), LinkedProject::SHARED).unwrap();
        let edited = followed && converges(&fresh_index(true), syncs);
        let recorded = completed.lock().unwrap().clone();
        watcher.stop();
        assert!(
            followed,
            "{LINK_CASE_WITHIN:?} after the start the watched index is not a fresh index of the \
             disk; syncs run: {recorded:?}"
        );
        assert!(
            edited,
            "an edit behind src/lib/deep left the watched index unlike a fresh one; syncs run: \
             {recorded:?}"
        );
    }

    /// Guard: `priv/lib`, the followed link's target directory itself, loses
    /// its search bit (0644) or every bit (0000). It is watched, so its mode
    /// change is reported and runs the full reconcile a watched directory's
    /// mode change runs, with no link recheck.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_target_directory_whose_mode_changes_converges_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        for mode in [0o644, 0o000] {
            link_case(
                &format!("target-{mode:04o}"),
                OutsideLink::Dir,
                &[],
                &[OutsideChange::Mode("priv/lib", mode)],
                // The recheck off: the mode change's own event is what syncs.
                WatchOptions {
                    link_recheck: None,
                    ..WatchOptions::default()
                },
            );
        }
    }

    /// What `jb`, beside a [`JvmBuildProject`], is: the target of its `build`
    /// link.
    #[cfg(target_os = "linux")]
    #[derive(Debug, Clone, Copy)]
    enum JvmBuildTarget {
        /// Nothing: the link dangles.
        Missing,
        /// A directory holding `B.java`, the class `com.x.build.B`.
        Dir,
        /// A file.
        File,
    }

    /// A Java project whose `App.java` imports `com.x.build.B`, and the link
    /// `build` in the package directory `com/x` that leads to `jb` beside the
    /// project ([`JvmBuildTarget`]). The scan prunes `build` by its name, but
    /// in a JVM package path it keeps a link of that name while the link leads
    /// to a directory (#1642): whether it prunes the link follows the link's
    /// target. The link sits at `src/main/java/com/x/build` in the project, or
    /// (`nested`) at the same path in `ext/`, a directory beside the project
    /// that the project's followed link `ext` leads to, where the watch walk
    /// never meets it.
    #[cfg(target_os = "linux")]
    struct JvmBuildProject {
        dir: crate::sync::tests::TestDir,
        outside: LinkTarget,
    }

    #[cfg(target_os = "linux")]
    impl JvmBuildProject {
        const APP: &'static str =
            "package com.x;\n\nimport com.x.build.B;\n\nclass App {\n  B b;\n}\n";
        const B: &'static str = "package com.x.build;\n\npublic class B {}\n";

        /// `None` when no symlink can be made here.
        fn new(name: &str, nested: bool) -> Option<Self> {
            let dir = crate::sync::tests::TestDir::new(name);
            let outside = LinkTarget::new(name);
            let app = dir.path().join("src/main/java/com/x/App.java");
            fs::create_dir_all(app.parent().unwrap()).unwrap();
            fs::write(app, Self::APP).unwrap();
            let package = if nested {
                let ext = outside.0.join("ext");
                fs::create_dir_all(ext.join("src/main/java/com/x")).unwrap();
                if !symlink_at(&ext, &dir.path().join("ext"), true) {
                    return None;
                }
                ext
            } else {
                dir.path().to_path_buf()
            };
            let link = package.join("src/main/java/com/x/build");
            symlink_at(&outside.0.join("jb"), &link, true).then_some(Self { dir, outside })
        }

        fn root(&self) -> &Path {
            self.dir.path()
        }

        /// Make `jb` what `target` says.
        fn set(&self, target: JvmBuildTarget) {
            let jb = self.outside.0.join("jb");
            match fs::symlink_metadata(&jb) {
                Ok(meta) if meta.is_dir() => fs::remove_dir_all(&jb).unwrap(),
                Ok(_) => fs::remove_file(&jb).unwrap(),
                Err(_) => {}
            }
            match target {
                JvmBuildTarget::Missing => {}
                JvmBuildTarget::Dir => {
                    fs::create_dir(&jb).unwrap();
                    fs::write(jb.join("B.java"), Self::B).unwrap();
                }
                JvmBuildTarget::File => fs::write(&jb, Self::B).unwrap(),
            }
        }
    }

    /// A live watcher (inotify, the links read again every 200 ms) over a
    /// [`JvmBuildProject`] whose link target goes through `steps`: the index
    /// is built and the watcher started with the first, and within
    /// [`LINK_CASE_WITHIN`] of each later one the watched index must equal a
    /// fresh index of the disk, its graph and its record of the links it
    /// follows ([`graph_rows`]). `jb` is in no watch while it is no directory
    /// the index follows, so nothing but the recheck can notice it appear.
    /// Skipped as root.
    #[cfg(target_os = "linux")]
    fn jvm_build_case(case: &str, nested: bool, steps: &[JvmBuildTarget]) {
        use std::os::unix::fs::MetadataExt as _;
        let Some(watch) = JvmBuildProject::new(&format!("jvm-{case}-watch"), nested) else {
            return;
        };
        if fs::metadata(watch.root()).unwrap().uid() == 0 {
            eprintln!("running as root: the JVM build link cases skip");
            return;
        }
        watch.set(steps[0]);
        crate::sync::sync_project_once(watch.root()).expect("index the watched project");
        let (completed, on_sync_complete) = sync_completions();
        let watcher = ProjectWatcher::start(
            watch.root(),
            WatchOptions {
                debounce: Duration::from_millis(50),
                // No periodic full reconcile: the case is what the watcher
                // notices of the change itself.
                drift_sentinel: None,
                on_sync_complete: Some(on_sync_complete),
                ..rechecking()
            },
        )
        .unwrap()
        .unwrap();
        fence_setup_events(watch.root(), &completed);
        let mut failure = None;
        for (step, &target) in steps.iter().enumerate().skip(1) {
            let fresh = JvmBuildProject::new(&format!("jvm-{case}-fresh-{step}"), nested)
                .expect("the watched project's links could be made");
            fs::copy(
                watch.root().join(SETUP_FENCE),
                fresh.root().join(SETUP_FENCE),
            )
            .unwrap();
            fresh.set(target);
            crate::sync::sync_project_once(fresh.root()).expect("index the fresh project");
            let fresh = graph_rows(fresh.root(), &fresh.outside.0);
            assert_ne!(
                graph_rows(watch.root(), &watch.outside.0),
                fresh,
                "[{case} {step}: {target:?}] the change is one the index must follow"
            );
            completed.lock().unwrap().clear();
            watch.set(target);
            let deadline = Instant::now() + LINK_CASE_WITHIN;
            let mut checked = 0;
            let converged = loop {
                let syncs = completed.lock().unwrap().len();
                if syncs > checked {
                    checked = syncs;
                    if graph_rows(watch.root(), &watch.outside.0) == fresh {
                        break true;
                    }
                }
                if Instant::now() >= deadline {
                    break false;
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            if !converged {
                let syncs = completed.lock().unwrap().clone();
                let rows = graph_rows(watch.root(), &watch.outside.0);
                let watch_only = rows
                    .iter()
                    .filter(|row| !fresh.contains(row))
                    .collect::<Vec<_>>();
                let fresh_only = fresh
                    .iter()
                    .filter(|row| !rows.contains(row))
                    .collect::<Vec<_>>();
                failure = Some(format!(
                    "[{case} {step}: {steps:?}] {LINK_CASE_WITHIN:?} after the change the watched \
                     index is not a fresh index of the disk; syncs run: {syncs:?}; watch-only \
                     rows: {watch_only:#?}; fresh-only rows: {fresh_only:#?}"
                ));
                break;
            }
        }
        watcher.stop();
        if let Some(failure) = failure {
            panic!("{failure}");
        }
    }

    /// `src/main/java/com/x/build` dangles when the index is built, so the
    /// scan prunes it; then `jb`, its target, appears as a directory, and a
    /// fresh index follows the link. No event reports it.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_jvm_build_link_whose_target_appears_is_followed_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        jvm_build_case(
            "appears",
            false,
            &[JvmBuildTarget::Missing, JvmBuildTarget::Dir],
        );
    }

    /// The followed `src/main/java/com/x/build` loses its target directory,
    /// so the scan prunes the link, and then the directory comes back.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_jvm_build_link_whose_target_goes_and_comes_back_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        jvm_build_case(
            "goes-and-back",
            false,
            &[
                JvmBuildTarget::Dir,
                JvmBuildTarget::Missing,
                JvmBuildTarget::Dir,
            ],
        );
    }

    /// The followed `src/main/java/com/x/build`'s target directory is
    /// replaced by a file, which the scan prunes the link for, and then by a
    /// directory again.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_jvm_build_link_whose_target_turns_into_a_file_and_back_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        jvm_build_case(
            "file-and-back",
            false,
            &[
                JvmBuildTarget::Dir,
                JvmBuildTarget::File,
                JvmBuildTarget::Dir,
            ],
        );
    }

    /// The same link below the followed directory link `ext`, where the watch
    /// walk never meets it, dangles when the index is built; its target then
    /// appears as a directory.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_jvm_build_link_below_a_followed_link_whose_target_appears_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        jvm_build_case(
            "nested-appears",
            true,
            &[JvmBuildTarget::Missing, JvmBuildTarget::Dir],
        );
    }

    /// One step of a [`TargetPruneProject`]'s setup or change. A path under
    /// `proj/` is in the project, any other beside it.
    #[cfg(target_os = "linux")]
    #[derive(Debug, Clone, Copy)]
    enum TargetStep {
        /// A link at the first path to the second, a path beside the project.
        Link(&'static str, &'static str),
        /// A file holding this text, its directories made.
        Write(&'static str, &'static str),
        /// A file removed.
        Remove(&'static str),
        /// A directory removed with everything in it.
        RemoveDir(&'static str),
    }

    /// A project holding `a.ts`, with a directory of its own beside it, for
    /// a link the scan prunes for what it leads to ([`target_prune_case`]).
    #[cfg(target_os = "linux")]
    struct TargetPruneProject {
        dir: crate::sync::tests::TestDir,
        outside: LinkTarget,
    }

    #[cfg(target_os = "linux")]
    impl TargetPruneProject {
        fn new(name: &str) -> Self {
            let dir = crate::sync::tests::TestDir::new(name);
            fs::write(dir.path().join("a.ts"), "export const a = 1;\n").unwrap();
            Self {
                dir,
                outside: LinkTarget::new(name),
            }
        }

        fn root(&self) -> &Path {
            self.dir.path()
        }

        fn at(&self, path: &str) -> PathBuf {
            match path.strip_prefix("proj/") {
                Some(rest) => self.root().join(rest),
                None => self.outside.0.join(path),
            }
        }

        /// Take `steps` in order; `false` when no symlink can be made here.
        fn apply(&self, steps: &[TargetStep]) -> bool {
            for &step in steps {
                match step {
                    TargetStep::Link(at, target) => {
                        let at = self.at(at);
                        fs::create_dir_all(at.parent().unwrap()).unwrap();
                        if !symlink_at(&self.at(target), &at, true) {
                            return false;
                        }
                    }
                    TargetStep::Write(at, text) => {
                        let at = self.at(at);
                        fs::create_dir_all(at.parent().unwrap()).unwrap();
                        fs::write(at, text).unwrap();
                    }
                    TargetStep::Remove(at) => fs::remove_file(self.at(at)).unwrap(),
                    TargetStep::RemoveDir(at) => fs::remove_dir_all(self.at(at)).unwrap(),
                }
            }
            true
        }
    }

    /// A live watcher (inotify, the links read again every 200 ms) over a
    /// [`TargetPruneProject`]: `before` is taken before the index is built
    /// and the watcher starts, `change` once the watcher has handled its
    /// setup. The change is to what a link the scan prunes for what it leads
    /// to leads to, beside the project, so no event reports it and nothing
    /// but the recheck can notice it. Within [`LINK_CASE_WITHIN`] of the
    /// change the watched index must equal a fresh index of the disk, its
    /// graph and its record of the links it follows ([`graph_rows`]). Skipped
    /// as root.
    #[cfg(target_os = "linux")]
    fn target_prune_case(case: &str, before: &[TargetStep], change: &[TargetStep]) {
        use std::os::unix::fs::MetadataExt as _;
        let watch = TargetPruneProject::new(&format!("tprune-{case}-watch"));
        if fs::metadata(watch.root()).unwrap().uid() == 0 {
            eprintln!("running as root: the target prune link cases skip");
            return;
        }
        if !watch.apply(before) {
            return;
        }
        crate::sync::sync_project_once(watch.root()).expect("index the watched project");
        let (completed, on_sync_complete) = sync_completions();
        let watcher = ProjectWatcher::start(
            watch.root(),
            WatchOptions {
                debounce: Duration::from_millis(50),
                // No periodic full reconcile: the case is what the watcher
                // notices of the change itself.
                drift_sentinel: None,
                on_sync_complete: Some(on_sync_complete),
                ..rechecking()
            },
        )
        .unwrap()
        .unwrap();
        fence_setup_events(watch.root(), &completed);

        let fresh = TargetPruneProject::new(&format!("tprune-{case}-fresh"));
        fs::copy(
            watch.root().join(SETUP_FENCE),
            fresh.root().join(SETUP_FENCE),
        )
        .unwrap();
        assert!(
            fresh.apply(before) && fresh.apply(change),
            "the watched project's links could be made"
        );
        crate::sync::sync_project_once(fresh.root()).expect("index the fresh project");
        let fresh = graph_rows(fresh.root(), &fresh.outside.0);
        assert_ne!(
            graph_rows(watch.root(), &watch.outside.0),
            fresh,
            "[{case}] the change is one the index must follow"
        );

        completed.lock().unwrap().clear();
        assert!(watch.apply(change));
        let deadline = Instant::now() + LINK_CASE_WITHIN;
        let mut checked = 0;
        let converged = loop {
            let syncs = completed.lock().unwrap().len();
            if syncs > checked {
                checked = syncs;
                if graph_rows(watch.root(), &watch.outside.0) == fresh {
                    break true;
                }
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let syncs = completed.lock().unwrap().clone();
        watcher.stop();
        if !converged {
            let rows = graph_rows(watch.root(), &watch.outside.0);
            let watch_only = rows
                .iter()
                .filter(|row| !fresh.contains(row))
                .collect::<Vec<_>>();
            let fresh_only = fresh
                .iter()
                .filter(|row| !rows.contains(row))
                .collect::<Vec<_>>();
            panic!(
                "[{case}] {LINK_CASE_WITHIN:?} after the change the watched index is not a fresh \
                 index of the disk; syncs run: {syncs:?}; watch-only rows: {watch_only:#?}; \
                 fresh-only rows: {fresh_only:#?}"
            );
        }
    }

    /// `src/build`, a link named `build` below `src/`, dangles when the index
    /// is built, so the scan prunes it; then its target `sb` appears as a
    /// directory holding source, and a fresh index follows the link.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_src_build_link_whose_target_appears_is_followed_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        target_prune_case(
            "srcbuild-appears",
            &[TargetStep::Link("proj/src/build", "sb")],
            &[TargetStep::Write("sb/t.ts", "export const t = 1;\n")],
        );
    }

    /// The same link at `src/build` in `ext/`, the directory beside the
    /// project that its followed link `ext` leads to, where the watch walk
    /// never meets it.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_src_build_link_below_a_followed_link_whose_target_appears_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        target_prune_case(
            "ext-srcbuild-appears",
            &[
                TargetStep::Write("ext/e.ts", "export const e = 1;\n"),
                TargetStep::Link("proj/ext", "ext"),
                TargetStep::Link("ext/src/build", "xsb"),
            ],
            &[TargetStep::Write("xsb/t.ts", "export const t = 1;\n")],
        );
    }

    /// `wtl` leads to `wtx`, a linked worktree beside the project, so the
    /// scan prunes it; then `wtx` loses its `.git` pointer, and a fresh index
    /// follows the link.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_to_a_linked_worktree_that_loses_its_git_pointer_is_followed_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        target_prune_case(
            "worktree-pointer-goes",
            &[
                TargetStep::Write("wtx/w.ts", "export const w = 1;\n"),
                TargetStep::Write("wtx/.git", "gitdir: /nowhere/repo/.git/worktrees/wtx\n"),
                TargetStep::Link("proj/wtl", "wtx"),
            ],
            &[TargetStep::Remove("wtx/.git")],
        );
    }

    /// `src/bazel-gen.ts`, named by a default glob, leads to a directory, so
    /// the scan prunes it; then the directory is replaced by a source file,
    /// and a fresh index holds the link as that file.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_glob_named_link_whose_directory_turns_into_a_source_file_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        target_prune_case(
            "glob-dir-to-file",
            &[
                TargetStep::Write("bzf/t.ts", "export const t = 1;\n"),
                TargetStep::Link("proj/src/bazel-gen.ts", "bzf"),
            ],
            &[
                TargetStep::RemoveDir("bzf"),
                TargetStep::Write("bzf", "export const g = 1;\n"),
            ],
        );
    }

    /// `wtl` leads to the linked worktree `wtx` through `hop`, a link beside
    /// the project, so the scan prunes it; then `hop` is made to lead to
    /// `plain`, a directory that is no worktree, and a fresh index follows
    /// the link.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_to_a_linked_worktree_led_to_a_plain_directory_is_followed_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        target_prune_case(
            "worktree-to-plain",
            &[
                TargetStep::Write("wtx/w.ts", "export const w = 1;\n"),
                TargetStep::Write("wtx/.git", "gitdir: /nowhere/repo/.git/worktrees/wtx\n"),
                TargetStep::Write("plain/p.ts", "export const p = 1;\n"),
                TargetStep::Link("hop", "wtx"),
                TargetStep::Link("proj/wtl", "hop"),
            ],
            &[TargetStep::Remove("hop"), TargetStep::Link("hop", "plain")],
        );
    }

    /// `src/build`, a link named `build` below `src/`, leads to a file when
    /// the index is built, so the scan prunes it; then the file is replaced
    /// by a directory holding source, and a fresh index follows the link.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_src_build_link_whose_file_turns_into_a_directory_is_followed_under_a_live_watcher() {
        let _env = crate::test_env::env_guard();
        target_prune_case(
            "srcbuild-file-to-dir",
            &[
                TargetStep::Write("sbf", "not a directory\n"),
                TargetStep::Link("proj/src/build", "sbf"),
            ],
            &[
                TargetStep::Remove("sbf"),
                TargetStep::Write("sbf/t.ts", "export const t = 1;\n"),
            ],
        );
    }

    /// A recording watcher ([`fenced_recording_watcher`]) that reads its links
    /// again every 20 ms and counts what the recheck does, with the watch
    /// calls its relinks make.
    #[cfg(unix)]
    #[allow(clippy::type_complexity)]
    fn rechecking_watcher(
        root: &Path,
    ) -> (
        ProjectWatcher,
        Recorded,
        Arc<AtomicUsize>,
        Arc<LinkRecheckCounts>,
        Arc<Mutex<Vec<(WatchCall, PathBuf)>>>,
    ) {
        let counts = Arc::new(LinkRecheckCounts::default());
        let (heard, watch_calls) = heard_watch_calls();
        let (watcher, synced, full) = fenced_recording_watcher(
            root,
            WatchOptions {
                link_recheck: Some(Duration::from_millis(20)),
                link_recheck_counts: Some(Arc::clone(&counts)),
                watch_calls: Some(watch_calls),
                ..WatchOptions::default()
            },
        );
        heard.lock().unwrap().clear();
        (watcher, synced, full, counts, heard)
    }

    /// The syncs a recording watcher ran other than the setup fence's own,
    /// which can be reported a second time after the fence was cleared.
    #[cfg(unix)]
    fn syncs_past_the_fence(synced: &Recorded) -> Vec<Vec<String>> {
        synced
            .lock()
            .unwrap()
            .iter()
            .filter(|paths| paths.iter().any(|path| path != SETUP_FENCE))
            .cloned()
            .collect()
    }

    /// The link recheck is due only while the watcher knows a link: not in a
    /// tree without one, from when a link is made, and no more once it is
    /// gone.
    #[cfg(unix)]
    #[test]
    fn symlink_recheck_is_due_only_while_the_watcher_knows_a_link() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-recheck-armed");
        let outside = LinkTarget::new("recheck-armed");
        fs::write(dir.path().join("a.ts"), "export const a = 1;\n").unwrap();
        let (watcher, _synced, _full, counts, _heard) = rechecking_watcher(dir.path());
        let armed = || counts.armed.load(AtomicOrdering::SeqCst);
        let rounds = || counts.rounds.load(AtomicOrdering::SeqCst);
        let without = (armed(), rounds());
        if !symlink_at(&outside.0, &dir.path().join("ext"), true) {
            watcher.stop();
            return;
        }
        let made = wait_until(|| armed() && rounds() > 0);
        let with = (armed(), rounds());
        remove_symlink(&dir.path().join("ext"));
        let gone = wait_until(|| !armed());
        watcher.stop();
        assert_eq!(
            without,
            (false, 0),
            "a tree without a link is not rechecked: (armed, rounds)"
        );
        assert!(
            made,
            "a link made after the start is rechecked: (armed, rounds) {with:?}"
        );
        assert!(gone, "once the link is gone no recheck is due");
    }

    /// Rounds of the recheck that find every link as it was, a followed
    /// directory link, a followed file link, a dangling link, a link to the
    /// project root and a dangling link below the followed directory link,
    /// run no sync, relink nothing, and never read the links from the scan
    /// again.
    #[cfg(unix)]
    #[test]
    fn symlink_recheck_that_finds_nothing_changed_runs_no_sync_and_no_relink() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-recheck-quiet");
        let outside = LinkTarget::new("recheck-quiet");
        fs::create_dir_all(outside.0.join("lib")).unwrap();
        fs::write(outside.0.join("lib/x.ts"), "export const x = 1;\n").unwrap();
        fs::write(outside.0.join("y.ts"), "export const y = 1;\n").unwrap();
        if !symlink_at(&outside.0.join("lib"), &dir.path().join("ext"), true)
            || !symlink_at(&outside.0.join("y.ts"), &dir.path().join("y.ts"), false)
            || !symlink_at(&outside.0.join("none"), &dir.path().join("gone"), true)
            || !symlink_at(dir.path(), &dir.path().join("root"), true)
            || !symlink_at(&outside.0.join("none"), &outside.0.join("lib/gone"), true)
        {
            return;
        }
        let (watcher, synced, full, counts, heard) = rechecking_watcher(dir.path());
        let rounds = || counts.rounds.load(AtomicOrdering::SeqCst);
        let from = rounds();
        let ran = wait_until(|| rounds() >= from + 10);
        watcher.stop();
        assert!(ran, "ten rounds ran: {}", rounds() - from);
        let nested = counts
            .reads
            .lock()
            .unwrap()
            .get("ext/gone")
            .copied()
            .unwrap_or(0);
        assert!(
            nested >= 10,
            "the link below the followed one is read each round: {nested}"
        );
        assert_eq!(
            counts.changes.load(AtomicOrdering::SeqCst),
            0,
            "every link reads as it did"
        );
        assert_eq!(full.load(AtomicOrdering::SeqCst), 0, "no full sync");
        assert_eq!(syncs_past_the_fence(&synced), Vec::<Vec<String>>::new());
        assert_eq!(*heard.lock().unwrap(), Vec::new(), "no relink");
    }

    /// `skipped` is ignored (`.gitignore`), so the scan meets the link and
    /// never follows it. When its target appears, the link reads differently
    /// and the links are read from the scan again, but they are as they were:
    /// no relink and no sync, and later rounds find the link as it now is.
    #[cfg(unix)]
    #[test]
    fn symlink_recheck_that_finds_a_link_the_scan_never_follows_changed_runs_no_sync() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-recheck-unfollowed");
        let outside = LinkTarget::new("recheck-unfollowed");
        fs::write(dir.path().join("a.ts"), "export const a = 1;\n").unwrap();
        fs::write(dir.path().join(".gitignore"), "skipped/\n").unwrap();
        if !symlink_at(&outside.0.join("deps"), &dir.path().join("skipped"), true) {
            return;
        }
        let (watcher, synced, full, counts, heard) = rechecking_watcher(dir.path());
        let rounds = || counts.rounds.load(AtomicOrdering::SeqCst);
        let changes = || counts.changes.load(AtomicOrdering::SeqCst);
        let before = changes();
        fs::create_dir_all(outside.0.join("deps/pkg")).unwrap();
        fs::write(outside.0.join("deps/pkg/index.ts"), "export {};\n").unwrap();
        let read = wait_until(|| changes() > before);
        let from = rounds();
        let ran = wait_until(|| rounds() >= from + 5);
        watcher.stop();
        assert_eq!(before, 0, "the dangling link read as it did before");
        assert!(read, "the link that now resolves reads differently");
        assert!(ran, "five more rounds ran");
        assert_eq!(changes(), 1, "later rounds read the link as it now is");
        assert_eq!(full.load(AtomicOrdering::SeqCst), 0, "no full sync");
        assert_eq!(syncs_past_the_fence(&synced), Vec::<Vec<String>>::new());
        assert_eq!(*heard.lock().unwrap(), Vec::new(), "no relink");
    }

    /// The scan prunes `node_modules` by name wherever it meets it, so it
    /// never reads where a link of that name leads: neither does the recheck,
    /// at the project root or below a followed link, when their targets
    /// appear. The followed link `ext` is read each round.
    #[cfg(unix)]
    #[test]
    fn symlink_recheck_never_reads_a_link_the_scan_prunes_by_name() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-recheck-pruned");
        let outside = LinkTarget::new("recheck-pruned");
        fs::write(dir.path().join("a.ts"), "export const a = 1;\n").unwrap();
        fs::create_dir_all(outside.0.join("lib")).unwrap();
        fs::write(outside.0.join("lib/x.ts"), "export const x = 1;\n").unwrap();
        if !symlink_at(&outside.0.join("lib"), &dir.path().join("ext"), true)
            || !symlink_at(
                &outside.0.join("deps"),
                &dir.path().join("node_modules"),
                true,
            )
            || !symlink_at(
                &outside.0.join("deps2"),
                &outside.0.join("lib/node_modules"),
                true,
            )
        {
            return;
        }
        let (watcher, synced, full, counts, heard) = rechecking_watcher(dir.path());
        let rounds = || counts.rounds.load(AtomicOrdering::SeqCst);
        for target in ["deps/pkg", "deps2/pkg"] {
            fs::create_dir_all(outside.0.join(target)).unwrap();
            fs::write(outside.0.join(target).join("index.ts"), "export {};\n").unwrap();
        }
        let from = rounds();
        let ran = wait_until(|| rounds() >= from + 5);
        watcher.stop();
        let reads = counts.reads.lock().unwrap().clone();
        assert!(ran, "five rounds ran");
        assert_eq!(reads.get("node_modules"), None, "reads: {reads:?}");
        assert_eq!(reads.get("ext/node_modules"), None, "reads: {reads:?}");
        assert!(
            reads.get("ext").is_some_and(|&reads| reads >= 5),
            "the followed link is read each round: {reads:?}"
        );
        assert_eq!(
            counts.changes.load(AtomicOrdering::SeqCst),
            0,
            "no link read differently, so the links were not read again"
        );
        assert_eq!(full.load(AtomicOrdering::SeqCst), 0, "no full sync");
        assert_eq!(syncs_past_the_fence(&synced), Vec::<Vec<String>>::new());
        assert_eq!(*heard.lock().unwrap(), Vec::new(), "no relink");
    }

    /// A tree holding a link for each rule the scan prunes by name past
    /// `ignore_dirs` itself, with the links the scan follows beside them.
    /// Pruned by their names alone, and never met, are `game/addons` (a Godot
    /// project's `addons`) and `build`; `wt/inner` (a link in a nested linked
    /// worktree) is never met either, as the scan prunes `wt`. Pruned for what
    /// they lead to, and met, are `bazel-out` and `src/pkg.egg-info`
    /// (directory links a default glob names) and `wtlink` (a link to a linked
    /// worktree). Followed are `ext`, `addons` (first-party: no
    /// `project.godot` beside it), `src/build/gen` (in a `build` below `src/`)
    /// and `lib/src/build` (a link named `build` below `src/`); `bazel-gone`,
    /// dangling, is no directory, so the scan meets it and does not follow
    /// it. Returns the outside directories the links never met lead to, or
    /// `None` when no symlink can be made.
    #[cfg(unix)]
    fn name_pruned_link_tree(root: &Path, outside: &Path) -> Option<Vec<PathBuf>> {
        fs::write(root.join("a.ts"), "export const a = 1;\n").unwrap();
        for dir in ["src/build", "lib/src", "game", "wt/src"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("game/project.godot"), "config_version=5\n").unwrap();
        fs::write(
            root.join("wt/.git"),
            format!("gitdir: {}/.git/worktrees/wt\n", root.display()),
        )
        .unwrap();
        fs::write(root.join("wt/src/w.ts"), "export const w = 1;\n").unwrap();
        let followed = ["lib", "firstparty", "gen", "gen2"];
        let by_target = ["bazel", "eggs", "wt2"];
        let unmet = ["inner", "plugins", "out"];
        for target in followed.iter().chain(&by_target).chain(&unmet) {
            fs::create_dir_all(outside.join(target)).unwrap();
            fs::write(
                outside.join(target).join(format!("{target}.ts")),
                "export {};\n",
            )
            .unwrap();
        }
        fs::write(
            outside.join("wt2/.git"),
            format!("gitdir: {}/main/.git/worktrees/wt2\n", outside.display()),
        )
        .unwrap();
        let links = [
            ("lib", "ext"),
            ("firstparty", "addons"),
            ("gen", "src/build/gen"),
            ("gen2", "lib/src/build"),
            ("none", "bazel-gone"),
            ("bazel", "bazel-out"),
            ("eggs", "src/pkg.egg-info"),
            ("wt2", "wtlink"),
            ("inner", "wt/inner"),
            ("plugins", "game/addons"),
            ("out", "build"),
        ];
        links
            .iter()
            .all(|(target, at)| symlink_at(&outside.join(target), &root.join(at), true))
            .then(|| unmet.iter().map(|target| outside.join(target)).collect())
    }

    /// The links of [`name_pruned_link_tree`] the scan never meets: pruned by
    /// their names alone, or in a directory it prunes.
    #[cfg(unix)]
    const UNMET_LINKS: [&str; 3] = ["build", "game/addons", "wt/inner"];
    /// The links of [`name_pruned_link_tree`] the scan prunes for what they
    /// lead to: it meets them.
    #[cfg(unix)]
    const BY_TARGET_LINKS: [&str; 3] = ["bazel-out", "src/pkg.egg-info", "wtlink"];
    /// Every link of [`name_pruned_link_tree`] the scan meets.
    #[cfg(unix)]
    const MET_LINKS: [&str; 8] = [
        "addons",
        "bazel-gone",
        "bazel-out",
        "ext",
        "lib/src/build",
        "src/build/gen",
        "src/pkg.egg-info",
        "wtlink",
    ];

    /// The scan prunes by name more than `ignore_dirs` names: a directory a
    /// default glob names, a linked worktree, a Godot project's `addons`; and
    /// less: a `build` below `src/`, an `addons` with no `project.godot`
    /// beside it. The recheck reads the links as the scan meets them: never
    /// one it prunes by its name alone or never meets, also when its target
    /// is made again, and each it meets each round, a link it prunes for what
    /// it leads to as well.
    #[cfg(unix)]
    #[test]
    fn symlink_recheck_reads_a_link_pruned_for_its_target_and_never_one_pruned_by_name() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-recheck-pruned-rules");
        let outside = LinkTarget::new("recheck-pruned-rules");
        let Some(unmet_targets) = name_pruned_link_tree(dir.path(), &outside.0) else {
            return;
        };
        let (watcher, synced, full, counts, heard) = rechecking_watcher(dir.path());
        let rounds = || counts.rounds.load(AtomicOrdering::SeqCst);
        // Each target made again is another directory: a read finds it.
        for target in &unmet_targets {
            fs::rename(target, target.with_extension("old")).unwrap();
            fs::create_dir_all(target).unwrap();
        }
        let from = rounds();
        let ran = wait_until(|| rounds() >= from + 5);
        watcher.stop();
        let reads = counts.reads.lock().unwrap().clone();
        assert!(ran, "five rounds ran");
        for link in UNMET_LINKS {
            assert_eq!(reads.get(link), None, "{link} is never read: {reads:?}");
        }
        for link in MET_LINKS {
            assert!(
                reads.get(link).is_some_and(|&reads| reads >= 5),
                "{link} is read each round: {reads:?}"
            );
        }
        assert_eq!(
            counts.changes.load(AtomicOrdering::SeqCst),
            0,
            "no link read differently, so the links were not read again"
        );
        assert_eq!(full.load(AtomicOrdering::SeqCst), 0, "no full sync");
        assert_eq!(syncs_past_the_fence(&synced), Vec::<Vec<String>>::new());
        assert_eq!(*heard.lock().unwrap(), Vec::new(), "no relink");
    }

    /// A project whose links the scan prunes for what they lead to, each
    /// leading beside the project through a link of its own there (`hop-*`),
    /// so no event reports a change to what it leads to: `bazel-out`, a name
    /// a default glob matches, to the empty directory `bz`; `wtl` to `wtx`, a
    /// linked worktree; `src/build`, a `build` below `src/`, to the file
    /// `sbf`. Beside them lie targets each could lead to instead: `bz2`, the
    /// linked worktree `wty`, the file `sbg`, and the directories `plain` and
    /// `plain2`. `false` when no symlink can be made.
    #[cfg(unix)]
    fn target_pruned_link_tree(root: &Path, outside: &Path) -> bool {
        fs::write(root.join("a.ts"), "export const a = 1;\n").unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        for dir in ["bz", "bz2", "wtx", "wty", "plain", "plain2"] {
            fs::create_dir_all(outside.join(dir)).unwrap();
        }
        for (file, text) in [
            ("bz2/t.ts", "export const t = 1;\n"),
            ("wtx/w.ts", "export const w = 1;\n"),
            ("wtx/.git", "gitdir: /nowhere/repo/.git/worktrees/wtx\n"),
            ("wty/y.ts", "export const y = 1;\n"),
            ("wty/.git", "gitdir: /nowhere/repo/.git/worktrees/wty\n"),
            ("sbf", "not a directory\n"),
            ("sbg", "not a directory either\n"),
            ("plain/p.ts", "export const p = 1;\n"),
            ("plain2/q.ts", "export const q = 1;\n"),
        ] {
            fs::write(outside.join(file), text).unwrap();
        }
        [("bz", "hop-bz"), ("wtx", "hop-wt"), ("sbf", "hop-sb")]
            .iter()
            .all(|(target, at)| symlink_at(&outside.join(target), &outside.join(at), true))
            && [
                ("hop-bz", "bazel-out"),
                ("hop-wt", "wtl"),
                ("hop-sb", "src/build"),
            ]
            .iter()
            .all(|(target, at)| symlink_at(&outside.join(target), &root.join(at), true))
    }

    /// The links of [`target_pruned_link_tree`].
    #[cfg(unix)]
    const TARGET_PRUNED_LINKS: [&str; 3] = ["bazel-out", "src/build", "wtl"];

    /// Make the link at `at` lead to `to` in one step: a new link renamed
    /// over it, so no read meets it missing.
    #[cfg(unix)]
    fn relink_at_once(to: &Path, at: &Path) {
        let next = at.with_extension("next");
        std::os::unix::fs::symlink(to, &next).unwrap();
        fs::rename(&next, at).unwrap();
    }

    /// Guard: the scan judges a link it prunes for what it leads to by that
    /// alone, a directory a default glob names, a linked worktree, a `build`
    /// below `src/` that is no directory, so the recheck reads no more of it.
    /// Under a live recheck of [`target_pruned_link_tree`], `bz` is made
    /// again (a new empty directory renamed over it) and `sbf` too, then each
    /// link is made to lead to another target the scan prunes alike, `bz2`,
    /// `wty` and `sbg`, every step taken at once beside the project. Every
    /// link reads as before: the links are not read from a walk and a scan
    /// again, and nothing syncs or is watched again.
    ///
    /// notify 9's FSEvents backend may report the three links, made before
    /// the watcher started, after it did: each such report reads the links
    /// from a walk again and finds them as they were. So the walks are
    /// counted from a baseline taken once the walk count stayed the same
    /// for two rounds in a row.
    #[cfg(unix)]
    #[test]
    fn symlink_recheck_reads_nothing_new_of_a_link_led_to_a_target_pruned_alike() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-recheck-pruned-alike");
        let outside = LinkTarget::new("recheck-pruned-alike");
        if !target_pruned_link_tree(dir.path(), &outside.0) {
            return;
        }
        let (watcher, synced, full, counts, heard) = rechecking_watcher(dir.path());
        let rounds = || counts.rounds.load(AtomicOrdering::SeqCst);
        let walks = || counts.walks.load(AtomicOrdering::SeqCst);
        // The round and the walk count when the count last changed.
        let mut steady = (rounds(), walks());
        let idle = wait_until(|| {
            let walked = walks();
            if walked != steady.1 {
                steady = (rounds(), walked);
            }
            rounds() >= steady.0 + 2
        });
        let baseline = steady.1;
        fs::create_dir(outside.0.join("bz.next")).unwrap();
        fs::rename(outside.0.join("bz.next"), outside.0.join("bz")).unwrap();
        fs::write(outside.0.join("sbf.next"), "not a directory\n").unwrap();
        fs::rename(outside.0.join("sbf.next"), outside.0.join("sbf")).unwrap();
        let from = rounds();
        let remade = wait_until(|| rounds() >= from + 5);
        for (to, at) in [("bz2", "hop-bz"), ("wty", "hop-wt"), ("sbg", "hop-sb")] {
            relink_at_once(&outside.0.join(to), &outside.0.join(at));
        }
        let from = rounds();
        let retargeted = wait_until(|| rounds() >= from + 5);
        watcher.stop();
        assert!(
            idle && remade && retargeted,
            "the recheck ran, its walk count steady first"
        );
        let reads = counts.reads.lock().unwrap().clone();
        for link in TARGET_PRUNED_LINKS {
            assert!(
                reads.get(link).is_some_and(|&reads| reads >= 12),
                "{link} is read each round: {reads:?}"
            );
        }
        assert_eq!(
            counts.changes.load(AtomicOrdering::SeqCst),
            0,
            "every link reads as before"
        );
        assert_eq!(
            walks() - baseline,
            0,
            "the links were not read from a walk and a scan again after the \
             {baseline} walks before the targets changed"
        );
        assert_eq!(full.load(AtomicOrdering::SeqCst), 0, "no full sync");
        assert_eq!(syncs_past_the_fence(&synced), Vec::<Vec<String>>::new());
        assert_eq!(*heard.lock().unwrap(), Vec::new(), "no relink");
    }

    /// The recheck's prune by name ([`NamePrune`]) is the scan's: of the
    /// links the watch walk meets, it keeps exactly those the scan meets,
    /// whichever rule prunes the others, and reading the links again reads
    /// each kept link once and no other.
    #[cfg(unix)]
    #[test]
    fn symlink_recheck_keeps_a_walked_link_iff_the_scan_meets_it() {
        let dir = crate::sync::tests::TestDir::new("watch-recheck-prune-agrees");
        let outside = LinkTarget::new("recheck-prune-agrees");
        if name_pruned_link_tree(dir.path(), &outside.0).is_none() {
            return;
        }
        let paths = crate::sync::index_paths(dir.path()).unwrap();
        let root = paths.project();
        let policy = WatchPolicy::new(root);
        let scope = ProjectScope::load(root, &paths).unwrap();
        let scan =
            codegraph_extract::engine::scan_project_with_stats(root, &scope.options).unwrap();
        let met = scan
            .links
            .iter()
            .map(|link| link.relative.clone())
            .chain(
                scan.unfollowed_links
                    .iter()
                    .map(|link| link.relative.clone()),
            )
            .collect::<BTreeSet<_>>();
        let followed = scan
            .links
            .iter()
            .map(|link| link.relative.as_str())
            .collect::<BTreeSet<_>>();
        assert_eq!(met, MET_LINKS.map(String::from).into_iter().collect());
        assert_eq!(
            followed,
            BTreeSet::from(["addons", "ext", "lib/src/build", "src/build/gen"])
        );
        for link in BY_TARGET_LINKS {
            assert_eq!(
                scan.unfollowed_links
                    .iter()
                    .find(|unfollowed| unfollowed.relative == link)
                    .map(|unfollowed| unfollowed.kind),
                Some(Some(LinkKind::Dir)),
                "{link} is met as the directory link it is"
            );
        }
        assert_eq!(scan.linked_worktrees, ["wt", "wtlink"]);
        let walked = collect_watch_tree(root, &policy)
            .1
            .iter()
            .filter_map(|link| policy.normalize_relative(link))
            .collect::<Vec<_>>();
        let mut expected_walked = MET_LINKS
            .iter()
            .chain(&UNMET_LINKS)
            .filter(|link| !link.starts_with("wt/"))
            .map(|link| link.to_string())
            .collect::<Vec<_>>();
        expected_walked.sort();
        assert_eq!(
            walked, expected_walked,
            "the walk stays out of the worktree"
        );
        let prune = NamePrune::new(root, &scope.options);
        let kept = walked
            .iter()
            .filter(|link| !prune.prunes(link))
            .cloned()
            .collect::<BTreeSet<_>>();
        assert_eq!(kept, met, "kept by the recheck, met by the scan");
        let counts = LinkRecheckCounts::default();
        let reader = LinkReader {
            project_root: root,
            counts: Some(&counts),
        };
        let loaded = reload_links(&reader, &paths, &policy, Some(&LinkRecheck::default()));
        let rechecked = loaded
            .recheck
            .reads
            .iter()
            .map(|(link, _)| link.clone())
            .collect::<BTreeSet<_>>();
        assert_eq!(rechecked, met);
        assert_eq!(
            *counts.reads.lock().unwrap(),
            met.iter()
                .map(|link| (link.clone(), 1))
                .collect::<BTreeMap<_, _>>()
        );
    }

    /// Guard: the scan prunes `node_modules`, and `build` outside a JVM
    /// package path, by their names alone, whatever they lead to. So the
    /// recheck never reads a link of either name, at the project root or
    /// below the followed link `ext`, when their targets appear; `ext` is
    /// read each round.
    #[cfg(unix)]
    #[test]
    fn symlink_recheck_never_reads_a_link_the_scan_prunes_by_its_name_alone() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-recheck-by-name");
        let outside = LinkTarget::new("recheck-by-name");
        fs::write(dir.path().join("a.ts"), "export const a = 1;\n").unwrap();
        fs::create_dir_all(outside.0.join("lib")).unwrap();
        fs::write(outside.0.join("lib/x.ts"), "export const x = 1;\n").unwrap();
        let pruned = [
            ("node_modules", "deps"),
            ("build", "out"),
            ("ext/build", "out2"),
        ];
        if !symlink_at(&outside.0.join("lib"), &dir.path().join("ext"), true) {
            return;
        }
        for (at, target) in pruned {
            let at = match at.strip_prefix("ext/") {
                Some(rest) => outside.0.join("lib").join(rest),
                None => dir.path().join(at),
            };
            if !symlink_at(&outside.0.join(target), &at, true) {
                return;
            }
        }
        let (watcher, synced, full, counts, heard) = rechecking_watcher(dir.path());
        let rounds = || counts.rounds.load(AtomicOrdering::SeqCst);
        for (_, target) in pruned {
            fs::create_dir_all(outside.0.join(target).join("pkg")).unwrap();
            fs::write(outside.0.join(target).join("pkg/index.ts"), "export {};\n").unwrap();
        }
        let from = rounds();
        let ran = wait_until(|| rounds() >= from + 5);
        watcher.stop();
        let reads = counts.reads.lock().unwrap().clone();
        assert!(ran, "five rounds ran");
        for (at, _) in pruned {
            assert_eq!(reads.get(at), None, "{at} is never read: {reads:?}");
        }
        assert!(
            reads.get("ext").is_some_and(|&reads| reads >= 5),
            "the followed link is read each round: {reads:?}"
        );
        assert_eq!(
            counts.changes.load(AtomicOrdering::SeqCst),
            0,
            "no link read differently, so the links were not read again"
        );
        assert_eq!(full.load(AtomicOrdering::SeqCst), 0, "no full sync");
        assert_eq!(syncs_past_the_fence(&synced), Vec::<Vec<String>>::new());
        assert_eq!(*heard.lock().unwrap(), Vec::new(), "no relink");
    }

    /// A `build` link in a JVM package path, which the scan keeps only while
    /// it leads to a directory, is read each round though it leads nowhere,
    /// at `src/main/java/com/x/build` in the project and at the same path
    /// below the followed link `ext`. As nothing changes, no round reads the
    /// links from the scan again, and none syncs or relinks.
    #[cfg(unix)]
    #[test]
    fn symlink_recheck_reads_a_jvm_package_build_link_that_leads_nowhere_each_round() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-recheck-jvm-build");
        let outside = LinkTarget::new("recheck-jvm-build");
        let app = dir.path().join("src/main/java/com/x/App.java");
        fs::create_dir_all(app.parent().unwrap()).unwrap();
        fs::write(app, "package com.x;\n\nclass App {}\n").unwrap();
        fs::create_dir_all(outside.0.join("lib/src/main/java/com/x")).unwrap();
        let package = "src/main/java/com/x/build";
        if !symlink_at(&outside.0.join("lib"), &dir.path().join("ext"), true)
            || !symlink_at(&outside.0.join("jb"), &dir.path().join(package), true)
            || !symlink_at(
                &outside.0.join("jb2"),
                &outside.0.join("lib").join(package),
                true,
            )
        {
            return;
        }
        let (watcher, synced, full, counts, heard) = rechecking_watcher(dir.path());
        let rounds = || counts.rounds.load(AtomicOrdering::SeqCst);
        let from = rounds();
        let ran = wait_until(|| rounds() >= from + 5);
        watcher.stop();
        let reads = counts.reads.lock().unwrap().clone();
        assert!(ran, "five rounds ran");
        for at in [package.to_string(), format!("ext/{package}")] {
            assert!(
                reads.get(&at).is_some_and(|&reads| reads >= 5),
                "{at} is read each round: {reads:?}"
            );
        }
        assert_eq!(
            counts.changes.load(AtomicOrdering::SeqCst),
            0,
            "every link reads as it did"
        );
        assert_eq!(full.load(AtomicOrdering::SeqCst), 0, "no full sync");
        assert_eq!(syncs_past_the_fence(&synced), Vec::<Vec<String>>::new());
        assert_eq!(*heard.lock().unwrap(), Vec::new(), "no relink");
    }

    /// With the recheck off, as on Windows, a watcher reads no link and walks
    /// no tree for it, at its start or when a link is made: it reads the
    /// links from the scan alone, as before the recheck. With the recheck on
    /// (and no round due in the test), it reads the links and walks the tree
    /// when a link is made.
    #[cfg(unix)]
    #[test]
    fn symlink_watcher_without_the_recheck_reads_no_link_and_walks_no_tree() {
        let _env = crate::test_env::env_guard();
        for every in [None, Some(Duration::from_secs(3600))] {
            let dir = crate::sync::tests::TestDir::new("watch-recheck-off");
            let outside = LinkTarget::new("recheck-off");
            fs::write(dir.path().join("a.ts"), "export const a = 1;\n").unwrap();
            fs::create_dir_all(outside.0.join("lib")).unwrap();
            fs::create_dir_all(outside.0.join("lib2")).unwrap();
            fs::write(outside.0.join("lib2/y.ts"), "export const y = 1;\n").unwrap();
            if !symlink_at(&outside.0.join("lib"), &dir.path().join("ext"), true) {
                return;
            }
            let counts = Arc::new(LinkRecheckCounts::default());
            let (watcher, _synced, full) = fenced_recording_watcher(
                dir.path(),
                WatchOptions {
                    link_recheck: every,
                    link_recheck_counts: Some(Arc::clone(&counts)),
                    ..WatchOptions::default()
                },
            );
            assert!(symlink_at(
                &outside.0.join("lib2"),
                &dir.path().join("ext2"),
                true
            ));
            let relinked = wait_until(|| full.load(AtomicOrdering::SeqCst) > 0);
            watcher.stop();
            let reads = counts.reads.lock().unwrap().clone();
            let walks = counts.walks.load(AtomicOrdering::SeqCst);
            assert!(relinked, "[{every:?}] the new link ran a full sync");
            assert_eq!(counts.rounds.load(AtomicOrdering::SeqCst), 0);
            if every.is_none() {
                assert_eq!(reads, BTreeMap::new(), "no link read");
                assert_eq!(walks, 0, "no walk for the recheck");
                assert!(!counts.armed.load(AtomicOrdering::SeqCst), "never due");
            } else {
                assert!(
                    reads.contains_key("ext") && reads.contains_key("ext2"),
                    "the recheck reads the links: {reads:?}"
                );
                assert!(walks > 0, "the new link walks the tree again");
            }
        }
    }

    /// `reload_links` with the recheck off reads the links from the scan
    /// alone: no link read, no walk. With it on it walks the tree once and
    /// reads each link once, and finds the same links.
    #[test]
    fn symlink_reload_without_the_recheck_reads_no_link_and_walks_no_tree() {
        let dir = crate::sync::tests::TestDir::new("watch-reload-off");
        let outside = LinkTarget::new("reload-off");
        fs::create_dir_all(outside.0.join("lib")).unwrap();
        fs::write(outside.0.join("lib/x.ts"), "export const x = 1;\n").unwrap();
        if !symlink_at(&outside.0.join("lib"), &dir.path().join("ext"), true) {
            return;
        }
        let paths = crate::sync::index_paths(dir.path()).unwrap();
        let root = paths.project();
        let policy = WatchPolicy::new(root);
        let off = LinkRecheckCounts::default();
        let reader = LinkReader {
            project_root: root,
            counts: Some(&off),
        };
        let without = reload_links(&reader, &paths, &policy, None);
        let on = LinkRecheckCounts::default();
        let reader = LinkReader {
            project_root: root,
            counts: Some(&on),
        };
        let with = reload_links(&reader, &paths, &policy, Some(&LinkRecheck::default()));
        let followed =
            |loaded: &LoadedLinks| loaded.links.link_paths.iter().cloned().collect::<Vec<_>>();
        assert_eq!(followed(&without), vec!["ext".to_string()]);
        assert_eq!(followed(&with), followed(&without));
        assert_eq!(*off.reads.lock().unwrap(), BTreeMap::new());
        assert_eq!(off.walks.load(AtomicOrdering::SeqCst), 0);
        assert!(without.recheck.is_empty());
        assert_eq!(
            *on.reads.lock().unwrap(),
            BTreeMap::from([("ext".to_string(), 1)])
        );
        assert_eq!(on.walks.load(AtomicOrdering::SeqCst), 1);
    }

    /// The scan reading the links, step by step ([`load_links`]) around a
    /// project with the directory link `ext` and, below it, the directory
    /// link `ext/deep`, which the walk of the real tree never meets.
    #[cfg(unix)]
    struct ReadsAroundTheScan {
        dir: crate::sync::tests::TestDir,
        outside: LinkTarget,
        options: codegraph_extract::ExtractOptions,
    }

    #[cfg(unix)]
    impl ReadsAroundTheScan {
        fn new(name: &str) -> Option<Self> {
            let dir = crate::sync::tests::TestDir::new(name);
            let outside = LinkTarget::new(name);
            for sub in ["lib", "a", "b"] {
                fs::create_dir_all(outside.0.join(sub)).unwrap();
                fs::write(
                    outside.0.join(sub).join(format!("{sub}.ts")),
                    "export {};\n",
                )
                .unwrap();
            }
            let made = symlink_at(&outside.0.join("lib"), &dir.path().join("ext"), true)
                && symlink_at(&outside.0.join("a"), &outside.0.join("lib/deep"), true);
            made.then(|| Self {
                dir,
                outside,
                options: codegraph_extract::ExtractOptions::default(),
            })
        }

        fn root(&self) -> PathBuf {
            crate::sync::index_paths(self.dir.path())
                .unwrap()
                .project()
                .to_path_buf()
        }

        /// Make the link at `at`, beside the project, lead to `to` instead.
        fn retarget(&self, at: &Path, to: &str) {
            remove_symlink(at);
            assert!(symlink_at(&self.outside.0.join(to), at, true));
        }

        /// Read before the scan, run `between`, scan, run `after`, read after
        /// the scan: what the recheck compares with next, and whether a link
        /// read otherwise than the scan found it.
        fn load(&self, between: impl FnOnce(), after: impl FnOnce()) -> (LinkRecheck, bool) {
            self.load_after(&LinkRecheck::default(), between, after)
        }

        /// [`load`](Self::load) after a recheck that read `previous`.
        fn load_after(
            &self,
            previous: &LinkRecheck,
            between: impl FnOnce(),
            after: impl FnOnce(),
        ) -> (LinkRecheck, bool) {
            let root = self.root();
            let reader = LinkReader {
                project_root: &root,
                counts: None,
            };
            let prune = NamePrune::new(&root, &self.options);
            let walked = vec!["ext".to_string()];
            let before = read_before_scan(&reader, &prune, &walked, previous);
            between();
            let scan =
                codegraph_extract::engine::scan_project_with_stats(&root, &self.options).unwrap();
            after();
            settle_reads(&reader, &prune, &before, &walked, &scan)
        }

        fn changed(&self, recheck: &LinkRecheck) -> Option<Vec<String>> {
            let root = self.root();
            recheck.changed(&LinkReader {
                project_root: &root,
                counts: None,
            })
        }
    }

    /// The reads around a scan that nothing changes during compare equal to
    /// what the scan found, and read the same at the next recheck.
    #[cfg(unix)]
    #[test]
    fn symlink_reads_around_a_scan_nothing_changes_during_are_settled() {
        let Some(project) = ReadsAroundTheScan::new("reads-settled") else {
            return;
        };
        let (recheck, unsettled) = project.load(|| (), || ());
        assert!(!unsettled);
        assert_eq!(
            recheck
                .reads
                .iter()
                .map(|(relative, read)| (relative.as_str(), read.is_some()))
                .collect::<Vec<_>>(),
            vec![("ext", true), ("ext/deep", true)]
        );
        assert_eq!(project.changed(&recheck), None);
    }

    /// `ext` is read before the scan and made again to lead elsewhere before
    /// the scan reads it: the recheck keeps the read from before the scan, so
    /// the next recheck finds the change, and it is due at once.
    #[cfg(unix)]
    #[test]
    fn symlink_read_before_the_scan_keeps_a_change_the_scan_found() {
        let Some(project) = ReadsAroundTheScan::new("reads-before") else {
            return;
        };
        let ext = project.dir.path().join("ext");
        let (recheck, unsettled) = project.load(|| project.retarget(&ext, "b"), || ());
        assert!(unsettled, "the scan found ext otherwise than it was read");
        assert_eq!(project.changed(&recheck), Some(vec!["ext".to_string()]));
    }

    /// `ext/deep`, which the walk never meets, is read only after the scan;
    /// it is made again to lead elsewhere between the scan's visit and that
    /// read. The recheck compares with what the scan found, so the next
    /// recheck finds the change, and it is due at once.
    #[cfg(unix)]
    #[test]
    fn symlink_read_after_the_scan_keeps_what_the_scan_found() {
        let Some(project) = ReadsAroundTheScan::new("reads-after") else {
            return;
        };
        let deep = project.outside.0.join("lib/deep");
        let (recheck, unsettled) = project.load(|| (), || project.retarget(&deep, "b"));
        assert!(unsettled, "ext/deep reads otherwise than the scan found it");
        assert_eq!(
            recheck
                .get("ext/deep")
                .cloned()
                .flatten()
                .map(|read| read.0),
            Some(MetLink::Kept(
                LinkKind::Dir,
                fs::canonicalize(project.outside.0.join("a")).unwrap()
            ))
        );
        assert_eq!(
            project.changed(&recheck),
            Some(vec!["ext/deep".to_string()])
        );
    }

    /// `ext/deep`, read only after the scan, leads to `a`, which becomes a
    /// linked worktree (its `.git` pointer is written) between the scan's
    /// visit and that read: the scan's prune no longer keeps the link, though
    /// it leads where the scan found. The recheck compares with what the scan
    /// found, so the next recheck finds the change, and it is due at once.
    #[cfg(unix)]
    #[test]
    fn symlink_read_after_the_scan_of_a_target_turned_linked_worktree_keeps_what_the_scan_found() {
        let Some(project) = ReadsAroundTheScan::new("reads-after-worktree") else {
            return;
        };
        let pointer = project.outside.0.join("a/.git");
        let (recheck, unsettled) = project.load(
            || (),
            || fs::write(&pointer, "gitdir: /nowhere/repo/.git/worktrees/a\n").unwrap(),
        );
        assert!(
            unsettled,
            "the prune leaves ext/deep now, though the scan followed it"
        );
        assert_eq!(
            recheck
                .get("ext/deep")
                .cloned()
                .flatten()
                .map(|read| read.0),
            Some(MetLink::Kept(
                LinkKind::Dir,
                fs::canonicalize(project.outside.0.join("a")).unwrap()
            ))
        );
        assert_eq!(
            project.changed(&recheck),
            Some(vec!["ext/deep".to_string()])
        );
    }

    /// `ext/later`, a link below the followed `ext` that the walk never
    /// meets, leads nowhere when the scan meets it, so the scan does not
    /// follow it; it starts to resolve between the scan's visit and the read
    /// after the scan. The recheck compares with what the scan found, so the
    /// next recheck finds the change, and it is due at once.
    #[cfg(unix)]
    #[test]
    fn symlink_unfollowed_link_that_resolves_after_the_scan_keeps_what_the_scan_found() {
        let Some(project) = ReadsAroundTheScan::new("reads-unfollowed-resolves") else {
            return;
        };
        let later = project.outside.0.join("lib/later");
        assert!(symlink_at(&project.outside.0.join("c"), &later, true));
        let (recheck, unsettled) = project.load(
            || (),
            || fs::create_dir_all(project.outside.0.join("c")).unwrap(),
        );
        assert!(
            unsettled,
            "ext/later resolves, though the scan found it led nowhere"
        );
        assert_eq!(recheck.get("ext/later"), Some(&None));
        assert_eq!(
            project.changed(&recheck),
            Some(vec!["ext/later".to_string()])
        );
    }

    /// `ext/notes.txt`, below `ext`, leads to a file when the scan meets it,
    /// and the scan does not follow a link by that name to a file; its
    /// target is replaced by a directory between the scan's visit and the
    /// read after the scan. The next recheck finds the change, and it is due
    /// at once.
    #[cfg(unix)]
    #[test]
    fn symlink_unfollowed_link_whose_kind_changes_after_the_scan_keeps_what_the_scan_found() {
        let Some(project) = ReadsAroundTheScan::new("reads-unfollowed-kind") else {
            return;
        };
        let target = project.outside.0.join("n.txt");
        fs::write(&target, "notes\n").unwrap();
        assert!(symlink_at(
            &target,
            &project.outside.0.join("lib/notes.txt"),
            false
        ));
        let (recheck, unsettled) = project.load(
            || (),
            || {
                fs::remove_file(&target).unwrap();
                fs::create_dir(&target).unwrap();
            },
        );
        assert!(
            unsettled,
            "ext/notes.txt leads to a directory, though the scan found a file"
        );
        assert_eq!(
            project.changed(&recheck),
            Some(vec!["ext/notes.txt".to_string()])
        );
    }

    /// `ext/deep`, read only after the scan, leads to `a`, a linked worktree
    /// when the scan meets the link, so the scan leaves it as one; `a` loses
    /// its `.git` pointer between the scan's visit and the read after the
    /// scan, so the scan might follow the link now. The recheck compares with
    /// what the scan followed of it, nothing, so the next recheck finds the
    /// change, and it is due at once.
    #[cfg(unix)]
    #[test]
    fn symlink_unfollowed_worktree_link_whose_pointer_goes_after_the_scan_is_due_at_once() {
        let Some(project) = ReadsAroundTheScan::new("reads-unfollowed-worktree") else {
            return;
        };
        let pointer = project.outside.0.join("a/.git");
        fs::write(&pointer, "gitdir: /nowhere/repo/.git/worktrees/a\n").unwrap();
        let (recheck, unsettled) = project.load(|| (), || fs::remove_file(&pointer).unwrap());
        assert!(
            unsettled,
            "ext/deep leads to no linked worktree now, though the scan left it as one"
        );
        assert_eq!(recheck.get("ext/deep"), Some(&None));
        assert_eq!(
            project.changed(&recheck),
            Some(vec!["ext/deep".to_string()])
        );
    }

    /// `ext/locked`, below `ext`, leads to a directory the scan cannot list
    /// (mode 0000) when it comes to follow it, so it does not; the directory
    /// gets its bits back between the scan and the read after it. The scan
    /// found the link leading nowhere it could follow, so the next recheck
    /// finds the change, and it is due at once.
    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_unfollowed_link_whose_target_can_be_listed_after_the_scan_is_due_at_once() {
        use std::os::unix::fs::PermissionsExt as _;
        let Some(project) = ReadsAroundTheScan::new("reads-unfollowed-locked") else {
            return;
        };
        if !modes_apply(project.dir.path()) {
            return;
        }
        let locked = project.outside.0.join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("l.ts"), "export {};\n").unwrap();
        assert!(symlink_at(
            &locked,
            &project.outside.0.join("lib/locked"),
            true
        ));
        let mode = |mode| fs::set_permissions(&locked, fs::Permissions::from_mode(mode)).unwrap();
        mode(0o000);
        let (recheck, unsettled) = project.load(|| (), || mode(0o755));
        assert!(
            unsettled,
            "ext/locked can be followed, though the scan could not list its target"
        );
        assert_eq!(
            project.changed(&recheck),
            Some(vec!["ext/locked".to_string()])
        );
    }

    /// Guard: `ext/notes.txt`, a link below `ext` the scan does not follow,
    /// was read by the last recheck, so it is read before the scan; its
    /// target is removed before the scan meets it. The scan judged the link
    /// as it is now, so nothing is due at once, and the read from before the
    /// scan is kept: the next recheck finds the change.
    #[cfg(unix)]
    #[test]
    fn symlink_unfollowed_link_read_before_the_scan_keeps_that_read() {
        let Some(project) = ReadsAroundTheScan::new("reads-unfollowed-known") else {
            return;
        };
        let target = project.outside.0.join("n.txt");
        fs::write(&target, "notes\n").unwrap();
        assert!(symlink_at(
            &target,
            &project.outside.0.join("lib/notes.txt"),
            false
        ));
        let (previous, unsettled) = project.load(|| (), || ());
        assert!(!unsettled);
        let (recheck, unsettled) =
            project.load_after(&previous, || fs::remove_file(&target).unwrap(), || ());
        assert!(!unsettled, "the scan met ext/notes.txt as it is now");
        assert_eq!(
            recheck
                .get("ext/notes.txt")
                .cloned()
                .flatten()
                .map(|read| read.0.kind()),
            Some(LinkKind::File)
        );
        assert_eq!(
            project.changed(&recheck),
            Some(vec!["ext/notes.txt".to_string()])
        );
    }

    /// Guard: links below `ext` that the scan meets and does not follow, read
    /// after the scan only, are settled when they read as the scan found them
    /// (one that leads nowhere, one to a text file) or lead nowhere by then
    /// (one to a text file that is removed between the scan's visit and the
    /// read): a link that resolves to nothing agrees with the scan not
    /// following it.
    #[cfg(unix)]
    #[test]
    fn symlink_unfollowed_links_read_as_the_scan_found_them_or_leading_nowhere_are_settled() {
        let Some(project) = ReadsAroundTheScan::new("reads-unfollowed-settled") else {
            return;
        };
        for (target, at) in [
            ("none", "lib/gone"),
            ("n.txt", "lib/notes.txt"),
            ("m.txt", "lib/memo.txt"),
        ] {
            assert!(symlink_at(
                &project.outside.0.join(target),
                &project.outside.0.join(at),
                false
            ));
        }
        fs::write(project.outside.0.join("n.txt"), "notes\n").unwrap();
        fs::write(project.outside.0.join("m.txt"), "memo\n").unwrap();
        let (recheck, unsettled) = project.load(
            || (),
            || fs::remove_file(project.outside.0.join("m.txt")).unwrap(),
        );
        assert!(!unsettled);
        assert_eq!(
            recheck
                .reads
                .iter()
                .map(|(relative, read)| (
                    relative.as_str(),
                    read.as_ref().map(|read| read.0.kind())
                ))
                .collect::<Vec<_>>(),
            vec![
                ("ext", Some(LinkKind::Dir)),
                ("ext/deep", Some(LinkKind::Dir)),
                ("ext/gone", None),
                ("ext/memo.txt", None),
                ("ext/notes.txt", Some(LinkKind::File)),
            ]
        );
        assert_eq!(project.changed(&recheck), None);
    }

    /// `ext/deep`, which the walk never meets, was read by the last recheck,
    /// so it is read before the scan; it is made again to lead elsewhere
    /// before the scan reads it. The recheck keeps the read from before the
    /// scan, so the next recheck finds the change, and it is due at once.
    #[cfg(unix)]
    #[test]
    fn symlink_link_the_recheck_knew_is_read_before_the_scan() {
        let Some(project) = ReadsAroundTheScan::new("reads-known") else {
            return;
        };
        let (previous, unsettled) = project.load(|| (), || ());
        assert!(!unsettled);
        let deep = project.outside.0.join("lib/deep");
        let (recheck, unsettled) =
            project.load_after(&previous, || project.retarget(&deep, "b"), || ());
        assert!(
            unsettled,
            "the scan found ext/deep otherwise than it was read"
        );
        assert_eq!(
            project.changed(&recheck),
            Some(vec!["ext/deep".to_string()])
        );
    }

    /// Before the scan no link is read that the scan prunes by its name, even
    /// one an earlier recheck read (a configuration that changed since).
    #[cfg(unix)]
    #[test]
    fn symlink_link_the_scan_prunes_by_name_is_not_read_before_the_scan() {
        let Some(project) = ReadsAroundTheScan::new("reads-pruned") else {
            return;
        };
        let root = project.root();
        let counts = LinkRecheckCounts::default();
        let reader = LinkReader {
            project_root: &root,
            counts: Some(&counts),
        };
        let prune = NamePrune::new(&root, &project.options);
        let previous = LinkRecheck {
            reads: vec![
                ("ext".to_string(), None),
                ("ext/node_modules".to_string(), None),
                ("node_modules".to_string(), None),
            ],
            ..LinkRecheck::default()
        };
        let before = read_before_scan(&reader, &prune, &[], &previous);
        assert_eq!(
            before
                .reads
                .iter()
                .map(|(relative, _)| relative.as_str())
                .collect::<Vec<_>>(),
            vec!["ext"]
        );
        assert_eq!(
            *counts.reads.lock().unwrap(),
            BTreeMap::from([("ext".to_string(), 1)])
        );
    }

    /// A `build` link in a JVM package path is pruned or kept by what it
    /// leads to, so it is read like any link, though it leads nowhere:
    /// before the scan, one an earlier recheck read (below `ext`); when the
    /// links are read from the scan, one the walk met, which the recheck then
    /// compares with. `build` at the root and `node_modules`, pruned by their
    /// names alone, are never read.
    #[cfg(unix)]
    #[test]
    fn symlink_link_the_scan_prunes_for_what_it_leads_to_is_read_like_any_other() {
        let Some(project) = ReadsAroundTheScan::new("reads-jvm-build") else {
            return;
        };
        let root = project.root();
        let package = "src/main/java/com/x/build";
        for at in ["build", "node_modules", package] {
            let at = root.join(at);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            assert!(symlink_at(&project.outside.0.join("none"), &at, true));
        }
        let counts = LinkRecheckCounts::default();
        let reader = LinkReader {
            project_root: &root,
            counts: Some(&counts),
        };
        let prune = NamePrune::new(&root, &project.options);
        let previous = LinkRecheck {
            reads: [
                "build",
                "ext",
                "ext/src/main/kotlin/y/build",
                "node_modules",
            ]
            .into_iter()
            .map(|relative| (relative.to_string(), None))
            .collect(),
            ..LinkRecheck::default()
        };
        let before = read_before_scan(&reader, &prune, &[], &previous);
        let read = ["ext", "ext/src/main/kotlin/y/build"];
        assert_eq!(
            before
                .reads
                .iter()
                .map(|(relative, _)| relative.as_str())
                .collect::<Vec<_>>(),
            read
        );
        assert_eq!(
            *counts.reads.lock().unwrap(),
            read.iter()
                .map(|relative| (relative.to_string(), 1))
                .collect::<BTreeMap<_, _>>()
        );

        let paths = crate::sync::index_paths(project.dir.path()).unwrap();
        let policy = WatchPolicy::new(&root);
        let (_, walked) = collect_watch_tree(&root, &policy);
        let counts = LinkRecheckCounts::default();
        let reader = LinkReader {
            project_root: &root,
            counts: Some(&counts),
        };
        let loaded = load_links(&reader, &paths, &policy, &walked, &LinkRecheck::default());
        let reads = counts.reads.lock().unwrap().clone();
        assert_eq!(reads.get(package), Some(&1), "reads: {reads:?}");
        assert_eq!(reads.get("build"), None, "reads: {reads:?}");
        assert_eq!(reads.get("node_modules"), None, "reads: {reads:?}");
        assert_eq!(loaded.recheck.get(package), Some(&None));
    }

    /// After a link changed while the scan read the links, the next recheck
    /// is due at once; otherwise it keeps its time, or starts a whole
    /// interval out, and none is due without a link or with the recheck off.
    #[test]
    fn symlink_recheck_after_a_link_changed_during_the_scan_is_due_at_once() {
        let known = LinkRecheck {
            reads: vec![("ext".to_string(), None)],
            ..LinkRecheck::default()
        };
        let every = Some(Duration::from_secs(60));
        let later = Instant::now() + Duration::from_secs(3600);
        let due = link_recheck_due(Some(later), every, &known, true).unwrap();
        assert!(due <= Instant::now(), "at once");
        assert_eq!(
            link_recheck_due(Some(later), every, &known, false),
            Some(later)
        );
        let start = link_recheck_due(None, every, &known, false).unwrap();
        assert!(start > Instant::now() + Duration::from_secs(50));
        assert_eq!(
            link_recheck_due(Some(later), every, &LinkRecheck::default(), true),
            None
        );
        assert_eq!(link_recheck_due(Some(later), None, &known, true), None);
    }

    /// `leak.ts` is a file link into the project's index directory, where the
    /// scan follows no link. When its target appears it reads differently,
    /// but the links the index follows are as they were and the scan still
    /// refuses it: no sync, not even of its path.
    #[cfg(unix)]
    #[test]
    fn symlink_recheck_never_syncs_a_file_link_the_scan_refuses() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-recheck-refused");
        fs::write(dir.path().join("a.ts"), "export const a = 1;\n").unwrap();
        let index_dir = dir
            .path()
            .join(codegraph_core::index_paths::DEFAULT_CURRENT_DIR);
        if !symlink_at(
            &index_dir.join("leak.ts"),
            &dir.path().join("leak.ts"),
            false,
        ) {
            return;
        }
        let (watcher, synced, full, counts, heard) = rechecking_watcher(dir.path());
        let rounds = || counts.rounds.load(AtomicOrdering::SeqCst);
        let changes = || counts.changes.load(AtomicOrdering::SeqCst);
        fs::write(index_dir.join("leak.ts"), "export const leak = 1;\n").unwrap();
        let read = wait_until(|| changes() > 0);
        let from = rounds();
        let ran = wait_until(|| rounds() >= from + 5);
        watcher.stop();
        assert!(read, "the link that now resolves reads differently");
        assert!(ran, "five more rounds ran");
        assert_eq!(changes(), 1);
        assert_eq!(full.load(AtomicOrdering::SeqCst), 0, "no full sync");
        assert_eq!(syncs_past_the_fence(&synced), Vec::<Vec<String>>::new());
        assert_eq!(*heard.lock().unwrap(), Vec::new(), "no relink");
    }

    /// `.cache/x.ts` is a file link the scan follows (it indexes `.cache`) in
    /// a directory the watcher never watches (a watch-only default), and it
    /// leads through `cur.ts`, a link beside the project, which is made to
    /// lead to another file. The links the index follows are as they were,
    /// and the watcher hands on no path its policy leaves alone, as for an
    /// edit event there: an incremental sync would take that path as out of
    /// scope and drop the file the index holds.
    #[cfg(unix)]
    #[test]
    fn symlink_recheck_hands_on_no_retargeted_file_link_the_watcher_leaves_alone() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-recheck-unwatched");
        let outside = LinkTarget::new("recheck-unwatched");
        fs::write(dir.path().join("a.ts"), "export const a = 1;\n").unwrap();
        fs::create_dir_all(dir.path().join(".cache")).unwrap();
        fs::create_dir_all(outside.0.join("lib")).unwrap();
        fs::write(outside.0.join("v1.ts"), "export const v = 1;\n").unwrap();
        fs::write(outside.0.join("v2.ts"), "export const w = 2;\n").unwrap();
        let cur = outside.0.join("cur.ts");
        // `ext` is in the watched tree, so the watcher reads the links.
        if !symlink_at(&outside.0.join("lib"), &dir.path().join("ext"), true)
            || !symlink_at(&outside.0.join("v1.ts"), &cur, false)
            || !symlink_at(&cur, &dir.path().join(".cache/x.ts"), false)
        {
            return;
        }
        let (watcher, synced, full, counts, heard) = rechecking_watcher(dir.path());
        let rounds = || counts.rounds.load(AtomicOrdering::SeqCst);
        let changes = || counts.changes.load(AtomicOrdering::SeqCst);
        // `cur.ts` leads to `v2.ts` in one step, a new link renamed over it:
        // a round between a removal and a new link would read `.cache/x.ts`
        // dangling, one change more.
        let next = outside.0.join("cur.next");
        assert!(symlink_at(&outside.0.join("v2.ts"), &next, false));
        fs::rename(&next, &cur).unwrap();
        let read = wait_until(|| changes() > 0);
        let from = rounds();
        let ran = wait_until(|| rounds() >= from + 5);
        watcher.stop();
        assert!(read, "the file link reads differently");
        assert!(ran, "five more rounds ran");
        assert_eq!(changes(), 1);
        assert_eq!(full.load(AtomicOrdering::SeqCst), 0, "no full sync");
        assert_eq!(syncs_past_the_fence(&synced), Vec::<Vec<String>>::new());
        assert_eq!(*heard.lock().unwrap(), Vec::new(), "no relink");
    }

    /// The same file link, `.cache/x.ts` through `cur.ts`, retargeted before
    /// a link is made at the root (`notes.txt`, which the scan does not
    /// follow): the reload that link's report runs finds `.cache/x.ts` leads
    /// to another file, and hands its path on no more than the recheck does.
    /// The recheck is on but not due.
    #[cfg(unix)]
    #[test]
    fn symlink_reload_hands_on_no_retargeted_file_link_the_watcher_leaves_alone() {
        use notify::event::CreateKind;
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-reload-unwatched");
        let outside = LinkTarget::new("reload-unwatched");
        fs::write(dir.path().join("a.ts"), "export const a = 1;\n").unwrap();
        fs::create_dir_all(dir.path().join(".cache")).unwrap();
        fs::create_dir_all(outside.0.join("lib")).unwrap();
        fs::write(outside.0.join("v1.ts"), "export const v = 1;\n").unwrap();
        fs::write(outside.0.join("v2.ts"), "export const w = 2;\n").unwrap();
        fs::write(outside.0.join("notes.txt"), "notes\n").unwrap();
        let cur = outside.0.join("cur.ts");
        if !symlink_at(&outside.0.join("lib"), &dir.path().join("ext"), true)
            || !symlink_at(&outside.0.join("v1.ts"), &cur, false)
            || !symlink_at(&cur, &dir.path().join(".cache/x.ts"), false)
        {
            return;
        }
        let counts = Arc::new(LinkRecheckCounts::default());
        let (watcher, log) = logging_watcher(
            dir.path(),
            WatchOptions {
                link_recheck: Some(Duration::from_secs(3600)),
                link_recheck_counts: Some(Arc::clone(&counts)),
                ..quiet_options()
            },
            || Ok(()),
        );
        remove_symlink(&cur);
        assert!(symlink_at(&outside.0.join("v2.ts"), &cur, false));
        let root = w729_root(dir.path());
        assert!(symlink_at(
            &outside.0.join("notes.txt"),
            &root.join("notes.txt"),
            false
        ));
        watcher.ingest_notify_event_for_tests(Ok(
            Event::new(EventKind::Create(CreateKind::File)).add_path(root.join("notes.txt"))
        ));
        watcher.flush_for_tests();
        let full = log.full.recv_timeout(Duration::from_millis(300));
        let incremental = log.incremental.lock().unwrap().clone();
        watcher.stop();
        assert_eq!(counts.walks.load(AtomicOrdering::SeqCst), 1, "one reload");
        assert_eq!(counts.rounds.load(AtomicOrdering::SeqCst), 0, "no recheck");
        assert!(full.is_err(), "no full sync");
        assert!(
            incremental
                .iter()
                .all(|paths| !paths.iter().any(|path| path == ".cache/x.ts")),
            "no sync of .cache/x.ts: {incremental:?}"
        );
    }

    /// Guard: `x.ts`, a followed file link that still leads to the file it
    /// led to, is no retargeted file link. A link made at the root that the
    /// scan does not follow (`notes.txt`) reads the links again, and they
    /// read as they were: no full sync, and `x.ts` is not synced. The
    /// recheck is on but not due.
    #[cfg(unix)]
    #[test]
    fn symlink_reload_syncs_no_file_link_that_still_leads_to_its_file() {
        use notify::event::CreateKind;
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-reload-file-kept");
        let outside = LinkTarget::new("reload-file-kept");
        fs::write(dir.path().join("a.ts"), "export const a = 1;\n").unwrap();
        fs::write(outside.0.join("v1.ts"), "export const v = 1;\n").unwrap();
        fs::write(outside.0.join("notes.txt"), "notes\n").unwrap();
        if !symlink_at(&outside.0.join("v1.ts"), &dir.path().join("x.ts"), false) {
            return;
        }
        let counts = Arc::new(LinkRecheckCounts::default());
        let (watcher, log) = logging_watcher(
            dir.path(),
            WatchOptions {
                link_recheck: Some(Duration::from_secs(3600)),
                link_recheck_counts: Some(Arc::clone(&counts)),
                ..quiet_options()
            },
            || Ok(()),
        );
        let root = w729_root(dir.path());
        assert!(symlink_at(
            &outside.0.join("notes.txt"),
            &root.join("notes.txt"),
            false
        ));
        watcher.ingest_notify_event_for_tests(Ok(
            Event::new(EventKind::Create(CreateKind::File)).add_path(root.join("notes.txt"))
        ));
        watcher.flush_for_tests();
        let full = log.full.recv_timeout(Duration::from_millis(300));
        let incremental = log.incremental.lock().unwrap().clone();
        watcher.stop();
        assert_eq!(counts.walks.load(AtomicOrdering::SeqCst), 1, "one reload");
        assert!(full.is_err(), "no full sync");
        assert!(
            incremental
                .iter()
                .all(|paths| !paths.iter().any(|path| path == "x.ts")),
            "no sync of x.ts: {incremental:?}"
        );
    }

    /// Guard: the same followed file link `x.ts`, beside `skipped`, an
    /// ignored link whose target appears. The recheck reads `skipped`
    /// differently and the links from the scan again; they are as they were,
    /// and `x.ts` still leads to its file: no full sync and no sync.
    #[cfg(unix)]
    #[test]
    fn symlink_recheck_syncs_no_file_link_that_still_leads_to_its_file() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-recheck-file-kept");
        let outside = LinkTarget::new("recheck-file-kept");
        fs::write(dir.path().join("a.ts"), "export const a = 1;\n").unwrap();
        fs::write(dir.path().join(".gitignore"), "skipped/\n").unwrap();
        fs::write(outside.0.join("v1.ts"), "export const v = 1;\n").unwrap();
        if !symlink_at(&outside.0.join("deps"), &dir.path().join("skipped"), true)
            || !symlink_at(&outside.0.join("v1.ts"), &dir.path().join("x.ts"), false)
        {
            return;
        }
        let (watcher, synced, full, counts, heard) = rechecking_watcher(dir.path());
        let rounds = || counts.rounds.load(AtomicOrdering::SeqCst);
        let changes = || counts.changes.load(AtomicOrdering::SeqCst);
        fs::create_dir_all(outside.0.join("deps/pkg")).unwrap();
        fs::write(outside.0.join("deps/pkg/index.ts"), "export {};\n").unwrap();
        let read = wait_until(|| changes() > 0);
        let from = rounds();
        let ran = wait_until(|| rounds() >= from + 5);
        watcher.stop();
        assert!(read, "the link that now resolves reads differently");
        assert!(ran, "five more rounds ran");
        assert_eq!(changes(), 1);
        assert_eq!(full.load(AtomicOrdering::SeqCst), 0, "no full sync");
        assert_eq!(syncs_past_the_fence(&synced), Vec::<Vec<String>>::new());
        assert_eq!(*heard.lock().unwrap(), Vec::new(), "no relink");
    }

    /// A directory link whose target was replaced by another directory at
    /// the same path reads differently: the watches stay on the directory
    /// they were added for, so the links must be watched again.
    #[test]
    fn symlink_recheck_reads_a_link_whose_target_directory_was_replaced_as_changed() {
        let dir = crate::sync::tests::TestDir::new("watch-recheck-identity");
        let outside = LinkTarget::new("recheck-identity");
        fs::create_dir_all(outside.0.join("lib")).unwrap();
        if !symlink_at(&outside.0.join("lib"), &dir.path().join("ext"), true) {
            return;
        }
        let paths = crate::sync::index_paths(dir.path()).unwrap();
        let root = paths.project();
        let policy = WatchPolicy::new(root);
        let (_, walked) = collect_watch_tree(root, &policy);
        let reader = LinkReader {
            project_root: root,
            counts: None,
        };
        let options = codegraph_extract::ExtractOptions::default();
        let recheck = LinkRecheck::read(
            &reader,
            &NamePrune::new(root, &options),
            walked
                .iter()
                .filter_map(|link| policy.normalize_relative(link)),
        );
        assert_eq!(
            recheck
                .reads
                .iter()
                .map(|(relative, read)| (
                    relative.as_str(),
                    read.as_ref().map(|read| read.0.kind())
                ))
                .collect::<Vec<_>>(),
            vec![("ext", Some(LinkKind::Dir))]
        );
        assert_eq!(
            recheck.changed(&reader),
            None,
            "read again, it reads the same"
        );
        // The old directory stays, so the new one cannot reuse its inode.
        fs::rename(outside.0.join("lib"), outside.0.join("lib-old")).unwrap();
        fs::create_dir(outside.0.join("lib")).unwrap();
        assert_eq!(
            recheck.changed(&reader),
            Some(vec!["ext".to_string()]),
            "another directory at the target's path"
        );
    }

    /// `wtl` leads to `wtx`, a linked worktree beside the project, so the
    /// scan prunes it for what it leads to and the recheck reads it. When
    /// `wtx` loses its `.git` pointer the link reads differently, though it
    /// leads to the same directory, and reading the links again follows it;
    /// when the pointer comes back it reads differently again.
    #[cfg(unix)]
    #[test]
    fn symlink_recheck_reads_a_link_whose_target_stops_being_a_linked_worktree_as_changed() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-recheck-worktree-pointer");
        let outside = LinkTarget::new("recheck-worktree-pointer");
        let pointer = outside.0.join("wtx/.git");
        fs::create_dir_all(outside.0.join("wtx")).unwrap();
        fs::write(outside.0.join("wtx/w.ts"), "export const w = 1;\n").unwrap();
        fs::write(&pointer, "gitdir: /nowhere/repo/.git/worktrees/wtx\n").unwrap();
        if !symlink_at(&outside.0.join("wtx"), &dir.path().join("wtl"), true) {
            return;
        }
        let paths = crate::sync::index_paths(dir.path()).unwrap();
        let root = paths.project();
        let policy = WatchPolicy::new(root);
        let reader = LinkReader {
            project_root: root,
            counts: None,
        };
        let loaded = reload_links(&reader, &paths, &policy, Some(&LinkRecheck::default()));
        assert!(
            loaded.links.link_paths.is_empty(),
            "the scan prunes wtl as a linked worktree"
        );
        assert!(
            matches!(loaded.recheck.get("wtl"), Some(Some(_))),
            "the recheck reads wtl"
        );
        assert_eq!(
            loaded.recheck.changed(&reader),
            None,
            "read again, it reads the same"
        );
        fs::remove_file(&pointer).unwrap();
        assert_eq!(
            loaded.recheck.changed(&reader),
            Some(vec!["wtl".to_string()]),
            "wtx is no linked worktree now"
        );
        let next = reload_links(&reader, &paths, &policy, Some(&loaded.recheck));
        assert_eq!(
            next.links.link_paths,
            BTreeSet::from(["wtl".to_string()]),
            "the scan follows wtl now"
        );
        assert_eq!(next.recheck.changed(&reader), None);
        fs::write(&pointer, "gitdir: /nowhere/repo/.git/worktrees/wtx\n").unwrap();
        assert_eq!(
            next.recheck.changed(&reader),
            Some(vec!["wtl".to_string()]),
            "wtx is a linked worktree again"
        );
    }

    /// The links of [`target_pruned_link_tree`], which the scan prunes for
    /// what they lead to, read the same while the scan prunes them alike:
    /// when each target is made again (the old one kept aside, so the new one
    /// cannot reuse its inode), and when each link is made to lead to another
    /// target pruned alike. Each reads differently once it leads to a target
    /// the scan judges otherwise: `bazel-out` to a file, `wtl` to a directory
    /// that is no worktree, `src/build` to a directory; reading the links
    /// again then follows the last two.
    #[cfg(unix)]
    #[test]
    fn symlink_recheck_reads_a_target_pruned_link_the_same_while_the_scan_prunes_it_alike() {
        let _env = crate::test_env::env_guard();
        let dir = crate::sync::tests::TestDir::new("watch-recheck-pruned-alike-reads");
        let outside = LinkTarget::new("recheck-pruned-alike-reads");
        if !target_pruned_link_tree(dir.path(), &outside.0) {
            return;
        }
        let paths = crate::sync::index_paths(dir.path()).unwrap();
        let root = paths.project();
        let policy = WatchPolicy::new(root);
        let reader = LinkReader {
            project_root: root,
            counts: None,
        };
        let loaded = reload_links(&reader, &paths, &policy, Some(&LinkRecheck::default()));
        assert!(
            loaded.links.link_paths.is_empty(),
            "the scan follows none of the links"
        );
        assert_eq!(
            loaded
                .recheck
                .reads
                .iter()
                .map(|(relative, read)| (relative.as_str(), read.is_some()))
                .collect::<Vec<_>>(),
            TARGET_PRUNED_LINKS
                .iter()
                .map(|link| (*link, true))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            loaded.recheck.changed(&reader),
            None,
            "read again, they read the same"
        );
        for target in ["bz", "wtx"] {
            fs::rename(
                outside.0.join(target),
                outside.0.join(format!("{target}.old")),
            )
            .unwrap();
            fs::create_dir(outside.0.join(target)).unwrap();
        }
        fs::write(
            outside.0.join("wtx/.git"),
            "gitdir: /nowhere/repo/.git/worktrees/wtx\n",
        )
        .unwrap();
        fs::remove_file(outside.0.join("sbf")).unwrap();
        fs::write(outside.0.join("sbf"), "not a directory\n").unwrap();
        assert_eq!(
            loaded.recheck.changed(&reader),
            None,
            "each target made again is pruned alike"
        );
        for (to, at) in [("bz2", "hop-bz"), ("wty", "hop-wt"), ("sbg", "hop-sb")] {
            relink_at_once(&outside.0.join(to), &outside.0.join(at));
        }
        assert_eq!(
            loaded.recheck.changed(&reader),
            None,
            "each other target is pruned alike"
        );
        for (to, at) in [("sbf", "hop-bz"), ("plain", "hop-wt"), ("plain2", "hop-sb")] {
            relink_at_once(&outside.0.join(to), &outside.0.join(at));
        }
        assert_eq!(
            loaded.recheck.changed(&reader),
            Some(TARGET_PRUNED_LINKS.map(String::from).to_vec()),
            "each target is judged otherwise"
        );
        let next = reload_links(&reader, &paths, &policy, Some(&loaded.recheck));
        assert_eq!(
            next.links.link_paths,
            BTreeSet::from(["src/build".to_string(), "wtl".to_string()]),
            "the scan follows src/build and wtl now"
        );
        assert_eq!(next.recheck.changed(&reader), None);
    }

    /// The recheck runs every minute on Linux and macOS; Windows runs the
    /// drift sentinel instead.
    #[test]
    fn symlink_recheck_runs_every_minute_except_on_windows() {
        let expected = if cfg!(windows) {
            None
        } else {
            Some(Duration::from_secs(60))
        };
        assert_eq!(link_recheck_default(), expected);
        assert_eq!(WatchOptions::default().link_recheck, expected);
    }
}
