use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use codegraph_core::IndexPaths;
use codegraph_core::config::Config;
use codegraph_core::generated_header::{detect_generated_file, is_minifiable_script};
use codegraph_core::project_path::is_stored_form;
use codegraph_core::source_file::{
    CONFIG_READ_LIMIT, UNREADABLE_MODIFIED_AT, UNREADABLE_SIZE, probe_source_file,
    read_regular_to_string, read_stored_source,
};
use codegraph_core::types::{FileRecord, Language, Node, NodeKind};
use codegraph_extract::{
    ExtensionOverrides, ExtractOptions, SourceText, detect_language_of, is_source_file,
    read_source_file,
};
use codegraph_resolve::ReferenceResolver;
use codegraph_resolve::framework::FrameworkExtractionContext;
use codegraph_resolve::frameworks::godot_dsl_config::GodotDslConfig;
use codegraph_store::queries::{FileReferenceSite, ReferenceSite, ResolutionReplacement};
use codegraph_store::{
    ExtractionStatus, IndexLease, StatePhase, Store, StoreWriteOpen, StoreWritePurpose, classify,
};
use rayon::prelude::*;

use crate::git_pending::{GitIndexCapture, PendingSource};
use crate::link_state::{ListingCache, RehashUnder, record_followed_links, scan_admits_no_file};
use crate::policy::WatchPolicy;

/// Bounded wall-clock budget for acquiring the ONE outer exclusive lease a sync
/// owns. Never a blocking wait: `IndexLease` polls `try_lock` against this
/// monotonic deadline, so a sync behind another writer fails with a typed
/// timeout instead of hanging.
const SYNC_LEASE_TIMEOUT: Duration = Duration::from_secs(30);

/// Cooperative cancellation for a sync's bounded lease loop.
///
/// Frozen plan lines 598-601: `uninit --force` signals cancellation to queued and
/// running watcher lock loops and drains only after every cancellation-aware
/// lease loop has exited. Without this, a watcher sync queued behind uninit's
/// exclusive lease would spin its full [`SYNC_LEASE_TIMEOUT`] before the daemon
/// could finish draining. Cancellation is observed by `IndexLease`'s bounded
/// acquisition loop, so a cancelled sync returns a typed error and mutates
/// nothing.
#[derive(Clone, Debug, Default)]
pub struct SyncCancellation {
    cancelled: Arc<std::sync::atomic::AtomicBool>,
    running: Arc<std::sync::atomic::AtomicUsize>,
}

impl SyncCancellation {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Refuse every queued lease loop and interrupt every running one.
    pub fn cancel(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many cancellation-aware lease loops are currently inside a sync.
    /// A drain waits for this to reach zero after [`cancel`](Self::cancel).
    #[must_use]
    pub fn active_syncs(&self) -> usize {
        self.running.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn enter(&self) -> SyncCancellationGuard<'_> {
        self.running
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        SyncCancellationGuard(self)
    }
}

struct SyncCancellationGuard<'a>(&'a SyncCancellation);

impl Drop for SyncCancellationGuard<'_> {
    fn drop(&mut self) {
        self.0
            .running
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncOutcome {
    pub files_checked: usize,
    pub files_reindexed: usize,
    pub files_skipped_unchanged: usize,
    pub files_removed: usize,
    pub files_ignored: usize,
    pub duration_ms: u128,
    /// Reindexed or removed paths this sync, root-relative and SORTED — the
    /// source set is a `HashSet`, so sorting is required for a stable log line.
    pub changed_paths: Vec<String>,
    /// Root-relative paths that triggered a watcher sync, sorted and deduplicated
    /// by the watcher. Empty for direct/full sync callers. Unlike `changed_paths`,
    /// this remains populated when another writer (for example startup catch-up)
    /// indexed the same event first and this sync consequently skips it unchanged.
    pub trigger_paths: Vec<String>,
    /// References the orphan sweep attempted, resolved and left unresolved
    /// when it ran (upstream #1360), so a sync that healed an interrupted index
    /// does not read as a no-op. Zero on a healthy index.
    pub pending_refs_processed: usize,
    pub pending_refs_resolved: usize,
    pub pending_refs_unresolved: usize,
    /// The control inputs the index records once this sync is done, by
    /// project path (W5-06): the watcher hands their events to the next sync,
    /// though they are no source files. `None` when the sync did not read
    /// them.
    pub control_paths: Option<crate::control_inputs::RecordedInputs>,
    /// Each of `changed_paths` with its file row as this sync left it (`None`
    /// for a removed file), read by the writer before it returned, so a caller
    /// reports on the sync without opening the index again (W5-09d). `None`
    /// when the outcome did not come from a sync that read them.
    pub changed_records: Option<Vec<(String, Option<FileRecord>)>>,
    /// What the synthesis stage did, when this sync ran it: which steps ran
    /// and how many kept their recorded output (W9-00 row 27).
    pub synthesis: Option<Box<codegraph_resolve::synthesis::StageStats>>,
    /// What this sync leaves only to be reported ([`SyncNotices`]). Boxed,
    /// and `None` when there is nothing, so the outcome stays small.
    pub notices: Option<Box<SyncNotices>>,
    /// Whether the sync rebuilt the whole index from source instead of
    /// updating it file by file: a sync of an outdated, interrupted or
    /// replaced index always does, and `codegraph sync` does when it would
    /// re-extract most of the index ([`SyncEscalation::Rebuild`]).
    pub rebuilt: bool,
}

/// What a sync leaves only to be reported, by its caller
/// ([`SyncOutcome::notices`]).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncNotices {
    /// Root-relative entries the sync's scan skipped because the index cannot
    /// store their names exactly, sorted (S1b-8). Empty for a sync that did not
    /// scan. Reported by the CLI on stderr, the daemon and a catch-up sync as
    /// a warning, the watcher at debug level.
    pub unstorable: Vec<PathBuf>,
    /// Root-relative paths of the files the sync could not read, sorted and
    /// each once: each holds the row of a file without content (size -1, no
    /// node), which the next sync reads again. Reported by the CLI on stderr.
    pub unreadable: Vec<String>,
}

impl SyncOutcome {
    /// Records the entries the scan skipped ([`SyncNotices::unstorable`]).
    pub(crate) fn set_unstorable(&mut self, unstorable: Vec<PathBuf>) {
        if !unstorable.is_empty() {
            self.notices.get_or_insert_with(Box::default).unstorable = unstorable;
        }
    }

    /// Records that this sync could not read `relative`
    /// ([`SyncNotices::unreadable`]).
    pub(crate) fn note_unreadable(&mut self, relative: &str) {
        let paths = &mut self.notices.get_or_insert_with(Box::default).unreadable;
        if let Err(at) = paths.binary_search_by(|path| path.as_str().cmp(relative)) {
            paths.insert(at, relative.to_string());
        }
    }

    /// The files this sync could not read ([`SyncNotices::unreadable`]),
    /// sorted.
    pub fn unreadable_paths(&self) -> &[String] {
        self.notices
            .as_deref()
            .map_or(&[], |notices| notices.unreadable.as_slice())
    }

    /// The one-line hint for [`SyncNotices::unstorable`], or `None` when the
    /// scan skipped no name ([`codegraph_extract::unstorable_notice`]).
    pub fn unstorable_notice(&self) -> Option<String> {
        codegraph_extract::unstorable_notice(
            self.notices
                .as_deref()
                .map_or(&[], |notices| notices.unstorable.as_slice()),
        )
    }
}

/// The largest change log a sync keeps (W9-00 row 27): past it the sync
/// reruns the synthesis stage whole.
fn change_log_cap() -> usize {
    #[cfg(test)]
    if let Some(cap) = tests::CHANGE_LOG_CAP.with(std::cell::Cell::get) {
        return cap;
    }
    codegraph_store::DEFAULT_CHANGE_LOG_CAP
}

/// Whether a sync's synthesis stage may keep the steps whose inputs the sync
/// leaves alone (W9-00 row 27): only when the marker was current when the
/// sync began, and while the change log records every base row it writes. A
/// change that reruns the stage whole turns the log off at once.
struct SynthesisReuse {
    logging: bool,
}

impl SynthesisReuse {
    /// Read the marker and, when it vouches for the stored edges, turn the
    /// change log on, before the sync's first write.
    fn begin(store: &Store) -> Result<Self> {
        let logging = codegraph_resolve::synthesis::marker_is_current(store)?;
        if logging {
            store.begin_change_log(change_log_cap())?;
        }
        Ok(Self { logging })
    }

    /// The stage reruns whole: a bootstrap, a control input, the frameworks,
    /// the Dart manifests or the orphan sweep moved what no row records.
    fn whole(&mut self, store: &Store) -> Result<()> {
        self.end(store)
    }

    /// The base rows the sync moved, the log off: `None` when the stage
    /// reruns whole, the log overflowed, or it was never on.
    fn take(&mut self, store: &Store) -> Result<Option<codegraph_store::ChangeSet>> {
        if !self.logging {
            return Ok(None);
        }
        self.logging = false;
        Ok(store.take_change_log()?)
    }

    fn end(&mut self, store: &Store) -> Result<()> {
        if self.logging {
            store.end_change_log()?;
            self.logging = false;
        }
        Ok(())
    }
}

/// How long each part of one incremental sync took (W9-00a), for
/// `CODEGRAPH_PHASE_TIMINGS`. Kept beside [`SyncOutcome`], which compares as a
/// result. The six parts follow one another, so they sum to the sync.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncTimings {
    /// Taking the index lease, opening the index, and scanning the project.
    pub scan: Duration,
    /// Re-extracting and writing the changed files, and the lanes' change
    /// checks that come before the framework pass.
    pub files: Duration,
    /// The framework per-file extract and cross-file finalization.
    pub frameworks: Duration,
    /// Refreshing the dependents' references, re-resolving, writing the lane
    /// rows and markers, and the orphan sweep.
    pub resolve: Duration,
    /// The synthesis inputs check, and the stage when its marker is away.
    pub synthesis: Duration,
    /// Reading back the changed records, recording the links and the git
    /// state, and finishing the mutation.
    pub finish: Duration,
    /// The synthesis stage's own parts, when it ran.
    pub stage: Option<codegraph_resolve::synthesis::StageTimings>,
}

impl SyncTimings {
    /// The six parts by name, in the order the sync runs them.
    pub fn parts(&self) -> [(&'static str, Duration); 6] {
        [
            ("scan", self.scan),
            ("files", self.files),
            ("frameworks", self.frameworks),
            ("resolve", self.resolve),
            ("synthesis", self.synthesis),
            ("finish", self.finish),
        ]
    }
}

/// The time since the last lap: the parts of [`SyncTimings`].
struct Lap(Instant);

impl Lap {
    fn now() -> Self {
        Self(Instant::now())
    }

    fn take(&mut self) -> Duration {
        let now = Instant::now();
        let lap = now.saturating_duration_since(self.0);
        self.0 = now;
        lap
    }
}

/// Read-only difference between the current project scope and the persisted
/// file inventory. Paths are root-relative, sorted, and mutually exclusive.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PendingChanges {
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub removed: Vec<String>,
}

impl PendingChanges {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.modified.is_empty() && self.removed.is_empty()
    }

    #[must_use]
    pub fn total(&self) -> usize {
        self.added.len() + self.modified.len() + self.removed.len()
    }
}

/// Whether a whole-tree sync may rebuild the index instead of re-extracting
/// most of it file by file.
pub enum SyncEscalation<'a> {
    /// Every file is synced one by one, however many there are: the
    /// watcher's syncs, the daemon's and a catch-up sync. A rebuild there
    /// that stopped partway would leave an index no daemon starts on.
    FileByFile,
    /// `codegraph sync`: when the sync would extract at least half the files
    /// the index holds again (rounded up, and never fewer than 200), and the
    /// process may use more than one thread, the index is rebuilt instead,
    /// on at most four threads. The callback hears why, once, before the
    /// rebuild begins.
    Rebuild(&'a mut dyn FnMut(&SyncRebuild)),
}

/// Why `codegraph sync` rebuilt the index ([`SyncEscalation::Rebuild`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncRebuild {
    /// The files the sync would have extracted again one by one: the ones
    /// the scan found new or changed, with every other Lua file when the
    /// Lua loaders changed, or, once the frameworks changed, every file
    /// left to extract again.
    pub reextract: usize,
    /// The files the index held when the sync opened it.
    pub indexed: usize,
    /// The count at or past which the sync rebuilds an index of `indexed`
    /// files: half of them, rounded up, and never fewer than 200.
    pub threshold: usize,
}

/// The fewest files whose re-extraction makes `codegraph sync` rebuild an
/// index (see [`rebuild_threshold`]).
const REBUILD_FLOOR: usize = 200;

/// The most threads a rebuild in place of `codegraph sync` uses, the batched
/// resolution's included: resolving the whole graph takes more memory the
/// more threads it runs on.
const REBUILD_MAX_THREADS: usize = 4;

/// The stack of each thread a rebuild in place of `codegraph sync` runs on:
/// the CLI's main thread's, which the rebuild would otherwise run on.
const REBUILD_STACK_BYTES: usize = 8 * 1024 * 1024;

/// The number of files to extract again at or past which `codegraph sync`
/// rebuilds an index of `indexed` files instead: half of them, rounded up,
/// and never fewer than 200.
fn rebuild_threshold(indexed: usize) -> usize {
    #[cfg(test)]
    let floor = tests::REBUILD_FLOOR
        .with(std::cell::Cell::get)
        .unwrap_or(REBUILD_FLOOR);
    #[cfg(not(test))]
    let floor = REBUILD_FLOOR;
    floor.max(indexed.div_ceil(2))
}

/// What a sync that may rebuild ([`SyncEscalation::Rebuild`]) weighs a
/// count against.
struct RebuildGate<'a> {
    announce: &'a mut dyn FnMut(&SyncRebuild),
    indexed: usize,
    threshold: usize,
}

impl<'a> RebuildGate<'a> {
    /// The gate of a sync that opened an index of `indexed` files, or `None`
    /// when it goes file by file: so asked, or with a single thread to
    /// rebuild on.
    fn open(escalation: SyncEscalation<'a>, indexed: usize) -> Option<Self> {
        match escalation {
            SyncEscalation::FileByFile => None,
            SyncEscalation::Rebuild(announce) => (rayon::current_num_threads() > 1).then(|| Self {
                announce,
                indexed,
                threshold: rebuild_threshold(indexed),
            }),
        }
    }

    /// The rebuild that replaces extracting `reextract` files again, when
    /// that many reach the threshold.
    fn weigh(&self, reextract: usize) -> Option<SyncRebuild> {
        (reextract >= self.threshold).then_some(SyncRebuild {
            reextract,
            indexed: self.indexed,
            threshold: self.threshold,
        })
    }
}

/// Compute the same whole-project candidate delta an ordinary full `sync` would
/// inspect, without acquiring a writer lease or mutating any index byte (#1829).
///
/// This intentionally uses the correctness-first full scan instead of Git's
/// working-tree status: a committed change is absent from `git status`, history
/// can be rebased/shallow, and CodeGraph also supports non-Git projects. The
/// scan reuses the addressed project's include/exclude/custom-extension policy.
/// Existing files use sync's `(size, mtime) -> content hash` decision, so the
/// reported counts match the work the next whole-tree sync will perform.
pub fn pending_project_changes(
    project_root: impl AsRef<Path>,
    store: &Store,
) -> Result<PendingChanges> {
    Ok(pending_project_changes_detailed(project_root, store)?.0)
}

/// [`pending_project_changes`], and which computation answered: the git fast
/// path when git can see every change since the index was built (#1878),
/// otherwise the full inventory.
pub fn pending_project_changes_detailed(
    project_root: impl AsRef<Path>,
    store: &Store,
) -> Result<(PendingChanges, PendingSource)> {
    let project_root = project_root.as_ref();
    let paths = index_paths(project_root)?;
    let scope = ProjectScope::load(project_root, &paths)?;
    if let Some(fast) = crate::git_pending::git_fast_pending(project_root, store, &scope.options)? {
        return Ok((fast, PendingSource::GitFastPath));
    }
    Ok((
        full_inventory(project_root, store, &scope)?,
        PendingSource::FullInventory,
    ))
}

/// The reference answer: a full scan against the persisted inventory, never
/// consulting git.
pub fn pending_full_inventory(
    project_root: impl AsRef<Path>,
    store: &Store,
) -> Result<PendingChanges> {
    let project_root = project_root.as_ref();
    let paths = index_paths(project_root)?;
    let scope = ProjectScope::load(project_root, &paths)?;
    full_inventory(project_root, store, &scope)
}

/// The most threads a full inventory judges its files on, however many CPUs
/// the process may use. On a 32-CPU Linux host a 40,000-file inventory took no
/// less wall time on more than eight threads, and on 32 it spent about six
/// times the system time it did on eight.
const INVENTORY_MAX_THREADS: usize = 8;

/// A full inventory takes one thread for each this many files, a last part
/// counting as a whole, up to [`INVENTORY_MAX_THREADS`]: an inventory of this
/// many files or fewer is judged on the calling thread alone.
const INVENTORY_FILES_PER_THREAD: usize = 256;

/// How many files an inventory thread takes at a time, at most.
const INVENTORY_BATCH: usize = 64;

fn full_inventory(
    project_root: &Path,
    store: &Store,
    scope: &ProjectScope,
) -> Result<PendingChanges> {
    let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    full_inventory_on(
        project_root,
        store,
        scope,
        cpus.min(INVENTORY_MAX_THREADS),
        INVENTORY_FILES_PER_THREAD,
    )
}

/// [`full_inventory`] with its files judged on at most `max_threads` threads,
/// and on no more than one for each `files_per_thread` files or part of them
/// (0 counts as 1).
fn full_inventory_on(
    project_root: &Path,
    store: &Store,
    scope: &ProjectScope,
    max_threads: usize,
    files_per_thread: usize,
) -> Result<PendingChanges> {
    let scan = codegraph_extract::engine::scan_project_with_stats(project_root, &scope.options)?;
    // A status read only notes the skipped names; init and sync report them.
    if let Some(notice) = codegraph_extract::unstorable_notice(&scan.unstorable) {
        tracing::debug!("{notice}");
    }
    // A path reached through a new, retargeted or unrecorded link is re-read:
    // its stored stat may describe a different file (#935).
    let rehash = RehashUnder::for_scan(store, &scan.links)?;
    let tracked = store
        .all_files()?
        .into_iter()
        .map(|file| (file.path.clone(), file))
        .collect::<BTreeMap<_, _>>();
    Ok(judge_inventory(
        project_root,
        scope,
        &rehash,
        scan.files,
        &tracked,
        max_threads,
        files_per_thread,
    ))
}

/// The full inventory of the scanned files `on_disk` against the `tracked`
/// file rows, by path: each scanned file judged as [`sync_one`] would judge
/// it, on at most `max_threads` threads and no more than one for each
/// `files_per_thread` files ([`judge_scanned`]), and every row the scan did
/// not find removed.
fn judge_inventory(
    project_root: &Path,
    scope: &ProjectScope,
    rehash: &RehashUnder,
    on_disk: Vec<String>,
    tracked: &BTreeMap<String, FileRecord>,
    max_threads: usize,
    files_per_thread: usize,
) -> PendingChanges {
    let on_disk_set = on_disk.iter().cloned().collect::<BTreeSet<_>>();

    let max_file_size = scope.options.max_file_size;
    // A file's verdict reads the filesystem, its stored row and the scope,
    // never the store, so the files are judged in parallel: an unchanged one
    // costs a stat and an open, and this inventory answers `status` wherever
    // git's fast path declines, as `core.ignorecase` makes it by default on
    // Windows and macOS.
    let changes = judge_scanned(&on_disk, max_threads, files_per_thread, |relative| {
        // The scan yields stored forms only (S1b-1).
        debug_assert!(
            codegraph_core::project_path::is_stored_form(relative),
            "scan produced {relative:?}"
        );
        let full = project_root.join(relative);
        match tracked.get(relative) {
            None => {
                untracked_is_added(&full, relative, max_file_size).then_some(ScannedChange::Added)
            }
            Some(stored) => {
                let reread = rehash.covers(relative);
                tracked_change(&full, relative, stored, max_file_size, reread)
                    .map(ScannedChange::Tracked)
            }
        }
    });
    let mut pending = PendingChanges::default();
    for (relative, change) in on_disk.into_iter().zip(changes) {
        match change {
            Some(ScannedChange::Added) => pending.added.push(relative),
            Some(ScannedChange::Tracked(PendingChange::Modified)) => {
                pending.modified.push(relative);
            }
            Some(ScannedChange::Tracked(PendingChange::Removed)) => {
                pending.removed.push(relative);
            }
            None => {}
        }
    }
    for relative in tracked.keys() {
        if !on_disk_set.contains(relative) {
            pending.removed.push(relative.clone());
        }
    }

    pending.added.sort();
    pending.modified.sort();
    pending.removed.sort();
    pending
}

/// How many files a sync that found `scanned` on disk would extract again
/// before its path loop ([`SyncRebuild::reextract`]): the new and changed
/// files, judged as the full inventory judges them, and every other Lua file
/// when the Lua loaders changed or their record is missing. A file the sync
/// removes is not extracted, so it does not count.
fn files_to_reextract(
    project_root: &Path,
    store: &Store,
    scope: &ProjectScope,
    rehash: &RehashUnder,
    scanned: &[String],
    tracked: Vec<FileRecord>,
) -> Result<usize> {
    let tracked = tracked
        .into_iter()
        .map(|file| (file.path.clone(), file))
        .collect::<BTreeMap<_, _>>();
    let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let pending = judge_inventory(
        project_root,
        scope,
        rehash,
        scanned.to_vec(),
        &tracked,
        cpus.min(INVENTORY_MAX_THREADS),
        INVENTORY_FILES_PER_THREAD,
    );
    let mut reextract = pending.added.len() + pending.modified.len();
    if matches!(
        crate::lua_modules::loaders_change(store, &scope.options.lua_loaders)?,
        crate::lua_modules::LoadersChange::Loaders | crate::lua_modules::LoadersChange::Bootstrap
    ) {
        let counted = pending
            .modified
            .iter()
            .chain(&pending.removed)
            .map(String::as_str)
            .collect::<HashSet<_>>();
        reextract +=
            crate::lua_modules::every_lua_file(store, &|path| counted.contains(path))?.len();
    }
    Ok(reextract)
}

/// Rebuild the index `store`, the writer a sync opened, holds instead of
/// syncing it file by file ([`SyncEscalation::Rebuild`]): the writer hands
/// its lease back and the index is rebuilt under it as an outdated one is
/// migrated, in a pool of at most [`REBUILD_MAX_THREADS`] threads that the
/// batched resolution's own thread joins too. `on_progress` is called on
/// this thread, as the sync calls it.
fn rebuild_instead(
    project_root: &Path,
    paths: &IndexPaths,
    scope: &ProjectScope,
    store: Box<Store>,
    started: Instant,
    on_progress: &mut impl FnMut(usize, usize),
) -> Result<SyncOutcome> {
    let authorization = (*store).into_rebuild_authorization()?;
    let threads = REBUILD_MAX_THREADS.min(rayon::current_num_threads());
    let pool = Arc::new(
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|index| format!("codegraph-rebuild-{index}"))
            .stack_size(REBUILD_STACK_BYTES)
            .build()
            .context("starting the rebuild's threads")?,
    );
    #[cfg(test)]
    let fail_once_begun = tests::FAIL_AFTER_REBUILD_BEGINS.with(std::cell::Cell::get);
    let (progress, reports) = std::sync::mpsc::channel();
    std::thread::scope(|threads| {
        let rebuild = threads.spawn(|| {
            let resolution = Arc::clone(&pool);
            pool.install(move || {
                #[cfg(test)]
                tests::FAIL_AFTER_REBUILD_BEGINS.with(|fail| fail.set(fail_once_begun));
                crate::migrate::migrate_project(
                    project_root,
                    paths,
                    authorization,
                    scope,
                    started,
                    Some(resolution),
                    move |done, total| {
                        // The receiver goes only once this rebuild returns.
                        let _ = progress.send((done, total));
                    },
                )
            })
        });
        for (done, total) in reports {
            on_progress(done, total);
        }
        rebuild
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

/// What the next sync does with an indexed file it does not keep as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PendingChange {
    Modified,
    Removed,
}

/// Where the full inventory lists a file the scan found, when the next sync
/// does not keep it as it is: a file the index does not hold that it records,
/// or an indexed one it changes or drops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScannedChange {
    Added,
    Tracked(PendingChange),
}

/// `judge`'s verdict on each of `files`, in their order, worked out on the
/// calling thread and up to `max_threads - 1` threads of the inventory's own,
/// no more threads in all than one for each `files_per_thread` files or part
/// of them (0 counts as 1).
///
/// Never on rayon's global pool: a pool worker takes a job sent in from
/// outside only once it has no work of its own left to do or steal, so an
/// inventory would wait for the whole of any parallel section another sync in
/// the process is running. The threads take the next batch of files from a
/// shared counter and keep each verdict's index, so the answer is the same
/// whatever the number of threads and however they are scheduled. A panic on
/// one of them is raised again on the calling thread, as if it had judged the
/// file itself.
fn judge_scanned(
    files: &[String],
    max_threads: usize,
    files_per_thread: usize,
    judge: impl Fn(&String) -> Option<ScannedChange> + Sync,
) -> Vec<Option<ScannedChange>> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let threads = max_threads.min(files.len().div_ceil(files_per_thread.max(1)));
    if threads <= 1 {
        return files.iter().map(judge).collect();
    }
    // Small enough batches that every thread has one.
    let batch = files.len().div_ceil(threads).min(INVENTORY_BATCH);
    let next = AtomicUsize::new(0);
    let work = || {
        let mut found = Vec::new();
        loop {
            let start = next.fetch_add(batch, Ordering::Relaxed);
            if start >= files.len() {
                return found;
            }
            let end = (start + batch).min(files.len());
            for (offset, relative) in files[start..end].iter().enumerate() {
                if let Some(change) = judge(relative) {
                    found.push((start + offset, change));
                }
            }
        }
    };
    let found = std::thread::scope(|scope| {
        // A thread the system will not start leaves its share to the others.
        let helpers = (1..threads)
            .map_while(|_| {
                std::thread::Builder::new()
                    .name("codegraph-inventory".to_string())
                    .spawn_scoped(scope, work)
                    .inspect_err(|error| {
                        tracing::debug!("full inventory: one thread fewer: {error}");
                    })
                    .ok()
            })
            .collect::<Vec<_>>();
        let mut found = work();
        for helper in helpers {
            match helper.join() {
                Ok(more) => found.extend(more),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        found
    });
    let mut verdicts = vec![None; files.len()];
    for (index, change) in found {
        verdicts[index] = Some(change);
    }
    verdicts
}

/// Whether the next sync records the file at `full` (`relative` in the
/// project), which the index does not hold, as [`sync_one`] decides it: every
/// source file, and every file it cannot read, whose row records the failure.
/// An MPEG transport stream named `.ts` is not source, and a path that names
/// no regular file the scan admits gets no row.
pub(crate) fn untracked_is_added(full: &Path, relative: &str, max_file_size: u64) -> bool {
    match is_source_file(full, relative, max_file_size) {
        Ok(source) => source,
        Err(error) => SourceText::of_failed_read(&error).is_some(),
    }
}

/// What the next sync does with the indexed file at `full` (`relative` in the
/// project) whose row is `stored`, as [`sync_one`] decides it: `None` when it
/// keeps the row. A matching stat stands for the content only while the file
/// still opens the way a read opens it, and never with `reread` (#935). A
/// stat or read that fails because the path names no regular file removes the
/// row; any other failure records it, a change unless the row records that
/// failure already.
pub(crate) fn tracked_change(
    full: &Path,
    relative: &str,
    stored: &FileRecord,
    max_file_size: u64,
    reread: bool,
) -> Option<PendingChange> {
    let failed = |error: &std::io::Error| match SourceText::of_failed_read(error) {
        Some(SourceText::Unreadable(failure))
            if codegraph_extract::engine::records_read_failure(stored, failure) =>
        {
            None
        }
        Some(_) => Some(PendingChange::Modified),
        None => Some(PendingChange::Removed),
    };
    let metadata = match fs::metadata(full) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return Some(PendingChange::Removed),
        Err(error) => return failed(&error),
    };
    if !reread
        && stored.size == metadata.len() as i64
        && stored.modified_at == modified_millis(&metadata)
        && probe_source_file(full, &metadata, max_file_size).is_ok()
    {
        return None;
    }
    match read_source_file(full, relative, max_file_size) {
        Ok((_, source)) => match source.content_hash() {
            // A tracked file that became a video clip leaves the index.
            None => Some(PendingChange::Removed),
            Some(hash) if stored.content_hash != hash => Some(PendingChange::Modified),
            Some(_) => None,
        },
        Err(error) => failed(&error),
    }
}

pub fn sync_project_once(project_root: impl AsRef<Path>) -> Result<SyncOutcome> {
    sync_project_once_with_progress(project_root, |_, _| {})
}

/// [`sync_project_once`] under a caller-owned [`SyncCancellation`], so a daemon
/// shutdown can refuse this sync's queued lease loop and interrupt a running one
/// instead of waiting out the full lease budget.
pub fn sync_project_once_cancellable(
    project_root: impl AsRef<Path>,
    cancel: &SyncCancellation,
) -> Result<SyncOutcome> {
    let project_root = project_root.as_ref();
    let paths = index_paths(project_root)?;
    let scope = ProjectScope::load(project_root, &paths)?;
    sync_project_once_with_scope(
        project_root,
        &paths,
        &scope,
        Some(cancel),
        SyncEscalation::FileByFile,
        |_, _| {},
    )
    .map(|(outcome, _)| outcome)
}

/// Like [`sync_project_once`] but invokes `on_progress(done, total)` after each
/// candidate file is processed, letting a caller drive a progress bar. The
/// callback is a pure side effect: it never gates or reorders work, so the
/// result stays byte-equivalent to `index --force`.
pub fn sync_project_once_with_progress(
    project_root: impl AsRef<Path>,
    on_progress: impl FnMut(usize, usize),
) -> Result<SyncOutcome> {
    sync_project_once_with_progress_timed(project_root, SyncEscalation::FileByFile, on_progress)
        .map(|(outcome, _)| outcome)
}

/// [`sync_project_once_with_progress`], rebuilding the index instead as
/// `escalation` allows, and how long each part of the sync took (W9-00a):
/// `None` when the index was rebuilt instead, as an outdated or interrupted
/// one is.
pub fn sync_project_once_with_progress_timed(
    project_root: impl AsRef<Path>,
    escalation: SyncEscalation<'_>,
    on_progress: impl FnMut(usize, usize),
) -> Result<(SyncOutcome, Option<SyncTimings>)> {
    let project_root = project_root.as_ref();
    let paths = index_paths(project_root)?;
    let scope = ProjectScope::load(project_root, &paths)?;
    sync_project_once_with_scope(project_root, &paths, &scope, None, escalation, on_progress)
}

fn sync_project_once_with_scope(
    project_root: &Path,
    paths: &IndexPaths,
    scope: &ProjectScope,
    cancel: Option<&SyncCancellation>,
    escalation: SyncEscalation<'_>,
    mut on_progress: impl FnMut(usize, usize),
) -> Result<(SyncOutcome, Option<SyncTimings>)> {
    let options = &scope.options;
    let include = options.include.clone();
    let exclude = options.exclude.clone();
    let started = Instant::now();
    let mut timings = SyncTimings::default();

    // CLASSIFY BEFORE MUTATING A ROW (frozen plan lines 557-565). The gate takes
    // the ONE outer exclusive lease, classifies under it, and either hands back
    // the incremental writer for a corroborated Current namespace or the
    // lease-retaining authorization that escalates to a forced full migration.
    // Future/Corrupt/unauthorized-Uninitialized fail here, before any byte moves.
    let _active = cancel.map(SyncCancellation::enter);
    match open_sync_writer(paths, cancel)? {
        SyncWriter::Incremental(mut store) => {
            // Forget the git record before any row moves, and capture git
            // before the scan, so the record this sync writes is race-safe.
            crate::git_pending::forget(&store)?;
            let git_capture = GitIndexCapture::begin(project_root, options);
            let scan = codegraph_extract::engine::scan_project_with_stats(project_root, options)?;
            // Re-read whatever a new, retargeted or unrecorded link reaches, so a
            // same-stat file behind a moved link cannot keep its old graph (#935).
            let rehash = RehashUnder::for_scan(&store, &scan.links)?;
            let mut candidates = scan.files;
            // Cold CLI sync has no watcher event list, so removals are found by
            // diffing tracked files against scan_project's current in-scope set.
            // This includes both physically absent files and still-present files
            // that a newly loaded include/exclude/.gitignore rule moved out of
            // scope. Both flow through sync_one's forced-absent branch.
            let on_disk = candidates.iter().cloned().collect::<HashSet<_>>();
            let tracked = store.all_files()?;
            // What `codegraph sync` weighs a rebuild against: the files the
            // index holds as the sync opens it.
            let mut gate = RebuildGate::open(escalation, tracked.len());
            let mut absent = Vec::new();
            for tracked in &tracked {
                if !on_disk.contains(&tracked.path) {
                    absent.push(tracked.path.clone());
                }
            }
            // A sync that would extract most of the index again before its
            // path loop rebuilds it instead, before any file's rows change.
            if let Some(open) = &mut gate {
                let reextract =
                    files_to_reextract(project_root, &store, scope, &rehash, &candidates, tracked)?;
                if let Some(rebuild) = open.weigh(reextract) {
                    (open.announce)(&rebuild);
                    drop(git_capture);
                    let outcome = rebuild_instead(
                        project_root,
                        paths,
                        scope,
                        store,
                        started,
                        &mut on_progress,
                    )?;
                    return Ok((outcome, None));
                }
            }
            // `all_files` is ordered by path, but sort explicitly so the appended
            // tail is deterministic regardless of the query's ordering.
            absent.sort();
            candidates.extend(absent);
            timings.scan = started.elapsed();

            let mut outcome = match sync_paths_with_store(
                &mut store,
                project_root,
                candidates,
                Some(&on_disk),
                &rehash,
                scope,
                &include,
                &exclude,
                gate.as_ref(),
                started,
                &mut on_progress,
                &mut timings,
            )? {
                PathsSync::Synced(outcome) => *outcome,
                // The frameworks changed, and extracting the rest again one
                // by one would reach the threshold: the rows the sync wrote
                // go with the database the rebuild replaces.
                PathsSync::Rebuild(rebuild) => {
                    if let Some(open) = &mut gate {
                        (open.announce)(&rebuild);
                    }
                    drop(git_capture);
                    let outcome = rebuild_instead(
                        project_root,
                        paths,
                        scope,
                        store,
                        started,
                        &mut on_progress,
                    )?;
                    return Ok((outcome, None));
                }
            };
            outcome.set_unstorable(scan.unstorable);
            let mut tail = Lap::now();
            record_followed_links(&store, &scan.links)?;
            if let Some(capture) = git_capture {
                capture.record(&store, project_root, options, !scan.links.is_empty())?;
            }
            store.finish_current_mutation()?;
            timings.finish += tail.take();
            Ok((outcome, Some(timings)))
        }
        SyncWriter::MigrationRequired(authorization) => crate::migrate::migrate_project(
            project_root,
            paths,
            authorization,
            scope,
            started,
            None,
            &mut on_progress,
        )
        .map(|outcome| (outcome, None)),
    }
}

/// What [`upgrade_outdated_index_once`] found under its exclusive lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutdatedUpgrade {
    /// A complete index an older extraction version built, or a current one
    /// whose database is not the one its state slot published, rebuilt from
    /// source into the current namespace.
    Upgraded(Box<SyncOutcome>),
    /// Any other namespace, left untouched; the text says why. A current
    /// index whose state slot names no binding yet is bound on the way, as its
    /// first sync binds it.
    Skipped(String),
}

/// Rebuild a complete index an older extraction version built, or a current
/// index whose database is not the one its state slot published, and nothing
/// else: the upgrade a daemon runs before it serves, ahead of its startup gate
/// for an outdated index and after the gate refused a replaced database.
///
/// The state gate classifies an older version's `building` and `current`
/// phases as `Outdated` (its `uninitialized` one is `Uninitialized`), and
/// `codegraph sync` migrates both. An automatic upgrade must not undo an older
/// `uninit --force` or recreate a database someone removed, so this takes
/// ONE exclusive lease, reclassifies under it, and requires an `Outdated`
/// status whose authoritative slot records the `current` phase, or a `Current`
/// status, with no uninitialized tombstone and the database file. Only then
/// does it open the namespace as `codegraph sync` opens it, under the same
/// lease, so no writer can change the namespace between the check and the
/// rebuild. That open reads a `Current` namespace's database: one that is not
/// the database the slot published is rebuilt, as an `Outdated` namespace is
/// migrated, and the one it published is left as it is.
pub fn upgrade_outdated_index_once(project_root: impl AsRef<Path>) -> Result<OutdatedUpgrade> {
    let project_root = project_root.as_ref();
    let paths = index_paths(project_root)?;
    let scope = ProjectScope::load(project_root, &paths)?;
    let started = Instant::now();
    let lease = IndexLease::acquire_exclusive_existing(
        &paths,
        Instant::now() + SYNC_LEASE_TIMEOUT,
        || false,
    )?;
    if let Some(reason) = not_an_index_to_upgrade(&paths)? {
        return Ok(OutdatedUpgrade::Skipped(reason));
    }
    match Store::open_for_write(&paths, lease, StoreWritePurpose::IncrementalSync)? {
        StoreWriteOpen::FullRebuildRequired(authorization)
            if matches!(
                authorization.status(),
                ExtractionStatus::Outdated { .. } | ExtractionStatus::Replaced { .. }
            ) =>
        {
            crate::migrate::migrate_project(
                project_root,
                &paths,
                authorization,
                &scope,
                started,
                None,
                |_, _| {},
            )
            .map(|outcome| OutdatedUpgrade::Upgraded(Box::new(outcome)))
        }
        // The database is the one the `Current` namespace published, so
        // nothing is rebuilt. The open bound the slot if it named no binding.
        StoreWriteOpen::Current(store) => {
            store.finish_current_mutation()?;
            Ok(OutdatedUpgrade::Skipped(
                "the current index's database is the one its state slot published".to_string(),
            ))
        }
        // The check above held this lease, so the gate classifies the same
        // namespace; any other answer is refused, not written.
        _ => bail!(
            "the index state gate did not authorize upgrading {}",
            paths.current_root().display()
        ),
    }
}

/// Why the namespace is neither a complete index an older extraction version
/// built nor a current one, or `None` when it is either. Whether a current
/// index's database is the one its state slot published only a read of the
/// database tells: the write open after this check does it.
fn not_an_index_to_upgrade(paths: &IndexPaths) -> Result<Option<String>> {
    let classification = classify(paths);
    match classification.status() {
        ExtractionStatus::Outdated { .. } => {
            let record = classification.authoritative().map(|slot| &slot.record);
            if record.and_then(|record| record.phase) != Some(StatePhase::Current) {
                return Ok(Some(format!(
                    "the outdated index records phase {}, not {}",
                    record.map_or("unknown", |record| record.phase_raw.as_str()),
                    StatePhase::Current.as_wire()
                )));
            }
        }
        ExtractionStatus::Current => {}
        status => return Ok(Some(format!("index state is {status}"))),
    }
    match fs::symlink_metadata(paths.tombstone()) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Ok(_) => return Ok(Some("its uninitialized tombstone is present".to_string())),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspecting {}", paths.tombstone().display()));
        }
    }
    match fs::symlink_metadata(paths.current_db()) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(None),
        Ok(_) => Ok(Some("its database is not a regular file".to_string())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(Some("its database is missing".to_string()))
        }
        Err(error) => {
            Err(error).with_context(|| format!("inspecting {}", paths.current_db().display()))
        }
    }
}

/// One project's immutable configuration for ONE sync operation.
///
/// Loaded from the addressed project's resolved [`IndexPaths`] — its current-root
/// `config.toml` (scan/extract options) and current-root `codegraph.json`
/// (extension overrides + Godot DSL fields). Nothing here reads a process-global
/// value, another project's index root, or the process working directory, so a
/// watcher, a direct sync, and a startup catch-up on different projects inside one
/// process each operate under their own settings.
pub(crate) struct ProjectScope {
    pub(crate) options: ExtractOptions,
    pub(crate) framework: FrameworkExtractionContext,
}

impl ProjectScope {
    pub(crate) fn load(project_root: &Path, paths: &IndexPaths) -> Result<Self> {
        let config = Config::load_for_paths(None, paths)?;
        let extensions = ExtensionOverrides::load_for_paths(paths);
        let framework = FrameworkExtractionContext::new(
            project_root.to_string_lossy().into_owned(),
            GodotDslConfig::load_for_paths(paths),
        )
        .with_max_file_size(config.indexing.max_file_size);
        Ok(Self {
            options: ExtractOptions::for_project(&config, extensions),
            framework,
        })
    }
}

/// What the state gate authorized for ONE sync.
enum SyncWriter {
    /// A corroborated `Current` namespace, open for incremental mutation under
    /// the retained exclusive lease. Boxed because the state gate already yields
    /// a boxed `Store`, so this variant stays the same size as the authorization.
    Incremental(Box<Store>),
    /// A namespace that cannot be updated file-by-file. The opaque authorization
    /// still owns the same exclusive lease, which the migration reuses.
    MigrationRequired(codegraph_store::StoreWriteAuthorization),
}

pub(crate) fn index_paths(project_root: &Path) -> Result<IndexPaths> {
    Ok(IndexPaths::resolve(
        project_root,
        std::env::var("CODEGRAPH_DIR").ok().as_deref(),
    )?)
}

/// Acquire the ONE outer exclusive lease and classify under it. The retained
/// status decides policy; no precheck-then-reclassify happens anywhere.
fn open_sync_writer(paths: &IndexPaths, cancel: Option<&SyncCancellation>) -> Result<SyncWriter> {
    if let Some(cancel) = cancel
        && cancel.is_cancelled()
    {
        bail!(
            "sync of {} was cancelled before acquiring the index lease",
            paths.current_root().display()
        );
    }
    let deadline = Instant::now() + SYNC_LEASE_TIMEOUT;
    let cancelled = || cancel.is_some_and(SyncCancellation::is_cancelled);
    let lease = IndexLease::acquire_or_create_exclusive(paths, deadline, cancelled)?;
    match Store::open_for_write(paths, lease, StoreWritePurpose::IncrementalSync)? {
        StoreWriteOpen::Current(store) => {
            // The sync's closing TRUNCATE checkpoint folds what it writes; no
            // auto-checkpoint before it copies pages the sync writes again.
            store.defer_wal_checkpoints_to_valve()?;
            Ok(SyncWriter::Incremental(store))
        }
        StoreWriteOpen::FullRebuildRequired(authorization) => {
            Ok(SyncWriter::MigrationRequired(authorization))
        }
        StoreWriteOpen::UninitContinuation(_) => {
            // The gate never returns this for an incremental sync; keep it a
            // typed refusal rather than an unreachable panic.
            bail!(
                "index namespace {} awaits an explicit `codegraph init`",
                paths.current_root().display()
            )
        }
    }
}

pub fn sync_changed_paths(
    project_root: impl AsRef<Path>,
    db_path: impl AsRef<Path>,
    paths: impl IntoIterator<Item = impl AsRef<Path>>,
) -> Result<SyncOutcome> {
    sync_changed_paths_current_scope(project_root, db_path, paths, None)
}

/// Scoped sync under the addressed project's config as it exists at the start
/// of THIS operation. The watcher uses this path so queued events can never
/// re-admit a file that a newer config has excluded.
pub(crate) fn sync_changed_paths_cancellable(
    project_root: impl AsRef<Path>,
    db_path: impl AsRef<Path>,
    paths: impl IntoIterator<Item = impl AsRef<Path>>,
    cancel: &SyncCancellation,
) -> Result<SyncOutcome> {
    sync_changed_paths_current_scope(project_root, db_path, paths, Some(cancel))
}

fn sync_changed_paths_current_scope(
    project_root: impl AsRef<Path>,
    db_path: impl AsRef<Path>,
    changed: impl IntoIterator<Item = impl AsRef<Path>>,
    cancel: Option<&SyncCancellation>,
) -> Result<SyncOutcome> {
    let started = Instant::now();
    let project_root = project_root.as_ref();
    let db_path = db_path.as_ref();
    let paths = index_paths(project_root)?;
    // The caller-supplied database must BE this project's resolved database.
    // Accepting any other path would let a watcher mutate a namespace the state
    // gate never classified, so a mismatch fails closed.
    if db_path != paths.current_db() {
        bail!(
            "incremental sync target {} is not the resolved database {}",
            db_path.display(),
            paths.current_db().display()
        );
    }

    // The addressed project's current config drives extraction and migration.
    // Reloading it for every incremental operation prevents a queued event from
    // re-admitting a file that a newer scope has excluded.
    let scope = ProjectScope::load(project_root, &paths)?;
    let include = scope.options.include.clone();
    let exclude = scope.options.exclude.clone();

    // Same classify-before-mutate gate as the cold full sync: a Current namespace
    // stays incremental, while Missing/Outdated/recoverable Building escalate to a
    // forced migration under the SAME retained exclusive lease.
    let _active = cancel.map(SyncCancellation::enter);
    match open_sync_writer(&paths, cancel)? {
        SyncWriter::Incremental(mut store) => {
            // Rows change only for these paths, so the git record stays valid
            // once they are in its always-reclassified set (#1878). That is
            // written before the first row moves.
            let changed = changed
                .into_iter()
                .map(|path| path.as_ref().to_path_buf())
                .collect::<Vec<_>>();
            let normalizer = WatchPolicy::new(project_root);
            let requested = changed
                .iter()
                .filter_map(|path| normalizer.normalize_relative(path))
                .collect::<BTreeSet<_>>();
            crate::git_pending::extend_for_incremental(
                &store,
                project_root,
                &scope.options,
                &requested,
            )?;
            let PathsSync::Synced(outcome) = sync_paths_with_store(
                &mut store,
                project_root,
                changed,
                None,
                &RehashUnder::default(),
                &scope,
                &include,
                &exclude,
                None,
                started,
                |_, _| {},
                &mut SyncTimings::default(),
            )?
            else {
                // No gate, no rebuild: a scoped sync goes file by file.
                bail!(
                    "a scoped sync of {} asked to rebuild the index",
                    project_root.display()
                );
            };
            store.finish_current_mutation()?;
            Ok(*outcome)
        }
        SyncWriter::MigrationRequired(authorization) => crate::migrate::migrate_project(
            project_root,
            &paths,
            authorization,
            &scope,
            started,
            None,
            |_, _| {},
        ),
    }
}

/// How [`sync_paths_with_store`] ended.
enum PathsSync {
    Synced(Box<SyncOutcome>),
    /// The frameworks changed, and the files left to extract again reach the
    /// gate's threshold: the caller rebuilds the index instead.
    Rebuild(SyncRebuild),
}

#[allow(clippy::too_many_arguments)]
fn sync_paths_with_store(
    store: &mut Store,
    project_root: &Path,
    paths: impl IntoIterator<Item = impl AsRef<Path>>,
    scanned: Option<&HashSet<String>>,
    rehash: &RehashUnder,
    scope: &ProjectScope,
    include: &[String],
    exclude: &[String],
    gate: Option<&RebuildGate<'_>>,
    started: std::time::Instant,
    mut on_progress: impl FnMut(usize, usize),
    timings: &mut SyncTimings,
) -> Result<PathsSync> {
    let mut lap = Lap::now();
    let policy = WatchPolicy::with_config(
        project_root,
        &scope.options.ignore_dirs,
        &scope.options.ignore_paths,
        include,
        exclude,
    )
    .with_extension_overrides(Arc::clone(&scope.options.extensions));
    let mut outcome = SyncOutcome::default();
    let mut changed = false;
    let mut seen = HashSet::new();

    let mut dependent_sites = BTreeMap::new();
    let mut dependent_fallbacks = BTreeSet::new();
    let mut reindexed = HashSet::new();
    let mut changed_names = ChangedNames::default();
    // The directory listings, and the record of followed links, this sync
    // reads to judge a stored path whose lookup a directory refuses: each
    // is read once a sync, however many of its paths the sync judges.
    let mut listings = ListingCache::default();
    // Whether the synthesis stage may keep the steps whose inputs this sync
    // leaves alone (W9-00 row 27): the marker, read before any change
    // withdraws it as the lanes' markers are, says the stored edges are the
    // stage's output over the base graph as the sync finds it, and the
    // change log on this, the one write connection, holds every base row
    // the sync writes from here on.
    let mut synthesis_reuse = SynthesisReuse::begin(store)?;
    // An index without the module-surface marker was built before the rows
    // existed, or a sync failed after its first mutation: this sync
    // reconciles every JavaScript-family file, even with nothing changed.
    let surface_bootstrap = crate::module_surfaces::needs_bootstrap(store)?;
    // The same for the C/C++ dependents of changed type declarations: every
    // C/C++ file is re-resolved once (W4-CPP-04).
    let cpp_bootstrap = crate::cpp_dependents::needs_bootstrap(store)?;
    // And for the Java files whose resolution reads other files' heads and
    // packages: every Java file is re-resolved once (W4-JVM-01).
    let java_bootstrap = crate::java_heads::needs_bootstrap(store)?;
    let kotlin_bootstrap = crate::kotlin_surfaces::needs_bootstrap(store)?;
    let scala_bootstrap = crate::scala_surfaces::needs_bootstrap(store)?;
    let csharp_bootstrap = crate::csharp_surfaces::needs_bootstrap(store)?;
    let member_bootstrap = crate::member_surfaces::needs_bootstrap(store)?;
    let ruby_bootstrap = crate::ruby_heads::needs_bootstrap(store)?;
    let cfml_bootstrap = crate::cfml_heads::needs_bootstrap(store)?;
    let swift_bootstrap = crate::swift_heads::needs_bootstrap(store)?;
    let objc_bootstrap = crate::objc_heads::needs_bootstrap(store)?;
    let go_bootstrap = crate::go_heads::needs_bootstrap(store)?;
    let solidity_bootstrap = crate::solidity_heads::needs_bootstrap(store)?;
    // And for the Rust files writing a path receiver whose type came or
    // went: every Rust file is re-resolved once (W4-RS-03).
    let rust_bootstrap = crate::rust_receivers::needs_bootstrap(store)?;
    // And for the Rust names whose reach other files' module structure
    // decides: every Rust file is re-resolved once (upstream #3014).
    let rust_modules_bootstrap = crate::rust_modules::needs_bootstrap(store)?;
    // And for the PHP files whose calls walk other files' class heads:
    // every PHP file is re-resolved once (W4-PHP-01).
    let php_bootstrap = crate::php_heads::needs_bootstrap(store)?;
    // And for the calls through a class name whose walk reads other files'
    // class heads: every file such a walk reads is re-resolved once (W5-07).
    let class_heads_bootstrap = crate::class_heads::needs_bootstrap(store)?;
    // And for the PHP, Pascal and CFML references retried by a name in any
    // case: every file of those languages is re-resolved once (W4-PHP-03).
    let case_bootstrap = crate::case_folded::needs_bootstrap(store)?;
    // And for the Lua files whose calls read other files' locals and module
    // exports: every Lua file is re-resolved once (W4-LUA-01). A rebuild for
    // an unreadable row starts with the marker current, and a sync with
    // nothing changed never withdraws it: withdraw it before anything
    // changes, so one stopping partway leaves the next to rebuild again.
    let lua_bootstrap = crate::lua_modules::needs_bootstrap(store)?;
    if lua_bootstrap {
        crate::lua_modules::withdraw_marker(store)?;
    }
    // And for the R calls of a base function's name whose binding's line a
    // failed sync may have changed: every R file is re-resolved once
    // (W4-R-01).
    let r_bootstrap = crate::r_bindings::needs_bootstrap(store)?;
    // And for the Play routes references whose actions a failed sync's
    // changes moved: every routes file is re-resolved once (W7-19c). The
    // lane compares the changed files' surfaces only when the index recorded
    // Play: otherwise a Play this sync detects is a framework change, which
    // re-extracts every file.
    let play_bootstrap = crate::play_routes::needs_bootstrap(store)?;
    let recorded_frameworks =
        crate::control_inputs::recorded_frameworks(store)?.unwrap_or_default();
    let recorded = |framework: &str| recorded_frameworks.iter().any(|name| name == framework);
    changed_names.play.track = recorded("play");
    // And for the Laravel route references whose controllers a failed
    // sync's changes moved, and the Drupal handlers and hooks (W7-19d):
    // every file holding one is re-resolved once. Each lane compares only
    // when the index recorded its framework, as Play's does.
    let laravel_bootstrap = crate::laravel_routes::needs_bootstrap(store)?;
    changed_names.laravel.track = recorded("laravel");
    let drupal_bootstrap = crate::drupal_refs::needs_bootstrap(store)?;
    changed_names.drupal.track = recorded("drupal");
    // And for the Rails route references whose controllers a failed sync's
    // changes moved (W7-19e), the same way.
    let rails_bootstrap = crate::rails_routes::needs_bootstrap(store)?;
    changed_names.rails.track = recorded("rails");
    // And for the Vapor route handlers whose candidates a failed sync's
    // changes moved (W7-19g), the same way.
    let vapor_bootstrap = crate::vapor_routes::needs_bootstrap(store)?;
    changed_names.vapor.track = recorded("vapor");
    // And for the bridge references a failed sync's changes moved (W7-21):
    // the bridge-facts rows are rebuilt and, in a project a bridge is
    // detected in, every JavaScript-family, Swift and Objective-C file is
    // re-resolved once. The lane compares only when the index recorded a
    // bridge reading the rows, as Play's does.
    let rn_bootstrap = crate::rn_bridges::needs_bootstrap(store)?;
    // And for the module bridges whose wiring a failed sync's changes
    // moved (W7-24 cost, OD-B73): every file holding a `module.M:`
    // reference is re-resolved once and the wiring rows are rebuilt.
    let terraform_bootstrap = crate::terraform_wiring::needs_bootstrap(store)?;
    changed_names.rn_bridges.track = crate::rn_bridges::READERS.iter().any(|name| recorded(name));
    // And for the Rust references the module rule links to a crate root a
    // failed sync's changes added or removed (W7-19h): every Rust file is
    // re-resolved once. The lane retries only when the index recorded Rust,
    // as Play's does.
    let rust_crate_roots_bootstrap = crate::rust_crate_roots::needs_bootstrap(store)?;
    let mut rust_crate_roots_track = recorded("rust");
    // And for the Dart files whose bare calls read other files' class heads:
    // every Dart file is re-resolved once (W4-DART-01). A rebuild for an
    // unreadable row starts with the marker current: withdraw it before
    // anything changes.
    let dart_bootstrap = crate::dart_heads::needs_bootstrap(store)?;
    if dart_bootstrap {
        crate::dart_heads::withdraw_marker(store)?;
    }
    // And for the Dart names and imports that read other files' directives:
    // every Dart file is re-resolved once (W4-DART-02).
    let dart_library_bootstrap = crate::dart_libraries::needs_bootstrap(store)?;
    if dart_library_bootstrap {
        crate::dart_libraries::withdraw_marker(store)?;
    }

    // And for the control files resolution reads (W5-06): every file of the
    // three kinds is re-resolved once. Read here, before a change withdraws
    // the marker.
    let control_bootstrap = crate::control_inputs::needs_bootstrap(store)?;
    // Whether an unchanged dependent's stored references stand in for its
    // extraction this sync (W5-09e), read before a change withdraws the
    // marker.
    let stored_refs_marker =
        crate::resolved_refs::valid_marker(store, &scope.options, &scope.framework)?;

    // A Shopify theme whose marker came or went reclassifies its JSON
    // templates and moves the references its Liquid files make (W4-LIQ-01):
    // the templates join the paths, which the pass below keeps or drops as
    // the scan would.
    let shopify_bootstrap = crate::shopify_themes::needs_bootstrap(store)?;
    let mut paths = paths
        .into_iter()
        .map(|path| path.as_ref().to_path_buf())
        .collect::<Vec<_>>();
    let requested = paths
        .iter()
        .filter_map(|path| policy.normalize_relative(path))
        .collect::<Vec<_>>();
    let shopify = crate::shopify_themes::theme_refresh(
        store,
        project_root,
        requested.iter().map(String::as_str),
        shopify_bootstrap,
    )?;
    paths.extend(shopify.json_paths.iter().map(std::path::PathBuf::from));
    #[cfg(test)]
    if tests::FAIL_AFTER_SHOPIFY_REFRESH.with(std::cell::Cell::get) {
        bail!("injected sync failure after the theme lane's refresh");
    }
    // A `project.godot` that came or went moves the `addons/` beside it in
    // or out of scope (OD-B17): its files join the paths, which the pass
    // below keeps or drops as the scan would.
    paths.extend(crate::godot_addons::files_beside_changed_projects(
        store,
        project_root,
        &policy,
        requested.iter().map(String::as_str),
    )?);
    // A nested `.git` file that came, went or changed may make the folder
    // holding it a linked worktree, pruned whole, or no longer one (upstream
    // #848, #945): its files join the paths the same way.
    paths.extend(crate::godot_addons::files_below_changed_git_pointers(
        store,
        project_root,
        &policy,
        requested.iter().map(String::as_str),
    )?);
    // The project's custom Lua loaders and module roots (#1617), compared
    // with the settings the index records before anything changes, once
    // every marker the first change withdraws is read: new settings
    // withdraw the record first, so a sync stopping partway leaves the next
    // one to extract every Lua file again (W9-02).
    let loaders_change = crate::lua_modules::loaders_change(store, &scope.options.lua_loaders)?;
    if loaders_change != crate::lua_modules::LoadersChange::Same {
        changed_names.begin_mutation(store)?;
        crate::lua_modules::withdraw_loaders(store)?;
    }
    let total = paths.len();
    for (done, path) in paths.into_iter().enumerate() {
        let Some(relative) = policy.normalize_relative(path.as_path()) else {
            outcome.files_ignored += 1;
            on_progress(done + 1, total);
            continue;
        };
        if !seen.insert(relative.clone()) {
            on_progress(done + 1, total);
            continue;
        }
        outcome.files_checked += 1;
        // A full sync reconciles against the scan it just ran, so the scan alone
        // decides scope, exactly as for `index --force`. The watch policy is
        // stricter on purpose (it never watches `.cache`, a top-level
        // `.codegraph-*` directory, and the other watch-only defaults), so it may
        // only judge the paths an incremental sync was handed.
        let in_scope = match scanned {
            Some(scanned) => scanned.contains(&relative),
            None => policy.should_handle_file(&relative),
        };
        if !in_scope && store.file_by_path(&relative)?.is_none() {
            outcome.files_ignored += 1;
            on_progress(done + 1, total);
            continue;
        }
        if sync_one(
            project_root,
            store,
            &relative,
            scope,
            rehash,
            &mut listings,
            &mut outcome,
            &mut dependent_sites,
            &mut dependent_fallbacks,
            &mut changed_names,
            !in_scope,
            false,
        )? {
            changed = true;
            reindexed.insert(relative);
        }
        on_progress(done + 1, total);
    }
    // The files whose references into a changed or removed file this sync
    // refreshes at their sites, as the paths left them: a navigation call
    // in one may read its destination through the changed file (W7-23b's
    // N2).
    let extraction_dependents: BTreeSet<String> = dependent_sites.keys().cloned().collect();
    // A TS/JS local annotated as one of a changed file's types' properties
    // (`ed: Widget['inputEditor']`) reads the property's declaration from that
    // file's text, and its call leads elsewhere: a dependent whose refreshed
    // site is on such an annotation's line goes whole. One typed through a
    // namespace import of a changed module (`cache: lib.LRUCache`) may be
    // parked under a name many calls share: a dependent whose refreshed site
    // is on the line of a namespace import, an alias or a default import
    // retries its parked member calls at their sites (B-TS3). The files
    // these typed calls send whole go whole after the class-head lane, which
    // compares their supertype edges at their refreshed sites, as for any
    // site dependent: the typed calls move no `extends` edge.
    let typed = crate::ts_typed_dependents::typed_dependents(
        project_root,
        scope.options.max_file_size,
        &dependent_sites,
    );
    let mut ts_typed_whole = typed.whole;
    for (file, sites) in
        crate::ts_typed_dependents::parked_member_call_sites(store, &typed.renamed_importers)?
    {
        dependent_sites.entry(file).or_default().extend(sites);
    }

    // What resolution reads of the control files and the Dart pubspec
    // manifests (W5-06), compared once the paths are processed and before any
    // lane reads the changes: a kind that moved re-resolves its files whole
    // below, and a framework that came or went re-extracts every file now, so
    // the lanes see those files too.
    let (mut control, mut pubspecs) = check_control_inputs(
        store,
        project_root,
        scanned.is_some(),
        control_bootstrap,
        &requested,
        &mut changed_names,
        &mut synthesis_reuse,
    )?;
    let any_bootstrap = surface_bootstrap
        || cpp_bootstrap
        || java_bootstrap
        || kotlin_bootstrap
        || scala_bootstrap
        || csharp_bootstrap
        || member_bootstrap
        || ruby_bootstrap
        || cfml_bootstrap
        || swift_bootstrap
        || objc_bootstrap
        || go_bootstrap
        || solidity_bootstrap
        || rust_bootstrap
        || rust_modules_bootstrap
        || php_bootstrap
        || class_heads_bootstrap
        || case_bootstrap
        || lua_bootstrap
        || r_bootstrap
        || dart_bootstrap
        || dart_library_bootstrap
        || play_bootstrap
        || laravel_bootstrap
        || drupal_bootstrap
        || rails_bootstrap
        || vapor_bootstrap
        || rn_bootstrap
        || terraform_bootstrap
        || rust_crate_roots_bootstrap
        || shopify_bootstrap
        || !shopify.moved.is_empty();
    // A bootstrap re-resolves dependents without `begin_mutation`: the
    // synthesized edges go stale with them, so their marker goes first
    // (W7-14).
    if any_bootstrap {
        codegraph_resolve::synthesis::withdraw_marker(store)?;
        synthesis_reuse.whole(store)?;
    }
    // A sync with nothing to do detects no framework: the frameworks read
    // their control files (`package.json`, the Tauri markers), which are the
    // JS kind's inputs, and the sources a changed file brings.
    let block = changed
        || any_bootstrap
        || control.any()
        || pubspecs.moved()
        || loaders_change != crate::lua_modules::LoadersChange::Same
        || crate::control_inputs::frameworks_unchecked(store)?;
    // A control row an older engine wrote, whose inputs still read the same,
    // takes this engine's digests: in the rows a sync of the block writes
    // last, or here, in a sync that writes none.
    if !block {
        control.write_upgraded_rows(store)?;
    }
    let mut resolver = ReferenceResolver::new(project_root.to_string_lossy())
        .with_max_file_size(scope.options.max_file_size)
        .with_lua_loaders(Arc::clone(&scope.options.lua_loaders));
    let mut frameworks = Vec::new();
    let mut frameworks_changed = false;
    // Whether the Lua loader names changed, or the record of them is
    // missing: every Lua and Luau file is extracted again below (W9-02).
    let lua_reextract = matches!(
        loaders_change,
        crate::lua_modules::LoadersChange::Loaders | crate::lua_modules::LoadersChange::Bootstrap
    );
    if block {
        (frameworks, frameworks_changed) = detect_frameworks(&mut resolver, store)?;
        // Extracting every stored file again for a framework change, or every
        // Lua file for the loaders, drops the row of one gone from disk, which
        // the sync was not handed: the control inputs, the manifests and the
        // frameworks above were read with it, and a fresh index reads them
        // without it. So the files gone go first, judged by the stat
        // `sync_one` starts with, and those are read again from the files
        // left. A framework change only the Lua files' removal brings has
        // every other file judged too.
        let mut judge = if frameworks_changed {
            Some(GoneFiles::Every)
        } else {
            lua_reextract.then_some(GoneFiles::Lua)
        };
        while let Some(files) = judge {
            if !remove_gone_files(
                project_root,
                store,
                files,
                &mut listings,
                &mut outcome,
                &mut dependent_sites,
                &mut dependent_fallbacks,
                &mut changed_names,
                &mut reindexed,
            )? {
                break;
            }
            (control, pubspecs) = check_control_inputs(
                store,
                project_root,
                scanned.is_some(),
                control_bootstrap,
                &requested,
                &mut changed_names,
                &mut synthesis_reuse,
            )?;
            (frameworks, frameworks_changed) = detect_frameworks(&mut resolver, store)?;
            judge = (files == GoneFiles::Lua && frameworks_changed).then_some(GoneFiles::Every);
        }
    }
    if frameworks_changed {
        // Every file not extracted yet is extracted again below: past the
        // threshold, `codegraph sync` rebuilds the index instead.
        if let Some(gate) = gate {
            let left = store
                .all_files()?
                .iter()
                .filter(|file| {
                    !reindexed.contains(&file.path)
                        && !changed_names.removed_files.contains(&file.path)
                })
                .count();
            if let Some(rebuild) = gate.weigh(left) {
                return Ok(PathsSync::Rebuild(rebuild));
            }
        }
        changed_names.begin_mutation(store)?;
        synthesis_reuse.whole(store)?;
        crate::control_inputs::withdraw_frameworks_marker(store)?;
        // Every file is re-extracted and re-resolved: no lane compares.
        changed_names.play.track = false;
        changed_names.laravel.track = false;
        changed_names.drupal.track = false;
        changed_names.rails.track = false;
        changed_names.vapor.track = false;
        changed_names.rn_bridges.track = false;
        rust_crate_roots_track = false;
        for file in store.all_files()? {
            if reindexed.contains(&file.path) || changed_names.removed_files.contains(&file.path) {
                continue;
            }
            if sync_one(
                project_root,
                store,
                &file.path,
                scope,
                rehash,
                &mut listings,
                &mut outcome,
                &mut dependent_sites,
                &mut dependent_fallbacks,
                &mut changed_names,
                false,
                true,
            )? {
                reindexed.insert(file.path);
            }
        }
    }
    // A loader call is an import only under the settings that name it
    // (W9-02): when the loader names changed, or the record is missing,
    // every Lua and Luau file is extracted again, before any lane reads
    // the changes. A framework change has re-extracted every file already.
    if lua_reextract && !frameworks_changed {
        let skip =
            |path: &str| reindexed.contains(path) || changed_names.removed_files.contains(path);
        for path in crate::lua_modules::every_lua_file(store, &skip)? {
            if sync_one(
                project_root,
                store,
                &path,
                scope,
                rehash,
                &mut listings,
                &mut outcome,
                &mut dependent_sites,
                &mut dependent_fallbacks,
                &mut changed_names,
                false,
                true,
            )? {
                reindexed.insert(path);
            }
        }
        #[cfg(test)]
        if tests::FAIL_AFTER_LUA_LOADER_REEXTRACT.with(std::cell::Cell::get) {
            bail!("injected sync failure once every Lua file is extracted again");
        }
    }

    if block {
        note_python_global_readers(
            project_root,
            store,
            scope,
            &reindexed,
            stored_refs_marker.is_some(),
            &mut changed_names,
            &mut dependent_sites,
            &mut dependent_fallbacks,
        )?;
        note_python_fixture_readers(
            project_root,
            store,
            &reindexed,
            &changed_names,
            &mut dependent_sites,
            &mut dependent_fallbacks,
        )?;
        // A Spring config key binds by its relaxed spelling, and a second
        // profile file's key moves an existing binding's confidence or
        // target, which no name lookup reaches (W7-19c): a changed config
        // file retries every reference a key can bind, the unresolved ones by
        // their whole names, the resolved ones by site.
        if !frameworks_changed
            && frameworks.iter().any(|name| name == "spring")
            && reindexed
                .iter()
                .chain(&changed_names.removed_files)
                .any(|file| codegraph_resolve::frameworks::spring::is_spring_config_file(file))
        {
            changed_names.note_any(store.unresolved_config_key_names()?);
            for found in store.resolved_config_key_sites()? {
                if !reindexed.contains(&found.file_path) {
                    merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, found);
                }
            }
        }
        // What other files read from a changed JavaScript-family module's
        // text no node records (W4a-F3): the files resolving through it, up
        // the barrels that forward it, re-resolve whole.
        let surfaces = crate::module_surfaces::note_surface_changes(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.js_surfaces,
            &reindexed,
            !changed_names.added_files.is_empty()
                || !changed_names.removed_files.is_empty()
                || control
                    .changed
                    .contains(&crate::control_inputs::ControlKind::Js),
            surface_bootstrap,
        )?;
        for file in &surfaces.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        changed_names.note_all(surfaces.names.iter().cloned());
        // B-TS3 — what a TS/JS typed call reads past the file it imports: an
        // indexed type's property class, which the type's file imports
        // through a barrel that moved; and the class a call reaches through
        // an alias, a namespace, a barrel's renaming, a supertype or an
        // indexed type, which gained the method: every parked call of the
        // JavaScript family whose method's name a changed file's class
        // gained is retried at its site, however many share the name, and
        // so is every such call that links an imported value.
        let gained: Vec<String> = changed_names
            .ts_gained
            .values()
            .flatten()
            .cloned()
            .collect::<BTreeSet<String>>()
            .into_iter()
            .collect();
        for (file, sites) in crate::ts_typed_dependents::gained_method_call_sites(store, &gained)? {
            if !reindexed.contains(&file) && !dependent_fallbacks.contains(&file) {
                dependent_sites.entry(file).or_default().extend(sites);
            }
        }
        ts_typed_whole.extend(crate::ts_typed_dependents::indexed_readers(
            store,
            project_root,
            scope.options.max_file_size,
            &surfaces.files,
        )?);
        // W7-31 (OD-B72) — a module re-extracted with its facts unchanged
        // may still import its value's class through a barrel that moved in
        // this sync (the two-hop), and the surface lane re-resolves no
        // re-extracted file: when the lane walked, lane B takes its
        // bindings after all.
        if surfaces.walked() {
            for (module, importers) in std::mem::take(&mut changed_names.quiet_bindings) {
                let into = changed_names.bindings.entry(module).or_default();
                for (importer, sites) in importers {
                    into.entry(importer).or_default().extend(sites);
                }
            }
        }
        // What a Terraform module bridge reads beside its reference: a
        // module declaration's `source` and `component`, a variable's
        // `default`, the names a directory declares, and which `.tf` files
        // the module's directory holds (W7-24c). Only a changed file whose
        // wiring row moved, a `.tf` or `.tofu` file that came or went, or a
        // missing marker re-resolves whole every file holding a `module.M:`
        // reference: one scan of both reference tables, uncapped (W7-24
        // cost, OD-B73).
        let terraform = crate::terraform_wiring::wiring_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.terraform,
            changed_names
                .added_files
                .iter()
                .chain(&changed_names.removed_files)
                .chain(&changed_names.file_nodes_changed)
                .any(|path| crate::terraform_wiring::is_module_entry_candidate(path)),
            terraform_bootstrap,
        )?;
        if terraform.rewire {
            for file in store.terraform_module_reference_files()? {
                dependent_sites.remove(&file);
                dependent_fallbacks.insert(file);
            }
        }
        // What C/C++ resolution in an unchanged file read from a changed
        // file's text: its same-stem header, or the aliases and class heads
        // an alias lookup walks (W4-CPP-04), or the namespace aliases and
        // macros a qualified name reads (W4-CPP-07).
        let mut namespaces = crate::cpp_namespace_rows::namespace_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.cpp.namespaces,
            &reindexed,
            cpp_bootstrap,
        )?;
        // What typing a receiver in an unchanged C/C++ file read of a changed
        // file's text: the return types its functions are declared with, its
        // classes' data members, methods and bases. The names whose readings
        // changed, and those whose readings write a name the other lanes saw
        // change, seed the member-site lane.
        let cpp_members = crate::cpp_member_rows::member_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.cpp_members,
            cpp_bootstrap,
        )?;
        // The C/C++ lanes' work, limited in proportion to what they read: past
        // it, every file a change may reach goes whole.
        let cpp_budget = changed_names.cpp.budget();
        // The namespace rows' names go whole; the member rows' are read at
        // the sites their chains and locals read them.
        let cpp_names = namespaces.names.clone();
        let mut member_names = cpp_members.names.clone();
        let mut member_readings = cpp_members.readings.clone();
        if !cpp_bootstrap {
            let mut changed = changed_names.cpp.changed_names(store)?;
            changed.extend(namespaces.names.iter().cloned());
            // A name that became, or stopped being, one of the project's
            // scopes moves what a type written under it is: the readings
            // writing it (the declarations writing it are the declared-type
            // lane's, at their sites).
            changed.extend(changed_names.cpp.flipped_scope_names());
            // And a class that gained a method a waiting call names: the
            // readings writing it, whose calls the tail retry may not reach.
            let gained = changed_names.cpp.gained_classes_waited_on(store)?;
            // And a class one of whose bases started or stopped depending on
            // its template parameters: the members of the class and of the
            // bases a member lookup walks.
            let mut dependent = cpp_members.dependent.clone();
            // And a file whose includes changed, or that includes a file
            // that came or went: of namesake class declarations, the one a
            // caller's member lookup reads may now be another.
            let (included, included_bases) = cpp_members.included_namesakes(
                store,
                &resolver.store_context(store),
                &changed_names.cpp_members,
                changed_names
                    .added_files
                    .iter()
                    .chain(&changed_names.removed_files)
                    .chain(&changed_names.file_nodes_changed),
                &changed_names.cpp.namesake_classes(),
                &mut member_readings,
            )?;
            member_names.extend(included);
            dependent.extend(included_bases);
            let dependent = changed_names.cpp.with_bases(&dependent);
            member_names.extend(cpp_members.mentioning(
                store,
                &changed_names.cpp_members,
                &changed,
                &gained,
                &dependent,
                &mut member_readings,
            )?);
        }
        let cpp = changed_names.cpp.dependent_files(
            store,
            project_root,
            scope.options.max_file_size,
            &reindexed,
            cpp_bootstrap,
            &cpp_names,
            &member_names,
            &member_readings.data_only(),
            // As `cpp_declared_type_sites` reads a file's sites.
            &|file: &str| {
                stored_refs_marker.is_some()
                    && !resolver.framework_extraction_reads_other_files(file)
            },
        )?;
        for file in &cpp.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        // And the references a type that came or went may reach as a
        // declared type or a base, at their sites.
        cpp_declared_type_sites(
            project_root,
            store,
            scope,
            &resolver,
            &cpp,
            stored_refs_marker.is_some(),
            &mut dependent_sites,
            &mut dependent_fallbacks,
        )?;
        // And the references whose chains or locals read a member-row seed.
        for (file, sites) in &cpp.member_sites {
            if !is_stored_form(file) {
                continue;
            }
            for site in sites {
                merge_dependent_site(
                    &mut dependent_sites,
                    &mut dependent_fallbacks,
                    FileReferenceSite {
                        file_path: file.clone(),
                        site: Some(site.clone()),
                    },
                );
            }
        }
        // And the parked calls of a method a class gained whose receivers
        // may be typed with that class, however many share its name's tail.
        for (file, sites) in &cpp.gained_sites {
            if !is_stored_form(file) {
                continue;
            }
            for site in sites {
                merge_dependent_site(
                    &mut dependent_sites,
                    &mut dependent_fallbacks,
                    FileReferenceSite {
                        file_path: file.clone(),
                        site: Some(site.clone()),
                    },
                );
            }
        }
        let lanes = cpp_budget.summary();
        tracing::debug!(
            work = lanes.work,
            read = lanes.input,
            limit = lanes.limit,
            peak_per_mille = lanes.peak,
            spent = lanes.spent,
            spent_in = lanes.spent_in,
            by_memory = lanes.by_memory,
            probes = lanes.probes,
            grown = lanes.grown,
            grown_per_mille = lanes.grown_peak,
            watermark = lanes.watermark,
            whole = cpp.files.len(),
            member_files = cpp.member_read.0,
            member_refs_read = cpp.member_read.1,
            member_sites = cpp.member_sites.values().map(BTreeSet::len).sum::<usize>(),
            "C/C++ lanes' work budget"
        );
        #[cfg(test)]
        crate::cpp_dependents::tests::LAST_BUDGET.with(|last| {
            last.set(Some((lanes.work, lanes.input, lanes.limit, lanes.spent_in)));
        });
        drop(cpp_budget);
        // What Java resolution in an unchanged file read from a changed
        // file: the heads its scope walks pass through, the packages its
        // imports are from (W4-JVM-01), and the namesakes the heads' names
        // mean, whose moves re-resolve the references inside the types
        // walking past them, at their sites.
        let java = crate::java_heads::java_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.java,
            &reindexed,
            &changed_names.removed_files,
            java_bootstrap,
        )?;
        for file in &java.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        java_span_sites(
            project_root,
            store,
            scope,
            &resolver,
            &java.spans,
            &reindexed,
            stored_refs_marker.is_some(),
            &mut dependent_sites,
            &mut dependent_fallbacks,
        )?;
        // And Kotlin's: the heads its walks pass through, the receivers its
        // lambdas run on, the project-wide receiver types and a Gradle
        // script's owners (W4-JVM-03).
        let kotlin = crate::kotlin_surfaces::kotlin_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.kotlin,
            &reindexed,
            &changed_names.removed_files,
            kotlin_bootstrap,
        )?;
        for file in &kotlin.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        changed_names.note_all(kotlin.names.iter().cloned());
        // And Scala's: the heads and package objects its walks pass through,
        // and what a candidate's own text says of it (W4-SC-01).
        let scala = crate::scala_surfaces::scala_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.scala,
            &reindexed,
            &changed_names.removed_files,
            scala_bootstrap,
        )?;
        for file in &scala.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        changed_names.note_all(scala.names.iter().cloned());
        // And C#'s: the `global using`s of a project's files, the heads a
        // nested type is reached through, and owners that flipped between a
        // type and a namespace (W4-CS-01).
        let csharp = crate::csharp_surfaces::csharp_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.csharp,
            &reindexed,
            &changed_names.removed_files,
            csharp_bootstrap,
        )?;
        for file in &csharp.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        changed_names.note_all(csharp.names.iter().cloned());
        // And what a C#, Java or Kotlin call through a declared member reads
        // of the classes it inherits (W4-CS-03).
        let members = crate::member_surfaces::member_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.members,
            &reindexed,
            &changed_names.removed_files,
            member_bootstrap,
        )?;
        for file in &members.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        // And what a bare Ruby call reads of the classes and modules its
        // class inherits and mixes in (W4-RB-01).
        let ruby = crate::ruby_heads::ruby_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.ruby,
            &reindexed,
            &changed_names.removed_files,
            ruby_bootstrap,
        )?;
        for file in &ruby.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        // And what a bare CFML call in a component reads of the components
        // its `extends` chain reaches (W4-CF-01).
        let cfml = crate::cfml_heads::cfml_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.cfml,
            &reindexed,
            &changed_names.removed_files,
            cfml_bootstrap,
        )?;
        for file in &cfml.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        // And what a bare Solidity call reads of the `is` clauses of the
        // contracts its chain reaches (W4-SOL-01).
        let solidity = crate::solidity_heads::solidity_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.solidity,
            &reindexed,
            &changed_names.removed_files,
            solidity_bootstrap,
        )?;
        for file in &solidity.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        for affected in &solidity.sites {
            if !dependent_fallbacks.contains(&affected.file_path) {
                merge_dependent_site(
                    &mut dependent_sites,
                    &mut dependent_fallbacks,
                    affected.clone(),
                );
            }
        }
        // And what a section or snippet reference in a Shopify theme's file
        // reads of the theme's markers (W4-LIQ-01).
        for file in shopify.liquid_files(store)? {
            if !reindexed.contains(&file) {
                dependent_sites.remove(&file);
                dependent_fallbacks.insert(file);
            }
        }
        // And what a Swift type reference reads of the type declarations'
        // heads: extension or not, and the supertypes they name (W4-SW-01).
        let swift = crate::swift_heads::swift_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.swift,
            &reindexed,
            &changed_names.removed_files,
            swift_bootstrap,
        )?;
        for file in &swift.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        changed_names.note_all(swift.names.iter().cloned());
        // And what a message to `self` or `super`, an untyped receiver and a
        // typed local read of the Objective-C classes' heads and properties'
        // declared types (W4-SW-04).
        let objc = crate::objc_heads::objc_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.objc,
            &reindexed,
            &changed_names.removed_files,
            objc_bootstrap,
        )?;
        for file in &objc.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        changed_names.note_all(objc.names.iter().cloned());
        // And what a Go call reads of the type declarations its receiver's
        // type and fields reach: embeddings and field types (W4-GO-01).
        let go = crate::go_heads::go_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.go,
            &reindexed,
            &changed_names.removed_files,
            stored_refs_marker.is_some(),
            go_bootstrap,
        )?;
        for file in &go.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        // And the calls waiting for a method a type came to declare or no
        // longer declares, at their sites (upstream #2489, #2706).
        for affected in &go.sites {
            merge_dependent_site(
                &mut dependent_sites,
                &mut dependent_fallbacks,
                affected.clone(),
            );
        }
        changed_names.note_all(go.names.iter().cloned());
        // And what a PHP call through `$this`, `self`, `static` or `parent`,
        // or through a receiver named after a class, reads of the ancestry's
        // heads: `extends` and trait `use`s (W4-PHP-01).
        let php = crate::php_heads::php_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.php,
            &reindexed,
            &changed_names.removed_files,
            php_bootstrap,
        )?;
        for file in &php.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        for affected in &php.sites {
            merge_dependent_site(
                &mut dependent_sites,
                &mut dependent_fallbacks,
                affected.clone(),
            );
        }
        let moved_names: Vec<String> = php.moved_names.iter().cloned().collect();
        for affected in store.reference_sites_of_edges_to_named_targets(&moved_names)? {
            if !reindexed.contains(&affected.file_path) {
                merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, affected);
            }
        }
        changed_names.note_all(php.names.iter().cloned());
        // The names the Python import statements that came or went bind or
        // re-export, read over the store holding the new files: the
        // importers' names they move (touched below), and the classes a
        // call through a module instance reads through them (the class-head
        // lane).
        let mut python_reexported = BTreeSet::new();
        if !changed_names.python_imports.is_empty() {
            let context = codegraph_resolve::StoreResolutionContext::new(
                store,
                project_root.to_string_lossy(),
            )
            .with_max_file_size(scope.options.max_file_size);
            for (file, statement) in &changed_names.python_imports {
                let names = codegraph_resolve::import_resolver::python_reexported_names(
                    file, statement, &context,
                );
                let bound = codegraph_resolve::import_resolver::python_named_reexports(statement);
                changed_names
                    .python_package_submodules
                    .extend(python_package_submodules(file, &bound));
                python_reexported.extend(names);
            }
        }
        // What a call through a class name reads of the heads its walk climbs
        // (upstream #2180, W5-07): the edges to the methods the walk through a
        // changed head can reach re-resolve at their sites, in either file, and
        // the calls parked through a receiver below it are retried. The
        // dependents' moved `extends` edges are compared below, once every
        // lane has sent its files whole.
        let mut class_heads = crate::class_heads::class_head_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.class_heads,
            &reindexed,
            &changed_names.removed_files,
            class_heads_bootstrap,
            stored_refs_marker.is_some(),
            &python_reexported,
            &resolver,
            &|path: &str| {
                class_head_dependent_refs(
                    project_root,
                    store,
                    scope,
                    &resolver,
                    stored_refs_marker.is_some(),
                    path,
                )
            },
        )?;
        merge_class_head_sites(
            store,
            &class_heads.files,
            &class_heads.sites,
            &class_heads.names,
            &reindexed,
            &mut dependent_sites,
            &mut dependent_fallbacks,
        )?;
        // What a bare Dart call reads of the class heads of a changed file's
        // types, and a core method name of an extension's `on` type
        // (W4-DART-01).
        let dart = crate::dart_heads::dart_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.dart,
            &reindexed,
            &changed_names.removed_files,
            dart_bootstrap,
        )?;
        for file in &dart.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        for affected in &dart.sites {
            merge_dependent_site(
                &mut dependent_sites,
                &mut dependent_fallbacks,
                affected.clone(),
            );
        }
        changed_names.note_all(dart.names.iter().cloned());
        // What a Dart member read or a call on a typed receiver in an
        // unchanged file read of a changed file's heads, and the members it
        // waited for (W4-DART-03). Both ride on the Dart heads marker.
        for affected in crate::dart_heads::typed_receiver_sites(
            store,
            &changed_names.dart,
            &reindexed,
            &changed_names.removed_files,
        )? {
            if !dependent_fallbacks.contains(&affected.file_path) {
                merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, affected);
            }
        }
        for affected in crate::dart_heads::new_member_sites(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.dart,
            &reindexed,
            &changed_names.removed_files,
        )? {
            if !dependent_fallbacks.contains(&affected.file_path) {
                merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, affected);
            }
        }
        // What a Dart name or import in an unchanged file read of a changed
        // file's directives: its library's parts, its exports, its imports
        // (W4-DART-02).
        let dart_libraries = crate::dart_libraries::dart_library_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.dart_libraries,
            &changed_names.dart,
            &changed_names.added_files,
            &reindexed,
            &changed_names.removed_files,
            &pubspecs,
            dart_library_bootstrap,
        )?;
        for file in &dart_libraries.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        for affected in &dart_libraries.sites {
            if !dependent_fallbacks.contains(&affected.file_path) {
                merge_dependent_site(
                    &mut dependent_sites,
                    &mut dependent_fallbacks,
                    affected.clone(),
                );
            }
        }
        dart_private_sites(
            project_root,
            store,
            scope,
            &resolver,
            &dart_libraries.private_sites,
            stored_refs_marker.is_some(),
            &mut dependent_sites,
            &mut dependent_fallbacks,
        )?;
        changed_names.note_all(dart_libraries.names.iter().cloned());
        // What a later link of a Dart call chain in an unchanged file read of
        // a changed file's declarations, or of a library's visibility: by the
        // names its file writes, or through a declaration naming one
        // (W4-DART-03b). A bootstrap of the Dart or member rows re-resolves
        // every Dart file already.
        let dart_chains = if dart_bootstrap || member_bootstrap {
            Vec::new()
        } else {
            crate::dart_chains::chain_refresh(
                store,
                project_root,
                scope.options.max_file_size,
                &changed_names.members,
                &dart_libraries.names,
                &changed_names.dart,
                &reindexed,
                &changed_names.removed_files,
            )?
        };
        for affected in dart_chains {
            if !dependent_fallbacks.contains(&affected.file_path) {
                merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, affected);
            }
        }
        // What a Dart call through an import prefix in an unchanged file
        // waits for: a top-level declaration of its member's name the prefix
        // brings in (W4-DART-03d). A bootstrap of the Dart, member or library
        // rows re-resolves every Dart file already.
        if !(dart_bootstrap || member_bootstrap || dart_library_bootstrap) {
            for affected in crate::dart_libraries::prefixed_call_sites(
                store,
                &changed_names.dart_libraries,
                &changed_names.candidates,
                &reindexed,
                &changed_names.removed_files,
            )? {
                if !dependent_fallbacks.contains(&affected.file_path) {
                    merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, affected);
                }
            }
        }
        // What a Lua call in an unchanged file read of a changed one: which
        // names it declares `local`, what its module hands out (W4-LUA-01).
        let lua = crate::lua_modules::lua_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.lua,
            &changed_names.any,
            &reindexed,
            &changed_names.removed_files,
            lua_bootstrap,
        )?;
        for file in &lua.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        changed_names.note_all(lua.names.iter().cloned());
        // A change of the custom Lua module roots alone moves where a Lua
        // import resolves, and what an alias through one names (W9-02):
        // every Lua import goes back by its site, and every Lua file whose
        // aliases `require` a module goes back whole. Nothing is extracted
        // again: the roots decide no extraction.
        if loaders_change == crate::lua_modules::LoadersChange::Roots {
            for found in store.lua_import_sites()? {
                if !reindexed.contains(&found.file_path) {
                    merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, found);
                }
            }
            let skip =
                |path: &str| reindexed.contains(path) || changed_names.removed_files.contains(path);
            for file in crate::lua_modules::alias_readers(store, &skip)? {
                dependent_sites.remove(&file);
                dependent_fallbacks.insert(file);
            }
        }
        // A CamelCase path receiver is an outside type unless the project
        // declares a type, trait or alias of its name (upstream #2177): the
        // unchanged Rust files writing a name that came or went as a
        // receiver re-resolve the references written through it.
        let receiver_dependents = crate::rust_receivers::receiver_dependents(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.rust_receiver_types,
            &reindexed,
            &changed_names.removed_files,
        )?;
        if r_bootstrap {
            for file in
                crate::r_bindings::every_r_file(store, &reindexed, &changed_names.removed_files)?
            {
                dependent_sites.remove(&file);
                dependent_fallbacks.insert(file);
            }
        }
        if play_bootstrap {
            for file in crate::play_routes::every_routes_file(
                store,
                &reindexed,
                &changed_names.removed_files,
            )? {
                dependent_sites.remove(&file);
                dependent_fallbacks.insert(file);
            }
        }
        if laravel_bootstrap {
            for file in crate::laravel_routes::every_route_file(
                store,
                &reindexed,
                &changed_names.removed_files,
            )? {
                dependent_sites.remove(&file);
                dependent_fallbacks.insert(file);
            }
        }
        if drupal_bootstrap {
            for file in crate::drupal_refs::every_reference_file(
                store,
                &reindexed,
                &changed_names.removed_files,
            )? {
                dependent_sites.remove(&file);
                dependent_fallbacks.insert(file);
            }
        }
        if rails_bootstrap {
            for file in crate::rails_routes::every_route_file(
                store,
                &reindexed,
                &changed_names.removed_files,
            )? {
                dependent_sites.remove(&file);
                dependent_fallbacks.insert(file);
            }
        }
        if vapor_bootstrap {
            for file in crate::vapor_routes::every_route_file(
                store,
                &reindexed,
                &changed_names.removed_files,
            )? {
                dependent_sites.remove(&file);
                dependent_fallbacks.insert(file);
            }
        }
        if case_bootstrap {
            for file in crate::case_folded::every_case_insensitive_file(
                store,
                &reindexed,
                &changed_names.removed_files,
            )? {
                dependent_sites.remove(&file);
                dependent_fallbacks.insert(file);
            }
        }
        if rust_bootstrap {
            for file in crate::rust_receivers::every_rust_file(
                store,
                &reindexed,
                &changed_names.removed_files,
            )? {
                dependent_sites.remove(&file);
                dependent_fallbacks.insert(file);
            }
        }
        if rust_crate_roots_bootstrap {
            for file in crate::rust_receivers::every_rust_file(
                store,
                &reindexed,
                &changed_names.removed_files,
            )? {
                dependent_sites.remove(&file);
                dependent_fallbacks.insert(file);
            }
        }
        // What a changed Python import statement re-exports moves for its
        // module's importers without any node of those names changing.
        changed_names.note_any(python_reexported.iter().cloned());
        // What a Rust name reaches through other files' `use`s, `mod`s and
        // inline modules moved: the names whose reach moved are touched, a
        // rename's with its item's, and the module-path references parked on
        // them re-resolve at their sites (upstream #3014).
        let rust_modules = crate::rust_modules::rust_module_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.rust_modules,
            &changed_names.any,
            &reindexed,
            &changed_names.added_files,
            &changed_names.removed_files,
            rust_modules_bootstrap,
        )?;
        for file in &rust_modules.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        for affected in &rust_modules.sites {
            merge_dependent_site(
                &mut dependent_sites,
                &mut dependent_fallbacks,
                affected.clone(),
            );
        }
        changed_names.note_any(rust_modules.names.iter().cloned());
        let name_list: Vec<String> = changed_names.any.iter().cloned().collect();
        for affected in store.reference_sites_of_edges_to_named_targets(&name_list)? {
            if !reindexed.contains(&affected.file_path) {
                merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, affected);
            }
        }
        // A PHP, Pascal or CFML reference reaches a target by its name in any
        // case (upstream #2141's pre-filter, then the case-insensitive match),
        // so a touched name moves the edges to its namesakes in other cases
        // too, in either file (W4-PHP-03).
        for affected in store.reference_sites_of_edges_to_folded_targets(
            &codegraph_resolve::CASE_INSENSITIVE_LANGUAGES,
            &name_list,
        )? {
            if !reindexed.contains(&affected.file_path) {
                merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, affected);
            }
        }
        let candidate_list: Vec<String> = changed_names.candidates.iter().cloned().collect();
        for affected in
            store.reference_sites_of_same_file_edges_to_named_targets(&candidate_list)?
        {
            if !reindexed.contains(&affected.file_path) {
                merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, affected);
            }
        }
        // #2392 — an import names a file, a folder or a namespace, which the
        // name lookup never matches: the parked imports an added file or a
        // changed file's namespace can satisfy send their files down the
        // whole-file lane, so they resolve as a fresh index resolves them.
        let (path_keys, module_names) = changed_names.import_retry_keys();
        for parked in
            store.retryable_failed_imports(&path_keys, &module_names, IMPORT_RETRY_CEILING)?
        {
            if !reindexed.contains(&parked.file_path) {
                dependent_fallbacks.insert(parked.file_path);
            }
        }
        // A package `__init__.py` that binds a name or stops moves `from pkg
        // import name` between the name and the submodule of that name.
        for submodule in &changed_names.python_package_submodules {
            for affected in store.reference_sites_dependent_on_file(submodule)? {
                if !reindexed.contains(&affected.file_path) {
                    merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, affected);
                }
            }
        }
        // #2528 — a failed scoped-package or folder import no added file's
        // key finds, resolved again where it is written.
        let added_targets: BTreeSet<&str> = changed_names
            .added_files
            .iter()
            .chain(&changed_names.file_nodes_changed)
            .map(String::as_str)
            .collect();
        if !added_targets.is_empty() {
            let context = codegraph_resolve::StoreResolutionContext::new(
                store,
                project_root.to_string_lossy(),
            )
            .with_max_file_size(scope.options.max_file_size)
            .with_lua_loaders(Arc::clone(&scope.options.lua_loaders));
            let aliased = crate::js_module_retry::python_aliased_submodule_files(
                store,
                &context,
                &added_targets,
                &path_keys,
            )?;
            let roots = crate::js_module_retry::python_root_module_files(store, &added_targets)?;
            for file in
                crate::js_module_retry::js_module_retry_files(store, &context, &added_targets)?
                    .into_iter()
                    .chain(aliased)
                    .chain(roots)
            {
                if !reindexed.contains(&file) {
                    dependent_fallbacks.insert(file);
                }
            }
        }
        // W7-27 — the resolved counterpart: such a file can come ahead of a
        // resolved import's answer, which no edge into a changed file and no
        // touched name reaches. Each resolved import those keys can name, in
        // a file this sync did not re-extract, is resolved again over the
        // store the sync has written; when its answer is not the target its
        // edge holds, its file goes whole, since the statement's bindings
        // and the calls through them follow that answer.
        if !path_keys.is_empty() {
            let context = codegraph_resolve::StoreResolutionContext::new(
                store,
                project_root.to_string_lossy(),
            )
            .with_max_file_size(scope.options.max_file_size)
            .with_lua_loaders(Arc::clone(&scope.options.lua_loaders));
            for resolved in store.resolved_imports_naming(&path_keys)? {
                if reindexed.contains(&resolved.file_path)
                    || dependent_fallbacks.contains(&resolved.file_path)
                {
                    continue;
                }
                let view = codegraph_resolve::RefView {
                    row_id: resolved.id,
                    from_node_id: resolved.from_node_id.clone(),
                    reference_name: resolved.reference_name.clone(),
                    reference_kind: resolved.reference_kind,
                    line: resolved.line,
                    column: resolved.col,
                    file_path: resolved.file_path.clone(),
                    language: resolved.language,
                    is_function_ref: resolved.is_function_ref,
                    reference_subkind: resolved.reference_subkind,
                };
                let now: Vec<String> =
                    codegraph_resolve::import_resolver::resolve_via_import(&view, &context)
                        .map(|answer| answer.target_node_id)
                        .into_iter()
                        .collect();
                let held = store.edge_targets_at_site(
                    &resolved.from_node_id,
                    resolved.line,
                    resolved.col,
                    resolved.reference_kind,
                )?;
                if now != held {
                    dependent_sites.remove(&resolved.file_path);
                    dependent_fallbacks.insert(resolved.file_path);
                }
            }
        }
        // W7-27 — and a C or C++ translation unit's include walk takes the
        // first indexed candidate of each include and reads it, so a file
        // that comes or goes beside an include, or a header that gains or
        // loses its nodes across `max_file_size` (its includes and defines
        // with them), can change whether a call in a file reaching it is a
        // macro expansion, which no name touches: the files whose include
        // spells such a file's name or stem, with every file whose include
        // spells one of those in turn, go whole (none when the index holds
        // no function-like macro).
        let came_or_went: Vec<String> = changed_names
            .added_files
            .iter()
            .chain(&changed_names.removed_files)
            .chain(&changed_names.file_nodes_changed)
            .cloned()
            .collect();
        if !came_or_went.is_empty() {
            for file in resolver.include_walk_dependents(store, &came_or_went) {
                if !reindexed.contains(&file) {
                    dependent_sites.remove(&file);
                    dependent_fallbacks.insert(file);
                }
            }
        }
        // W5-06 — a control input that moved re-resolves every file of its
        // kind whole.
        for file in crate::control_inputs::files_of(store, &control.changed)? {
            if !reindexed.contains(&file) {
                dependent_sites.remove(&file);
                dependent_fallbacks.insert(file);
            }
        }
        // #2450 — and so do the importers of an edited module whose statement
        // holds a binding the import did not resolve (read in `sync_one`).
        for importer in std::mem::take(&mut changed_names.binding_importers) {
            if !reindexed.contains(&importer) {
                dependent_fallbacks.insert(importer);
            }
        }
        // A package `__init__.py` re-resolved for a file it imports from, or
        // holding a parked import of a touched name (the end of a re-export
        // chain came to define it), can come to bind a name it re-exports by
        // name, or stop (what it binds is what that file holds; a star import
        // binds nothing before a submodule): the edges into the submodules of
        // those names re-resolve where they are written.
        let parked_packages: Vec<String> = store
            .unresolved_refs_by_names(&name_list)?
            .into_iter()
            .filter(|parked| parked.reference_kind == codegraph_core::types::EdgeKind::Imports)
            .map(|parked| parked.file_path)
            .collect();
        let packages: BTreeSet<String> = dependent_sites
            .keys()
            .chain(&dependent_fallbacks)
            .chain(&parked_packages)
            .filter(|file| {
                file.rsplit('/').next() == Some("__init__.py") && !reindexed.contains(*file)
            })
            .cloned()
            .collect();
        for init in &packages {
            let names: BTreeSet<String> =
                python_import_statements(&store.nodes_by_file_path(init)?)
                    .iter()
                    .flat_map(|statement| {
                        codegraph_resolve::import_resolver::python_named_reexports(statement)
                    })
                    .collect();
            for submodule in python_package_submodules(init, &names) {
                for affected in store.reference_sites_dependent_on_file(&submodule)? {
                    if !reindexed.contains(&affected.file_path) {
                        merge_dependent_site(
                            &mut dependent_sites,
                            &mut dependent_fallbacks,
                            affected,
                        );
                    }
                }
            }
        }
        #[cfg(test)]
        if tests::FAIL_BEFORE_FRAMEWORK_REFS.with(std::cell::Cell::get) {
            bail!("injected sync failure before the changed files' framework references");
        }
        timings.files += lap.take();
        // Re-run framework per-file extract for reindexed files whose framework
        // nodes/refs were dropped on re-extraction (upstream tree-sitter.ts:4796-4819).
        if resolver.has_framework_resolvers() {
            let reindexed_files: Vec<String> = reindexed.iter().cloned().collect();
            let framework_files = resolver.extract_and_persist_frameworks_with(
                store,
                &reindexed_files,
                &scope.framework,
                &scope.options.extensions,
            )?;
            changed_names.note_framework_node_files(&framework_files);
        }
        // Cross-file framework finalization on every sync, before anything is
        // resolved, as a full index runs it (upstream's sync runs
        // runPostExtract before its resolution too): a route a constant names
        // is renamed before a navigation call resolves against it. The
        // updates are compared with the stored nodes before they are written,
        // for the restore check.
        let post_extract = resolver.post_extract_updates(store);
        changed_names.note_post_extract_updates(store, &post_extract)?;
        if !post_extract.is_empty() {
            store.upsert_nodes(&post_extract)?;
        }
        // Then the nodes no single file's extraction makes, the routes of
        // the tables another file hands React Router (W7-09d): what the
        // passes want now, compared with the store, the first change
        // withdrawing the markers. The edges into a node that goes are
        // re-read as an unchanged dependent's sites, and a node that comes
        // has its references resolved below.
        let cross_file = resolver.plan_cross_file_nodes(store)?;
        if cross_file.changes_store() {
            changed_names.begin_mutation(store)?;
            changed_names.abandon_restore_check();
        }
        let cross_file_applied = resolver.apply_cross_file_plan(store, &cross_file, false)?;
        for affected in cross_file_applied.incoming {
            if !reindexed.contains(&affected.file_path) {
                merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, affected);
            }
        }
        timings.frameworks += lap.take();
        // The Play actions whose candidates the changes moved (W7-19c), read
        // once the framework nodes are back: the unresolved ones retry by
        // their whole names, which no tail ceiling bounds, and the resolved
        // ones by site, an edge's target being only the action's method.
        if changed_names.play.track && frameworks.iter().any(|name| name == "play") {
            let moved: Vec<String> = changed_names.play.moved_names(store)?.into_iter().collect();
            if !moved.is_empty() {
                for found in store.resolved_reference_sites_named(&moved)? {
                    if !reindexed.contains(&found.file_path) {
                        merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, found);
                    }
                }
                changed_names.note_any(moved);
            }
        }
        // The Laravel controllers and the Drupal handlers and hooks whose
        // candidates the changes moved (W7-19d), read the same way: the
        // unresolved ones by their whole names, the resolved ones by site.
        if changed_names.laravel.track && frameworks.iter().any(|name| name == "laravel") {
            let moved = changed_names.laravel.moved(store)?;
            let retries = crate::laravel_routes::retries(store, &moved)?;
            for found in retries.sites {
                if !reindexed.contains(&found.file_path) {
                    merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, found);
                }
            }
            changed_names.note_any(retries.names);
        }
        if changed_names.drupal.track && frameworks.iter().any(|name| name == "drupal") {
            let moved = changed_names.drupal.moved(store)?;
            let retries =
                crate::drupal_refs::retries(store, &moved, changed_names.candidates.iter())?;
            for found in retries.sites {
                if !reindexed.contains(&found.file_path) {
                    merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, found);
                }
            }
            changed_names.note_any(retries.names);
        }
        // The Rails route targets whose controllers the changes moved
        // (W7-19e), read the same way.
        if changed_names.rails.track && frameworks.iter().any(|name| name == "rails") {
            let moved = changed_names.rails.moved(store)?;
            let retries = crate::rails_routes::retries(store, &moved)?;
            for found in retries.sites {
                if !reindexed.contains(&found.file_path) {
                    merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, found);
                }
            }
            changed_names.note_any(retries.names);
        }
        // The Vapor route handlers whose method a changed file declares on
        // either side (W7-19g), read the same way.
        if changed_names.vapor.track && frameworks.iter().any(|name| name == "vapor") {
            let touched = changed_names.vapor.touched(store)?;
            let retries = crate::vapor_routes::retries(store, &touched)?;
            for found in retries.sites {
                if !reindexed.contains(&found.file_path) {
                    merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, found);
                }
            }
            changed_names.note_any(retries.names);
        }
        // The bridge references the changes moved (W7-21), read once the
        // framework nodes are back: the importers of a changed exported
        // `requireNativeModule` binding re-resolve whole, the unresolved
        // references retry by their whole names and the resolved ones by
        // site, a bridge's weak answer among them when a node of its
        // reference's name, of any language, came, went or changed. A
        // bootstrap rebuilds the rows and re-resolves every
        // JavaScript-family, Swift and Objective-C file of a bridged project.
        let detected =
            |names: &[&str]| frameworks.iter().any(|name| names.contains(&name.as_str()));
        let rn_bridges = crate::rn_bridges::bridge_refresh(
            store,
            project_root,
            scope.options.max_file_size,
            &changed_names.rn_bridges,
            &reindexed,
            &changed_names.removed_files,
            rn_bootstrap,
            detected(&crate::rn_bridges::BRIDGES),
            changed_names.rn_bridges.track && detected(&crate::rn_bridges::READERS),
        )?;
        for file in &rn_bridges.files {
            dependent_sites.remove(file);
            dependent_fallbacks.insert(file.clone());
        }
        for found in &rn_bridges.sites {
            if !dependent_fallbacks.contains(&found.file_path) {
                merge_dependent_site(
                    &mut dependent_sites,
                    &mut dependent_fallbacks,
                    found.clone(),
                );
            }
        }
        changed_names.note_any(rn_bridges.names.iter().cloned());
        // The Rust module rule's targets, the crate roots the changes added
        // or removed or whose file node came or went (W7-19h): a target is a
        // file node named for its file, so no name the changes touched
        // reaches the references naming its module or crate. They are read
        // the same way.
        if rust_crate_roots_track && frameworks.iter().any(|name| name == "rust") {
            let names: Vec<String> = {
                let context = codegraph_resolve::StoreResolutionContext::new(
                    store,
                    project_root.to_string_lossy(),
                )
                .with_max_file_size(scope.options.max_file_size);
                let crates = codegraph_resolve::ResolutionContext::cargo_workspace_crates(&context);
                let resized = changed_names
                    .file_nodes_changed
                    .iter()
                    .filter(|path| crate::rust_crate_roots::may_be_module_target(path));
                crate::rust_crate_roots::names_reaching(
                    changed_names
                        .added_files
                        .iter()
                        .chain(&changed_names.removed_files)
                        .chain(resized),
                    &crates,
                )
                .into_iter()
                .collect()
            };
            if !names.is_empty() {
                for found in store.resolved_reference_sites_named(&names)? {
                    if !reindexed.contains(&found.file_path) {
                        merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, found);
                    }
                }
                changed_names.note_any(names);
            }
        }
        // W7-23 — the navigation calls a changed route may answer, and the
        // route and value references a changed module can move, read once
        // the framework nodes are back: a call naming a route by path
        // (#2425), a route's lazily loaded module (#2422), through the
        // barrels that forward it (#2560), and a same-file lazy value a
        // route or a tag renders (#2452). None of them names a symbol the
        // changed file declares or holds an edge into a barrel. They go
        // back by site, with no ceiling. A sync that re-resolves every
        // JavaScript-family file whole already covers them.
        let js_whole = frameworks_changed
            || surface_bootstrap
            || control
                .changed
                .contains(&crate::control_inputs::ControlKind::Js);
        if !js_whole {
            // W7-23b — the navigation calls a route that appeared, went or
            // moved may answer (N1, #2425), and those whose destination a
            // rewritten file may move (N2), before the route-module lanes.
            let rewritten: BTreeSet<String> = reindexed
                .iter()
                .chain(&changed_names.removed_files)
                .cloned()
                .collect();
            let navigation = crate::navigation::navigation_sites(
                store,
                &resolver,
                &crate::navigation::NavigationChanges {
                    routes_before: changed_names.routes_before.as_deref(),
                    rewritten: &rewritten,
                    dependents: &extraction_dependents,
                },
                &reindexed,
            )?;
            for found in navigation {
                if !dependent_fallbacks.contains(&found.file_path) {
                    merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, found);
                }
            }
            let mut modules: BTreeSet<String> = BTreeSet::new();
            for file in reindexed.iter().chain(&changed_names.file_nodes_changed) {
                let language = store.file_by_path(file)?.map(|record| record.language);
                if crate::route_modules::may_be_a_module(file, language) {
                    modules.insert(file.clone());
                }
            }
            for file in &changed_names.removed_files {
                if crate::route_modules::may_be_a_module(file, None) {
                    modules.insert(file.clone());
                }
            }
            let file_set_changed =
                !changed_names.added_files.is_empty() || !changed_names.removed_files.is_empty();
            let sites = crate::route_modules::route_module_sites(
                store,
                &resolver,
                &modules,
                || {
                    surfaces.forwarding_closure(
                        store,
                        project_root,
                        scope.options.max_file_size,
                        &changed_names.js_surfaces,
                        &modules,
                        file_set_changed,
                    )
                },
                &reindexed,
            )?;
            for found in sites {
                if !dependent_fallbacks.contains(&found.file_path) {
                    merge_dependent_site(&mut dependent_sites, &mut dependent_fallbacks, found);
                }
            }
            // W7-31 — the two-hop half of lane B: a module the surface lane
            // re-resolves whole may import a value's class through the
            // barrel that moved, so the references written through a
            // binding into it go back too. Its nodes stay, and so do the
            // bindings into it.
            for file in &surfaces.files {
                changed_names.note_bindings(store, file)?;
            }
        }
        // W7-31 — lane B: a reference written through an import binding
        // (`logger.info()` after `import { logger } from './logging'`) reads
        // the bound module's text: the value's initializer or annotation and
        // its file's import of that class (#1292, #2644), or an object
        // literal's binding (#1932). No edge into the module and no touched
        // name reaches it, so when the module is re-extracted or removed,
        // or the surface lane re-resolves it whole, the references through
        // each binding into it go back by site with the binding.
        let mut bindings: BTreeMap<String, BTreeSet<ReferenceSite>> = BTreeMap::new();
        for importers in changed_names.bindings.values() {
            for (importer, sites) in importers {
                bindings
                    .entry(importer.clone())
                    .or_default()
                    .extend(sites.iter().cloned());
            }
        }
        binding_lane_sites(
            project_root,
            store,
            scope,
            &resolver,
            &bindings,
            &reindexed,
            stored_refs_marker.is_some(),
            &mut dependent_sites,
            &mut dependent_fallbacks,
        )?;
        // So does a TS/JS type's `extends` edge that moves in a dependent the
        // sync re-resolves whole, though no head changed: the importers of a
        // barrel that moved, of a file that now answers a parked import
        // (#2392) or comes ahead of a resolved one's answer (W7-27), of an
        // edited module's unresolved binding (#2450). Every lane above has
        // sent its files whole by now, and none of the dependents' edges has
        // gone yet; the files the moved types' sites send whole are compared
        // in turn, until none joins.
        loop {
            let dependent_refs = |path: &str| {
                class_head_dependent_refs(
                    project_root,
                    store,
                    scope,
                    &resolver,
                    stored_refs_marker.is_some(),
                    path,
                )
            };
            let Some(spread) = class_heads.compare_dependents(
                store,
                &changed_names.class_heads,
                &dependent_fallbacks,
                &dependent_sites,
                &reindexed,
                &changed_names.removed_files,
                &resolver,
                &dependent_refs,
                stored_refs_marker.is_some(),
            )?
            else {
                break;
            };
            merge_class_head_sites(
                store,
                &BTreeSet::new(),
                &spread.sites,
                &spread.names,
                &reindexed,
                &mut dependent_sites,
                &mut dependent_fallbacks,
            )?;
        }
        // The files sent whole for their TS/JS typed calls alone, their
        // supertype edges compared at their sites in the loop above (B-TS3).
        for file in std::mem::take(&mut ts_typed_whole) {
            if !reindexed.contains(&file) && !dependent_fallbacks.contains(&file) {
                dependent_sites.remove(&file);
                class_heads.note_compared(&file);
                dependent_fallbacks.insert(file);
            }
        }
        // No other lane sends a file whole past this point: a lane that sends
        // one goes above, where its supertype edges are compared. The refresh
        // below still re-resolves whole a site dependent whose site matches
        // no stored reference (`needs_fallback`); its `extends` target moves
        // only with an import answer that moved, whose lane sent the file
        // whole above, or with a name the changed files' rows and the moved
        // types already retry.
        let dependent_fallbacks = dependent_fallbacks;
        debug_assert!(
            class_heads.compared_every(&dependent_fallbacks),
            "a file went whole after the class-head lane compared the dependents"
        );
        let (mut scope_sites, fallback_files) = refresh_dependent_refs(
            project_root,
            store,
            scope,
            &resolver,
            &dependent_sites,
            &dependent_fallbacks,
            &receiver_dependents,
            &reindexed,
            stored_refs_marker.is_some(),
            &cross_file,
        )?;
        scope_sites.extend(cross_file_applied.inserted_sites);
        // The C# references parked on a member that came, went or changed
        // are retried where they wait, each alone: they are parked, so
        // nothing of their sites is replaced first.
        scope_sites.extend(csharp.sites.iter().cloned());
        let mut scope_files = reindexed.clone();
        scope_files.extend(fallback_files);
        #[cfg(test)]
        if tests::FAIL_BEFORE_RESOLUTION.with(std::cell::Cell::get) {
            bail!("injected sync failure before resolution");
        }
        // The class-head rows were current when the sync began (no
        // bootstrap): a class head of a file it did not change is read from
        // its row, not its file (W5-08).
        if !class_heads_bootstrap {
            resolver.trust_recorded_class_heads(
                reindexed
                    .iter()
                    .chain(&changed_names.removed_files)
                    .cloned()
                    .collect(),
            );
        }
        // And the namespace rows: the C/C++ namespace tables are built from
        // them, the changed files' new ones included, not read again from
        // every file's text.
        if let Some(tables) = namespaces.tables.take() {
            resolver.trust_recorded_namespace_tables(tables);
        }
        // So were the bridge-facts rows: a file the sync did not change is
        // read from its row (W7-21).
        if !rn_bootstrap {
            resolver.trust_recorded_bridge_rows(
                reindexed
                    .iter()
                    .chain(&changed_names.removed_files)
                    .cloned()
                    .collect(),
            );
        }
        // A qualified reference (`util::double/1`) is retried by its whole
        // name too, however many share its tail (W5-05).
        let mut retry_names = changed_names.any.clone();
        retry_names.extend(changed_names.qualified.iter().cloned());
        // A sync whose touched names are all names of framework nodes a
        // re-extraction left out and the passes put back as they were has
        // nothing to wake: the store's nodes are what they were, so every
        // reference parked under one of those names sees the candidates it
        // saw. It skips the one pass over the parked references a retry by
        // name reads (W7-19a0).
        if changed_names.only_restored_nodes_touched(store)? {
            retry_names.clear();
        }
        #[cfg(test)]
        tests::note_retry_names(&retry_names);
        resolver.resolve_incremental_and_persist(
            store,
            &scope_files,
            &scope_sites,
            &retry_names,
        )?;
        // Last: the surface and namespace rows, then the markers the first
        // mutation withdrew.
        surfaces.write_rows(store)?;
        changed_names.binding_rows.write_rows(store)?;
        namespaces.write_rows(store)?;
        cpp_members.write_rows(store)?;
        java.write_rows(store)?;
        kotlin.write_rows(store)?;
        scala.write_rows(store)?;
        csharp.write_rows(store)?;
        members.write_rows(store)?;
        ruby.write_rows(store)?;
        cfml.write_rows(store)?;
        solidity.write_rows(store)?;
        shopify.write_row(store, project_root)?;
        swift.write_rows(store)?;
        objc.write_rows(store)?;
        go.write_rows(store)?;
        rust_modules.write_rows(store)?;
        php.write_rows(store)?;
        class_heads.write_rows(store)?;
        terraform.write_rows(store)?;
        rn_bridges.write_rows(store)?;
        control.write_rows(store)?;
        crate::control_inputs::write_frameworks(store, &frameworks)?;
        dart.write_rows(store)?;
        dart_libraries.write_rows(store)?;
        lua.write_rows(store)?;
        crate::lua_modules::write_loaders(store, &scope.options.lua_loaders)?;
        crate::module_surfaces::finish_bootstrap(store)?;
        crate::cpp_dependents::write_marker(store)?;
        crate::java_heads::write_marker(store)?;
        crate::kotlin_surfaces::write_marker(store)?;
        crate::scala_surfaces::write_marker(store)?;
        crate::csharp_surfaces::write_marker(store)?;
        crate::member_surfaces::write_marker(store)?;
        crate::ruby_heads::write_marker(store)?;
        crate::cfml_heads::write_marker(store)?;
        crate::solidity_heads::write_marker(store)?;
        crate::shopify_themes::write_marker(store)?;
        crate::swift_heads::write_marker(store)?;
        crate::objc_heads::write_marker(store)?;
        crate::go_heads::write_marker(store)?;
        crate::rust_receivers::write_marker(store)?;
        crate::rust_modules::write_marker(store)?;
        crate::php_heads::write_marker(store)?;
        crate::class_heads::write_marker(store)?;
        crate::terraform_wiring::write_marker(store)?;
        crate::control_inputs::write_marker(store)?;
        crate::case_folded::write_marker(store)?;
        crate::lua_modules::write_marker(store)?;
        crate::r_bindings::write_marker(store)?;
        crate::play_routes::write_marker(store)?;
        crate::laravel_routes::write_marker(store)?;
        crate::drupal_refs::write_marker(store)?;
        crate::rails_routes::write_marker(store)?;
        crate::vapor_routes::write_marker(store)?;
        crate::rn_bridges::write_marker(store)?;
        crate::rust_crate_roots::write_marker(store)?;
        crate::dart_heads::write_marker(store)?;
        crate::dart_libraries::write_marker(store)?;
        crate::resolved_refs::restore_marker(
            store,
            &scope.options,
            &scope.framework,
            stored_refs_marker.as_deref(),
        )?;
    } else {
        // Nothing moved, yet a folder a workspace glob's walk lists may have
        // come or gone and named no member: the row that lists it is
        // written as a fresh index writes it, and no file re-resolves.
        control.write_trigger_rows(store)?;
    }
    // A sync with nothing to resolve spent its time on the files alone.
    let rest = lap.take();
    if block {
        timings.resolve += rest;
    } else {
        timings.files += rest;
    }

    // Orphan sweep (#1187, upstream index.ts:645-682): a full-index resolution
    // pass killed mid-run leaves the refs it never reached parked in
    // unresolved_refs and sets the incomplete-resolution marker. The scoped
    // incremental pass above only revisits changed files' refs, so those orphaned
    // call edges stay missing until a full re-index. When the marker is present —
    // INCLUDING on a no-change sync — grind the whole table down with the batched
    // resolver, which heals the wedged index and clears the marker on success. A
    // healthy index (marker absent) skips this entirely, so an ordinary sync is
    // byte-for-byte unchanged.
    if store.is_resolution_incomplete()? {
        // The sweep writes base edges: the synthesized ones go stale first.
        codegraph_resolve::synthesis::withdraw_marker(store)?;
        synthesis_reuse.whole(store)?;
        let stats = sweep_orphaned_refs(project_root, store, &scope.options)?;
        outcome.pending_refs_processed = stats.total;
        outcome.pending_refs_resolved = stats.resolved;
        outcome.pending_refs_unresolved = stats.unresolved;
    }
    timings.resolve += lap.take();

    // A file the last stage run read beside the index (W7-17b) that reads
    // differently now, its text, its presence or its scan scope changed,
    // makes the stage's edges stale as a base-graph write does. Every sync
    // compares, a sync that changed nothing included.
    if codegraph_resolve::synthesis::marker_is_current(store)?
        && codegraph_resolve::synthesis::inputs_changed(store, project_root, &scope.options)?
    {
        codegraph_resolve::synthesis::withdraw_marker(store)?;
    }

    // The dispatch edges no reference names (W7-14), recomputed whole once
    // the base graph is final. Every write to the base graph above comes
    // after a withdrawal of the marker (`begin_mutation`, a lane bootstrap,
    // the sweep, a changed input read beside the index), so a sync
    // recomputes whenever it finds the marker away: after its own changes,
    // or a sync that stopped before writing it back, which is this sync's
    // last write.
    if !codegraph_resolve::synthesis::marker_is_current(store)? {
        #[cfg(test)]
        if tests::FAIL_BEFORE_SYNTHESIS.with(std::cell::Cell::get) {
            bail!("injected sync failure before synthesis");
        }
        // The steps whose inputs the sync left alone keep their output when
        // the sync knows every base row it moved; anything else reruns the
        // stage whole (W9-00 row 27).
        #[cfg(test)]
        if let Some((path, text)) =
            tests::DRIFT_BEFORE_SYNTHESIS.with(|drift| drift.borrow_mut().take())
        {
            match text {
                Some(text) => fs::write(path, text)?,
                None => fs::remove_file(path)?,
            }
        }
        let reusing = match synthesis_reuse.take(store)? {
            Some(changes) => codegraph_resolve::synthesis::run_stage_reusing(
                store,
                project_root,
                &scope.options,
                &changes,
            )?,
            None => None,
        };
        let (stats, stage) = match reusing {
            Some(done) => done,
            None => {
                codegraph_resolve::synthesis::run_stage_timed(store, project_root, &scope.options)?
            }
        };
        outcome.synthesis = Some(Box::new(stats));
        timings.stage = Some(stage);
        #[cfg(test)]
        if tests::FAIL_BEFORE_SYNTHESIS_MARKER.with(std::cell::Cell::get) {
            bail!("injected sync failure before the synthesis marker");
        }
        codegraph_resolve::synthesis::write_marker(store)?;
    }
    synthesis_reuse.end(store)?;
    timings.synthesis += lap.take();

    outcome.duration_ms = started.elapsed().as_millis();
    let mut changed_paths: Vec<String> = reindexed.into_iter().collect();
    changed_paths.sort();
    outcome.changed_records = Some(changed_records(store, &changed_paths)?);
    outcome.changed_paths = changed_paths;
    outcome.control_paths = Some(crate::control_inputs::recorded_paths(store)?);
    timings.finish += lap.take();
    Ok(PathsSync::Synced(Box::new(outcome)))
}

/// Each of `paths` with its file row in `store` (`None` once removed), in
/// order: what [`SyncOutcome::changed_records`] carries.
pub(crate) fn changed_records(
    store: &Store,
    paths: &[String],
) -> Result<Vec<(String, Option<FileRecord>)>> {
    paths
        .iter()
        .map(|path| Ok((path.clone(), store.file_by_path(path)?)))
        .collect()
}

/// Whether `name` is an import binding's local name (`logger`, `$store`):
/// one identifier, never a module specifier (`./logging`, `@app/kit`,
/// `app.logmod`).
fn is_binding_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// The local names `sites` bind among `refs`: the identifier names of the
/// `imports` references there. `None` when a site holds no `imports`
/// reference, which no selection by name can stand in for.
fn binding_names_at(
    refs: &[codegraph_core::types::UnresolvedRef],
    sites: &BTreeSet<ReferenceSite>,
) -> Option<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for site in sites {
        let mut found = false;
        for reference in refs.iter().filter(|reference| {
            reference.reference_kind == codegraph_core::types::EdgeKind::Imports
                && reference.from_node_id == site.from_node_id
                && reference.line == site.line
                && reference.col == site.col
        }) {
            found = true;
            if is_binding_name(&reference.reference_name) {
                names.insert(reference.reference_name.clone());
            }
        }
        if !found {
            return None;
        }
    }
    Some(names)
}

/// Send the references the Java head lane retries to their sites: in each
/// file of `spans`, those whose line lies in one of its spans, the lines of
/// a type whose ancestor walk moved, since a Java site reads the types
/// around it by line. They are read from the store while its references
/// are (`stored_refs`), else from the file's extraction. A file the sync
/// re-extracted, or one going whole already, is skipped, as is one gone or
/// unreadable since: its own sync refreshes it.
#[allow(clippy::too_many_arguments)]
fn java_span_sites(
    project_root: &Path,
    store: &Store,
    scope: &ProjectScope,
    resolver: &ReferenceResolver,
    spans: &BTreeMap<String, Vec<(i64, i64)>>,
    reindexed: &HashSet<String>,
    stored_refs: bool,
    dependent_sites: &mut BTreeMap<String, BTreeSet<ReferenceSite>>,
    dependent_fallbacks: &mut BTreeSet<String>,
) -> Result<()> {
    for (file, lines) in spans {
        if reindexed.contains(file)
            || dependent_fallbacks.contains(file)
            // A stored row outside the root is never probed (S1f).
            || !is_stored_form(file)
            || !project_root.join(file).exists()
        {
            continue;
        }
        let sites = if stored_refs {
            store.stored_ref_sites_in_lines(file, lines)?
        } else {
            let Some(refs) = extract_dependent_refs(project_root, file, scope, resolver) else {
                continue;
            };
            refs.iter()
                .filter(|reference| {
                    lines
                        .iter()
                        .any(|(first, last)| (*first..=*last).contains(&reference.line))
                })
                .map(|reference| ReferenceSite {
                    from_node_id: reference.from_node_id.clone(),
                    line: reference.line,
                    col: reference.col,
                })
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        };
        for site in sites {
            merge_dependent_site(
                dependent_sites,
                dependent_fallbacks,
                FileReferenceSite {
                    file_path: file.clone(),
                    site: Some(site),
                },
            );
        }
    }
    Ok(())
}

/// The Dart library lane's private sites (upstream #2832): in each unchanged
/// file that stays in a library whose files changed, the references that
/// name one of the `_name`s the files that joined or left it declare,
/// retried at their sites. They are read from the file's stored references
/// while those are its extraction's (the stored-references marker holds and
/// no framework's extraction of it reads other files), else from its
/// extraction, as `refresh_dependent_refs` reads a dependent's. A file going
/// whole already is skipped, as is one gone, unreadable or outside the root:
/// its own sync refreshes it.
#[allow(clippy::too_many_arguments)]
fn dart_private_sites(
    project_root: &Path,
    store: &Store,
    scope: &ProjectScope,
    resolver: &ReferenceResolver,
    files: &BTreeMap<String, BTreeSet<String>>,
    stored_refs: bool,
    dependent_sites: &mut BTreeMap<String, BTreeSet<ReferenceSite>>,
    dependent_fallbacks: &mut BTreeSet<String>,
) -> Result<()> {
    for (file, names) in files {
        if dependent_fallbacks.contains(file)
            // A stored row outside the root is never probed (S1f).
            || !is_stored_form(file)
            || !project_root.join(file).exists()
        {
            continue;
        }
        // Every name in `names` starts with `_`, so a reference naming one
        // holds a `_`: the stored rows are filtered in SQLite first.
        let refs = if stored_refs && !resolver.framework_extraction_reads_other_files(file) {
            store.stored_refs_of_file_holding(file, "_")?
        } else {
            let Some(refs) = extract_dependent_refs(project_root, file, scope, resolver) else {
                continue;
            };
            refs
        };
        for reference in refs {
            if crate::dart_libraries::names_one_of(&reference.reference_name, names) {
                merge_dependent_site(
                    dependent_sites,
                    dependent_fallbacks,
                    FileReferenceSite {
                        file_path: file.clone(),
                        site: Some(ReferenceSite {
                            from_node_id: reference.from_node_id,
                            line: reference.line,
                            col: reference.col,
                        }),
                    },
                );
            }
        }
    }
    Ok(())
}

/// The C/C++ declared-type lane's sites: in each file it names, the
/// references that may read a type that came or went
/// ([`crate::cpp_dependents::CppDependents::may_change`]), from the
/// file's stored references while the stored-references marker holds
/// (W5-09e) and from its extraction otherwise. A file going whole is
/// skipped.
#[allow(clippy::too_many_arguments)]
fn cpp_declared_type_sites(
    project_root: &Path,
    store: &Store,
    scope: &ProjectScope,
    resolver: &ReferenceResolver,
    cpp: &crate::cpp_dependents::CppDependents,
    stored_refs: bool,
    dependent_sites: &mut BTreeMap<String, BTreeSet<ReferenceSite>>,
    dependent_fallbacks: &mut BTreeSet<String>,
) -> Result<()> {
    let told = crate::cpp_dependents::budget::within(|| -> Result<()> {
        for file in cpp.reads.keys() {
            if dependent_fallbacks.contains(file)
                // A stored row outside the root is never probed (S1f).
                || !is_stored_form(file)
                || !project_root.join(file).exists()
            {
                continue;
            }
            let refs = if stored_refs && !resolver.framework_extraction_reads_other_files(file) {
                store.stored_ref_names_of_file(file)?
            } else {
                let Some(refs) = extract_dependent_refs(project_root, file, scope, resolver) else {
                    continue;
                };
                refs.into_iter()
                    .map(|reference| codegraph_store::queries::StoredRefName {
                        site: ReferenceSite {
                            from_node_id: reference.from_node_id,
                            line: reference.line,
                            col: reference.col,
                        },
                        reference_name: reference.reference_name,
                        reference_kind: reference.reference_kind,
                    })
                    .collect()
            };
            crate::cpp_dependents::budget::read(refs.len());
            let nodes =
                cpp.text_nodes(store, file, crate::cpp_dependents::from_nodes(store, file)?)?;
            for reference in refs {
                if cpp.may_change(
                    file,
                    &nodes,
                    &reference.reference_name,
                    reference.reference_kind,
                    nodes[0].by_id.get(&reference.site.from_node_id),
                    reference.site.line,
                ) {
                    merge_dependent_site(
                        dependent_sites,
                        dependent_fallbacks,
                        FileReferenceSite {
                            file_path: file.clone(),
                            site: Some(reference.site),
                        },
                    );
                }
            }
        }
        Ok(())
    });
    match told {
        Ok(told) => told,
        // Past the lanes' budget: every file the lane names goes whole.
        Err(crate::cpp_dependents::budget::Spent) => {
            for file in cpp.reads.keys() {
                if is_stored_form(file) && project_root.join(file).exists() {
                    dependent_sites.remove(file);
                    dependent_fallbacks.insert(file.clone());
                }
            }
            Ok(())
        }
    }
}

/// Lane B's sites (W7-31): for each importer with a binding into a module
/// the sync rewrote, the sites of the references written through the
/// binding's local name. They come from the importer's stored references
/// while the stored-references marker holds (W5-09e), and from its
/// extraction otherwise, as `refresh_dependent_refs` reads a dependent's. A
/// binding site that holds no `imports` reference sends the importer whole.
/// An importer the sync re-extracted, or one already going whole, is
/// skipped.
#[allow(clippy::too_many_arguments)]
fn binding_lane_sites(
    project_root: &Path,
    store: &Store,
    scope: &ProjectScope,
    resolver: &ReferenceResolver,
    bindings: &BTreeMap<String, BTreeSet<ReferenceSite>>,
    reindexed: &HashSet<String>,
    stored_refs: bool,
    dependent_sites: &mut BTreeMap<String, BTreeSet<ReferenceSite>>,
    dependent_fallbacks: &mut BTreeSet<String>,
) -> Result<()> {
    for (importer, sites) in bindings {
        if reindexed.contains(importer)
            || dependent_fallbacks.contains(importer)
            // A stored row outside the root is never probed (S1f).
            || !is_stored_form(importer)
            || !project_root.join(importer).exists()
        {
            continue;
        }
        let through = if stored_refs {
            binding_names_at(&store.stored_refs_at_sites(sites)?, sites)
                .map(|names| store.stored_refs_through_names(importer, &names))
                .transpose()?
        } else {
            // One gone or unreadable since the check above is skipped too:
            // its own sync refreshes it.
            let Some(refs) = extract_dependent_refs(project_root, importer, scope, resolver) else {
                continue;
            };
            binding_names_at(&refs, sites).map(|names| {
                refs.iter()
                    .filter(|reference| {
                        reference.reference_kind != codegraph_core::types::EdgeKind::Imports
                            && names.iter().any(|name| {
                                reference
                                    .reference_name
                                    .strip_prefix(name.as_str())
                                    .is_some_and(|rest| rest.starts_with('.'))
                            })
                    })
                    .map(|reference| ReferenceSite {
                        from_node_id: reference.from_node_id.clone(),
                        line: reference.line,
                        col: reference.col,
                    })
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
            })
        };
        let Some(through) = through else {
            #[cfg(test)]
            tests::note_binding_lane(importer, None);
            dependent_sites.remove(importer);
            dependent_fallbacks.insert(importer.clone());
            continue;
        };
        if through.is_empty() {
            continue;
        }
        #[cfg(test)]
        tests::note_binding_lane(importer, Some(through.len()));
        for site in through {
            merge_dependent_site(
                dependent_sites,
                dependent_fallbacks,
                FileReferenceSite {
                    file_path: importer.clone(),
                    site: Some(site),
                },
            );
        }
    }
    Ok(())
}

/// Rebuild only the affected source-site groups of unchanged dependent files,
/// WITHOUT deleting their nodes.
///
/// An affected file F is either a one-hop dependent of a changed file (it had a
/// resolved edge INTO a changed file, cascade-deleted when that file's nodes
/// went) or a file whose refs resolve to a symbol whose name's node-set changed
/// (so the resolution confidence or chosen target may differ now). In both cases
/// F's content is unchanged on disk, so F's nodes, `contains` edges, and incoming
/// edges are already identical to a full index and must NOT be touched — deleting
/// F's nodes would cascade away the edges INTO F and force the same recovery for
/// F's own dependents (an unbounded closure on hub symbols). So F's nodes stay
/// and only its references are read again: the stored ones while the marker
/// holds (W5-09e), otherwise an in-memory extraction merging base and framework
/// refs. Every captured site is refreshed as one indivisible sibling group;
/// unrelated edges and unresolved row ids stay untouched. A NULL historical edge
/// coordinate or a captured site with no fresh ref upgrades that file to the
/// correctness-first whole-file fallback, which still preserves nodes,
/// `contains` edges, and incoming edges. The returned site lane plus
/// fallback-file lane are resolved against the final graph.
#[allow(clippy::too_many_arguments)]
fn refresh_dependent_refs(
    project_root: &Path,
    store: &mut Store,
    scope: &ProjectScope,
    resolver: &ReferenceResolver,
    dependent_sites: &BTreeMap<String, BTreeSet<ReferenceSite>>,
    fallback_files: &BTreeSet<String>,
    receiver_names: &BTreeMap<String, BTreeSet<String>>,
    already_reindexed: &HashSet<String>,
    stored_refs: bool,
    cross_file: &codegraph_resolve::CrossFilePlan,
) -> Result<(BTreeSet<ReferenceSite>, HashSet<String>)> {
    let dependents = dependent_sites
        .keys()
        .chain(fallback_files)
        .chain(receiver_names.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut refreshed_sites = BTreeSet::new();
    let mut refreshed_files = HashSet::new();
    let mut replacements = Vec::new();
    let dependents = dependents
        .into_iter()
        .filter(|relative| !already_reindexed.contains(relative))
        // A stored row outside the root is never probed (S1f).
        .filter(|relative| is_stored_form(relative) && project_root.join(relative).exists())
        .collect::<Vec<_>>();
    // An unchanged dependent's stored references are its last extraction's
    // while the marker holds (W5-09e), unless a framework's extraction of it
    // reads other files (`project.godot`); the rest are extracted.
    let from_store =
        |relative: &str| stored_refs && !resolver.framework_extraction_reads_other_files(relative);
    // Each dependent's extraction reads only its own file and the project
    // scope, so they run in parallel; the store is updated below in the
    // dependents' order. A dependent that is gone or cannot be read by then
    // is not extracted (`None`): it is refreshed by its own sync, as one
    // missing above is.
    let mut extracted: HashMap<String, Option<Vec<codegraph_core::types::UnresolvedRef>>> =
        dependents
            .iter()
            .filter(|relative| !from_store(relative))
            .collect::<Vec<_>>()
            .into_par_iter()
            .map(|relative| {
                let refs = extract_dependent_refs(project_root, relative, scope, resolver).map(
                    |mut refs| {
                        // The nodes no single file's extraction makes keep
                        // their references (W7-09d).
                        refs.extend(cross_file.refs_of_file(relative).iter().cloned());
                        refs
                    },
                );
                (relative.clone(), refs)
            })
            .collect();
    for relative in dependents {
        // A dependent refreshed at its sites alone reads the stored references
        // there; one going whole, or read for its Rust receivers, all of them.
        let site_only =
            !fallback_files.contains(&relative) && !receiver_names.contains_key(&relative);
        let (refs, scoped) = match extracted.remove(&relative) {
            Some(Some(refs)) => (refs, false),
            Some(None) => continue,
            None => match dependent_sites.get(&relative).filter(|_| site_only) {
                Some(sites) => (store.stored_refs_at_sites(sites)?, true),
                None => (store.stored_refs_of_file(&relative)?, false),
            },
        };
        let sites = dependent_sites.get(&relative);
        // Each site is looked up among the references' coordinates, and each
        // reference among the sites', so a file refreshed at many sites costs
        // about as many steps as it has sites and references.
        let needs_fallback = fallback_files.contains(&relative)
            || sites.is_some_and(|sites| {
                let at: HashSet<(&str, i64, i64)> = refs.iter().map(reference_coordinate).collect();
                sites
                    .iter()
                    .any(|site| !at.contains(&site_coordinate(site)))
            });
        #[cfg(test)]
        tests::note_dependent_refresh(&relative, from_store(&relative), needs_fallback);
        if needs_fallback {
            // A read scoped to the sites holds only theirs; the whole file
            // goes back with every reference it has.
            let refs = if scoped {
                store.stored_refs_of_file(&relative)?
            } else {
                refs
            };
            replacements.push(ResolutionReplacement::File {
                file_path: relative.clone(),
                refs,
            });
            refreshed_files.insert(relative);
            continue;
        }
        // The sites of the references written through a Rust receiver whose
        // type came or went (W4-RS-03) join the file's dependent sites.
        let mut site_set: BTreeSet<ReferenceSite> = sites.cloned().unwrap_or_default();
        if let Some(names) = receiver_names.get(&relative) {
            site_set.extend(
                refs.iter()
                    .filter(|reference| {
                        crate::rust_receivers::is_written_through(&reference.reference_name, names)
                    })
                    .map(|reference| ReferenceSite {
                        from_node_id: reference.from_node_id.clone(),
                        line: reference.line,
                        col: reference.col,
                    }),
            );
        }
        if site_set.is_empty() {
            continue;
        }
        let wanted: HashSet<(&str, i64, i64)> = site_set.iter().map(site_coordinate).collect();
        let selected = refs
            .into_iter()
            .filter(|reference| wanted.contains(&reference_coordinate(reference)))
            .collect::<Vec<_>>();
        let site_list = site_set.iter().cloned().collect::<Vec<_>>();
        #[cfg(test)]
        tests::note_dependent_sites(&relative, site_list.len());
        replacements.push(ResolutionReplacement::Sites {
            sites: site_list,
            refs: selected,
        });
        refreshed_sites.extend(site_set);
    }
    // Every dependent's new state in one transaction: a commit per file cost
    // more than the writes themselves (W5-09a). Each dependent's references
    // were read before any of them changed, and no replacement touches
    // another file's rows.
    store.replace_resolution_states(&replacements)?;
    Ok((refreshed_sites, refreshed_files))
}

/// The references an extraction of the dependent `relative` makes, framework
/// ones included; `None` when it is gone or cannot be read, as a missing
/// file's are none.
fn extract_dependent_refs(
    project_root: &Path,
    relative: &str,
    scope: &ProjectScope,
    resolver: &ReferenceResolver,
) -> Option<Vec<codegraph_core::types::UnresolvedRef>> {
    let (_, source) =
        read_stored_source(project_root, relative, scope.options.max_file_size).ok()?;
    let result =
        codegraph_extract::engine::extraction_of(relative, &source, &scope.options, |_| {});
    let framework = resolver.collect_framework_extraction_with(
        &[relative.to_string()],
        &scope.framework,
        &scope.options.extensions,
    );
    let node_ids = result
        .nodes
        .iter()
        .chain(&framework.nodes)
        .map(|node| node.id.as_str())
        .collect::<HashSet<_>>();
    let mut refs = result.unresolved_references;
    refs.extend(framework.unresolved_references);
    refs.retain(|reference| node_ids.contains(reference.from_node_id.as_str()));
    Some(refs)
}

/// A reference's source and coordinate, as a [`ReferenceSite`] holds them.
fn reference_coordinate(reference: &codegraph_core::types::UnresolvedRef) -> (&str, i64, i64) {
    #[cfg(test)]
    tests::note_site_match_steps(1);
    (
        reference.from_node_id.as_str(),
        reference.line,
        reference.col,
    )
}

/// A site's source and coordinate ([`reference_coordinate`]).
fn site_coordinate(site: &ReferenceSite) -> (&str, i64, i64) {
    #[cfg(test)]
    tests::note_site_match_steps(1);
    (site.from_node_id.as_str(), site.line, site.col)
}

/// Send what the class-head lane calls for to the dependents: the `files`
/// it gives whole, the references it retries at their `sites`, and the
/// edges to the methods of its `names`, at their sites, cross-file and
/// same-file, in the files the sync did not re-extract.
fn merge_class_head_sites(
    store: &Store,
    files: &BTreeSet<String>,
    sites: &[FileReferenceSite],
    names: &BTreeSet<String>,
    reindexed: &HashSet<String>,
    dependent_sites: &mut BTreeMap<String, BTreeSet<ReferenceSite>>,
    dependent_fallbacks: &mut BTreeSet<String>,
) -> Result<()> {
    for file in files {
        dependent_sites.remove(file);
        dependent_fallbacks.insert(file.clone());
    }
    for affected in sites {
        merge_dependent_site(dependent_sites, dependent_fallbacks, affected.clone());
    }
    let names: Vec<String> = names.iter().cloned().collect();
    for affected in store
        .reference_sites_of_edges_to_named_targets(&names)?
        .into_iter()
        .chain(store.reference_sites_of_same_file_edges_to_named_targets(&names)?)
    {
        if !reindexed.contains(&affected.file_path) {
            merge_dependent_site(dependent_sites, dependent_fallbacks, affected);
        }
    }
    Ok(())
}

/// A whole-file dependent's references, as [`refresh_dependent_refs`]
/// reads them: its stored ones while the marker holds (`stored_refs`) and
/// no framework's extraction of it reads other files, else its extraction;
/// `None` for one gone, unreadable or not in stored form.
fn class_head_dependent_refs(
    project_root: &Path,
    store: &Store,
    scope: &ProjectScope,
    resolver: &ReferenceResolver,
    stored_refs: bool,
    path: &str,
) -> Result<Option<Vec<codegraph_core::types::UnresolvedRef>>> {
    if !is_stored_form(path) {
        return Ok(None);
    }
    if stored_refs && !resolver.framework_extraction_reads_other_files(path) {
        return Ok(Some(store.stored_refs_of_file(path)?));
    }
    Ok(extract_dependent_refs(project_root, path, scope, resolver))
}

fn merge_dependent_site(
    dependent_sites: &mut BTreeMap<String, BTreeSet<ReferenceSite>>,
    fallback_files: &mut BTreeSet<String>,
    affected: FileReferenceSite,
) {
    match affected.site {
        Some(site) if !fallback_files.contains(&affected.file_path) => {
            dependent_sites
                .entry(affected.file_path)
                .or_default()
                .insert(site);
        }
        Some(_) => {}
        None => {
            dependent_sites.remove(&affected.file_path);
            fallback_files.insert(affected.file_path);
        }
    }
}

/// Grind the whole `unresolved_refs` table with the batched resolver to heal an
/// index whose full-resolution pass was interrupted (#1187 marker set). The
/// batched pass re-arms and clears the marker itself, so on success the index is
/// no longer flagged partial. Framework per-file extract is re-run first so any
/// framework refs an interrupted run never re-injected are present for the sweep.
fn sweep_orphaned_refs(
    project_root: &Path,
    store: &mut Store,
    options: &ExtractOptions,
) -> Result<codegraph_resolve::ResolutionStats> {
    let mut resolver = ReferenceResolver::new(project_root.to_string_lossy())
        .with_max_file_size(options.max_file_size)
        .with_lua_loaders(Arc::clone(&options.lua_loaders));
    {
        let context = resolver.store_context(store);
        resolver.initialize(&context);
    }
    // Framework extraction must not run in the sweep. The marker is set only
    // inside the batched resolver, which runs AFTER a full index has already
    // persisted its framework `unresolved_refs`, so those rows are present in the
    // DB by the time the marker exists. Re-extracting them would re-inject
    // duplicate rows (`unresolved_refs` has no UNIQUE constraint), which
    // accumulate across interrupt→heal cycles and diverge from `index --force`.
    // Re-resolving the existing rows alone heals the interrupted pass byte-equal.
    // Cross-file framework finalization before resolution, as a full index
    // runs it; a cross-file node that goes puts the references whose edges
    // reached it back among the pending ones the batch resolves.
    resolver.run_post_extract(store)?;
    resolver.run_cross_file_nodes(store)?;
    let result = resolver.resolve_and_persist_batched(store, ORPHAN_SWEEP_BATCH_ROWS)?;
    Ok(result.stats)
}

/// Batch size for the #1187 orphan sweep, matching the CLI full-index batch
/// (`RESOLVE_BATCH_ROWS`) so a healed index is byte-equal to `index --force`.
const ORPHAN_SWEEP_BATCH_ROWS: usize = 5_000;

#[cfg(test)]
pub(crate) fn default_db_path(project_root: &Path) -> Result<PathBuf> {
    Ok(codegraph_core::IndexPaths::resolve(
        project_root,
        std::env::var("CODEGRAPH_DIR").ok().as_deref(),
    )?
    .current_db())
}

/// What resolution reads of the control files and of the Dart pubspec
/// manifests (W5-06), compared with their rows for the files `store` holds:
/// `full` (the CLI's full sync) re-reads every kind, `requested` and the
/// membership changes so far say which kinds and whether the manifests are
/// read otherwise, and `bootstrap` counts every kind as moved. A kind or the
/// manifests that moved withdraw the markers and run the synthesis stage
/// whole.
fn check_control_inputs(
    store: &Store,
    project_root: &Path,
    full: bool,
    bootstrap: bool,
    requested: &[String],
    changed_names: &mut ChangedNames,
    synthesis_reuse: &mut SynthesisReuse,
) -> Result<(
    crate::control_inputs::ControlCheck,
    crate::dart_libraries::PubspecCheck,
)> {
    let control = crate::control_inputs::check(
        store,
        project_root,
        full,
        bootstrap,
        requested,
        &changed_names.membership,
    )?;
    if control.any() {
        changed_names.begin_mutation(store)?;
        synthesis_reuse.whole(store)?;
    }
    // The pubspec manifests the Dart library model reads: when they moved,
    // the Dart lane compares the sync's two states, each with its own.
    let dart_manifests_touched = full
        || requested
            .iter()
            .any(|path| crate::dart_libraries::is_pubspec_path(path))
        || changed_names
            .added_files
            .iter()
            .chain(&changed_names.removed_files)
            .any(|path| path.ends_with(".dart"));
    let pubspecs =
        crate::dart_libraries::pubspec_check(store, project_root, dart_manifests_touched)?;
    if pubspecs.moved() {
        changed_names.begin_mutation(store)?;
        synthesis_reuse.whole(store)?;
    }
    Ok((control, pubspecs))
}

/// The frameworks `resolver` detects for the files `store` holds, as the
/// frameworks row records them, and whether they differ from the row's
/// (W5-06).
fn detect_frameworks(
    resolver: &mut ReferenceResolver,
    store: &Store,
) -> Result<(Vec<String>, bool)> {
    {
        let context = resolver.store_context(store);
        resolver.initialize(&context);
    }
    let frameworks = resolver.framework_signature();
    let changed = crate::control_inputs::frameworks_changed(store, &frameworks)?;
    Ok((frameworks, changed))
}

/// The stored files a sync about to extract them again judges gone first
/// ([`remove_gone_files`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GoneFiles {
    /// Every one, for a framework change.
    Every,
    /// The Lua and Luau files, for the Lua loader names.
    Lua,
}

/// Removes, before `files` are extracted again, the row of each that is gone
/// from disk or at a path where the scan admits no file, judged by the stat
/// `sync_one` starts with ([`tracked_stat`]) and removed as `sync_one`
/// removes it; a file this sync changed or removed already is left alone.
/// Returns whether a row went.
#[allow(clippy::too_many_arguments)]
fn remove_gone_files(
    project_root: &Path,
    store: &mut Store,
    files: GoneFiles,
    listings: &mut ListingCache,
    outcome: &mut SyncOutcome,
    dependent_sites: &mut BTreeMap<String, BTreeSet<ReferenceSite>>,
    dependent_fallbacks: &mut BTreeSet<String>,
    changed_names: &mut ChangedNames,
    reindexed: &mut HashSet<String>,
) -> Result<bool> {
    let skip = |path: &str| reindexed.contains(path) || changed_names.removed_files.contains(path);
    let candidates = match files {
        GoneFiles::Every => store
            .all_files()?
            .into_iter()
            .map(|file| file.path)
            .filter(|path| !skip(path))
            .collect(),
        GoneFiles::Lua => crate::lua_modules::every_lua_file(store, &skip)?,
    };
    let mut removed = false;
    for path in candidates {
        if tracked_stat(project_root, store, &path, listings)?.is_some() {
            continue;
        }
        if remove_tracked_file(
            store,
            &path,
            outcome,
            dependent_sites,
            dependent_fallbacks,
            changed_names,
        )? {
            reindexed.insert(path);
            removed = true;
        }
    }
    Ok(removed)
}

/// What `sync_one` judges a stored path by before it reads it: the stat of
/// the regular file there; the error of a stat refused for a reason other
/// than the path naming no regular file (a directory on it lost its search
/// permission), for a file that is there but cannot be read; `None` where
/// no regular file is, or where the scan admits none though the lookup that
/// would tell is refused as well ([`scan_admits_no_file`]).
fn tracked_stat(
    project_root: &Path,
    store: &Store,
    relative: &str,
    listings: &mut ListingCache,
) -> Result<Option<std::io::Result<fs::Metadata>>> {
    Ok(match fs::metadata(project_root.join(relative)) {
        Ok(metadata) if metadata.is_file() => Some(Ok(metadata)),
        Err(error) if SourceText::of_failed_read(&error).is_some() => {
            if scan_admits_no_file(project_root, store, relative, listings)? {
                None
            } else {
                Some(Err(error))
            }
        }
        _ => None,
    })
}

#[allow(clippy::too_many_arguments)]
fn sync_one(
    project_root: &Path,
    store: &mut Store,
    relative: &str,
    scope: &ProjectScope,
    rehash: &RehashUnder,
    listings: &mut ListingCache,
    outcome: &mut SyncOutcome,
    dependent_sites: &mut BTreeMap<String, BTreeSet<ReferenceSite>>,
    dependent_fallbacks: &mut BTreeSet<String>,
    changed_names: &mut ChangedNames,
    force_absent: bool,
    force_reextract: bool,
) -> Result<bool> {
    let full = project_root.join(relative);
    let max_file_size = scope.options.max_file_size;
    // One stat serves as both the existence check and the (mtime, size) source.
    // A stat refused for a reason other than the path naming no regular file
    // (a directory on it lost its search permission) leaves a file that is
    // there but cannot be read: it is recorded so, as a failed read is below.
    // The exception is a path at which the scan admits no file, though the
    // lookup that would tell is refused as well: one behind a link the scan
    // cannot follow, or one its directory lists as no regular file or does
    // not list. A fresh index has no row for such a path either.
    let stat = if force_absent {
        None
    } else {
        tracked_stat(project_root, store, relative, listings)?
    };
    let Some(stat) = stat else {
        return remove_tracked_file(
            store,
            relative,
            outcome,
            dependent_sites,
            dependent_fallbacks,
            changed_names,
        );
    };

    let stored = store.file_by_path(relative)?;

    // Pre-filter: a tracked file whose on-disk (mtime, size) BOTH match the
    // stored record is almost-certainly unchanged, so skip the read+SHA256.
    // CORRECTNESS: this is a pre-filter only. Any mtime/size difference, and
    // every new/untracked file, falls through to the content-hash gate below,
    // which stays authoritative — keeping the DB byte-identical to `index
    // --force`. (The equivalence tests edit file content, which changes size
    // and/or mtime, so they correctly fall through and reindex.) A change of
    // mode or owner moves neither, so the file must also still open the way
    // the read opens it; the row of a file that could not be read has a size
    // no file has and never matches.
    if !force_reextract
        && let Ok(metadata) = &stat
        && let Some(file) = &stored
        && file.size == metadata.len() as i64
        && file.modified_at == modified_millis(metadata)
        && !rehash.covers(relative)
        && probe_source_file(&full, metadata, max_file_size).is_ok()
    {
        outcome.files_skipped_unchanged += 1;
        return Ok(false);
    }

    let read = stat.and_then(|_| read_stored_source(project_root, relative, max_file_size));
    let (metadata, source) = match read {
        Ok((metadata, source)) => (Some(metadata), source),
        Err(error) => match SourceText::of_failed_read(&error) {
            // The file is there but cannot be read: its row records the
            // failure, and the next sync reads it again.
            Some(unreadable) => (None, unreadable),
            // Gone since the stat, not a regular file once opened, or one on
            // a kernel pseudo filesystem a link leads into: not source, like
            // a path that is no regular file at all above. The scan never
            // admits such a link, so a fresh index holds no row for it either.
            None => {
                return remove_tracked_file(
                    store,
                    relative,
                    outcome,
                    dependent_sites,
                    dependent_fallbacks,
                    changed_names,
                );
            }
        },
    };
    if let SourceText::Unreadable(_) = source {
        outcome.note_unreadable(relative);
    }
    // A file that became a video clip named `.ts` is no longer source: it leaves
    // the index like a deletion, and an untracked one is ignored (#1910).
    let Some(content_hash) = source.content_hash() else {
        return remove_tracked_file(
            store,
            relative,
            outcome,
            dependent_sites,
            dependent_fallbacks,
            changed_names,
        );
    };
    let stamp = metadata
        .as_ref()
        .map_or((UNREADABLE_SIZE, UNREADABLE_MODIFIED_AT), |metadata| {
            (metadata.len() as i64, modified_millis(metadata))
        });
    let added = stored.is_none();
    let c_family_before = stored
        .as_ref()
        .is_some_and(|file| crate::cpp_dependents::is_c_family(file.language));
    let namespace_row_before = stored
        .as_ref()
        .is_some_and(|file| crate::cpp_namespace_rows::is_row_file(relative, file.language));
    // Authoritative content gate, port of the upstream hash gate in
    // `upstream extraction/index.ts:1326-1337,1465-1483`. A file that still
    // cannot be read is unchanged while its row records the same failure.
    let unchanged = |file: &FileRecord| match &source {
        SourceText::Unreadable(failure) => {
            codegraph_extract::engine::records_read_failure(file, *failure)
        }
        _ => file.content_hash == content_hash,
    };
    if !force_reextract && stored.as_ref().is_some_and(unchanged) {
        outcome.files_skipped_unchanged += 1;
        return Ok(false);
    }
    let language_before = stored.as_ref().map(|file| file.language);

    changed_names.begin_mutation(store)?;
    let mut importers = BTreeSet::new();
    for dependent in store.reference_sites_dependent_on_file(relative)? {
        importers.insert(dependent.file_path.clone());
        merge_dependent_site(dependent_sites, dependent_fallbacks, dependent);
    }
    // W7-31 — lane B's bindings into this module, before its nodes go. A
    // framework change re-extracts every file, and with it every importer.
    if !force_reextract
        && stored
            .as_ref()
            .is_some_and(|file| crate::binding_facts::is_lane_language(relative, file.language))
    {
        changed_names.note_bindings(store, relative)?;
    }
    // #2450 — an importer whose statement of this module holds a binding
    // the import did not resolve (`W` of `import { Widget as W } from
    // './widgets/Widget'`, parked or matched by its name) may bind to what
    // the edit gives the module. Read here: re-extraction drops the old
    // nodes, and the edges into them with them.
    if !added {
        changed_names
            .binding_importers
            .extend(store.importers_with_unbound_bindings(relative)?);
    }
    let language_after = detect_language_of(relative, &source, &scope.options.extensions);
    // Which files a control file's readers start from (W5-06).
    if language_before != Some(language_after) {
        changed_names.membership.push((
            relative.to_string(),
            language_before,
            Some(language_after),
        ));
    }
    let c_family_after = crate::cpp_dependents::is_c_family(language_after);
    let c_family = c_family_after || c_family_before;
    changed_names.cpp.before_change(store, relative, c_family)?;
    // What the namespace tables read of the file's text (W4-CPP-07).
    let namespace_row =
        namespace_row_before || crate::cpp_namespace_rows::is_row_file(relative, language_after);
    if namespace_row {
        changed_names
            .cpp
            .namespaces
            .before_change(store, relative)?;
    }
    // Whether a tracked file has its file node, before and after: crossing
    // `max_file_size` changes that without adding or removing the file. The
    // Rust module rule reads it (W7-19h), and so do the import retries, for
    // which such a file is one an import may now take or lose (W7-27).
    let file_node = (!added).then(|| codegraph_core::node_id::file_node_id(relative));
    let had_file_node = match &file_node {
        Some(id) => store.node_by_id(id)?.is_some(),
        None => false,
    };
    reextract_into_store(
        store,
        relative,
        scope,
        changed_names,
        (stamp, &source, content_hash),
    )?;
    if let Some(id) = &file_node
        && store.node_by_id(id)?.is_some() != had_file_node
    {
        changed_names
            .file_nodes_changed
            .insert(relative.to_string());
    }
    changed_names
        .cpp
        .after_change(store, relative, c_family, c_family_after)?;
    if namespace_row {
        changed_names.cpp.namespaces.after_change(
            relative,
            crate::cpp_namespace_rows::scan_of(relative, language_after, &source),
        );
    }
    if let Some(change) = changed_names.js_surfaces.get_mut(relative) {
        change.importers.extend(importers.iter().cloned());
        change.added = added;
    }
    changed_names
        .rn_bridges
        .note_importers(relative, &importers);
    if let Some(change) = changed_names.python_files.get_mut(relative) {
        change.importers.extend(importers);
    }
    if added {
        changed_names.added_files.insert(relative.to_string());
    }
    outcome.files_reindexed += 1;
    Ok(true)
}

/// Drop `relative`'s record when it is tracked, collecting what its removal
/// invalidates; count it as ignored otherwise.
fn remove_tracked_file(
    store: &mut Store,
    relative: &str,
    outcome: &mut SyncOutcome,
    dependent_sites: &mut BTreeMap<String, BTreeSet<ReferenceSite>>,
    dependent_fallbacks: &mut BTreeSet<String>,
    changed_names: &mut ChangedNames,
) -> Result<bool> {
    let Some(stored) = store.file_by_path(relative)? else {
        outcome.files_ignored += 1;
        return Ok(false);
    };
    changed_names.begin_mutation(store)?;
    changed_names
        .membership
        .push((relative.to_string(), Some(stored.language), None));
    let mut importers = BTreeSet::new();
    for dependent in store.reference_sites_dependent_on_file(relative)? {
        importers.insert(dependent.file_path.clone());
        merge_dependent_site(dependent_sites, dependent_fallbacks, dependent);
    }
    // W7-31 — lane B's bindings into the removed module, which fire
    // whatever its facts were, and its binding-facts row (OD-B72).
    if crate::binding_facts::is_lane_language(relative, stored.language) {
        changed_names.note_bindings(store, relative)?;
        changed_names.binding_rows.note(store, relative, None)?;
    }
    let c_family = crate::cpp_dependents::is_c_family(stored.language);
    changed_names.cpp.before_change(store, relative, c_family)?;
    if crate::cpp_namespace_rows::is_row_file(relative, stored.language) {
        changed_names
            .cpp
            .namespaces
            .before_change(store, relative)?;
        changed_names.cpp.namespaces.after_change(relative, None);
    }
    changed_names.note_removed(node_names_in_file(store, relative)?);
    let old_nodes = store.nodes_by_file_path(relative)?;
    changed_names.note_qualified(&old_nodes);
    changed_names.play.note(relative, &old_nodes);
    changed_names.laravel.note(relative, &old_nodes);
    changed_names.drupal.note(relative, &old_nodes);
    changed_names.rails.note(relative, &old_nodes);
    changed_names.vapor.note(relative, &old_nodes);
    changed_names
        .rn_bridges
        .note(store, relative, &old_nodes, None)?;
    changed_names
        .rn_bridges
        .note_importers(relative, &importers);
    changed_names.rust_receiver_types.extend(
        old_nodes
            .iter()
            .filter(|node| crate::rust_receivers::is_receiver_type(node))
            .map(|node| node.name.clone()),
    );
    changed_names.removed_files.insert(relative.to_string());
    if codegraph_resolve::module_surface::has_module_surface(relative, stored.language) {
        let change = changed_names
            .js_surfaces
            .entry(relative.to_string())
            .or_default();
        change.old = crate::module_surfaces::old_row(store, relative)?;
        change.new = None;
        change.removed = true;
        change.importers.extend(importers.iter().cloned());
        change.note_nodes(&old_nodes);
    }
    let statements = python_import_statements(&old_nodes);
    changed_names.python_imports.extend(
        statements
            .iter()
            .map(|statement| (relative.to_string(), statement.clone())),
    );
    if old_nodes
        .iter()
        .any(|node| node.language == Language::Python)
    {
        let change = changed_names
            .python_files
            .entry(relative.to_string())
            .or_default();
        change.old_globals.extend(python_module_globals(&old_nodes));
        change.statements.extend(statements);
        change.importers.extend(importers);
        note_python_fixture_holders(change, &old_nodes);
    }
    changed_names.java.note(store, relative, &old_nodes, None)?;
    changed_names
        .kotlin
        .note(store, relative, &old_nodes, None)?;
    changed_names
        .scala
        .note(store, relative, &old_nodes, None)?;
    changed_names
        .csharp
        .note(store, relative, &old_nodes, None)?;
    changed_names.members.note(store, relative, None)?;
    changed_names.cpp_members.note(store, relative, None)?;
    changed_names.ruby.note(store, relative, None)?;
    changed_names.cfml.note(store, relative, &old_nodes, None)?;
    changed_names.solidity.note(store, relative, None)?;
    changed_names
        .swift
        .note(store, relative, &old_nodes, None)?;
    changed_names.objc.note(store, relative, None)?;
    changed_names.go.note(store, relative, &old_nodes, None)?;
    changed_names.rust_modules.note(store, relative, None)?;
    changed_names.php.note(store, relative, &old_nodes, None)?;
    changed_names
        .class_heads
        .note(store, relative, &old_nodes, None)?;
    changed_names.terraform.note(store, relative, None)?;
    changed_names.lua.note(store, relative, None)?;
    changed_names.dart.note(store, relative, None)?;
    changed_names.dart_libraries.note(store, relative, None)?;
    delete_unresolved_refs_by_file(store, relative)?;
    store.delete_file_record(relative)?;
    changed_names
        .cpp
        .after_change(store, relative, c_family, false)?;
    outcome.files_removed += 1;
    Ok(true)
}

/// The submodules whose importers a changed package `__init__.py` moves:
/// `from pkg import name` takes what the package binds as `name` before
/// `name.py` or `name/__init__.py` beside it, so for each top-level def,
/// class or value it defines before or after but not both, those two files'
/// importers re-resolve. What its import statements bind is noted where the
/// statements that came or went are read.
fn note_python_package_bindings(
    changed_names: &mut ChangedNames,
    relative: &str,
    before: &[Node],
    after: &[Node],
) {
    let defined = |nodes: &[Node]| -> BTreeSet<String> {
        nodes
            .iter()
            .filter(|node| {
                matches!(
                    node.kind,
                    NodeKind::Class | NodeKind::Function | NodeKind::Variable | NodeKind::Constant
                ) && !node.qualified_name.contains("::")
            })
            .map(|node| node.name.clone())
            .collect()
    };
    let moved = defined(before)
        .symmetric_difference(&defined(after))
        .cloned()
        .collect();
    changed_names
        .python_package_submodules
        .extend(python_package_submodules(relative, &moved));
}

/// `name.py` and `name/__init__.py` beside the package `__init__.py` `init`
/// for each of `names`: the submodules `from pkg import name` takes when
/// the package binds no `name`. None when `init` is no `__init__.py`.
fn python_package_submodules(init: &str, names: &BTreeSet<String>) -> Vec<String> {
    let Some(dir) = init
        .strip_suffix("__init__.py")
        .filter(|dir| dir.is_empty() || dir.ends_with('/'))
    else {
        return Vec::new();
    };
    names
        .iter()
        .flat_map(|name| {
            [
                format!("{dir}{name}.py"),
                format!("{dir}{name}/__init__.py"),
            ]
        })
        .collect()
}

/// The text of every Python import statement among `nodes`.
fn python_import_statements(nodes: &[Node]) -> BTreeSet<String> {
    nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Import && node.language == Language::Python)
        .filter_map(|node| node.signature.clone())
        .collect()
}

/// The Python files whose import statements name `module` by its undotted
/// name, as a module global's reader finds the module by its path's suffix:
/// `import settings` or `from settings import conn` for `settings.py` and
/// `x/settings.py`, `import cfg` for `cfg/__init__.py`. Such a statement's
/// module links no file, so no edge makes the importer a dependent of the
/// module. One indexed name lookup, through no ceiling, linear in the nodes
/// of that name.
fn python_undotted_importers(store: &Store, module: &str) -> Result<BTreeSet<String>> {
    let (dir, base) = module.rsplit_once('/').unwrap_or(("", module));
    let name = match base
        .strip_suffix(".py")
        .or_else(|| base.strip_suffix(".pyi"))
    {
        Some("__init__") => dir.rsplit('/').next().unwrap_or(""),
        Some(stem) => stem,
        None => "",
    };
    if name.is_empty() {
        return Ok(BTreeSet::new());
    }
    Ok(store
        .nodes_by_name(name)?
        .into_iter()
        .filter(|node| node.kind == NodeKind::Import && node.language == Language::Python)
        .map(|node| node.file_path)
        .collect())
}

/// The names of the Python module globals among `nodes`: variables and
/// constants no class or function of the file holds.
fn python_module_globals(nodes: &[Node]) -> BTreeSet<String> {
    nodes
        .iter()
        .filter(|node| {
            node.language == Language::Python
                && matches!(node.kind, NodeKind::Variable | NodeKind::Constant)
                && !nodes.iter().any(|scope| {
                    matches!(
                        scope.kind,
                        NodeKind::Class | NodeKind::Function | NodeKind::Method
                    ) && scope.start_line <= node.start_line
                        && scope.end_line >= node.start_line
                })
        })
        .map(|node| node.name.clone())
        .collect()
}

/// What `nodes` held of a file's pytest fixtures before a change: its
/// top-level functions and its `pytest_plugins` value.
fn note_python_fixture_holders(change: &mut PythonFileChange, nodes: &[Node]) {
    for node in nodes {
        if node.language != Language::Python || node.qualified_name.contains("::") {
            continue;
        }
        if node.kind == NodeKind::Function {
            change.old_functions.insert(node.name.clone());
        }
        if matches!(node.kind, NodeKind::Variable | NodeKind::Constant)
            && node.name == "pytest_plugins"
        {
            change.old_plugins.extend(node.signature.clone());
        }
    }
}

/// The top-level functions of the Python file `file` in the store.
fn python_top_level_functions(store: &Store, file: &str) -> Result<BTreeSet<String>> {
    Ok(store
        .nodes_by_file_path(file)?
        .into_iter()
        .filter(|node| {
            node.language == Language::Python
                && node.kind == NodeKind::Function
                && !node.qualified_name.contains("::")
        })
        .map(|node| node.name)
        .collect())
}

/// Pytest fixture parameters (upstream #2228): a test's parameter is the
/// class its in-reach fixture returns, read from the fixture's body and from
/// the conftests' plugin lists, which no node records. A changed
/// `conftest.py` reaches the tests under its directory with its own
/// functions and those of the modules it pulls in, before or after the
/// change; a changed module a conftest pulls in reaches the tests under that
/// conftest. Every function there with a parameter named like one of those
/// functions has all its reference sites refreshed.
fn note_python_fixture_readers(
    project_root: &Path,
    store: &Store,
    reindexed: &HashSet<String>,
    changed_names: &ChangedNames,
    dependent_sites: &mut BTreeMap<String, BTreeSet<ReferenceSite>>,
    dependent_fallbacks: &mut BTreeSet<String>,
) -> Result<()> {
    use codegraph_resolve::python_globals::{
        conftest_plugged_modules, parameter_names, quoted_module_files,
    };
    let is_conftest = |file: &str| file == "conftest.py" || file.ends_with("/conftest.py");
    let dir_of = |file: &str| {
        file.rsplit_once('/')
            .map_or(String::new(), |(dir, _)| dir.to_string())
    };
    let names_module =
        |file: &str, module: &str| file == module || file.ends_with(&format!("/{module}"));
    // (directory the fixtures reach, the fixture names).
    let mut reaches: Vec<(String, BTreeSet<String>)> = Vec::new();
    let mut files: Option<Vec<String>> = None;
    let mut conftests: Option<Vec<(String, Vec<String>)>> = None;
    for (file, change) in &changed_names.python_files {
        let mut names: BTreeSet<String> = change.old_functions.clone();
        names.extend(python_top_level_functions(store, file)?);
        if is_conftest(file) {
            let mut plugged = BTreeSet::new();
            for statement in &change.statements {
                plugged.extend(conftest_plugged_modules(statement));
            }
            for value in &change.old_plugins {
                plugged.extend(quoted_module_files(value));
            }
            // A stored row outside the root is never read (S1f).
            if is_stored_form(file)
                && let Ok(text) =
                    read_regular_to_string(&project_root.join(file), CONFIG_READ_LIMIT)
            {
                plugged.extend(conftest_plugged_modules(&text));
            }
            if !plugged.is_empty() {
                let all = match &files {
                    Some(all) => all,
                    None => files.insert(
                        store
                            .all_files()?
                            .into_iter()
                            .map(|record| record.path)
                            .collect(),
                    ),
                };
                for path in all {
                    if plugged.iter().any(|module| names_module(path, module)) {
                        names.extend(python_top_level_functions(store, path)?);
                    }
                }
            }
            if !names.is_empty() {
                reaches.push((dir_of(file), names));
            }
            continue;
        }
        // Resolution takes a decorator spelled `fixture` (`@pytest.fixture`,
        // `@fixture` imported from anywhere) as a fixture, never asking what
        // the module imports, so every changed module a conftest pulls in is
        // followed.
        if names.is_empty() {
            continue;
        }
        let pluggers = match &conftests {
            Some(pluggers) => pluggers,
            None => {
                let all = match &files {
                    Some(all) => all,
                    None => files.insert(
                        store
                            .all_files()?
                            .into_iter()
                            .map(|record| record.path)
                            .collect(),
                    ),
                };
                let found = all
                    .iter()
                    .filter(|path| is_conftest(path))
                    .map(|path| {
                        // A stored row outside the root is never read (S1f).
                        let plugged = is_stored_form(path)
                            .then(|| {
                                read_regular_to_string(&project_root.join(path), CONFIG_READ_LIMIT)
                                    .ok()
                            })
                            .flatten()
                            .map(|text| conftest_plugged_modules(&text))
                            .unwrap_or_default();
                        (path.clone(), plugged)
                    })
                    .collect();
                conftests.insert(found)
            }
        };
        for (conftest, plugged) in pluggers {
            if plugged.iter().any(|module| names_module(file, module)) {
                reaches.push((dir_of(conftest), names.clone()));
            }
        }
    }
    if reaches.is_empty() {
        return Ok(());
    }
    let readers: Vec<String> = store
        .python_callable_signatures()?
        .into_iter()
        .filter(|(_, file, signature)| {
            if reindexed.contains(file) {
                return false;
            }
            let parameters = parameter_names(signature);
            reaches.iter().any(|(dir, names)| {
                (dir.is_empty() || file.starts_with(&format!("{dir}/")))
                    && parameters.iter().any(|name| names.contains(name))
            })
        })
        .map(|(id, _, _)| id)
        .collect();
    for found in store.reference_sites_from_nodes(&readers)? {
        merge_dependent_site(dependent_sites, dependent_fallbacks, found);
    }
    Ok(())
}

/// Method values that read through a Python module global (upstream #2291
/// a): its type is read from its module's assignments and from other
/// modules' writes, which no node records. For every changed Python file,
/// the modules it declares or can write a global of are read: the
/// unresolved method values through a global the type can now come from are
/// retried by name, and the resolved ones through any global it had are
/// refreshed by site, in the module and in its importers. So are the calls
/// through such a global in its own module (upstream #2608), resolved or
/// not, at their sites ([`crate::class_heads::python_global_call_sites`]).
#[allow(clippy::too_many_arguments)]
fn note_python_global_readers(
    project_root: &Path,
    store: &Store,
    scope: &ProjectScope,
    reindexed: &HashSet<String>,
    stored_refs: bool,
    changed_names: &mut ChangedNames,
    dependent_sites: &mut BTreeMap<String, BTreeSet<ReferenceSite>>,
    dependent_fallbacks: &mut BTreeSet<String>,
) -> Result<()> {
    use codegraph_resolve::python_globals::{
        imported_module_files, module_globals, names_through_global, reads_through_global,
        typable_module_globals,
    };
    if changed_names.python_files.is_empty() {
        return Ok(());
    }
    let context =
        codegraph_resolve::StoreResolutionContext::new(store, project_root.to_string_lossy())
            .with_max_file_size(scope.options.max_file_size);
    let mut names = BTreeSet::new();
    let mut sites = Vec::new();
    let mut sources: BTreeMap<String, Option<String>> = BTreeMap::new();
    for (file, change) in &changed_names.python_files {
        let mut modules =
            imported_module_files(file, change.statements.iter().map(String::as_str), &context);
        modules.insert(file.clone());
        for module in modules {
            let typable = typable_module_globals(&module, &context);
            let mut globals = typable.clone();
            let mut readers = BTreeSet::new();
            if module == *file {
                globals.extend(module_globals(&module, &context));
                globals.extend(change.old_globals.iter().cloned());
                readers.extend(change.importers.iter().cloned());
            } else {
                readers.extend(
                    store
                        .reference_sites_dependent_on_file(&module)?
                        .into_iter()
                        .map(|site| site.file_path),
                );
            }
            if globals.is_empty() {
                continue;
            }
            readers.extend(python_undotted_importers(store, &module)?);
            if !reindexed.contains(&module) {
                sites.extend(crate::class_heads::python_global_call_sites(
                    store,
                    &module,
                    &typable,
                    stored_refs,
                )?);
            }
            readers.insert(module.clone());
            let readers: Vec<String> = readers
                .into_iter()
                .filter(|reader| !reindexed.contains(reader))
                .collect();
            if readers.is_empty() {
                continue;
            }
            if !typable.is_empty() {
                for reference in store.unresolved_refs_by_files(&readers)? {
                    if reference.is_function_ref
                        && reference.language == Language::Python
                        && names_through_global(&reference.reference_name, &typable)
                    {
                        names.insert(reference.reference_name);
                    }
                }
            }
            for found in store.function_ref_sites_in_files(&readers)? {
                let Some(site) = &found.site else {
                    sites.push(found);
                    continue;
                };
                let source = sources.entry(found.file_path.clone()).or_insert_with(|| {
                    is_stored_form(&found.file_path)
                        .then(|| {
                            read_regular_to_string(
                                &project_root.join(&found.file_path),
                                CONFIG_READ_LIMIT,
                            )
                            .ok()
                        })
                        .flatten()
                });
                let before = source.as_deref().and_then(|source| {
                    let line = source
                        .lines()
                        .nth(usize::try_from(site.line).ok()?.checked_sub(1)?)?;
                    line.get(..usize::try_from(site.col).ok()?)
                });
                if before.is_none_or(|before| reads_through_global(before, &globals)) {
                    sites.push(found);
                }
            }
        }
    }
    changed_names.note_any(names);
    for found in sites {
        if !reindexed.contains(&found.file_path) {
            merge_dependent_site(dependent_sites, dependent_fallbacks, found);
        }
    }
    Ok(())
}

/// Re-extract `relative` from the bytes `sync_one` already read and hashed, so
/// the record, its hash and its symbols all describe one read of the file. The
/// row is stamped `(size, modified_at)`: the stat of that read, or the stamp
/// of a file that could not be read.
fn reextract_into_store(
    store: &mut Store,
    relative: &str,
    scope: &ProjectScope,
    changed_names: &mut ChangedNames,
    ((size, modified_at), source, content_hash): ((i64, i64), &SourceText, String),
) -> Result<()> {
    let result = codegraph_extract::engine::extraction_of(relative, source, &scope.options, |_| {});
    let hash_input = source.hash_input().unwrap_or_default();
    let node_ids = result
        .nodes
        .iter()
        .map(|node| node.id.as_str())
        .collect::<HashSet<_>>();
    let refs = result
        .unresolved_references
        .into_iter()
        .filter(|reference| node_ids.contains(reference.from_node_id.as_str()))
        .collect::<Vec<_>>();
    let file = FileRecord {
        path: relative.to_string(),
        content_hash,
        language: detect_language_of(relative, source, &scope.options.extensions),
        size,
        modified_at,
        indexed_at: now_millis(),
        node_count: result
            .nodes
            .iter()
            .filter(|node| node.file_path == relative)
            .count() as i64,
        errors: result.errors,
        generated: detect_generated_file(relative, &hash_input),
    };

    // A name's resolution outcomes (confidence, chosen target) depend on the set
    // of nodes carrying that name. A node id present before but not after, or
    // vice versa, touches its name; so does a node that keeps its id but changes
    // anything else resolution reads, such as an added `export`
    // (`ChangedNames::note_candidates`). Editing the tail of a file (no line
    // shift for earlier symbols) therefore contributes no names, keeping the
    // re-resolve scope minimal.
    //
    // A PHP node whose id changed only because it moved is the exception
    // (W4-PHP-01): every fact another file's resolution reads of a PHP
    // declaration is in its node or in the `php_heads` rows, which the PHP
    // lane compares, so it changes nothing elsewhere. The edges into this file
    // re-resolve through `reference_sites_dependent_on_file` above, and a
    // reference in another file reads this file's candidates' positions only
    // to order them among themselves (`order_candidates`): its id touches its
    // name only when the order of that name's nodes in this file changed too
    // (upstream likewise pairs a re-indexed file's old and new nodes by
    // identity and keeps the edges whose target only moved,
    // `pairReindexedNodes`). A Dart import node is the other exception
    // (W4-DART-02): no resolution reads one, since a Dart `import`, `export`
    // or `part` links the file its URI names and no name binds an import
    // node, while its URI, when written as a bare file name, names every file
    // of that name (an `import 'internals.dart';` moving one line down
    // re-resolved riverpod's 112 imports of its `internals.dart` files).
    // Other languages read declaration text no node records (a C function's
    // `static`), so their moved nodes still touch.
    let old_nodes = store.nodes_by_file_path(relative)?;
    let mut touched = ChangedNames::default();
    touched.note_node_diff(&old_nodes, &result.nodes);
    crate::ts_typed_dependents::note_gained_methods(
        &mut changed_names.ts_gained,
        relative,
        &old_nodes,
        &result.nodes,
    );
    // The stored nodes stay for the restore check when the comparison
    // touched a name: a framework's nodes are among them, and no
    // re-extraction makes those (W7-19a0).
    changed_names.note_restorable(relative, &old_nodes, &touched);
    changed_names.absorb_node_diff(touched);
    // What a Play action's choice read of this file (W7-19c), a Laravel
    // controller's and a Drupal handler's or hook's (W7-19d), a Rails route
    // target's (W7-19e) and a Vapor route handler's (W7-19g).
    changed_names.play.note(relative, &old_nodes);
    changed_names.laravel.note(relative, &old_nodes);
    changed_names.drupal.note(relative, &old_nodes);
    changed_names.rails.note(relative, &old_nodes);
    changed_names.vapor.note(relative, &old_nodes);
    // What the bridges read of this file's text and methods (W7-21).
    changed_names
        .rn_bridges
        .note(store, relative, &old_nodes, Some((source, &result.nodes)))?;
    // What other files' Java resolution reads of this one's text and
    // packages, before and after (W4-JVM-01).
    changed_names.java.note(
        store,
        relative,
        &old_nodes,
        Some((file.language, source, &result.nodes)),
    )?;
    changed_names.kotlin.note(
        store,
        relative,
        &old_nodes,
        Some((file.language, source, &result.nodes)),
    )?;
    changed_names.scala.note(
        store,
        relative,
        &old_nodes,
        Some((file.language, source, &result.nodes)),
    )?;
    changed_names.csharp.note(
        store,
        relative,
        &old_nodes,
        Some((file.language, source, &result.nodes)),
    )?;
    changed_names.members.note(
        store,
        relative,
        Some((file.language, source, &result.nodes)),
    )?;
    changed_names.cpp_members.note(
        store,
        relative,
        Some((file.language, source, &result.nodes)),
    )?;
    changed_names.ruby.note(
        store,
        relative,
        Some((file.language, source, &result.nodes)),
    )?;
    changed_names.cfml.note(
        store,
        relative,
        &old_nodes,
        Some((file.language, source, &result.nodes)),
    )?;
    changed_names.solidity.note(
        store,
        relative,
        Some((file.language, source, &result.nodes)),
    )?;
    changed_names.swift.note(
        store,
        relative,
        &old_nodes,
        Some((file.language, source, &result.nodes)),
    )?;
    changed_names.objc.note(
        store,
        relative,
        Some((file.language, source, &result.nodes)),
    )?;
    changed_names.go.note(
        store,
        relative,
        &old_nodes,
        Some((file.language, source, &result.nodes)),
    )?;
    changed_names.rust_modules.note(
        store,
        relative,
        Some((file.language, source, &result.nodes)),
    )?;
    changed_names.php.note(
        store,
        relative,
        &old_nodes,
        Some((file.language, source, &result.nodes)),
    )?;
    changed_names.class_heads.note(
        store,
        relative,
        &old_nodes,
        Some((file.language, source, &result.nodes)),
    )?;
    changed_names.terraform.note(
        store,
        relative,
        Some((file.language, source, &result.nodes)),
    )?;
    changed_names.lua.note(
        store,
        relative,
        Some((file.language, source, &result.nodes)),
    )?;
    changed_names.dart.note(
        store,
        relative,
        Some((file.language, source, &result.nodes)),
    )?;
    changed_names
        .dart_libraries
        .note(store, relative, Some((file.language, source)))?;
    // An R call of a base function's name skips a data binding of it unless
    // the binding's line holds a function (upstream #2239), and that line is
    // read from source, which no node records: a changed R file touches the
    // names it binds that way, before the change and after it (W4-R-01).
    changed_names.note_all(
        codegraph_resolve::r_scope::r_base_bindings(&old_nodes)
            .chain(codegraph_resolve::r_scope::r_base_bindings(&result.nodes))
            .collect::<Vec<_>>(),
    );
    // No name in another file resolves into a minified script (upstream
    // #2204), and that verdict is read from the script's text: a script that
    // was or is generated can flip it with every node where it was, so all of
    // its names are touched and the refs naming them resolve afresh.
    let stored = store.file_by_path(relative)?;
    // W7-31 (OD-B72): lane B fires for an edited module only when its facts
    // moved (its import statements or module-level value declarations), or
    // when it had no row.
    if crate::binding_facts::is_lane_language(relative, file.language)
        || stored
            .as_ref()
            .is_some_and(|stored| crate::binding_facts::is_lane_language(relative, stored.language))
    {
        let row = crate::binding_facts::row_of(
            relative,
            file.language,
            source,
            &result.nodes,
            &result.edges,
        );
        if !changed_names.binding_rows.note(store, relative, row)?
            && let Some(quiet) = changed_names.bindings.remove(relative)
        {
            changed_names
                .quiet_bindings
                .insert(relative.to_string(), quiet);
        }
    }
    let was_generated = stored.as_ref().is_some_and(|stored| stored.generated);
    // A JavaScript-family module's surface is read from its text, which is
    // gone after this (W4a-F3): keep the row it had and the surface it has.
    if codegraph_resolve::module_surface::has_module_surface(relative, file.language)
        || stored.as_ref().is_some_and(|stored| {
            codegraph_resolve::module_surface::has_module_surface(relative, stored.language)
        })
    {
        let change = changed_names
            .js_surfaces
            .entry(relative.to_string())
            .or_default();
        change.old = crate::module_surfaces::old_row(store, relative)?;
        change.new = crate::module_surfaces::surface_of(relative, file.language, source);
        change.note_nodes(old_nodes.iter().chain(&result.nodes));
        change.note_default_answers(&old_nodes, &result.nodes);
    }
    if is_minifiable_script(relative) && (was_generated || file.generated) {
        changed_names.note_all(
            old_nodes
                .iter()
                .chain(&result.nodes)
                .map(|node| node.name.clone()),
        );
    }
    // A C# extension method is reached through the `this` type and the
    // namespace its declaration reads (W3-05c), which no node records: a file
    // that declares one touches its method names, so the calls naming them
    // resolve afresh.
    if file.language == Language::CSharp && declares_csharp_extension_method(&hash_input) {
        changed_names.note_all(
            old_nodes
                .iter()
                .chain(&result.nodes)
                .filter(|node| node.kind == NodeKind::Method)
                .map(|node| node.name.clone()),
        );
    }
    for node in &result.nodes {
        if matches!(node.kind, NodeKind::Namespace | NodeKind::Module) {
            changed_names
                .module_names
                .insert(node.qualified_name.clone());
            changed_names.module_names.insert(node.name.clone());
        }
    }
    let (before, after) = (
        python_import_statements(&old_nodes),
        python_import_statements(&result.nodes),
    );
    changed_names.python_imports.extend(
        before
            .symmetric_difference(&after)
            .map(|statement| (relative.to_string(), statement.clone())),
    );
    note_python_package_bindings(changed_names, relative, &old_nodes, &result.nodes);
    if file.language == Language::Python
        || old_nodes
            .iter()
            .any(|node| node.language == Language::Python)
    {
        let change = changed_names
            .python_files
            .entry(relative.to_string())
            .or_default();
        change.old_globals.extend(python_module_globals(&old_nodes));
        change.statements.extend(before.union(&after).cloned());
        note_python_fixture_holders(change, &old_nodes);
    }

    delete_unresolved_refs_by_file(store, relative)?;
    store.delete_file_record(relative)?;
    store.upsert_nodes(&result.nodes)?;
    store.insert_edges(&result.edges)?;
    store.insert_unresolved_refs(&refs)?;
    store.upsert_file(&file)?;
    Ok(())
}

/// The names a sync's changed files touched, which the resolution of refs in
/// the files it did not reindex depends on.
#[derive(Debug, Default)]
struct ChangedNames {
    /// Every touched name: a node of it arrived, left, changed id (a move
    /// included), or changed anything else resolution reads. Cross-file edges to
    /// such a name are re-resolved, and so are the unresolved refs naming it.
    any: HashSet<String>,
    /// The touched names whose candidates changed as a ref outside their file
    /// sees them: a node arrived, left, or changed anything but its position.
    /// Only these can move an edge whose source and target share an unchanged
    /// file, so only these re-resolve such edges; a line shift elsewhere does not.
    candidates: HashSet<String>,
    /// The files this sync added: a parked import may name one (#2392).
    added_files: BTreeSet<String>,
    /// The files that came, went or changed language, with their language
    /// before and after: which files a control file's readers start from
    /// (W5-06).
    membership: Vec<crate::control_inputs::MembershipChange>,
    /// The qualified names (`util::double/1`, `app.CommonMapper::userColumns`)
    /// of every node whose name a changed candidate touched, on both sides of
    /// the change, and of a removed file's nodes. A reference written
    /// qualified waits under that whole name; its tail retry skips a tail
    /// more than the ceiling share, the whole-name lookup does not (W5-05).
    qualified: BTreeSet<String>,
    /// The files whose import of an edited module holds a binding the import
    /// did not resolve, read before the module's old nodes went (#2450):
    /// the edit may give the module what the binding imports under another
    /// name, which no name lookup finds.
    binding_importers: BTreeSet<String>,
    /// The import-binding sites other files of lane B's languages hold into
    /// each module this sync re-extracted or removed, or the surface lane
    /// re-resolves whole, by module and then importer, read while the
    /// module's nodes are there (W7-31): the references written through such
    /// a binding go back with it. A re-extracted module whose facts did not
    /// move is dropped again (OD-B72).
    bindings: BTreeMap<String, BTreeMap<String, BTreeSet<ReferenceSite>>>,
    /// The bindings of the re-extracted modules whose facts did not move,
    /// set aside: they fire after all when the surface lane walked, since
    /// what such a module's imports resolve to can move through a barrel
    /// they name, and the surface lane re-resolves no re-extracted file
    /// (OD-B72).
    quiet_bindings: BTreeMap<String, BTreeMap<String, BTreeSet<ReferenceSite>>>,
    /// The binding-facts rows of the files this sync rewrote (OD-B72).
    binding_rows: crate::binding_facts::RowChanges,
    /// The TS/JS methods each re-extracted file's classes gained, by name
    /// (B-TS3).
    ts_gained: BTreeMap<String, BTreeSet<String>>,
    /// The namespaces and modules the changed files declare, which a parked
    /// import may name whole (`using Foo.Bar`, `import com.z.*`).
    module_names: HashSet<String>,
    /// The Python import statements that came or went, by file: a package
    /// re-exports what they bind (upstream #2247), so the names they can
    /// carry are touched once the store holds the new files.
    python_imports: BTreeSet<(String, String)>,
    /// What each changed Python file held before the change, for the module
    /// globals it declares or can write (upstream #2291 a).
    python_files: BTreeMap<String, PythonFileChange>,
    /// The submodule files whose importers a changed package's bindings
    /// move ([`note_python_package_bindings`]).
    python_package_submodules: BTreeSet<String>,
    /// What each changed JavaScript-family file's module surface was and is
    /// (W4a-F3).
    js_surfaces: BTreeMap<String, crate::module_surfaces::SurfaceChange>,
    /// The files this sync removed.
    removed_files: BTreeSet<String>,
    /// The tracked files whose file node came or went as the sync
    /// re-extracted them: a file over `max_file_size` is recorded without
    /// nodes, so crossing the limit adds or removes its file node while the
    /// file stays tracked. The Rust module rule reads them (W7-19h), and the
    /// import retries take them as they take an added file (W7-27).
    file_nodes_changed: BTreeSet<String>,
    /// Whether this sync already withdrew the surface version marker, as it
    /// does before its first mutation and restores once everything persisted.
    surface_dirty: bool,
    /// The route nodes a navigation router may bind a call to, read before
    /// this sync's first mutation (W7-23b's N1, upstream #2425's
    /// `routesBefore`): the routes after the change are compared with them.
    /// `None` while the sync changed nothing.
    routes_before: Option<Vec<Node>>,
    /// What the changed C/C++ files held that resolution in other files reads
    /// (W4-CPP-04).
    cpp: crate::cpp_dependents::CppChanges,
    /// What the changed Java, Kotlin and Scala files held that Java
    /// resolution in other files reads: heads and packages (W4-JVM-01).
    java: crate::java_heads::JavaChanges,
    /// What the changed files held that Kotlin resolution in other files
    /// reads: surfaces and class names (W4-JVM-03).
    kotlin: crate::kotlin_surfaces::KotlinChanges,
    /// What the changed files held that Scala resolution in other files
    /// reads: heads, package objects and text facts (W4-SC-01).
    scala: crate::scala_surfaces::ScalaChanges,
    /// What the changed files held that C# resolution in other files reads:
    /// `global using`s, heads and owners (W4-CS-01).
    csharp: crate::csharp_surfaces::CsharpChanges,
    /// What the changed files held that member-type inference in other
    /// files reads: class heads and member lines (W4-CS-03).
    members: crate::member_surfaces::MemberChanges,
    /// What the changed C/C++ files held that typing a receiver in other
    /// files reads of their text: written return types.
    cpp_members: crate::cpp_member_rows::CppMemberChanges,
    /// What the changed files held that a bare Ruby call in other files
    /// reads: class and module heads and mixins (W4-RB-01).
    ruby: crate::ruby_heads::RubyChanges,
    /// What the changed files held that a bare CFML call in other files
    /// reads: component classes and `extends` (W4-CF-01).
    cfml: crate::cfml_heads::CfmlChanges,
    /// What the changed files held that a bare Solidity call in other files
    /// reads: their types and `is` clauses (W4-SOL-01).
    solidity: crate::solidity_heads::SolidityChanges,
    swift: crate::swift_heads::SwiftChanges,
    /// What the changed files held that an Objective-C message in other
    /// files reads: class heads and property types (W4-SW-04).
    objc: crate::objc_heads::ObjcChanges,
    /// What the changed files held that a Go call in other files reads:
    /// type declarations' embeddings and field types (W4-GO-01).
    go: crate::go_heads::GoChanges,
    /// What the changed files held that a Play action's choice reads: class
    /// names and the names and languages of methods and functions (W7-19c).
    play: crate::play_routes::PlayChanges,
    /// What the changed files held that a Laravel controller's choice reads:
    /// class names and method names (W7-19d).
    laravel: crate::laravel_routes::LaravelChanges,
    /// What the changed files held that a Drupal handler's or hook's choice
    /// reads: class and method names, and hook functions (W7-19d).
    drupal: crate::drupal_refs::DrupalChanges,
    /// What the changed files held that a Rails route target's choice reads:
    /// Ruby class names and the names of methods and functions (W7-19e).
    rails: crate::rails_routes::RailsChanges,
    /// What the changed files held that a Vapor route handler's choice
    /// reads: the names of Swift methods and functions (W7-19g).
    vapor: crate::vapor_routes::VaporChanges,
    /// What the changed files held that the React Native, Expo and
    /// Swift-Objective-C bridges read: their bridge facts, and their
    /// Objective-C and JVM methods (W7-21).
    rn_bridges: crate::rn_bridges::BridgeChanges,
    /// The Rust type, trait and alias names that came, went or changed: a
    /// CamelCase path receiver of such a name is the project's or an outside
    /// type by it (W4-RS-03).
    rust_receiver_types: BTreeSet<String>,
    /// What the changed files held that a Rust name in other files reads of
    /// their module structure: `use`s, `mod`s, inline modules (upstream
    /// #3014).
    rust_modules: crate::rust_modules::RustModuleChanges,
    /// What the changed files held that a PHP call in other files reads:
    /// class, trait, interface and enum heads (W4-PHP-01).
    php: crate::php_heads::PhpChanges,
    /// What the changed files' type declarations' heads were and are, for a
    /// walk from a class name (W5-07).
    class_heads: crate::class_heads::ClassHeadChanges,
    /// What the changed Terraform files declared that a module bridge reads
    /// (W7-24 cost, OD-B73).
    terraform: crate::terraform_wiring::WiringChanges,
    /// What the changed files held that a Lua call in other files reads:
    /// their locals and module surface (W4-LUA-01).
    lua: crate::lua_modules::LuaChanges,
    /// What the changed files held that a bare Dart call in other files
    /// reads: their types' heads (W4-DART-01).
    dart: crate::dart_heads::DartChanges,
    /// What the changed files held that a Dart name or import in other files
    /// reads: their directives (W4-DART-02).
    dart_libraries: crate::dart_libraries::DartLibraryChanges,
    /// Whether every name this sync touched may be a name of stored nodes its
    /// framework passes put back as they were (W7-19a0): a name is touched
    /// either by a changed file's node comparison or through
    /// [`Self::note_all`] and [`Self::note_any`], which stop the check.
    restored: RestoreCheck,
}

/// What a sync keeps to tell, once its framework passes have run, whether the
/// names it touched were touched only by framework nodes a re-extraction left
/// out and the passes put back as they were
/// ([`ChangedNames::only_restored_nodes_touched`]).
#[derive(Debug, Default)]
struct RestoreCheck {
    /// The stored nodes of each changed file whose node comparison touched a
    /// name, from before the change, by file.
    files: BTreeMap<String, Vec<Node>>,
    /// How many nodes `files` holds, at most [`RESTORE_CHECK_NODE_LIMIT`].
    nodes: usize,
    /// Set once the sync touched a name some other way, would keep more nodes
    /// than the limit, or had a framework pass change a node outside `files`:
    /// its retry by name then runs as it always does.
    abandoned: bool,
}

impl RestoreCheck {
    fn abandon(&mut self) {
        self.abandoned = true;
        self.files.clear();
        self.nodes = 0;
    }
}

/// How many stored nodes a sync keeps for its restore check. The check saves
/// one pass over the parked references, which a sync of a few files notices; a
/// larger sync retries by name rather than hold its files' old nodes.
const RESTORE_CHECK_NODE_LIMIT: usize = 10_000;

/// Whether `a` and `b` are the same node but for when each was written.
fn same_but_timestamp(a: &Node, b: &Node) -> bool {
    let mut a = a.clone();
    a.updated_at = b.updated_at;
    a == *b
}

/// What a changed Python file held before the change. A module global's
/// type is read from its module's assignments and other modules' writes,
/// which no node records, so the method values reading through it are
/// re-resolved from here.
#[derive(Debug, Default)]
struct PythonFileChange {
    /// Its module globals before the change.
    old_globals: BTreeSet<String>,
    /// Its import statements before and after: the modules whose globals it
    /// can write.
    statements: BTreeSet<String>,
    /// The files whose resolved references reached into it before the
    /// change (they are gone with its nodes by the time sync reads them).
    importers: BTreeSet<String>,
    /// Its top-level functions before the change: the pytest fixtures it
    /// could define.
    old_functions: BTreeSet<String>,
    /// What its `pytest_plugins` held before the change.
    old_plugins: Vec<String>,
}

/// How many parked imports one retry key may wake (upstream's per-name ceiling).
const IMPORT_RETRY_CEILING: usize = 500;

impl ChangedNames {
    /// Withdraw the module-surface version marker before this sync's first
    /// mutation: a sync that fails after it leaves the marker absent, and the
    /// next sync reconciles every JavaScript-family file (W4a-F3).
    fn begin_mutation(&mut self, store: &Store) -> Result<()> {
        if !self.surface_dirty {
            // Read before anything changes, whatever the frameworks are:
            // they are detected only once the changed files are written.
            self.routes_before = Some(crate::navigation::route_snapshot(store)?);
            store.delete_project_metadata(codegraph_resolve::module_surface::VERSION_KEY)?;
            crate::cpp_dependents::withdraw_marker(store)?;
            crate::java_heads::withdraw_marker(store)?;
            crate::kotlin_surfaces::withdraw_marker(store)?;
            crate::scala_surfaces::withdraw_marker(store)?;
            crate::csharp_surfaces::withdraw_marker(store)?;
            crate::member_surfaces::withdraw_marker(store)?;
            crate::ruby_heads::withdraw_marker(store)?;
            crate::cfml_heads::withdraw_marker(store)?;
            crate::solidity_heads::withdraw_marker(store)?;
            crate::shopify_themes::withdraw_marker(store)?;
            crate::swift_heads::withdraw_marker(store)?;
            crate::objc_heads::withdraw_marker(store)?;
            crate::go_heads::withdraw_marker(store)?;
            crate::rust_receivers::withdraw_marker(store)?;
            crate::rust_modules::withdraw_marker(store)?;
            crate::php_heads::withdraw_marker(store)?;
            crate::class_heads::withdraw_marker(store)?;
            crate::terraform_wiring::withdraw_marker(store)?;
            crate::control_inputs::withdraw_marker(store)?;
            crate::case_folded::withdraw_marker(store)?;
            crate::lua_modules::withdraw_marker(store)?;
            crate::r_bindings::withdraw_marker(store)?;
            crate::play_routes::withdraw_marker(store)?;
            crate::laravel_routes::withdraw_marker(store)?;
            crate::drupal_refs::withdraw_marker(store)?;
            crate::rails_routes::withdraw_marker(store)?;
            crate::vapor_routes::withdraw_marker(store)?;
            crate::rn_bridges::withdraw_marker(store)?;
            crate::rust_crate_roots::withdraw_marker(store)?;
            crate::dart_heads::withdraw_marker(store)?;
            crate::dart_libraries::withdraw_marker(store)?;
            crate::resolved_refs::withdraw_marker(store)?;
            codegraph_resolve::synthesis::withdraw_marker(store)?;
            self.surface_dirty = true;
        }
        Ok(())
    }

    /// Record the import bindings other files of lane B's languages hold
    /// into `relative` (W7-31), while its nodes are still there. A binding
    /// edge with no coordinates already sent its importer whole (the
    /// dependents of `relative` hold the same edge).
    fn note_bindings(&mut self, store: &Store, relative: &str) -> Result<()> {
        for (found, language) in store.import_binding_sites_into_file(relative)? {
            if !crate::binding_facts::is_lane_language(&found.file_path, language) {
                continue;
            }
            if let Some(site) = found.site {
                self.bindings
                    .entry(relative.to_string())
                    .or_default()
                    .entry(found.file_path)
                    .or_default()
                    .insert(site);
            }
        }
        Ok(())
    }

    /// What an import of an added file, or of a tracked one whose file node
    /// came or went (W7-27), can be written as, and the namespaces and
    /// modules the changed files declare (upstream #2392).
    fn import_retry_keys(&self) -> (Vec<String>, Vec<String>) {
        let mut path_keys = BTreeSet::new();
        for file in self.added_files.iter().chain(&self.file_nodes_changed) {
            path_keys.extend(codegraph_store::import_path_keys(file));
        }
        let mut names: Vec<String> = self.module_names.iter().cloned().collect();
        names.sort_unstable();
        (path_keys.into_iter().collect(), names)
    }

    /// The qualified names of `nodes` a qualified reference can be written
    /// as: those with a `::`.
    fn note_qualified<'a>(&mut self, nodes: impl IntoIterator<Item = &'a Node>) {
        self.qualified.extend(
            nodes
                .into_iter()
                .filter(|node| node.qualified_name.contains("::"))
                .map(|node| node.qualified_name.clone()),
        );
    }

    /// Every node of a file left the index: all its names are touched.
    fn note_removed(&mut self, names: HashSet<String>) {
        self.note_all(names);
    }

    /// Touch every one of `names`, as a ref outside their file may now see
    /// them differently.
    fn note_all(&mut self, names: impl IntoIterator<Item = String>) {
        for name in names {
            self.restored.abandon();
            self.candidates.insert(name.clone());
            self.any.insert(name);
        }
    }

    /// Stop the restore check: this sync retries by name as it always does.
    fn abandon_restore_check(&mut self) {
        self.restored.abandon();
    }

    /// Touch `names` for the name lane alone: what a name reaches moved
    /// though no node of it changed (a Python re-export, a module global's
    /// readers).
    fn note_any(&mut self, names: impl IntoIterator<Item = String>) {
        for name in names {
            self.restored.abandon();
            self.any.insert(name);
        }
    }

    /// Touch the names whose nodes differ between a file's stored nodes
    /// (`before`) and the ones its re-extraction made (`after`), the
    /// comparison `reextract_into_store` describes: an id that came or went
    /// touches its name, unless only a PHP node or a Dart import moved and
    /// the order of that name's nodes held, and [`Self::note_candidates`]
    /// adds the names whose candidates changed.
    fn note_node_diff(&mut self, before: &[Node], after: &[Node]) {
        let old_ids: HashSet<(&str, &str)> = before
            .iter()
            .map(|node| (node.id.as_str(), node.name.as_str()))
            .collect();
        let new_ids: HashSet<(&str, &str)> = after
            .iter()
            .map(|node| (node.id.as_str(), node.name.as_str()))
            .collect();
        let order_before = positioned_candidate_keys(before);
        let order_after = positioned_candidate_keys(after);
        let touched_when_moved: HashSet<&str> = before
            .iter()
            .chain(after)
            .filter(|node| {
                node.language != Language::Php
                    && !(node.language == Language::Dart && node.kind == NodeKind::Import)
            })
            .map(|node| node.name.as_str())
            .collect();
        for (_, name) in old_ids.symmetric_difference(&new_ids) {
            if touched_when_moved.contains(*name)
                || order_before.get(*name) != order_after.get(*name)
            {
                self.any.insert((*name).to_string());
            }
        }
        self.note_candidates(before, after);
    }

    /// Whether [`Self::note_node_diff`] touched nothing.
    fn touches_nothing(&self) -> bool {
        self.any.is_empty()
            && self.candidates.is_empty()
            && self.qualified.is_empty()
            && self.rust_receiver_types.is_empty()
    }

    /// What one file's [`Self::note_node_diff`] touched, added to this sync's.
    fn absorb_node_diff(&mut self, touched: ChangedNames) {
        self.any.extend(touched.any);
        self.candidates.extend(touched.candidates);
        self.qualified.extend(touched.qualified);
        self.rust_receiver_types.extend(touched.rust_receiver_types);
    }

    /// Keep `file`'s stored nodes (`before`) for the restore check when its
    /// node comparison (`touched`) touched a name.
    fn note_restorable(&mut self, file: &str, before: &[Node], touched: &ChangedNames) {
        if self.restored.abandoned || touched.touches_nothing() {
            return;
        }
        if self.restored.files.contains_key(file)
            || self.restored.nodes + before.len() > RESTORE_CHECK_NODE_LIMIT
        {
            self.restored.abandon();
            return;
        }
        self.restored.nodes += before.len();
        self.restored
            .files
            .insert(file.to_string(), before.to_vec());
    }

    /// The framework extraction of the changed files made nodes in `files`:
    /// one in a file the check does not keep is a node no comparison saw.
    fn note_framework_node_files(&mut self, files: &BTreeSet<String>) {
        if files
            .iter()
            .any(|file| !self.restored.files.contains_key(file))
        {
            self.restored.abandon();
        }
    }

    /// `updates` are what the post-extract passes are about to write: one
    /// that changes a stored node outside the files the check keeps changes a
    /// node no comparison saw.
    fn note_post_extract_updates(&mut self, store: &Store, updates: &[Node]) -> Result<()> {
        if self.restored.abandoned {
            return Ok(());
        }
        let outside: Vec<&Node> = updates
            .iter()
            .filter(|node| !self.restored.files.contains_key(&node.file_path))
            .collect();
        if outside.is_empty() {
            return Ok(());
        }
        let ids: Vec<String> = outside.iter().map(|node| node.id.clone()).collect();
        let stored = store.nodes_by_ids(&ids)?;
        if outside.iter().any(|update| {
            stored
                .get(&update.id)
                .is_none_or(|node| !same_but_timestamp(node, update))
        }) {
            self.restored.abandon();
        }
        Ok(())
    }

    /// Whether every name this sync touched is one its framework passes made
    /// moot (W7-19a0): only node comparisons touched names, no pass changed a
    /// node outside the files they compared, and each of those files' nodes,
    /// read back now, touch nothing against its stored ones. The store's
    /// nodes are then what they were before the sync, so a retry by those
    /// names would wake references whose candidates are what they were.
    fn only_restored_nodes_touched(&self, store: &Store) -> Result<bool> {
        if self.restored.abandoned {
            return Ok(false);
        }
        for (file, before) in &self.restored.files {
            let after = store.nodes_by_file_path(file)?;
            let mut touched = ChangedNames::default();
            touched.note_node_diff(before, &after);
            if !touched.touches_nothing() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Record each name whose nodes differ between `before` and `after` as a ref
    /// outside the file sees them, comparing the two sides as multisets of
    /// [`candidate_key`]s, each with what scopes its node ([`ScopeHolders`])
    /// and, for a Java type, whether its owner is a type
    /// ([`ScopeHolders::owner_is_type`]).
    fn note_candidates(&mut self, before: &[Node], after: &[Node]) {
        // No resolution reads a Dart import node (W4-DART-02; see
        // `reextract_into_store`): an edited directive touches nothing by its
        // URI.
        let candidate =
            |node: &&Node| !(node.language == Language::Dart && node.kind == NodeKind::Import);
        type Keyed = Vec<(String, Holders, Option<bool>)>;
        let mut keys: BTreeMap<&str, (Keyed, Keyed)> = BTreeMap::new();
        let holders = ScopeHolders::new(before);
        for node in before.iter().filter(candidate) {
            keys.entry(&node.name).or_default().0.push((
                candidate_key(node),
                holders.around(node),
                holders.owner_is_type(node),
            ));
        }
        let holders = ScopeHolders::new(after);
        for node in after.iter().filter(candidate) {
            keys.entry(&node.name).or_default().1.push((
                candidate_key(node),
                holders.around(node),
                holders.owner_is_type(node),
            ));
        }
        let mut touched: HashSet<&str> = HashSet::new();
        for (name, (mut old, mut new)) in keys {
            old.sort_unstable();
            new.sort_unstable();
            if old != new {
                touched.insert(name);
                self.any.insert(name.to_string());
                self.candidates.insert(name.to_string());
            }
        }
        // A candidate's key holds its qualified name, which its id does not:
        // a mapper namespace or an Erlang `-module` renamed in place moves
        // the name a qualified reference waits under, though no id changes.
        let moved: Vec<&Node> = before
            .iter()
            .chain(after)
            .filter(|node| candidate(node) && touched.contains(node.name.as_str()))
            .collect();
        self.note_qualified(moved);
        for node in before.iter().chain(after) {
            if crate::rust_receivers::is_receiver_type(node) && touched.contains(node.name.as_str())
            {
                self.rust_receiver_types.insert(node.name.clone());
            }
        }
        // A bare Erlang call is written with its arity (`do_get/3`, upstream
        // #1610) and waits for it under that name, which no node carries: a
        // function that came, went or changed touches it, so a call parked
        // until the module it imports from, or a header, declares the
        // function is retried however many share its name (W4-ERL-01).
        for node in before.iter().chain(after) {
            if node.language == Language::Erlang
                && node.kind == NodeKind::Function
                && touched.contains(node.name.as_str())
                && let Some(written) = node.qualified_name.rsplit("::").next()
                && written.len() > node.name.len()
                && written.starts_with(node.name.as_str())
                && written[node.name.len()..].starts_with('/')
            {
                self.any.insert(written.to_string());
                self.candidates.insert(written.to_string());
            }
        }
        // A Rust variant path reaches an enum only while it declares the
        // variant (upstream #2354), which no enum node records: a variant that
        // came, went or changed touches its enum's name.
        for node in before.iter().chain(after) {
            if node.language == Language::Rust
                && node.kind == NodeKind::EnumMember
                && touched.contains(node.name.as_str())
                && let Some((owner, _)) = node.qualified_name.rsplit_once("::")
            {
                let owner = owner.rsplit("::").next().unwrap_or(owner).to_string();
                self.any.insert(owner.clone());
                self.candidates.insert(owner);
            }
        }
    }
}

/// How many steps out through a node's qualified name the nearest function
/// or method of its file whose lines hold it sits, and the nearest Java
/// field or constant or Kotlin or Scala field, constant or variable: what
/// `candidate_scope` (`codegraph-resolve`) reads to keep a node from a ref in
/// another file, which no [`candidate_key`] records. A class a property's
/// initializer declares keeps its key when a type of the same name takes
/// its lines (`static Runnable built = () -> { class L {} }` →
/// `static class built { class L {} }`), and only this pair moves.
type Holders = (Option<usize>, Option<usize>);

/// One file's functions, methods and JVM properties by qualified name, and
/// its nodes but namespaces and files by qualified name.
struct ScopeHolders<'a> {
    by_qualified: HashMap<&'a str, Vec<&'a Node>>,
    named: HashMap<&'a str, Vec<&'a Node>>,
}

impl<'a> ScopeHolders<'a> {
    fn new(nodes: &'a [Node]) -> Self {
        let mut by_qualified: HashMap<&str, Vec<&Node>> = HashMap::new();
        let mut named: HashMap<&str, Vec<&Node>> = HashMap::new();
        for node in nodes {
            if is_callable(node) || is_jvm_property(node) {
                by_qualified
                    .entry(node.qualified_name.as_str())
                    .or_default()
                    .push(node);
            }
            if !matches!(node.kind, NodeKind::Namespace | NodeKind::File) {
                named
                    .entry(node.qualified_name.as_str())
                    .or_default()
                    .push(node);
            }
        }
        Self {
            by_qualified,
            named,
        }
    }

    /// For a Java class, interface or enum, whether the node of its owner's
    /// qualified name that owns it is a Java type, chosen as `owner_in_file`
    /// (`codegraph-resolve`) chooses: the one whose span, lines and columns,
    /// holds it, a Java type first; with none, a Java type of that name, else
    /// the first by line. Whether a bare name reaches a Java type nested in
    /// its file turns on this alone, which neither its [`candidate_key`] nor
    /// its [`Holders`] records: a class moving at its line between an enum
    /// constant's body and a nested type of the constant's name
    /// (`built { class L { } }, X; interface built { }` →
    /// `built { }, X; interface built { class L { } }`) changes only this.
    fn owner_is_type(&self, node: &Node) -> Option<bool> {
        if node.language != Language::Java || !is_java_type(node) {
            return None;
        }
        let (owner, _) = node.qualified_name.rsplit_once("::")?;
        let holds = |holder: &Node| {
            (holder.start_line, holder.start_column) <= (node.start_line, node.start_column)
                && (node.end_line, node.end_column) <= (holder.end_line, holder.end_column)
        };
        self.named
            .get(owner)?
            .iter()
            .min_by(|a, b| {
                (!holds(a), !is_java_type(a), a.start_line, &a.id).cmp(&(
                    !holds(b),
                    !is_java_type(b),
                    b.start_line,
                    &b.id,
                ))
            })
            .map(|owner| is_java_type(owner))
    }

    /// The [`Holders`] of `node`, walking out through its qualified name as
    /// `lexical_scope_of` and `property_scope_of` do.
    fn around(&self, node: &Node) -> Holders {
        let (mut callable, mut property) = (None, None);
        let mut qualified = node.qualified_name.as_str();
        let mut steps = 0;
        while let Some((up, _)) = qualified.rsplit_once("::") {
            qualified = up;
            steps += 1;
            for holder in self.by_qualified.get(qualified).into_iter().flatten() {
                if holder.start_line <= node.start_line && holder.end_line >= node.end_line {
                    if is_callable(holder) {
                        callable.get_or_insert(steps);
                    } else {
                        property.get_or_insert(steps);
                    }
                }
            }
            if callable.is_some() && property.is_some() {
                break;
            }
        }
        (callable, property)
    }
}

fn is_callable(node: &Node) -> bool {
    matches!(node.kind, NodeKind::Function | NodeKind::Method)
}

/// A Java class, interface or enum, as `is_java_type_kind`
/// (`codegraph-resolve`) reads its kind.
fn is_java_type(node: &Node) -> bool {
    matches!(
        node.kind,
        NodeKind::Class | NodeKind::Interface | NodeKind::Enum
    )
}

/// A JVM declaration whose initializer the extractor walks with it on the
/// stack, as `is_jvm_property` (`codegraph-resolve`) reads it.
fn is_jvm_property(node: &Node) -> bool {
    match node.language {
        Language::Java => matches!(node.kind, NodeKind::Field | NodeKind::Constant),
        Language::Kotlin | Language::Scala => matches!(
            node.kind,
            NodeKind::Field | NodeKind::Constant | NodeKind::Variable
        ),
        _ => false,
    }
}

/// Whether C# `source` may declare an extension method: a parameter list
/// that opens with a `this` parameter, attributes allowed before it
/// (`IsEnum(this Type type)`). Over-approximates (`if (this is X)`), which
/// only re-resolves more references.
fn declares_csharp_extension_method(source: &str) -> bool {
    source.match_indices("this").any(|(at, _)| {
        if !source[at + 4..].starts_with(char::is_whitespace) {
            return false;
        }
        let mut before = source[..at].trim_end();
        while let Some(rest) = before.strip_suffix(']') {
            let Some(open) = rest.rfind('[') else {
                return false;
            };
            before = rest[..open].trim_end();
        }
        before.ends_with('(')
    })
}

/// Each name's [`candidate_key`]s among `nodes`, in the order of the nodes'
/// positions: what a ref in another file sees of them, ordered as
/// `order_candidates` orders one file's candidates.
fn positioned_candidate_keys(nodes: &[Node]) -> BTreeMap<&str, Vec<String>> {
    let mut by_name: BTreeMap<&str, Vec<(i64, i64, String)>> = BTreeMap::new();
    for node in nodes {
        by_name.entry(node.name.as_str()).or_default().push((
            node.start_line,
            node.start_column,
            candidate_key(node),
        ));
    }
    by_name
        .into_iter()
        .map(|(name, mut keyed)| {
            keyed.sort();
            (name, keyed.into_iter().map(|(_, _, key)| key).collect())
        })
        .collect()
}

/// A node as a ref in ANOTHER file sees it during resolution: every field but
/// its id, its position and its timestamp. Two nodes with equal keys are
/// interchangeable candidates for such a ref wherever they sit in their own
/// file but for what holds them. For a ref in another file, name matching
/// reads a candidate's position only to find the nodes of the candidate's
/// file that hold it: the nearest function, method or JVM property whose
/// lines hold it, which can scope it ([`Holders`], which
/// [`ChangedNames::note_candidates`] reads apart), and, for a nested Java
/// type, the node of its owner's qualified name whose span, lines and
/// columns, holds it, which decides whether it is nested (`owner_in_file`,
/// `codegraph-resolve`): a same-named type that opens on its line after it
/// (`built { class L { } }, X; interface built { }`) does not hold it. Which
/// same-named node comes first is never read. A class moving at its line
/// between an enum constant's body and such a type moves neither key nor
/// [`Holders`], only whether its owner is a type, which
/// [`ScopeHolders::owner_is_type`] records apart. A node that cannot be
/// serialized keys by its id, so a move still counts as a change.
pub(crate) fn candidate_key(node: &Node) -> String {
    let mut key = node.clone();
    key.id.clear();
    key.start_line = 0;
    key.end_line = 0;
    key.start_column = 0;
    key.end_column = 0;
    key.updated_at = 0;
    serde_json::to_string(&key).unwrap_or_else(|_| format!("unserializable:{}", node.id))
}

fn node_names_in_file(store: &Store, relative: &str) -> Result<HashSet<String>> {
    Ok(store
        .nodes_by_file_path(relative)?
        .into_iter()
        .map(|node| node.name)
        .collect())
}

fn delete_unresolved_refs_by_file(store: &Store, relative: &str) -> rusqlite::Result<usize> {
    // The references resolution kept go with the ones it did not (W5-09e).
    store
        .connection()
        .execute("DELETE FROM resolved_refs WHERE file_path = ?", [relative])?;
    store.connection().execute(
        "DELETE FROM unresolved_refs WHERE file_path = ?",
        [relative],
    )
}

pub(crate) fn modified_millis(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or_else(now_millis)
}

pub(crate) fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or_default()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(1);

    thread_local! {
        /// Fail the next sync after its mutations, before resolution.
        pub(crate) static FAIL_BEFORE_RESOLUTION: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
        /// Fail the next sync that recomputes synthesis once every other
        /// write is done, before the stage.
        pub(crate) static FAIL_BEFORE_SYNTHESIS: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
        /// Fail the next sync that recomputes synthesis once the stage has
        /// replaced the edges, before the marker goes back.
        pub(crate) static FAIL_BEFORE_SYNTHESIS_MARKER: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
        /// The change log's cap for the syncs of this thread, in place of
        /// the default (W9-00 row 27).
        pub(crate) static CHANGE_LOG_CAP: std::cell::Cell<Option<usize>> =
            const { std::cell::Cell::new(None) };
        /// A file the next sync rewrites, or removes when the text is
        /// `None`, just before its synthesis stage reads, as an editor or a
        /// checkout racing the sync would (H2).
        pub(crate) static DRIFT_BEFORE_SYNTHESIS:
            std::cell::RefCell<Option<(std::path::PathBuf, Option<String>)>> =
            const { std::cell::RefCell::new(None) };
        /// Fail the next Lua row rebuild once the old rows are purged and
        /// one is written back.
        pub(crate) static FAIL_AFTER_LUA_ROW_PURGE: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
        /// Fail the next sync that extracts every Lua file again for new
        /// loader settings, once it has (W9-02).
        pub(crate) static FAIL_AFTER_LUA_LOADER_REEXTRACT: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
        /// Fail the next Dart row rebuild once the old rows are purged and
        /// one is written back.
        pub(crate) static FAIL_AFTER_DART_ROW_PURGE: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
        /// Fail the next Dart library row rebuild once the old rows are
        /// purged and one is written back.
        pub(crate) static FAIL_AFTER_DART_LIBRARY_ROW_PURGE: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
        /// The fewest files a rebuild in place of `codegraph sync` takes,
        /// instead of 200, so a test project can reach it.
        pub(crate) static REBUILD_FLOOR: std::cell::Cell<Option<usize>> =
            const { std::cell::Cell::new(None) };
        /// Fail a rebuild in place of `codegraph sync` once it has published
        /// `phase=building` and removed the database. Read on the thread the
        /// sync runs on, and handed to the rebuild's thread.
        pub(crate) static FAIL_AFTER_REBUILD_BEGINS: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
        /// Fail the next sync once the theme lane recorded what it found
        /// moved, before the per-path pass.
        pub(crate) static FAIL_AFTER_SHOPIFY_REFRESH: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
        /// Fail the next sync once its changed files' base references are
        /// written, before their framework references.
        pub(crate) static FAIL_BEFORE_FRAMEWORK_REFS: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
        /// How the syncs on this thread refreshed each dependent file.
        static DEPENDENT_REFRESHES: std::cell::RefCell<Vec<DependentRefresh>> =
            const { std::cell::RefCell::new(Vec::new()) };
        /// How many sites the syncs on this thread refreshed in each
        /// dependent file they refreshed at its sites.
        static DEPENDENT_SITES: std::cell::RefCell<Vec<(String, usize)>> =
            const { std::cell::RefCell::new(Vec::new()) };
        /// The steps the dependents' refresh on this thread took matching
        /// references to their sites: a comparison of one reference with one
        /// site, or one site key held or looked up.
        static SITE_MATCH_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// What lane B (W7-31) did with each importer on this thread: the
        /// number of sites it selected, or `None` when the importer went
        /// whole.
        static BINDING_LANE: std::cell::RefCell<Vec<(String, Option<usize>)>> =
            const { std::cell::RefCell::new(Vec::new()) };
        /// The names each sync on this thread retried parked references by,
        /// sorted.
        static RETRY_NAMES: std::cell::RefCell<Vec<Vec<String>>> =
            const { std::cell::RefCell::new(Vec::new()) };
        /// The steps the navigation lanes took on this thread (W7-23b):
        /// `routes` when the routes after a change were read, `calls` when
        /// the calls a changed route may answer were looked up,
        /// `destinations` when a dependent's navigation calls were.
        static NAVIGATION_STEPS: std::cell::RefCell<Vec<&'static str>> =
            const { std::cell::RefCell::new(Vec::new()) };
        /// The package and import names the Java head lane read from the
        /// scopes of the files writing a moved name on this thread, each
        /// time it hashed one or built its keys.
        static JAVA_WRITER_SCOPE_NAMES: std::cell::Cell<usize> =
            const { std::cell::Cell::new(0) };
        /// The writer scope keys sets the Java head lane holds on this
        /// thread, and the most it held at once.
        static JAVA_WRITER_KEYS: std::cell::Cell<(usize, usize)> =
            const { std::cell::Cell::new((0, 0)) };
        /// The stored Java head rows the syncs on this thread read with
        /// their scopes.
        static JAVA_SCOPED_ROWS_READ: std::cell::Cell<usize> =
            const { std::cell::Cell::new(0) };
        /// The Java types of seed names the Java head lane holds on this
        /// thread, each name's before and after the changes, and the most
        /// it held at once.
        static JAVA_NAMESAKES_HELD: std::cell::Cell<(usize, usize)> =
            const { std::cell::Cell::new((0, 0)) };
        /// The writer scope keys the Java head lane kept on this thread for
        /// comparing meanings, summed over the writer files.
        static JAVA_WRITER_KEYS_KEPT: std::cell::Cell<usize> =
            const { std::cell::Cell::new(0) };
    }

    pub(crate) fn note_java_writer_keys_kept(keys: usize) {
        JAVA_WRITER_KEYS_KEPT.with(|kept| kept.set(kept.get() + keys));
    }

    /// The writer scope keys kept since the last call.
    fn take_java_writer_keys_kept() -> usize {
        JAVA_WRITER_KEYS_KEPT.with(|kept| kept.replace(0))
    }

    pub(crate) fn note_java_namesakes_built(types: usize) {
        JAVA_NAMESAKES_HELD.with(|held| {
            let (alive, most) = held.get();
            held.set((alive + types, most.max(alive + types)));
        });
    }

    pub(crate) fn note_java_namesakes_dropped(types: usize) {
        JAVA_NAMESAKES_HELD.with(|held| {
            let (alive, most) = held.get();
            held.set((alive - types, most));
        });
    }

    /// The most seed name types held at once since the last call.
    fn take_java_namesakes_held_at_once() -> usize {
        JAVA_NAMESAKES_HELD.with(|held| held.replace((0, 0)).1)
    }

    pub(crate) fn note_java_scoped_row_read() {
        JAVA_SCOPED_ROWS_READ.with(|read| read.set(read.get() + 1));
    }

    /// The stored rows read with their scopes since the last call.
    fn take_java_scoped_rows_read() -> usize {
        JAVA_SCOPED_ROWS_READ.with(|read| read.replace(0))
    }

    pub(crate) fn note_java_writer_keys_built() {
        JAVA_WRITER_KEYS.with(|keys| {
            let (alive, most) = keys.get();
            keys.set((alive + 1, most.max(alive + 1)));
        });
    }

    pub(crate) fn note_java_writer_keys_dropped(sets: usize) {
        JAVA_WRITER_KEYS.with(|keys| {
            let (alive, most) = keys.get();
            keys.set((alive - sets, most));
        });
    }

    /// The most writer scope keys sets held at once since the last call.
    fn take_java_writer_keys_held_at_once() -> usize {
        JAVA_WRITER_KEYS.with(|keys| keys.replace((0, 0)).1)
    }

    pub(crate) fn note_java_writer_scope(scope: &codegraph_resolve::java_scope::HeadScope) {
        let names = 1 + scope.single.len() + scope.demand.len();
        JAVA_WRITER_SCOPE_NAMES.with(|read| read.set(read.get() + names));
    }

    /// The writer scope names read since the last call.
    fn take_java_writer_scope_names() -> usize {
        JAVA_WRITER_SCOPE_NAMES.with(|read| read.replace(0))
    }

    pub(crate) fn note_navigation(step: &'static str) {
        NAVIGATION_STEPS.with(|steps| steps.borrow_mut().push(step));
    }

    /// The navigation lanes' steps since the last call, in order.
    fn take_navigation_steps() -> Vec<&'static str> {
        NAVIGATION_STEPS.with(|steps| std::mem::take(&mut *steps.borrow_mut()))
    }

    pub(crate) fn note_binding_lane(importer: &str, sites: Option<usize>) {
        BINDING_LANE.with(|lane| lane.borrow_mut().push((importer.to_string(), sites)));
    }

    /// Lane B's decisions since the last call, sorted by importer.
    fn take_binding_lane() -> Vec<(String, Option<usize>)> {
        let mut lane = BINDING_LANE.with(|lane| std::mem::take(&mut *lane.borrow_mut()));
        lane.sort();
        lane
    }

    pub(crate) fn note_retry_names(names: &HashSet<String>) {
        let mut names: Vec<String> = names.iter().cloned().collect();
        names.sort();
        RETRY_NAMES.with(|retries| retries.borrow_mut().push(names));
    }

    /// The names each sync since the last call retried by, in sync order.
    fn take_retry_names() -> Vec<Vec<String>> {
        RETRY_NAMES.with(|retries| std::mem::take(&mut *retries.borrow_mut()))
    }

    /// One dependent file a sync refreshed: whether its references came
    /// from the store (W5-09e) and whether it went whole.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct DependentRefresh {
        pub(crate) file: String,
        pub(crate) stored: bool,
        pub(crate) whole: bool,
    }

    pub(crate) fn note_dependent_refresh(file: &str, stored: bool, whole: bool) {
        DEPENDENT_REFRESHES.with(|refreshes| {
            refreshes.borrow_mut().push(DependentRefresh {
                file: file.to_string(),
                stored,
                whole,
            });
        });
    }

    pub(crate) fn note_dependent_sites(file: &str, sites: usize) {
        DEPENDENT_SITES.with(|noted| noted.borrow_mut().push((file.to_string(), sites)));
    }

    /// The sites refreshed in each dependent file since the last call.
    fn take_dependent_sites() -> BTreeMap<String, usize> {
        let mut out = BTreeMap::new();
        for (file, sites) in DEPENDENT_SITES.with(|noted| std::mem::take(&mut *noted.borrow_mut()))
        {
            *out.entry(file).or_default() += sites;
        }
        out
    }

    pub(crate) fn note_site_match_steps(steps: usize) {
        SITE_MATCH_STEPS.with(|taken| taken.set(taken.get() + steps));
    }

    /// The site matching steps since the last call.
    fn take_site_match_steps() -> usize {
        SITE_MATCH_STEPS.with(|taken| taken.replace(0))
    }

    /// The dependent refreshes since the last call, sorted by file.
    fn take_dependent_refreshes() -> Vec<DependentRefresh> {
        let mut refreshes =
            DEPENDENT_REFRESHES.with(|refreshes| std::mem::take(&mut *refreshes.borrow_mut()));
        refreshes.sort_by(|a, b| a.file.cmp(&b.file));
        refreshes
    }

    pub(crate) struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        pub(crate) fn new(name: &str) -> Self {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            // pid disambiguates parallel `cargo test` binaries; the in-process
            // counter alone resets to 1 per process and would collide in the
            // shared temp dir.
            let path =
                std::env::temp_dir().join(format!("codegraph-{name}-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            // State-gated fixture setup: a sync now CLASSIFIES before mutating a
            // row, and a `Missing` namespace legitimately escalates to a forced
            // full migration (frozen plan lines 557-565). Every incremental
            // expectation below therefore starts from an EMPTY, published
            // `Current` namespace, built through the shipped rebuild finalizer
            // rather than by conjuring a raw database file.
            let paths = index_paths(&path).expect("resolve the fixture index namespace");
            let deadline = Instant::now() + Duration::from_secs(30);
            codegraph_store::begin_full_rebuild(
                &paths,
                codegraph_store::RebuildKind::Reindex,
                deadline,
                || false,
            )
            .expect("begin the fixture namespace rebuild")
            .open_store()
            .expect("open the fixture namespace writer")
            .finish()
            .expect("publish the empty fixture namespace as Current");
            Self { path }
        }

        pub(crate) fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// Every edge but `contains` as `file:source -[kind]-> file:target
    /// metadata`, sorted: what a fresh sync of the same files must match.
    fn edge_projection(db: &Path) -> Vec<String> {
        let store = Store::open(db).unwrap();
        let mut stmt = store
            .connection()
            .prepare(
                r#"SELECT src.file_path || ':' || src.qualified_name || ' -[' || e.kind || ']-> '
                    || tgt.file_path || ':' || tgt.qualified_name || ' ' || COALESCE(e.metadata, '')
                FROM edges e
                JOIN nodes src ON src.id = e.source
                JOIN nodes tgt ON tgt.id = e.target
                WHERE e.kind != 'contains'
                ORDER BY 1"#,
            )
            .unwrap();
        stmt.query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn surface_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(codegraph_resolve::module_surface::VERSION_KEY)
            .unwrap()
    }

    fn write_files(root: &Path, files: &[(&str, &str)]) {
        for (path, contents) in files {
            let full = root.join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, contents).unwrap();
        }
    }

    /// The edges a sync into an empty index gives `files`.
    fn fresh_edges(name: &str, files: &[(&str, &str)]) -> Vec<String> {
        let dir = TestDir::new(name);
        write_files(dir.path(), files);
        let db = default_db_path(dir.path()).unwrap();
        sync_changed_paths(dir.path(), &db, files.iter().map(|(path, _)| *path)).unwrap();
        edge_projection(&db)
    }

    /// Directories outside a test project, removed on drop.
    struct OutsideDirs(Vec<PathBuf>);

    impl Drop for OutsideDirs {
        fn drop(&mut self) {
            for dir in &self.0 {
                let _ = fs::remove_dir_all(dir);
            }
        }
    }

    /// Link `at` to the directory `target`. Without the privilege (Windows)
    /// a local run goes without the link, but CI must exercise it, so there
    /// a refusal fails loudly.
    fn link_dir(target: &Path, at: &Path) -> bool {
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(target, at);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_dir(target, at);
        match made {
            Ok(()) => true,
            Err(error) if std::env::var_os("CI").is_some() => {
                panic!("CI must be able to create symlinks: {error}")
            }
            Err(_) => false,
        }
    }

    fn unlink_dir(at: &Path) {
        #[cfg(unix)]
        fs::remove_file(at).unwrap();
        #[cfg(windows)]
        fs::remove_dir(at).unwrap();
    }

    fn set_modified(path: &Path, at: SystemTime) {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    /// Sixteen MPEG transport stream packets: video named `.ts`, not source.
    fn transport_stream() -> Vec<u8> {
        let mut bytes = vec![0_u8; 188 * 16];
        for packet in bytes.chunks_mut(188) {
            packet[0] = 0x47;
        }
        bytes
    }

    /// Whether a file's mode can keep this process from reading it: not when
    /// its effective user, the owner of a file it creates, is root.
    #[cfg(unix)]
    fn modes_apply(dir: &Path) -> bool {
        use std::os::unix::fs::MetadataExt as _;
        let probe = dir.join("owner-probe");
        fs::write(&probe, "").unwrap();
        let root = fs::metadata(&probe).unwrap().uid() == 0;
        fs::remove_file(&probe).unwrap();
        if root {
            eprintln!("running as root, whom no file mode keeps out: no file is made unreadable");
        }
        !root
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// A project indexed with a file of each kind and changed since, the
    /// directories its link reaches (removed on drop), and what a full
    /// inventory reports.
    struct InventoryFixture {
        dir: TestDir,
        _outside: OutsideDirs,
        expected: PendingChanges,
    }

    impl InventoryFixture {
        fn open(&self) -> Store {
            let paths = index_paths(self.dir.path()).unwrap();
            Store::open_for_read(&paths, Instant::now() + Duration::from_secs(30), || false)
                .unwrap()
        }
    }

    /// Ninety-six unchanged files, new, edited and deleted ones, one edited
    /// under its old stamp (which still stands for its content), one turned
    /// into video, files over `max_file_size`, files reached through a link
    /// that now points elsewhere, and on Unix files no read can open.
    fn inventory_fixture() -> InventoryFixture {
        const MAX: usize = 4096;
        let dir = TestDir::new("full-inventory-parallel");
        let root = dir.path();
        write_project_config(
            root,
            &format!("[app]\nname = \"inventory\"\n\n[indexing]\nmax_file_size = {MAX}\n"),
        );
        for n in 0..96 {
            let text = format!("export const k{n:03} = {n};\n");
            write_files(root, &[(&format!("src/keep/k{n:03}.ts"), &text)]);
        }
        let over = "x".repeat(MAX + 1);
        write_files(
            root,
            &[
                ("src/edited.ts", "export const edited = 1;\n"),
                ("src/restamped.ts", "export const restamped = 1;\n"),
                ("src/a_gone.ts", "export const gone = 1;\n"),
                ("src/z_clip.ts", "export const clip = 1;\n"),
                ("big/kept.ts", &over),
                ("big/grown.ts", "export const grown = 1;\n"),
            ],
        );
        // `linked` reaches `a` while the index is built, then `b`, where
        // `swapped.ts` has another text under the same size and stamp.
        let outside = OutsideDirs(vec![
            root.with_extension("outside-a"),
            root.with_extension("outside-b"),
        ]);
        let (a, b) = (&outside.0[0], &outside.0[1]);
        let same = "export const same = 1;\n";
        write_files(
            a,
            &[
                ("same.ts", same),
                ("swapped.ts", "export const swapped = \"a\";\n"),
                ("only_a.ts", "export const onlyA = 1;\n"),
            ],
        );
        write_files(
            b,
            &[
                ("same.ts", same),
                ("swapped.ts", "export const swapped = \"b\";\n"),
                ("fresh.ts", "export const fresh = 1;\n"),
            ],
        );
        let stamp = fs::metadata(a.join("swapped.ts"))
            .unwrap()
            .modified()
            .unwrap();
        set_modified(&b.join("swapped.ts"), stamp);
        let linked = link_dir(a, &root.join("linked"));
        #[cfg(unix)]
        let modes = modes_apply(root);
        #[cfg(unix)]
        if modes {
            write_files(
                root,
                &[
                    ("locked/tracked.ts", "export const tracked = 1;\n"),
                    ("locked/recorded.ts", "export const recorded = 1;\n"),
                    ("big/locked.ts", &over),
                ],
            );
            // The index records this one as a file it could not read.
            set_mode(&root.join("locked/recorded.ts"), 0o000);
        }
        sync_project_once(root).unwrap();
        let paths = index_paths(root).unwrap();
        let store =
            Store::open_for_read(&paths, Instant::now() + Duration::from_secs(30), || false)
                .unwrap();
        assert_eq!(
            pending_full_inventory(root, &store).unwrap(),
            PendingChanges::default(),
            "nothing is pending once the index is built"
        );
        drop(store);

        let restamped = root.join("src/restamped.ts");
        let stamp = fs::metadata(&restamped).unwrap().modified().unwrap();
        fs::write(&restamped, "export const restamped = 2;\n").unwrap();
        set_modified(&restamped, stamp);
        fs::write(root.join("src/edited.ts"), "export const edited = 22;\n").unwrap();
        fs::remove_file(root.join("src/a_gone.ts")).unwrap();
        fs::write(root.join("src/z_clip.ts"), transport_stream()).unwrap();
        fs::write(root.join("src/new_clip.ts"), transport_stream()).unwrap();
        fs::write(root.join("big/grown.ts"), &over).unwrap();
        write_files(
            root,
            &[
                ("src/new.ts", "export const added = 1;\n"),
                ("big/new.ts", &over),
            ],
        );
        let mut expected = PendingChanges {
            added: vec!["big/new.ts".to_string(), "src/new.ts".to_string()],
            modified: vec!["big/grown.ts".to_string(), "src/edited.ts".to_string()],
            removed: vec!["src/a_gone.ts".to_string(), "src/z_clip.ts".to_string()],
        };
        if linked {
            unlink_dir(&root.join("linked"));
            assert!(link_dir(b, &root.join("linked")), "retarget the link");
            expected.added.push("linked/fresh.ts".to_string());
            expected.modified.push("linked/swapped.ts".to_string());
            expected.removed.push("linked/only_a.ts".to_string());
        }
        #[cfg(unix)]
        if modes {
            write_files(root, &[("locked/new.ts", "export const lockedNew = 1;\n")]);
            // An unchanged stamp: only the open finds `tracked.ts` changed.
            // `big/locked.ts` is over the limit, which a read stamps unopened.
            for path in ["locked/tracked.ts", "locked/new.ts", "big/locked.ts"] {
                set_mode(&root.join(path), 0o000);
                assert_eq!(
                    fs::File::open(root.join(path)).unwrap_err().kind(),
                    std::io::ErrorKind::PermissionDenied,
                    "{path} refuses a read"
                );
            }
            expected.added.push("locked/new.ts".to_string());
            expected.modified.push("locked/tracked.ts".to_string());
        }
        for list in [
            &mut expected.added,
            &mut expected.modified,
            &mut expected.removed,
        ] {
            list.sort();
        }
        InventoryFixture {
            dir,
            _outside: outside,
            expected,
        }
    }

    /// An incremental sync's writer auto-checkpoints at the WAL valve, in
    /// pages, not every 1000 pages: the sync's closing TRUNCATE checkpoint
    /// folds what it writes. No test of this crate sets `CODEGRAPH_NO_WAL_DEFER`.
    #[test]
    fn an_incremental_sync_writer_defers_auto_checkpoints_to_the_valve() {
        let dir = TestDir::new("sync-wal-defer");
        let paths = index_paths(dir.path()).unwrap();
        let SyncWriter::Incremental(store) = open_sync_writer(&paths, None).unwrap() else {
            panic!("a published Current namespace opens for an incremental sync");
        };
        let pragma = |name: &str| -> i64 {
            store
                .connection()
                .query_row(&format!("PRAGMA {name}"), [], |row| row.get(0))
                .unwrap()
        };
        let valve_pages = i64::try_from(codegraph_store::wal_valve_threshold_bytes()).unwrap()
            / pragma("page_size");
        assert_eq!(pragma("wal_autocheckpoint"), valve_pages.max(1000));
        assert_eq!(pragma("synchronous"), 1, "synchronous stays NORMAL");
        store.finish_current_mutation().unwrap();
    }

    /// Whatever order the probes finish in, the full inventory must report
    /// what the next sync does with each file of [`inventory_fixture`], every
    /// list sorted, and the same on every run.
    #[test]
    fn a_full_inventory_reports_every_change_sorted_and_alike_on_every_run() {
        let fixture = inventory_fixture();
        let root = fixture.dir.path();
        let store = fixture.open();
        let runs = (0..20)
            .map(|_| pending_full_inventory(root, &store).unwrap())
            .collect::<Vec<_>>();
        for (run, pending) in runs.iter().enumerate().skip(1) {
            assert_eq!(pending, &runs[0], "run {run} differs from the first");
        }
        let pending = &runs[0];
        for (list, paths) in [
            ("added", &pending.added),
            ("modified", &pending.modified),
            ("removed", &pending.removed),
        ] {
            assert!(paths.is_sorted(), "{list} is sorted: {paths:?}");
        }
        assert_eq!(pending, &fixture.expected);
    }

    /// The full inventory's answer does not depend on how many threads judge
    /// its files. [`inventory_fixture`] has fewer than
    /// [`INVENTORY_FILES_PER_THREAD`] files, which the default judges on the
    /// calling thread, so the floor is lifted to split them over 2, 3 and 8
    /// threads (however many CPUs the host has). Every answer, the default's
    /// too, must be the one the calling thread gives alone.
    #[test]
    fn a_full_inventory_is_the_same_on_any_number_of_threads() {
        let fixture = inventory_fixture();
        let root = fixture.dir.path();
        let store = fixture.open();
        let scope = ProjectScope::load(root, &index_paths(root).unwrap()).unwrap();
        let serial = full_inventory_on(root, &store, &scope, 1, usize::MAX).unwrap();
        assert_eq!(serial, fixture.expected);
        for (max_threads, files_per_thread) in [(1, 0), (2, 0), (3, 0), (8, 0)] {
            for run in 0..5 {
                assert_eq!(
                    full_inventory_on(root, &store, &scope, max_threads, files_per_thread).unwrap(),
                    serial,
                    "at most {max_threads} threads, run {run}"
                );
            }
        }
        for run in 0..5 {
            assert_eq!(
                full_inventory(root, &store, &scope).unwrap(),
                serial,
                "the default threads, run {run}"
            );
        }
    }

    const SYNTH_SCENE: (&str, &str) = (
        "src/scene.ts",
        "type Callback = () => void;\nexport class Scene {\n  private callbacks = new Set<Callback>();\n  onUpdate(cb: Callback) {\n    this.callbacks.add(cb);\n  }\n  triggerUpdate() {\n    for (const cb of this.callbacks) cb();\n  }\n}\n",
    );
    const SYNTH_RENDER: (&str, &str) = (
        "src/app.ts",
        "import { Scene } from './scene';\nexport class App {\n  scene = new Scene();\n  constructor() {\n    this.scene.onUpdate(this.triggerRender);\n  }\n  triggerRender() {\n    return 1;\n  }\n  triggerPaint() {\n    return 2;\n  }\n}\n",
    );
    const SYNTH_PAINT: (&str, &str) = (
        "src/app.ts",
        "import { Scene } from './scene';\nexport class App {\n  scene = new Scene();\n  constructor() {\n    this.scene.onUpdate(this.triggerPaint);\n  }\n  triggerRender() {\n    return 1;\n  }\n  triggerPaint() {\n    return 2;\n  }\n}\n",
    );

    fn synthesis_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(codegraph_resolve::synthesis::VERSION_KEY)
            .unwrap()
    }

    fn synthesized_edges(db: &Path) -> Vec<String> {
        edge_projection(db)
            .into_iter()
            .filter(|edge| edge.contains("synthesizedBy"))
            .collect()
    }

    /// Insert a synthesized edge no pass would make, between two nodes named
    /// `source` and `target`: the stage's replacement must remove it.
    fn plant_stale_synthesized_edge(db: &Path, source: &str, target: &str) {
        let mut store = Store::open(db).unwrap();
        let id = |name: &str| store.nodes_by_name(name).unwrap().pop().unwrap().id;
        let edge = codegraph_core::types::Edge {
            id: None,
            source: id(source),
            target: id(target),
            kind: codegraph_core::types::EdgeKind::Calls,
            metadata: Some(
                serde_json::json!({"synthesizedBy": "callback", "registeredAt": "stale"}),
            ),
            line: None,
            col: None,
            provenance: Some("heuristic".to_string()),
        };
        store.insert_edges(&[edge]).unwrap();
        assert!(
            synthesized_edges(db)
                .iter()
                .any(|edge| edge.contains("stale"))
        );
    }

    // ----- W9-00 row 27: the steps a sync keeps -----------------------------

    const BUS_SAVE: (&str, &str) = (
        "src/save.ts",
        "export function save(bus: any) {\n  bus.emit('saved');\n}\n",
    );
    const BUS_SAVE_AGAIN: (&str, &str) = (
        "src/save.ts",
        "export function save(bus: any) {\n  bus.emit('saved');\n  bus.emit('again');\n}\n",
    );
    const BUS_ON: (&str, &str) = (
        "src/on.ts",
        "export function onSaved() {\n  return 1;\n}\nexport function wire(bus: any) {\n  bus.on('saved', onSaved);\n}\n",
    );
    const OTHER: (&str, &str) = ("src/other.ts", "export const other = 1;\n");
    const OTHER_EDITED: (&str, &str) = ("src/other.ts", "export const other = 2;\n");

    /// What the last sync's stage did.
    fn stage_of(outcome: &SyncOutcome) -> codegraph_resolve::synthesis::StageStats {
        *outcome
            .synthesis
            .as_deref()
            .expect("the sync runs the synthesis stage")
    }

    fn ran_step(stats: &codegraph_resolve::synthesis::StageStats, step: &str) -> bool {
        codegraph_resolve::synthesis::step_names()
            .enumerate()
            .any(|(at, name)| name == step && stats.rerun & (1 << at) != 0)
    }

    /// An index of the callback channel and the emitter files, and an
    /// unrelated file the tests edit.
    fn reuse_fixture(name: &str) -> (TestDir, PathBuf) {
        let dir = TestDir::new(name);
        let db = default_db_path(dir.path()).unwrap();
        write_files(
            dir.path(),
            &[SYNTH_SCENE, SYNTH_RENDER, BUS_SAVE, BUS_ON, OTHER],
        );
        sync_changed_paths(
            dir.path(),
            &db,
            [SYNTH_SCENE.0, SYNTH_RENDER.0, BUS_SAVE.0, BUS_ON.0, OTHER.0],
        )
        .unwrap();
        (dir, db)
    }

    /// An edit no step reads keeps every step's output (W9-00 row 27); the
    /// edges are a fresh index's.
    #[test]
    fn a_sync_keeps_the_steps_its_edit_does_not_reach() {
        let (dir, db) = reuse_fixture("row27-keep");
        write_files(dir.path(), &[OTHER_EDITED]);
        let outcome = sync_changed_paths(dir.path(), &db, [OTHER_EDITED.0]).unwrap();
        let stats = stage_of(&outcome);
        assert_eq!(stats.rerun, 0, "{stats:?}");
        assert!(stats.reused > 0, "{stats:?}");
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "row27-keep-fresh",
                &[SYNTH_SCENE, SYNTH_RENDER, BUS_SAVE, BUS_ON, OTHER_EDITED]
            )
        );
    }

    /// The `index`th module of a chain, each importing and calling the
    /// next; `body` sets what its own function returns besides.
    fn chain_module(index: usize, body: &str) -> (String, String) {
        let next = index + 1;
        (
            format!("src/m{index}.ts"),
            format!(
                "import {{ f{next} }} from './m{next}';\nexport function f{index}() {{\n  \
                 return f{next}() + {body};\n}}\n"
            ),
        )
    }

    fn write_pairs(root: &Path, files: &[(String, String)]) {
        let borrowed = files
            .iter()
            .map(|(path, contents)| (path.as_str(), contents.as_str()))
            .collect::<Vec<_>>();
        write_files(root, &borrowed);
    }

    fn fresh_owned_edges(name: &str, files: &[(String, String)]) -> Vec<String> {
        let borrowed = files
            .iter()
            .map(|(path, contents)| (path.as_str(), contents.as_str()))
            .collect::<Vec<_>>();
        fresh_edges(name, &borrowed)
    }

    /// A project of `count` chain modules, indexed.
    fn chain_project(name: &str, count: usize) -> (TestDir, Vec<(String, String)>) {
        let dir = TestDir::new(name);
        let files = (0..count)
            .map(|index| chain_module(index, "0"))
            .collect::<Vec<_>>();
        write_pairs(dir.path(), &files);
        sync_project_once(dir.path()).unwrap();
        (dir, files)
    }

    /// `codegraph sync`, which rebuilds the index once it would extract
    /// [`rebuild_threshold`] files again, here with the threshold's floor at
    /// `floor` files: the outcome, the timings, and the rebuilds announced.
    fn cli_sync_with_floor(
        dir: &Path,
        floor: usize,
    ) -> Result<(SyncOutcome, Option<SyncTimings>, Vec<SyncRebuild>)> {
        let mut heard = Vec::new();
        REBUILD_FLOOR.with(|cell| cell.set(Some(floor)));
        let synced = sync_project_once_with_progress_timed(
            dir,
            SyncEscalation::Rebuild(&mut |rebuild| heard.push(*rebuild)),
            |_, _| {},
        );
        REBUILD_FLOOR.with(|cell| cell.set(None));
        let (outcome, timings) = synced?;
        Ok((outcome, timings, heard))
    }

    #[test]
    fn the_rebuild_threshold_is_half_the_index_and_never_under_200() {
        for (indexed, threshold) in [
            (0, 200),
            (1, 200),
            (400, 200),
            (401, 201),
            (402, 201),
            (1146, 573),
            (4001, 2001),
        ] {
            assert_eq!(rebuild_threshold(indexed), threshold, "{indexed} files");
        }
    }

    /// `codegraph sync` rebuilds the index once the files it would extract
    /// again reach the threshold, and not one file short of it; the rebuild
    /// equals a fresh index and reports no part timings.
    #[test]
    fn codegraph_sync_rebuilds_at_the_threshold() {
        let (dir, mut files) = chain_project("x20-threshold", 4);
        files[0] = chain_module(0, "1");
        write_pairs(dir.path(), &files[..1]);
        let (outcome, timings, heard) = cli_sync_with_floor(dir.path(), 2).unwrap();
        assert!(!outcome.rebuilt, "one file short of the threshold");
        assert!(timings.is_some() && heard.is_empty(), "{heard:?}");
        assert_eq!(outcome.files_reindexed, 1);

        files[1] = chain_module(1, "2");
        files[2] = chain_module(2, "3");
        write_pairs(dir.path(), &files[1..3]);
        let (outcome, timings, heard) = cli_sync_with_floor(dir.path(), 2).unwrap();
        assert!(outcome.rebuilt, "two files reach the threshold of 2 for 4");
        assert!(timings.is_none(), "a rebuild reports no part timings");
        assert_eq!(
            heard,
            [SyncRebuild {
                reextract: 2,
                indexed: 4,
                threshold: 2,
            }]
        );
        let db = default_db_path(dir.path()).unwrap();
        assert_eq!(
            edge_projection(&db),
            fresh_owned_edges("x20-threshold-fresh", &files)
        );
    }

    /// A file the sync removes is not extracted again, so removing most of
    /// the index rebuilds nothing.
    #[test]
    fn removed_files_do_not_count_toward_a_rebuild() {
        let (dir, files) = chain_project("x20-removed", 4);
        for (path, _) in &files[1..] {
            fs::remove_file(dir.path().join(path)).unwrap();
        }
        let (outcome, timings, heard) = cli_sync_with_floor(dir.path(), 2).unwrap();
        assert!(!outcome.rebuilt && timings.is_some(), "{heard:?}");
        assert!(heard.is_empty(), "{heard:?}");
        assert_eq!(outcome.files_removed, 3);
    }

    /// New Lua loaders extract every Lua file again, which counts toward
    /// the threshold though no Lua file changed.
    #[test]
    fn a_lua_loader_change_counts_every_lua_file() {
        let dir = TestDir::new("x20-lua");
        let initial = [
            LUA_LOADED,
            LUA_LOADER_CALLER,
            ("a.ts", "export const a = 1;\n"),
        ];
        write_files(dir.path(), &initial);
        sync_project_once(dir.path()).unwrap();
        write_files(dir.path(), &[LUA_LOADER_CONFIG]);
        let (outcome, timings, heard) = cli_sync_with_floor(dir.path(), 2).unwrap();
        assert!(outcome.rebuilt && timings.is_none(), "{heard:?}");
        assert_eq!(
            heard,
            [SyncRebuild {
                reextract: 2,
                indexed: 3,
                threshold: 2,
            }]
        );
        let db = default_db_path(dir.path()).unwrap();
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "x20-lua-fresh",
                &[
                    LUA_LOADER_CONFIG,
                    LUA_LOADED,
                    LUA_LOADER_CALLER,
                    ("a.ts", "export const a = 1;\n")
                ]
            )
        );
    }

    /// A new framework extracts every file again once the path loop is
    /// done: the files it did not extract yet count, the changed one it did
    /// does not.
    #[test]
    fn a_framework_change_counts_the_files_left_to_extract() {
        let (dir, mut files) = chain_project("x20-framework", 4);
        files[0] = chain_module(0, "1");
        files.push((
            "package.json".to_string(),
            "{ \"dependencies\": { \"react\": \"^18.0.0\" } }\n".to_string(),
        ));
        write_pairs(dir.path(), &[files[0].clone(), files[4].clone()]);
        let (outcome, timings, heard) = cli_sync_with_floor(dir.path(), 2).unwrap();
        assert!(outcome.rebuilt && timings.is_none(), "{heard:?}");
        assert_eq!(
            heard,
            [SyncRebuild {
                reextract: 3,
                indexed: 4,
                threshold: 2,
            }]
        );
        let db = default_db_path(dir.path()).unwrap();
        assert_eq!(
            edge_projection(&db),
            fresh_owned_edges("x20-framework-fresh", &files)
        );
    }

    /// With one thread to rebuild on, `codegraph sync` goes file by file.
    #[test]
    fn a_single_thread_never_rebuilds() {
        let (dir, mut files) = chain_project("x20-one-thread", 4);
        for (index, file) in files.iter_mut().enumerate() {
            *file = chain_module(index, "1");
        }
        write_pairs(dir.path(), &files);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let (outcome, timings, heard) =
            pool.install(|| cli_sync_with_floor(dir.path(), 2)).unwrap();
        assert!(!outcome.rebuilt && timings.is_some(), "{heard:?}");
        assert!(heard.is_empty(), "{heard:?}");
        assert_eq!(outcome.files_reindexed, 4);
    }

    /// The syncs a daemon, a catch-up and the watcher run go file by file,
    /// however much they extract again: the watcher hands a burst of more
    /// than 500 paths to [`sync_project_once_cancellable`].
    #[test]
    fn the_watcher_and_catch_up_syncs_never_rebuild() {
        let (dir, mut files) = chain_project("x20-watcher", 4);
        let db = default_db_path(dir.path()).unwrap();
        REBUILD_FLOOR.with(|cell| cell.set(Some(2)));
        let cancel = SyncCancellation::new();
        let syncs: [(&str, &dyn Fn() -> Result<SyncOutcome>); 3] = [
            ("sync_project_once", &|| sync_project_once(dir.path())),
            ("sync_project_once_cancellable", &|| {
                sync_project_once_cancellable(dir.path(), &cancel)
            }),
            ("sync_changed_paths", &|| {
                sync_changed_paths(
                    dir.path(),
                    &db,
                    (0..4).map(|index| format!("src/m{index}.ts")),
                )
            }),
        ];
        for (generation, (label, sync)) in syncs.iter().enumerate() {
            for (index, file) in files.iter_mut().enumerate() {
                *file = chain_module(index, &format!("{generation}0"));
            }
            write_pairs(dir.path(), &files);
            let outcome = sync();
            let outcome = outcome.unwrap_or_else(|error| panic!("{label}: {error:#}"));
            assert!(!outcome.rebuilt, "{label} rebuilt the index");
            assert_eq!(outcome.files_reindexed, 4, "{label}");
        }
        REBUILD_FLOOR.with(|cell| cell.set(None));
    }

    /// A rebuild in place of `codegraph sync` that stops once it began
    /// leaves the index building, as an interrupted `index --force` does,
    /// and the next `codegraph sync` finishes it.
    #[test]
    fn a_rebuild_that_stops_once_begun_is_finished_by_the_next_sync() {
        let (dir, mut files) = chain_project("x20-interrupted", 4);
        files[0] = chain_module(0, "1");
        files[1] = chain_module(1, "1");
        write_pairs(dir.path(), &files[..2]);
        FAIL_AFTER_REBUILD_BEGINS.with(|fail| fail.set(true));
        let failed = cli_sync_with_floor(dir.path(), 2);
        FAIL_AFTER_REBUILD_BEGINS.with(|fail| fail.set(false));
        let error = failed.expect_err("the injected failure stops the rebuild");
        assert!(
            format!("{error:#}").contains("injected failure once the rebuild has begun"),
            "{error:#}"
        );
        let paths = index_paths(dir.path()).unwrap();
        assert!(
            matches!(
                Store::extraction_status(&paths),
                ExtractionStatus::Building { .. }
            ),
            "{}",
            Store::extraction_status(&paths)
        );

        let (outcome, timings, heard) = cli_sync_with_floor(dir.path(), 2).unwrap();
        assert!(outcome.rebuilt && timings.is_none());
        assert!(heard.is_empty(), "a building index is migrated: {heard:?}");
        assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
        let db = default_db_path(dir.path()).unwrap();
        assert_eq!(
            edge_projection(&db),
            fresh_owned_edges("x20-interrupted-fresh", &files)
        );
    }

    /// The whole-project sync's stage timings.
    fn timed_sync(dir: &Path) -> (SyncOutcome, codegraph_resolve::synthesis::StageTimings) {
        let (outcome, timings) =
            sync_project_once_with_progress_timed(dir, SyncEscalation::FileByFile, |_, _| {})
                .unwrap();
        let stage = timings
            .and_then(|timings| timings.stage)
            .expect("the sync runs the synthesis stage");
        (outcome, stage)
    }

    /// The emitter channel with its handler in a file of its own, which no
    /// pass's per-file check passes, so an edit there keeps every step.
    const RESTORE_ON: (&str, &str) = (
        "src/on.ts",
        "import { onSaved } from './handler';\nexport function wire(bus: any) {\n  bus.on('saved', onSaved);\n}\n",
    );
    const RESTORE_HANDLER: (&str, &str) = (
        "src/handler.ts",
        "export function onSaved() {\n  return 1;\n}\n",
    );

    /// An edit that keeps every step but re-extracts a file the stored edges
    /// touch (W9-00 row 27): the handler's file, so the emitter edge into it
    /// goes with the cascade. The sync writes it back from the change log,
    /// reads no step's output row, and leaves a fresh index's edges.
    #[test]
    fn a_sync_that_keeps_every_step_writes_back_the_cascade() {
        let dir = TestDir::new("row27-restore");
        let db = default_db_path(dir.path()).unwrap();
        let files = [BUS_SAVE, RESTORE_ON, RESTORE_HANDLER, OTHER];
        write_files(dir.path(), &files);
        sync_changed_paths(dir.path(), &db, files.iter().map(|(path, _)| *path)).unwrap();
        assert!(
            synthesized_edges(&db)
                .iter()
                .any(|edge| edge.contains("onSaved")),
            "{:?}",
            synthesized_edges(&db)
        );
        let handler = format!("{}// note\n", RESTORE_HANDLER.1);
        write_files(dir.path(), &[(RESTORE_HANDLER.0, handler.as_str())]);
        let (outcome, stage) = timed_sync(dir.path());
        let stats = stage_of(&outcome);
        assert_eq!(stats.rerun, 0, "{stats:?}");
        assert!(stage.restore.is_some(), "{stage:?}");
        assert_eq!(stats.removed, 0, "{stats:?}");
        assert!(stats.inserted > 0, "the cascade dropped an edge: {stats:?}");
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "row27-restore-fresh",
                &[
                    BUS_SAVE,
                    RESTORE_ON,
                    (RESTORE_HANDLER.0, handler.as_str()),
                    OTHER
                ]
            )
        );
    }

    /// The `:edges` row of `step` in `db`'s records.
    fn edges_row_key(step: &str) -> String {
        format!(
            "{}{step}{}",
            codegraph_resolve::synthesis::PASS_KEY_PREFIX,
            codegraph_resolve::synthesis::EDGES_KEY_SUFFIX
        )
    }

    /// The record rows a fresh index of `files` writes.
    fn fresh_records(name: &str, files: &[(&str, &str)]) -> Vec<(String, String)> {
        let dir = TestDir::new(name);
        write_files(dir.path(), files);
        let db = default_db_path(dir.path()).unwrap();
        sync_changed_paths(dir.path(), &db, files.iter().map(|(path, _)| *path)).unwrap();
        record_rows(&db)
    }

    /// Plant `row` as `step`'s `:edges` row, its head naming the row's length;
    /// with `hash` its SHA-256 too, so only the row's text can tell.
    fn plant_output_row(db: &Path, step: &str, row: &str, hash: bool) {
        let store = Store::open(db).unwrap();
        let key = format!("{}{step}", codegraph_resolve::synthesis::PASS_KEY_PREFIX);
        let mut head: serde_json::Value =
            serde_json::from_str(&store.get_project_metadata(&key).unwrap().unwrap()).unwrap();
        head["edgesBytes"] = serde_json::json!(row.len());
        if hash {
            head["edgesHash"] = serde_json::json!(codegraph_core::node_id::hash_content(row));
        }
        store.set_project_metadata(&key, &head.to_string()).unwrap();
        store
            .set_project_metadata(&edges_row_key(step), row)
            .unwrap();
    }

    /// An output row that is not the one its head names, though of the
    /// length named (W9-00 row 27's fix round): the field step's edge turned
    /// round. A sync that keeps every step reads no output row and keeps the
    /// step; the sync whose merge reads the row finds its hash is not the
    /// head's and runs the stage whole, so the turned edge never reaches the
    /// graph. The edges and the records are then a fresh index's.
    #[test]
    fn an_output_row_is_merged_only_when_it_is_the_one_its_head_names() {
        let (dir, db) = reuse_fixture("row27-mismatch");
        // Without the change, the emitter edit reruns the emitter step and
        // merges the field step's kept output.
        write_files(dir.path(), &[BUS_SAVE_AGAIN]);
        let stats = stage_of(&sync_changed_paths(dir.path(), &db, [BUS_SAVE_AGAIN.0]).unwrap());
        assert!(ran_step(&stats, "emitterEdges"), "{stats:?}");
        assert!(!ran_step(&stats, "fieldEdges"), "{stats:?}");
        let row = Store::open(&db)
            .unwrap()
            .get_project_metadata(&edges_row_key("fieldEdges"))
            .unwrap()
            .unwrap();
        let json = codegraph_resolve::synthesis::decode_output_row(&row).unwrap();
        let mut edges: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap();
        assert_eq!(edges.len(), 1, "{json}");
        let source = edges[0]["source"].clone();
        edges[0]["source"] = edges[0]["target"].clone();
        edges[0]["target"] = source;
        let turned = codegraph_resolve::synthesis::encode_output_row(
            &serde_json::to_string(&edges).unwrap(),
        );
        assert_ne!(turned, row);
        plant_output_row(&db, "fieldEdges", &turned, false);
        write_files(dir.path(), &[OTHER_EDITED]);
        let (outcome, stage) = timed_sync(dir.path());
        let stats = stage_of(&outcome);
        assert_eq!(stats.rerun, 0, "{stats:?}");
        assert!(stats.reused > 0, "{stats:?}");
        assert!(stage.restore.is_some(), "{stage:?}");
        write_files(dir.path(), &[BUS_SAVE]);
        let outcome = sync_changed_paths(dir.path(), &db, [BUS_SAVE.0]).unwrap();
        assert_eq!(stage_of(&outcome).reused, 0, "{:?}", outcome.synthesis);
        let files = [SYNTH_SCENE, SYNTH_RENDER, BUS_SAVE, BUS_ON, OTHER_EDITED];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("row27-mismatch-fresh", &files)
        );
        assert_eq!(
            record_rows(&db),
            fresh_records("row27-mismatch-records", &files)
        );
    }

    /// An output row its head names, length and hash, that does not decode
    /// (W9-00 row 27's fix round): text that is not base64, base64 of bytes
    /// that do not inflate (a reserved deflate block type), and a stream that
    /// inflates to text that is not JSON. The sync whose merge reads it runs
    /// the stage whole, and the edges and the records are a fresh index's.
    #[test]
    fn an_output_row_that_does_not_decode_runs_the_stage_whole() {
        let cases = [
            ("not-base64", "not base64!".to_string()),
            ("not-deflate", "BwAA".to_string()),
            (
                "not-json",
                codegraph_resolve::synthesis::encode_output_row("not json"),
            ),
        ];
        for (label, row) in cases {
            let (dir, db) = reuse_fixture(&format!("row27-undecodable-{label}"));
            plant_output_row(&db, "fieldEdges", &row, true);
            write_files(dir.path(), &[BUS_SAVE_AGAIN]);
            let outcome = sync_changed_paths(dir.path(), &db, [BUS_SAVE_AGAIN.0]).unwrap();
            assert_eq!(
                stage_of(&outcome).reused,
                0,
                "{label}: {:?}",
                outcome.synthesis
            );
            let files = [SYNTH_SCENE, SYNTH_RENDER, BUS_SAVE_AGAIN, BUS_ON, OTHER];
            assert_eq!(
                edge_projection(&db),
                fresh_edges(&format!("row27-undecodable-{label}-fresh"), &files),
                "{label}"
            );
            assert_eq!(
                record_rows(&db),
                fresh_records(&format!("row27-undecodable-{label}-records"), &files),
                "{label}"
            );
        }
    }

    /// A step that runs again with another output rewrites both its rows
    /// (W9-00 row 27's fix round): the registration moves, the field step
    /// runs again while the others keep theirs, and its footprint row and
    /// its `:edges` row are a fresh index's, byte for byte, as are the edges.
    #[test]
    fn a_step_that_runs_again_rewrites_both_its_rows() {
        let (dir, db) = reuse_fixture("row27-rewrite");
        let before = Store::open(&db)
            .unwrap()
            .get_project_metadata(&edges_row_key("fieldEdges"))
            .unwrap();
        write_files(dir.path(), &[SYNTH_PAINT]);
        let stats = stage_of(&sync_changed_paths(dir.path(), &db, [SYNTH_PAINT.0]).unwrap());
        assert!(ran_step(&stats, "fieldEdges"), "{stats:?}");
        assert!(stats.reused > 0, "{stats:?}");
        let after = Store::open(&db)
            .unwrap()
            .get_project_metadata(&edges_row_key("fieldEdges"))
            .unwrap();
        assert_ne!(after, before, "the field step's output moved");
        let files = [SYNTH_SCENE, SYNTH_PAINT, BUS_SAVE, BUS_ON, OTHER];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("row27-rewrite-fresh", &files)
        );
        assert_eq!(
            record_rows(&db),
            fresh_records("row27-rewrite-records", &files)
        );
    }

    /// An `:edges` row deleted by hand (W9-00 row 27's fix round): the next
    /// sync, though its edit keeps every step and reads no output row, finds
    /// the row missing and runs the stage whole; the edges and the records
    /// are then a fresh index's.
    #[test]
    fn a_missing_output_row_runs_the_stage_whole() {
        let (dir, db) = reuse_fixture("row27-missing");
        Store::open(&db)
            .unwrap()
            .delete_project_metadata(&edges_row_key("fieldEdges"))
            .unwrap();
        write_files(dir.path(), &[OTHER_EDITED]);
        let outcome = sync_changed_paths(dir.path(), &db, [OTHER_EDITED.0]).unwrap();
        assert_eq!(stage_of(&outcome).reused, 0, "{:?}", outcome.synthesis);
        let files = [SYNTH_SCENE, SYNTH_RENDER, BUS_SAVE, BUS_ON, OTHER_EDITED];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("row27-missing-fresh", &files)
        );
        assert_eq!(
            record_rows(&db),
            fresh_records("row27-missing-records", &files)
        );
    }

    /// Records of another layout or version (W9-00 row 27's fix round) run
    /// the stage whole and are written again as a fresh index writes them:
    /// the single-row layout the pre-fixup 27c build left (version 1, the
    /// output inside the record, no `:edges` row), and heads of this layout
    /// stamped with 27c's version 1, both under the stage record this build
    /// wrote, so only the records' layout or version tells them apart. The
    /// second is what bumping the version answers.
    #[test]
    fn records_of_another_layout_or_version_run_the_stage_whole() {
        for label in ["27c-layout", "27c-version"] {
            let (dir, db) = reuse_fixture(&format!("row27-layout-{label}"));
            {
                let store = Store::open(&db).unwrap();
                for (key, value) in record_rows(&db) {
                    let Some(step) =
                        key.strip_prefix(codegraph_resolve::synthesis::PASS_KEY_PREFIX)
                    else {
                        continue;
                    };
                    if step.ends_with(codegraph_resolve::synthesis::EDGES_KEY_SUFFIX) {
                        continue;
                    }
                    let mut head: serde_json::Value = serde_json::from_str(&value).unwrap();
                    head["version"] = serde_json::json!(1);
                    if label == "27c-layout" {
                        let fields = head.as_object_mut().unwrap();
                        fields.remove("edgesBytes");
                        fields.remove("edgesHash");
                        fields.insert("edges".to_string(), serde_json::json!([]));
                        store.delete_project_metadata(&edges_row_key(step)).unwrap();
                    }
                    store.set_project_metadata(&key, &head.to_string()).unwrap();
                }
            }
            write_files(dir.path(), &[OTHER_EDITED]);
            let outcome = sync_changed_paths(dir.path(), &db, [OTHER_EDITED.0]).unwrap();
            assert_eq!(
                stage_of(&outcome).reused,
                0,
                "{label}: {:?}",
                outcome.synthesis
            );
            let files = [SYNTH_SCENE, SYNTH_RENDER, BUS_SAVE, BUS_ON, OTHER_EDITED];
            assert_eq!(
                edge_projection(&db),
                fresh_edges(&format!("row27-layout-{label}-fresh"), &files),
                "{label}"
            );
            assert_eq!(
                record_rows(&db),
                fresh_records(&format!("row27-layout-{label}-records"), &files),
                "{label}"
            );
        }
    }

    /// Each fallback runs the stage whole (W9-00 row 27): the marker away
    /// when the sync began, the stage record lost, written by another build,
    /// over other options, a lane bootstrap, the orphan sweep, and a change
    /// log past its cap. Each leaves a fresh index's edges.
    #[test]
    fn each_fallback_runs_the_stage_whole() {
        type Plant = fn(&Store);
        let fallbacks: [(&str, Plant); 6] = [
            ("marker", |store| {
                store
                    .delete_project_metadata(codegraph_resolve::synthesis::VERSION_KEY)
                    .unwrap();
            }),
            ("record", |store| {
                store
                    .delete_project_metadata(codegraph_resolve::synthesis::STAGE_KEY)
                    .unwrap();
            }),
            ("build", |store| {
                rewrite_stage_record(store, "build", serde_json::json!("0.0.0+another"));
            }),
            ("options", |store| {
                rewrite_stage_record(store, "options", serde_json::json!("another"));
            }),
            ("bootstrap", |store| {
                store
                    .delete_project_metadata(codegraph_resolve::module_surface::VERSION_KEY)
                    .unwrap();
            }),
            ("sweep", |store| {
                store.set_resolution_incomplete().unwrap();
            }),
        ];
        for (label, plant) in fallbacks {
            let (dir, db) = reuse_fixture(&format!("row27-whole-{label}"));
            plant(&Store::open(&db).unwrap());
            write_files(dir.path(), &[OTHER_EDITED]);
            let outcome = sync_changed_paths(dir.path(), &db, [OTHER_EDITED.0]).unwrap();
            assert_eq!(
                stage_of(&outcome).reused,
                0,
                "{label}: {:?}",
                outcome.synthesis
            );
            assert_eq!(
                edge_projection(&db),
                fresh_edges(
                    &format!("row27-whole-{label}-fresh"),
                    &[SYNTH_SCENE, SYNTH_RENDER, BUS_SAVE, BUS_ON, OTHER_EDITED]
                ),
                "{label}"
            );
        }
        let (dir, db) = reuse_fixture("row27-whole-overflow");
        write_files(dir.path(), &[OTHER_EDITED]);
        CHANGE_LOG_CAP.with(|cap| cap.set(Some(1)));
        let outcome = sync_changed_paths(dir.path(), &db, [OTHER_EDITED.0]);
        CHANGE_LOG_CAP.with(|cap| cap.set(None));
        assert_eq!(stage_of(&outcome.unwrap()).reused, 0, "overflow");
    }

    /// One field of the stored `synthesis_passes` row set to `value`.
    fn rewrite_stage_record(store: &Store, field: &str, value: serde_json::Value) {
        let key = codegraph_resolve::synthesis::STAGE_KEY;
        let mut record: serde_json::Value =
            serde_json::from_str(&store.get_project_metadata(key).unwrap().unwrap()).unwrap();
        record[field] = value;
        store
            .set_project_metadata(key, &record.to_string())
            .unwrap();
    }

    /// A step whose record head no longer reads as this engine's runs the
    /// stage whole (W9-00 row 27's fix round: a record is never read in
    /// part); a step whose record says it read what the view cannot see
    /// into runs again alone.
    #[test]
    fn a_step_whose_record_does_not_read_runs_again() {
        let (dir, db) = reuse_fixture("row27-record");
        Store::open(&db)
            .unwrap()
            .set_project_metadata(
                &format!(
                    "{}emitterEdges",
                    codegraph_resolve::synthesis::PASS_KEY_PREFIX
                ),
                "{\"version\":0}",
            )
            .unwrap();
        write_files(dir.path(), &[OTHER_EDITED]);
        let stats = stage_of(&sync_changed_paths(dir.path(), &db, [OTHER_EDITED.0]).unwrap());
        assert_eq!(stats.reused, 0, "{stats:?}");
        assert!(ran_step(&stats, "emitterEdges"), "{stats:?}");
        assert!(ran_step(&stats, "fieldEdges"), "{stats:?}");
        // A record that says its step read what the view cannot see into
        // (a probe on disk, a listing, a drifted file) is not kept either.
        {
            let store = Store::open(&db).unwrap();
            let key = format!(
                "{}fieldEdges",
                codegraph_resolve::synthesis::PASS_KEY_PREFIX
            );
            let mut record: serde_json::Value =
                serde_json::from_str(&store.get_project_metadata(&key).unwrap().unwrap()).unwrap();
            record["reusable"] = serde_json::json!(false);
            store
                .set_project_metadata(&key, &record.to_string())
                .unwrap();
        }
        write_files(dir.path(), &[OTHER]);
        let stats = stage_of(&sync_changed_paths(dir.path(), &db, [OTHER.0]).unwrap());
        assert!(ran_step(&stats, "fieldEdges"), "{stats:?}");
        assert!(!ran_step(&stats, "emitterEdges"), "{stats:?}");
        write_files(dir.path(), &[OTHER_EDITED]);
        sync_changed_paths(dir.path(), &db, [OTHER_EDITED.0]).unwrap();
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "row27-record-fresh",
                &[SYNTH_SCENE, SYNTH_RENDER, BUS_SAVE, BUS_ON, OTHER_EDITED]
            )
        );
    }

    /// H2: a sync's emitter step reads a file that drifts under it, and the
    /// file comes back as it was indexed, which no later change log shows.
    /// The step's record is not reused, so the next sync, which changes an
    /// unrelated file, runs it again and finds the handler.
    #[test]
    fn a_step_that_read_a_drifted_file_runs_again() {
        for (label, drift) in [("rewritten", Some("// drifted\n")), ("removed", None)] {
            a_step_that_read_a_drifted_file_runs_again_when(label, drift.map(str::to_string));
        }
    }

    fn a_step_that_read_a_drifted_file_runs_again_when(label: &str, drift: Option<String>) {
        let (dir, db) = reuse_fixture(&format!("row27-drift-{label}"));
        write_files(dir.path(), &[BUS_SAVE_AGAIN]);
        DRIFT_BEFORE_SYNTHESIS.with(|hook| {
            *hook.borrow_mut() = Some((dir.path().join(BUS_ON.0), drift));
        });
        let drifted = sync_changed_paths(dir.path(), &db, [BUS_SAVE_AGAIN.0]).unwrap();
        assert!(ran_step(&stage_of(&drifted), "emitterEdges"));
        assert!(
            !synthesized_edges(&db)
                .iter()
                .any(|edge| edge.contains("event-emitter")),
            "the drifted handler is read as absent"
        );
        write_files(dir.path(), &[BUS_ON]);
        write_files(dir.path(), &[OTHER_EDITED]);
        let outcome = sync_changed_paths(dir.path(), &db, [OTHER_EDITED.0]).unwrap();
        assert!(ran_step(&stage_of(&outcome), "emitterEdges"));
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                &format!("row27-drift-{label}-fresh"),
                &[
                    SYNTH_SCENE,
                    SYNTH_RENDER,
                    BUS_SAVE_AGAIN,
                    BUS_ON,
                    OTHER_EDITED
                ]
            ),
            "{label}"
        );
    }

    /// The `synthesis_pass` rows of `db`.
    fn record_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix("synthesis_pass")
            .unwrap()
    }

    /// H3: a build that knows no step records syncs a change, recomputing
    /// the stage whole and writing its own marker value, and leaves the
    /// records of the change before; or a build of other sources wrote the
    /// records. Either way the next sync runs the stage whole and the edges
    /// are a fresh index's.
    #[test]
    fn records_another_build_left_are_not_trusted() {
        for label in ["older-build", "other-build"] {
            let (dir, db) = reuse_fixture(&format!("row27-h3-{label}"));
            let before = record_rows(&db);
            write_files(dir.path(), &[SYNTH_PAINT]);
            sync_changed_paths(dir.path(), &db, [SYNTH_PAINT.0]).unwrap();
            {
                let store = Store::open(&db).unwrap();
                for (key, value) in &before {
                    store.set_project_metadata(key, value).unwrap();
                }
                if label == "older-build" {
                    store
                        .set_project_metadata(codegraph_resolve::synthesis::VERSION_KEY, "23")
                        .unwrap();
                } else {
                    rewrite_stage_record(
                        &store,
                        "build",
                        serde_json::json!("0.55.2+0000000000000000"),
                    );
                }
            }
            write_files(dir.path(), &[OTHER_EDITED]);
            let outcome = sync_changed_paths(dir.path(), &db, [OTHER_EDITED.0]).unwrap();
            assert_eq!(stage_of(&outcome).reused, 0, "{label}");
            assert_eq!(
                edge_projection(&db),
                fresh_edges(
                    &format!("row27-h3-{label}-fresh"),
                    &[SYNTH_SCENE, SYNTH_PAINT, BUS_SAVE, BUS_ON, OTHER_EDITED]
                ),
                "{label}"
            );
        }
    }

    /// The stage follows an edit (W7-14): the registration moves to another
    /// method, and the sync's synthesized edges are a fresh index's.
    #[test]
    fn a_sync_recomputes_the_synthesized_edges() {
        let dir = TestDir::new("synthesis-edit");
        let db = default_db_path(dir.path()).unwrap();
        write_files(dir.path(), &[SYNTH_SCENE, SYNTH_RENDER]);
        sync_changed_paths(dir.path(), &db, [SYNTH_SCENE.0, SYNTH_RENDER.0]).unwrap();
        let before = synthesized_edges(&db);
        assert!(
            before.len() == 1 && before[0].contains("App::triggerRender"),
            "{before:?}"
        );
        assert_eq!(
            synthesis_marker(&db).as_deref(),
            Some(codegraph_resolve::synthesis::VERSION)
        );

        write_files(dir.path(), &[SYNTH_PAINT]);
        sync_changed_paths(dir.path(), &db, [SYNTH_PAINT.0]).unwrap();
        let after = synthesized_edges(&db);
        assert!(
            after.len() == 1 && after[0].contains("App::triggerPaint"),
            "{after:?}"
        );
        assert_eq!(
            edge_projection(&db),
            fresh_edges("synthesis-edit-fresh", &[SYNTH_SCENE, SYNTH_PAINT])
        );
    }

    /// A sync that stops before the stage, or after the replacement and
    /// before the marker, leaves the marker away (W7-14): the next sync, with
    /// nothing changed, recomputes and writes it back.
    #[test]
    fn a_sync_stopped_before_its_synthesis_marker_leaves_the_next_to_recompute() {
        for (label, hook) in [
            ("stage", &FAIL_BEFORE_SYNTHESIS),
            ("marker", &FAIL_BEFORE_SYNTHESIS_MARKER),
        ] {
            let dir = TestDir::new(&format!("synthesis-stop-{label}"));
            let db = default_db_path(dir.path()).unwrap();
            write_files(dir.path(), &[SYNTH_SCENE, SYNTH_RENDER]);
            sync_changed_paths(dir.path(), &db, [SYNTH_SCENE.0, SYNTH_RENDER.0]).unwrap();

            write_files(dir.path(), &[SYNTH_PAINT]);
            hook.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, [SYNTH_PAINT.0]);
            hook.with(|fail| fail.set(false));
            assert!(
                failed.is_err(),
                "{label}: the injected failure must stop the sync"
            );
            assert_eq!(
                synthesis_marker(&db),
                None,
                "{label}: the marker stays away"
            );

            sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
            assert_eq!(
                synthesis_marker(&db).as_deref(),
                Some(codegraph_resolve::synthesis::VERSION),
                "{label}"
            );
            assert_eq!(
                edge_projection(&db),
                fresh_edges(
                    &format!("synthesis-stop-{label}-fresh"),
                    &[SYNTH_SCENE, SYNTH_PAINT]
                ),
                "{label}"
            );
        }
    }

    /// A marker another version of the passes wrote is not current (W7-14c
    /// moved it to "2"): a sync with nothing changed replaces that
    /// version's synthesized edges and writes this version's marker.
    #[test]
    fn a_synthesis_marker_of_another_version_recomputes() {
        let dir = TestDir::new("synthesis-version");
        let db = default_db_path(dir.path()).unwrap();
        write_files(dir.path(), &[SYNTH_SCENE, SYNTH_RENDER]);
        sync_changed_paths(dir.path(), &db, [SYNTH_SCENE.0, SYNTH_RENDER.0]).unwrap();
        plant_stale_synthesized_edge(&db, "triggerPaint", "onUpdate");
        Store::open(&db)
            .unwrap()
            .set_project_metadata(codegraph_resolve::synthesis::VERSION_KEY, "1")
            .unwrap();

        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(
            synthesis_marker(&db).as_deref(),
            Some(codegraph_resolve::synthesis::VERSION)
        );
        assert_eq!(
            edge_projection(&db),
            fresh_edges("synthesis-version-fresh", &[SYNTH_SCENE, SYNTH_RENDER])
        );
    }

    /// A lane bootstrap re-resolves without `begin_mutation`, so it withdraws
    /// the synthesis marker before its first write (W7-14): a sync that
    /// stops after the lane markers went back leaves it away, and the next
    /// sync replaces a stale synthesized edge.
    #[test]
    fn a_lane_bootstrap_withdraws_the_synthesis_marker() {
        let dir = TestDir::new("synthesis-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        write_files(dir.path(), &[SYNTH_SCENE, SYNTH_RENDER]);
        sync_changed_paths(dir.path(), &db, [SYNTH_SCENE.0, SYNTH_RENDER.0]).unwrap();
        plant_stale_synthesized_edge(&db, "triggerPaint", "onUpdate");
        Store::open(&db)
            .unwrap()
            .delete_project_metadata(codegraph_resolve::module_surface::VERSION_KEY)
            .unwrap();

        FAIL_BEFORE_SYNTHESIS.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, Vec::<&str>::new());
        FAIL_BEFORE_SYNTHESIS.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert!(
            surface_marker(&db).is_some(),
            "the bootstrap's lane marker went back"
        );
        assert_eq!(synthesis_marker(&db), None);

        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(
            edge_projection(&db),
            fresh_edges("synthesis-bootstrap-fresh", &[SYNTH_SCENE, SYNTH_RENDER])
        );
    }

    /// Table 9.1 row 2 (upstream a2f3c31): the orphan sweep resolves its
    /// parked references in batches of [`ORPHAN_SWEEP_BATCH_ROWS`], each next
    /// batch resolving while the one before it is written. Over more than one
    /// batch, with calls whose receiver's type reaches the method through an
    /// `extends` edge the wiring batch resolves, the healed index equals a
    /// fresh one.
    #[test]
    fn an_orphan_sweep_over_several_batches_converges() {
        let calls_per_function = 100;
        let functions = ORPHAN_SWEEP_BATCH_ROWS / calls_per_function + 2;
        let app: String = (0..functions)
            .map(|f| {
                let calls: String = (0..calls_per_function).map(|_| "  s.ping();\n").collect();
                format!("export function run{f}(): void {{\n  const s = new Sub();\n{calls}}}\n")
            })
            .collect();
        let app = format!("import {{ Sub }} from './sub';\n{app}");
        let files = [
            (
                "src/base.ts",
                "export class Base {\n  ping(): number {\n    return 1;\n  }\n}\n",
            ),
            (
                "src/sub.ts",
                "import { Base } from './base';\nexport class Sub extends Base {}\n",
            ),
            ("src/app.ts", app.as_str()),
        ];
        let dir = TestDir::new("sweep-batches");
        let db = default_db_path(dir.path()).unwrap();
        write_files(dir.path(), &files);
        sync_changed_paths(dir.path(), &db, files.iter().map(|(path, _)| *path)).unwrap();
        // Park every resolved reference again, without the edges it made, as
        // a full index stopped before its resolution would leave them.
        {
            let store = Store::open(&db).unwrap();
            let parked = store
                .connection()
                .execute(
                    "INSERT INTO unresolved_refs (id, from_node_id, reference_name, reference_kind, \
                     line, col, candidates, file_path, language, reference_subkind) \
                     SELECT id, from_node_id, reference_name, reference_kind, line, col, \
                     candidates, file_path, language, reference_subkind \
                     FROM resolved_refs ORDER BY id",
                    [],
                )
                .unwrap();
            assert!(
                parked > ORPHAN_SWEEP_BATCH_ROWS,
                "the sweep needs more than one batch: {parked} parked"
            );
            store
                .connection()
                .execute_batch(
                    "DELETE FROM resolved_refs; \
                     DELETE FROM edges WHERE json_extract(metadata, '$.resolvedBy') IS NOT NULL;",
                )
                .unwrap();
            store.set_resolution_incomplete().unwrap();
        }
        assert_ne!(
            edge_projection(&db),
            fresh_edges("sweep-batches-parked", &files),
            "the parked index lacks the resolved edges"
        );
        let outcome = sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert!(outcome.pending_refs_processed > ORPHAN_SWEEP_BATCH_ROWS);
        assert!(
            !Store::open(&db)
                .unwrap()
                .is_resolution_incomplete()
                .unwrap()
        );
        assert_eq!(
            edge_projection(&db),
            fresh_edges("sweep-batches-fresh", &files)
        );
    }

    /// The orphan sweep resolves new base edges on a sync with nothing
    /// changed, so the stage recomputes after it (W7-14).
    #[test]
    fn the_orphan_sweep_recomputes_the_synthesized_edges() {
        let dir = TestDir::new("synthesis-sweep");
        let db = default_db_path(dir.path()).unwrap();
        write_files(dir.path(), &[SYNTH_SCENE, SYNTH_RENDER]);
        sync_changed_paths(dir.path(), &db, [SYNTH_SCENE.0, SYNTH_RENDER.0]).unwrap();
        plant_stale_synthesized_edge(&db, "triggerPaint", "onUpdate");
        Store::open(&db)
            .unwrap()
            .set_resolution_incomplete()
            .unwrap();
        assert_eq!(
            synthesis_marker(&db).as_deref(),
            Some(codegraph_resolve::synthesis::VERSION)
        );

        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert!(
            !Store::open(&db)
                .unwrap()
                .is_resolution_incomplete()
                .unwrap()
        );
        assert_eq!(
            edge_projection(&db),
            fresh_edges("synthesis-sweep-fresh", &[SYNTH_SCENE, SYNTH_RENDER])
        );
    }

    /// The orphan sweep withdraws the synthesis marker before its first
    /// write (W7-14): a sync that stops after sweeping leaves it away, and
    /// the next sync, with nothing to sweep, replaces a stale synthesized
    /// edge.
    #[test]
    fn an_orphan_sweep_withdraws_the_synthesis_marker() {
        let dir = TestDir::new("synthesis-sweep-stop");
        let db = default_db_path(dir.path()).unwrap();
        write_files(dir.path(), &[SYNTH_SCENE, SYNTH_RENDER]);
        sync_changed_paths(dir.path(), &db, [SYNTH_SCENE.0, SYNTH_RENDER.0]).unwrap();
        plant_stale_synthesized_edge(&db, "triggerPaint", "onUpdate");
        Store::open(&db)
            .unwrap()
            .set_resolution_incomplete()
            .unwrap();

        FAIL_BEFORE_SYNTHESIS.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, Vec::<&str>::new());
        FAIL_BEFORE_SYNTHESIS.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert!(
            !Store::open(&db)
                .unwrap()
                .is_resolution_incomplete()
                .unwrap()
        );
        assert_eq!(synthesis_marker(&db), None);

        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(
            edge_projection(&db),
            fresh_edges("synthesis-sweep-stop-fresh", &[SYNTH_SCENE, SYNTH_RENDER])
        );
    }

    /// A file that changed on disk since it was indexed feeds no pass until
    /// its own sync (W7-14): its old nodes' lines would slice its new text.
    /// Its lines need not have moved for that: the stage cannot tell. A sync
    /// of another file keeps the field step whose inputs it left alone
    /// (W9-00 row 27), so the channel the step found while the scene read as
    /// indexed stays, beside the scene's indexed nodes, and nothing slices
    /// the drifted text; a step that runs again reads the scene as absent.
    #[test]
    fn a_drifted_file_feeds_no_synthesis_until_its_sync() {
        const SCENE_DRIFTED: (&str, &str) = (
            "src/scene.ts",
            "type Callback = () => void;\nexport class Scene {\n  private callbacks = new Set<Callback>();\n  onUpdate(cb: Callback) {\n    this.callbacks.add(cb);\n  }\n  triggerUpdate() {\n    for (const callback of this.callbacks) callback();\n  }\n}\n",
        );
        const OTHER: (&str, &str) = ("src/other.ts", "export const other = 1;\n");
        const OTHER_EDITED: (&str, &str) = ("src/other.ts", "export const other = 2;\n");
        let dir = TestDir::new("synthesis-drift");
        let db = default_db_path(dir.path()).unwrap();
        write_files(dir.path(), &[SYNTH_SCENE, SYNTH_RENDER, OTHER]);
        sync_changed_paths(dir.path(), &db, [SYNTH_SCENE.0, SYNTH_RENDER.0, OTHER.0]).unwrap();
        assert_eq!(synthesized_edges(&db).len(), 1);

        // The scene drifts; a sync of another file keeps the field step.
        write_files(dir.path(), &[SCENE_DRIFTED, OTHER_EDITED]);
        let kept = sync_changed_paths(dir.path(), &db, [OTHER_EDITED.0]).unwrap();
        assert!(
            !ran_step(&stage_of(&kept), "fieldEdges"),
            "{:?}",
            kept.synthesis
        );
        assert_eq!(synthesized_edges(&db).len(), 1);

        // A sync whose field step runs again (its record no longer reads)
        // reads the drifted scene as absent and hides the channel.
        Store::open(&db)
            .unwrap()
            .set_project_metadata(
                &format!(
                    "{}fieldEdges",
                    codegraph_resolve::synthesis::PASS_KEY_PREFIX
                ),
                "{}",
            )
            .unwrap();
        write_files(dir.path(), &[OTHER]);
        let rerun = sync_changed_paths(dir.path(), &db, [OTHER.0]).unwrap();
        assert!(
            ran_step(&stage_of(&rerun), "fieldEdges"),
            "{:?}",
            rerun.synthesis
        );
        assert_eq!(synthesized_edges(&db), Vec::<String>::new());
        write_files(dir.path(), &[OTHER_EDITED]);
        sync_changed_paths(dir.path(), &db, [OTHER_EDITED.0]).unwrap();

        // Its own sync brings the channel back, as a fresh index has it.
        sync_changed_paths(dir.path(), &db, [SCENE_DRIFTED.0]).unwrap();
        assert_eq!(synthesized_edges(&db).len(), 1);
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "synthesis-drift-fresh",
                &[SCENE_DRIFTED, SYNTH_RENDER, OTHER_EDITED]
            )
        );
    }

    /// A sync with no transaction around it can fail after its mutations
    /// (W4a-F3): the module-surface marker its first mutation withdrew stays
    /// away, so the next sync, with nothing changed or with an unrelated
    /// change, reconciles every JavaScript-family file and restores it.
    #[test]
    fn a_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        const A: (&str, &str) = (
            "src/a.ts",
            "export function safeParse(value: unknown) {\n  return value;\n}\n",
        );
        const B: (&str, &str) = (
            "src/b.ts",
            "export function safeParse(value: unknown) {\n  return [value];\n}\n",
        );
        const USE: (&str, &str) = (
            "src/use.ts",
            "import * as z from './external';\n\nexport function check() {\n  return z.core.safeParse(1);\n}\n",
        );
        const TO_A: (&str, &str) = ("src/external.ts", "export * as core from './a';\n");
        const TO_B: (&str, &str) = ("src/external.ts", "export * as core from './b';\n");
        const OTHER: (&str, &str) = ("src/other.ts", "export const other = 1;\n");
        const OTHER_EDITED: (&str, &str) = ("src/other.ts", "export const other = 2;\n");
        let version = Some(codegraph_resolve::module_surface::VERSION.to_string());

        let dir = TestDir::new("surface-fail");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [A, B, TO_A, USE, OTHER];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(surface_marker(&db), version);

        let fail_once = |paths: &[&str]| {
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, paths.iter().copied());
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                surface_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );
        };

        // The barrel moves to `b`; the sync fails before resolving, and a
        // sync with nothing changed reconciles.
        write_files(dir.path(), &[TO_B]);
        fail_once(&["src/external.ts"]);
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(surface_marker(&db), version);
        assert_eq!(
            edge_projection(&db),
            fresh_edges("surface-fail-fresh-b", &[A, B, TO_B, USE, OTHER])
        );

        // Back to `a`, failing again; an unrelated change reconciles.
        write_files(dir.path(), &[TO_A]);
        fail_once(&["src/external.ts"]);
        write_files(dir.path(), &[OTHER_EDITED]);
        sync_changed_paths(dir.path(), &db, ["src/other.ts"]).unwrap();
        assert_eq!(surface_marker(&db), version);
        assert_eq!(
            edge_projection(&db),
            fresh_edges("surface-fail-fresh-a", &[A, B, TO_A, USE, OTHER_EDITED])
        );
    }

    fn cpp_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::cpp_dependents::VERSION_KEY)
            .unwrap()
    }

    const CPP_LISTS: (&str, &str) = (
        "db/lists.hpp",
        "namespace leveldb {\nclass SkipList {\n public:\n  void Insert(int key) {}\n};\nclass OtherList {\n public:\n  void Insert(int key) {}\n};\n}  // namespace leveldb\n",
    );
    const CPP_LISTS_BODY_EDIT: (&str, &str) = (
        "db/lists.hpp",
        "namespace leveldb {\nclass SkipList {\n public:\n  void Insert(int key) { (void)key; }\n};\nclass OtherList {\n public:\n  void Insert(int key) {}\n};\n}  // namespace leveldb\n",
    );
    const CPP_TO_SKIP: (&str, &str) = (
        "db/aliases.hpp",
        "#include \"db/lists.hpp\"\nnamespace leveldb {\nusing Table = SkipList;\n}  // namespace leveldb\n",
    );
    const CPP_TO_OTHER: (&str, &str) = (
        "db/aliases.hpp",
        "#include \"db/lists.hpp\"\nnamespace leveldb {\nusing Table = OtherList;\n}  // namespace leveldb\n",
    );
    const CPP_USE: (&str, &str) = (
        "db/use.cc",
        "#include \"db/aliases.hpp\"\nnamespace leveldb {\nvoid Fill() {\n  Table table;\n  table.Insert(1);\n}\n}  // namespace leveldb\n",
    );
    const CPP_OTHER: (&str, &str) = ("db/other.cc", "int other() { return 1; }\n");
    const CPP_OTHER_EDITED: (&str, &str) = ("db/other.cc", "int other() { return 2; }\n");

    /// W4-CPP-04: a sync failing after its mutations leaves the C/C++ marker
    /// away, so the next sync, with nothing changed or with an unrelated
    /// change, re-resolves every C/C++ file and restores it: `use.cc`, which
    /// the retargeted alias moves, ends where a fresh index puts it.
    #[test]
    fn a_cpp_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let version = Some(crate::cpp_dependents::VERSION.to_string());
        let dir = TestDir::new("cpp-surface-fail");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [CPP_LISTS, CPP_TO_SKIP, CPP_USE, CPP_OTHER];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(cpp_marker(&db), version);

        let fail_once = |paths: &[&str]| {
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, paths.iter().copied());
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                cpp_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );
        };

        write_files(dir.path(), &[CPP_TO_OTHER]);
        fail_once(&["db/aliases.hpp"]);
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(cpp_marker(&db), version);
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "cpp-surface-fail-fresh-other",
                &[CPP_LISTS, CPP_TO_OTHER, CPP_USE, CPP_OTHER]
            )
        );

        write_files(dir.path(), &[CPP_TO_SKIP]);
        fail_once(&["db/aliases.hpp"]);
        write_files(dir.path(), &[CPP_OTHER_EDITED]);
        sync_changed_paths(dir.path(), &db, ["db/other.cc"]).unwrap();
        assert_eq!(cpp_marker(&db), version);
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "cpp-surface-fail-fresh-skip",
                &[CPP_LISTS, CPP_TO_SKIP, CPP_USE, CPP_OTHER_EDITED]
            )
        );
    }

    fn java_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::java_heads::VERSION_KEY)
            .unwrap()
    }

    fn head_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(codegraph_resolve::java_scope::HEAD_ROW_KEY_PREFIX)
            .unwrap()
    }

    const JAVA_ROOT: (&str, &str) = (
        "src/app/Root.java",
        "package app;\n\npublic class Root {\n    protected void assist() { }\n}\n",
    );
    const JAVA_OTHER: (&str, &str) = (
        "src/app/Other.java",
        "package app;\n\npublic class Other {\n    protected void assist() { }\n}\n",
    );
    const JAVA_BASE_ROOT: (&str, &str) = (
        "src/app/Base.java",
        "package app;\n\npublic class Base extends Root {\n}\n",
    );
    const JAVA_BASE_OTHER: (&str, &str) = (
        "src/app/Base.java",
        "package app;\n\npublic class Base extends Other {\n}\n",
    );
    const JAVA_CHILD: (&str, &str) = (
        "src/app/Child.java",
        "package app;\n\npublic class Child extends Base {\n    void go() {\n        assist();\n    }\n}\n",
    );
    const JAVA_SPARE: (&str, &str) = (
        "src/app/Spare.java",
        "package app;\n\npublic class Spare { }\n",
    );
    const JAVA_SPARE_EDITED: (&str, &str) = (
        "src/app/Spare.java",
        "package app;\n\npublic class Spare {\n    int count;\n}\n",
    );

    /// W4-JVM-01: a sync failing after its mutations leaves the Java marker
    /// away, so the next sync, with nothing changed or with an unrelated
    /// change, re-resolves every Java file and rebuilds the head rows:
    /// `Child`'s bare call, which the changed base moves, ends where a fresh
    /// index puts it.
    #[test]
    fn a_java_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let version = Some(crate::java_heads::VERSION.to_string());
        let dir = TestDir::new("java-heads-fail");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            JAVA_ROOT,
            JAVA_OTHER,
            JAVA_BASE_ROOT,
            JAVA_CHILD,
            JAVA_SPARE,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(java_marker(&db), version);

        let fail_once = |paths: &[&str]| {
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, paths.iter().copied());
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                java_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );
        };

        write_files(dir.path(), &[JAVA_BASE_OTHER]);
        fail_once(&["src/app/Base.java"]);
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(java_marker(&db), version);
        let fresh = [
            JAVA_ROOT,
            JAVA_OTHER,
            JAVA_BASE_OTHER,
            JAVA_CHILD,
            JAVA_SPARE,
        ];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("java-heads-fail-other", &fresh)
        );
        assert!(
            edge_projection(&db)
                .iter()
                .any(|edge| edge.contains("Child::go -[calls]-> src/app/Other.java")),
            "{:#?}",
            edge_projection(&db)
        );

        write_files(dir.path(), &[JAVA_BASE_ROOT]);
        fail_once(&["src/app/Base.java"]);
        write_files(dir.path(), &[JAVA_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, ["src/app/Spare.java"]).unwrap();
        assert_eq!(java_marker(&db), version);
        let fresh = [
            JAVA_ROOT,
            JAVA_OTHER,
            JAVA_BASE_ROOT,
            JAVA_CHILD,
            JAVA_SPARE_EDITED,
        ];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("java-heads-fail-root", &fresh)
        );
    }

    /// W4-JVM-01: an index without the Java marker or its head rows (built
    /// before them) has every Java file re-resolved and every row rebuilt by
    /// its next sync: the bare call an older sync left without its edge comes
    /// back.
    #[test]
    fn an_index_without_the_java_marker_rebuilds_the_head_rows() {
        let version = Some(crate::java_heads::VERSION.to_string());
        let dir = TestDir::new("java-heads-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            JAVA_ROOT,
            JAVA_OTHER,
            JAVA_BASE_ROOT,
            JAVA_CHILD,
            JAVA_SPARE,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(java_marker(&db), version);
        let rows = head_rows(&db);
        assert_eq!(
            rows.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>(),
            [
                "java_type_heads:src/app/Base.java",
                "java_type_heads:src/app/Child.java"
            ]
        );
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE name = 'assist' AND qualified_name = 'app::Root::assist')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge an older sync lost");
            store
                .delete_project_metadata_with_prefix(
                    codegraph_resolve::java_scope::HEAD_ROW_KEY_PREFIX,
                )
                .unwrap();
            store
                .delete_project_metadata(crate::java_heads::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        write_files(dir.path(), &[JAVA_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, ["src/app/Spare.java"]).unwrap();
        assert_eq!(java_marker(&db), version);
        assert_eq!(head_rows(&db), rows);
        assert_eq!(edge_projection(&db), expected);
    }

    /// A sync of an index whose Java marker is current re-resolves only
    /// what its lanes call for: the marker is read before the sync's first
    /// change withdraws it, so an unrelated edit re-resolves no other Java
    /// file, and an edge a test removed by hand from one stays removed.
    #[test]
    fn a_java_sync_with_the_marker_current_re_resolves_no_unrelated_file() {
        let version = Some(crate::java_heads::VERSION.to_string());
        let dir = TestDir::new("java-heads-current");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            JAVA_ROOT,
            JAVA_OTHER,
            JAVA_BASE_ROOT,
            JAVA_CHILD,
            JAVA_SPARE,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(java_marker(&db), version);
        let rows = head_rows(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE name = 'assist' AND qualified_name = 'app::Root::assist')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge removed by hand");
        }
        let without = edge_projection(&db);
        write_files(dir.path(), &[JAVA_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, ["src/app/Spare.java"]).unwrap();
        assert_eq!(java_marker(&db), version);
        assert_eq!(head_rows(&db), rows);
        assert!(
            !edge_projection(&db)
                .iter()
                .any(|edge| edge.contains("Child::go -[calls]-> src/app/Root.java")),
            "an unrelated edit re-resolved Child.java: {:#?}",
            edge_projection(&db)
        );
        assert_eq!(
            edge_projection(&db)
                .into_iter()
                .filter(|edge| !edge.contains("Spare"))
                .collect::<Vec<_>>(),
            without
                .into_iter()
                .filter(|edge| !edge.contains("Spare"))
                .collect::<Vec<_>>()
        );
    }

    const JAVA_TB_OWN: (&str, &str) = (
        "src/o/Own.java",
        "package o;\n\npublic class Own {\n    public interface Reader {\n    }\n}\n",
    );
    const JAVA_TB_A_TOP: (&str, &str) = (
        "src/a/Top.java",
        "package a;\n\nimport o.Own;\n\npublic class Top extends Own {\n}\n",
    );
    /// A headless `Top` of no package read in package `zz`: its text block
    /// holds a line `package zz;`.
    const JAVA_TB_TOP: (&str, &str) = (
        "src/n/Top.java",
        "public class Top {\n    String s = \"\"\"\n        package zz;\n        \"\"\";\n}\n",
    );
    const JAVA_TB_TOP_PLAIN: (&str, &str) = (
        "src/n/Top.java",
        "public class Top {\n    String s = \"\"\"\n        pack zz;\n        \"\"\";\n}\n",
    );
    const JAVA_TB_MID: (&str, &str) = ("src/Mid.java", "public class Mid extends Top {\n}\n");
    const JAVA_TB_ANON: (&str, &str) = (
        "src/Anon.java",
        "public class Anon {\n    Object make() {\n        return new Mid() {\n            Reader r() { return null; }\n        };\n    }\n}\n",
    );

    /// An index whose Java head rows are of the previous version, which
    /// recorded no file's package as resolution reads it, rebuilds them on
    /// its next sync: the edit that moves the package a headless namesake is
    /// read in (a text block's `package zz;` line going) ends where a fresh
    /// index does, the anonymous class no longer inheriting `Own`'s `Reader`.
    #[test]
    fn an_index_of_java_head_rows_recording_no_read_package_rebuilds_them() {
        let version = Some(crate::java_heads::VERSION.to_string());
        let dir = TestDir::new("java-heads-read-package");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            JAVA_TB_OWN,
            JAVA_TB_A_TOP,
            JAVA_TB_TOP,
            JAVA_TB_MID,
            JAVA_TB_ANON,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(java_marker(&db), version);
        assert!(
            edge_projection(&db)
                .iter()
                .any(|edge| edge.contains("<Mid$anon@3>::r -[references]-> src/o/Own.java")),
            "the anonymous class inherits `Reader` while `Top` is read in `zz`"
        );
        // The rows a previous version wrote: none records a read package.
        {
            let store = Store::open(&db).unwrap();
            for (key, value) in head_rows(&db) {
                if value.contains("read_package") {
                    store.delete_project_metadata(&key).unwrap();
                }
            }
            store
                .set_project_metadata(crate::java_heads::VERSION_KEY, "2")
                .unwrap();
        }
        write_files(dir.path(), &[JAVA_TB_TOP_PLAIN]);
        sync_changed_paths(dir.path(), &db, ["src/n/Top.java"]).unwrap();
        assert_eq!(java_marker(&db), version);
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "java-heads-read-package-fresh",
                &[
                    JAVA_TB_OWN,
                    JAVA_TB_A_TOP,
                    JAVA_TB_TOP_PLAIN,
                    JAVA_TB_MID,
                    JAVA_TB_ANON
                ]
            )
        );
    }

    /// The files a sync refreshed whole, and those it refreshed at sites.
    fn whole_and_site_refreshes() -> (Vec<String>, Vec<String>) {
        let (whole, sites): (Vec<_>, Vec<_>) = take_dependent_refreshes()
            .into_iter()
            .partition(|refresh| refresh.whole);
        (
            whole.into_iter().map(|refresh| refresh.file).collect(),
            sites.into_iter().map(|refresh| refresh.file).collect(),
        )
    }

    const JAVA_TOKEN: (&str, &str) = (
        "src/app/Token.java",
        "package app;\n\npublic class Token<T> {\n    public Object type() { return null; }\n}\n",
    );
    const JAVA_TOKEN_RENAMED: (&str, &str) = (
        "src/app/Token.java",
        "package app;\n\npublic class TokenRenamed<T> {\n    public Object type() { return null; }\n}\n",
    );
    const JAVA_TOKEN_SUB: (&str, &str) = (
        "src/app/Sub.java",
        "package app;\n\npublic class Sub extends Token<String> {\n    void go() {\n        type();\n    }\n}\n",
    );
    const JAVA_TOKEN_USE: (&str, &str) = (
        "src/app/Use.java",
        "package app;\n\npublic class Use {\n    Object make() {\n        return new Token<String>() { }.type();\n    }\n\n    void other() {\n        make();\n    }\n}\n",
    );

    /// A Java type whose head names nothing contributes no name to an
    /// ancestor walk, so renaming one moves no walk of the anonymous classes
    /// instantiating it, or of its subclasses: the sync sends the anonymous
    /// class's file nowhere whole (its references to the renamed type still
    /// go back by site; the subclass's file goes whole by the class-head
    /// lane, W5-07, whose seed the renamed type is) and ends where a fresh
    /// index does.
    #[test]
    fn a_headless_java_type_renamed_sends_no_anonymous_class_file_whole() {
        let dir = TestDir::new("java-headless-renamed");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [JAVA_TOKEN, JAVA_TOKEN_SUB, JAVA_TOKEN_USE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        take_dependent_refreshes();
        write_files(dir.path(), &[JAVA_TOKEN_RENAMED]);
        sync_changed_paths(dir.path(), &db, ["src/app/Token.java"]).unwrap();
        let (whole, _) = whole_and_site_refreshes();
        assert!(
            !whole.iter().any(|file| file == "src/app/Use.java"),
            "files sent whole: {whole:?}"
        );
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "java-headless-renamed-fresh",
                &[JAVA_TOKEN_RENAMED, JAVA_TOKEN_SUB, JAVA_TOKEN_USE]
            )
        );
        write_files(dir.path(), &[JAVA_TOKEN]);
        sync_changed_paths(dir.path(), &db, ["src/app/Token.java"]).unwrap();
        let (whole, _) = whole_and_site_refreshes();
        assert!(
            !whole.iter().any(|file| file == "src/app/Use.java"),
            "files sent whole: {whole:?}"
        );
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "java-headless-renamed-back-fresh",
                &[JAVA_TOKEN, JAVA_TOKEN_SUB, JAVA_TOKEN_USE]
            )
        );
    }

    const JAVA_NS_OWN: (&str, &str) = (
        "src/o/Own.java",
        "package o;\n\npublic class Own {\n    public interface Reader {\n    }\n}\n",
    );
    const JAVA_NS_A_TOP: (&str, &str) = (
        "src/a/Top.java",
        "package a;\n\nimport o.Own;\n\npublic class Top extends Own {\n}\n",
    );
    const JAVA_NS_B_TOP: (&str, &str) = ("src/b/Top.java", "package b;\n\npublic class Top {\n}\n");
    const JAVA_NS_MID: (&str, &str) = (
        "src/c/Mid.java",
        "package c;\n\npublic class Mid extends Top {\n}\n",
    );
    const JAVA_NS_MID_IMPORTING: (&str, &str) = (
        "src/c/Mid.java",
        "package c;\n\nimport a.Top;\n\npublic class Mid extends Top {\n}\n",
    );
    /// The anonymous class instantiating `Mid` reads the nested `Reader`;
    /// `other` and `helper` are outside it.
    const JAVA_NS_LEAF: (&str, &str) = (
        "src/g/Leaf.java",
        "package g;\n\nimport c.Mid;\n\npublic class Leaf {\n    Object make() {\n        return new Mid() {\n            Reader r() { return null; }\n        };\n    }\n\n    void other() {\n        helper();\n    }\n\n    void helper() { }\n}\n",
    );
    const JAVA_NS_C_TOP: (&str, &str) = ("src/c/Top.java", "package c;\n\npublic class Top {\n}\n");
    const JAVA_NS_D_TOP: (&str, &str) = ("src/d/Top.java", "package d;\n\npublic class Top {\n}\n");

    /// A headless `Top` appearing in `Mid`'s package narrows what `Mid`'s
    /// `Top` means, so the anonymous class instantiating `Mid` loses `Own`'s
    /// `Reader`: the sync re-resolves the references inside the types whose
    /// walks pass `Mid`'s head, at their sites, so an edge outside them that
    /// a test removed by hand stays removed. (`Mid`'s file and the other
    /// `Top`s' go whole by the class-head lane, W5-07, whose seed the new
    /// `Top` is.)
    #[test]
    fn a_headless_java_namesake_narrowing_a_head_re_resolves_the_sites_inside_its_dependents() {
        let dir = TestDir::new("java-headless-narrows");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            JAVA_NS_OWN,
            JAVA_NS_A_TOP,
            JAVA_NS_B_TOP,
            JAVA_NS_MID,
            JAVA_NS_LEAF,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let removed = "src/g/Leaf.java:g::Leaf::other -[calls]-> src/g/Leaf.java:g::Leaf::helper";
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE qualified_name = 'g::Leaf::helper')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge removed by hand");
        }
        take_dependent_refreshes();
        write_files(dir.path(), &[JAVA_NS_C_TOP]);
        sync_changed_paths(dir.path(), &db, ["src/c/Top.java"]).unwrap();
        let (whole, sites) = whole_and_site_refreshes();
        assert!(
            !whole.iter().any(|file| file == "src/g/Leaf.java"),
            "files sent whole: {whole:?}"
        );
        assert!(
            sites.iter().any(|file| file == "src/g/Leaf.java"),
            "the anonymous class's sites: {sites:?}"
        );
        let fresh = fresh_edges(
            "java-headless-narrows-fresh",
            &[
                JAVA_NS_OWN,
                JAVA_NS_A_TOP,
                JAVA_NS_B_TOP,
                JAVA_NS_MID,
                JAVA_NS_LEAF,
                JAVA_NS_C_TOP,
            ],
        );
        assert!(
            fresh.iter().any(|edge| edge.starts_with(removed)),
            "{fresh:#?}"
        );
        assert_eq!(
            edge_projection(&db),
            fresh
                .into_iter()
                .filter(|edge| !edge.starts_with(removed))
                .collect::<Vec<_>>()
        );
    }

    /// A headless `Top` appearing in a package no head writing `Top` reaches
    /// moves no written name's meaning (`Mid` imports `a.Top`), so the Java
    /// head lane re-resolves nothing: the anonymous class's file is not
    /// refreshed at all. (`Mid`'s file and the other `Top`s' go whole by the
    /// class-head lane, W5-07, whose seed the new `Top` is.)
    #[test]
    fn a_headless_java_namesake_out_of_every_heads_reach_re_resolves_no_dependent() {
        let dir = TestDir::new("java-headless-out-of-reach");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            JAVA_NS_OWN,
            JAVA_NS_A_TOP,
            JAVA_NS_B_TOP,
            JAVA_NS_MID_IMPORTING,
            JAVA_NS_LEAF,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        take_dependent_refreshes();
        write_files(dir.path(), &[JAVA_NS_D_TOP]);
        sync_changed_paths(dir.path(), &db, ["src/d/Top.java"]).unwrap();
        let (whole, sites) = whole_and_site_refreshes();
        assert!(
            !whole
                .iter()
                .chain(&sites)
                .any(|file| file == "src/g/Leaf.java"),
            "the anonymous class's file was refreshed: whole {whole:?}, sites {sites:?}"
        );
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "java-headless-out-of-reach-fresh",
                &[
                    JAVA_NS_OWN,
                    JAVA_NS_A_TOP,
                    JAVA_NS_B_TOP,
                    JAVA_NS_MID_IMPORTING,
                    JAVA_NS_LEAF,
                    JAVA_NS_D_TOP,
                ]
            )
        );
    }

    const JAVA_TOKEN_USE_HELPER: (&str, &str) = (
        "src/app/Use.java",
        "package app;\n\npublic class Use {\n    Object make() {\n        return new Token<String>() {\n            void m() {\n                helper();\n            }\n\n            Use owner() { return null; }\n        };\n    }\n\n    void helper() { }\n}\n",
    );

    /// Renaming a headless type moves no name a head writes in the
    /// anonymous classes instantiating it, so the Java head lane re-resolves
    /// nothing inside them: a type reference in one's body that a test
    /// removed by hand stays removed (the references to the renamed type go
    /// back by site). The anonymous class loses its resolved supertype,
    /// though, which moves where a bare call in it stops
    /// ([`codegraph_resolve::enclosing_members`]): its calls are retried,
    /// and one removed by hand comes back.
    #[test]
    fn a_headless_java_type_renamed_re_resolves_only_the_calls_inside_its_anonymous_classes() {
        let dir = TestDir::new("java-headless-renamed-inside");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [JAVA_TOKEN, JAVA_TOKEN_USE_HELPER];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let removed = "src/app/Use.java:app::Use::make::<Token$anon@5>::owner -[references]-> src/app/Use.java:app::Use ";
        let call = "src/app/Use.java:app::Use::make::<Token$anon@5>::m -[calls]-> src/app/Use.java:app::Use::helper";
        for edge in [removed, call] {
            assert!(
                edge_projection(&db)
                    .iter()
                    .any(|held| held.starts_with(edge)),
                "{edge}: {:#?}",
                edge_projection(&db)
            );
        }
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE qualified_name = 'app::Use::helper')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge removed by hand");
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'references' AND source = (SELECT id FROM nodes \
                     WHERE qualified_name = 'app::Use::make::<Token$anon@5>::owner')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the type reference removed by hand");
        }
        write_files(dir.path(), &[JAVA_TOKEN_RENAMED]);
        sync_changed_paths(dir.path(), &db, ["src/app/Token.java"]).unwrap();
        let fresh = fresh_edges(
            "java-headless-renamed-inside-fresh",
            &[JAVA_TOKEN_RENAMED, JAVA_TOKEN_USE_HELPER],
        );
        for edge in [removed, call] {
            assert!(
                fresh.iter().any(|held| held.starts_with(edge)),
                "{fresh:#?}"
            );
        }
        assert_eq!(
            edge_projection(&db),
            fresh
                .into_iter()
                .filter(|edge| !edge.starts_with(removed))
                .collect::<Vec<_>>()
        );
    }

    /// A head's meaning that moves only among types whose heads write
    /// nothing moves no walk: once the text block's package line goes,
    /// `Mid` in package `zz` means both headless `Top`s instead of the one
    /// read in `zz`, and the Java head lane re-resolves nothing inside the
    /// anonymous class instantiating `Mid`, so a call there that a test
    /// removed by hand stays removed.
    #[test]
    fn a_java_meaning_moving_among_headless_types_re_resolves_nothing() {
        let dir = TestDir::new("java-headless-meaning");
        let db = default_db_path(dir.path()).unwrap();
        let b_top = ("src/b/Top.java", "package b;\n\npublic class Top {\n}\n");
        let mid = (
            "src/zz/Mid.java",
            "package zz;\n\npublic class Mid extends Top {\n}\n",
        );
        let leaf = (
            "src/g/Leaf.java",
            "package g;\n\nimport zz.Mid;\n\npublic class Leaf {\n    Object make() {\n        return new Mid() {\n            void m() {\n                helper();\n            }\n        };\n    }\n\n    void helper() { }\n}\n",
        );
        let initial = [b_top, JAVA_TB_TOP, mid, leaf];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let removed = "src/g/Leaf.java:g::Leaf::make::<Mid$anon@7>::m -[calls]-> src/g/Leaf.java:g::Leaf::helper";
        assert!(
            edge_projection(&db)
                .iter()
                .any(|edge| edge.starts_with(removed)),
            "{:#?}",
            edge_projection(&db)
        );
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE qualified_name = 'g::Leaf::helper')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge removed by hand");
        }
        write_files(dir.path(), &[JAVA_TB_TOP_PLAIN]);
        sync_changed_paths(dir.path(), &db, ["src/n/Top.java"]).unwrap();
        let fresh = fresh_edges(
            "java-headless-meaning-fresh",
            &[b_top, JAVA_TB_TOP_PLAIN, mid, leaf],
        );
        assert!(
            fresh.iter().any(|edge| edge.starts_with(removed)),
            "{fresh:#?}"
        );
        assert_eq!(
            edge_projection(&db),
            fresh
                .into_iter()
                .filter(|edge| !edge.starts_with(removed))
                .collect::<Vec<_>>()
        );
    }

    /// A headless file declaring again every name the heads of two files
    /// of many on-demand imports extend changes the types of each name, so
    /// the Java head lane asks, for each name, what its writers' scopes
    /// mean by it. It reads each writer file's package and imports a fixed
    /// number of times however many of the names its heads write: here
    /// once, for that file's scope keys.
    #[test]
    fn a_java_namesake_change_reads_each_writer_scope_a_fixed_number_of_times() {
        const IMPORTS: usize = 2_000;
        const NAMES: usize = 300;
        const WRITERS: usize = 2;
        const READS_PER_SCOPE: usize = 1;
        let declaring = |package: &str| {
            let mut text = format!("package {package};\n\n");
            for j in 0..NAMES {
                text.push_str(&format!("class N{j} {{\n}}\n"));
            }
            text
        };
        let writing = |file: usize| {
            let mut text = format!("package q{file};\n\n");
            for k in 0..IMPORTS {
                text.push_str(&format!("import z{k}.*;\n"));
            }
            text.push('\n');
            for j in 0..NAMES {
                text.push_str(&format!("class C{j} extends N{j} {{\n}}\n"));
            }
            text
        };
        let (a, b, x) = (declaring("a"), declaring("b"), declaring("x"));
        let writers: Vec<(String, String)> = (0..WRITERS)
            .map(|file| (format!("src/q{file}/Big.java"), writing(file)))
            .collect();
        let mut initial = vec![
            ("src/a/All.java", a.as_str()),
            ("src/b/All.java", b.as_str()),
        ];
        initial.extend(
            writers
                .iter()
                .map(|(path, text)| (path.as_str(), text.as_str())),
        );
        let dir = TestDir::new("java-namesake-writer-scopes");
        let db = default_db_path(dir.path()).unwrap();
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        take_java_writer_scope_names();
        let added = ("src/x/All.java", x.as_str());
        write_files(dir.path(), &[added]);
        sync_changed_paths(dir.path(), &db, [added.0]).unwrap();
        let read = take_java_writer_scope_names();
        let bound = READS_PER_SCOPE * WRITERS * (1 + IMPORTS);
        assert!(
            read > 0 && read <= bound,
            "writer scope names read: {read}, bound {bound}"
        );
        initial.push(added);
        assert_eq!(
            edge_projection(&db),
            fresh_edges("java-namesake-writer-scopes-fresh", &initial)
        );
    }

    /// A headless file declaring again the name the heads of many files,
    /// each in its own package with its own on-demand imports, extend
    /// changes that name's types, so the Java head lane asks what each
    /// writer file's scope means by it. It holds the keys of one writer
    /// scope at a time, however many distinct scopes write the name.
    #[test]
    fn a_java_namesake_change_holds_one_writer_scopes_keys_at_a_time() {
        const WRITERS: usize = 40;
        const IMPORTS: usize = 30;
        const HELD_AT_ONCE: usize = 1;
        let writing = |file: usize| {
            let mut text = format!("package q{file};\n\n");
            for k in 0..IMPORTS {
                text.push_str(&format!("import z{file}_{k}.*;\n"));
            }
            text.push_str(&format!("\nclass C{file} extends N0 {{\n}}\n"));
            text
        };
        let writers: Vec<(String, String)> = (0..WRITERS)
            .map(|file| (format!("src/q{file}/W.java"), writing(file)))
            .collect();
        let mut initial = vec![
            ("src/a/All.java", "package a;\n\nclass N0 {\n}\n"),
            ("src/b/All.java", "package b;\n\nclass N0 {\n}\n"),
        ];
        initial.extend(
            writers
                .iter()
                .map(|(path, text)| (path.as_str(), text.as_str())),
        );
        let dir = TestDir::new("java-namesake-writer-keys");
        let db = default_db_path(dir.path()).unwrap();
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        take_java_writer_scope_names();
        take_java_writer_keys_held_at_once();
        let added = ("src/x/All.java", "package x;\n\nclass N0 {\n}\n");
        write_files(dir.path(), &[added]);
        sync_changed_paths(dir.path(), &db, [added.0]).unwrap();
        assert!(take_java_writer_scope_names() > 0, "no writer scope read");
        let held = take_java_writer_keys_held_at_once();
        assert!(
            held <= HELD_AT_ONCE,
            "writer scope keys sets held at once: {held}, bound {HELD_AT_ONCE}"
        );
        initial.push(added);
        assert_eq!(
            edge_projection(&db),
            fresh_edges("java-namesake-writer-keys-fresh", &initial)
        );
    }

    /// A headless file declaring again the name the heads of two files
    /// extend changes that name's types, so the Java head lane reads what
    /// those files' scopes mean by it. Beside the changed file's own old
    /// row, it reads only those two stored rows with their scopes, however
    /// many other files' heads name something under their own imports.
    #[test]
    fn a_java_namesake_change_reads_only_the_writer_rows_with_their_scopes() {
        const WRITERS: usize = 2;
        const OTHERS: usize = 60;
        const IMPORTS: usize = 30;
        let file = |package: &str, owner: &str, class: &str, base: &str| {
            let mut text = format!("package {package};\n\n");
            for k in 0..IMPORTS {
                text.push_str(&format!("import {owner}{k}.*;\n"));
            }
            text.push_str(&format!("\nclass {class} extends {base} {{\n}}\n"));
            text
        };
        let mut files: Vec<(String, String)> = (0..WRITERS)
            .map(|w| {
                (
                    format!("src/q{w}/W.java"),
                    file(&format!("q{w}"), &format!("z{w}_"), &format!("C{w}"), "N0"),
                )
            })
            .collect();
        files.extend((0..OTHERS).map(|u| {
            (
                format!("src/r{u}/O.java"),
                file(
                    &format!("r{u}"),
                    &format!("y{u}_"),
                    &format!("D{u}"),
                    "Base",
                ),
            )
        }));
        let mut initial = vec![
            ("src/a/All.java", "package a;\n\nclass N0 {\n}\n"),
            ("src/b/All.java", "package b;\n\nclass N0 {\n}\n"),
        ];
        initial.extend(
            files
                .iter()
                .map(|(path, text)| (path.as_str(), text.as_str())),
        );
        let dir = TestDir::new("java-namesake-scoped-rows");
        let db = default_db_path(dir.path()).unwrap();
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        take_java_writer_scope_names();
        take_java_scoped_rows_read();
        let added = ("src/x/All.java", "package x;\n\nclass N0 {\n}\n");
        write_files(dir.path(), &[added]);
        sync_changed_paths(dir.path(), &db, [added.0]).unwrap();
        assert!(take_java_writer_scope_names() > 0, "no writer scope read");
        let read = take_java_scoped_rows_read();
        let bound = WRITERS + 1;
        assert!(
            read <= bound,
            "stored rows read with their scopes: {read}, bound {bound}"
        );
        initial.push(added);
        assert_eq!(
            edge_projection(&db),
            fresh_edges("java-namesake-scoped-rows-fresh", &initial)
        );
    }

    /// A headless file declaring again the name the heads of many files
    /// extend changes that name's types, so the Java head lane asks what
    /// each writer file's scope means by it. Each file has many on-demand
    /// imports of its own and one of the package declaring the name; of
    /// each file's keys the lane keeps only that one, the only one a part
    /// of the name can be seen through, however many the file has.
    #[test]
    fn a_java_namesake_change_keeps_only_the_writer_keys_a_part_is_seen_through() {
        const WRITERS: usize = 40;
        const IMPORTS: usize = 30;
        const SEEN_PER_WRITER: usize = 1;
        let writing = |file: usize| {
            let mut text = format!("package q{file};\n\nimport a.*;\n");
            for k in 0..IMPORTS {
                text.push_str(&format!("import z{file}_{k}.*;\n"));
            }
            text.push_str(&format!("\nclass C{file} extends N0 {{\n}}\n"));
            text
        };
        let writers: Vec<(String, String)> = (0..WRITERS)
            .map(|file| (format!("src/q{file}/W.java"), writing(file)))
            .collect();
        let mut initial = vec![
            ("src/a/All.java", "package a;\n\nclass N0 {\n}\n"),
            ("src/b/All.java", "package b;\n\nclass N0 {\n}\n"),
        ];
        initial.extend(
            writers
                .iter()
                .map(|(path, text)| (path.as_str(), text.as_str())),
        );
        let dir = TestDir::new("java-namesake-writer-keys-kept");
        let db = default_db_path(dir.path()).unwrap();
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        take_java_writer_scope_names();
        take_java_writer_keys_kept();
        let added = ("src/x/All.java", "package x;\n\nclass N0 {\n}\n");
        write_files(dir.path(), &[added]);
        sync_changed_paths(dir.path(), &db, [added.0]).unwrap();
        assert!(take_java_writer_scope_names() > 0, "no writer scope read");
        let kept = take_java_writer_keys_kept();
        let bound = SEEN_PER_WRITER * WRITERS;
        assert!(
            kept > 0 && kept <= bound,
            "writer scope keys kept: {kept}, bound {bound}"
        );
        initial.push(added);
        assert_eq!(
            edge_projection(&db),
            fresh_edges("java-namesake-writer-keys-kept-fresh", &initial)
        );
    }

    /// A headless file declaring again every name the heads of two files
    /// extend, each name already declared in three packages, changes the
    /// types of each name, so the Java head lane compares what both
    /// writer files mean by each name before and after. It holds one
    /// name's types at a time, however many names the two files write.
    #[test]
    fn a_java_namesake_change_holds_one_names_types_at_a_time() {
        const PACKAGES: usize = 3;
        const NAMES: usize = 200;
        const WRITERS: usize = 2;
        let declaring = |package: &str| {
            let mut text = format!("package {package};\n\n");
            for j in 0..NAMES {
                text.push_str(&format!("class N{j} {{\n}}\n"));
            }
            text
        };
        let writing = |file: usize| {
            let mut text = format!("package q{file};\n\nimport p0.*;\n\n");
            for j in 0..NAMES {
                text.push_str(&format!("class C{j} extends N{j} {{\n}}\n"));
            }
            text
        };
        let declared: Vec<(String, String)> = (0..PACKAGES)
            .map(|p| (format!("src/p{p}/All.java"), declaring(&format!("p{p}"))))
            .collect();
        let writers: Vec<(String, String)> = (0..WRITERS)
            .map(|file| (format!("src/q{file}/Big.java"), writing(file)))
            .collect();
        let mut initial: Vec<(&str, &str)> = declared
            .iter()
            .chain(&writers)
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect();
        let dir = TestDir::new("java-namesake-types-held");
        let db = default_db_path(dir.path()).unwrap();
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        take_java_writer_scope_names();
        take_java_namesakes_held_at_once();
        let x = declaring("x");
        let added = ("src/x/All.java", x.as_str());
        write_files(dir.path(), &[added]);
        sync_changed_paths(dir.path(), &db, [added.0]).unwrap();
        assert!(take_java_writer_scope_names() > 0, "no writer scope read");
        let held = take_java_namesakes_held_at_once();
        let bound = PACKAGES + (PACKAGES + 1);
        assert!(
            held > 0 && held <= bound,
            "seed name types held at once: {held}, bound {bound}"
        );
        initial.push(added);
        assert_eq!(
            edge_projection(&db),
            fresh_edges("java-namesake-types-held-fresh", &initial)
        );
    }

    fn kotlin_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::kotlin_surfaces::VERSION_KEY)
            .unwrap()
    }

    fn kotlin_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(codegraph_resolve::kotlin_scope::SURFACE_ROW_KEY_PREFIX)
            .unwrap()
    }

    const KOTLIN_ROOT: (&str, &str) = (
        "src/app/Root.kt",
        "package app\n\nopen class Root {\n    fun assist() { }\n}\n",
    );
    const KOTLIN_OTHER: (&str, &str) = (
        "src/app/Other.kt",
        "package app\n\nopen class Other {\n    fun assist() { }\n}\n",
    );
    const KOTLIN_BASE_ROOT: (&str, &str) = (
        "src/app/Base.kt",
        "package app\n\nopen class Base : Root()\n",
    );
    const KOTLIN_BASE_OTHER: (&str, &str) = (
        "src/app/Base.kt",
        "package app\n\nopen class Base : Other()\n",
    );
    const KOTLIN_CHILD: (&str, &str) = (
        "src/app/Child.kt",
        "package app\n\nclass Child : Base() {\n    fun go() {\n        assist()\n    }\n}\n",
    );
    const KOTLIN_SPARE: (&str, &str) = ("src/app/Spare.kt", "package app\n\nclass Spare\n");
    const KOTLIN_SPARE_EDITED: (&str, &str) = (
        "src/app/Spare.kt",
        "package app\n\nclass Spare {\n    val count = 1\n}\n",
    );

    /// W4-JVM-03: a sync failing after its mutations leaves the Kotlin
    /// marker away, so the next sync, with nothing changed or with an
    /// unrelated change, re-resolves every Kotlin file and rebuilds the
    /// surface rows: `Child`'s bare call, which the changed base moves, ends
    /// where a fresh index puts it.
    #[test]
    fn a_kotlin_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let version = Some(crate::kotlin_surfaces::VERSION.to_string());
        let dir = TestDir::new("kotlin-surface-fail");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            KOTLIN_ROOT,
            KOTLIN_OTHER,
            KOTLIN_BASE_ROOT,
            KOTLIN_CHILD,
            KOTLIN_SPARE,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(kotlin_marker(&db), version);

        let fail_once = |paths: &[&str]| {
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, paths.iter().copied());
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                kotlin_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );
        };

        write_files(dir.path(), &[KOTLIN_BASE_OTHER]);
        fail_once(&["src/app/Base.kt"]);
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(kotlin_marker(&db), version);
        let fresh = [
            KOTLIN_ROOT,
            KOTLIN_OTHER,
            KOTLIN_BASE_OTHER,
            KOTLIN_CHILD,
            KOTLIN_SPARE,
        ];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("kotlin-surface-fail-other", &fresh)
        );
        assert!(
            edge_projection(&db)
                .iter()
                .any(|edge| edge.contains("Child::go -[calls]-> src/app/Other.kt")),
            "{:#?}",
            edge_projection(&db)
        );

        write_files(dir.path(), &[KOTLIN_BASE_ROOT]);
        fail_once(&["src/app/Base.kt"]);
        write_files(dir.path(), &[KOTLIN_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, ["src/app/Spare.kt"]).unwrap();
        assert_eq!(kotlin_marker(&db), version);
        let fresh = [
            KOTLIN_ROOT,
            KOTLIN_OTHER,
            KOTLIN_BASE_ROOT,
            KOTLIN_CHILD,
            KOTLIN_SPARE_EDITED,
        ];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("kotlin-surface-fail-root", &fresh)
        );
    }

    /// W4-JVM-03: an index without the Kotlin marker or its surface rows
    /// (built before them) has every Kotlin file re-resolved and every row
    /// rebuilt by its next sync: the bare call an older sync left without
    /// its edge comes back.
    #[test]
    fn an_index_without_the_kotlin_marker_rebuilds_the_surface_rows() {
        let version = Some(crate::kotlin_surfaces::VERSION.to_string());
        let dir = TestDir::new("kotlin-surface-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            KOTLIN_ROOT,
            KOTLIN_OTHER,
            KOTLIN_BASE_ROOT,
            KOTLIN_CHILD,
            KOTLIN_SPARE,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(kotlin_marker(&db), version);
        let rows = kotlin_rows(&db);
        assert!(
            rows.iter()
                .any(|(key, _)| key == "kotlin_surface:src/app/Base.kt"),
            "{rows:#?}"
        );
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE qualified_name = 'app::Root::assist')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge an older sync lost");
            store
                .delete_project_metadata_with_prefix(
                    codegraph_resolve::kotlin_scope::SURFACE_ROW_KEY_PREFIX,
                )
                .unwrap();
            store
                .delete_project_metadata(crate::kotlin_surfaces::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        write_files(dir.path(), &[KOTLIN_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, ["src/app/Spare.kt"]).unwrap();
        assert_eq!(kotlin_marker(&db), version);
        let mut rebuilt = kotlin_rows(&db);
        let mut wanted = rows;
        // The edited file's row is its new one.
        rebuilt.retain(|(key, _)| key != "kotlin_surface:src/app/Spare.kt");
        wanted.retain(|(key, _)| key != "kotlin_surface:src/app/Spare.kt");
        assert_eq!(rebuilt, wanted);
        assert_eq!(edge_projection(&db), expected);
    }

    fn scala_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::scala_surfaces::VERSION_KEY)
            .unwrap()
    }

    fn scala_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(codegraph_resolve::scala_scope::SURFACE_ROW_KEY_PREFIX)
            .unwrap()
    }

    const SCALA_ROOT: (&str, &str) = (
        "src/app/Root.scala",
        "package app\n\ntrait Root {\n  def assist(): Int = 1\n}\n",
    );
    const SCALA_OTHER: (&str, &str) = (
        "src/app/Other.scala",
        "package app\n\ntrait Other {\n  def assist(): Int = 2\n}\n",
    );
    const SCALA_BASE_ROOT: (&str, &str) = (
        "src/app/Base.scala",
        "package app\n\ntrait Base extends Root\n",
    );
    const SCALA_BASE_OTHER: (&str, &str) = (
        "src/app/Base.scala",
        "package app\n\ntrait Base extends Other\n",
    );
    const SCALA_CHILD: (&str, &str) = (
        "src/app/Child.scala",
        "package app\n\nclass Child extends Base {\n  def go(): Int = assist()\n}\n",
    );
    const SCALA_SPARE: (&str, &str) = ("src/app/Spare.scala", "package app\n\nclass Spare\n");
    const SCALA_SPARE_EDITED: (&str, &str) = (
        "src/app/Spare.scala",
        "package app\n\nclass Spare {\n  val count = 1\n}\n",
    );

    /// W4-SC-01: a sync failing after its mutations leaves the Scala marker
    /// away, so the next sync, with nothing changed or with an unrelated
    /// change, re-resolves every Scala file and rebuilds the surface rows:
    /// `Child`'s bare call, which the changed base moves, ends where a fresh
    /// index puts it.
    #[test]
    fn a_scala_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let version = Some(crate::scala_surfaces::VERSION.to_string());
        let dir = TestDir::new("scala-surface-fail");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            SCALA_ROOT,
            SCALA_OTHER,
            SCALA_BASE_ROOT,
            SCALA_CHILD,
            SCALA_SPARE,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(scala_marker(&db), version);

        let fail_once = |paths: &[&str]| {
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, paths.iter().copied());
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                scala_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );
        };

        write_files(dir.path(), &[SCALA_BASE_OTHER]);
        fail_once(&["src/app/Base.scala"]);
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(scala_marker(&db), version);
        let fresh = [
            SCALA_ROOT,
            SCALA_OTHER,
            SCALA_BASE_OTHER,
            SCALA_CHILD,
            SCALA_SPARE,
        ];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("scala-surface-fail-other", &fresh)
        );
        assert!(
            edge_projection(&db)
                .iter()
                .any(|edge| edge.contains("Child::go -[calls]-> src/app/Other.scala")),
            "{:#?}",
            edge_projection(&db)
        );

        write_files(dir.path(), &[SCALA_BASE_ROOT]);
        fail_once(&["src/app/Base.scala"]);
        write_files(dir.path(), &[SCALA_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, ["src/app/Spare.scala"]).unwrap();
        assert_eq!(scala_marker(&db), version);
        let fresh = [
            SCALA_ROOT,
            SCALA_OTHER,
            SCALA_BASE_ROOT,
            SCALA_CHILD,
            SCALA_SPARE_EDITED,
        ];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("scala-surface-fail-root", &fresh)
        );
    }

    /// W4-SC-01: an index without the Scala marker or its surface rows (built
    /// before them) has every Scala file re-resolved and every row rebuilt by
    /// its next sync: the bare call an older sync left without its edge comes
    /// back.
    #[test]
    fn an_index_without_the_scala_marker_rebuilds_the_surface_rows() {
        let version = Some(crate::scala_surfaces::VERSION.to_string());
        let dir = TestDir::new("scala-surface-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            SCALA_ROOT,
            SCALA_OTHER,
            SCALA_BASE_ROOT,
            SCALA_CHILD,
            SCALA_SPARE,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(scala_marker(&db), version);
        let rows = scala_rows(&db);
        assert!(
            rows.iter()
                .any(|(key, _)| key == "scala_surface:src/app/Base.scala"),
            "{rows:#?}"
        );
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE qualified_name = 'Root::assist')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge an older sync lost");
            store
                .delete_project_metadata_with_prefix(
                    codegraph_resolve::scala_scope::SURFACE_ROW_KEY_PREFIX,
                )
                .unwrap();
            store
                .delete_project_metadata(crate::scala_surfaces::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        write_files(dir.path(), &[SCALA_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, ["src/app/Spare.scala"]).unwrap();
        assert_eq!(scala_marker(&db), version);
        let mut rebuilt = scala_rows(&db);
        let mut wanted = rows;
        // The edited file's row is its new one.
        rebuilt.retain(|(key, _)| key != "scala_surface:src/app/Spare.scala");
        wanted.retain(|(key, _)| key != "scala_surface:src/app/Spare.scala");
        assert_eq!(rebuilt, wanted);
        assert_eq!(edge_projection(&db), expected);
    }

    fn csharp_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::csharp_surfaces::VERSION_KEY)
            .unwrap()
    }

    fn csharp_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(codegraph_resolve::csharp_types::SURFACE_ROW_KEY_PREFIX)
            .unwrap()
    }

    const CSHARP_BASE: (&str, &str) = (
        "src/Lib/Base.cs",
        "namespace Lib\n{\n    public class Reader\n    {\n        internal enum State { Start, Done }\n    }\n}\n",
    );
    const CSHARP_MIDDLE_READER: (&str, &str) = (
        "src/Lib/Middle.cs",
        "namespace Lib\n{\n    public class Middle : Reader\n    {\n    }\n}\n",
    );
    const CSHARP_MIDDLE_ALONE: (&str, &str) = (
        "src/Lib/Middle.cs",
        "namespace Lib\n{\n    public class Middle\n    {\n    }\n}\n",
    );
    const CSHARP_LEAF: (&str, &str) = (
        "src/Lib/Leaf.cs",
        "namespace Lib\n{\n    public class Leaf : Middle\n    {\n        object Peek() => State.Start;\n    }\n}\n",
    );
    const CSHARP_SPARE: (&str, &str) = (
        "src/Lib/Spare.cs",
        "namespace Lib\n{\n    public class Spare\n    {\n    }\n}\n",
    );
    const CSHARP_SPARE_EDITED: (&str, &str) = (
        "src/Lib/Spare.cs",
        "namespace Lib\n{\n    public class Spare\n    {\n        int Count() => 1;\n    }\n}\n",
    );

    fn leaf_reaches_state(db: &Path) -> bool {
        edge_projection(db)
            .iter()
            .any(|edge| edge.contains("Leaf::Peek -[references]-> src/Lib/Base.cs"))
    }

    /// W4-CS-01: a sync failing after its mutations leaves the C# marker
    /// away, so the next sync, with nothing changed or with an unrelated
    /// change, re-resolves every C# file and rebuilds the surface rows:
    /// `Leaf`'s reference to the nested `State`, which the changed middle
    /// type moves, ends where a fresh index puts it.
    #[test]
    fn a_csharp_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let version = Some(crate::csharp_surfaces::VERSION.to_string());
        let dir = TestDir::new("csharp-surface-fail");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [CSHARP_BASE, CSHARP_MIDDLE_READER, CSHARP_LEAF, CSHARP_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(csharp_marker(&db), version);
        assert!(leaf_reaches_state(&db), "{:#?}", edge_projection(&db));

        let fail_once = |paths: &[&str]| {
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, paths.iter().copied());
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                csharp_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );
        };

        write_files(dir.path(), &[CSHARP_MIDDLE_ALONE]);
        fail_once(&["src/Lib/Middle.cs"]);
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(csharp_marker(&db), version);
        let fresh = [CSHARP_BASE, CSHARP_MIDDLE_ALONE, CSHARP_LEAF, CSHARP_SPARE];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("csharp-surface-fail-alone", &fresh)
        );
        assert!(!leaf_reaches_state(&db), "{:#?}", edge_projection(&db));

        write_files(dir.path(), &[CSHARP_MIDDLE_READER]);
        fail_once(&["src/Lib/Middle.cs"]);
        write_files(dir.path(), &[CSHARP_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, ["src/Lib/Spare.cs"]).unwrap();
        assert_eq!(csharp_marker(&db), version);
        let fresh = [
            CSHARP_BASE,
            CSHARP_MIDDLE_READER,
            CSHARP_LEAF,
            CSHARP_SPARE_EDITED,
        ];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("csharp-surface-fail-reader", &fresh)
        );
        assert!(leaf_reaches_state(&db), "{:#?}", edge_projection(&db));
    }

    /// W4-CS-01: an index without the C# marker or its surface rows (built
    /// before them) has every C# file re-resolved and every row rebuilt by its
    /// next sync: the reference an older sync left without its edge comes
    /// back.
    #[test]
    fn an_index_without_the_csharp_marker_rebuilds_the_surface_rows() {
        let version = Some(crate::csharp_surfaces::VERSION.to_string());
        let dir = TestDir::new("csharp-surface-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [CSHARP_BASE, CSHARP_MIDDLE_READER, CSHARP_LEAF, CSHARP_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(csharp_marker(&db), version);
        let rows = csharp_rows(&db);
        assert!(
            rows.iter()
                .any(|(key, _)| key == "csharp_surface:src/Lib/Middle.cs"),
            "{rows:#?}"
        );
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'references' AND target = (SELECT id FROM \
                     nodes WHERE qualified_name = 'Lib::Reader::State')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the reference edge an older sync lost");
            store
                .delete_project_metadata_with_prefix(
                    codegraph_resolve::csharp_types::SURFACE_ROW_KEY_PREFIX,
                )
                .unwrap();
            store
                .delete_project_metadata(crate::csharp_surfaces::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        write_files(dir.path(), &[CSHARP_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, ["src/Lib/Spare.cs"]).unwrap();
        assert_eq!(csharp_marker(&db), version);
        // The edit gave `Spare` a method, which a row records; every other
        // row is rebuilt as it was.
        let (spare, rebuilt): (Vec<_>, Vec<_>) = csharp_rows(&db)
            .into_iter()
            .partition(|(key, _)| key == "csharp_surface:src/Lib/Spare.cs");
        assert_eq!(rebuilt, rows);
        assert!(
            matches!(spare.as_slice(), [(_, row)] if row.contains("\"Count\"")),
            "{spare:#?}"
        );
        assert_eq!(edge_projection(&db), expected);
    }

    const CSHARP_WORKER_EMPTY: (&str, &str) = (
        "src/App/Worker.cs",
        "namespace App\n{\n    public class Worker\n    {\n    }\n}\n",
    );
    const CSHARP_WORKER_RUNS: (&str, &str) = (
        "src/App/Worker.cs",
        "namespace App\n{\n    public class Worker\n    {\n        public void Run() { }\n    }\n}\n",
    );
    const CSHARP_WORKER_USES: (&str, &str) = (
        "src/App/Consumer.cs",
        "using System.Threading.Tasks;\n\nnamespace App\n{\n    public class Consumer\n    {\n        public Task Start(Worker worker) => Task.Run(worker.Run);\n\n        public void Go(Worker worker) { worker.Run(); }\n    }\n}\n",
    );

    /// A C# method that comes wakes the references parked on its name in
    /// unchanged files (a method group `worker.Run`, a call `worker.Run()`)
    /// one by one, however many share the name: none of those files is
    /// re-resolved whole, and the graph is a fresh index's.
    #[test]
    fn a_csharp_method_that_comes_retries_the_parked_references_alone() {
        let (dir, db) = fully_indexed(
            "csharp-method-rows",
            &[CSHARP_WORKER_EMPTY, CSHARP_WORKER_USES],
        );
        take_dependent_refreshes();

        write_files(dir.path(), &[CSHARP_WORKER_RUNS]);
        sync_changed_paths(dir.path(), &db, ["src/App/Worker.cs"]).unwrap();
        let whole: Vec<DependentRefresh> = take_dependent_refreshes()
            .into_iter()
            .filter(|refresh| refresh.whole)
            .collect();
        assert_eq!(whole, [], "no file is re-resolved whole");
        let edges = edge_projection(&db);
        assert_eq!(
            edges,
            fresh_edges(
                "csharp-method-rows-fresh",
                &[CSHARP_WORKER_RUNS, CSHARP_WORKER_USES]
            )
        );
        for from in ["Consumer::Start", "Consumer::Go"] {
            assert!(
                edges
                    .iter()
                    .any(|edge| edge.contains(from) && edge.contains("App::Worker::Run")),
                "{from}: {edges:#?}"
            );
        }
    }

    fn member_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::member_surfaces::VERSION_KEY)
            .unwrap()
    }

    fn member_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(codegraph_resolve::member_types::SURFACE_ROW_KEY_PREFIX)
            .unwrap()
    }

    const MEMBER_JSON: (&str, &str) = (
        "src/Json/JsonWriter.cs",
        "namespace App.Json;\n\npublic class JsonWriter\n{\n    public void WriteValue(string value) { }\n}\n",
    );
    const MEMBER_OTHER: (&str, &str) = (
        "src/Json/OtherWriter.cs",
        "namespace App.Json;\n\npublic class OtherWriter\n{\n    public void WriteValue(string value) { }\n}\n",
    );
    const MEMBER_BASE_JSON: (&str, &str) = (
        "src/Json/WriterBase.cs",
        "namespace App.Json;\n\npublic abstract class WriterBase\n{\n    protected JsonWriter Writer { get; set; }\n}\n",
    );
    const MEMBER_BASE_OTHER: (&str, &str) = (
        "src/Json/WriterBase.cs",
        "namespace App.Json;\n\npublic abstract class WriterBase\n{\n    protected OtherWriter Writer { get; set; }\n}\n",
    );
    const MEMBER_TRACE: (&str, &str) = (
        "src/Json/TraceWriter.cs",
        "namespace App.Json;\n\npublic class TraceWriter : WriterBase\n{\n    public void Trace(string value)\n    {\n        Writer.WriteValue(value);\n    }\n}\n",
    );
    const MEMBER_SPARE: (&str, &str) = (
        "src/Json/Spare.cs",
        "namespace App.Json;\n\npublic class Spare\n{\n}\n",
    );
    const MEMBER_SPARE_EDITED: (&str, &str) = (
        "src/Json/Spare.cs",
        "namespace App.Json;\n\npublic class Spare\n{\n    int Count() => 1;\n}\n",
    );

    fn trace_reaches(db: &Path, file: &str) -> bool {
        edge_projection(db)
            .iter()
            .any(|edge| edge.contains(&format!("TraceWriter::Trace -[calls]-> {file}")))
    }

    /// W4-CS-03: a sync failing after its mutations leaves the member marker
    /// away, so the next sync, with nothing changed or with an unrelated
    /// change, re-resolves every member-typed file and rebuilds the rows:
    /// `TraceWriter`'s call through the member its base declares ends where
    /// a fresh index puts it.
    #[test]
    fn a_member_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let version = Some(crate::member_surfaces::VERSION.to_string());
        let dir = TestDir::new("member-surface-fail");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            MEMBER_JSON,
            MEMBER_OTHER,
            MEMBER_BASE_JSON,
            MEMBER_TRACE,
            MEMBER_SPARE,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(member_marker(&db), version);
        assert!(
            trace_reaches(&db, "src/Json/JsonWriter.cs"),
            "{:#?}",
            edge_projection(&db)
        );

        let fail_once = |paths: &[&str]| {
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, paths.iter().copied());
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                member_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );
        };

        write_files(dir.path(), &[MEMBER_BASE_OTHER]);
        fail_once(&["src/Json/WriterBase.cs"]);
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(member_marker(&db), version);
        let fresh = [
            MEMBER_JSON,
            MEMBER_OTHER,
            MEMBER_BASE_OTHER,
            MEMBER_TRACE,
            MEMBER_SPARE,
        ];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("member-surface-fail-other", &fresh)
        );
        assert!(
            trace_reaches(&db, "src/Json/OtherWriter.cs"),
            "{:#?}",
            edge_projection(&db)
        );

        write_files(dir.path(), &[MEMBER_BASE_JSON]);
        fail_once(&["src/Json/WriterBase.cs"]);
        write_files(dir.path(), &[MEMBER_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, ["src/Json/Spare.cs"]).unwrap();
        assert_eq!(member_marker(&db), version);
        let fresh = [
            MEMBER_JSON,
            MEMBER_OTHER,
            MEMBER_BASE_JSON,
            MEMBER_TRACE,
            MEMBER_SPARE_EDITED,
        ];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("member-surface-fail-json", &fresh)
        );
        assert!(
            trace_reaches(&db, "src/Json/JsonWriter.cs"),
            "{:#?}",
            edge_projection(&db)
        );
    }

    /// W4-CS-03: an index without the member marker or its rows (built before
    /// them) has every member-typed file re-resolved and every row rebuilt by
    /// its next sync: the call an older sync left without its edge comes
    /// back.
    #[test]
    fn an_index_without_the_member_marker_rebuilds_the_surface_rows() {
        let version = Some(crate::member_surfaces::VERSION.to_string());
        let dir = TestDir::new("member-surface-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            MEMBER_JSON,
            MEMBER_OTHER,
            MEMBER_BASE_JSON,
            MEMBER_TRACE,
            MEMBER_SPARE,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(member_marker(&db), version);
        let rows = member_rows(&db);
        assert!(
            rows.iter()
                .any(|(key, _)| key == "member_surface:src/Json/WriterBase.cs"),
            "{rows:#?}"
        );
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE qualified_name = 'App.Json::JsonWriter::WriteValue')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge an older sync lost");
            store
                .delete_project_metadata_with_prefix(
                    codegraph_resolve::member_types::SURFACE_ROW_KEY_PREFIX,
                )
                .unwrap();
            store
                .delete_project_metadata(crate::member_surfaces::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        write_files(dir.path(), &[MEMBER_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, ["src/Json/Spare.cs"]).unwrap();
        assert_eq!(member_marker(&db), version);
        let mut rebuilt = member_rows(&db);
        let mut wanted = rows;
        // The edited file's row is its new one.
        rebuilt.retain(|(key, _)| key != "member_surface:src/Json/Spare.cs");
        wanted.retain(|(key, _)| key != "member_surface:src/Json/Spare.cs");
        assert_eq!(rebuilt, wanted);
        assert_eq!(edge_projection(&db), expected);
    }

    /// W4-DART-03: Dart files have member surface rows too (a member read
    /// types its receiver by the fields of the classes around it, a chain
    /// link by their statements), so an index whose member marker is
    /// missing, or at a version before the rows held what is read now,
    /// re-resolves every Dart file once and writes their rows.
    #[test]
    fn an_index_without_the_member_marker_rebuilds_the_dart_rows() {
        const SHAPES: (&str, &str) = ("lib/shapes.dart", "class Box {\n  int get area => 1;\n}\n");
        const BASE: (&str, &str) = (
            "lib/base.dart",
            "import 'shapes.dart';\n\nclass Base {\n  Base(this.shape);\n  final Box shape;\n}\n",
        );
        const SUB: (&str, &str) = (
            "lib/sub.dart",
            "import 'base.dart';\n\nclass Sub extends Base {\n  Sub(super.shape);\n\n  int measure() => shape.area;\n}\n",
        );
        const SPARE: (&str, &str) = ("lib/spare.dart", "int spare() => 1;\n");
        const SPARE_EDITED: (&str, &str) = ("lib/spare.dart", "int spare() => 2;\n");
        let version = Some(crate::member_surfaces::VERSION.to_string());
        let dir = TestDir::new("member-surface-dart-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [("pubspec.yaml", "name: app\n"), SHAPES, BASE, SUB, SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(member_marker(&db), version);
        let rows = member_rows(&db);
        assert!(
            rows.iter()
                .any(|(key, _)| key == "member_surface:lib/base.dart"),
            "{rows:#?}"
        );
        let expected = edge_projection(&db);
        assert!(
            expected
                .iter()
                .any(|edge| edge.contains("Sub::measure -[calls]-> lib/shapes.dart")),
            "{expected:#?}"
        );
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE qualified_name = 'Box::area')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the read edge an older index lacked");
            store
                .delete_project_metadata_with_prefix(
                    codegraph_resolve::member_types::SURFACE_ROW_KEY_PREFIX,
                )
                .unwrap();
            // The version before Dart rows kept their statements
            // (W4-DART-03b).
            store
                .set_project_metadata(crate::member_surfaces::VERSION_KEY, "3")
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        write_files(dir.path(), &[SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, ["lib/spare.dart"]).unwrap();
        assert_eq!(member_marker(&db), version);
        assert_eq!(member_rows(&db), rows);
        assert_eq!(edge_projection(&db), expected);
    }

    fn ruby_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::ruby_heads::VERSION_KEY)
            .unwrap()
    }

    fn ruby_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(codegraph_resolve::ruby_scope::HEAD_ROW_KEY_PREFIX)
            .unwrap()
    }

    const RUBY_HELPERS: (&str, &str) = (
        "lib/helpers.rb",
        "module Helpers\n  def helper\n    1\n  end\nend\n",
    );
    const RUBY_OTHER_HELPERS: (&str, &str) = (
        "lib/other_helpers.rb",
        "module OtherHelpers\n  def helper\n    2\n  end\nend\n",
    );
    const RUBY_BASE_HELPERS: (&str, &str) = ("lib/base.rb", "class Base\n  include Helpers\nend\n");
    const RUBY_BASE_OTHER: (&str, &str) =
        ("lib/base.rb", "class Base\n  include OtherHelpers\nend\n");
    const RUBY_FOO: (&str, &str) = (
        "lib/foo.rb",
        "class Foo < Base\n  def run\n    helper()\n  end\nend\n",
    );
    const RUBY_SPARE: (&str, &str) = ("lib/spare.rb", "class Spare\nend\n");
    const RUBY_SPARE_EDITED: (&str, &str) = (
        "lib/spare.rb",
        "class Spare\n  def count\n    1\n  end\nend\n",
    );

    fn ruby_run_reaches(db: &Path, file: &str) -> bool {
        edge_projection(db)
            .iter()
            .any(|edge| edge.contains(&format!("Foo::run -[calls]-> {file}")))
    }

    /// W4-RB-01: a sync failing after its mutations leaves the Ruby marker
    /// away, so the next sync, with nothing changed or with an unrelated
    /// change, re-resolves every Ruby file and rebuilds the rows: `Foo`'s
    /// bare call through the module its superclass mixes in ends where a
    /// fresh index puts it.
    #[test]
    fn a_ruby_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let version = Some(crate::ruby_heads::VERSION.to_string());
        let dir = TestDir::new("ruby-heads-fail");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            RUBY_HELPERS,
            RUBY_OTHER_HELPERS,
            RUBY_BASE_HELPERS,
            RUBY_FOO,
            RUBY_SPARE,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(ruby_marker(&db), version);
        assert!(
            ruby_run_reaches(&db, "lib/helpers.rb"),
            "{:#?}",
            edge_projection(&db)
        );

        let fail_once = |paths: &[&str]| {
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, paths.iter().copied());
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                ruby_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );
        };

        write_files(dir.path(), &[RUBY_BASE_OTHER]);
        fail_once(&["lib/base.rb"]);
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(ruby_marker(&db), version);
        let fresh = [
            RUBY_HELPERS,
            RUBY_OTHER_HELPERS,
            RUBY_BASE_OTHER,
            RUBY_FOO,
            RUBY_SPARE,
        ];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("ruby-heads-fail-other", &fresh)
        );
        assert!(
            ruby_run_reaches(&db, "lib/other_helpers.rb"),
            "{:#?}",
            edge_projection(&db)
        );

        write_files(dir.path(), &[RUBY_BASE_HELPERS]);
        fail_once(&["lib/base.rb"]);
        write_files(dir.path(), &[RUBY_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, ["lib/spare.rb"]).unwrap();
        assert_eq!(ruby_marker(&db), version);
        let fresh = [
            RUBY_HELPERS,
            RUBY_OTHER_HELPERS,
            RUBY_BASE_HELPERS,
            RUBY_FOO,
            RUBY_SPARE_EDITED,
        ];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("ruby-heads-fail-helpers", &fresh)
        );
        assert!(
            ruby_run_reaches(&db, "lib/helpers.rb"),
            "{:#?}",
            edge_projection(&db)
        );
    }

    /// W4-RB-01: an index without the Ruby marker or its rows (built before
    /// them) has every Ruby file re-resolved and every row rebuilt by its
    /// next sync: the bare call an older sync left without its edge comes
    /// back.
    #[test]
    fn an_index_without_the_ruby_marker_rebuilds_the_head_rows() {
        let version = Some(crate::ruby_heads::VERSION.to_string());
        let dir = TestDir::new("ruby-heads-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            RUBY_HELPERS,
            RUBY_OTHER_HELPERS,
            RUBY_BASE_HELPERS,
            RUBY_FOO,
            RUBY_SPARE,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(ruby_marker(&db), version);
        let rows = ruby_rows(&db);
        assert!(
            rows.iter().any(|(key, _)| key == "ruby_heads:lib/base.rb"),
            "{rows:#?}"
        );
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE qualified_name = 'Helpers::helper')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge an older sync lost");
            store
                .delete_project_metadata_with_prefix(
                    codegraph_resolve::ruby_scope::HEAD_ROW_KEY_PREFIX,
                )
                .unwrap();
            store
                .delete_project_metadata(crate::ruby_heads::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        write_files(dir.path(), &[RUBY_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, ["lib/spare.rb"]).unwrap();
        assert_eq!(ruby_marker(&db), version);
        let mut rebuilt = ruby_rows(&db);
        let mut wanted = rows;
        // The edited file's row is its new one.
        rebuilt.retain(|(key, _)| key != "ruby_heads:lib/spare.rb");
        wanted.retain(|(key, _)| key != "ruby_heads:lib/spare.rb");
        assert_eq!(rebuilt, wanted);
        assert_eq!(edge_projection(&db), expected);
    }

    fn cfml_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::cfml_heads::VERSION_KEY)
            .unwrap()
    }

    fn cfml_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(codegraph_resolve::cfml_scope::HEAD_ROW_KEY_PREFIX)
            .unwrap()
    }

    const CFML_FIRST: (&str, &str) = (
        "system/First.cfc",
        "component {\n  function getSetting( name ) {\n    return 1;\n  }\n}\n",
    );
    const CFML_SECOND: (&str, &str) = (
        "system/Second.cfc",
        "component {\n  function getSetting( name ) {\n    return 2;\n  }\n}\n",
    );
    const CFML_MIDDLE_FIRST: (&str, &str) =
        ("system/Middle.cfc", "component extends=\"First\" {\n}\n");
    const CFML_MIDDLE_SECOND: (&str, &str) =
        ("system/Middle.cfc", "component extends=\"Second\" {\n}\n");
    const CFML_HANDLER: (&str, &str) = (
        "system/Handler.cfc",
        "component extends=\"Middle\" {\n  function index() {\n    return getSetting( \"appName\" );\n  }\n}\n",
    );
    const CFML_SPARE: (&str, &str) = ("system/Spare.cfc", "component {\n}\n");
    const CFML_SPARE_EDITED: (&str, &str) = (
        "system/Spare.cfc",
        "component {\n  function count() {\n    return 1;\n  }\n}\n",
    );

    fn cfml_index_reaches(db: &Path, file: &str) -> bool {
        edge_projection(db)
            .iter()
            .any(|edge| edge.contains(&format!("Handler::index -[calls]-> {file}")))
    }

    /// W4-CF-01: a sync failing after its mutations leaves the CFML marker
    /// away, so the next sync, with nothing changed or with an unrelated
    /// change, re-resolves every `.cfc` file and rebuilds the rows: the
    /// handler's bare call through the chain its middle component extends
    /// ends where a fresh index puts it.
    #[test]
    fn a_cfml_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let version = Some(crate::cfml_heads::VERSION.to_string());
        let dir = TestDir::new("cfml-heads-fail");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            CFML_FIRST,
            CFML_SECOND,
            CFML_MIDDLE_FIRST,
            CFML_HANDLER,
            CFML_SPARE,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(cfml_marker(&db), version);
        assert!(
            cfml_index_reaches(&db, "system/First.cfc"),
            "{:#?}",
            edge_projection(&db)
        );

        let fail_once = |paths: &[&str]| {
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, paths.iter().copied());
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                cfml_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );
        };

        write_files(dir.path(), &[CFML_MIDDLE_SECOND]);
        fail_once(&["system/Middle.cfc"]);
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(cfml_marker(&db), version);
        let fresh = [
            CFML_FIRST,
            CFML_SECOND,
            CFML_MIDDLE_SECOND,
            CFML_HANDLER,
            CFML_SPARE,
        ];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("cfml-heads-fail-second", &fresh)
        );
        assert!(
            cfml_index_reaches(&db, "system/Second.cfc"),
            "{:#?}",
            edge_projection(&db)
        );

        write_files(dir.path(), &[CFML_MIDDLE_FIRST]);
        fail_once(&["system/Middle.cfc"]);
        write_files(dir.path(), &[CFML_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, ["system/Spare.cfc"]).unwrap();
        assert_eq!(cfml_marker(&db), version);
        let fresh = [
            CFML_FIRST,
            CFML_SECOND,
            CFML_MIDDLE_FIRST,
            CFML_HANDLER,
            CFML_SPARE_EDITED,
        ];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("cfml-heads-fail-first", &fresh)
        );
        assert!(
            cfml_index_reaches(&db, "system/First.cfc"),
            "{:#?}",
            edge_projection(&db)
        );
    }

    const CFML_USER_A: (&str, &str) = (
        "a/UserService.cfc",
        "component {\n  function save(any u) {\n    return u;\n  }\n}\n",
    );
    const CFML_USER_B: (&str, &str) = (
        "b/UserService.cfc",
        "component {\n  function save(any u) {\n    return u;\n  }\n}\n",
    );
    const CFML_TYPED_TEMPLATE: (&str, &str) = (
        "views/page.cfm",
        "<cfset svc = new UserService()>\n<cfoutput>#svc.save(1)#</cfoutput>\n",
    );
    const CFML_TYPED_SCRIPT: (&str, &str) =
        ("views/run.cfs", "svc = new UserService();\nsvc.save(2);\n");

    /// W4-CF-02: a sync that removes one of two same-named components and
    /// fails before resolving leaves the typed calls of a template and a
    /// script parked; the next sync, with nothing changed or an unrelated
    /// change, re-resolves every CFML file, so they reach the remaining
    /// component as a fresh index has them.
    #[test]
    fn a_cfml_typed_call_parked_by_a_failed_sync_reaches_the_remaining_namesake() {
        let reaches = |db: &Path| {
            edge_projection(db)
                .iter()
                .filter(|edge| edge.contains("-[calls]-> a/UserService.cfc"))
                .count()
        };
        for unrelated in [false, true] {
            let dir = TestDir::new(if unrelated {
                "cfml-typed-fail-unrelated"
            } else {
                "cfml-typed-fail"
            });
            let db = default_db_path(dir.path()).unwrap();
            let initial = [
                CFML_USER_A,
                CFML_USER_B,
                CFML_TYPED_TEMPLATE,
                CFML_TYPED_SCRIPT,
                CFML_SPARE,
            ];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            assert_eq!(reaches(&db), 0, "{:#?}", edge_projection(&db));

            std::fs::remove_file(dir.path().join(CFML_USER_B.0)).unwrap();
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, [CFML_USER_B.0]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                cfml_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );

            let spare = if unrelated {
                write_files(dir.path(), &[CFML_SPARE_EDITED]);
                sync_changed_paths(dir.path(), &db, [CFML_SPARE.0]).unwrap();
                CFML_SPARE_EDITED
            } else {
                sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
                CFML_SPARE
            };
            assert_eq!(
                cfml_marker(&db),
                Some(crate::cfml_heads::VERSION.to_string())
            );
            let fresh = [CFML_USER_A, CFML_TYPED_TEMPLATE, CFML_TYPED_SCRIPT, spare];
            let name = if unrelated {
                "cfml-typed-fresh-unrelated"
            } else {
                "cfml-typed-fresh"
            };
            assert_eq!(edge_projection(&db), fresh_edges(name, &fresh));
            assert_eq!(reaches(&db), 2, "{:#?}", edge_projection(&db));
        }
    }

    fn swift_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::swift_heads::VERSION_KEY)
            .unwrap()
    }

    const SWIFT_CHANNEL: (&str, &str) = (
        "Sources/Core/Channel.swift",
        "class BaseChannel {\n    enum ReadResult { case some, none }\n}\nclass OtherChannel {\n}\n",
    );
    const SWIFT_MIDDLE_BASE: (&str, &str) = (
        "Sources/Core/Middle.swift",
        "class MiddleChannel: BaseChannel {\n}\n",
    );
    const SWIFT_MIDDLE_OTHER: (&str, &str) = (
        "Sources/Core/Middle.swift",
        "class MiddleChannel: OtherChannel {\n}\n",
    );
    const SWIFT_STREAM: (&str, &str) = (
        "Sources/Core/Stream.swift",
        "final class StreamChannel: MiddleChannel {\n    var last: ReadResult?\n}\n",
    );
    const SWIFT_SPARE: (&str, &str) = ("Sources/Core/Spare.swift", "struct Spare {\n}\n");
    const SWIFT_SPARE_EDITED: (&str, &str) = (
        "Sources/Core/Spare.swift",
        "struct Spare {\n    let count = 1\n}\n",
    );

    /// W4-SW-01: a sync failing after its mutations leaves the Swift marker
    /// away, so the next sync, with nothing changed or with an unrelated
    /// change, re-resolves every Swift file and rebuilds the rows: the
    /// subclass's bare nested type, out of scope once the middle class names
    /// another superclass, ends where a fresh index puts it.
    #[test]
    fn a_swift_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let in_scope = |db: &Path| {
            edge_projection(db)
                .iter()
                .any(|edge| edge.contains("StreamChannel -[references]-> Sources/Core/Channel.swift:BaseChannel::ReadResult"))
        };
        for unrelated in [false, true] {
            let dir = TestDir::new(if unrelated {
                "swift-heads-fail-unrelated"
            } else {
                "swift-heads-fail"
            });
            let db = default_db_path(dir.path()).unwrap();
            let initial = [SWIFT_CHANNEL, SWIFT_MIDDLE_BASE, SWIFT_STREAM, SWIFT_SPARE];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            assert_eq!(
                swift_marker(&db),
                Some(crate::swift_heads::VERSION.to_string())
            );
            assert!(in_scope(&db), "{:#?}", edge_projection(&db));

            write_files(dir.path(), &[SWIFT_MIDDLE_OTHER]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, [SWIFT_MIDDLE_OTHER.0]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                swift_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );

            let spare = if unrelated {
                write_files(dir.path(), &[SWIFT_SPARE_EDITED]);
                sync_changed_paths(dir.path(), &db, [SWIFT_SPARE.0]).unwrap();
                SWIFT_SPARE_EDITED
            } else {
                sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
                SWIFT_SPARE
            };
            assert_eq!(
                swift_marker(&db),
                Some(crate::swift_heads::VERSION.to_string())
            );
            let fresh = [SWIFT_CHANNEL, SWIFT_MIDDLE_OTHER, SWIFT_STREAM, spare];
            let name = if unrelated {
                "swift-heads-fresh-unrelated"
            } else {
                "swift-heads-fresh"
            };
            assert_eq!(edge_projection(&db), fresh_edges(name, &fresh));
            assert!(!in_scope(&db), "{:#?}", edge_projection(&db));
        }
    }

    fn swift_head_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(
                codegraph_resolve::swift_type_visibility::HEAD_ROW_KEY_PREFIX,
            )
            .unwrap()
    }

    /// A Swift head row's supertypes are those of the type's own header
    /// (upstream #3213): an index whose marker is the version before, with
    /// the row that version wrote for a type naming no supertype of its own
    /// (its nested class's superclass read as its own), rebuilds every row on
    /// its next sync, an unrelated edit, as a fresh index writes them.
    #[test]
    fn an_index_at_the_previous_swift_head_version_rebuilds_its_rows() {
        let base = (
            "Sources/App/Base.swift",
            "class Base {\n    enum State { case idle }\n}\n",
        );
        let screen = (
            "Sources/App/Screen.swift",
            "struct Screen {\n    class Helper: Base {}\n\n    var state: State?\n}\n",
        );
        let dir = TestDir::new("swift-heads-previous-version");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [base, screen, SWIFT_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let rows = swift_head_rows(&db);
        let screen_row = |rows: &[(String, String)]| {
            rows.iter()
                .find(|(key, _)| key.ends_with(screen.0))
                .and_then(|(_, value)| {
                    codegraph_resolve::swift_type_visibility::HeadRow::decode(value)
                })
                .expect("Screen.swift's row")
        };
        let own = screen_row(&rows);
        let screen_entry = own
            .entries
            .iter()
            .find(|entry| entry.qualified_name == "Screen")
            .expect("Screen's entry")
            .clone();
        assert!(
            screen_entry.supertypes.is_empty(),
            "Screen's header names no supertype: {screen_entry:?}"
        );
        {
            let mut stale = own.clone();
            for entry in &mut stale.entries {
                if entry.qualified_name == "Screen" {
                    entry.supertypes = vec!["Base".to_string()];
                }
            }
            let store = Store::open(&db).unwrap();
            store
                .set_project_metadata(
                    &codegraph_resolve::swift_type_visibility::head_row_key(screen.0),
                    &stale.encode(),
                )
                .unwrap();
            store
                .set_project_metadata(crate::swift_heads::VERSION_KEY, "2")
                .unwrap();
        }
        write_files(dir.path(), &[SWIFT_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, [SWIFT_SPARE_EDITED.0]).unwrap();
        assert_eq!(
            swift_marker(&db),
            Some(crate::swift_heads::VERSION.to_string())
        );
        assert_eq!(swift_head_rows(&db), rows);
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "swift-heads-previous-version-fresh",
                &[base, screen, SWIFT_SPARE_EDITED]
            )
        );
    }

    fn objc_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::objc_heads::VERSION_KEY)
            .unwrap()
    }

    const OBJC_BASE: (&str, &str) = (
        "Core/SDBase.m",
        "@interface SDBase : NSObject\n@end\n@implementation SDBase\n- (void)prepare {\n}\n@end\n",
    );
    const OBJC_OTHER: (&str, &str) = (
        "Core/SDOther.m",
        "@interface SDOther : NSObject\n@end\n@implementation SDOther\n- (void)prepare {\n}\n@end\n",
    );
    const OBJC_MIDDLE_BASE: (&str, &str) =
        ("Core/SDMiddle.h", "@interface SDMiddle : SDBase\n@end\n");
    const OBJC_MIDDLE_OTHER: (&str, &str) =
        ("Core/SDMiddle.h", "@interface SDMiddle : SDOther\n@end\n");
    const OBJC_CACHE: (&str, &str) = (
        "Core/SDCache.m",
        "@interface SDCache : SDMiddle\n@end\n@implementation SDCache\n- (void)run {\n    [self prepare];\n}\n@end\n",
    );
    const OBJC_SPARE: (&str, &str) = ("Core/SDSpare.m", "@interface SDSpare : NSObject\n@end\n");
    const OBJC_SPARE_EDITED: (&str, &str) = (
        "Core/SDSpare.m",
        "@interface SDSpare : NSObject\n@property (nonatomic) NSURL *url;\n@end\n",
    );

    /// W4-SW-04: a sync failing after its mutations leaves the Objective-C
    /// marker away, so the next sync, with nothing changed or with an
    /// unrelated change, re-resolves every Objective-C file and rebuilds the
    /// rows: the subclass's `[self prepare]`, whose hierarchy now passes the
    /// other base, ends where a fresh index puts it.
    #[test]
    fn an_objc_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let to_other = |db: &Path| {
            edge_projection(db).iter().any(|edge| {
                edge.contains("SDCache::run -[calls]-> Core/SDOther.m:SDOther::prepare")
            })
        };
        for unrelated in [false, true] {
            let dir = TestDir::new(if unrelated {
                "objc-heads-fail-unrelated"
            } else {
                "objc-heads-fail"
            });
            let db = default_db_path(dir.path()).unwrap();
            let initial = [
                OBJC_BASE,
                OBJC_OTHER,
                OBJC_MIDDLE_BASE,
                OBJC_CACHE,
                OBJC_SPARE,
            ];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            assert_eq!(
                objc_marker(&db),
                Some(crate::objc_heads::VERSION.to_string())
            );
            assert!(!to_other(&db), "{:#?}", edge_projection(&db));

            write_files(dir.path(), &[OBJC_MIDDLE_OTHER]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, [OBJC_MIDDLE_OTHER.0]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                objc_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );

            let spare = if unrelated {
                write_files(dir.path(), &[OBJC_SPARE_EDITED]);
                sync_changed_paths(dir.path(), &db, [OBJC_SPARE.0]).unwrap();
                OBJC_SPARE_EDITED
            } else {
                sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
                OBJC_SPARE
            };
            assert_eq!(
                objc_marker(&db),
                Some(crate::objc_heads::VERSION.to_string())
            );
            let fresh = [OBJC_BASE, OBJC_OTHER, OBJC_MIDDLE_OTHER, OBJC_CACHE, spare];
            let name = if unrelated {
                "objc-heads-fresh-unrelated"
            } else {
                "objc-heads-fresh"
            };
            assert_eq!(edge_projection(&db), fresh_edges(name, &fresh));
            assert!(to_other(&db), "{:#?}", edge_projection(&db));
        }
    }

    fn objc_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(codegraph_resolve::objc_scope::HEAD_ROW_KEY_PREFIX)
            .unwrap()
    }

    /// W4-SW-04: an index whose Objective-C marker and rows alone are gone
    /// (the other markers written back) has every Objective-C file
    /// re-resolved and every row rebuilt by its next sync, even one with
    /// nothing changed: the self-send an older sync lost comes back.
    #[test]
    fn an_index_without_only_the_objc_marker_rebuilds_its_rows_with_nothing_changed() {
        let version = Some(crate::objc_heads::VERSION.to_string());
        let dir = TestDir::new("objc-heads-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            OBJC_BASE,
            OBJC_OTHER,
            OBJC_MIDDLE_BASE,
            OBJC_CACHE,
            OBJC_SPARE,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(objc_marker(&db), version);
        let rows = objc_rows(&db);
        assert!(
            rows.iter()
                .any(|(key, _)| key == "objc_heads:Core/SDMiddle.h"),
            "{rows:#?}"
        );
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE qualified_name = 'SDBase::prepare')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge an older sync lost");
            store
                .delete_project_metadata_with_prefix(
                    codegraph_resolve::objc_scope::HEAD_ROW_KEY_PREFIX,
                )
                .unwrap();
            store
                .delete_project_metadata(crate::objc_heads::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        assert_eq!(
            swift_marker(&db),
            Some(crate::swift_heads::VERSION.to_string()),
            "the other markers stay"
        );
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(objc_marker(&db), version);
        assert_eq!(objc_rows(&db), rows);
        assert_eq!(edge_projection(&db), expected);
    }

    fn php_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::php_heads::VERSION_KEY)
            .unwrap()
    }

    const PHP_BASE: (&str, &str) = (
        "src/Base.php",
        "<?php\nnamespace App;\n\nclass Base\n{\n    public function prepare() {}\n}\n",
    );
    const PHP_OTHER: (&str, &str) = (
        "src/Other.php",
        "<?php\nnamespace App;\n\nclass Other\n{\n    public function prepare() {}\n}\n",
    );
    const PHP_MIDDLE_BASE: (&str, &str) = (
        "src/Middle.php",
        "<?php\nnamespace App;\n\nclass Middle extends Base\n{\n}\n",
    );
    const PHP_MIDDLE_OTHER: (&str, &str) = (
        "src/Middle.php",
        "<?php\nnamespace App;\n\nclass Middle extends Other\n{\n}\n",
    );
    const PHP_CHILD: (&str, &str) = (
        "src/Child.php",
        "<?php\nnamespace App;\n\nclass Child extends Middle\n{\n    public function run()\n    {\n        $this->prepare();\n    }\n}\n",
    );
    const PHP_SPARE: (&str, &str) = (
        "src/Spare.php",
        "<?php\nnamespace App;\n\nclass Spare\n{\n}\n",
    );
    const PHP_SPARE_EDITED: (&str, &str) = (
        "src/Spare.php",
        "<?php\nnamespace App;\n\nclass Spare\n{\n    public function idle() {}\n}\n",
    );

    /// W4-PHP-01: a sync failing after its mutations leaves the PHP marker
    /// away, so the next sync, with nothing changed or with an unrelated
    /// change, re-resolves every PHP file and rebuilds the rows: the
    /// subclass's `$this->prepare()`, whose ancestry now passes the other
    /// base, ends where a fresh index puts it.
    #[test]
    fn a_php_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let to_other = |db: &Path| {
            edge_projection(db).iter().any(|edge| {
                edge.contains("App::Child::run -[calls]-> src/Other.php:App::Other::prepare")
            })
        };
        for unrelated in [false, true] {
            let dir = TestDir::new(if unrelated {
                "php-heads-fail-unrelated"
            } else {
                "php-heads-fail"
            });
            let db = default_db_path(dir.path()).unwrap();
            let initial = [PHP_BASE, PHP_OTHER, PHP_MIDDLE_BASE, PHP_CHILD, PHP_SPARE];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            assert_eq!(php_marker(&db), Some(crate::php_heads::VERSION.to_string()));
            assert!(!to_other(&db), "{:#?}", edge_projection(&db));

            write_files(dir.path(), &[PHP_MIDDLE_OTHER]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, [PHP_MIDDLE_OTHER.0]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                php_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );

            let spare = if unrelated {
                write_files(dir.path(), &[PHP_SPARE_EDITED]);
                sync_changed_paths(dir.path(), &db, [PHP_SPARE.0]).unwrap();
                PHP_SPARE_EDITED
            } else {
                sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
                PHP_SPARE
            };
            assert_eq!(php_marker(&db), Some(crate::php_heads::VERSION.to_string()));
            let fresh = [PHP_BASE, PHP_OTHER, PHP_MIDDLE_OTHER, PHP_CHILD, spare];
            let name = if unrelated {
                "php-heads-fresh-unrelated"
            } else {
                "php-heads-fresh"
            };
            assert_eq!(edge_projection(&db), fresh_edges(name, &fresh));
            assert!(to_other(&db), "{:#?}", edge_projection(&db));
        }
    }

    fn php_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(codegraph_resolve::php_scope::HEAD_ROW_KEY_PREFIX)
            .unwrap()
    }

    /// W4-PHP-01: an index whose PHP marker and rows alone are gone (the
    /// other markers written back) has every PHP file re-resolved and every
    /// row rebuilt by its next sync, even one with nothing changed: the
    /// `$this` call an older sync lost comes back.
    #[test]
    fn an_index_without_only_the_php_marker_rebuilds_its_rows_with_nothing_changed() {
        let version = Some(crate::php_heads::VERSION.to_string());
        let dir = TestDir::new("php-heads-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [PHP_BASE, PHP_OTHER, PHP_MIDDLE_BASE, PHP_CHILD, PHP_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(php_marker(&db), version);
        let rows = php_rows(&db);
        assert!(
            rows.iter()
                .any(|(key, _)| key == "php_heads:src/Middle.php"),
            "{rows:#?}"
        );
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE qualified_name = 'App::Base::prepare')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge an older sync lost");
            store
                .delete_project_metadata_with_prefix(
                    codegraph_resolve::php_scope::HEAD_ROW_KEY_PREFIX,
                )
                .unwrap();
            store
                .delete_project_metadata(crate::php_heads::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        assert_eq!(
            objc_marker(&db),
            Some(crate::objc_heads::VERSION.to_string()),
            "the other markers stay"
        );
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(php_marker(&db), version);
        assert_eq!(php_rows(&db), rows);
        assert_eq!(edge_projection(&db), expected);
    }

    /// `files` subclass files, each declaring six classes below `Base` with
    /// `calls` calls to their own methods and one to `Base`'s; the first
    /// `pings` classes of the first file also call `self.ping()`.
    fn wide_subclass_files(files: usize, calls: usize, pings: usize) -> Vec<(String, String)> {
        (0..files)
            .map(|file| {
                let mut text = String::from("from pkg.base import Base\n");
                for class in 0..6 {
                    text.push_str(&format!("\n\nclass S{file}x{class}(Base):\n"));
                    for call in 0..calls {
                        text.push_str(&format!(
                            "    def own{call}(self):\n        return {call}\n\n"
                        ));
                    }
                    text.push_str("    def work(self):\n");
                    for call in 0..calls {
                        text.push_str(&format!("        self.own{call}()\n"));
                    }
                    if file == 0 && class < pings {
                        text.push_str("        self.ping()\n");
                    }
                    text.push_str("        return self.helper()\n");
                }
                (format!("pkg/sub{file}.py"), text)
            })
            .collect()
    }

    const PY_WIDE_FIRST: (&str, &str) = (
        "pkg/first.py",
        "class First:\n    def ping(self):\n        return 1\n",
    );
    const PY_WIDE_BASE: (&str, &str) = (
        "pkg/base.py",
        "from pkg.first import First\n\n\nclass Base:\n    def helper(self):\n        return 2\n",
    );
    const PY_WIDE_BASE_ON_FIRST: (&str, &str) = (
        "pkg/base.py",
        "from pkg.first import First\n\n\nclass Base(First):\n    def helper(self):\n        return 2\n",
    );

    /// A base inherited by the classes of many files gains a base of its own
    /// (a netbox `TestCase`): only the calls named like what the gained base
    /// brings may move, and the sync retries those at their sites. The sites
    /// it refreshes in the subclass files grow with those calls, one each,
    /// not with the other calls the subclasses make, and no subclass file
    /// goes whole; the index ends where a fresh one does.
    #[test]
    fn a_base_gained_above_many_subclasses_retries_the_calls_it_may_answer_alone() {
        let mut refreshed: Vec<((usize, usize), usize)> = Vec::new();
        for (calls, pings) in [(4, 1), (24, 1), (4, 3)] {
            let name = format!("python-wide-base-{calls}-{pings}");
            let dir = TestDir::new(&name);
            let db = default_db_path(dir.path()).unwrap();
            let subs = wide_subclass_files(8, calls, pings);
            let mut initial: Vec<(&str, &str)> = vec![PY_WIDE_FIRST, PY_WIDE_BASE];
            initial.extend(
                subs.iter()
                    .map(|(path, text)| (path.as_str(), text.as_str())),
            );
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            take_dependent_refreshes();
            take_dependent_sites();
            write_files(dir.path(), &[PY_WIDE_BASE_ON_FIRST]);
            sync_changed_paths(dir.path(), &db, [PY_WIDE_BASE_ON_FIRST.0]).unwrap();
            let (whole, _) = whole_and_site_refreshes();
            assert!(
                !whole.iter().any(|file| file.starts_with("pkg/sub")),
                "{calls} calls, {pings} pings: files sent whole: {whole:?}"
            );
            let sites: usize = take_dependent_sites()
                .iter()
                .filter(|(file, _)| file.starts_with("pkg/sub"))
                .map(|(_, sites)| sites)
                .sum();
            refreshed.push(((calls, pings), sites));
            let mut after: Vec<(&str, &str)> = vec![PY_WIDE_FIRST, PY_WIDE_BASE_ON_FIRST];
            after.extend(
                subs.iter()
                    .map(|(path, text)| (path.as_str(), text.as_str())),
            );
            assert_eq!(
                edge_projection(&db),
                fresh_edges(&format!("{name}-fresh"), &after),
                "{calls} calls, {pings} pings"
            );
        }
        let [(_, few), (_, many_calls), (_, more_pings)] = refreshed[..] else {
            unreachable!()
        };
        // Six times as many other calls: the same sites.
        assert_eq!(many_calls, few, "{refreshed:?}");
        // Two more calls the gained base answers: two more sites.
        assert_eq!(more_pings, few + 2, "{refreshed:?}");
    }

    /// An opaque write with no possible target cannot change a parked
    /// self call. Its cost should not depend on how many children make
    /// that call. Any plausible target or concurrent base change must
    /// keep those sites in the retry set.
    #[test]
    fn an_opaque_write_skips_only_parked_python_calls_with_no_candidate() {
        const BASE: (&str, &str) = (
            "pkg/base.py",
            "class Base:\n    def setup(self):\n        pass\n",
        );
        const WRITE: (&str, &str) = (
            "pkg/base.py",
            "class Base:\n    def setup(self):\n        self.ping = None\n",
        );
        const MOVED: (&str, &str) = (
            "pkg/base.py",
            "class Base(Ancestor):\n    def setup(self):\n        self.ping = None\n",
        );
        for (case, extra, after, retry) in [
            ("parked", "", WRITE, false),
            ("node", "def ping(): pass\n", WRITE, true),
            ("alias", "from lib import run as ping\n", WRITE, true),
            (
                "value",
                "def run(): pass\nclass Other:\n    ping = run\n",
                WRITE,
                true,
            ),
            ("namesake", "class Base: pass\n", WRITE, true),
            ("base", "class Ancestor: pass\n", MOVED, true),
        ] {
            let mut trials = Vec::new();
            for pings in [0, 5] {
                let name = format!("python-opaque-{case}-{pings}");
                let dir = TestDir::new(&name);
                let db = default_db_path(dir.path()).unwrap();
                let files = wide_subclass_files(1, 0, pings);
                let sub = (files[0].0.as_str(), files[0].1.as_str());
                let initial = [BASE, ("pkg/extra.py", extra), sub];
                write_files(dir.path(), &initial);
                sync_changed_paths(dir.path(), &db, initial.iter().map(|f| f.0)).unwrap();
                let mut sites = Vec::new();
                for edited in [after, BASE] {
                    take_dependent_sites();
                    take_dependent_refreshes();
                    write_files(dir.path(), &[edited]);
                    sync_changed_paths(dir.path(), &db, [edited.0]).unwrap();
                    let (whole, _) = whole_and_site_refreshes();
                    assert!(!whole.iter().any(|p| p == sub.0), "{name} {whole:?}");
                    sites.push(
                        take_dependent_sites()
                            .get(sub.0)
                            .copied()
                            .unwrap_or_default(),
                    );
                    let tag = if edited == BASE { "before" } else { "after" };
                    assert_eq!(
                        edge_projection(&db),
                        fresh_edges(&format!("{name}-{tag}"), &[edited, initial[1], sub]),
                        "{name}"
                    );
                }
                trials.push(sites);
            }
            for direction in 0..2 {
                assert_eq!(
                    trials[1][direction],
                    trials[0][direction] + if retry { 5 } else { 0 },
                    "{case} {trials:?}"
                );
            }
        }
    }

    const TS_BARREL_X: (&str, &str) = ("src/x.ts", "export interface X {\n  m(): string;\n}\n");
    const TS_BARREL_Y: (&str, &str) = ("src/y.ts", "export interface Y {\n  m(): string;\n}\n");
    const TS_BARREL_NAMES_X: (&str, &str) =
        ("src/names.ts", "export { X as First } from \"./x\";\n");
    const TS_BARREL_NAMES_Y: (&str, &str) =
        ("src/names.ts", "export { Y as First } from \"./y\";\n");
    const TS_BARREL_Z: (&str, &str) = (
        "src/z.ts",
        "import { First } from \"./names\";\n\nexport interface Z extends First {}\n",
    );
    const TS_BARREL_W: (&str, &str) = (
        "src/w.ts",
        "import { Z } from \"./z\";\n\nexport class W implements Z {\n  run() {\n    return this.m();\n  }\n}\n",
    );
    const TS_BARREL_OTHER: (&str, &str) = (
        "src/other.ts",
        "export class Other {\n  ping() {\n    return 1;\n  }\n}\n",
    );
    const TS_BARREL_BASE: (&str, &str) = (
        "src/base.ts",
        "import { Other } from \"./other\";\n\nexport class Base {}\n",
    );
    const TS_BARREL_BASE_ON_OTHER: (&str, &str) = (
        "src/base.ts",
        "import { Other } from \"./other\";\n\nexport class Base extends Other {}\n",
    );
    const TS_BARREL_KID: (&str, &str) = (
        "src/kid.ts",
        "import { Base } from \"./base\";\n\nexport class Kid extends Base {\n  run() {\n    return this.ping();\n  }\n}\n",
    );

    /// One sync both gives a base class a base of its own and moves a
    /// barrel's re-export, so the importer of the barrel is re-resolved
    /// whole and its type's supertype moves: the walks of the calls on the
    /// caller's own class read the changed files' part once, however many
    /// times the dependents are compared, and the index ends where a fresh
    /// one does.
    #[test]
    fn a_sync_reads_the_changed_files_part_of_the_walks_once() {
        let dir = TestDir::new("ts-walks-changed-part-once");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            TS_BARREL_X,
            TS_BARREL_Y,
            TS_BARREL_NAMES_X,
            TS_BARREL_Z,
            TS_BARREL_W,
            TS_BARREL_OTHER,
            TS_BARREL_BASE,
            TS_BARREL_KID,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        crate::class_heads::take_walk_changed_parts();
        write_files(dir.path(), &[TS_BARREL_NAMES_Y, TS_BARREL_BASE_ON_OTHER]);
        sync_changed_paths(
            dir.path(),
            &db,
            [TS_BARREL_NAMES_Y.0, TS_BARREL_BASE_ON_OTHER.0],
        )
        .unwrap();
        assert_eq!(crate::class_heads::take_walk_changed_parts(), 1);
        let after = [
            TS_BARREL_X,
            TS_BARREL_Y,
            TS_BARREL_NAMES_Y,
            TS_BARREL_Z,
            TS_BARREL_W,
            TS_BARREL_OTHER,
            TS_BARREL_BASE_ON_OTHER,
            TS_BARREL_KID,
        ];
        let synced = edge_projection(&db);
        assert!(
            synced
                .iter()
                .any(|edge| edge.contains("run -[calls]-> src/y.ts:Y::m")),
            "{synced:#?}"
        );
        assert_eq!(
            synced,
            fresh_edges("ts-walks-changed-part-once-fresh", &after)
        );
    }

    const TS_SWAP_NAMES_XY: (&str, &str) = (
        "src/names.ts",
        "export { X as First } from \"./x\";\nexport { Y as Second } from \"./y\";\n",
    );
    const TS_SWAP_NAMES_YX: (&str, &str) = (
        "src/names.ts",
        "export { Y as First } from \"./y\";\nexport { X as Second } from \"./x\";\n",
    );
    const PY_REEXPORT_A: (&str, &str) = ("pkg/a.py", "class Base:\n    pass\n");
    const PY_REEXPORT_B: (&str, &str) = ("pkg/b.py", "class Base:\n    pass\n");
    const PY_REEXPORT_FROM_A: (&str, &str) = ("pkg/__init__.py", "from pkg.a import Base\n");
    const PY_REEXPORT_FROM_B: (&str, &str) = ("pkg/__init__.py", "from pkg.b import Base\n");

    /// `count` interfaces, each extending the barrel's `First` and `Second`
    /// in that order.
    fn ts_barrel_extenders(count: usize) -> String {
        let mut text = String::from("import { First, Second } from \"./names\";\n");
        for index in 0..count {
            text.push_str(&format!(
                "\nexport interface Z{index} extends First, Second {{}}\n"
            ));
        }
        text
    }

    /// `count` classes on the package's `Base`.
    fn py_reexport_users(count: usize) -> String {
        let mut text = String::from("from pkg import Base\n");
        for index in 0..count {
            text.push_str(&format!("\n\nclass U{index}(Base):\n    pass\n"));
        }
        text
    }

    /// Index `initial` (`full`: a full index, whose stored references stand
    /// in for an unchanged file's), sync `edit`, and count the steps that
    /// found the moved types' declarations (whole, at sites); the index ends
    /// where a fresh one does.
    fn moved_declaration_steps(
        name: &str,
        initial: &[(&str, &str)],
        edit: (&str, &str),
        full: bool,
    ) -> (usize, usize) {
        let (dir, db) = if full {
            fully_indexed(name, initial)
        } else {
            let dir = TestDir::new(name);
            let db = default_db_path(dir.path()).unwrap();
            write_files(dir.path(), initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            (dir, db)
        };
        crate::class_heads::take_moved_declaration_steps();
        write_files(dir.path(), &[edit]);
        sync_changed_paths(dir.path(), &db, [edit.0]).unwrap();
        let steps = crate::class_heads::take_moved_declaration_steps();
        let after: Vec<(&str, &str)> = initial
            .iter()
            .map(|file| if file.0 == edit.0 { edit } else { *file })
            .collect();
        assert_eq!(
            edge_projection(&db),
            fresh_edges(&format!("{name}-fresh"), &after),
            "{name}"
        );
        steps
    }

    /// Every type of one file moves its supertypes: a barrel swaps the two
    /// names its interfaces extend (the file is compared whole), or a
    /// package re-exports another base for its classes under a full index
    /// (the file is compared at its sites). Finding the moved types' declarations takes
    /// steps in proportion to the file's types, about twice the steps for
    /// twice the types.
    #[test]
    fn finding_the_moved_types_declarations_grows_with_a_files_types() {
        let mut steps: Vec<(usize, usize, usize)> = Vec::new();
        for count in [40, 80] {
            let extenders = ts_barrel_extenders(count);
            let (whole, _) = moved_declaration_steps(
                &format!("ts-moved-declarations-{count}"),
                &[
                    TS_BARREL_X,
                    TS_BARREL_Y,
                    TS_SWAP_NAMES_XY,
                    ("src/zs.ts", extenders.as_str()),
                ],
                TS_SWAP_NAMES_YX,
                false,
            );
            let users = py_reexport_users(count);
            let (_, sites) = moved_declaration_steps(
                &format!("py-moved-declarations-{count}"),
                &[
                    PY_REEXPORT_A,
                    PY_REEXPORT_B,
                    PY_REEXPORT_FROM_A,
                    ("pkg/users.py", users.as_str()),
                ],
                PY_REEXPORT_FROM_B,
                true,
            );
            steps.push((count, whole, sites));
        }
        for &(count, whole, sites) in &steps {
            // Each moved type's declaration is found, in steps in proportion
            // to the file's types.
            assert!((count..=3 * count).contains(&whole), "{steps:?}");
            assert!((count..=3 * count).contains(&sites), "{steps:?}");
        }
        let [(_, whole, sites), (_, doubled_whole, doubled_sites)] = steps[..] else {
            unreachable!()
        };
        assert!(2 * doubled_whole <= 5 * whole, "{steps:?}");
        assert!(2 * doubled_sites <= 5 * sites, "{steps:?}");
    }

    fn class_heads_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::class_heads::VERSION_KEY)
            .unwrap()
    }

    fn class_head_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(crate::class_heads::ROW_KEY_PREFIX)
            .unwrap()
    }

    const PY_BASE: (&str, &str) = (
        "pkg/base.py",
        "class Base:\n    @classmethod\n    def create(cls):\n        return cls()\n",
    );
    const PY_OTHER: (&str, &str) = (
        "pkg/other.py",
        "class Other:\n    @classmethod\n    def create(cls):\n        return cls()\n",
    );
    const PY_USER_BASE: (&str, &str) = (
        "pkg/user.py",
        "from pkg.base import Base\nfrom pkg.other import Other\n\n\nclass User(Base):\n    pass\n",
    );
    const PY_USER_OTHER: (&str, &str) = (
        "pkg/user.py",
        "from pkg.base import Base\nfrom pkg.other import Other\n\n\nclass User(Other):\n    pass\n",
    );
    const PY_SERVICE: (&str, &str) = (
        "pkg/service.py",
        "from pkg.user import User\n\n\ndef make():\n    return User.create()\n",
    );
    const PY_SPARE: (&str, &str) = ("pkg/spare.py", "def idle():\n    return 0\n");
    const PY_SPARE_EDITED: (&str, &str) = ("pkg/spare.py", "def idle():\n    return 1\n");

    /// W5-07: a sync failing after its mutations leaves the class-head marker
    /// away, so the next sync, with nothing changed or with an unrelated
    /// change, re-resolves every file a walk from a class name reads and
    /// rebuilds the rows: `User.create()`, whose class now extends the other
    /// base, ends where a fresh index puts it.
    #[test]
    fn a_class_head_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let to_other = |db: &Path| {
            edge_projection(db)
                .iter()
                .any(|edge| edge.contains("make -[calls]-> pkg/other.py:Other::create"))
        };
        for unrelated in [false, true] {
            let dir = TestDir::new(if unrelated {
                "class-heads-fail-unrelated"
            } else {
                "class-heads-fail"
            });
            let db = default_db_path(dir.path()).unwrap();
            let initial = [PY_BASE, PY_OTHER, PY_USER_BASE, PY_SERVICE, PY_SPARE];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            assert_eq!(
                class_heads_marker(&db),
                Some(crate::class_heads::VERSION.to_string())
            );
            assert!(!to_other(&db), "{:#?}", edge_projection(&db));

            write_files(dir.path(), &[PY_USER_OTHER]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, [PY_USER_OTHER.0]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                class_heads_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );

            let spare = if unrelated {
                write_files(dir.path(), &[PY_SPARE_EDITED]);
                sync_changed_paths(dir.path(), &db, [PY_SPARE.0]).unwrap();
                PY_SPARE_EDITED
            } else {
                sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
                PY_SPARE
            };
            assert_eq!(
                class_heads_marker(&db),
                Some(crate::class_heads::VERSION.to_string())
            );
            let fresh = [PY_BASE, PY_OTHER, PY_USER_OTHER, PY_SERVICE, spare];
            let name = if unrelated {
                "class-heads-fresh-unrelated"
            } else {
                "class-heads-fresh"
            };
            assert_eq!(edge_projection(&db), fresh_edges(name, &fresh));
            assert!(to_other(&db), "{:#?}", edge_projection(&db));
        }
    }

    /// W5-07: an index whose class-head marker and rows alone are gone (the
    /// other markers written back) has every file a walk reads re-resolved
    /// and every row rebuilt by its next sync, even one with nothing
    /// changed: the class-name call an older sync lost comes back.
    #[test]
    fn an_index_without_only_the_class_head_marker_rebuilds_its_rows_with_nothing_changed() {
        let version = Some(crate::class_heads::VERSION.to_string());
        let dir = TestDir::new("class-heads-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [PY_BASE, PY_OTHER, PY_USER_BASE, PY_SERVICE, PY_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(class_heads_marker(&db), version);
        let rows = class_head_rows(&db);
        assert!(
            rows.iter().any(|(key, _)| key == "class_heads:pkg/user.py"),
            "{rows:#?}"
        );
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE qualified_name = 'Base::create')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge an older sync lost");
            store
                .delete_project_metadata_with_prefix(crate::class_heads::ROW_KEY_PREFIX)
                .unwrap();
            store
                .delete_project_metadata(crate::class_heads::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        assert_eq!(
            php_marker(&db),
            Some(crate::php_heads::VERSION.to_string()),
            "the other markers stay"
        );
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(class_heads_marker(&db), version);
        assert_eq!(class_head_rows(&db), rows);
        assert_eq!(edge_projection(&db), expected);
    }

    /// A Python entry of a class-head row records the base list read whole
    /// (`27c904b0`): an index whose marker is the version before, whose row
    /// for a wrapped list holds no base (as the three-line reading wrote
    /// it), rebuilds every row on its next sync, with an unrelated edit, so
    /// a later sync that re-resolves the call through the class reads its
    /// base, as a fresh index does.
    #[test]
    fn an_index_at_the_previous_class_head_version_rebuilds_its_python_rows() {
        let base = (
            "pkg/base.py",
            "class Base:\n    @classmethod\n    def create(cls):\n        return cls()\n",
        );
        let base_edited = (
            "pkg/base.py",
            "class Base:\n    @classmethod\n    def create(cls):\n        return cls()\n\n    def extra(self):\n        return 1\n",
        );
        let child = (
            "pkg/child.py",
            "from pkg.base import Base\n\n\nclass Child(\n    Base,\n):\n    pass\n",
        );
        let service = (
            "pkg/service.py",
            "from pkg.child import Child\n\n\ndef make():\n    return Child.create()\n",
        );
        let dir = TestDir::new("class-heads-previous-version");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [base, child, service, PY_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let rows = class_head_rows(&db);
        {
            let store = Store::open(&db).unwrap();
            let stale = crate::class_heads::HeadsRow {
                entries: vec![crate::class_heads::HeadEntry {
                    language: codegraph_core::types::Language::Python,
                    name: "Child".to_string(),
                    attributes: Default::default(),
                    heads: Vec::new(),
                }],
            };
            store
                .set_project_metadata(&crate::class_heads::row_key(child.0), &stale.encode())
                .unwrap();
            store
                .set_project_metadata(crate::class_heads::VERSION_KEY, "2")
                .unwrap();
        }
        write_files(dir.path(), &[PY_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, [PY_SPARE_EDITED.0]).unwrap();
        assert_eq!(
            class_heads_marker(&db),
            Some(crate::class_heads::VERSION.to_string())
        );
        assert_eq!(class_head_rows(&db), rows);

        write_files(dir.path(), &[base_edited]);
        sync_changed_paths(dir.path(), &db, [base_edited.0]).unwrap();
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "class-heads-previous-version-fresh",
                &[base_edited, child, service, PY_SPARE_EDITED]
            )
        );
        assert!(
            edge_projection(&db)
                .iter()
                .any(|edge| edge
                    .starts_with("pkg/service.py:make -[calls]-> pkg/base.py:Base::create")),
            "{:#?}",
            edge_projection(&db)
        );
    }

    /// Upstream #2608: under the marker a full index wrote, a sync that gives
    /// a class the method an unchanged module calls through its module-level
    /// instance re-resolves that module from its stored references, at the
    /// sites of the calls through the instance, not whole: its other calls
    /// are not resolved again however many there are. With the stored
    /// references not standing in, the module goes whole.
    #[test]
    fn a_class_gaining_a_method_re_resolves_only_the_calls_through_its_instances() {
        let mut module = String::from(
            "from scene import SceneService\n\n_svc = SceneService()\n\n\ndef remove(obj):\n    _svc.delete(obj)\n\n\ndef noise():\n",
        );
        for index in 0..200 {
            module.push_str(&format!("    helper{index}({index})\n"));
        }
        let scene = (
            "scene.py",
            "class SceneService:\n    def purge(self):\n        return 1\n",
        );
        let scene_gains = (
            "scene.py",
            "class SceneService:\n    def purge(self):\n        return 1\n\n    def delete(self, obj):\n        return obj\n",
        );
        let reaches = |db: &Path| {
            edge_projection(db).iter().any(|edge| {
                edge.starts_with("svc.py:remove -[calls]-> scene.py:SceneService::delete")
            })
        };

        let (dir, db) = fully_indexed("python-instance-call-sites", &[scene, ("svc.py", &module)]);
        take_dependent_refreshes();
        write_files(dir.path(), &[scene_gains]);
        sync_changed_paths(dir.path(), &db, ["scene.py"]).unwrap();
        assert!(reaches(&db), "{:#?}", edge_projection(&db));
        assert_eq!(take_dependent_refreshes(), [refresh("svc.py", true, false)]);

        let dir = TestDir::new("python-instance-call-sites-unstored");
        let db = default_db_path(dir.path()).unwrap();
        write_files(dir.path(), &[scene, ("svc.py", &module)]);
        sync_changed_paths(dir.path(), &db, ["scene.py", "svc.py"]).unwrap();
        assert_eq!(stored_refs_marker(&db), None);
        take_dependent_refreshes();
        write_files(dir.path(), &[scene_gains]);
        sync_changed_paths(dir.path(), &db, ["scene.py"]).unwrap();
        assert!(reaches(&db), "{:#?}", edge_projection(&db));
        assert_eq!(take_dependent_refreshes(), [refresh("svc.py", false, true)]);
    }

    /// Upstream `cd04b21a`: a Python base's type argument is no supertype,
    /// so a class-head row records `Repo(Base[User])` as `Base` alone. An
    /// edit of the type argument alone (`Base[User]` to `Base[Account]`)
    /// changes no row, so the sync re-resolves the files with an edge into
    /// the edited one (`class Child(Repo)`) and no file a walk through its
    /// head reaches: the class-name call through the subclass, in a module
    /// with no edge into the edited file, is not resolved again, and stays
    /// where a fresh index puts it.
    #[test]
    fn a_python_type_argument_edit_re_resolves_no_class_name_call_below_it() {
        let base = (
            "pkg/base.py",
            "class Base:\n    @classmethod\n    def load(cls):\n        return cls()\n",
        );
        let models = (
            "pkg/models.py",
            "class User:\n    @classmethod\n    def save(cls):\n        return 1\n\n\nclass Account:\n    @classmethod\n    def save(cls):\n        return 2\n",
        );
        let repo = (
            "pkg/repo.py",
            "from pkg.base import Base\nfrom pkg.models import Account, User\n\n\nclass Repo(Base[User]):\n    pass\n",
        );
        let repo_edited = (
            "pkg/repo.py",
            "from pkg.base import Base\nfrom pkg.models import Account, User\n\n\nclass Repo(Base[Account]):\n    pass\n",
        );
        let child = (
            "pkg/child.py",
            "from pkg.repo import Repo\n\n\nclass Child(Repo):\n    pass\n",
        );
        let caller = (
            "pkg/caller.py",
            "from pkg.child import Child\n\n\ndef load():\n    return Child.load()\n\n\ndef save():\n    return Child.save()\n",
        );
        let files = [base, models, repo, child, caller];
        let (dir, db) = fully_indexed("python-type-argument-edit", &files);
        let rows = class_head_rows(&db);
        take_dependent_refreshes();
        write_files(dir.path(), &[repo_edited]);
        sync_changed_paths(dir.path(), &db, [repo.0]).unwrap();
        assert_eq!(
            take_dependent_refreshes(),
            [refresh("pkg/child.py", true, false)]
        );
        assert_eq!(class_head_rows(&db), rows);
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "python-type-argument-edit-fresh",
                &[base, models, repo_edited, child, caller]
            )
        );
        assert!(
            edge_projection(&db).iter().any(
                |edge| edge.starts_with("pkg/caller.py:load -[calls]-> pkg/base.py:Base::load")
            ),
            "{:#?}",
            edge_projection(&db)
        );
    }

    fn metadata(db: &Path, key: &str) -> Option<String> {
        Store::open(db).unwrap().get_project_metadata(key).unwrap()
    }

    const TS_CONFIG_PLAIN: (&str, &str) = ("tsconfig.json", "{\"compilerOptions\":{}}\n");
    const TS_CONFIG_PATHS: (&str, &str) = (
        "tsconfig.json",
        "{\"compilerOptions\":{\"baseUrl\":\".\",\"paths\":{\"@lib/*\":[\"src/lib/*\"]}}}\n",
    );
    const TS_MATH: (&str, &str) = (
        "src/lib/math.ts",
        "export function double(value: number): number {\n  return value * 2;\n}\n",
    );
    const TS_MAIN: (&str, &str) = (
        "src/main.ts",
        "import { double } from '@lib/math';\n\nexport function run(): number {\n  return double(2);\n}\n",
    );
    const TS_SPARE: (&str, &str) = ("src/spare.ts", "export const spare = 0;\n");
    const TS_SPARE_EDITED: (&str, &str) = ("src/spare.ts", "export const spare = 1;\n");

    /// Drops the import edge of `double`, as an older sync could have lost it.
    const DROP_DOUBLE_IMPORT: &str = "DELETE FROM edges WHERE kind = 'imports' AND target = \
         (SELECT id FROM nodes WHERE name = 'double' AND kind = 'function')";

    fn imports_double(db: &Path) -> bool {
        edge_projection(db)
            .iter()
            .any(|edge| edge.contains("src/main.ts -[imports]-> src/lib/math.ts:double"))
    }

    /// W5-06: a sync failing after a control file's change left the control
    /// marker away, so the next sync, with nothing changed or with an
    /// unrelated change, re-resolves every JS-family file and rewrites the
    /// rows: the alias import ends where a fresh index puts it.
    #[test]
    fn a_control_input_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        for unrelated in [false, true] {
            let dir = TestDir::new(if unrelated {
                "control-inputs-fail-unrelated"
            } else {
                "control-inputs-fail"
            });
            let db = default_db_path(dir.path()).unwrap();
            let initial = [TS_CONFIG_PLAIN, TS_MATH, TS_MAIN, TS_SPARE];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            assert_eq!(
                metadata(&db, crate::control_inputs::VERSION_KEY),
                Some(crate::control_inputs::VERSION.to_string())
            );
            assert!(!imports_double(&db), "{:#?}", edge_projection(&db));

            write_files(dir.path(), &[TS_CONFIG_PATHS]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, [TS_CONFIG_PATHS.0]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                metadata(&db, crate::control_inputs::VERSION_KEY),
                None,
                "a failed sync leaves the marker away"
            );

            let spare = if unrelated {
                write_files(dir.path(), &[TS_SPARE_EDITED]);
                sync_changed_paths(dir.path(), &db, [TS_SPARE.0]).unwrap();
                TS_SPARE_EDITED
            } else {
                sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
                TS_SPARE
            };
            assert_eq!(
                metadata(&db, crate::control_inputs::VERSION_KEY),
                Some(crate::control_inputs::VERSION.to_string())
            );
            let fresh = [TS_CONFIG_PATHS, TS_MATH, TS_MAIN, spare];
            let name = if unrelated {
                "control-inputs-fresh-unrelated"
            } else {
                "control-inputs-fresh"
            };
            assert_eq!(edge_projection(&db), fresh_edges(name, &fresh));
            assert!(imports_double(&db), "{:#?}", edge_projection(&db));
        }
    }

    /// W5-06: an index whose control marker alone is gone re-resolves every
    /// file of the three kinds once, but re-extracts none; one whose
    /// frameworks marker alone is gone re-extracts every file.
    #[test]
    fn a_missing_marker_reresolves_and_a_missing_frameworks_marker_reextracts() {
        let dir = TestDir::new("control-inputs-markers");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [TS_CONFIG_PATHS, TS_MATH, TS_MAIN, TS_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store.connection().execute(DROP_DOUBLE_IMPORT, []).unwrap();
            assert_eq!(dropped, 1, "the import edge an older sync lost");
            store
                .delete_project_metadata(crate::control_inputs::VERSION_KEY)
                .unwrap();
        }
        let outcome = sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(outcome.files_reindexed, 0, "no file is re-extracted");
        assert_eq!(edge_projection(&db), expected);
        assert_eq!(
            metadata(&db, crate::control_inputs::VERSION_KEY),
            Some(crate::control_inputs::VERSION.to_string())
        );

        Store::open(&db)
            .unwrap()
            .delete_project_metadata(crate::control_inputs::FRAMEWORKS_VERSION_KEY)
            .unwrap();
        let outcome = sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(
            outcome.files_reindexed, 3,
            "every source file is re-extracted"
        );
        assert_eq!(edge_projection(&db), expected);
        assert_eq!(
            metadata(&db, crate::control_inputs::FRAMEWORKS_VERSION_KEY),
            Some(crate::control_inputs::FRAMEWORKS_VERSION.to_string())
        );
    }

    /// W5-06: a control row that cannot be read counts as changed: its kind
    /// re-resolves whole and the row is rewritten.
    #[test]
    fn a_corrupt_control_row_counts_as_changed() {
        let dir = TestDir::new("control-inputs-corrupt");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [TS_CONFIG_PATHS, TS_MATH, TS_MAIN];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let expected = edge_projection(&db);
        let row_key = crate::control_inputs::ControlKind::Js.row_key();
        let row = metadata(&db, &row_key).expect("the JS row");
        {
            let store = Store::open(&db).unwrap();
            store.connection().execute(DROP_DOUBLE_IMPORT, []).unwrap();
            store.set_project_metadata(&row_key, "not json").unwrap();
        }
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(edge_projection(&db), expected);
        assert_eq!(metadata(&db, &row_key), Some(row));
    }

    /// W7-19b: an index from before the `python` control kind has no row for
    /// it. The first sync counts the kind as moved, so it detects the
    /// frameworks (here as before: nothing is extracted again), writes the
    /// row and leaves the graph as it was; the next sync does not count it.
    #[test]
    fn a_missing_python_control_row_detects_the_frameworks_once() {
        let dir = TestDir::new("control-inputs-python-row");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            ("manage.py", "import sys\n"),
            (
                "shop/urls.py",
                "from django.urls import path\nfrom . import views\n\nurlpatterns = [\n    path(\"products/\", views.product_list),\n]\n",
            ),
            (
                "shop/views.py",
                "def product_list(request):\n    return None\n",
            ),
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let expected = edge_projection(&db);
        assert!(
            expected
                .iter()
                .any(|edge| edge.starts_with("shop/urls.py:shop/urls.py::route:products/ -[references]-> shop/views.py:product_list")),
            "{expected:#?}"
        );
        let row_key = crate::control_inputs::ControlKind::Python.row_key();
        let row = metadata(&db, &row_key).expect("the Python row");
        let moved = |db: &Path| {
            let store = Store::open(db).unwrap();
            crate::control_inputs::check(&store, dir.path(), false, false, &[], &[])
                .unwrap()
                .changed
                .contains(&crate::control_inputs::ControlKind::Python)
        };
        assert!(!moved(&db));
        Store::open(&db)
            .unwrap()
            .delete_project_metadata(&row_key)
            .unwrap();
        assert!(moved(&db));
        let outcome = sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(outcome.files_reindexed, 0, "Django was detected before");
        assert_eq!(edge_projection(&db), expected);
        assert_eq!(metadata(&db, &row_key), Some(row));
        assert_eq!(
            metadata(&db, crate::control_inputs::FRAMEWORKS_KEY),
            Some("[\"django\"]".to_string())
        );
        assert!(!moved(&db));
    }

    /// W7-19c: likewise for the `jvm` kind. The first sync after the row is
    /// gone detects the frameworks once (Spring, as before), writes the row
    /// back and leaves the graph as it was; the next does not count it.
    #[test]
    fn a_missing_jvm_control_row_detects_the_frameworks_once() {
        let dir = TestDir::new("control-inputs-jvm-row");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            (
                "pom.xml",
                "<project><dependency>spring-boot-starter-web</dependency></project>\n",
            ),
            (
                "src/main/java/demo/HelloController.java",
                "package demo;\n\n@RestController\npublic class HelloController {\n    @GetMapping(\"/hello\")\n    public String hello() {\n        return \"hi\";\n    }\n}\n",
            ),
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let expected = edge_projection(&db);
        assert!(
            expected.iter().any(|edge| edge.starts_with("src/main/java/demo/HelloController.java:")
                && edge.contains("-[references]-> src/main/java/demo/HelloController.java:demo::HelloController::hello")),
            "{expected:#?}"
        );
        let row_key = crate::control_inputs::ControlKind::Jvm.row_key();
        let row = metadata(&db, &row_key).expect("the JVM row");
        let moved = |db: &Path| {
            let store = Store::open(db).unwrap();
            crate::control_inputs::check(&store, dir.path(), false, false, &[], &[])
                .unwrap()
                .changed
                .contains(&crate::control_inputs::ControlKind::Jvm)
        };
        assert!(!moved(&db));
        Store::open(&db)
            .unwrap()
            .delete_project_metadata(&row_key)
            .unwrap();
        assert!(moved(&db));
        let outcome = sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(outcome.files_reindexed, 0, "Spring was detected before");
        assert_eq!(edge_projection(&db), expected);
        assert_eq!(metadata(&db, &row_key), Some(row));
        assert_eq!(
            metadata(&db, crate::control_inputs::FRAMEWORKS_KEY),
            Some("[\"spring\"]".to_string())
        );
        assert!(!moved(&db));
    }

    /// W7-19d: likewise for the `php` kind, in an index built before it
    /// and the Laravel and Drupal lanes. The first sync detects the
    /// frameworks once (Laravel and Drupal, as before), re-resolves every
    /// route file's references once, bringing back the edges an older sync
    /// lost, and writes the row and both markers back; the next counts
    /// neither.
    #[test]
    fn a_missing_php_control_row_and_lane_markers_detect_and_re_resolve_once() {
        let dir = TestDir::new("control-inputs-php-row");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            LARAVEL_ARTISAN,
            LARAVEL_ROUTES,
            LARAVEL_INDEX,
            DRUPAL_COMPOSER,
            DRUPAL_ROUTING,
            DRUPAL_METHOD,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let expected = edge_projection(&db);
        assert!(
            expected
                .iter()
                .any(|edge| edge.starts_with("routes/web.php:")
                    && edge.contains(&format!("-[references]-> {}:", LARAVEL_INDEX.0))),
            "{expected:#?}"
        );
        assert!(
            expected
                .iter()
                .any(|edge| edge.starts_with(&format!("{}:", DRUPAL_ROUTING.0))
                    && edge.contains("GreetingController::hello ")),
            "{expected:#?}"
        );
        let row_key = crate::control_inputs::ControlKind::Php.row_key();
        let row = metadata(&db, &row_key).expect("the PHP row");
        let frameworks = metadata(&db, crate::control_inputs::FRAMEWORKS_KEY);
        assert!(
            frameworks
                .as_deref()
                .is_some_and(|found| found.contains("\"laravel\"") && found.contains("\"drupal\"")),
            "{frameworks:?}"
        );
        let moved = |db: &Path| {
            let store = Store::open(db).unwrap();
            crate::control_inputs::check(&store, dir.path(), false, false, &[], &[])
                .unwrap()
                .changed
                .contains(&crate::control_inputs::ControlKind::Php)
        };
        let lanes_pending = |db: &Path| {
            let store = Store::open(db).unwrap();
            (
                crate::laravel_routes::needs_bootstrap(&store).unwrap(),
                crate::drupal_refs::needs_bootstrap(&store).unwrap(),
            )
        };
        assert!(!moved(&db));
        assert_eq!(lanes_pending(&db), (false, false));
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'references' AND source IN (SELECT id FROM \
                     nodes WHERE kind = 'route')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 2, "the route edges an older sync lost");
            store.delete_project_metadata(&row_key).unwrap();
            store
                .delete_project_metadata(crate::laravel_routes::VERSION_KEY)
                .unwrap();
            store
                .delete_project_metadata(crate::drupal_refs::VERSION_KEY)
                .unwrap();
        }
        assert!(moved(&db));
        assert_eq!(lanes_pending(&db), (true, true));
        let outcome = sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(
            outcome.files_reindexed, 0,
            "Laravel and Drupal were detected before"
        );
        assert_eq!(edge_projection(&db), expected);
        assert_eq!(metadata(&db, &row_key), Some(row));
        assert_eq!(
            metadata(&db, crate::control_inputs::FRAMEWORKS_KEY),
            frameworks
        );
        assert!(!moved(&db));
        assert_eq!(lanes_pending(&db), (false, false));
    }

    /// W7-19e: likewise for the `ruby` kind, in an index built before it
    /// and the Rails lane. The first sync detects the frameworks once (Rails,
    /// as before), re-resolves every route file's references once, bringing
    /// back the edge an older sync lost, and writes the row and the marker
    /// back; the next counts neither.
    #[test]
    fn a_missing_ruby_control_row_and_lane_marker_detect_and_re_resolve_once() {
        let dir = TestDir::new("control-inputs-ruby-row");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [RAILS_GEMFILE, RAILS_ROUTES, RAILS_INDEX];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let expected = edge_projection(&db);
        assert!(
            expected
                .iter()
                .any(|edge| edge.starts_with(&format!("{}:", RAILS_ROUTES.0))
                    && edge.contains(&format!("-[references]-> {}:", RAILS_INDEX.0))),
            "{expected:#?}"
        );
        let row_key = crate::control_inputs::ControlKind::Ruby.row_key();
        let row = metadata(&db, &row_key).expect("the Ruby row");
        let frameworks = metadata(&db, crate::control_inputs::FRAMEWORKS_KEY);
        assert!(
            frameworks
                .as_deref()
                .is_some_and(|found| found.contains("\"rails\"")),
            "{frameworks:?}"
        );
        let moved = |db: &Path| {
            let store = Store::open(db).unwrap();
            crate::control_inputs::check(&store, dir.path(), false, false, &[], &[])
                .unwrap()
                .changed
                .contains(&crate::control_inputs::ControlKind::Ruby)
        };
        let lane_pending = |db: &Path| {
            let store = Store::open(db).unwrap();
            crate::rails_routes::needs_bootstrap(&store).unwrap()
        };
        assert!(!moved(&db));
        assert!(!lane_pending(&db));
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'references' AND source IN (SELECT id FROM \
                     nodes WHERE kind = 'route')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the route edge an older sync lost");
            store.delete_project_metadata(&row_key).unwrap();
            store
                .delete_project_metadata(crate::rails_routes::VERSION_KEY)
                .unwrap();
        }
        assert!(moved(&db));
        assert!(lane_pending(&db));
        let outcome = sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(outcome.files_reindexed, 0, "Rails was detected before");
        assert_eq!(edge_projection(&db), expected);
        assert_eq!(metadata(&db, &row_key), Some(row));
        assert_eq!(
            metadata(&db, crate::control_inputs::FRAMEWORKS_KEY),
            frameworks
        );
        assert!(!moved(&db));
        assert!(!lane_pending(&db));
    }

    /// W7-19g: likewise for the `swift` kind, in an index built before it
    /// and the Vapor lane. The first sync detects the frameworks once (Vapor,
    /// as before), re-resolves every route file's references once, bringing
    /// back the edge an older sync lost, and writes the row and the marker
    /// back; the next counts neither.
    #[test]
    fn a_missing_swift_control_row_and_lane_marker_detect_and_re_resolve_once() {
        let dir = TestDir::new("control-inputs-swift-row");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [VAPOR_PACKAGE, VAPOR_ROUTES, VAPOR_REQUEST];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let expected = edge_projection(&db);
        assert!(vapor_routed(&db), "{expected:#?}");
        let row_key = crate::control_inputs::ControlKind::Swift.row_key();
        let row = metadata(&db, &row_key).expect("the Swift row");
        let frameworks = metadata(&db, crate::control_inputs::FRAMEWORKS_KEY);
        assert!(
            frameworks
                .as_deref()
                .is_some_and(|found| found.contains("\"vapor\"")),
            "{frameworks:?}"
        );
        let moved = |db: &Path| {
            let store = Store::open(db).unwrap();
            crate::control_inputs::check(&store, dir.path(), false, false, &[], &[])
                .unwrap()
                .changed
                .contains(&crate::control_inputs::ControlKind::Swift)
        };
        let lane_pending = |db: &Path| {
            let store = Store::open(db).unwrap();
            crate::vapor_routes::needs_bootstrap(&store).unwrap()
        };
        assert!(!moved(&db));
        assert!(!lane_pending(&db));
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'references' AND source IN (SELECT id FROM \
                     nodes WHERE kind = 'route')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the route edge an older sync lost");
            store.delete_project_metadata(&row_key).unwrap();
            store
                .delete_project_metadata(crate::vapor_routes::VERSION_KEY)
                .unwrap();
        }
        assert!(moved(&db));
        assert!(lane_pending(&db));
        let outcome = sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(outcome.files_reindexed, 0, "Vapor was detected before");
        assert_eq!(edge_projection(&db), expected);
        assert_eq!(metadata(&db, &row_key), Some(row));
        assert_eq!(
            metadata(&db, crate::control_inputs::FRAMEWORKS_KEY),
            frameworks
        );
        assert!(!moved(&db));
        assert!(!lane_pending(&db));
    }

    /// W5-06: a control file a watcher event names is read whole, so one
    /// replaced with its size and modification time kept still counts as
    /// changed.
    #[test]
    fn a_named_control_file_replaced_with_its_size_and_mtime_kept_is_compared() {
        let dir = TestDir::new("control-inputs-same-stat");
        let db = default_db_path(dir.path()).unwrap();
        // The same length as TS_CONFIG_PATHS, aliasing another folder.
        let elsewhere = (
            "tsconfig.json",
            "{\"compilerOptions\":{\"baseUrl\":\".\",\"paths\":{\"@lib/*\":[\"src/xyz/*\"]}}}\n",
        );
        assert_eq!(elsewhere.1.len(), TS_CONFIG_PATHS.1.len());
        let initial = [elsewhere, TS_MATH, TS_MAIN];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert!(!imports_double(&db), "{:#?}", edge_projection(&db));
        let config = dir.path().join("tsconfig.json");
        let modified = fs::metadata(&config).unwrap().modified().unwrap();
        fs::write(&config, TS_CONFIG_PATHS.1).unwrap();
        fs::File::options()
            .write(true)
            .open(&config)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        sync_changed_paths(dir.path(), &db, ["tsconfig.json"]).unwrap();
        assert!(imports_double(&db), "{:#?}", edge_projection(&db));
    }

    /// W5-06: a control file is compared by its whole text, however large
    /// within the configuration read limit: a `tsconfig.json` just under
    /// [`CONFIG_READ_LIMIT`] (past any source size limit) replaced with its
    /// size and modification time kept moves the alias for a full sync and for
    /// a watcher's sync of the path alike, as a fresh index of the new text has
    /// it.
    #[test]
    fn a_large_control_file_replaced_with_its_size_and_mtime_kept_is_compared() {
        let padding = usize::try_from(CONFIG_READ_LIMIT).unwrap() - 1024;
        let padded = |target: &str| {
            format!(
                "{{\"compilerOptions\":{{\"baseUrl\":\".\",\"paths\":{{\"@lib/*\":[\"{target}\"]}}}}}}{}\n",
                " ".repeat(padding)
            )
        };
        let (before, after) = (padded("src/xyz/*"), padded("src/lib/*"));
        assert_eq!(before.len(), after.len());
        let fresh = {
            let files = [("tsconfig.json", after.as_str()), TS_MATH, TS_MAIN];
            fresh_edges("control-inputs-large-fresh", &files)
        };
        for watcher in [false, true] {
            let dir = TestDir::new(&format!("control-inputs-large-{watcher}"));
            let db = default_db_path(dir.path()).unwrap();
            let initial = [("tsconfig.json", before.as_str()), TS_MATH, TS_MAIN];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            assert!(!imports_double(&db), "{:#?}", edge_projection(&db));
            let config = dir.path().join("tsconfig.json");
            let modified = fs::metadata(&config).unwrap().modified().unwrap();
            fs::write(&config, &after).unwrap();
            fs::File::options()
                .write(true)
                .open(&config)
                .unwrap()
                .set_modified(modified)
                .unwrap();
            if watcher {
                sync_changed_paths(dir.path(), &db, ["tsconfig.json"]).unwrap();
            } else {
                sync_project_once(dir.path()).unwrap();
            }
            assert!(imports_double(&db), "watcher {watcher}");
            assert_eq!(edge_projection(&db), fresh, "watcher {watcher}");
        }
    }

    /// `tsconfig.json` with `TS_CONFIG_PATHS`'s alias written in ways its
    /// readers read alike: an option they do not read added, comments and
    /// other whitespace, CRLF line ends, and JSONC with trailing commas and
    /// another unread option.
    const TS_CONFIG_PATHS_READ_ALIKE: [(&str, &str); 4] = [
        (
            "tsconfig.json",
            "{\"compilerOptions\":{\"baseUrl\":\".\",\"removeComments\":true,\"paths\":{\"@lib/*\":[\"src/lib/*\"]}}}\n",
        ),
        (
            "tsconfig.json",
            "// The app.\n{\n  \"compilerOptions\": {\n    /* The library. */\n    \"baseUrl\": \".\",\n    \"removeComments\": true,\n    \"paths\": { \"@lib/*\": [\"src/lib/*\"] }\n  }\n}\n",
        ),
        (
            "tsconfig.json",
            "{\r\n  \"compilerOptions\": {\r\n    \"baseUrl\": \".\",\r\n    \"removeComments\": true,\r\n    \"paths\": { \"@lib/*\": [\"src/lib/*\"] }\r\n  }\r\n}\r\n",
        ),
        (
            "tsconfig.json",
            "{\n  // Checked builds.\n  \"compilerOptions\": {\n    \"strict\": true,\n    \"baseUrl\": \".\",\n    \"paths\": { \"@lib/*\": [\"src/lib/*\",], },\n  },\n}\n",
        ),
    ];

    /// Whether the last sync re-resolved `file` whole.
    fn reresolved_whole(refreshes: &[DependentRefresh], file: &str) -> bool {
        refreshes
            .iter()
            .any(|refresh| refresh.file == file && refresh.whole)
    }

    /// An edit to `tsconfig.json` that moves nothing its alias readers read
    /// (an option they do not read, comments, whitespace, line ends,
    /// trailing commas) re-resolves no file and leaves the synthesis stage
    /// alone, in a watcher's sync of the path and in a full sync alike; the
    /// index holds what a fresh index of the new text holds.
    #[test]
    fn a_tsconfig_edit_its_alias_readers_read_alike_reresolves_nothing() {
        for watcher in [false, true] {
            let dir = TestDir::new(&format!("control-inputs-read-alike-{watcher}"));
            let db = default_db_path(dir.path()).unwrap();
            let initial = [TS_CONFIG_PATHS, TS_MATH, TS_MAIN, TS_SPARE];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            assert!(imports_double(&db), "{:#?}", edge_projection(&db));
            let expected = edge_projection(&db);
            for (at, config) in TS_CONFIG_PATHS_READ_ALIKE.into_iter().enumerate() {
                take_dependent_refreshes();
                write_files(dir.path(), &[config]);
                let outcome = if watcher {
                    sync_changed_paths(dir.path(), &db, [config.0]).unwrap()
                } else {
                    sync_project_once(dir.path()).unwrap()
                };
                let refreshes = take_dependent_refreshes();
                assert!(
                    refreshes.is_empty(),
                    "edit {at}, watcher {watcher}: no file re-resolves: {refreshes:?}"
                );
                assert!(
                    outcome.synthesis.is_none(),
                    "edit {at}, watcher {watcher}: the synthesis stage does not run: {:?}",
                    outcome.synthesis
                );
                assert_eq!(
                    edge_projection(&db),
                    expected,
                    "edit {at}, watcher {watcher}"
                );
                let fresh = fresh_edges(
                    &format!("control-inputs-read-alike-fresh-{watcher}-{at}"),
                    &[config, TS_MATH, TS_MAIN, TS_SPARE],
                );
                assert_eq!(expected, fresh, "edit {at}, watcher {watcher}");
            }
        }
    }

    /// A `tsconfig.json` chain whose readers read `@lib/*` as `src/lib/*`
    /// (`true`) or as a folder that does not exist (`false`), by the files
    /// that differ and the files both keep.
    struct AliasPair {
        name: &'static str,
        reaching: &'static [(&'static str, &'static str)],
        missing: &'static [(&'static str, &'static str)],
        kept: &'static [(&'static str, &'static str)],
    }

    const TS_CONFIG_PATHS_ELSEWHERE: (&str, &str) = (
        "tsconfig.json",
        "{\"compilerOptions\":{\"baseUrl\":\".\",\"paths\":{\"@lib/*\":[\"src/xyz/*\"]}}}\n",
    );
    const TS_CONFIG_LIB_BASE: (&str, &str) = (
        "configs/lib.json",
        "{\"compilerOptions\":{\"baseUrl\":\"..\",\"paths\":{\"@lib/*\":[\"src/lib/*\"]}}}\n",
    );
    const TS_CONFIG_XYZ_BASE: (&str, &str) = (
        "configs/xyz.json",
        "{\"compilerOptions\":{\"baseUrl\":\"..\",\"paths\":{\"@lib/*\":[\"src/xyz/*\"]}}}\n",
    );

    const ALIAS_PAIRS: [AliasPair; 6] = [
        AliasPair {
            name: "paths",
            reaching: &[TS_CONFIG_PATHS],
            missing: &[TS_CONFIG_PATHS_ELSEWHERE],
            kept: &[],
        },
        AliasPair {
            name: "base-url",
            reaching: &[(
                "tsconfig.json",
                "{\"compilerOptions\":{\"baseUrl\":\"src\",\"paths\":{\"@lib/*\":[\"lib/*\"]}}}\n",
            )],
            missing: &[(
                "tsconfig.json",
                "{\"compilerOptions\":{\"baseUrl\":\".\",\"paths\":{\"@lib/*\":[\"lib/*\"]}}}\n",
            )],
            kept: &[],
        },
        AliasPair {
            name: "extends-target",
            reaching: &[("tsconfig.json", "{\"extends\":\"./configs/lib.json\"}\n")],
            missing: &[("tsconfig.json", "{\"extends\":\"./configs/xyz.json\"}\n")],
            kept: &[TS_CONFIG_LIB_BASE, TS_CONFIG_XYZ_BASE],
        },
        AliasPair {
            name: "extends-chain",
            reaching: &[(
                "configs/base.json",
                "{\"compilerOptions\":{\"baseUrl\":\"..\",\"paths\":{\"@lib/*\":[\"src/lib/*\"]}}}\n",
            )],
            missing: &[(
                "configs/base.json",
                "{\"compilerOptions\":{\"baseUrl\":\"..\",\"paths\":{\"@lib/*\":[\"src/xyz/*\"]}}}\n",
            )],
            kept: &[(
                "tsconfig.json",
                "{\"extends\":\"./configs/base.json\",\"compilerOptions\":{\"strict\":true}}\n",
            )],
        },
        AliasPair {
            name: "parse",
            reaching: &[TS_CONFIG_PATHS],
            missing: &[(
                "tsconfig.json",
                "{\"compilerOptions\":{\"baseUrl\":\".\",\"paths\":{\"@lib/*\":[\"src/lib/*\"]}}\n",
            )],
            kept: &[],
        },
        AliasPair {
            name: "byte-order-mark",
            reaching: &[TS_CONFIG_PATHS],
            missing: &[(
                "tsconfig.json",
                "\u{feff}{\"compilerOptions\":{\"baseUrl\":\".\",\"paths\":{\"@lib/*\":[\"src/lib/*\"]}}}\n",
            )],
            kept: &[],
        },
    ];

    /// An edit to what the alias readers read of a `tsconfig.json` chain
    /// (`paths`, `baseUrl`, the `extends` target, another file of the chain,
    /// whether the file parses, a byte-order mark the parser refuses), each
    /// way, re-resolves the JavaScript-family files whole, in a watcher's
    /// sync of the paths and in a full sync alike, and the index holds what
    /// a fresh index of the new tree holds.
    #[test]
    fn a_tsconfig_edit_its_alias_readers_read_reresolves_and_converges() {
        for pair in &ALIAS_PAIRS {
            for reaches in [false, true] {
                let (from, to) = if reaches {
                    (pair.missing, pair.reaching)
                } else {
                    (pair.reaching, pair.missing)
                };
                let tree = |configs: &[(&'static str, &'static str)]| {
                    let mut files: Vec<(&str, &str)> = configs.to_vec();
                    files.extend_from_slice(pair.kept);
                    files.extend([TS_MATH, TS_MAIN]);
                    files
                };
                let fresh = fresh_edges(
                    &format!("control-inputs-alias-fresh-{}-{reaches}", pair.name),
                    &tree(to),
                );
                for watcher in [false, true] {
                    let label = format!("{} to {reaches}, watcher {watcher}", pair.name);
                    let dir = TestDir::new(&format!(
                        "control-inputs-alias-{}-{reaches}-{watcher}",
                        pair.name
                    ));
                    let db = default_db_path(dir.path()).unwrap();
                    let initial = tree(from);
                    write_files(dir.path(), &initial);
                    sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path))
                        .unwrap();
                    assert_eq!(imports_double(&db), !reaches, "{label}: before");
                    take_dependent_refreshes();
                    write_files(dir.path(), to);
                    if watcher {
                        sync_changed_paths(dir.path(), &db, to.iter().map(|(path, _)| *path))
                            .unwrap();
                    } else {
                        sync_project_once(dir.path()).unwrap();
                    }
                    let refreshes = take_dependent_refreshes();
                    assert!(
                        reresolved_whole(&refreshes, TS_MAIN.0),
                        "{label}: the importer re-resolves: {refreshes:?}"
                    );
                    assert_eq!(imports_double(&db), reaches, "{label}");
                    assert_eq!(edge_projection(&db), fresh, "{label}");
                }
            }
        }
    }

    /// A `tsconfig.json` its parser refuses, edited and still refused,
    /// re-resolves the JavaScript-family files whole: no field of it can be
    /// read, so any edit counts.
    #[test]
    fn an_unparseable_tsconfig_edit_reresolves_whole() {
        let broken = (
            "tsconfig.json",
            "{\"compilerOptions\":{\"baseUrl\":\".\",\"paths\":{\"@lib/*\":[\"src/lib/*\"]}}\n",
        );
        let edited = (
            "tsconfig.json",
            "{\"compilerOptions\":{\"strict\":true,\"baseUrl\":\".\",\"paths\":{\"@lib/*\":[\"src/lib/*\"]}}\n",
        );
        for watcher in [false, true] {
            let dir = TestDir::new(&format!("control-inputs-unparseable-{watcher}"));
            let db = default_db_path(dir.path()).unwrap();
            let initial = [broken, TS_MATH, TS_MAIN];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            assert!(!imports_double(&db), "{:#?}", edge_projection(&db));
            take_dependent_refreshes();
            write_files(dir.path(), &[edited]);
            let outcome = if watcher {
                sync_changed_paths(dir.path(), &db, [edited.0]).unwrap()
            } else {
                sync_project_once(dir.path()).unwrap()
            };
            let refreshes = take_dependent_refreshes();
            assert!(
                reresolved_whole(&refreshes, TS_MAIN.0),
                "watcher {watcher}: {refreshes:?}"
            );
            assert!(outcome.synthesis.is_some(), "watcher {watcher}");
            let fresh = fresh_edges(
                &format!("control-inputs-unparseable-fresh-{watcher}"),
                &[edited, TS_MATH, TS_MAIN],
            );
            assert_eq!(edge_projection(&db), fresh, "watcher {watcher}");
        }
    }

    /// The `js` control row of `db`, its inputs inside the project only.
    fn js_control_row(db: &Path) -> BTreeMap<String, Option<String>> {
        let row =
            metadata(db, &crate::control_inputs::ControlKind::Js.row_key()).expect("the JS row");
        let row: BTreeMap<String, Option<String>> = serde_json::from_str(&row).unwrap();
        row.into_iter()
            .filter(|(input, _)| {
                !Path::new(input.strip_prefix("dir:").unwrap_or(input)).is_absolute()
            })
            .collect()
    }

    /// The `js` control row a fresh index of `files` writes.
    fn fresh_js_control_row(
        name: &str,
        files: &[(&str, &str)],
    ) -> BTreeMap<String, Option<String>> {
        let dir = TestDir::new(name);
        write_files(dir.path(), files);
        let db = default_db_path(dir.path()).unwrap();
        sync_changed_paths(dir.path(), &db, files.iter().map(|(path, _)| *path)).unwrap();
        js_control_row(&db)
    }

    /// Rewrite the `js` control row of the index at `db` as an older engine
    /// wrote it: each file input that has a digest, by the sha256 of the
    /// file's whole text. A [`crate::control_inputs::TRIGGER`] and the
    /// workspace member map are no file's digest, and an older engine wrote
    /// them as this one does.
    fn write_whole_text_js_row(root: &Path, db: &Path) {
        let key = crate::control_inputs::ControlKind::Js.row_key();
        let store = Store::open(db).unwrap();
        let row = store
            .get_project_metadata(&key)
            .unwrap()
            .expect("the JS row");
        let mut row: BTreeMap<String, Option<String>> = serde_json::from_str(&row).unwrap();
        for (input, digest) in &mut row {
            if digest.is_none()
                || digest.as_deref() == Some(crate::control_inputs::TRIGGER)
                || input == crate::control_inputs::WORKSPACE_MEMBERS_KEY
                || input.starts_with("dir:")
                || Path::new(input).is_absolute()
            {
                continue;
            }
            let text = fs::read(root.join(input)).unwrap();
            *digest = Some(codegraph_core::node_id::hash_content(
                &String::from_utf8_lossy(&text),
            ));
        }
        store
            .set_project_metadata(&key, &serde_json::to_string(&row).unwrap())
            .unwrap();
    }

    /// An index whose `js` control row an older engine wrote, a digest of
    /// each file's whole text: while the text is what it read, the inputs
    /// count as unchanged, nothing re-resolves and the row is rewritten as a
    /// fresh index writes it; once the text moved, even by an option no
    /// reader reads, they count as changed.
    #[test]
    fn an_older_engines_whole_text_control_row_counts_until_the_text_moves() {
        let unread = TS_CONFIG_PATHS_READ_ALIKE[0];
        for watcher in [false, true] {
            let sync = |dir: &TestDir, db: &Path, paths: &[&str]| {
                if watcher {
                    sync_changed_paths(dir.path(), db, paths.iter().copied()).unwrap()
                } else {
                    sync_project_once(dir.path()).unwrap()
                }
            };
            // The text the older engine read.
            let dir = TestDir::new(&format!("control-inputs-older-row-{watcher}"));
            let db = default_db_path(dir.path()).unwrap();
            let initial = [TS_CONFIG_PATHS, TS_MATH, TS_MAIN, TS_SPARE];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            let expected = edge_projection(&db);
            write_whole_text_js_row(dir.path(), &db);
            take_dependent_refreshes();
            let outcome = sync(&dir, &db, &[TS_CONFIG_PATHS.0]);
            let refreshes = take_dependent_refreshes();
            assert!(refreshes.is_empty(), "watcher {watcher}: {refreshes:?}");
            assert!(outcome.synthesis.is_none(), "watcher {watcher}");
            assert_eq!(edge_projection(&db), expected, "watcher {watcher}");
            assert_eq!(
                js_control_row(&db),
                fresh_js_control_row(
                    &format!("control-inputs-older-row-fresh-{watcher}"),
                    &initial,
                ),
                "watcher {watcher}: the row as a fresh index writes it"
            );

            // The text moved since.
            let dir = TestDir::new(&format!("control-inputs-older-row-moved-{watcher}"));
            let db = default_db_path(dir.path()).unwrap();
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            write_whole_text_js_row(dir.path(), &db);
            take_dependent_refreshes();
            write_files(dir.path(), &[unread]);
            sync(&dir, &db, &[unread.0]);
            let refreshes = take_dependent_refreshes();
            assert!(
                reresolved_whole(&refreshes, TS_MAIN.0),
                "watcher {watcher}: {refreshes:?}"
            );
            let files = [unread, TS_MATH, TS_MAIN, TS_SPARE];
            assert_eq!(
                edge_projection(&db),
                fresh_edges(
                    &format!("control-inputs-older-row-moved-fresh-{watcher}"),
                    &files
                ),
                "watcher {watcher}"
            );
            assert_eq!(
                js_control_row(&db),
                fresh_js_control_row(
                    &format!("control-inputs-older-row-moved-row-{watcher}"),
                    &files,
                ),
                "watcher {watcher}: the row as a fresh index writes it"
            );
        }
    }

    const GO_SVC_MOD: (&str, &str) = ("svc/go.mod", "module example.com/svc\n\ngo 1.22\n");
    const GO_SVC_MOD_REQUIRING: (&str, &str) = (
        "svc/go.mod",
        "module example.com/svc\n\ngo 1.22\n\nrequire golang.org/x/text v0.14.0\n",
    );
    const GO_SVC_MOD_RENAMED: (&str, &str) =
        ("svc/go.mod", "module example.com/other\n\ngo 1.22\n");
    const GO_SVC_UTIL: (&str, &str) = (
        "svc/util/u.go",
        "package util\n\nfunc Foo() int { return 1 }\n",
    );
    const GO_SVC_MAIN: (&str, &str) = (
        "svc/main.go",
        "package main\n\nimport \"example.com/svc/util\"\n\nfunc run() int { return util.Foo() }\n",
    );

    /// Whether `svc/main.go`'s `run` calls `svc/util/u.go`'s `Foo`.
    fn svc_calls_foo(db: &Path) -> bool {
        edge_projection(db).iter().any(|edge| {
            edge.starts_with("svc/main.go:") && edge.contains(" -[calls]-> svc/util/u.go:")
        })
    }

    /// A nested `go.mod` edit that keeps its `module` path, the one line of
    /// it a reader reads, re-resolves no Go file and leaves the synthesis
    /// stage alone, in a watcher's sync of the path and a full sync alike.
    #[test]
    fn a_nested_go_mod_edit_that_keeps_its_module_path_reresolves_nothing() {
        for watcher in [false, true] {
            let dir = TestDir::new(&format!("control-inputs-go-requirement-{watcher}"));
            let db = default_db_path(dir.path()).unwrap();
            let initial = [GO_SVC_MOD, GO_SVC_UTIL, GO_SVC_MAIN];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            assert!(svc_calls_foo(&db), "{:#?}", edge_projection(&db));
            let expected = edge_projection(&db);
            take_dependent_refreshes();
            write_files(dir.path(), &[GO_SVC_MOD_REQUIRING]);
            let outcome = if watcher {
                sync_changed_paths(dir.path(), &db, [GO_SVC_MOD_REQUIRING.0]).unwrap()
            } else {
                sync_project_once(dir.path()).unwrap()
            };
            let refreshes = take_dependent_refreshes();
            assert!(refreshes.is_empty(), "watcher {watcher}: {refreshes:?}");
            assert!(
                outcome.synthesis.is_none(),
                "watcher {watcher}: {:?}",
                outcome.synthesis
            );
            assert_eq!(edge_projection(&db), expected, "watcher {watcher}");
            assert_eq!(
                expected,
                fresh_edges(
                    &format!("control-inputs-go-requirement-fresh-{watcher}"),
                    &[GO_SVC_MOD_REQUIRING, GO_SVC_UTIL, GO_SVC_MAIN],
                ),
                "watcher {watcher}"
            );
        }
    }

    /// A nested `go.mod` whose `module` path moves, each way, re-resolves
    /// the Go files whole, and a root `go.mod` edit does whatever line it
    /// moves, since framework detection reads the root's whole text; each
    /// index holds what a fresh index of the new tree holds.
    #[test]
    fn a_go_mod_edit_a_reader_reads_reresolves_and_converges() {
        const ROOT_REQUIRING: (&str, &str) = (
            "go.mod",
            "module example.com/app\n\ngo 1.22\n\nrequire golang.org/x/text v0.14.0\n",
        );
        let cases = [
            ("renamed", GO_SVC_MOD, GO_SVC_MOD_RENAMED),
            ("renamed-back", GO_SVC_MOD_RENAMED, GO_SVC_MOD),
            ("root-requirement", GO_MOD, ROOT_REQUIRING),
        ];
        for (name, from, to) in cases {
            let tree = |module: (&'static str, &'static str)| [module, GO_SVC_UTIL, GO_SVC_MAIN];
            let fresh = fresh_edges(&format!("control-inputs-go-fresh-{name}"), &tree(to));
            for watcher in [false, true] {
                let dir = TestDir::new(&format!("control-inputs-go-{name}-{watcher}"));
                let db = default_db_path(dir.path()).unwrap();
                let initial = tree(from);
                write_files(dir.path(), &initial);
                sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
                take_dependent_refreshes();
                write_files(dir.path(), &[to]);
                if watcher {
                    sync_changed_paths(dir.path(), &db, [to.0]).unwrap();
                } else {
                    sync_project_once(dir.path()).unwrap();
                }
                let refreshes = take_dependent_refreshes();
                assert!(
                    reresolved_whole(&refreshes, GO_SVC_MAIN.0),
                    "{name}, watcher {watcher}: {refreshes:?}"
                );
                assert_eq!(edge_projection(&db), fresh, "{name}, watcher {watcher}");
            }
        }
        // The two module paths give the importer different calls.
        assert!(svc_calls_foo_in(
            "control-inputs-go-live-svc",
            &[GO_SVC_MOD, GO_SVC_UTIL, GO_SVC_MAIN]
        ));
        assert!(!svc_calls_foo_in(
            "control-inputs-go-live-other",
            &[GO_SVC_MOD_RENAMED, GO_SVC_UTIL, GO_SVC_MAIN]
        ));
    }

    /// Whether a fresh index of `files` has `svc_calls_foo`.
    fn svc_calls_foo_in(name: &str, files: &[(&str, &str)]) -> bool {
        let dir = TestDir::new(name);
        write_files(dir.path(), files);
        let db = default_db_path(dir.path()).unwrap();
        sync_changed_paths(dir.path(), &db, files.iter().map(|(path, _)| *path)).unwrap();
        svc_calls_foo(&db)
    }

    /// W5-06: a directory coming into a workspace glob's listing moves the
    /// listing, and so does the listed folder coming whole, though no event
    /// names a control file in either (each is moved in whole): the members'
    /// manifests are read, and the imports of their packages resolve as a
    /// fresh index resolves them.
    #[test]
    fn a_member_directory_coming_into_a_workspace_glob_is_compared() {
        let dir = TestDir::new("control-inputs-member-dir");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            (
                "package.json",
                "{\"name\":\"root\",\"workspaces\":[\"packages/*\",\"apps/*\"]}\n",
            ),
            ("packages/core/package.json", "{\"name\":\"@acme/core\"}\n"),
            ("src/button.ts", "export class Button {}\n"),
            (
                "src/app.ts",
                "import { Button } from '@acme/ui';\n\nexport const b = new Button();\n",
            ),
            (
                "src/web.ts",
                "import { Button } from '@acme/web';\n\nexport const w = new Button();\n",
            ),
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let imports_button = |db: &Path, from: &str| {
            let edge = format!("{from} -[imports]-> src/button.ts:Button");
            edge_projection(db).iter().any(|e| e.contains(&edge))
        };
        assert!(
            !imports_button(&db, "src/app.ts"),
            "{:#?}",
            edge_projection(&db)
        );
        assert!(
            !imports_button(&db, "src/web.ts"),
            "{:#?}",
            edge_projection(&db)
        );
        let staging = TestDir::new("control-inputs-member-dir-staging");
        let mut fresh = initial.to_vec();

        let member = ("packages/ui/package.json", "{\"name\":\"@acme/ui\"}\n");
        write_files(staging.path(), &[("ui/package.json", member.1)]);
        fs::rename(staging.path().join("ui"), dir.path().join("packages/ui")).unwrap();
        sync_changed_paths(dir.path(), &db, ["packages/ui"]).unwrap();
        fresh.push(member);
        assert_eq!(
            edge_projection(&db),
            fresh_edges("control-inputs-member-dir-fresh", &fresh)
        );
        assert!(
            imports_button(&db, "src/app.ts"),
            "{:#?}",
            edge_projection(&db)
        );

        let listed = ("apps/web/package.json", "{\"name\":\"@acme/web\"}\n");
        write_files(staging.path(), &[listed]);
        fs::rename(staging.path().join("apps"), dir.path().join("apps")).unwrap();
        sync_changed_paths(dir.path(), &db, ["apps"]).unwrap();
        fresh.push(listed);
        assert_eq!(
            edge_projection(&db),
            fresh_edges("control-inputs-listed-dir-fresh", &fresh)
        );
        assert!(
            imports_button(&db, "src/web.ts"),
            "{:#?}",
            edge_projection(&db)
        );
    }

    /// W5-06: a control file's change re-resolves its kind only when a reader
    /// reads it. A manifest's `version` bump does (fail closed: its digest
    /// moved), so the import edge an older sync lost comes back; a manifest
    /// in a folder no reader reads is no input, so nothing re-resolves and
    /// the row stays.
    #[test]
    fn a_control_file_reresolves_its_kind_only_when_a_reader_reads_it() {
        let dir = TestDir::new("control-inputs-unread");
        let db = default_db_path(dir.path()).unwrap();
        let manifest = ("package.json", "{\"name\":\"web\",\"version\":\"1.0.0\"}\n");
        let initial = [manifest, TS_CONFIG_PATHS, TS_MATH, TS_MAIN];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let expected = edge_projection(&db);
        assert!(imports_double(&db), "{expected:#?}");
        let lose_the_import = || {
            let dropped = Store::open(&db)
                .unwrap()
                .connection()
                .execute(DROP_DOUBLE_IMPORT, [])
                .unwrap();
            assert_eq!(dropped, 1, "the import edge an older sync lost");
        };

        lose_the_import();
        write_files(
            dir.path(),
            &[("package.json", "{\"name\":\"web\",\"version\":\"1.0.1\"}\n")],
        );
        sync_changed_paths(dir.path(), &db, ["package.json"]).unwrap();
        assert_eq!(edge_projection(&db), expected, "every JS file re-resolves");

        lose_the_import();
        let row_key = crate::control_inputs::ControlKind::Js.row_key();
        let row = metadata(&db, &row_key);
        write_files(
            dir.path(),
            &[("docs/package.json", "{\"name\":\"docs\"}\n")],
        );
        let outcome = sync_changed_paths(dir.path(), &db, ["docs/package.json"]).unwrap();
        assert!(
            !imports_double(&db),
            "nothing re-resolves: {:#?}",
            edge_projection(&db)
        );
        assert_eq!(metadata(&db, &row_key), row, "the manifest is no input");
        let recorded = outcome.control_paths.expect("the recorded inputs");
        assert!(recorded.may_move("package.json", false));
        assert!(!recorded.may_move("docs/package.json", false));
    }

    fn case_folded_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::case_folded::VERSION_KEY)
            .unwrap()
    }

    const PAS_VIEW: (&str, &str) = (
        "View.pas",
        "unit View;\ninterface\nfunction Render: Integer;\nimplementation\nfunction Render: Integer;\nbegin\n  Result := formatprice(10);\nend;\nend.\n",
    );
    const PAS_PRICES: (&str, &str) = (
        "Prices.pas",
        "unit Prices;\ninterface\nimplementation\nfunction FormatPrice(Amount: Integer): Integer;\nbegin\n  Result := Amount;\nend;\nend.\n",
    );
    const PAS_SPARE: (&str, &str) = (
        "Spare.pas",
        "unit Spare;\ninterface\nimplementation\nend.\n",
    );
    const PAS_SPARE_EDITED: (&str, &str) = (
        "Spare.pas",
        "unit Spare;\ninterface\nimplementation\nprocedure Idle;\nbegin\nend;\nend.\n",
    );

    /// W4-PHP-03: a sync failing after its mutations leaves the case-folded
    /// marker away, so the next sync, with nothing changed or with an
    /// unrelated change, re-resolves every PHP, Pascal and CFML file: the
    /// Pascal `formatprice(10)` reaches the `FormatPrice` the failed sync
    /// indexed, as a fresh index has it.
    #[test]
    fn a_case_folded_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let to_price = |db: &Path| {
            edge_projection(db)
                .iter()
                .any(|edge| edge.contains("-[calls]-> Prices.pas:FormatPrice"))
        };
        for unrelated in [false, true] {
            let dir = TestDir::new(if unrelated {
                "case-folded-fail-unrelated"
            } else {
                "case-folded-fail"
            });
            let db = default_db_path(dir.path()).unwrap();
            let initial = [PAS_VIEW, PAS_SPARE];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            assert_eq!(
                case_folded_marker(&db),
                Some(crate::case_folded::VERSION.to_string())
            );
            assert!(!to_price(&db), "{:#?}", edge_projection(&db));

            write_files(dir.path(), &[PAS_PRICES]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, [PAS_PRICES.0]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                case_folded_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );

            let spare = if unrelated {
                write_files(dir.path(), &[PAS_SPARE_EDITED]);
                sync_changed_paths(dir.path(), &db, [PAS_SPARE.0]).unwrap();
                PAS_SPARE_EDITED
            } else {
                sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
                PAS_SPARE
            };
            assert_eq!(
                case_folded_marker(&db),
                Some(crate::case_folded::VERSION.to_string())
            );
            let fresh = [PAS_VIEW, PAS_PRICES, spare];
            let name = if unrelated {
                "case-folded-fresh-unrelated"
            } else {
                "case-folded-fresh"
            };
            assert_eq!(edge_projection(&db), fresh_edges(name, &fresh));
            assert!(to_price(&db), "{:#?}", edge_projection(&db));
        }
    }

    /// W4-PHP-03: an index whose case-folded marker alone is gone has every
    /// PHP, Pascal and CFML file re-resolved by its next sync, even one with
    /// nothing changed: the case-folded call an older sync lost comes back.
    #[test]
    fn an_index_without_only_the_case_folded_marker_re_resolves_with_nothing_changed() {
        let version = Some(crate::case_folded::VERSION.to_string());
        let dir = TestDir::new("case-folded-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [PAS_VIEW, PAS_PRICES, PAS_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(case_folded_marker(&db), version);
        let expected = edge_projection(&db);
        assert!(
            expected
                .iter()
                .any(|edge| edge.contains("-[calls]-> Prices.pas:FormatPrice")),
            "{expected:#?}"
        );
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE name = 'FormatPrice')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge an older sync lost");
            store
                .delete_project_metadata(crate::case_folded::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        assert_eq!(
            php_marker(&db),
            Some(crate::php_heads::VERSION.to_string()),
            "the other markers stay"
        );
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(case_folded_marker(&db), version);
        assert_eq!(edge_projection(&db), expected);
    }

    fn lua_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::lua_modules::VERSION_KEY)
            .unwrap()
    }

    fn lua_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(codegraph_resolve::lua_scope::MODULE_ROW_KEY_PREFIX)
            .unwrap()
    }

    const LUA_PHASES: (&str, &str) = (
        "kong/pdk/phases.lua",
        "local function check_phase(accepted)\n  return accepted\nend\n\nreturn {\n}\n",
    );
    const LUA_PHASES_EXPORTING: (&str, &str) = (
        "kong/pdk/phases.lua",
        "local function check_phase(accepted)\n  return accepted\nend\n\nreturn {\n  check = check_phase,\n}\n",
    );
    const LUA_HANDLER: (&str, &str) = (
        "kong/handler.lua",
        "local phases = require \"kong.pdk.phases\"\nlocal cp = phases.check\n\nlocal function run()\n  cp(\"access\")\nend\n\nreturn { run = run }\n",
    );
    const LUA_SPARE: (&str, &str) = ("kong/spare.lua", "return {}\n");
    const LUA_SPARE_EDITED: (&str, &str) = ("kong/spare.lua", "local idle = 1\nreturn {}\n");

    /// W4-LUA-01: a sync failing after its mutations leaves the Lua marker
    /// away, so the next sync, with nothing changed or with an unrelated
    /// change, re-resolves every Lua file: the call through `local cp =
    /// phases.check` reaches what the failed sync's module started handing
    /// out, as a fresh index has it.
    #[test]
    fn a_lua_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let to_check = |db: &Path| {
            edge_projection(db)
                .iter()
                .any(|edge| edge.contains("-[calls]-> kong/pdk/phases.lua:check_phase"))
        };
        for unrelated in [false, true] {
            let dir = TestDir::new(if unrelated {
                "lua-modules-fail-unrelated"
            } else {
                "lua-modules-fail"
            });
            let db = default_db_path(dir.path()).unwrap();
            let initial = [LUA_PHASES, LUA_HANDLER, LUA_SPARE];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            assert_eq!(
                lua_marker(&db),
                Some(crate::lua_modules::VERSION.to_string())
            );
            assert!(!to_check(&db), "{:#?}", edge_projection(&db));

            write_files(dir.path(), &[LUA_PHASES_EXPORTING]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, [LUA_PHASES.0]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                lua_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );

            let spare = if unrelated {
                write_files(dir.path(), &[LUA_SPARE_EDITED]);
                sync_changed_paths(dir.path(), &db, [LUA_SPARE.0]).unwrap();
                LUA_SPARE_EDITED
            } else {
                sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
                LUA_SPARE
            };
            assert_eq!(
                lua_marker(&db),
                Some(crate::lua_modules::VERSION.to_string())
            );
            let fresh = [LUA_PHASES_EXPORTING, LUA_HANDLER, spare];
            let name = if unrelated {
                "lua-modules-fresh-unrelated"
            } else {
                "lua-modules-fresh"
            };
            assert_eq!(edge_projection(&db), fresh_edges(name, &fresh));
            assert!(to_check(&db), "{:#?}", edge_projection(&db));
        }
    }

    /// W4-LUA-01: an index whose Lua marker and rows alone are gone has every
    /// Lua file re-resolved and every row rebuilt by its next sync, even one
    /// with nothing changed: the alias call an older sync lost comes back.
    #[test]
    fn an_index_without_only_the_lua_marker_rebuilds_its_rows_with_nothing_changed() {
        let version = Some(crate::lua_modules::VERSION.to_string());
        let dir = TestDir::new("lua-modules-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [LUA_PHASES_EXPORTING, LUA_HANDLER, LUA_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(lua_marker(&db), version);
        let rows = lua_rows(&db);
        assert_eq!(rows.len(), 3, "{rows:#?}");
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE name = 'check_phase')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge an older sync lost");
            store
                .delete_project_metadata_with_prefix(
                    codegraph_resolve::lua_scope::MODULE_ROW_KEY_PREFIX,
                )
                .unwrap();
            store
                .delete_project_metadata(crate::lua_modules::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        assert_eq!(
            php_marker(&db),
            Some(crate::php_heads::VERSION.to_string()),
            "the other markers stay"
        );
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(lua_marker(&db), version);
        assert_eq!(lua_rows(&db), rows);
        assert_eq!(edge_projection(&db), expected);
    }

    /// W4-LUA-01: an index whose Lua marker is current but one of whose rows
    /// cannot be read has every Lua file re-resolved and every row rebuilt by
    /// its next sync, even one with nothing changed.
    #[test]
    fn an_index_with_an_unreadable_lua_row_rebuilds_its_rows_with_nothing_changed() {
        let version = Some(crate::lua_modules::VERSION.to_string());
        let dir = TestDir::new("lua-modules-unreadable-row");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [LUA_PHASES_EXPORTING, LUA_HANDLER, LUA_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(lua_marker(&db), version);
        let rows = lua_rows(&db);
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE name = 'check_phase')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge an older sync lost");
            store
                .set_project_metadata(
                    &codegraph_resolve::lua_scope::module_row_key(LUA_HANDLER.0),
                    "{not a row",
                )
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(lua_marker(&db), version);
        assert_eq!(lua_rows(&db), rows);
        assert_eq!(edge_projection(&db), expected);
    }

    /// W4-LUA-01: a rebuild for an unreadable row starts with the Lua marker
    /// still current and withdraws it before it changes anything, so one
    /// stopping once the old rows are purged and only one is written back
    /// leaves the next sync, with nothing changed, to rebuild them all and
    /// re-resolve every Lua file.
    #[test]
    fn a_lua_row_rebuild_stopping_partway_leaves_the_next_sync_to_finish_it() {
        let version = Some(crate::lua_modules::VERSION.to_string());
        let dir = TestDir::new("lua-modules-rebuild-partway");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [LUA_PHASES_EXPORTING, LUA_HANDLER, LUA_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let rows = lua_rows(&db);
        assert_eq!(rows.len(), 3, "{rows:#?}");
        let expected = edge_projection(&db);
        Store::open(&db)
            .unwrap()
            .set_project_metadata(
                &codegraph_resolve::lua_scope::module_row_key(LUA_HANDLER.0),
                "{not a row",
            )
            .unwrap();
        FAIL_AFTER_LUA_ROW_PURGE.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, Vec::<&str>::new());
        FAIL_AFTER_LUA_ROW_PURGE.with(|fail| fail.set(false));
        assert!(
            failed.is_err(),
            "the injected failure must stop the rebuild"
        );
        assert_eq!(
            lua_marker(&db),
            None,
            "the rebuild withdrew the marker first"
        );
        assert_eq!(lua_rows(&db).len(), 1, "{:#?}", lua_rows(&db));
        let dropped = Store::open(&db)
            .unwrap()
            .connection()
            .execute(
                "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                 WHERE name = 'check_phase')",
                [],
            )
            .unwrap();
        assert_eq!(dropped, 1, "the call edge a later loss takes");
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(lua_marker(&db), version);
        assert_eq!(lua_rows(&db), rows);
        assert_eq!(edge_projection(&db), expected);
    }

    fn lua_loaders_record(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::lua_modules::LOADERS_KEY)
            .unwrap()
    }

    const LUA_LOADED: (&str, &str) = (
        "Script/Foo.lua",
        "local M = {}\nfunction M.run()\n  return 1\nend\nreturn M\n",
    );
    const LUA_LOADER_CALLER: (&str, &str) = ("main.lua", "Require(\"Script.Foo\")\nreturn {}\n");
    const LUA_LOADER_CONFIG: (&str, &str) = (
        ".codegraph/config.toml",
        "[app]\nname = \"lua-loaders\"\n\n[lua]\nloader_functions = [\"Require\"]\n",
    );

    /// W9-02: a sync for new Lua loader settings withdraws the record before
    /// it changes anything, so one failing once every Lua file is extracted
    /// again leaves the record away, and the next sync, with nothing
    /// changed, extracts them again and converges with a fresh index.
    #[test]
    fn a_failed_loader_change_sync_leaves_the_record_withdrawn() {
        let dir = TestDir::new("lua-loaders-fail");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [LUA_LOADED, LUA_LOADER_CALLER];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let unconfigured = codegraph_extract::LuaLoaders::default().canonical_json();
        assert_eq!(lua_loaders_record(&db), Some(unconfigured));
        let imports_foo = |db: &Path| {
            edge_projection(db)
                .iter()
                .any(|edge| edge.starts_with("main.lua:main.lua -[imports]-> Script/Foo.lua:"))
        };
        assert!(!imports_foo(&db), "{:#?}", edge_projection(&db));

        write_files(dir.path(), &[LUA_LOADER_CONFIG]);
        FAIL_AFTER_LUA_LOADER_REEXTRACT.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, Vec::<&str>::new());
        FAIL_AFTER_LUA_LOADER_REEXTRACT.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert_eq!(
            lua_loaders_record(&db),
            None,
            "the sync withdrew the record before its first change"
        );

        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        let configured = ProjectScope::load(dir.path(), &index_paths(dir.path()).unwrap())
            .unwrap()
            .options
            .lua_loaders
            .canonical_json();
        assert_eq!(lua_loaders_record(&db), Some(configured));
        assert!(imports_foo(&db), "{:#?}", edge_projection(&db));
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "lua-loaders-fail-fresh",
                &[LUA_LOADER_CONFIG, LUA_LOADED, LUA_LOADER_CALLER]
            )
        );
    }

    /// W9-02: a project naming no Lua loader records that too, so its next
    /// sync extracts only what changed, never every Lua file.
    #[test]
    fn a_lua_project_without_settings_does_not_reextract_on_sync() {
        let dir = TestDir::new("lua-loaders-none");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [LUA_PHASES_EXPORTING, LUA_HANDLER, LUA_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(
            lua_loaders_record(&db),
            Some(codegraph_extract::LuaLoaders::default().canonical_json())
        );
        write_files(dir.path(), &[LUA_SPARE_EDITED]);
        let outcome = sync_changed_paths(dir.path(), &db, [LUA_SPARE.0]).unwrap();
        assert_eq!(outcome.changed_paths, vec![LUA_SPARE.0.to_string()]);
        let outcome = sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert!(
            outcome.changed_paths.is_empty(),
            "{:?}",
            outcome.changed_paths
        );
    }

    const LUA_LIB_UTIL: (&str, &str) = (
        "lib/util.lua",
        "local M = {}\nfunction M.clamp(v)\n  return v\nend\nreturn M\n",
    );
    const LUA_SCRIPT_UTIL: (&str, &str) = (
        "Script/util.lua",
        "local M = {}\nfunction M.clamp(v)\n  return v + 1\nend\nreturn M\n",
    );
    const LUA_ALIAS_READER: (&str, &str) = (
        "main.lua",
        "local clamp = require(\"util\").clamp\n\nlocal function run()\n  return clamp(1)\nend\n\nreturn run\n",
    );
    const LUA_PLAIN_REQUIRE: (&str, &str) = ("plain.lua", "require(\"util\")\nreturn {}\n");
    const LUA_LIB_ROOT: (&str, &str) = (
        ".codegraph/config.toml",
        "[app]\nname = \"lua-roots\"\n\n[lua]\nmodule_roots = [\"lib\"]\n",
    );

    /// W9-02: a change of the Lua module roots alone extracts nothing
    /// again: each Lua import goes back by its site, and each Lua file whose
    /// aliases `require` a module goes back whole, so the call through the
    /// alias follows the import to the root's module, as a fresh index has
    /// it.
    #[test]
    fn a_root_change_reresolves_imports_by_site_and_alias_readers_whole() {
        let dir = TestDir::new("lua-roots-change");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            LUA_LIB_UTIL,
            LUA_SCRIPT_UTIL,
            LUA_ALIAS_READER,
            LUA_PLAIN_REQUIRE,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let reaches = |db: &Path, file: &str| {
            edge_projection(db)
                .iter()
                .any(|edge| edge.starts_with("main.lua:run -[calls]-> ") && edge.contains(file))
        };
        assert!(
            reaches(&db, "Script/util.lua:"),
            "{:#?}",
            edge_projection(&db)
        );
        take_dependent_refreshes();

        write_files(dir.path(), &[LUA_LIB_ROOT]);
        let outcome = sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert!(
            outcome.changed_paths.is_empty(),
            "{:?}",
            outcome.changed_paths
        );
        let refreshed: Vec<(String, bool)> = take_dependent_refreshes()
            .into_iter()
            .map(|refresh| (refresh.file, refresh.whole))
            .collect();
        assert_eq!(
            refreshed,
            vec![
                ("main.lua".to_string(), true),
                ("plain.lua".to_string(), false),
            ]
        );
        assert!(reaches(&db, "lib/util.lua:"), "{:#?}", edge_projection(&db));
        let mut fresh = vec![LUA_LIB_ROOT];
        fresh.extend(initial);
        assert_eq!(
            edge_projection(&db),
            fresh_edges("lua-roots-change-fresh", &fresh)
        );
    }

    /// W9-02: the orphan sweep resolves under the project's Lua module
    /// roots, as the full index it heals does.
    #[test]
    fn the_orphan_sweep_reads_the_lua_roots() {
        let dir = TestDir::new("lua-roots-sweep");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            LUA_LIB_ROOT,
            LUA_LIB_UTIL,
            LUA_SCRIPT_UTIL,
            LUA_PLAIN_REQUIRE,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let expected = edge_projection(&db);
        assert!(
            expected
                .iter()
                .any(|edge| edge.starts_with("plain.lua:plain.lua -[imports]-> lib/util.lua:")),
            "{expected:#?}"
        );
        {
            // An interrupted resolution: the import parked again, its edge
            // gone.
            let store = Store::open(&db).unwrap();
            let conn = store.connection();
            let moved = conn
                .execute(
                    "INSERT INTO unresolved_refs (from_node_id, reference_name, reference_kind, \
                     line, col, candidates, file_path, language, reference_subkind) \
                     SELECT from_node_id, reference_name, reference_kind, line, col, candidates, \
                     file_path, language, reference_subkind FROM resolved_refs \
                     WHERE file_path = 'plain.lua' AND reference_kind = 'imports'",
                    [],
                )
                .unwrap();
            assert_eq!(moved, 1);
            conn.execute(
                "DELETE FROM resolved_refs WHERE file_path = 'plain.lua' AND reference_kind = 'imports'",
                [],
            )
            .unwrap();
            let dropped = conn
                .execute(
                    "DELETE FROM edges WHERE kind = 'imports' AND source = 'file:plain.lua'",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1);
            store.set_resolution_incomplete().unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert!(
            !Store::open(&db)
                .unwrap()
                .is_resolution_incomplete()
                .unwrap()
        );
        assert_eq!(edge_projection(&db), expected);
        assert_eq!(
            edge_projection(&db),
            fresh_edges("lua-roots-sweep-fresh", &initial)
        );
    }

    fn r_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::r_bindings::VERSION_KEY)
            .unwrap()
    }

    const R_DATA: (&str, &str) = ("R/data.R", "c <- list(f = 1)\n");
    const R_DATA_FUNCTION: (&str, &str) = ("R/data.R", "c <- list(f = function(x) x)\n");
    const R_USE: (&str, &str) = ("R/use.R", "use <- function() {\n  c(1, 2)\n}\n");
    const R_SPARE: (&str, &str) = ("R/spare.R", "spare <- function() 1\n");
    const R_SPARE_EDITED: (&str, &str) = ("R/spare.R", "spare <- function() 2\n");

    /// W4-R-01: a sync failing after it wrote `c <- list(f = function(x)
    /// x)`, before resolving, leaves the next sync, with nothing changed or
    /// with an unrelated change, to bring the call in another file to `c`, as
    /// a fresh index has it: no node of `c` changed, and its line is what
    /// the data-binding rule reads (upstream #2239).
    #[test]
    fn an_r_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let to_c = |db: &Path| {
            edge_projection(db)
                .iter()
                .any(|edge| edge.contains("-[calls]-> R/data.R:c"))
        };
        for unrelated in [false, true] {
            let dir = TestDir::new(if unrelated {
                "r-bindings-fail-unrelated"
            } else {
                "r-bindings-fail"
            });
            let db = default_db_path(dir.path()).unwrap();
            let initial = [R_DATA, R_USE, R_SPARE];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            assert_eq!(r_marker(&db), Some(crate::r_bindings::VERSION.to_string()));
            assert!(!to_c(&db), "{:#?}", edge_projection(&db));

            write_files(dir.path(), &[R_DATA_FUNCTION]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, [R_DATA.0]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(r_marker(&db), None, "a failed sync leaves the marker away");

            let spare = if unrelated {
                write_files(dir.path(), &[R_SPARE_EDITED]);
                sync_changed_paths(dir.path(), &db, [R_SPARE.0]).unwrap();
                R_SPARE_EDITED
            } else {
                sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
                R_SPARE
            };
            let fresh = [R_DATA_FUNCTION, R_USE, spare];
            let name = if unrelated {
                "r-bindings-fresh-unrelated"
            } else {
                "r-bindings-fresh"
            };
            assert_eq!(edge_projection(&db), fresh_edges(name, &fresh));
            assert!(to_c(&db), "{:#?}", edge_projection(&db));
            assert_eq!(r_marker(&db), Some(crate::r_bindings::VERSION.to_string()));
        }
    }

    /// W4-R-01: an index whose R marker alone is gone has every R file
    /// re-resolved by its next sync, even one with nothing changed: the call
    /// an older sync lost comes back.
    #[test]
    fn an_index_without_only_the_r_marker_re_resolves_with_nothing_changed() {
        let version = Some(crate::r_bindings::VERSION.to_string());
        let dir = TestDir::new("r-bindings-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [R_DATA_FUNCTION, R_USE, R_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(r_marker(&db), version);
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE name = 'c')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge an older sync lost");
            store
                .delete_project_metadata(crate::r_bindings::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        assert_eq!(
            lua_marker(&db),
            Some(crate::lua_modules::VERSION.to_string()),
            "the other markers stay"
        );
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(r_marker(&db), version);
        assert_eq!(edge_projection(&db), expected);
    }

    fn play_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::play_routes::VERSION_KEY)
            .unwrap()
    }

    const PLAY_ROUTES: (&str, &str) = ("conf/routes", "GET / controllers.HomeController.index\n");
    const PLAY_FAR: (&str, &str) = (
        "app/controllers/HomeController.scala",
        "package controllers\n\nclass HomeController {\n  def index(): Int = 1\n}\n",
    );
    const PLAY_NEAR: (&str, &str) = (
        "conf/HomeController.scala",
        "package conf\n\nclass HomeController {\n  def index(): Int = 2\n}\n",
    );

    /// W7-19c: a sync failing after it indexed a nearer `HomeController`,
    /// before resolving, leaves the next sync, with nothing changed, to move
    /// the routes file's action to it, as a fresh index has it: the routes
    /// file is a YAML file no other lane's bootstrap re-resolves, and the
    /// Play marker the failure left away brings it back.
    #[test]
    fn a_play_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let to = |db: &Path, file: &str| {
            edge_projection(db).iter().any(|edge| {
                edge.starts_with("conf/routes:")
                    && edge.contains(&format!("-[references]-> {file}:"))
            })
        };
        let dir = TestDir::new("play-routes-fail");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [PLAY_ROUTES, PLAY_FAR];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(
            play_marker(&db),
            Some(crate::play_routes::VERSION.to_string())
        );
        assert!(to(&db, PLAY_FAR.0), "{:#?}", edge_projection(&db));

        write_files(dir.path(), &[PLAY_NEAR]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, [PLAY_NEAR.0]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert_eq!(
            play_marker(&db),
            None,
            "a failed sync leaves the marker away"
        );
        // The lane refreshed the routes file's site before the failure: its
        // reference waits unresolved.
        assert!(!to(&db, PLAY_NEAR.0), "{:#?}", edge_projection(&db));

        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        let fresh = [PLAY_ROUTES, PLAY_FAR, PLAY_NEAR];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("play-routes-fresh", &fresh)
        );
        assert!(to(&db, PLAY_NEAR.0), "{:#?}", edge_projection(&db));
        assert_eq!(
            play_marker(&db),
            Some(crate::play_routes::VERSION.to_string())
        );
    }

    const SPRING_APP: (&str, &str) = (
        "src/main/java/demo/App.java",
        "package demo;\n\n@RestController\nclass App {\n  @Value(\"${app.name}\")\n  private String name;\n}\n",
    );
    const SPRING_CONFIG: (&str, &str) =
        ("src/main/resources/application.yml", "app:\n  other: x\n");
    const SPRING_CONFIG_NAMED: (&str, &str) = (
        "src/main/resources/application.yml",
        "app:\n  other: x\n  name: demo\n",
    );

    /// W7-19c: a sync failing after it wrote a config key, before resolving,
    /// leaves the next sync, with nothing changed, to bind the `@Value` to
    /// it, as a fresh index has it: the bindings are Java references, which
    /// the Java bootstrap the failure left behind re-resolves; the Play
    /// marker goes and comes back with the others.
    #[test]
    fn a_spring_config_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let bound = |db: &Path| {
            edge_projection(db).iter().any(|edge| {
                edge.starts_with("src/main/java/demo/App.java:")
                    && edge.contains("-[references]-> src/main/resources/application.yml:app.name ")
            })
        };
        let dir = TestDir::new("spring-config-fail");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [SPRING_APP, SPRING_CONFIG];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(
            play_marker(&db),
            Some(crate::play_routes::VERSION.to_string())
        );
        assert!(!bound(&db), "{:#?}", edge_projection(&db));

        write_files(dir.path(), &[SPRING_CONFIG_NAMED]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, [SPRING_CONFIG.0]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert_eq!(
            play_marker(&db),
            None,
            "a failed sync leaves the marker away"
        );
        assert!(!bound(&db), "{:#?}", edge_projection(&db));

        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        let fresh = [SPRING_APP, SPRING_CONFIG_NAMED];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("spring-config-fresh", &fresh)
        );
        assert!(bound(&db), "{:#?}", edge_projection(&db));
        assert_eq!(
            play_marker(&db),
            Some(crate::play_routes::VERSION.to_string())
        );
    }

    fn lane_marker(db: &Path, key: &str) -> Option<String> {
        Store::open(db).unwrap().get_project_metadata(key).unwrap()
    }

    const LARAVEL_ARTISAN: (&str, &str) = ("artisan", "#!/usr/bin/env php\n<?php\n");
    const LARAVEL_ROUTES: (&str, &str) = (
        "routes/web.php",
        "<?php\n\nRoute::get('/users', 'Admin\\UserController@index');\n",
    );
    const LARAVEL_EMPTY: (&str, &str) = (
        "app/Http/Controllers/Admin/UserController.php",
        "<?php\n\nclass UserController\n{\n}\n",
    );
    const LARAVEL_INDEX: (&str, &str) = (
        "app/Http/Controllers/Admin/UserController.php",
        "<?php\n\nclass UserController\n{\n    public function index()\n    {\n    }\n}\n",
    );

    /// W7-19d: a sync failing after it gave the controller its `index`,
    /// before resolving, leaves the next sync, with nothing changed, to link
    /// the route's `Admin\UserController@index` to it, as a fresh index has
    /// it: the reference waits under its whole name, which no lane but
    /// Laravel's wakes, and the Laravel marker the failure left away brings
    /// it back.
    #[test]
    fn a_laravel_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let routed = |db: &Path| {
            edge_projection(db).iter().any(|edge| {
                edge.starts_with("routes/web.php:")
                    && edge.contains(&format!("-[references]-> {}:", LARAVEL_INDEX.0))
            })
        };
        let dir = TestDir::new("laravel-routes-fail");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [LARAVEL_ARTISAN, LARAVEL_ROUTES, LARAVEL_EMPTY];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(
            lane_marker(&db, crate::laravel_routes::VERSION_KEY),
            Some(crate::laravel_routes::VERSION.to_string())
        );
        assert!(!routed(&db), "{:#?}", edge_projection(&db));

        write_files(dir.path(), &[LARAVEL_INDEX]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, [LARAVEL_INDEX.0]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert_eq!(
            lane_marker(&db, crate::laravel_routes::VERSION_KEY),
            None,
            "a failed sync leaves the marker away"
        );
        assert!(!routed(&db), "{:#?}", edge_projection(&db));

        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        let fresh = [LARAVEL_ARTISAN, LARAVEL_ROUTES, LARAVEL_INDEX];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("laravel-routes-fresh", &fresh)
        );
        assert!(routed(&db), "{:#?}", edge_projection(&db));
        assert_eq!(
            lane_marker(&db, crate::laravel_routes::VERSION_KEY),
            Some(crate::laravel_routes::VERSION.to_string())
        );
    }

    /// W7-19d: an index without the Laravel marker (built before it, or a
    /// sync that stopped) has every file holding a Laravel route's reference
    /// re-resolved by its next sync, with nothing changed: the controller
    /// edge an older sync lost comes back.
    #[test]
    fn an_index_without_the_laravel_marker_re_resolves_the_route_files() {
        let version = Some(crate::laravel_routes::VERSION.to_string());
        let dir = TestDir::new("laravel-routes-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [LARAVEL_ARTISAN, LARAVEL_ROUTES, LARAVEL_INDEX];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(
            lane_marker(&db, crate::laravel_routes::VERSION_KEY),
            version
        );
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'references' AND source IN (SELECT id FROM \
                     nodes WHERE kind = 'route' AND file_path = 'routes/web.php')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the controller edge an older sync lost");
            store
                .delete_project_metadata(crate::laravel_routes::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(
            lane_marker(&db, crate::laravel_routes::VERSION_KEY),
            version
        );
        assert_eq!(edge_projection(&db), expected);
    }

    const DRUPAL_COMPOSER: (&str, &str) = (
        "composer.json",
        "{\"require\": {\"drupal/core\": \"^10\"}}\n",
    );
    const DRUPAL_ROUTING: (&str, &str) = (
        "modules/greeting/greeting.routing.yml",
        "greeting.hello:\n  path: '/hello'\n  defaults:\n    _controller: '\\Drupal\\greeting\\Controller\\GreetingController::hello'\n",
    );
    const DRUPAL_CLASS: (&str, &str) = (
        "modules/greeting/src/Controller/GreetingController.php",
        "<?php\n\nnamespace Drupal\\greeting\\Controller;\n\nclass GreetingController\n{\n}\n",
    );
    const DRUPAL_METHOD: (&str, &str) = (
        "modules/greeting/src/Controller/GreetingController.php",
        "<?php\n\nnamespace Drupal\\greeting\\Controller;\n\nclass GreetingController\n{\n    public function hello()\n    {\n    }\n}\n",
    );

    /// W7-19d: a sync failing after it gave the controller class its
    /// `hello`, before resolving, leaves the next sync, with nothing changed,
    /// to move the routing file's handler from the class to the method, as a
    /// fresh index has it: the routing file is a YAML file no other lane's
    /// bootstrap re-resolves, and the Drupal marker the failure left away
    /// brings it back.
    #[test]
    fn a_drupal_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let to_method = |db: &Path| {
            edge_projection(db).iter().any(|edge| {
                edge.starts_with(&format!("{}:", DRUPAL_ROUTING.0))
                    && edge.contains("GreetingController::hello ")
            })
        };
        let dir = TestDir::new("drupal-refs-fail");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [DRUPAL_COMPOSER, DRUPAL_ROUTING, DRUPAL_CLASS];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(
            lane_marker(&db, crate::drupal_refs::VERSION_KEY),
            Some(crate::drupal_refs::VERSION.to_string())
        );
        assert!(!to_method(&db), "{:#?}", edge_projection(&db));

        write_files(dir.path(), &[DRUPAL_METHOD]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, [DRUPAL_METHOD.0]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert_eq!(
            lane_marker(&db, crate::drupal_refs::VERSION_KEY),
            None,
            "a failed sync leaves the marker away"
        );

        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        let fresh = [DRUPAL_COMPOSER, DRUPAL_ROUTING, DRUPAL_METHOD];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("drupal-refs-fresh", &fresh)
        );
        assert!(to_method(&db), "{:#?}", edge_projection(&db));
        assert_eq!(
            lane_marker(&db, crate::drupal_refs::VERSION_KEY),
            Some(crate::drupal_refs::VERSION.to_string())
        );
    }

    const RAILS_GEMFILE: (&str, &str) = ("Gemfile", "gem \"rails\"\n");
    const RAILS_ROUTES: (&str, &str) = (
        "config/routes.rb",
        "Rails.application.routes.draw do\n  get 'users', to: 'users#index'\nend\n",
    );
    const RAILS_EMPTY: (&str, &str) = (
        "app/controllers/users_controller.rb",
        "class UsersController\nend\n",
    );
    const RAILS_INDEX: (&str, &str) = (
        "app/controllers/users_controller.rb",
        "class UsersController\n  def index\n  end\nend\n",
    );

    /// W7-19e: a sync failing after it gave the controller its `index`,
    /// before resolving, leaves the next sync, with nothing changed, to link
    /// the route's `users#index` to it, as a fresh index has it: the
    /// reference waits under its whole name, which no lane but Rails' wakes,
    /// and the Rails marker the failure left away brings it back.
    #[test]
    fn a_rails_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let routed = |db: &Path| {
            edge_projection(db).iter().any(|edge| {
                edge.starts_with(&format!("{}:", RAILS_ROUTES.0))
                    && edge.contains(&format!("-[references]-> {}:", RAILS_INDEX.0))
            })
        };
        let dir = TestDir::new("rails-routes-fail");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [RAILS_GEMFILE, RAILS_ROUTES, RAILS_EMPTY];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(
            lane_marker(&db, crate::rails_routes::VERSION_KEY),
            Some(crate::rails_routes::VERSION.to_string())
        );
        assert!(!routed(&db), "{:#?}", edge_projection(&db));

        write_files(dir.path(), &[RAILS_INDEX]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, [RAILS_INDEX.0]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert_eq!(
            lane_marker(&db, crate::rails_routes::VERSION_KEY),
            None,
            "a failed sync leaves the marker away"
        );
        assert!(!routed(&db), "{:#?}", edge_projection(&db));

        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        let fresh = [RAILS_GEMFILE, RAILS_ROUTES, RAILS_INDEX];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("rails-routes-fresh", &fresh)
        );
        assert!(routed(&db), "{:#?}", edge_projection(&db));
        assert_eq!(
            lane_marker(&db, crate::rails_routes::VERSION_KEY),
            Some(crate::rails_routes::VERSION.to_string())
        );
    }

    /// W7-19e: an index without the Rails marker (built before it, or a sync
    /// that stopped) has every file holding a Rails route's reference
    /// re-resolved by its next sync, with nothing changed: the controller
    /// edge an older sync lost comes back.
    #[test]
    fn an_index_without_the_rails_marker_re_resolves_the_route_files() {
        let version = Some(crate::rails_routes::VERSION.to_string());
        let dir = TestDir::new("rails-routes-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [RAILS_GEMFILE, RAILS_ROUTES, RAILS_INDEX];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(lane_marker(&db, crate::rails_routes::VERSION_KEY), version);
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'references' AND source IN (SELECT id FROM \
                     nodes WHERE kind = 'route' AND file_path = 'config/routes.rb')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the controller edge an older sync lost");
            store
                .delete_project_metadata(crate::rails_routes::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(lane_marker(&db, crate::rails_routes::VERSION_KEY), version);
        assert_eq!(edge_projection(&db), expected);
    }

    const VAPOR_PACKAGE: (&str, &str) = (
        "Package.swift",
        "// swift-tools-version:5.9\nlet package = Package(name: \"App\", dependencies: [.package(url: \"https://github.com/vapor/vapor.git\", from: \"4.0.0\")])\n",
    );
    const VAPOR_ROUTES: (&str, &str) = (
        "Sources/App/routes.swift",
        "import Vapor\nfunc routes(_ app: Application) throws {\n    app.get(\"sitemap\", use: SiteMapController.index)\n}\n",
    );
    const VAPOR_NO_REQUEST: (&str, &str) = (
        "Sources/App/Controllers/SiteMapController.swift",
        "import Vapor\nenum SiteMapController {\n    static func index(packages: [String]) -> String { packages.joined() }\n    static func index(names: [String]) async throws -> String { \"\" }\n}\n",
    );
    const VAPOR_REQUEST: (&str, &str) = (
        "Sources/App/Controllers/SiteMapController.swift",
        "import Vapor\nenum SiteMapController {\n    static func index(packages: [String]) -> String { packages.joined() }\n    static func index(req: Request) async throws -> String { \"\" }\n}\n",
    );

    /// Whether the Vapor route links to the handler overload that takes the
    /// `Request`.
    fn vapor_routed(db: &Path) -> bool {
        edge_projection(db).iter().any(|edge| {
            edge.starts_with(
                "Sources/App/routes.swift:Sources/App/routes.swift::route:/sitemap -[references]-> \
                 Sources/App/Controllers/SiteMapController.swift:SiteMapController::index ",
            )
        })
    }

    /// W7-19g: a sync failing after it gave the second overload its
    /// `Request`, before resolving, leaves the next sync, with nothing
    /// changed, to link the route's `SiteMapController@index` to it, as a
    /// fresh index has it: the reference waits under its whole name, which
    /// no lane but Vapor's wakes, and the Vapor marker the failure left away
    /// brings it back.
    #[test]
    fn a_vapor_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let dir = TestDir::new("vapor-routes-fail");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [VAPOR_PACKAGE, VAPOR_ROUTES, VAPOR_NO_REQUEST];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(
            lane_marker(&db, crate::vapor_routes::VERSION_KEY),
            Some(crate::vapor_routes::VERSION.to_string())
        );
        assert!(!vapor_routed(&db), "{:#?}", edge_projection(&db));

        write_files(dir.path(), &[VAPOR_REQUEST]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, [VAPOR_REQUEST.0]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert_eq!(
            lane_marker(&db, crate::vapor_routes::VERSION_KEY),
            None,
            "a failed sync leaves the marker away"
        );
        assert!(!vapor_routed(&db), "{:#?}", edge_projection(&db));

        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        let fresh = [VAPOR_PACKAGE, VAPOR_ROUTES, VAPOR_REQUEST];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("vapor-routes-fresh", &fresh)
        );
        assert!(vapor_routed(&db), "{:#?}", edge_projection(&db));
        assert_eq!(
            lane_marker(&db, crate::vapor_routes::VERSION_KEY),
            Some(crate::vapor_routes::VERSION.to_string())
        );
    }

    /// W7-19g: an index without the Vapor marker (built before it, or a sync
    /// that stopped) has every file holding a Swift route's reference
    /// re-resolved by its next sync, with nothing changed: the handler edge
    /// an older sync lost comes back. The other Swift lanes' markers stay, so
    /// none of them re-resolves the route file.
    #[test]
    fn an_index_without_the_vapor_marker_re_resolves_the_route_files() {
        let version = Some(crate::vapor_routes::VERSION.to_string());
        let dir = TestDir::new("vapor-routes-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [VAPOR_PACKAGE, VAPOR_ROUTES, VAPOR_REQUEST];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(lane_marker(&db, crate::vapor_routes::VERSION_KEY), version);
        assert!(vapor_routed(&db), "{:#?}", edge_projection(&db));
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'references' AND source IN (SELECT id FROM \
                     nodes WHERE kind = 'route' AND file_path = 'Sources/App/routes.swift')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the handler edge an older sync lost");
            store
                .delete_project_metadata(crate::vapor_routes::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(lane_marker(&db, crate::vapor_routes::VERSION_KEY), version);
        assert_eq!(edge_projection(&db), expected);
    }

    const RUST_WORKSPACE: (&str, &str) = (
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/alpha\", \"crates/beta\"]\n",
    );
    const RUST_ALPHA_MANIFEST: (&str, &str) = (
        "crates/alpha/Cargo.toml",
        "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\n",
    );
    const RUST_ALPHA: (&str, &str) = ("crates/alpha/src/lib.rs", "use beta::Thing;\n");
    const RUST_BETA_MANIFEST: (&str, &str) = (
        "crates/beta/Cargo.toml",
        "[package]\nname = \"beta\"\nversion = \"0.1.0\"\n",
    );
    const RUST_BETA_MAIN: (&str, &str) = ("crates/beta/src/main.rs", "fn main() {}\n");
    const RUST_BETA_LIB: (&str, &str) = ("crates/beta/src/lib.rs", "pub struct Thing;\n");

    /// Whether the member `alpha`'s `use beta::…` links the crate root at
    /// `root`.
    fn rust_use_links(db: &Path, root: &str) -> bool {
        edge_projection(db).iter().any(|edge| {
            edge.starts_with(&format!("{}:", RUST_ALPHA.0))
                && edge.contains(&format!("-[imports]-> {root}:"))
                && edge.contains("\"framework\":\"rust\"")
        })
    }

    /// W7-19h: a sync failing after it gave the member `beta` its
    /// `src/lib.rs`, before resolving, leaves the Rust crate roots marker
    /// away, and the next sync, with nothing changed, links `alpha`'s
    /// `use beta::…` to that `lib.rs`, as a fresh index has it. (The Rust
    /// receivers marker the failure also withdrew re-resolves every Rust file
    /// too, so the marker itself is what this test reads.)
    #[test]
    fn a_rust_crate_root_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let version = Some(crate::rust_crate_roots::VERSION.to_string());
        let dir = TestDir::new("rust-crate-roots-fail");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            RUST_WORKSPACE,
            RUST_ALPHA_MANIFEST,
            RUST_ALPHA,
            RUST_BETA_MANIFEST,
            RUST_BETA_MAIN,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(
            lane_marker(&db, crate::rust_crate_roots::VERSION_KEY),
            version
        );
        assert!(
            rust_use_links(&db, RUST_BETA_MAIN.0),
            "{:#?}",
            edge_projection(&db)
        );

        write_files(dir.path(), &[RUST_BETA_LIB]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, [RUST_BETA_LIB.0]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert_eq!(
            lane_marker(&db, crate::rust_crate_roots::VERSION_KEY),
            None,
            "a failed sync leaves the marker away"
        );

        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        let fresh = [
            RUST_WORKSPACE,
            RUST_ALPHA_MANIFEST,
            RUST_ALPHA,
            RUST_BETA_MANIFEST,
            RUST_BETA_MAIN,
            RUST_BETA_LIB,
        ];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("rust-crate-roots-fresh", &fresh)
        );
        assert!(
            rust_use_links(&db, RUST_BETA_LIB.0),
            "{:#?}",
            edge_projection(&db)
        );
        assert_eq!(
            lane_marker(&db, crate::rust_crate_roots::VERSION_KEY),
            version
        );
    }

    /// W7-19h: an index without the Rust crate roots marker (built before
    /// it, or a sync that stopped) has every Rust file re-resolved by its
    /// next sync, with nothing changed: the crate root edge an older sync
    /// lost comes back.
    #[test]
    fn an_index_without_the_rust_crate_roots_marker_re_resolves_every_rust_file() {
        let version = Some(crate::rust_crate_roots::VERSION.to_string());
        let dir = TestDir::new("rust-crate-roots-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            RUST_WORKSPACE,
            RUST_ALPHA_MANIFEST,
            RUST_ALPHA,
            RUST_BETA_MANIFEST,
            RUST_BETA_LIB,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(
            lane_marker(&db, crate::rust_crate_roots::VERSION_KEY),
            version
        );
        assert!(
            rust_use_links(&db, RUST_BETA_LIB.0),
            "{:#?}",
            edge_projection(&db)
        );
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'imports' \
                     AND source = 'file:crates/alpha/src/lib.rs' \
                     AND target = 'file:crates/beta/src/lib.rs'",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the crate root edge an older sync lost");
            store
                .delete_project_metadata(crate::rust_crate_roots::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(
            lane_marker(&db, crate::rust_crate_roots::VERSION_KEY),
            version
        );
        assert_eq!(edge_projection(&db), expected);
    }

    const RN_PACKAGE: (&str, &str) = (
        "package.json",
        "{\"name\":\"app\",\"dependencies\":{\"react-native\":\"^0.74.0\"}}\n",
    );
    const RN_SWIFT: (&str, &str) = (
        "ios/CaptureView.swift",
        "import Foundation\n\n@objc(CaptureView)\nclass CaptureView: NSObject {\n  @objc func syncSettings() {}\n}\n",
    );
    const RN_SHIM_EMPTY: (&str, &str) = (
        "ios/CaptureView.m",
        "#import <React/RCTBridgeModule.h>\n\n@interface RCT_EXTERN_MODULE(CaptureView, NSObject)\n@end\n",
    );
    const RN_SHIM: (&str, &str) = (
        "ios/CaptureView.m",
        "#import <React/RCTBridgeModule.h>\n\n@interface RCT_EXTERN_MODULE(CaptureView, NSObject)\nRCT_EXTERN_METHOD(syncSettings)\n@end\n",
    );
    const RN_SAVE: (&str, &str) = (
        "src/save.ts",
        "import { NativeModules } from 'react-native';\n\nexport function save() {\n  NativeModules.CaptureView.syncSettings();\n}\n",
    );

    /// Whether the JS call is the bridge's edge to the Swift method the shim
    /// exports.
    fn rn_bridged(db: &Path) -> bool {
        edge_projection(db).iter().any(|edge| {
            edge.starts_with(
                "src/save.ts:save -[calls]-> ios/CaptureView.swift:CaptureView::syncSettings ",
            ) && edge.contains("\"framework\":\"react-native-bridge\"")
        })
    }

    fn rn_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(
                codegraph_resolve::frameworks::react_native::ROW_KEY_PREFIX,
            )
            .unwrap()
    }

    /// W7-21: a sync failing after it gave the shim its method, before
    /// resolving, leaves the bridge marker away, and the next sync, with
    /// nothing changed, links the JS call to the Swift method and writes the
    /// shim's new row, as a fresh index has them. (The other lanes' markers
    /// the failure withdrew re-resolve their own files too, so the marker and
    /// the rows are what this test reads.)
    #[test]
    fn a_bridge_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let version = Some(crate::rn_bridges::VERSION.to_string());
        let dir = TestDir::new("rn-bridges-fail");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [RN_PACKAGE, RN_SWIFT, RN_SHIM_EMPTY, RN_SAVE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(lane_marker(&db, crate::rn_bridges::VERSION_KEY), version);
        assert!(!rn_bridged(&db), "{:#?}", edge_projection(&db));
        let empty_rows = rn_rows(&db);

        write_files(dir.path(), &[RN_SHIM]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, [RN_SHIM.0]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert_eq!(
            lane_marker(&db, crate::rn_bridges::VERSION_KEY),
            None,
            "a failed sync leaves the marker away"
        );
        assert_eq!(rn_rows(&db), empty_rows, "rows are written last");
        assert!(!rn_bridged(&db), "{:#?}", edge_projection(&db));

        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        let fresh = [RN_PACKAGE, RN_SWIFT, RN_SHIM, RN_SAVE];
        assert_eq!(
            edge_projection(&db),
            fresh_edges("rn-bridges-fresh", &fresh)
        );
        assert!(rn_bridged(&db), "{:#?}", edge_projection(&db));
        assert_ne!(rn_rows(&db), empty_rows);
        let fresh_dir = TestDir::new("rn-bridges-fresh-rows");
        write_files(fresh_dir.path(), &fresh);
        let fresh_db = default_db_path(fresh_dir.path()).unwrap();
        sync_changed_paths(
            fresh_dir.path(),
            &fresh_db,
            fresh.iter().map(|(path, _)| *path),
        )
        .unwrap();
        assert_eq!(rn_rows(&db), rn_rows(&fresh_db));
        assert_eq!(lane_marker(&db, crate::rn_bridges::VERSION_KEY), version);
    }

    const RN_CACHE: (&str, &str) = (
        "ios/Cache.m",
        "#import <Foundation/Foundation.h>\n\n@implementation Cache\n- (id)fetchEntryForKey:(NSString *)key {\n  return nil;\n}\n- (void)run:(CaptureView *)view {\n  [view syncSettingsWithMode:1];\n}\n@end\n",
    );
    const RN_CALLER: (&str, &str) = (
        "ios/Caller.swift",
        "import Foundation\n\nfunc load(cache: Cache) {\n  _ = cache.fetchEntry(forKey: \"x\")\n}\n",
    );

    /// W7-21: an index without the bridge marker (built before it, or a sync
    /// that stopped) rebuilds every bridge row, a row of no file's facts
    /// dropped, and re-resolves the JS, Swift and Objective-C files of a
    /// project that shows a bridge, with nothing changed: the bridge edges
    /// an older sync lost, from each of the three languages, come back. The
    /// other lanes' markers stay, so none of them re-resolves those files.
    #[test]
    fn an_index_without_the_bridge_marker_rebuilds_its_rows_and_re_resolves_the_bridged_files() {
        let version = Some(crate::rn_bridges::VERSION.to_string());
        let dir = TestDir::new("rn-bridges-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [RN_PACKAGE, RN_SWIFT, RN_SHIM, RN_SAVE, RN_CACHE, RN_CALLER];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(lane_marker(&db, crate::rn_bridges::VERSION_KEY), version);
        assert!(rn_bridged(&db), "{:#?}", edge_projection(&db));
        let expected = edge_projection(&db);
        let bridged = |edges: &[String], from: &str| {
            edges.iter().any(|edge| {
                edge.starts_with(from) && edge.contains("\"framework\":\"swift-objc-bridge\"")
            })
        };
        assert!(
            bridged(
                &expected,
                "ios/Caller.swift:load -[calls]-> ios/Cache.m:Cache::fetchEntryForKey: "
            ),
            "{expected:#?}"
        );
        assert!(
            bridged(
                &expected,
                "ios/Cache.m:Cache::run: -[calls]-> ios/CaptureView.swift:CaptureView::syncSettings "
            ),
            "{expected:#?}"
        );
        let rows = rn_rows(&db);
        assert!(
            rows.iter()
                .any(|(key, _)| key.ends_with("ios/CaptureView.m")),
            "{rows:#?}"
        );
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND json_extract(metadata, \
                     '$.resolvedBy') = 'framework' AND source IN (SELECT id FROM nodes WHERE \
                     file_path IN ('src/save.ts', 'ios/Caller.swift', 'ios/Cache.m'))",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 3, "the bridge edges an older sync lost");
            for (key, _) in &rows {
                store.delete_project_metadata(key).unwrap();
            }
            store
                .set_project_metadata(
                    &codegraph_resolve::frameworks::react_native::row_key("src/gone.ts"),
                    "{\"aliases\":[[\"gone\",\"Gone\"]]}",
                )
                .unwrap();
            store
                .delete_project_metadata(crate::rn_bridges::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        assert_eq!(rn_rows(&db).len(), 1, "only the stale row is left");
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(lane_marker(&db, crate::rn_bridges::VERSION_KEY), version);
        assert_eq!(rn_rows(&db), rows);
        assert_eq!(edge_projection(&db), expected);
    }

    const RN_CAM_EXPORT: (&str, &str) = (
        "ios/Cam.m",
        "#import <React/RCTBridgeModule.h>\n\n@implementation Cam\nRCT_EXPORT_MODULE()\nRCT_EXPORT_METHOD(snap:(id)options) {}\n@end\n",
    );
    const RN_SHOOT: (&str, &str) = (
        "src/shoot.ts",
        "import { NativeModules } from 'react-native';\n\nexport function shoot() {\n  NativeModules.Cam.snap();\n}\n",
    );

    /// W7-21: a bootstrap re-resolves a project that shows one bridge only,
    /// the Swift–Objective-C one, or the React Native one by its macro with
    /// no `package.json` naming React Native (so no Fabric beside it), as
    /// it does one that shows them all.
    #[test]
    fn a_bootstrap_re_resolves_a_project_that_shows_one_bridge() {
        let version = Some(crate::rn_bridges::VERSION.to_string());
        for (tag, files, from) in [
            (
                "rn-bridges-bootstrap-swift-objc",
                &[RN_CACHE, RN_CALLER][..],
                "ios/Caller.swift:load -[calls]-> ",
            ),
            (
                "rn-bridges-bootstrap-macro",
                &[RN_CAM_EXPORT, RN_SHOOT][..],
                "src/shoot.ts:shoot -[calls]-> ",
            ),
        ] {
            let dir = TestDir::new(tag);
            let db = default_db_path(dir.path()).unwrap();
            write_files(dir.path(), files);
            sync_changed_paths(dir.path(), &db, files.iter().map(|(path, _)| *path)).unwrap();
            let expected = edge_projection(&db);
            assert!(
                expected.iter().any(|edge| {
                    edge.starts_with(from) && edge.contains("\"resolvedBy\":\"framework\"")
                }),
                "{tag}: {expected:#?}"
            );
            {
                let store = Store::open(&db).unwrap();
                let dropped = store
                    .connection()
                    .execute(
                        "DELETE FROM edges WHERE kind = 'calls' AND json_extract(metadata, \
                         '$.resolvedBy') = 'framework'",
                        [],
                    )
                    .unwrap();
                assert_eq!(dropped, 1, "{tag}: the bridge edge an older sync lost");
                store
                    .delete_project_metadata(crate::rn_bridges::VERSION_KEY)
                    .unwrap();
            }
            assert_ne!(edge_projection(&db), expected, "{tag}");
            sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
            assert_eq!(
                lane_marker(&db, crate::rn_bridges::VERSION_KEY),
                version,
                "{tag}"
            );
            assert_eq!(edge_projection(&db), expected, "{tag}");
        }
    }

    /// W7-21: a sync reads an unchanged file's bridge facts from its row,
    /// not its text: with the shim's row naming another module, the JS call
    /// a sync re-resolves finds no `CaptureView` method, until the shim
    /// itself changes and is read again.
    #[test]
    fn a_sync_reads_an_unchanged_files_bridge_facts_from_its_row() {
        let dir = TestDir::new("rn-bridges-trusted");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [RN_PACKAGE, RN_SWIFT, RN_SHIM, RN_SAVE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert!(rn_bridged(&db), "{:#?}", edge_projection(&db));
        {
            let elsewhere = RN_SHIM.1.replace(
                "RCT_EXTERN_MODULE(CaptureView",
                "RCT_EXTERN_MODULE(Elsewhere",
            );
            let facts = codegraph_resolve::frameworks::react_native::BridgeFacts::of_text(
                RN_SHIM.0, &elsewhere,
            );
            assert_eq!(facts.externs[0].module, "Elsewhere");
            Store::open(&db)
                .unwrap()
                .set_project_metadata(
                    &codegraph_resolve::frameworks::react_native::row_key(RN_SHIM.0),
                    &facts.encode(),
                )
                .unwrap();
        }
        let save = format!("{}\nexport function spare() {{}}\n", RN_SAVE.1);
        write_files(dir.path(), &[(RN_SAVE.0, save.as_str())]);
        sync_changed_paths(dir.path(), &db, [RN_SAVE.0]).unwrap();
        assert!(!rn_bridged(&db), "{:#?}", edge_projection(&db));
        let shim = format!("{}\n", RN_SHIM.1);
        write_files(dir.path(), &[(RN_SHIM.0, shim.as_str())]);
        sync_changed_paths(dir.path(), &db, [RN_SHIM.0]).unwrap();
        assert!(rn_bridged(&db), "{:#?}", edge_projection(&db));
    }

    fn dart_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::dart_heads::VERSION_KEY)
            .unwrap()
    }

    fn dart_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(codegraph_resolve::dart_scope::HEAD_ROW_KEY_PREFIX)
            .unwrap()
    }

    const DART_BASE: (&str, &str) = ("lib/base.dart", "class Base {\n  void emit(int x) {}\n}\n");
    const DART_CUBIT: (&str, &str) = ("lib/cubit.dart", "class Cubit {}\n");
    const DART_CUBIT_EXTENDING: (&str, &str) = ("lib/cubit.dart", "class Cubit extends Base {}\n");
    const DART_SUB: (&str, &str) = (
        "lib/sub.dart",
        "class Sub extends Cubit {\n  void run() {\n    emit(1);\n  }\n}\n",
    );
    const DART_SPARE: (&str, &str) = ("lib/spare.dart", "class Spare {}\n");
    const DART_SPARE_EDITED: (&str, &str) = ("lib/spare.dart", "class Spare {}\n\nclass Idle {}\n");

    /// W4-DART-01: a sync failing after it wrote `class Cubit extends Base`,
    /// before resolving, leaves the next sync, with nothing changed or with
    /// an unrelated change, to bring the bare `emit(1)` in a subclass in
    /// another file to `Base::emit`, as a fresh index has it.
    #[test]
    fn a_dart_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let to_emit = |db: &Path| {
            edge_projection(db)
                .iter()
                .any(|edge| edge.contains("-[calls]-> lib/base.dart:Base::emit"))
        };
        for unrelated in [false, true] {
            let dir = TestDir::new(if unrelated {
                "dart-heads-fail-unrelated"
            } else {
                "dart-heads-fail"
            });
            let db = default_db_path(dir.path()).unwrap();
            let initial = [DART_BASE, DART_CUBIT, DART_SUB, DART_SPARE];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            assert_eq!(
                dart_marker(&db),
                Some(crate::dart_heads::VERSION.to_string())
            );
            assert!(!to_emit(&db), "{:#?}", edge_projection(&db));

            write_files(dir.path(), &[DART_CUBIT_EXTENDING]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, [DART_CUBIT.0]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                dart_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );

            let spare = if unrelated {
                write_files(dir.path(), &[DART_SPARE_EDITED]);
                sync_changed_paths(dir.path(), &db, [DART_SPARE.0]).unwrap();
                DART_SPARE_EDITED
            } else {
                sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
                DART_SPARE
            };
            assert_eq!(
                dart_marker(&db),
                Some(crate::dart_heads::VERSION.to_string())
            );
            let fresh = [DART_BASE, DART_CUBIT_EXTENDING, DART_SUB, spare];
            let name = if unrelated {
                "dart-heads-fresh-unrelated"
            } else {
                "dart-heads-fresh"
            };
            assert_eq!(edge_projection(&db), fresh_edges(name, &fresh));
            assert!(to_emit(&db), "{:#?}", edge_projection(&db));
        }
    }

    /// W4-DART-01: an index whose Dart marker and rows alone are gone has
    /// every Dart file re-resolved and every row rebuilt by its next sync,
    /// even one with nothing changed: the call an older sync lost comes back.
    #[test]
    fn an_index_without_only_the_dart_marker_rebuilds_its_rows_with_nothing_changed() {
        let version = Some(crate::dart_heads::VERSION.to_string());
        let dir = TestDir::new("dart-heads-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [DART_BASE, DART_CUBIT_EXTENDING, DART_SUB, DART_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(dart_marker(&db), version);
        let rows = dart_rows(&db);
        assert_eq!(rows.len(), 4, "{rows:#?}");
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE qualified_name = 'Base::emit')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge an older sync lost");
            store
                .delete_project_metadata_with_prefix(
                    codegraph_resolve::dart_scope::HEAD_ROW_KEY_PREFIX,
                )
                .unwrap();
            store
                .delete_project_metadata(crate::dart_heads::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        assert_eq!(
            lua_marker(&db),
            Some(crate::lua_modules::VERSION.to_string()),
            "the other markers stay"
        );
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(dart_marker(&db), version);
        assert_eq!(dart_rows(&db), rows);
        assert_eq!(edge_projection(&db), expected);
    }

    /// W4-DART-01: a marker still current over a row that cannot be read
    /// rebuilds the rows and re-resolves every Dart file in a sync with
    /// nothing changed; a rebuild stopping once the old rows are purged and
    /// one is written back leaves the marker away, so the next sync finishes
    /// it.
    #[test]
    fn a_dart_row_that_cannot_be_read_is_rebuilt_even_after_a_rebuild_stops_partway() {
        let version = Some(crate::dart_heads::VERSION.to_string());
        let dir = TestDir::new("dart-heads-unreadable");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [DART_BASE, DART_CUBIT_EXTENDING, DART_SUB, DART_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let rows = dart_rows(&db);
        let expected = edge_projection(&db);
        Store::open(&db)
            .unwrap()
            .set_project_metadata(
                &codegraph_resolve::dart_scope::head_row_key(DART_SUB.0),
                "{not a row",
            )
            .unwrap();
        FAIL_AFTER_DART_ROW_PURGE.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, Vec::<&str>::new());
        FAIL_AFTER_DART_ROW_PURGE.with(|fail| fail.set(false));
        assert!(
            failed.is_err(),
            "the injected failure must stop the rebuild"
        );
        assert_eq!(
            dart_marker(&db),
            None,
            "the rebuild withdrew the marker first"
        );
        assert_eq!(dart_rows(&db).len(), 1, "{:#?}", dart_rows(&db));
        let dropped = Store::open(&db)
            .unwrap()
            .connection()
            .execute(
                "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                 WHERE qualified_name = 'Base::emit')",
                [],
            )
            .unwrap();
        assert_eq!(dropped, 1, "the call edge a later loss takes");
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(dart_marker(&db), version);
        assert_eq!(dart_rows(&db), rows);
        assert_eq!(edge_projection(&db), expected);
    }

    fn dart_library_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::dart_libraries::VERSION_KEY)
            .unwrap()
    }

    fn dart_library_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(codegraph_resolve::dart_libraries::LIBRARY_ROW_KEY_PREFIX)
            .unwrap()
    }

    const DART_PUBSPEC: (&str, &str) = ("pubspec.yaml", "name: app\n");
    const DART_UTIL: (&str, &str) = ("lib/util.dart", "int helper() => 1;\n");
    const DART_LIB: (&str, &str) = ("lib/lib.dart", "part 'piece.dart';\n");
    const DART_LIB_IMPORTING: (&str, &str) = (
        "lib/lib.dart",
        "import 'util.dart';\n\npart 'piece.dart';\n",
    );
    const DART_PIECE: (&str, &str) = (
        "lib/piece.dart",
        "part of 'lib.dart';\n\nint run() => helper();\n",
    );

    fn reaches_helper(db: &Path) -> bool {
        edge_projection(db)
            .iter()
            .any(|edge| edge.contains("-[calls]-> lib/util.dart:helper"))
    }

    /// W4-DART-02: a sync failing after it wrote the library's new import,
    /// before resolving, leaves the next sync, with nothing changed or with
    /// an unrelated change, to bring the unchanged part's `helper()` to what
    /// the import brings in, as a fresh index has it.
    #[test]
    fn a_dart_library_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        for unrelated in [false, true] {
            let dir = TestDir::new(if unrelated {
                "dart-libraries-fail-unrelated"
            } else {
                "dart-libraries-fail"
            });
            let db = default_db_path(dir.path()).unwrap();
            let initial = [DART_UTIL, DART_LIB, DART_PIECE, DART_SPARE];
            write_files(dir.path(), &[DART_PUBSPEC]);
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            assert_eq!(
                dart_library_marker(&db),
                Some(crate::dart_libraries::VERSION.to_string())
            );
            assert!(!reaches_helper(&db), "{:#?}", edge_projection(&db));

            write_files(dir.path(), &[DART_LIB_IMPORTING]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, [DART_LIB.0]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                dart_library_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );

            let spare = if unrelated {
                write_files(dir.path(), &[DART_SPARE_EDITED]);
                sync_changed_paths(dir.path(), &db, [DART_SPARE.0]).unwrap();
                DART_SPARE_EDITED
            } else {
                sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
                DART_SPARE
            };
            assert_eq!(
                dart_library_marker(&db),
                Some(crate::dart_libraries::VERSION.to_string())
            );
            let fresh = [
                DART_PUBSPEC,
                DART_UTIL,
                DART_LIB_IMPORTING,
                DART_PIECE,
                spare,
            ];
            let name = if unrelated {
                "dart-libraries-fresh-unrelated"
            } else {
                "dart-libraries-fresh"
            };
            assert_eq!(edge_projection(&db), fresh_edges(name, &fresh));
            assert!(reaches_helper(&db), "{:#?}", edge_projection(&db));
        }
    }

    fn dart_pubspec_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(codegraph_resolve::dart_libraries::PUBSPEC_ROW_KEY_PREFIX)
            .unwrap()
    }

    const KIT_PUBSPEC: (&str, &str) = ("packages/kit/pubspec.yaml", "name: kit\n");
    const KIT_PUBSPEC_RENAMED: (&str, &str) = ("packages/kit/pubspec.yaml", "name: kit2\n");
    const KIT_LIB: (&str, &str) = ("packages/kit/lib/kit.dart", "int shown() => 1;\n");
    const KIT_MAIN: (&str, &str) = (
        "lib/main.dart",
        "import 'package:kit/kit.dart';\n\nint run() => shown();\n",
    );

    fn imports_kit(db: &Path) -> bool {
        edge_projection(db)
            .iter()
            .any(|edge| edge.contains("lib/main.dart -[imports]-> packages/kit/lib/kit.dart"))
    }

    /// W5-06: a sync failing after a package's pubspec renamed it, before
    /// resolving, leaves the next sync, with nothing changed or with an
    /// unrelated change, to strand the import of the old name as a fresh
    /// index does, and to write the pubspec rows a fresh index writes.
    #[test]
    fn a_pubspec_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        for unrelated in [false, true] {
            let dir = TestDir::new(if unrelated {
                "dart-pubspec-fail-unrelated"
            } else {
                "dart-pubspec-fail"
            });
            let db = default_db_path(dir.path()).unwrap();
            let initial = [DART_PUBSPEC, KIT_PUBSPEC, KIT_LIB, KIT_MAIN, DART_SPARE];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            assert!(imports_kit(&db), "{:#?}", edge_projection(&db));
            assert_eq!(
                dart_pubspec_rows(&db).len(),
                2,
                "{:#?}",
                dart_pubspec_rows(&db)
            );

            write_files(dir.path(), &[KIT_PUBSPEC_RENAMED]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, [KIT_PUBSPEC.0]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                dart_library_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );

            let spare = if unrelated {
                write_files(dir.path(), &[DART_SPARE_EDITED]);
                sync_changed_paths(dir.path(), &db, [DART_SPARE.0]).unwrap();
                DART_SPARE_EDITED
            } else {
                sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
                DART_SPARE
            };
            assert_eq!(
                dart_library_marker(&db),
                Some(crate::dart_libraries::VERSION.to_string())
            );
            let fresh = [DART_PUBSPEC, KIT_PUBSPEC_RENAMED, KIT_LIB, KIT_MAIN, spare];
            let name = if unrelated {
                "dart-pubspec-fresh-unrelated"
            } else {
                "dart-pubspec-fresh"
            };
            assert_eq!(edge_projection(&db), fresh_edges(name, &fresh));
            assert!(!imports_kit(&db), "{:#?}", edge_projection(&db));
            let rows = dart_pubspec_rows(&db);
            assert!(
                rows.iter().any(
                    |(key, value)| key == "dart_pubspec:packages/kit" && value.contains("kit2")
                ),
                "{rows:#?}"
            );
        }
    }

    /// W5-06: an index at the Dart library marker's version 1, which wrote
    /// no pubspec rows, or with a pubspec row that cannot be read, has every
    /// Dart file re-resolved and both kinds of row rebuilt by its next sync,
    /// even one with nothing changed: the import edge an older sync lost
    /// comes back and the rows are a fresh index's.
    #[test]
    fn an_index_at_marker_one_or_with_a_corrupt_pubspec_row_rebuilds_the_rows() {
        for corrupt in [false, true] {
            let dir = TestDir::new(if corrupt {
                "dart-pubspec-corrupt-row"
            } else {
                "dart-pubspec-marker-one"
            });
            let db = default_db_path(dir.path()).unwrap();
            let initial = [DART_PUBSPEC, KIT_PUBSPEC, KIT_LIB, KIT_MAIN];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            let expected = edge_projection(&db);
            let rows = dart_pubspec_rows(&db);
            assert_eq!(rows.len(), 2, "{rows:#?}");
            {
                let store = Store::open(&db).unwrap();
                let dropped = store
                    .connection()
                    .execute(
                        "DELETE FROM edges WHERE kind = 'imports' AND target = \
                         (SELECT id FROM nodes WHERE kind = 'file' \
                         AND file_path = 'packages/kit/lib/kit.dart')",
                        [],
                    )
                    .unwrap();
                assert_eq!(dropped, 1, "the import edge an older sync lost");
                if corrupt {
                    store
                        .set_project_metadata("dart_pubspec:packages/kit", "not json")
                        .unwrap();
                } else {
                    store
                        .delete_project_metadata_with_prefix(
                            codegraph_resolve::dart_libraries::PUBSPEC_ROW_KEY_PREFIX,
                        )
                        .unwrap();
                    store
                        .set_project_metadata(crate::dart_libraries::VERSION_KEY, "1")
                        .unwrap();
                }
            }
            sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
            assert_eq!(edge_projection(&db), expected);
            assert_eq!(dart_pubspec_rows(&db), rows);
            assert_eq!(
                dart_library_marker(&db),
                Some(crate::dart_libraries::VERSION.to_string())
            );
        }
    }

    /// W5-06: a pubspec the sync is not told of is not read, and one in a
    /// folder above no Dart file is no input: neither moves anything.
    #[test]
    fn a_pubspec_is_read_only_when_a_sync_is_told_of_it() {
        let dir = TestDir::new("dart-pubspec-untold");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [DART_PUBSPEC, KIT_PUBSPEC, KIT_LIB, KIT_MAIN, DART_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let rows = dart_pubspec_rows(&db);
        write_files(
            dir.path(),
            &[KIT_PUBSPEC_RENAMED, ("tools/pubspec.yaml", "name: tools\n")],
        );
        write_files(dir.path(), &[DART_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, [DART_SPARE.0]).unwrap();
        assert!(imports_kit(&db), "an untold rename is not read yet");
        assert_eq!(dart_pubspec_rows(&db), rows);
        sync_changed_paths(dir.path(), &db, ["tools/pubspec.yaml"]).unwrap();
        assert!(!imports_kit(&db), "{:#?}", edge_projection(&db));
        let rows = dart_pubspec_rows(&db);
        assert!(
            !rows.iter().any(|(key, _)| key == "dart_pubspec:tools"),
            "{rows:#?}"
        );
    }

    /// W4-DART-02: an index whose Dart library marker and rows alone are
    /// gone has every Dart file re-resolved and every row rebuilt by its next
    /// sync, even one with nothing changed: the call an older sync lost comes
    /// back.
    #[test]
    fn an_index_without_only_the_dart_library_marker_rebuilds_its_rows_with_nothing_changed() {
        let version = Some(crate::dart_libraries::VERSION.to_string());
        let dir = TestDir::new("dart-libraries-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [DART_UTIL, DART_LIB_IMPORTING, DART_PIECE, DART_SPARE];
        write_files(dir.path(), &[DART_PUBSPEC]);
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(dart_library_marker(&db), version);
        let rows = dart_library_rows(&db);
        assert_eq!(rows.len(), 2, "{rows:#?}");
        let expected = edge_projection(&db);
        assert!(reaches_helper(&db), "{expected:#?}");
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE file_path = 'lib/util.dart' AND name = 'helper')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge an older sync lost");
            store
                .delete_project_metadata_with_prefix(
                    codegraph_resolve::dart_libraries::LIBRARY_ROW_KEY_PREFIX,
                )
                .unwrap();
            store
                .delete_project_metadata(crate::dart_libraries::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        assert_eq!(
            dart_marker(&db),
            Some(crate::dart_heads::VERSION.to_string()),
            "the other markers stay"
        );
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(dart_library_marker(&db), version);
        assert_eq!(dart_library_rows(&db), rows);
        assert_eq!(edge_projection(&db), expected);
    }

    const DART_PRIVATE_PUBSPEC: (&str, &str) = ("pubspec.yaml", "name: app\n");
    const DART_PRIVATE_LIBRARY: (&str, &str) = (
        "lib/feature.dart",
        "part 'use.dart';\npart 'quiet.dart';\npart 'extra.dart';\n",
    );
    const DART_PRIVATE_LIBRARY_LEFT: (&str, &str) =
        ("lib/feature.dart", "part 'use.dart';\npart 'quiet.dart';\n");
    const DART_PRIVATE_USE: (&str, &str) = (
        "lib/use.dart",
        "part of 'feature.dart';\n\nint run() => _helper();\n\nint other() => 1;\n",
    );
    const DART_PRIVATE_QUIET: (&str, &str) = (
        "lib/quiet.dart",
        "part of 'feature.dart';\n\nint quiet() => other();\n",
    );
    const DART_PRIVATE_EXTRA: (&str, &str) = (
        "lib/extra.dart",
        "part of 'feature.dart';\n\nint _helper() => 2;\n",
    );

    /// Upstream #2832: a part leaving its library re-resolves whole, a part
    /// that stays has its references to the private names the leaving part
    /// declares retried at their sites, and a part that stays and names none
    /// of them is left alone, in both directions; each sync ends where a
    /// fresh index does. The staying parts' references are read from their
    /// extraction after a sync into an empty index, and from the store after
    /// a full index (W5-09e).
    #[test]
    fn a_part_leaving_its_library_retries_only_the_calls_to_its_private_names() {
        let initial = [
            DART_PRIVATE_PUBSPEC,
            DART_PRIVATE_LIBRARY,
            DART_PRIVATE_USE,
            DART_PRIVATE_QUIET,
            DART_PRIVATE_EXTRA,
        ];
        let synced = {
            let dir = TestDir::new("dart-private-sites");
            write_files(dir.path(), &initial);
            let db = default_db_path(dir.path()).unwrap();
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            (dir, db)
        };
        let indexed = fully_indexed("dart-private-sites-stored", &initial);
        for (kind, (dir, db)) in [("extracted", synced), ("stored", indexed)] {
            for (library, fresh) in [
                (DART_PRIVATE_LIBRARY_LEFT, "dart-private-sites-left"),
                (DART_PRIVATE_LIBRARY, "dart-private-sites-back"),
            ] {
                take_dependent_refreshes();
                write_files(dir.path(), &[library]);
                sync_changed_paths(dir.path(), &db, ["lib/feature.dart"]).unwrap();
                let (whole, sites) = whole_and_site_refreshes();
                assert!(
                    whole.iter().any(|file| file == "lib/extra.dart"),
                    "{kind} {fresh}: files sent whole: {whole:?}"
                );
                assert!(
                    !whole.iter().any(|file| file == "lib/use.dart")
                        && sites.iter().any(|file| file == "lib/use.dart"),
                    "{kind} {fresh}: files sent whole: {whole:?}, at sites: {sites:?}"
                );
                assert!(
                    !whole
                        .iter()
                        .chain(&sites)
                        .any(|file| file == "lib/quiet.dart"),
                    "{kind} {fresh}: files sent whole: {whole:?}, at sites: {sites:?}"
                );
                assert_eq!(
                    edge_projection(&db),
                    fresh_edges(
                        fresh,
                        &[
                            DART_PRIVATE_PUBSPEC,
                            library,
                            DART_PRIVATE_USE,
                            DART_PRIVATE_QUIET,
                            DART_PRIVATE_EXTRA,
                        ]
                    ),
                    "{kind} {fresh}"
                );
            }
        }
    }

    /// W4-DART-02: a marker still current over a row that cannot be read
    /// rebuilds the rows and re-resolves every Dart file in a sync with
    /// nothing changed; a rebuild stopping once the old rows are purged and
    /// one is written back leaves the marker away, so the next sync finishes
    /// it.
    #[test]
    fn a_dart_library_row_that_cannot_be_read_is_rebuilt_even_after_a_rebuild_stops_partway() {
        let version = Some(crate::dart_libraries::VERSION.to_string());
        let dir = TestDir::new("dart-libraries-unreadable");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [DART_UTIL, DART_LIB_IMPORTING, DART_PIECE, DART_SPARE];
        write_files(dir.path(), &[DART_PUBSPEC]);
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let rows = dart_library_rows(&db);
        let expected = edge_projection(&db);
        Store::open(&db)
            .unwrap()
            .set_project_metadata(
                &codegraph_resolve::dart_libraries::library_row_key(DART_PIECE.0),
                "{not a row",
            )
            .unwrap();
        FAIL_AFTER_DART_LIBRARY_ROW_PURGE.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, Vec::<&str>::new());
        FAIL_AFTER_DART_LIBRARY_ROW_PURGE.with(|fail| fail.set(false));
        assert!(
            failed.is_err(),
            "the injected failure must stop the rebuild"
        );
        assert_eq!(
            dart_library_marker(&db),
            None,
            "the rebuild withdrew the marker first"
        );
        assert_eq!(
            dart_library_rows(&db).len(),
            1,
            "{:#?}",
            dart_library_rows(&db)
        );
        let dropped = Store::open(&db)
            .unwrap()
            .connection()
            .execute(
                "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                 WHERE file_path = 'lib/util.dart' AND name = 'helper')",
                [],
            )
            .unwrap();
        assert_eq!(dropped, 1, "the call edge a later loss takes");
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(dart_library_marker(&db), version);
        assert_eq!(dart_library_rows(&db), rows);
        assert_eq!(edge_projection(&db), expected);
    }

    fn go_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::go_heads::VERSION_KEY)
            .unwrap()
    }

    fn go_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(codegraph_resolve::go_packages::HEAD_ROW_KEY_PREFIX)
            .unwrap()
    }

    const GO_MOD: (&str, &str) = ("go.mod", "module example.com/app\n\ngo 1.22\n");
    const GO_BASE: (&str, &str) = (
        "h/base.go",
        "package h\n\ntype BaseAPI struct{}\n\nfunc (b *BaseAPI) SendError() {}\n\ntype OtherAPI struct{}\n\nfunc (o *OtherAPI) SendError() {}\n",
    );
    const GO_SERVER_BASE: (&str, &str) = (
        "h/server.go",
        "package h\n\ntype server struct {\n\tBaseAPI\n}\n",
    );
    const GO_SERVER_OTHER: (&str, &str) = (
        "h/server.go",
        "package h\n\ntype server struct {\n\tOtherAPI\n}\n",
    );
    const GO_RUN: (&str, &str) = (
        "h/run.go",
        "package h\n\nfunc (s *server) Run() {\n\ts.SendError()\n}\n",
    );
    const GO_SPARE: (&str, &str) = ("h/spare.go", "package h\n\ntype spare struct{}\n");
    const GO_SPARE_EDITED: (&str, &str) = (
        "h/spare.go",
        "package h\n\ntype spare struct {\n\tcount int\n}\n",
    );

    /// The Go lane reads its marker before a sync's first change withdraws
    /// it: an ordinary edit with the marker current re-reads only the
    /// changed file's head row and leaves every other file's as stored,
    /// where a bootstrap would rebuild them all (memory: a marker read after
    /// the withdrawal bootstraps every sync, and the convergence matrix stays
    /// green).
    #[test]
    fn an_ordinary_go_sync_rebuilds_no_other_files_head_row() {
        let dir = TestDir::new("go-heads-no-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let files = [GO_MOD, GO_BASE, GO_SERVER_BASE, GO_RUN, GO_SPARE];
        write_files(dir.path(), &files);
        sync_changed_paths(dir.path(), &db, files.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(go_marker(&db), Some(crate::go_heads::VERSION.to_string()));
        let planted = codegraph_resolve::go_packages::head_row_key(GO_BASE.0);
        Store::open(&db)
            .unwrap()
            .set_project_metadata(&planted, "{\"entries\":[]}")
            .unwrap();
        write_files(dir.path(), &[GO_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, [GO_SPARE_EDITED.0]).unwrap();
        let rows = go_rows(&db);
        assert!(
            rows.iter()
                .any(|(key, value)| key == &planted && value == "{\"entries\":[]}"),
            "{rows:#?}"
        );
    }

    /// A tree where `owners` types of package `h` gain a method `Describe`
    /// in one new file, beside `files` files of `calls` parked
    /// `nI.Describe()` calls each that no type reaches, and one call through
    /// a parameter of the first type: the steps the method-set retry takes
    /// for the sync that adds the methods, and that call's edges after it.
    fn go_method_set_retry_steps(
        owners: usize,
        files: usize,
        calls: usize,
    ) -> (usize, Vec<String>) {
        let dir = TestDir::new(&format!("go-mset-steps-{owners}"));
        let db = default_db_path(dir.path()).unwrap();
        let mut types = String::from("package h\n");
        let mut methods = String::from("package h\n");
        for owner in 0..owners {
            types.push_str(&format!("\ntype T{owner} struct{{}}\n"));
            methods.push_str(&format!("\nfunc (t *T{owner}) Describe() {{}}\n"));
        }
        let mut written: Vec<(String, String)> = vec![
            (GO_MOD.0.to_string(), GO_MOD.1.to_string()),
            ("h/types.go".to_string(), types),
            (
                "h/use.go".to_string(),
                "package h\n\nfunc Use(t *T0) {\n\tt.Describe()\n}\n".to_string(),
            ),
        ];
        for file in 0..files {
            let mut body = format!("package noise\n\nfunc f{file}() {{\n");
            for _ in 0..calls {
                body.push_str(&format!("\tn{file}.Describe()\n"));
            }
            body.push_str("}\n");
            written.push((format!("noise/n{file}.go"), body));
        }
        let files_ref: Vec<(&str, &str)> = written
            .iter()
            .map(|(path, body)| (path.as_str(), body.as_str()))
            .collect();
        write_files(dir.path(), &files_ref);
        sync_changed_paths(dir.path(), &db, files_ref.iter().map(|(path, _)| *path)).unwrap();
        write_files(dir.path(), &[("h/describe.go", methods.as_str())]);
        crate::go_heads::take_steps();
        sync_changed_paths(dir.path(), &db, ["h/describe.go"]).unwrap();
        let steps = crate::go_heads::take_steps();
        let calls = edge_projection(&db)
            .into_iter()
            .filter(|edge| edge.starts_with("h/use.go:Use -[calls]->"))
            .map(|edge| edge.split(' ').take(3).collect::<Vec<_>>().join(" "))
            .collect();
        (steps, calls)
    }

    /// The method-set retry reads the types that came to declare a method
    /// together, once, so each parked call of its name is tested once: twice
    /// the types for the same 600 calls (more than the name lane's ceiling
    /// of 500) is not twice the steps, and the one call a type reaches
    /// links.
    #[test]
    fn the_go_method_set_retry_tests_each_waiting_call_once_however_many_types_gain_the_method() {
        let (few, few_calls) = go_method_set_retry_steps(6, 20, 30);
        let (many, many_calls) = go_method_set_retry_steps(12, 20, 30);
        eprintln!("method-set retry steps: {few} for 6 types, {many} for 12");
        assert_eq!(
            few_calls,
            ["h/use.go:Use -[calls]-> h/describe.go:T0::Describe"]
        );
        assert_eq!(many_calls, few_calls);
        assert!(few >= 600, "{few} steps for 600 waiting calls");
        assert!(
            many * 4 < few * 5,
            "twice the owners took {many} steps against {few}"
        );
    }

    /// The root-module retry reads the failed references of the modules a
    /// sync adds at the project root by their names alone: with 600 parked
    /// `import config` and 600 parked `import absent`, `config.py` appearing
    /// takes one step for its name and one for each of its rows, none for
    /// `absent`'s, and every importer links the module.
    #[test]
    fn the_python_root_module_retry_reads_only_the_parked_imports_of_its_names() {
        let written: Vec<(String, &str)> = (0..600)
            .flat_map(|index| {
                [
                    (format!("m{index}.py"), "import config\n"),
                    (format!("n{index}.py"), "import absent\n"),
                ]
            })
            .collect();
        let files: Vec<(&str, &str)> = written
            .iter()
            .map(|(path, body)| (path.as_str(), *body))
            .collect();
        let (dir, db) = fully_indexed("python-root-module-retry", &files);
        write_files(dir.path(), &[("config.py", "DEBUG = 1\n")]);
        crate::js_module_retry::take_steps();
        sync_changed_paths(dir.path(), &db, ["config.py"]).unwrap();
        let steps = crate::js_module_retry::take_steps();
        assert!(
            steps <= 1 + 600,
            "{steps} steps for 600 parked imports of `config`"
        );
        let linked = edge_projection(&db)
            .iter()
            .filter(|edge| edge.starts_with('m') && edge.contains(" -[imports]-> config.py:"))
            .count();
        assert_eq!(linked, 600, "{:#?}", edge_projection(&db));
    }

    /// A tree where type `T0` of package `h` gains a method `Describe` in one
    /// new file, beside two files that name `T0` and park `receivers` calls
    /// `vF_I.Describe()` each, every one through a receiver of its own name,
    /// and one call through a parameter of `T0`: the steps the method-set
    /// retry takes for the sync that adds the method, the reads of a file's
    /// waiting calls it makes and the sites it gives.
    fn go_method_set_retry_reads(receivers: usize) -> (usize, usize, usize) {
        let dir = TestDir::new(&format!("go-mset-reads-{receivers}"));
        let db = default_db_path(dir.path()).unwrap();
        let mut written: Vec<(String, String)> = vec![
            (GO_MOD.0.to_string(), GO_MOD.1.to_string()),
            (
                "h/types.go".to_string(),
                "package h\n\ntype T0 struct{}\n".to_string(),
            ),
            (
                "h/use.go".to_string(),
                "package h\n\nfunc Use(t *T0) {\n\tt.Describe()\n}\n".to_string(),
            ),
        ];
        for file in 0..2 {
            let mut body = format!(
                "package noise\n\nimport \"example.com/app/h\"\n\nvar _ h.T0\n\nfunc f{file}() {{\n"
            );
            for receiver in 0..receivers {
                body.push_str(&format!("\tv{file}_{receiver}.Describe()\n"));
            }
            body.push_str("}\n");
            written.push((format!("noise/n{file}.go"), body));
        }
        let files_ref: Vec<(&str, &str)> = written
            .iter()
            .map(|(path, body)| (path.as_str(), body.as_str()))
            .collect();
        write_files(dir.path(), &files_ref);
        sync_changed_paths(dir.path(), &db, files_ref.iter().map(|(path, _)| *path)).unwrap();
        write_files(
            dir.path(),
            &[("h/describe.go", "package h\n\nfunc (t *T0) Describe() {}\n")],
        );
        crate::go_heads::take_steps();
        crate::go_heads::take_row_reads();
        crate::go_heads::take_waiting_sites();
        sync_changed_paths(dir.path(), &db, ["h/describe.go"]).unwrap();
        (
            crate::go_heads::take_steps(),
            crate::go_heads::take_row_reads(),
            crate::go_heads::take_waiting_sites(),
        )
    }

    /// The method-set retry reads a file's waiting calls once, for all the
    /// names it decides call by call: two files of calls through receivers
    /// of as many names, all retried as their files name the type, take one
    /// read each beside the parameter call's file, however many names they
    /// hold, and twice the calls take about twice the steps.
    #[test]
    fn the_go_method_set_retry_reads_a_files_waiting_calls_once_however_many_names_they_have() {
        let (steps, reads, sites) = go_method_set_retry_reads(150);
        let (steps_twice, reads_twice, sites_twice) = go_method_set_retry_reads(300);
        eprintln!(
            "method-set retry: {steps} steps, {reads} reads for 150 names a file; \
             {steps_twice} steps, {reads_twice} reads for 300"
        );
        assert_eq!(sites, 2 * 150 + 1);
        assert_eq!(sites_twice, 2 * 300 + 1);
        assert_eq!(reads, 3, "{reads} reads of 3 files' waiting calls");
        assert_eq!(
            reads_twice, 3,
            "{reads_twice} reads of 3 files' waiting calls"
        );
        assert!(steps >= 300, "{steps} steps for 300 waiting calls");
        assert!(
            steps_twice * 10 <= steps * 21,
            "twice the calls took {steps_twice} steps against {steps}"
        );
    }

    /// A call written through an import of a package from outside the
    /// project (testify's `assert.Equal`) never reaches a project method,
    /// so the method-set retry leaves every one of them parked, however
    /// many there are and though their file names the type that gains the
    /// method; the call through a parameter of that type is retried and
    /// links.
    #[test]
    fn the_go_method_set_retry_leaves_calls_through_an_outside_package_parked() {
        let dir = TestDir::new("go-mset-outside");
        let db = default_db_path(dir.path()).unwrap();
        let mut test_file = String::from(
            "package m\n\nimport (\n\t\"testing\"\n\n\t\"github.com/stretchr/testify/assert\"\n)\n\nfunc TestUser(t *testing.T) {\n\tvar u UserInfo\n\t_ = u\n",
        );
        for _ in 0..600 {
            test_file.push_str("\tassert.Equal(t, 1, 1)\n");
        }
        test_file.push_str("}\n");
        let files = [
            GO_MOD,
            ("m/user.go", "package m\n\ntype UserInfo struct{}\n"),
            (
                "m/check.go",
                "package m\n\nfunc check(u *UserInfo) {\n\tu.Equal(1)\n}\n",
            ),
            ("m/user_test.go", test_file.as_str()),
        ];
        write_files(dir.path(), &files);
        sync_changed_paths(dir.path(), &db, files.iter().map(|(path, _)| *path)).unwrap();
        write_files(
            dir.path(),
            &[(
                "m/equal.go",
                "package m\n\nfunc (u UserInfo) Equal(v any) bool { return false }\n",
            )],
        );
        crate::go_heads::take_waiting_sites();
        sync_changed_paths(dir.path(), &db, ["m/equal.go"]).unwrap();
        assert_eq!(crate::go_heads::take_waiting_sites(), 1);
        let edges = edge_projection(&db);
        assert!(
            edges
                .iter()
                .any(|edge| edge
                    .starts_with("m/check.go:check -[calls]-> m/equal.go:UserInfo::Equal")),
            "{edges:#?}"
        );
        assert!(
            !edges
                .iter()
                .any(|edge| edge.starts_with("m/user_test.go:TestUser -[calls]-> m/equal.go")),
            "{edges:#?}"
        );
    }

    /// W4-GO-01: a sync failing after its mutations leaves the Go marker
    /// away, so the next sync, with nothing changed or with an unrelated
    /// change, re-resolves every Go file and rebuilds the rows: the call a
    /// changed embedding moves ends where a fresh index puts it.
    #[test]
    fn a_go_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let to_other = |db: &Path| {
            edge_projection(db)
                .iter()
                .any(|edge| edge.contains("server::Run -[calls]-> h/base.go:OtherAPI::SendError"))
        };
        for unrelated in [false, true] {
            let dir = TestDir::new(if unrelated {
                "go-heads-fail-unrelated"
            } else {
                "go-heads-fail"
            });
            let db = default_db_path(dir.path()).unwrap();
            let initial = [GO_MOD, GO_BASE, GO_SERVER_BASE, GO_RUN, GO_SPARE];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            assert_eq!(go_marker(&db), Some(crate::go_heads::VERSION.to_string()));
            assert!(!to_other(&db), "{:#?}", edge_projection(&db));

            write_files(dir.path(), &[GO_SERVER_OTHER]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, [GO_SERVER_OTHER.0]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(go_marker(&db), None, "a failed sync leaves the marker away");

            let spare = if unrelated {
                write_files(dir.path(), &[GO_SPARE_EDITED]);
                sync_changed_paths(dir.path(), &db, [GO_SPARE.0]).unwrap();
                GO_SPARE_EDITED
            } else {
                sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
                GO_SPARE
            };
            assert_eq!(go_marker(&db), Some(crate::go_heads::VERSION.to_string()));
            let fresh = [GO_MOD, GO_BASE, GO_SERVER_OTHER, GO_RUN, spare];
            let name = if unrelated {
                "go-heads-fresh-unrelated"
            } else {
                "go-heads-fresh"
            };
            assert_eq!(edge_projection(&db), fresh_edges(name, &fresh));
            assert!(to_other(&db), "{:#?}", edge_projection(&db));
        }
    }

    const RS_MANIFEST: (&str, &str) = (
        "Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    );
    const RS_LIB: (&str, &str) = (
        "src/lib.rs",
        "mod widget;\nmod alias;\nmod run;\nmod spare;\n",
    );
    const RS_WIDGET: (&str, &str) = (
        "src/widget.rs",
        "pub struct Widget;\n\nimpl Widget {\n    pub fn fresh() -> Self {\n        Widget\n    }\n}\n",
    );
    const RS_NO_ALIAS: (&str, &str) = ("src/alias.rs", "pub fn unrelated() {}\n");
    const RS_ALIAS: (&str, &str) = (
        "src/alias.rs",
        "pub type WidgetRef = crate::widget::Widget;\n\npub fn unrelated() {}\n",
    );
    const RS_RUN: (&str, &str) = (
        "src/run.rs",
        "use crate::alias::WidgetRef;\n\npub fn run() {\n    let _w = WidgetRef::fresh();\n}\n",
    );
    const RS_SPARE: (&str, &str) = ("src/spare.rs", "pub fn spare() {}\n");
    const RS_SPARE_EDITED: (&str, &str) = ("src/spare.rs", "pub fn spare() -> u8 {\n    1\n}\n");

    fn rust_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::rust_receivers::VERSION_KEY)
            .unwrap()
    }

    /// W4-RS-03: a sync that fails after the receiver lane re-parked the
    /// references written through a type that came leaves the marker away,
    /// and the next sync — with nothing or something unrelated changed —
    /// re-resolves every Rust file to what a fresh index holds.
    #[test]
    fn a_rust_sync_failing_after_its_mutations_leaves_the_next_one_to_reconcile() {
        let to_fresh = |db: &Path| {
            edge_projection(db)
                .iter()
                .any(|edge| edge.contains("run -[calls]-> src/widget.rs:Widget::fresh"))
        };
        for unrelated in [false, true] {
            let dir = TestDir::new(if unrelated {
                "rust-receivers-fail-unrelated"
            } else {
                "rust-receivers-fail"
            });
            let db = default_db_path(dir.path()).unwrap();
            let initial = [
                RS_MANIFEST,
                RS_LIB,
                RS_WIDGET,
                RS_NO_ALIAS,
                RS_RUN,
                RS_SPARE,
            ];
            write_files(dir.path(), &initial);
            sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
            assert_eq!(
                rust_marker(&db),
                Some(crate::rust_receivers::VERSION.to_string())
            );
            assert!(!to_fresh(&db), "{:#?}", edge_projection(&db));

            write_files(dir.path(), &[RS_ALIAS]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, [RS_ALIAS.0]);
            FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                rust_marker(&db),
                None,
                "a failed sync leaves the marker away"
            );

            let spare = if unrelated {
                write_files(dir.path(), &[RS_SPARE_EDITED]);
                sync_changed_paths(dir.path(), &db, [RS_SPARE.0]).unwrap();
                RS_SPARE_EDITED
            } else {
                sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
                RS_SPARE
            };
            assert_eq!(
                rust_marker(&db),
                Some(crate::rust_receivers::VERSION.to_string())
            );
            let fresh = [RS_MANIFEST, RS_LIB, RS_WIDGET, RS_ALIAS, RS_RUN, spare];
            let name = if unrelated {
                "rust-receivers-fresh-unrelated"
            } else {
                "rust-receivers-fresh"
            };
            assert_eq!(edge_projection(&db), fresh_edges(name, &fresh));
            assert!(to_fresh(&db), "{:#?}", edge_projection(&db));
        }
    }

    /// W4-RS-03: an index whose Rust marker alone is gone (the other markers
    /// written back) has every Rust file re-resolved by its next sync, even
    /// one with nothing changed.
    #[test]
    fn an_index_without_only_the_rust_marker_reresolves_with_nothing_changed() {
        let version = Some(crate::rust_receivers::VERSION.to_string());
        let dir = TestDir::new("rust-receivers-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [RS_MANIFEST, RS_LIB, RS_WIDGET, RS_ALIAS, RS_RUN, RS_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(rust_marker(&db), version);
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE qualified_name = 'Widget::fresh')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge an older sync lost");
            store
                .delete_project_metadata(crate::rust_receivers::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        assert_eq!(
            go_marker(&db),
            Some(crate::go_heads::VERSION.to_string()),
            "the other markers stay"
        );
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(rust_marker(&db), version);
        assert_eq!(edge_projection(&db), expected);
    }

    /// W4-GO-01: an index whose Go marker and rows alone are gone (the other
    /// markers written back) has every Go file re-resolved and every row
    /// rebuilt by its next sync, even one with nothing changed.
    #[test]
    fn an_index_without_only_the_go_marker_rebuilds_its_rows_with_nothing_changed() {
        let version = Some(crate::go_heads::VERSION.to_string());
        let dir = TestDir::new("go-heads-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [GO_MOD, GO_BASE, GO_SERVER_BASE, GO_RUN, GO_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(go_marker(&db), version);
        let rows = go_rows(&db);
        assert!(
            rows.iter().any(|(key, _)| key == "go_heads:h/server.go"),
            "{rows:#?}"
        );
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE qualified_name = 'BaseAPI::SendError')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge an older sync lost");
            store
                .delete_project_metadata_with_prefix(
                    codegraph_resolve::go_packages::HEAD_ROW_KEY_PREFIX,
                )
                .unwrap();
            store
                .delete_project_metadata(crate::go_heads::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        assert_eq!(
            objc_marker(&db),
            Some(crate::objc_heads::VERSION.to_string()),
            "the other markers stay"
        );
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(go_marker(&db), version);
        assert_eq!(go_rows(&db), rows);
        assert_eq!(edge_projection(&db), expected);
    }

    /// W4-CF-01: an index without the CFML marker or its rows (built before
    /// them) has every CFML file re-resolved and every row rebuilt by its
    /// next sync: the bare call an older sync left without its edge comes
    /// back.
    #[test]
    fn an_index_without_the_cfml_marker_rebuilds_the_component_rows() {
        let version = Some(crate::cfml_heads::VERSION.to_string());
        let dir = TestDir::new("cfml-heads-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            CFML_FIRST,
            CFML_SECOND,
            CFML_MIDDLE_FIRST,
            CFML_HANDLER,
            CFML_SPARE,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(cfml_marker(&db), version);
        let rows = cfml_rows(&db);
        assert!(
            rows.iter()
                .any(|(key, _)| key == "cfml_heads:system/Middle.cfc"),
            "{rows:#?}"
        );
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE qualified_name = 'First::getSetting')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge an older sync lost");
            store
                .delete_project_metadata_with_prefix(
                    codegraph_resolve::cfml_scope::HEAD_ROW_KEY_PREFIX,
                )
                .unwrap();
            store
                .delete_project_metadata(crate::cfml_heads::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        write_files(dir.path(), &[CFML_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, ["system/Spare.cfc"]).unwrap();
        assert_eq!(cfml_marker(&db), version);
        let mut rebuilt = cfml_rows(&db);
        let mut wanted = rows;
        // The edited file's row is its new one.
        rebuilt.retain(|(key, _)| key != "cfml_heads:system/Spare.cfc");
        wanted.retain(|(key, _)| key != "cfml_heads:system/Spare.cfc");
        assert_eq!(rebuilt, wanted);
        assert_eq!(edge_projection(&db), expected);
    }

    const SOL_CONTEXT: (&str, &str) = (
        "contracts/utils/Context.sol",
        "pragma solidity ^0.8.20;\n\nabstract contract Context {\n    function _msgSender() internal view virtual returns (address) {\n        return msg.sender;\n    }\n}\n",
    );
    const SOL_OVERRIDE: (&str, &str) = (
        "contracts/metatx/ERC2771Context.sol",
        "pragma solidity ^0.8.20;\n\nimport {Context} from \"../utils/Context.sol\";\n\nabstract contract ERC2771Context is Context {\n    function _msgSender() internal view virtual override returns (address) {\n        return msg.sender;\n    }\n}\n",
    );
    const SOL_MIDDLE: (&str, &str) = (
        "contracts/Middle.sol",
        "pragma solidity ^0.8.20;\n\nimport \"./utils/Context.sol\";\n\nabstract contract Middle is Context {}\n",
    );
    const SOL_GOVERNOR: (&str, &str) = (
        "contracts/governance/Governor.sol",
        "pragma solidity ^0.8.20;\n\nimport \"../Middle.sol\";\n\nabstract contract Governor is Middle {\n    function castVote() public returns (address) {\n        return _msgSender();\n    }\n}\n",
    );
    const SOL_SPARE: (&str, &str) = (
        "contracts/Spare.sol",
        "pragma solidity ^0.8.20;\n\ncontract Spare {}\n",
    );
    const SOL_SPARE_EDITED: (&str, &str) = (
        "contracts/Spare.sol",
        "pragma solidity ^0.8.20;\n\ncontract Spare {\n    uint256 internal count;\n}\n",
    );

    fn solidity_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(codegraph_resolve::solidity_scope::HEAD_ROW_KEY_PREFIX)
            .unwrap()
    }

    /// W4-SOL-01: an index without the Solidity marker (built before it, or
    /// left by a failed sync) has every Solidity file re-resolved by its next
    /// sync and its head rows rebuilt: a bare call an older index linked
    /// wrongly from an unchanged contract ends where a fresh index puts it.
    #[test]
    fn an_index_without_the_solidity_marker_rebuilds_the_head_rows() {
        let version = Some(crate::solidity_heads::VERSION.to_string());
        let dir = TestDir::new("solidity-heads-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            SOL_CONTEXT,
            SOL_OVERRIDE,
            SOL_MIDDLE,
            SOL_GOVERNOR,
            SOL_SPARE,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let marker = || {
            Store::open(&db)
                .unwrap()
                .get_project_metadata(crate::solidity_heads::VERSION_KEY)
                .unwrap()
        };
        assert_eq!(marker(), version);
        let rows = solidity_rows(&db);
        assert!(
            rows.iter()
                .any(|(key, _)| key == "solidity_heads:contracts/Middle.sol"),
            "{rows:#?}"
        );
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let moved = store
                .connection()
                .execute(
                    "UPDATE edges SET target = (SELECT id FROM nodes WHERE qualified_name = \
                     'ERC2771Context::_msgSender') WHERE kind = 'calls' AND target = (SELECT id \
                     FROM nodes WHERE qualified_name = 'Context::_msgSender')",
                    [],
                )
                .unwrap();
            assert_eq!(moved, 1, "the call edge an older index linked elsewhere");
            store
                .delete_project_metadata_with_prefix(
                    codegraph_resolve::solidity_scope::HEAD_ROW_KEY_PREFIX,
                )
                .unwrap();
            store
                .delete_project_metadata(crate::solidity_heads::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        write_files(dir.path(), &[SOL_SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, ["contracts/Spare.sol"]).unwrap();
        assert_eq!(marker(), version);
        let mut rebuilt = solidity_rows(&db);
        let mut wanted = rows;
        // The edited file's row is its new one.
        rebuilt.retain(|(key, _)| key != "solidity_heads:contracts/Spare.sol");
        wanted.retain(|(key, _)| key != "solidity_heads:contracts/Spare.sol");
        assert_eq!(rebuilt, wanted);
        assert_eq!(edge_projection(&db), expected);
    }

    const LIQ_LAYOUT: (&str, &str) = (
        "layout/theme.liquid",
        "{% section 'main-product' %}{{ content_for_layout }}\n",
    );
    const LIQ_SECTION: (&str, &str) = (
        "sections/main-product.liquid",
        "<div>{{ product.title }}</div>\n",
    );
    const LIQ_TEMPLATE: (&str, &str) = (
        "templates/product.json",
        "{\"sections\":{\"main\":{\"type\":\"main-product\"}},\"order\":[\"main\"]}",
    );
    const LIQ_SPARE: (&str, &str) = ("src/spare.ts", "export const spare = 1;\n");

    fn stored_paths(db: &Path) -> Vec<String> {
        Store::open(db)
            .unwrap()
            .all_files()
            .unwrap()
            .into_iter()
            .map(|file| file.path)
            .collect()
    }

    /// W4-LIQ-01: an index without the Shopify theme marker (left by a
    /// failed sync, which withdraws it first) has its next sync hand every
    /// indexed JSON template to the per-path pass: one that no theme holds
    /// any more leaves though the row never recorded its theme, and the row
    /// and the marker are written again.
    #[test]
    fn an_index_without_the_shopify_marker_rechecks_every_json_template() {
        let version = Some(crate::shopify_themes::VERSION.to_string());
        let dir = TestDir::new("shopify-themes-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [LIQ_LAYOUT, LIQ_SECTION, LIQ_TEMPLATE, LIQ_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let metadata = |key: &str| Store::open(&db).unwrap().get_project_metadata(key).unwrap();
        assert_eq!(metadata(crate::shopify_themes::VERSION_KEY), version);
        assert_eq!(
            metadata(crate::shopify_themes::ROW_KEY).as_deref(),
            Some("[\"\"]")
        );
        assert!(
            stored_paths(&db).contains(&LIQ_TEMPLATE.0.to_string()),
            "{:?}",
            stored_paths(&db)
        );
        {
            let store = Store::open(&db).unwrap();
            store
                .delete_project_metadata(crate::shopify_themes::ROW_KEY)
                .unwrap();
            store
                .delete_project_metadata(crate::shopify_themes::VERSION_KEY)
                .unwrap();
        }
        fs::remove_file(dir.path().join(LIQ_LAYOUT.0)).unwrap();
        sync_changed_paths(dir.path(), &db, [LIQ_LAYOUT.0]).unwrap();
        assert_eq!(metadata(crate::shopify_themes::VERSION_KEY), version);
        assert_eq!(
            metadata(crate::shopify_themes::ROW_KEY).as_deref(),
            Some("[]")
        );
        assert_eq!(
            stored_paths(&db),
            [LIQ_SECTION.0, LIQ_SPARE.0],
            "a JSON template no theme holds leaves"
        );
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "shopify-themes-bootstrap-fresh",
                &[LIQ_SECTION, LIQ_TEMPLATE, LIQ_SPARE]
            )
        );
    }

    /// W4-LIQ-01: a sync that stops after the theme lane found a theme come
    /// or go, before the per-path pass stored or dropped any of its JSON,
    /// leaves the moved roots recorded: the next sync with nothing changed,
    /// or with an unrelated change, takes them up, though no indexed file
    /// points at the theme (one of JSON templates only), with the marker in
    /// place or withdrawn by the stopped sync's first change.
    #[test]
    fn a_sync_stopped_before_a_shopify_themes_json_moved_leaves_it_to_the_next() {
        const TEMPLATE: (&str, &str) = (
            "shop/templates/index.json",
            "{\"sections\":{\"main\":{\"type\":\"main\"}},\"order\":[\"main\"]}",
        );
        const SCHEMA: (&str, &str) = ("shop/config/settings_schema.json", "[]");
        const SPARE_EDITED: (&str, &str) = ("src/spare.ts", "export const spare = 2;\n");
        let version = Some(crate::shopify_themes::VERSION.to_string());
        let dir = TestDir::new("shopify-themes-pending");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [TEMPLATE, LIQ_SPARE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(
            stored_paths(&db),
            [LIQ_SPARE.0],
            "no theme holds the JSON yet"
        );
        let metadata = |key: &str| Store::open(&db).unwrap().get_project_metadata(key).unwrap();
        let fail_once = |paths: &[&str]| {
            FAIL_AFTER_SHOPIFY_REFRESH.with(|fail| fail.set(true));
            let failed = sync_changed_paths(dir.path(), &db, paths.iter().copied());
            FAIL_AFTER_SHOPIFY_REFRESH.with(|fail| fail.set(false));
            assert!(failed.is_err(), "the injected failure must stop the sync");
            assert_eq!(
                metadata(crate::shopify_themes::PENDING_KEY).as_deref(),
                Some("[\"shop\"]")
            );
        };

        // The schema comes and the sync stops; one with nothing changed
        // takes the theme's JSON in.
        write_files(dir.path(), &[SCHEMA]);
        fail_once(&[SCHEMA.0]);
        assert_eq!(stored_paths(&db), [LIQ_SPARE.0]);
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(stored_paths(&db), [TEMPLATE.0, LIQ_SPARE.0]);
        assert_eq!(metadata(crate::shopify_themes::PENDING_KEY), None);
        assert_eq!(
            metadata(crate::shopify_themes::ROW_KEY).as_deref(),
            Some("[\"shop\"]")
        );

        // The schema goes and the sync stops; an unrelated change takes the
        // JSON out.
        fs::remove_file(dir.path().join(SCHEMA.0)).unwrap();
        fail_once(&[SCHEMA.0]);
        write_files(dir.path(), &[SPARE_EDITED]);
        sync_changed_paths(dir.path(), &db, [LIQ_SPARE.0]).unwrap();
        assert_eq!(stored_paths(&db), [LIQ_SPARE.0]);
        assert_eq!(metadata(crate::shopify_themes::PENDING_KEY), None);

        // It comes again and the sync stops with the marker withdrawn, as its
        // first change would; one with nothing changed takes the JSON in.
        write_files(dir.path(), &[SCHEMA]);
        fail_once(&[SCHEMA.0]);
        Store::open(&db)
            .unwrap()
            .delete_project_metadata(crate::shopify_themes::VERSION_KEY)
            .unwrap();
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(stored_paths(&db), [TEMPLATE.0, LIQ_SPARE.0]);
        assert_eq!(metadata(crate::shopify_themes::VERSION_KEY), version);
        assert_eq!(metadata(crate::shopify_themes::PENDING_KEY), None);
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "shopify-themes-pending-fresh",
                &[TEMPLATE, SCHEMA, SPARE_EDITED]
            )
        );
    }

    /// W4-CPP-04: an index without the C/C++ marker (built before it, or
    /// left by a failed sync) has every C/C++ file re-resolved by its next
    /// sync: a stale call edge from an unchanged file is corrected.
    #[test]
    fn an_index_without_the_cpp_marker_re_resolves_every_cpp_file() {
        let version = Some(crate::cpp_dependents::VERSION.to_string());
        let dir = TestDir::new("cpp-surface-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [CPP_LISTS, CPP_TO_SKIP, CPP_USE, CPP_OTHER];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let moved = store
                .connection()
                .execute(
                    "UPDATE edges SET target = (SELECT id FROM nodes WHERE qualified_name = \
                     'leveldb::OtherList::Insert') WHERE kind = 'calls' AND target = (SELECT id \
                     FROM nodes WHERE qualified_name = 'leveldb::SkipList::Insert')",
                    [],
                )
                .unwrap();
            assert_eq!(moved, 1, "the call edge to make stale");
            store
                .delete_project_metadata(crate::cpp_dependents::VERSION_KEY)
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        write_files(dir.path(), &[CPP_OTHER_EDITED]);
        sync_changed_paths(dir.path(), &db, ["db/other.cc"]).unwrap();
        assert_eq!(cpp_marker(&db), version);
        assert_eq!(edge_projection(&db), expected);
    }

    const NS_CONFIG: (&str, &str) = (
        "include/lib/config.h",
        "#pragma once\n#define LIB_BEGIN namespace lib {\n#define LIB_END }\n",
    );
    const NS_RUN: (&str, &str) = (
        "include/lib/run.h",
        "#pragma once\n#include \"lib/config.h\"\nLIB_BEGIN\ninline int run() { return 0; }\nLIB_END\n",
    );
    const NS_MAIN: (&str, &str) = (
        "src/main.cc",
        "#include \"lib/run.h\"\nint main() { return lib::run(); }\n",
    );

    fn namespace_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(codegraph_resolve::cpp_namespaces::ROW_KEY_PREFIX)
            .unwrap()
    }

    /// W4-CPP-07: an index whose C/C++ marker is version 1, built before the
    /// namespace rows existed, has them rebuilt by its next sync, which
    /// re-resolves every C/C++ file and writes version 2: the call through
    /// a macro-opened namespace an older sync left without its edge comes
    /// back.
    #[test]
    fn a_version_one_cpp_marker_rebuilds_the_namespace_rows() {
        let version = Some(crate::cpp_dependents::VERSION.to_string());
        let dir = TestDir::new("cpp-namespace-bootstrap");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [NS_CONFIG, NS_RUN, NS_MAIN, CPP_OTHER];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(cpp_marker(&db), version);
        let rows = namespace_rows(&db);
        assert_eq!(
            rows.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>(),
            [
                "cpp_namespace_surface:include/lib/config.h",
                "cpp_namespace_surface:include/lib/run.h",
            ]
        );
        let expected = edge_projection(&db);
        {
            let store = Store::open(&db).unwrap();
            let dropped = store
                .connection()
                .execute(
                    "DELETE FROM edges WHERE kind = 'calls' AND target = (SELECT id FROM nodes \
                     WHERE name = 'run' AND kind = 'function')",
                    [],
                )
                .unwrap();
            assert_eq!(dropped, 1, "the call edge an older sync lost");
            store
                .delete_project_metadata_with_prefix(
                    codegraph_resolve::cpp_namespaces::ROW_KEY_PREFIX,
                )
                .unwrap();
            store
                .set_project_metadata(crate::cpp_dependents::VERSION_KEY, "1")
                .unwrap();
        }
        assert_ne!(edge_projection(&db), expected);
        write_files(dir.path(), &[CPP_OTHER_EDITED]);
        sync_changed_paths(dir.path(), &db, ["db/other.cc"]).unwrap();
        assert_eq!(cpp_marker(&db), version);
        assert_eq!(namespace_rows(&db), rows);
        assert_eq!(edge_projection(&db), expected);
    }

    /// W4-CPP-04: a header edit that leaves its type surface alone (a
    /// method's body) touches no name, so no file's text is read; an alias
    /// retargeted touches its name.
    #[test]
    fn only_a_changed_type_surface_touches_names() {
        let last = || crate::cpp_dependents::tests::LAST_NAMES.with(|last| last.borrow().clone());
        let dir = TestDir::new("cpp-surface-names");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [CPP_LISTS, CPP_TO_SKIP, CPP_USE];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();

        write_files(dir.path(), &[CPP_LISTS_BODY_EDIT]);
        sync_changed_paths(dir.path(), &db, ["db/lists.hpp"]).unwrap();
        assert_eq!(last(), Some(Vec::new()));

        write_files(dir.path(), &[CPP_TO_OTHER]);
        sync_changed_paths(dir.path(), &db, ["db/aliases.hpp"]).unwrap();
        assert_eq!(last(), Some(vec!["Table".to_string()]));
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "cpp-surface-names-fresh",
                &[CPP_LISTS_BODY_EDIT, CPP_TO_OTHER, CPP_USE]
            )
        );
    }

    /// What a sync's C/C++ lanes did on one shape: the steps their tests
    /// count and the bytes they keep ([`crate::cpp_dependents::tests::take_steps`],
    /// [`crate::cpp_dependents::tests::take_kept`]), the kept bytes alone, the
    /// bytes the gained-method lane held of its classes' files and its keys
    /// ([`crate::cpp_dependents::tests::take_gained_held`]), the bytes the
    /// declared-type lane's file-level test held of where its texts write the
    /// tested names ([`crate::cpp_dependents::tests::take_declared_held`]), what their work
    /// budget recorded, `(work, read, limit, the lane that passed it)` (none in a
    /// build without one), what the index holds of the shape (each file's bytes and nodes,
    /// every edge and waiting reference), its largest file, and whether the
    /// synced edges are a fresh index's.
    struct LaneRun {
        counted: u64,
        kept: u64,
        held: u64,
        text_held: u64,
        budget: Option<(u64, u64, u64, u32)>,
        input: u64,
        largest: u64,
        converges: bool,
    }

    /// The work the C/C++ lanes may do for each byte, node or reference they
    /// read, and besides.
    const LANE_WORK_PER_INPUT: u64 = 64;
    const LANE_WORK_FLOOR: u64 = 1 << 20;

    type Files = Vec<(String, String)>;

    /// The sizes of the shapes the lanes stop at their budget on: the
    /// smallest each takes more steps at than the limit of what its index
    /// holds, without a budget.
    const LANE_SIZES: [usize; 7] = [2000, 250, 1000, 1000, 125, 250, 1000];

    /// Indexes `before`, then makes each edit of `edits` in turn (a file
    /// written, or removed for `None`) and syncs the paths it names: what the
    /// lanes did in each sync.
    fn lane_runs(
        name: &str,
        before: &Files,
        edits: &[Vec<(String, Option<String>)>],
    ) -> Vec<LaneRun> {
        let dir = TestDir::new(name);
        let db = default_db_path(dir.path()).unwrap();
        let mut tree: BTreeMap<String, String> = before.iter().cloned().collect();
        fn as_strs(files: &[(String, String)]) -> Vec<(&str, &str)> {
            files
                .iter()
                .map(|(path, text)| (path.as_str(), text.as_str()))
                .collect()
        }
        write_files(dir.path(), &as_strs(before));
        sync_changed_paths(
            dir.path(),
            &db,
            before.iter().map(|(path, _)| path.as_str()),
        )
        .unwrap();
        let mut runs = Vec::new();
        for (at, edit) in edits.iter().enumerate() {
            crate::cpp_dependents::tests::take_steps();
            crate::cpp_dependents::tests::take_kept();
            crate::cpp_dependents::tests::take_gained_held();
            crate::cpp_dependents::tests::take_declared_held();
            crate::cpp_dependents::tests::LAST_BUDGET.with(|last| last.set(None));
            for (path, text) in edit {
                match text {
                    Some(text) => {
                        write_files(dir.path(), &[(path.as_str(), text.as_str())]);
                        tree.insert(path.clone(), text.clone());
                    }
                    None => {
                        fs::remove_file(dir.path().join(path)).unwrap();
                        tree.remove(path);
                    }
                }
            }
            sync_changed_paths(dir.path(), &db, edit.iter().map(|(path, _)| path.as_str()))
                .unwrap();
            let kept = u64::try_from(crate::cpp_dependents::tests::take_kept()).unwrap();
            let counted = u64::try_from(crate::cpp_dependents::tests::take_steps()).unwrap() + kept;
            let gained_held =
                u64::try_from(crate::cpp_dependents::tests::take_gained_held()).unwrap();
            let text_held =
                u64::try_from(crate::cpp_dependents::tests::take_declared_held()).unwrap();
            let budget = crate::cpp_dependents::tests::LAST_BUDGET.with(std::cell::Cell::get);
            let store = Store::open(&db).unwrap();
            let files = store.all_files().unwrap();
            let held = |count: i64| u64::try_from(count.max(0)).unwrap();
            let input = files
                .iter()
                .map(|file| held(file.size) + held(file.node_count))
                .sum::<u64>()
                + held(store.counts().unwrap().edge_count)
                + held(store.unresolved_refs_count().unwrap());
            let largest = files.iter().map(|file| held(file.size)).max().unwrap_or(0);
            drop(store);
            let after: Files = tree
                .iter()
                .map(|(path, text)| (path.clone(), text.clone()))
                .collect();
            let converges = edge_projection(&db)
                == fresh_edges(&format!("{name}-fresh-{at}"), &as_strs(&after));
            runs.push(LaneRun {
                counted,
                kept,
                held: gained_held,
                text_held,
                budget,
                input,
                largest,
                converges,
            });
        }
        runs
    }

    /// [`lane_runs`] of one edit writing `edit`.
    fn lane_run(name: &str, before: &Files, edit: &Files) -> LaneRun {
        let edit = edit
            .iter()
            .map(|(path, text)| (path.clone(), Some(text.clone())))
            .collect();
        lane_runs(name, before, &[edit]).remove(0)
    }

    /// That the lanes' work stayed within their budget: past its limit by one
    /// charge at most (a text's bytes), the limit [`LANE_WORK_PER_INPUT`]
    /// times what they read and [`LANE_WORK_FLOOR`], and what they read no
    /// more than four times what the index holds. A build with no budget
    /// records none: what its tests count is held to the limit of what the
    /// index holds.
    #[track_caller]
    fn assert_lanes_within_budget(name: &str, run: &LaneRun) {
        let (work, read, limit, _) = run.budget.unwrap_or((
            run.counted,
            run.input,
            LANE_WORK_PER_INPUT * run.input + LANE_WORK_FLOOR,
            0,
        ));
        assert!(
            work >= run.counted,
            "{name}: the budget counted {work}, less than the {} steps and bytes kept",
            run.counted
        );
        assert!(
            read <= 4 * run.input,
            "{name}: the lanes read {read} of an index holding {}",
            run.input
        );
        assert!(
            limit <= LANE_WORK_PER_INPUT * read + LANE_WORK_FLOOR,
            "{name}: a limit of {limit} for {read} read"
        );
        assert!(
            work <= limit + run.largest,
            "{name}: {work} of work ({} steps and bytes kept) past the limit {limit} for {read} \
             read (the index holds {})",
            run.counted,
            run.input
        );
    }

    /// [`assert_lanes_within_budget`], the lanes stopping at the limit in the
    /// lane `lane` (1: the one telling the files and sites, 2: the one
    /// telling the sites of the declared-type lane's files) and the change's
    /// files going whole, as a fresh index resolves them.
    #[track_caller]
    fn assert_lanes_fell_back_in(name: &str, run: &LaneRun, lane: u32) {
        assert_lanes_within_budget(name, run);
        assert_eq!(
            run.budget.map(|budget| budget.3),
            Some(lane),
            "{name}: the lane that passed the budget"
        );
        assert!(
            run.converges,
            "{name}: the synced edges are not a fresh index's"
        );
    }

    #[track_caller]
    fn assert_lanes_fell_back(name: &str, run: &LaneRun) {
        assert_lanes_fell_back_in(name, run, 1);
    }

    fn files(files: &[(&str, String)]) -> Files {
        files
            .iter()
            .map(|(path, text)| ((*path).to_string(), text.clone()))
            .collect()
    }

    /// `g::C0` gains `M_j`, as do `extra` classes `C_j_t` of each of `sets`
    /// sets; `derived` classes `D_i` derive from `C0` in `d.h`.
    fn gained_sets(sets: usize, extra: usize, derived: usize) -> (Files, Files) {
        let mut before = String::from("namespace g {\nstruct C0 { void N(); };\n");
        let mut after = String::from("namespace g {\nstruct C0 { void N();\n");
        for j in 0..sets {
            after.push_str(&format!("  void M{j:06}() {{}}\n"));
        }
        after.push_str("};\n");
        for j in 0..sets {
            for t in 0..extra {
                before.push_str(&format!("struct C{j:06}_{t} {{ void N(); }};\n"));
                after.push_str(&format!(
                    "struct C{j:06}_{t} {{ void N(); void M{j:06}() {{}} }};\n"
                ));
            }
        }
        before.push_str("}\n");
        after.push_str("}\n");
        let mut d = String::from("#include \"g.h\"\nnamespace g {\n");
        for i in 0..derived {
            d.push_str(&format!("struct D{i:06} : C0 {{}};\n"));
        }
        d.push_str("}\n");
        (
            files(&[
                ("g.h", before),
                ("d.h", d),
                (
                    "walk.cc",
                    "#include \"d.h\"\nvoid Walk() {\n}\n".to_string(),
                ),
            ]),
            files(&[("g.h", after)]),
        )
    }

    fn aliases_writing_many_targets(n: usize) -> (Files, Files) {
        let k = n / 2;
        let mut targets: String = (0..32).map(|w| format!("struct B{w} {{}};\n")).collect();
        for i in 0..k {
            targets.push_str(&format!("namespace a{i:06}{{class Iterator{{}};}}\n"));
        }
        let words: Vec<String> = (0..32).map(|w| format!("B{w}")).collect();
        let aliases: String = (0..(k / 4).max(1))
            .map(|i| format!("typedef Iterator<{}> A{i:06};\n", words.join(",")))
            .collect();
        let before = files(&[
            ("new.h", "// none yet\n".to_string()),
            ("a.h", aliases),
            (
                "walk.cc",
                "#include \"a.h\"\nvoid Walk() {\n}\n".to_string(),
            ),
        ]);
        (before, files(&[("new.h", targets)]))
    }

    /// The C/C++ lanes stop at their work budget, and the files the change
    /// may reach go whole, where telling their references apart costs a
    /// product of two inputs: an alias's owner spelling told for each other
    /// target name the alias writes over every target path it ends.
    #[test]
    fn the_cpp_lanes_stop_at_their_budget_on_aliases_writing_many_target_names() {
        let (before, after) = aliases_writing_many_targets(LANE_SIZES[0]);
        let run = lane_run("cpp-budget-own32", &before, &after);
        assert_lanes_fell_back("aliases writing 32 target names", &run);
    }

    fn sets_of_five(n: usize) -> (Files, Files) {
        gained_sets(n, 4, n)
    }

    /// As above: sets of five classes gaining methods, each sharing a class
    /// many classes derive from.
    #[test]
    fn the_cpp_lanes_stop_at_their_budget_on_sets_of_five_gained_classes() {
        let (before, after) = sets_of_five(LANE_SIZES[1]);
        let run = lane_run("cpp-budget-gshare5", &before, &after);
        assert_lanes_fell_back("sets of five classes", &run);
    }

    fn few_sets_of_five(n: usize) -> (Files, Files) {
        gained_sets((n / 32).max(1), 4, n)
    }

    /// As above: few sets of five, with many classes deriving from the
    /// class they share.
    #[test]
    fn the_cpp_lanes_stop_at_their_budget_on_few_sets_of_five_over_many_derived() {
        let (before, after) = few_sets_of_five(LANE_SIZES[2]);
        let run = lane_run("cpp-budget-gshare5m", &before, &after);
        assert_lanes_fell_back("few sets of five, many derived", &run);
    }

    fn class_sets_reading_one_file(n: usize) -> (Files, Files) {
        let sets = (n / 16).max(1);
        let mut before = String::from("namespace g {\nstruct C0 { void N(); };\n}\n");
        let mut after = String::from("namespace g {\nstruct C0 { void N();\n");
        for j in 0..sets {
            after.push_str(&format!("  void M{j:06}() {{}}\n"));
        }
        after.push_str("};\n}\n");
        for j in 0..sets {
            before.push_str(&format!(
                "namespace h{j:06} {{ struct C {{ void N(); }}; }}\n"
            ));
            after.push_str(&format!(
                "namespace h{j:06} {{ struct C {{ void N(); void M{j:06}() {{}} }}; }}\n"
            ));
        }
        let mut aliases = String::from("#include \"g.h\"\n");
        let mut walk = String::from("#include \"a.h\"\nvoid Walk() {\n");
        for i in 0..n {
            aliases.push_str(&format!("typedef g::C0 A{i:06};\n"));
            walk.push_str(&format!("  A{i:06}* a{i:06} = nullptr;\n"));
        }
        for j in 0..sets {
            walk.push_str(&format!("  a000000->M{j:06}();\n"));
        }
        walk.push_str("}\n");
        let before = files(&[("g.h", before), ("a.h", aliases), ("walk.cc", walk)]);
        (before, files(&[("g.h", after)]))
    }

    /// As above: many class sets reading one file's lines that write a name
    /// their shared closure opens.
    #[test]
    fn the_cpp_lanes_stop_at_their_budget_on_many_class_sets_reading_one_file() {
        let (before, after) = class_sets_reading_one_file(LANE_SIZES[3]);
        let run = lane_run("cpp-budget-sets2", &before, &after);
        assert_lanes_fell_back("class sets reading one file", &run);
    }

    fn sets_joined_loosely(n: usize) -> (Files, Files) {
        let mut before = String::from("namespace g {\nstruct C0 { void N(); };\n");
        let mut after = String::from("namespace g {\nstruct C0 { void N();\n");
        for i in 0..n {
            after.push_str(&format!("  void M{i:06}() {{}}\n"));
        }
        after.push_str("};\n");
        let mut names = String::from("#include \"g.h\"\nnamespace h {\n");
        for i in 0..n {
            before.push_str(&format!("struct C{i:06} : C0 {{ void N(); }};\n"));
            after.push_str(&format!(
                "struct C{i:06} : C0 {{ void N(); void M{i:06}() {{}} }};\n"
            ));
            names.push_str(&format!("struct C{i:06} {{}};\n"));
        }
        before.push_str("}\n");
        after.push_str("}\n");
        let bases: Vec<String> = (0..n).map(|i| format!("h::C{i:06}")).collect();
        names.push_str(&format!("}}\nstruct E : {} {{}};\n", bases.join(", ")));
        for i in 0..n {
            names.push_str(&format!("struct F{i:06} : E {{}};\n"));
        }
        let before = files(&[
            ("g.h", before),
            ("h.h", names),
            (
                "walk.cc",
                "#include \"h.h\"\nvoid Walk() {\n}\n".to_string(),
            ),
        ]);
        (before, files(&[("g.h", after)]))
    }

    /// As above: each set's other class with a namesake whose base joins it
    /// loosely.
    #[test]
    fn the_cpp_lanes_stop_at_their_budget_on_sets_joined_loosely() {
        let (before, after) = sets_joined_loosely(LANE_SIZES[4]);
        let run = lane_run("cpp-budget-gsharel", &before, &after);
        assert_lanes_fell_back("sets joined loosely", &run);
    }

    fn chain_of_gained_classes(n: usize) -> (Files, Files) {
        let mut before = String::from("namespace g {\nstruct C000000 { void N(); };\n");
        let mut after =
            String::from("namespace g {\nstruct C000000 { void N(); void M000000() {} };\n");
        for i in 1..n {
            before.push_str(&format!(
                "struct C{i:06} : C{:06} {{ void N(); }};\n",
                i - 1
            ));
            after.push_str(&format!(
                "struct C{i:06} : C{:06} {{ void N(); void M{i:06}() {{}} }};\n",
                i - 1
            ));
        }
        before.push_str("}\n");
        after.push_str("}\n");
        let before = files(&[
            ("g.h", before),
            (
                "walk.cc",
                "#include \"g.h\"\nvoid Walk() {\n}\n".to_string(),
            ),
        ]);
        (before, files(&[("g.h", after)]))
    }

    /// As above: a chain of classes each gaining its own method.
    #[test]
    fn the_cpp_lanes_stop_at_their_budget_on_a_chain_of_gained_classes() {
        let (before, after) = chain_of_gained_classes(LANE_SIZES[5]);
        let run = lane_run("cpp-budget-gchain", &before, &after);
        assert_lanes_fell_back("a chain of gained classes", &run);
    }

    fn namesakes_each_gaining(n: usize) -> (Files, Files) {
        let k = n / 2;
        let mut before = String::new();
        let mut after = String::new();
        let mut aliases = String::from("#include \"g.h\"\n");
        for i in 0..k {
            before.push_str(&format!(
                "namespace e{i:06} {{\nclass Iterator {{ public: void N(); }};\n}}\n"
            ));
            after.push_str(&format!(
                "namespace e{i:06} {{\nclass Iterator {{ public: void N(); void M{i:06}() {{}} }};\n}}\n"
            ));
            aliases.push_str(&format!("typedef Iterator A{i:06};\n"));
        }
        let before = files(&[
            ("g.h", before),
            ("a.h", aliases),
            (
                "walk.cc",
                "#include \"a.h\"\nvoid Walk() {\n}\n".to_string(),
            ),
        ]);
        (before, files(&[("g.h", after)]))
    }

    /// As above: classes of one name each gaining its own method, with many
    /// aliases of the name.
    #[test]
    fn the_cpp_lanes_stop_at_their_budget_on_namesakes_each_gaining_a_method() {
        let (before, after) = namesakes_each_gaining(LANE_SIZES[6]);
        let run = lane_run("cpp-budget-gnamesakes", &before, &after);
        assert_lanes_fell_back("namesakes each gaining a method", &run);
    }

    /// A chain of classes whose last's base changes: the names lane closes
    /// the class over every class deriving from it by its base's name, in
    /// proportion to the bases, however long the chain. `C_i` derives from
    /// `C_{i+1}`, so the bases in name order reach one more class each time
    /// they are read.
    #[test]
    fn the_cpp_names_lane_closes_a_chain_of_derived_classes_in_proportion_to_its_bases() {
        let counted = |n: usize| {
            let chain = |last: &str| {
                let mut text = String::from("struct BaseA {};\nstruct BaseB {};\n");
                for at in 0..n - 1 {
                    text.push_str(&format!("struct C{at:06} : C{:06} {{}};\n", at + 1));
                }
                text.push_str(&format!("struct C{:06} : {last} {{}};\n", n - 1));
                text
            };
            let before = files(&[
                ("g.h", chain("BaseA")),
                (
                    "walk.cc",
                    "#include \"g.h\"\nvoid Walk() {\n}\n".to_string(),
                ),
            ]);
            let run = lane_run(
                &format!("cpp-budget-classfix-{n}"),
                &before,
                &files(&[("g.h", chain("BaseB"))]),
            );
            assert!(
                run.converges,
                "{n} classes: the synced edges are not a fresh index's"
            );
            run.counted
        };
        let (half, whole) = (counted(500), counted(1_000));
        assert!(
            whole <= half * 5 / 2,
            "{half} steps and bytes kept for a chain of 500 classes, {whole} for 1000"
        );
    }

    /// A header's classes all go and as many others come: the names lane
    /// tells which of the types came and which went in proportion to them,
    /// however many there are. Each `a_i::Iterator` goes and each
    /// `b_i::Iterator` comes, every one of the same name.
    #[test]
    fn the_cpp_names_lane_tells_the_types_that_came_and_went_in_proportion_to_them() {
        let counted = |n: usize| {
            let classes = |space: &str| -> String {
                (0..n)
                    .map(|at| format!("namespace {space}{at:06}{{class Iterator{{}};}}\n"))
                    .collect()
            };
            let before = files(&[
                ("new.h", classes("a")),
                (
                    "walk.cc",
                    "#include \"new.h\"\nvoid Walk() {\n}\n".to_string(),
                ),
            ]);
            let run = lane_run(
                &format!("cpp-budget-types-{n}"),
                &before,
                &files(&[("new.h", classes("b"))]),
            );
            assert_lanes_within_budget(&format!("{n} types going and {n} coming"), &run);
            assert!(
                run.converges,
                "{n} types: the synced edges are not a fresh index's"
            );
            run.counted
        };
        let (half, whole) = (counted(1_000), counted(2_000));
        assert!(
            whole <= half * 5 / 2,
            "{half} steps and bytes kept for 1000 types going and 1000 coming, {whole} for 2000"
        );
    }

    /// Every node, edge, waiting reference and file row of `db` but the
    /// times, each as a line, sorted.
    fn graph_rows(db: &Path) -> Vec<String> {
        let store = Store::open(db).unwrap();
        let mut rows = Vec::new();
        for query in [
            "SELECT 'node ' || id || ' ' || kind || ' ' || qualified_name || ' ' || file_path || ' ' \
             || start_line || ':' || start_column || '-' || end_line || ':' || end_column || ' ' \
             || COALESCE(signature, '') FROM nodes",
            "SELECT 'edge ' || source || ' ' || target || ' ' || kind || ' ' || COALESCE(line, '') \
             || ':' || COALESCE(col, '') || ' ' || COALESCE(metadata, '') || ' ' \
             || COALESCE(provenance, '') FROM edges",
            "SELECT 'ref ' || from_node_id || ' ' || reference_name || ' ' || reference_kind || ' ' \
             || line || ':' || col || ' ' || COALESCE(candidates, '') || ' ' || file_path || ' ' \
             || language || ' ' || COALESCE(reference_subkind, '') FROM unresolved_refs",
            "SELECT 'file ' || path || ' ' || content_hash || ' ' || language || ' ' || size || ' ' \
             || COALESCE(node_count, '') FROM files",
        ] {
            let mut stmt = store.connection().prepare(query).unwrap();
            let found: Vec<String> = stmt
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            rows.extend(found);
        }
        rows.sort_unstable();
        rows
    }

    /// Past their memory watermark the C/C++ lanes stop as they do past
    /// their budget, and the sync gives the graph it gives within it, a
    /// fresh index's: a class comes into `ns::inner` (or goes) whose lack of
    /// `Next` an unchanged `walk.cc` reaches through an alias another header
    /// writes there, past the sync's retry by a name's tail. Each way is
    /// synced with the watermark at nothing, where the lanes stop at the
    /// first reading, and with it off.
    #[test]
    fn the_cpp_lanes_give_the_same_graph_past_their_memory_watermark() {
        use crate::cpp_dependents::budget;
        let mut noise = String::from("def noise():\n");
        for index in 0..600 {
            noise.push_str(&format!("    o{index}.Iterator()\n    p{index}.Next()\n"));
        }
        let inner = "namespace ns {\nnamespace inner {\nclass Iterator {\n public:\n  void Prev() {}\n};\n}  // namespace inner\n}  // namespace ns\n";
        let base = [
            ("glob.h", "class Iterator {\n public:\n  void Next() {}\n};\n".to_string()),
            ("alias.h", "#include \"glob.h\"\nnamespace ns {\nnamespace inner {\ntypedef Iterator It;\n}  // namespace inner\n}  // namespace ns\n".to_string()),
            ("walk.cc", "#include \"alias.h\"\nvoid Walk() {\n  ns::inner::It* it = nullptr;\n  it->Next();\n}\n".to_string()),
            ("noise.py", noise),
        ];
        let reaches = |rows: &[String]| {
            rows.iter()
                .any(|row| row.starts_with("walk.cc:Walk -[calls]-> glob.h:Iterator::Next"))
        };
        for comes in [true, false] {
            let way = if comes { "comes" } else { "goes" };
            let mut before: Vec<(&str, String)> = base.to_vec();
            if !comes {
                before.push(("ns/inner/iter2.h", inner.to_string()));
            }
            let run = |label: &str, mode: Option<budget::Mode>| {
                let dir = TestDir::new(&format!("cpp-watermark-{way}-{label}"));
                let db = default_db_path(dir.path()).unwrap();
                let files: Vec<(&str, &str)> = before
                    .iter()
                    .map(|(path, text)| (*path, text.as_str()))
                    .collect();
                write_files(dir.path(), &files);
                sync_changed_paths(dir.path(), &db, files.iter().map(|(path, _)| *path)).unwrap();
                if comes {
                    write_files(dir.path(), &[("ns/inner/iter2.h", inner)]);
                } else {
                    fs::remove_file(dir.path().join("ns/inner/iter2.h")).unwrap();
                }
                budget::set_mode(mode);
                let synced = sync_changed_paths(dir.path(), &db, ["ns/inner/iter2.h"]);
                budget::set_mode(None);
                synced.unwrap();
                let summary = budget::last().expect("the sync summed up its lanes");
                (graph_rows(&db), edge_projection(&db), summary)
            };
            let (past, past_edges, stopped) = run("past", Some(budget::Mode::Fixed(0)));
            let (within, within_edges, ran) = run("within", None);
            assert!(
                stopped.spent && stopped.by_memory && stopped.spent_in == 1,
                "{way}: the lanes did not stop at a watermark of nothing: {stopped:?}"
            );
            assert!(
                !ran.spent,
                "{way}: the lanes stopped with the watermark off: {ran:?}"
            );
            assert_eq!(
                past, within,
                "{way}: the graphs past and within the watermark differ"
            );
            let mut after: Vec<(&str, String)> = base.to_vec();
            if comes {
                after.push(("ns/inner/iter2.h", inner.to_string()));
            }
            let after: Vec<(&str, &str)> = after
                .iter()
                .map(|(path, text)| (*path, text.as_str()))
                .collect();
            let fresh = fresh_edges(&format!("cpp-watermark-{way}-fresh"), &after);
            assert_eq!(
                past_edges, fresh,
                "{way}: past the watermark the edges are not a fresh index's"
            );
            assert_eq!(
                within_edges, fresh,
                "{way}: within it the edges are not a fresh index's"
            );
            assert_eq!(
                reaches(&fresh),
                !comes,
                "{way}: the walker's call of the global `Next` is not as the change makes it"
            );
        }
    }

    /// A class declared in many files gains many methods: the gained-method
    /// lane keeps the class's files once for all the methods, reads a file
    /// by the class's identity rather than by those files, and counts what it
    /// keeps, so what it holds grows with the methods and the files rather
    /// than with their product. `g::C0` is declared in each of `n / 2`
    /// headers `d/f_i.h` and gains `n / 2` methods in `g.h`; no call waits.
    ///
    /// At `N` = 100 a copy of the class's files for each method still holds
    /// about ten times what the budget counts as kept.
    #[test]
    fn the_cpp_gained_lane_keeps_a_class_files_once_for_all_its_methods() {
        const N: usize = 100;
        let held = |n: usize| {
            let k = n / 2;
            let mut before: Files = vec![(
                "g.h".to_string(),
                "namespace g {\nstruct C0 { void N(); };\n}\n".to_string(),
            )];
            for i in 0..k {
                before.push((
                    format!("d/f{i:06}.h"),
                    "namespace g { struct C0 { void N(); }; }\n".to_string(),
                ));
            }
            before.push((
                "walk.cc".to_string(),
                "#include \"g.h\"\nvoid Walk() {\n}\n".to_string(),
            ));
            let mut after = String::from("namespace g {\nstruct C0 { void N();\n");
            for j in 0..k {
                after.push_str(&format!("  void M{j:06}() {{}}\n"));
            }
            after.push_str("};\n}\n");
            let run = lane_run(
                &format!("cpp-budget-gained-files-{n}"),
                &before,
                &files(&[("g.h", after)]),
            );
            let name = format!("{k} methods of a class {k} headers declare");
            assert_lanes_within_budget(&name, &run);
            assert!(
                run.converges,
                "{name}: the synced edges are not a fresh index's"
            );
            assert!(
                run.kept >= run.held,
                "{name}: the budget counted {} bytes kept, less than the {} the gained-method lane \
                 holds of its classes' files and its keys",
                run.kept,
                run.held
            );
            run.held
        };
        let (half, whole) = (held(N), held(2 * N));
        assert!(
            whole <= half * 5 / 2,
            "the gained-method lane holds {half} bytes of files and keys for {} methods of a \
             class {} headers declare, {whole} for {} of one {} declare",
            N / 2,
            N / 2,
            N,
            N
        );
    }

    /// Many types come or go and many files write one of them: the
    /// declared-type lane's file-level test keeps, for each text it reads,
    /// where the text writes the names it writes, and counts what it keeps,
    /// so what it holds grows with the files and the names rather than with
    /// their product. `g.h` declares `g::C0` and `n / 2` classes `g::E_j`,
    /// each of `n / 2` headers `d/f_i.h` declares `g::C0` too, and `g.h`
    /// goes (or comes): every header writes one of the `n / 2 + 1` names
    /// tested.
    ///
    /// At `N` = 100 a slot for every tested name in each text still holds about
    /// ten times what the budget counts as kept.
    #[test]
    fn the_cpp_declared_lane_keeps_what_a_text_writes_of_the_names_it_tests() {
        const N: usize = 100;
        let held = |n: usize, goes: bool| {
            let k = n / 2;
            let mut g = String::from("namespace g {\nstruct C0 { void N(); };\n");
            for j in 0..k {
                g.push_str(&format!("struct E{j:06} {{ void N(); }};\n"));
            }
            g.push_str("}\n");
            let mut headers: Files = (0..k)
                .map(|i| {
                    (
                        format!("d/f{i:06}.h"),
                        "namespace g { struct C0 { void N(); }; }\n".to_string(),
                    )
                })
                .collect();
            headers.push((
                "walk.cc".to_string(),
                "#include \"d/f000000.h\"\nvoid Walk() {\n}\n".to_string(),
            ));
            let (before, edit) = if goes {
                let mut before = headers;
                before.push(("g.h".to_string(), g));
                (before, vec![("g.h".to_string(), None)])
            } else {
                (headers, vec![("g.h".to_string(), Some(g))])
            };
            let way = if goes { "goes" } else { "comes" };
            let run = lane_runs(&format!("cpp-budget-texts-{way}-{n}"), &before, &[edit]).remove(0);
            let name = format!("g.h {way} with {} names {k} headers write one of", k + 1);
            assert_lanes_within_budget(&name, &run);
            assert!(
                run.converges,
                "{name}: the synced edges are not a fresh index's"
            );
            assert!(
                run.text_held > 0 && run.kept >= run.text_held,
                "{name}: the budget counted {} bytes kept, less than the {} the declared-type \
                 lane's file-level test holds of where its texts write the names",
                run.kept,
                run.text_held
            );
            (run.text_held, run.counted)
        };
        for goes in [true, false] {
            let way = if goes { "goes" } else { "comes" };
            let (half, whole) = (held(N, goes), held(2 * N, goes));
            assert!(
                whole.0 <= half.0 * 5 / 2,
                "g.h {way}: the file-level test holds {} bytes of where {} headers write {} names, \
                 {} for {} and {}",
                half.0,
                N / 2,
                N / 2 + 1,
                whole.0,
                N,
                N + 1
            );
            assert!(
                whole.1 <= half.1 * 5 / 2,
                "g.h {way}: {} steps and bytes kept for {} headers and {} names, {} for {} and {}",
                half.1,
                N / 2,
                N / 2 + 1,
                whole.1,
                N,
                N + 1
            );
        }
    }

    /// As above with the files many and the methods few: `g::C0` is declared
    /// in each of `HEADERS` headers and gains two methods, so what the lane
    /// keeps is the class's files, more than 50 bytes a header, which the
    /// budget counts as kept.
    ///
    /// At 500 headers the class's files not counted, or copied for each method,
    /// still leave the budget counting less than the lane holds.
    #[test]
    fn the_cpp_gained_lane_counts_the_files_of_a_class_it_keeps() {
        const HEADERS: usize = 500;
        let mut before: Files = vec![(
            "g.h".to_string(),
            "namespace g {\nstruct C0 { void N(); };\n}\n".to_string(),
        )];
        for i in 0..HEADERS {
            before.push((
                format!("d/f{i:06}.h"),
                "namespace g { struct C0 { void N(); }; }\n".to_string(),
            ));
        }
        before.push((
            "walk.cc".to_string(),
            "#include \"g.h\"\nvoid Walk() {\n}\n".to_string(),
        ));
        let after = "namespace g {\nstruct C0 { void N();\n  void Ma() {}\n  void Mb() {}\n};\n}\n";
        let run = lane_run(
            "cpp-budget-gained-many-files",
            &before,
            &files(&[("g.h", after.to_string())]),
        );
        let name = format!("two methods of a class {HEADERS} headers declare");
        let name = name.as_str();
        assert_lanes_within_budget(name, &run);
        assert!(
            run.converges,
            "{name}: the synced edges are not a fresh index's"
        );
        assert!(
            run.held > 50 * HEADERS as u64 && run.kept >= run.held,
            "{name}: the budget counted {} bytes kept, less than the {} the gained-method lane holds \
             of its classes' files and its keys",
            run.kept,
            run.held
        );
    }

    /// As above, past the files the change reaches: a class `q::T` lacking
    /// `Next` goes, and a walker 250 namespaces deep in `q` calls `Next`
    /// through `T*` in each of its 1200 functions, which the global `T`
    /// answers then, so the lanes pass their budget telling its sites, each
    /// site's lookups reading the 250 scopes around it. No node of the calls'
    /// name goes and no edge of theirs points into the file, and calls of
    /// `Next` past the sync's retry by a name's tail leave the walker's calls
    /// to the lanes.
    #[test]
    fn the_cpp_lanes_stop_at_their_budget_telling_sites_deep_in_namespaces() {
        let mut walker = format!(
            "#include \"glob.h\"\n#include \"near.h\"\nnamespace {} {{\n",
            vec!["q"; 250].join("::")
        );
        for at in 0..1200 {
            walker.push_str(&format!("void a{at}(){{T*b;b->Next();}}\n"));
        }
        walker.push_str("}\n");
        let mut noise = String::from("def noise():\n");
        for at in 0..600 {
            noise.push_str(&format!("    o{at}.T()\n    p{at}.Next()\n"));
        }
        let before = files(&[
            (
                "glob.h",
                "class T { public: void Next() {} };\n".to_string(),
            ),
            (
                "near.h",
                "namespace q {\nclass T { public: void Prev() {} };\n}  // namespace q\n"
                    .to_string(),
            ),
            ("walk.cc", walker),
            ("noise.py", noise),
        ]);
        let run = lane_run(
            "cpp-budget-deepsites",
            &before,
            &files(&[("near.h", "// none now\n".to_string())]),
        );
        assert_lanes_fell_back_in("sites deep in namespaces", &run, 2);
    }

    /// A small tree written as rocksdb writes its classes: a slice, a status,
    /// an iterator interface and a database with its implementation, read
    /// through declared, held and `auto` receivers, aliases and bases.
    fn rocksdb_shaped() -> Files {
        files(&[
            (
                "include/rocksdb/slice.h",
                "#pragma once\n#include <string>\nnamespace rocksdb {\nclass Slice {\n public:\n  \
                 Slice() : data_(\"\"), size_(0) {}\n  const char* data() const { return data_; }\n  \
                 size_t size() const { return size_; }\n  bool empty() const { return size_ == 0; }\n  \
                 std::string ToString() const { return std::string(data_, size_); }\n\n private:\n  \
                 const char* data_;\n  size_t size_;\n};\ntypedef Slice Key;\n}  // namespace rocksdb\n"
                    .to_string(),
            ),
            (
                "include/rocksdb/status.h",
                "#pragma once\nnamespace rocksdb {\nclass Status {\n public:\n  bool ok() const { return \
                 code_ == 0; }\n  static Status OK() { return Status(); }\n  bool IsNotFound() const { \
                 return code_ == 1; }\n\n private:\n  int code_ = 0;\n};\n}  // namespace rocksdb\n"
                    .to_string(),
            ),
            (
                "include/rocksdb/iterator.h",
                "#pragma once\n#include \"rocksdb/slice.h\"\n#include \"rocksdb/status.h\"\nnamespace \
                 rocksdb {\nclass Iterator {\n public:\n  virtual ~Iterator() {}\n  virtual bool Valid() \
                 const = 0;\n  virtual void SeekToFirst() = 0;\n  virtual void Next() = 0;\n  virtual \
                 Slice key() const = 0;\n  virtual Status status() const = 0;\n};\n}  // namespace \
                 rocksdb\n"
                    .to_string(),
            ),
            (
                "include/rocksdb/db.h",
                "#pragma once\n#include <string>\n#include \"rocksdb/iterator.h\"\nnamespace rocksdb {\n\
                 class DB {\n public:\n  virtual ~DB() {}\n  virtual Status Get(const Slice& key, \
                 std::string* value) = 0;\n  virtual Iterator* NewIterator() = 0;\n};\n}  // namespace \
                 rocksdb\n"
                    .to_string(),
            ),
            (
                "db/db_impl.h",
                "#pragma once\n#include <memory>\n#include <vector>\n#include \"rocksdb/db.h\"\nnamespace \
                 rocksdb {\nclass DBImpl : public DB {\n public:\n  Status Get(const Slice& key, \
                 std::string* value) override;\n  Iterator* NewIterator() override;\n  void \
                 Scan(std::vector<Slice>* keys);\n\n private:\n  Slice name_;\n  \
                 std::unique_ptr<Iterator> cursor_;\n};\n}  // namespace rocksdb\n"
                    .to_string(),
            ),
            (
                "db/db_impl.cc",
                "#include \"db/db_impl.h\"\n#include \"db/db_iter.h\"\nnamespace rocksdb {\nStatus \
                 DBImpl::Get(const Slice& key, std::string* value) {\n  if (key.empty()) {\n    return \
                 Status::OK();\n  }\n  *value = key.ToString();\n  Status s = Status::OK();\n  if \
                 (!s.ok()) {\n    return s;\n  }\n  return s;\n}\n\nIterator* DBImpl::NewIterator() { \
                 return new DBIter(); }\n\nvoid DBImpl::Scan(std::vector<Slice>* keys) {\n  \
                 std::unique_ptr<Iterator> it(NewIterator());\n  for (it->SeekToFirst(); it->Valid(); \
                 it->Next()) {\n    keys->push_back(it->key());\n  }\n  for (auto& k : *keys) {\n    \
                 k.size();\n  }\n  cursor_->Next();\n  name_.data();\n}\n}  // namespace rocksdb\n"
                    .to_string(),
            ),
            (
                "db/db_iter.h",
                "#pragma once\n#include \"rocksdb/iterator.h\"\nnamespace rocksdb {\nclass DBIter : \
                 public Iterator {\n public:\n  bool Valid() const override { return valid_; }\n  void \
                 SeekToFirst() override;\n  void Next() override;\n  Slice key() const override { return \
                 key_; }\n  Status status() const override { return status_; }\n\n private:\n  bool \
                 valid_ = false;\n  Slice key_;\n  Status status_;\n};\n}  // namespace rocksdb\n"
                    .to_string(),
            ),
            (
                "db/db_iter.cc",
                "#include \"db/db_iter.h\"\nnamespace rocksdb {\nvoid DBIter::SeekToFirst() {\n  valid_ \
                 = !key_.empty();\n}\n\nvoid DBIter::Next() {\n  Key k = key_;\n  valid_ = k.size() > \
                 0;\n  status_.ok();\n}\n}  // namespace rocksdb\n"
                    .to_string(),
            ),
            (
                "table/block.cc",
                "#include \"rocksdb/slice.h\"\n#include \"rocksdb/status.h\"\nnamespace rocksdb {\nint \
                 BlockSize(const Slice* s, Status* st) {\n  if (!st->ok()) {\n    return 0;\n  }\n  \
                 return static_cast<int>(s->size());\n}\n}  // namespace rocksdb\n"
                    .to_string(),
            ),
            (
                "r2probe/probe.h",
                "namespace rocksdb {\nclass R2Probe {\n public:\n  void Prev() {}\n};\n}  // namespace \
                 rocksdb\n"
                    .to_string(),
            ),
            (
                "r2probe/use.cc",
                "#include <memory>\n#include \"r2probe/probe.h\"\nnamespace rocksdb {\nint \
                 UseDeclared(R2Probe* probe) {\n  return probe->size();\n}\nint UseHeld() {\n  \
                 std::unique_ptr<R2Probe> probe;\n  return probe->size();\n}\n}  // namespace rocksdb\n"
                    .to_string(),
            ),
        ])
    }

    /// The C/C++ lanes stay within their work budget on the edits the lanes'
    /// performance is measured by on rocksdb (a method added to the class the
    /// most files include, classes of its names coming in other namespaces
    /// and going, a class of the most mentioned name coming, a probe class
    /// gaining a method its parked calls wait for, a comment), each made and
    /// taken back on a tree written as rocksdb writes its classes: no file
    /// goes whole for the budget, and each sync leaves a fresh index's edges.
    #[test]
    fn the_cpp_lanes_stay_within_their_budget_on_a_rocksdb_shaped_tree() {
        let before = rocksdb_shaped();
        let text = |path: &str| -> String {
            before
                .iter()
                .find(|(file, _)| file == path)
                .map(|(_, text)| text.clone())
                .unwrap()
        };
        let edit = |path: &str, old: &str, new: &str| -> Vec<(String, Option<String>)> {
            let original = text(path);
            assert_eq!(original.matches(old).count(), 1, "{old:?} in {path}");
            vec![(path.to_string(), Some(original.replacen(old, new, 1)))]
        };
        let back = |path: &str| vec![(path.to_string(), Some(text(path)))];
        let probe = |namespace: &str, classes: &[&str]| -> Vec<(String, Option<String>)> {
            let mut header = format!("namespace rocksdb {{\nnamespace {namespace} {{\n");
            for class in classes {
                header.push_str(&format!(
                    "class {class} {{\n public:\n  void R2Probe() {{}}\n}};\n"
                ));
            }
            header.push_str("}\n}\n");
            vec![("db/r2_probe.h".to_string(), Some(header))]
        };
        let gone = vec![("db/r2_probe.h".to_string(), None)];
        let slice = "include/rocksdb/slice.h";
        let edits = vec![
            edit(
                slice,
                " public:\n",
                " public:\n  int get() const { return 0; }\n",
            ),
            back(slice),
            probe(
                "r2probe",
                &["Slice", "Status", "Options", "Iterator", "Env", "DB"],
            ),
            gone.clone(),
            probe("blob_db", &["Slice"]),
            gone.clone(),
            probe("log", &["Slice"]),
            gone,
            edit(
                "table/block.cc",
                "namespace rocksdb {\n",
                "namespace rocksdb {\nnamespace cgprobe {\nclass Slice {\n public:\n  void Probe() \
                 {}\n};\n}  // namespace cgprobe\n",
            ),
            back("table/block.cc"),
            edit(
                "r2probe/probe.h",
                "  void Prev() {}\n",
                "  void Prev() {}\n  int size() const { return 0; }\n",
            ),
            back("r2probe/probe.h"),
            edit(
                "db/db_iter.cc",
                "namespace rocksdb {\n",
                "// a comment\nnamespace rocksdb {\n",
            ),
            back("db/db_iter.cc"),
        ];
        let runs = lane_runs("cpp-budget-rocksdb-shaped", &before, &edits);
        for (at, run) in runs.iter().enumerate() {
            let name = format!("edit {at}");
            assert_lanes_within_budget(&name, run);
            assert_eq!(
                run.budget.map(|budget| budget.3),
                Some(0),
                "{name}: the lane that passed the budget"
            );
            assert!(
                run.converges,
                "{name}: the synced edges are not a fresh index's"
            );
        }
    }

    #[test]
    fn unchanged_file_hash_is_not_reindexed() {
        let dir = TestDir::new("watch-skip");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src/app.ts"),
            "export function answer() { return 42; }\n",
        )
        .unwrap();
        let db = default_db_path(dir.path()).unwrap();

        let first = sync_changed_paths(dir.path(), &db, ["src/app.ts"]).unwrap();
        assert_eq!(first.files_reindexed, 1);
        fs::write(
            dir.path().join("src/app.ts"),
            "export function answer() { return 42; }\n",
        )
        .unwrap();
        let second = sync_changed_paths(dir.path(), &db, ["src/app.ts"]).unwrap();
        assert_eq!(second.files_reindexed, 0);
        assert_eq!(second.files_skipped_unchanged, 1);
    }

    #[test]
    fn changed_paths_lists_sorted_relative_path_deterministically() {
        // Given: two source files freshly written into the project.
        let dir = TestDir::new("watch-changed-paths");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src/zeta.ts"),
            "export function zeta() { return 1; }\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/alpha.ts"),
            "export function alpha() { return 2; }\n",
        )
        .unwrap();
        let db = default_db_path(dir.path()).unwrap();

        // When: a sync processes them in reverse-sorted input order.
        let first = sync_changed_paths(dir.path(), &db, ["src/zeta.ts", "src/alpha.ts"]).unwrap();

        // Then: changed_paths is the SORTED relative-path list (not input order).
        assert_eq!(
            first.changed_paths,
            vec!["src/alpha.ts".to_string(), "src/zeta.ts".to_string()],
        );

        // And: a second identical sync (re-touching both) yields the same list,
        // proving determinism across runs despite the HashSet source.
        fs::write(
            dir.path().join("src/zeta.ts"),
            "export function zeta() { return 11; }\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/alpha.ts"),
            "export function alpha() { return 22; }\n",
        )
        .unwrap();
        let second = sync_changed_paths(dir.path(), &db, ["src/zeta.ts", "src/alpha.ts"]).unwrap();
        assert_eq!(second.changed_paths, first.changed_paths);
    }

    #[test]
    fn changed_paths_empty_when_nothing_reindexed() {
        // Given: a file already indexed once.
        let dir = TestDir::new("watch-changed-paths-empty");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src/app.ts"),
            "export function answer() { return 42; }\n",
        )
        .unwrap();
        let db = default_db_path(dir.path()).unwrap();
        let _ = sync_changed_paths(dir.path(), &db, ["src/app.ts"]).unwrap();

        // When: a sync re-checks the same unchanged file.
        let second = sync_changed_paths(dir.path(), &db, ["src/app.ts"]).unwrap();

        // Then: nothing was reindexed, so changed_paths is empty.
        assert_eq!(second.files_reindexed, 0);
        assert!(second.changed_paths.is_empty());
    }

    /// W5-09d: the outcome carries each changed path's row as the sync left
    /// it, the same row a later read-only open finds, and `None` for a file
    /// the sync removed.
    #[test]
    fn changed_records_are_the_rows_the_sync_left() {
        let dir = TestDir::new("watch-changed-records");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src/app.ts"),
            "export function answer() { return 42; }\n",
        )
        .unwrap();
        fs::write(dir.path().join("src/gone.ts"), "export const gone = 1;\n").unwrap();
        let db = default_db_path(dir.path()).unwrap();
        let _ = sync_changed_paths(dir.path(), &db, ["src/app.ts", "src/gone.ts"]).unwrap();

        fs::write(
            dir.path().join("src/app.ts"),
            "export function answer() { return 43; }\nexport function more() {}\n",
        )
        .unwrap();
        fs::remove_file(dir.path().join("src/gone.ts")).unwrap();
        let outcome = sync_changed_paths(dir.path(), &db, ["src/app.ts", "src/gone.ts"]).unwrap();

        let records = outcome.changed_records.expect("a sync hands its rows back");
        assert_eq!(
            records
                .iter()
                .map(|(path, _)| path.as_str())
                .collect::<Vec<_>>(),
            outcome
                .changed_paths
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
        );
        let paths = IndexPaths::resolve(dir.path(), None).unwrap();
        let store =
            Store::open_for_read(&paths, Instant::now() + Duration::from_secs(10), || false)
                .unwrap();
        for (path, record) in &records {
            assert_eq!(record, &store.file_by_path(path).unwrap(), "{path}");
        }
        let app = records
            .iter()
            .find(|(path, _)| path == "src/app.ts")
            .and_then(|(_, record)| record.as_ref())
            .expect("the edited file keeps its row");
        assert_eq!(app.node_count, 3, "the row after the edit, with `more`");
        assert!(
            records
                .iter()
                .any(|(path, record)| path == "src/gone.ts" && record.is_none()),
            "the removed file has no row"
        );
    }

    fn stored_refs_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::resolved_refs::VERSION_KEY)
            .unwrap()
    }

    /// `files` under a full index: a sync, then the rebuild an outdated
    /// namespace escalates to, which writes the stored-references marker as
    /// every full index does (W5-09e).
    fn fully_indexed(name: &str, files: &[(&str, &str)]) -> (TestDir, PathBuf) {
        let dir = TestDir::new(name);
        write_files(dir.path(), files);
        let db = default_db_path(dir.path()).unwrap();
        sync_changed_paths(dir.path(), &db, files.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(
            stored_refs_marker(&db),
            None,
            "a sync never writes the marker"
        );
        stage_outdated(&dir);
        sync_project_once(dir.path()).unwrap();
        assert!(
            stored_refs_marker(&db).is_some_and(|marker| marker.starts_with("1:")),
            "a full index writes the marker"
        );
        (dir, db)
    }

    const STORED_LIB: (&str, &str) = (
        "src/lib.ts",
        "export function helper(): number {\n  return 1;\n}\n\nexport function other(): number {\n  return 2;\n}\n",
    );
    const STORED_LIB_SHIFTED: (&str, &str) = (
        "src/lib.ts",
        "// one line down\nexport function helper(): number {\n  return 1;\n}\n\nexport function other(): number {\n  return 2;\n}\n",
    );
    const STORED_A: (&str, &str) = (
        "src/a.ts",
        "import { helper } from './lib';\n\nexport function a(): number {\n  return helper();\n}\n",
    );
    const STORED_B: (&str, &str) = (
        "src/b.ts",
        "import { helper, other } from './lib';\n\nexport function b(): number {\n  return helper() + other();\n}\n",
    );

    fn refresh(file: &str, stored: bool, whole: bool) -> DependentRefresh {
        DependentRefresh {
            file: file.to_string(),
            stored,
            whole,
        }
    }

    /// W5-09e: under the marker a full index wrote, the dependents of an
    /// edited file are re-resolved from their stored references, site by
    /// site, without being extracted; the graph is a fresh index's and the
    /// marker is back once the sync is persisted.
    #[test]
    fn an_unchanged_dependent_is_re_resolved_from_its_stored_references() {
        let (dir, db) = fully_indexed("stored-refs", &[STORED_LIB, STORED_A, STORED_B]);
        let marker = stored_refs_marker(&db);
        take_dependent_refreshes();

        write_files(dir.path(), &[STORED_LIB_SHIFTED]);
        sync_changed_paths(dir.path(), &db, ["src/lib.ts"]).unwrap();

        assert_eq!(
            take_dependent_refreshes(),
            [
                refresh("src/a.ts", true, false),
                refresh("src/b.ts", true, false)
            ]
        );
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "stored-refs-fresh",
                &[STORED_LIB_SHIFTED, STORED_A, STORED_B]
            )
        );
        assert_eq!(stored_refs_marker(&db), marker, "the marker is back");
    }

    const CPP_DB_ITERATOR: (&str, &str) = (
        "db/iterator.h",
        "namespace db {\nclass Iterator {\n public:\n  void Next() {}\n  void Seek() {}\n};\n}  // namespace db\n",
    );
    const CPP_DB_SCAN: (&str, &str) = (
        "db/scan.cc",
        "#include \"db/iterator.h\"\nnamespace db {\nvoid Scan(Iterator* it) {\n  it->Next();\n}\nvoid Count(int n) {\n  Scan(nullptr);\n}\n}  // namespace db\n",
    );
    const CPP_DB_SEEK: (&str, &str) = (
        "db/table/seek.cc",
        "#include \"db/iterator.h\"\nnamespace db {\nnamespace table {\nvoid Seek(Iterator* iter) {\n  iter->Seek();\n}\n}  // namespace table\n}  // namespace db\n",
    );
    const CPP_DB_LOG: (&str, &str) = (
        "util/log.cc",
        "// Logs each Iterator step.\nvoid Flush() {}\nvoid Log() {\n  Flush();\n}\n",
    );
    const CPP_DB_TABLE_ITERATOR: (&str, &str) = (
        "db/table/iterator.h",
        "namespace db {\nnamespace table {\nclass Iterator {\n public:\n  void Prev() {}\n};\n}  // namespace table\n}  // namespace db\n",
    );

    /// A data member whose declared type changes in a header re-resolves,
    /// in the unchanged C++ files whose text mentions the member, the
    /// references whose chain reads it, at their sites, and no file goes
    /// whole: `run.cc`'s one call on the member is the one site the member
    /// rows send, and `use.cc` calls the same method on a local of each class
    /// and never names the member.
    #[test]
    fn a_member_type_change_re_resolves_only_the_sites_reading_the_member() {
        let header = |member: &str| {
            format!(
                "class Item {{\n public:\n  void Touch() {{}}\n}};\nclass Other {{\n public:\n  void Touch() {{}}\n}};\nclass Holder {{\n public:\n  void Run();\n  {member}* item_;\n}};\n"
            )
        };
        let before = header("Item");
        let after = header("Other");
        let run = (
            "run.cc",
            "#include \"holder.h\"\nvoid Holder::Run() {\n  item_->Touch();\n}\n",
        );
        let other = (
            "use.cc",
            "#include \"holder.h\"\nvoid Use() {\n  Item a;\n  a.Touch();\n  Other b;\n  b.Touch();\n}\n",
        );
        let (dir, db) = fully_indexed(
            "cpp-member-names",
            &[("holder.h", before.as_str()), run, other],
        );
        take_dependent_refreshes();
        take_dependent_sites();

        write_files(dir.path(), &[("holder.h", after.as_str())]);
        sync_changed_paths(dir.path(), &db, ["holder.h"]).unwrap();

        // (`use.cc` is refreshed at its sites by the declared-type lanes,
        // as it declares locals of classes the header declares.)
        let whole: Vec<String> = take_dependent_refreshes()
            .into_iter()
            .filter(|refreshed| refreshed.whole)
            .map(|refreshed| refreshed.file)
            .collect();
        assert!(whole.is_empty(), "files sent whole: {whole:?}");
        // The call on the member, and the include of the changed header,
        // which every file including it re-resolves.
        assert_eq!(take_dependent_sites().get("run.cc"), Some(&2));
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "cpp-member-names-fresh",
                &[("holder.h", after.as_str()), run, other]
            )
        );
    }

    /// Two `ns::Holder`s with an `item_` of their own class, and the
    /// caller's method, whose file includes `top.h`.
    const CPP_NAMESAKE_AB_H: (&str, &str) = (
        "ab.h",
        "namespace ns {\nclass Alpha {\n public:\n  void Touch() {}\n};\nclass Beta {\n public:\n  void Touch() {}\n};\n}  // namespace ns\n",
    );
    const CPP_NAMESAKE_ALPHA_H: (&str, &str) = (
        "a/alpha_holder.h",
        "#include \"ab.h\"\nnamespace ns {\nclass Holder {\n public:\n  void Run();\n private:\n  Alpha* item_;\n};\n}  // namespace ns\n",
    );
    const CPP_NAMESAKE_BETA_H: (&str, &str) = (
        "b/beta_holder.h",
        "#include \"ab.h\"\nnamespace ns {\nclass Holder {\n public:\n  void Run();\n private:\n  Beta* item_;\n};\n}  // namespace ns\n",
    );
    const CPP_NAMESAKE_IMPL_CC: (&str, &str) = (
        "impl.cc",
        "#include \"top.h\"\nnamespace ns {\nvoid Holder::Run() {\n  item_->Touch();\n}\n}  // namespace ns\n",
    );

    /// A header drops an include whose file it still reaches through
    /// another of its includes: no file including it reads another of the
    /// namesake class declarations, so no member site is re-resolved for
    /// them (`impl.cc` re-resolves only its include of the changed header),
    /// and the synced graph is a fresh index's.
    #[test]
    fn an_include_whose_file_a_header_still_reaches_re_resolves_no_namesake_member() {
        let mid = ("mid.h", "#include \"a/alpha_holder.h\"\n");
        let before = (
            "top.h",
            "#include \"a/alpha_holder.h\"\n#include \"mid.h\"\n",
        );
        let after = ("top.h", "#include \"mid.h\"\n");
        let files = |top: (&'static str, &'static str)| {
            [
                CPP_NAMESAKE_AB_H,
                CPP_NAMESAKE_ALPHA_H,
                CPP_NAMESAKE_BETA_H,
                mid,
                top,
                CPP_NAMESAKE_IMPL_CC,
            ]
        };
        let (dir, db) = fully_indexed("cpp-include-kept", &files(before));
        take_dependent_refreshes();
        take_dependent_sites();

        write_files(dir.path(), &[after]);
        sync_changed_paths(dir.path(), &db, ["top.h"]).unwrap();

        let sites = take_dependent_sites();
        assert_eq!(sites.get("impl.cc"), Some(&1), "{sites:?}");
        assert_eq!(
            edge_projection(&db),
            fresh_edges("cpp-include-kept-fresh", &files(after))
        );
    }

    /// A header comes to include one of two namesake class declarations,
    /// whose `item_` the caller through it now reads: the member's seed is a
    /// data member's, followed where a chain reads it as an object, not at
    /// `funcs.cc`'s bare call of a function of its name.
    #[test]
    fn an_included_namesake_s_member_is_followed_where_it_is_read_as_an_object() {
        let funcs = (
            "funcs.cc",
            "namespace ns {\nvoid item_() {}\nvoid Caller() {\n  item_();\n}\n}  // namespace ns\n",
        );
        let before = ("top.h", "#include \"ab.h\"\n");
        let after = ("top.h", "#include \"a/alpha_holder.h\"\n");
        let files = |top: (&'static str, &'static str)| {
            [
                CPP_NAMESAKE_AB_H,
                CPP_NAMESAKE_ALPHA_H,
                CPP_NAMESAKE_BETA_H,
                funcs,
                top,
                CPP_NAMESAKE_IMPL_CC,
            ]
        };
        let (dir, db) = fully_indexed("cpp-include-namesake-data", &files(before));
        take_dependent_refreshes();
        take_dependent_sites();

        write_files(dir.path(), &[after]);
        sync_changed_paths(dir.path(), &db, ["top.h"]).unwrap();

        let sites = take_dependent_sites();
        assert!(sites.get("impl.cc").is_some_and(|&n| n >= 2), "{sites:?}");
        assert_eq!(sites.get("funcs.cc"), None, "{sites:?}");
        assert_eq!(
            edge_projection(&db),
            fresh_edges("cpp-include-namesake-data-fresh", &files(after))
        );
    }

    /// A header drops an include it still reaches through another, and the
    /// dropped header's `#include "zz/beta_holder.h"` spells the name of a
    /// namesake class declaration under a folder holding no such file: the
    /// include walk does not follow it, before the change or after it, so
    /// no member site is re-resolved for the declarations.
    #[test]
    fn an_include_the_walk_does_not_follow_re_resolves_no_namesake_member() {
        let elsewhere = ("c.h", "#include \"zz/beta_holder.h\"\n");
        let mid = ("mid.h", "#include \"c.h\"\n#include \"a/alpha_holder.h\"\n");
        let before = ("top.h", "#include \"c.h\"\n#include \"mid.h\"\n");
        let after = ("top.h", "#include \"mid.h\"\n");
        let files = |top: (&'static str, &'static str)| {
            [
                CPP_NAMESAKE_AB_H,
                CPP_NAMESAKE_ALPHA_H,
                CPP_NAMESAKE_BETA_H,
                elsewhere,
                mid,
                top,
                CPP_NAMESAKE_IMPL_CC,
            ]
        };
        let (dir, db) = fully_indexed("cpp-include-unfollowed", &files(before));
        take_dependent_refreshes();
        take_dependent_sites();

        write_files(dir.path(), &[after]);
        sync_changed_paths(dir.path(), &db, ["top.h"]).unwrap();

        let sites = take_dependent_sites();
        assert_eq!(sites.get("impl.cc"), Some(&1), "{sites:?}");
        assert_eq!(
            edge_projection(&db),
            fresh_edges("cpp-include-unfollowed-fresh", &files(after))
        );
    }

    /// Past 64 files whose includes changed in one sync, what their moved
    /// includes reach is read with nothing taken off for what they reach on
    /// both sides: 65 headers each drop an include they still reach through
    /// `mid.h`, and the namesake member is re-resolved at its site all the
    /// same.
    #[test]
    fn past_64_changed_includers_what_their_moved_includes_reach_is_re_resolved() {
        let mid = ("mid.h", "#include \"a/alpha_holder.h\"\n");
        let headers: Vec<String> = std::iter::once("top.h".to_string())
            .chain((1..65).map(|at| format!("h{at}.h")))
            .collect();
        let both = "#include \"a/alpha_holder.h\"\n#include \"mid.h\"\n";
        let files = |text: &'static str| {
            let mut files = vec![
                CPP_NAMESAKE_AB_H,
                CPP_NAMESAKE_ALPHA_H,
                CPP_NAMESAKE_BETA_H,
                mid,
                CPP_NAMESAKE_IMPL_CC,
            ];
            files.extend(headers.iter().map(|path| (path.as_str(), text)));
            files
        };
        let (dir, db) = fully_indexed("cpp-include-many", &files(both));
        take_dependent_refreshes();
        take_dependent_sites();

        write_files(dir.path(), &files("#include \"mid.h\"\n")[5..]);
        sync_changed_paths(dir.path(), &db, &headers).unwrap();

        let sites = take_dependent_sites();
        assert!(sites.get("impl.cc").is_some_and(|&n| n >= 2), "{sites:?}");
        assert_eq!(
            edge_projection(&db),
            fresh_edges("cpp-include-many-fresh", &files("#include \"mid.h\"\n"))
        );
    }

    /// A header nobody includes adds the project's only type under `absl`,
    /// which makes `absl::Status` no type from outside the project: the
    /// unchanged caller declaring an `absl::Status` re-resolves its call at
    /// its site, from the declared-type lane, and no file goes whole.
    #[test]
    fn a_namespace_gaining_its_only_type_re_resolves_the_receivers_writing_it_at_their_sites() {
        let status = (
            "upb/status.h",
            "namespace upb {\nclass Status {\n public:\n  bool ok() const { return true; }\n};\n}  // namespace upb\n",
        );
        let use_cc = (
            "app/use.cc",
            "#include \"upb/status.h\"\nnamespace app {\nbool Passed(const absl::Status& status) {\n  return status.ok();\n}\n}  // namespace app\n",
        );
        let cord = (
            "third/absl/cord.h",
            "namespace absl {\nclass Cord {\n public:\n  void Clear() {}\n};\n}  // namespace absl\n",
        );
        let (dir, db) = fully_indexed("cpp-flipped-scope", &[status, use_cc]);
        take_dependent_refreshes();
        take_dependent_sites();

        write_files(dir.path(), &[cord]);
        sync_changed_paths(dir.path(), &db, ["third/absl/cord.h"]).unwrap();

        let whole: Vec<String> = take_dependent_refreshes()
            .into_iter()
            .filter(|refreshed| refreshed.whole)
            .map(|refreshed| refreshed.file)
            .collect();
        assert!(whole.is_empty(), "files sent whole: {whole:?}");
        assert!(take_dependent_sites().contains_key("app/use.cc"));
        assert_eq!(
            edge_projection(&db),
            fresh_edges("cpp-flipped-scope-fresh", &[status, use_cc, cord])
        );
    }

    /// A class added under a type name unchanged C/C++ files write
    /// re-resolves, in each of them, the calls through a receiver declared
    /// with that name, at their sites, read from the stored references: a
    /// file that writes the name only in a comment, or calls nothing through
    /// such a receiver, is left alone, and no file goes whole.
    #[test]
    fn a_class_added_under_a_written_type_name_re_resolves_its_receivers_at_their_sites() {
        let files = [CPP_DB_ITERATOR, CPP_DB_SCAN, CPP_DB_SEEK, CPP_DB_LOG];
        let (dir, db) = fully_indexed("cpp-declared-sites", &files);
        take_dependent_refreshes();

        write_files(dir.path(), &[CPP_DB_TABLE_ITERATOR]);
        sync_changed_paths(dir.path(), &db, ["db/table/iterator.h"]).unwrap();

        assert_eq!(
            take_dependent_refreshes(),
            [
                refresh("db/scan.cc", true, false),
                refresh("db/table/seek.cc", true, false)
            ]
        );
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "cpp-declared-sites-fresh",
                &[
                    CPP_DB_ITERATOR,
                    CPP_DB_SCAN,
                    CPP_DB_SEEK,
                    CPP_DB_LOG,
                    CPP_DB_TABLE_ITERATOR
                ]
            )
        );
    }

    /// A dependent refreshed at many sites matches its references to them
    /// once each: a file of twice the receivers of a type a using-directive
    /// may now bring, each called through, costs at most 5/2 of the matching
    /// steps and a few steps a receiver, and the graph is still a fresh
    /// index's.
    #[test]
    fn a_dependent_refreshed_at_many_sites_matches_each_reference_to_them_once() {
        let iterator = (
            "iterator.h",
            "class Iterator {\n public:\n  void Next() {}\n};\n",
        );
        let inner = (
            "ns/inner/iterator.h",
            "namespace ns {\nnamespace inner {\nclass Iterator {\n public:\n  void Next() {}\n};\n}  // namespace inner\n}  // namespace ns\n",
        );
        let steps = |n: usize| {
            let mut walk = String::from(
                "#include \"iterator.h\"\nusing namespace ns::inner;\nvoid Walk() {\n",
            );
            for i in 0..n {
                walk.push_str(&format!("  Iterator* a{i} = nullptr;\n"));
            }
            for i in 0..n {
                walk.push_str(&format!("  a{i}->Next();\n"));
            }
            walk.push_str("}\n");
            let files = [iterator, ("walk.cc", walk.as_str())];
            let (dir, db) = fully_indexed(&format!("cpp-many-sites-{n}"), &files);
            take_dependent_refreshes();
            take_site_match_steps();

            write_files(dir.path(), &[inner]);
            sync_changed_paths(dir.path(), &db, [inner.0]).unwrap();

            let steps = take_site_match_steps();
            assert_eq!(
                take_dependent_refreshes(),
                [refresh("walk.cc", true, false)]
            );
            assert_eq!(
                edge_projection(&db),
                fresh_edges(
                    &format!("cpp-many-sites-{n}-fresh"),
                    &[iterator, ("walk.cc", walk.as_str()), inner]
                )
            );
            steps
        };
        let (small, large) = (steps(100), steps(200));
        assert!(small > 0, "the refresh matched no site");
        assert!(
            large * 2 <= small * 5 && large <= 200 * 8,
            "{small} steps for 100 receivers, {large} for 200"
        );
    }

    /// `refresh_dependent_refs`'s matching of a dependent's sites to its
    /// references by coordinate ([`reference_coordinate`],
    /// [`site_coordinate`]) answers as comparing each reference with each
    /// site did, both whether some site holds no reference (the file then
    /// goes whole) and which references are at the sites: 10,000 random
    /// lists of references and sets of sites, drawn from a few sources,
    /// lines and columns so they meet often and miss often.
    #[test]
    fn site_matching_by_coordinate_answers_as_comparing_each_pair() {
        let matches = |reference: &codegraph_core::types::UnresolvedRef, site: &ReferenceSite| {
            reference.from_node_id == site.from_node_id
                && reference.line == site.line
                && reference.col == site.col
        };
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut draw = |most: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            i64::try_from(seed % most).unwrap()
        };
        let (mut held, mut missed, mut picked) = (0, 0, 0);
        for _ in 0..10_000 {
            let refs = (0..draw(12))
                .map(|i| codegraph_core::types::UnresolvedRef {
                    id: None,
                    from_node_id: format!("function:{}", draw(3)),
                    reference_name: format!("r{i}"),
                    reference_kind: codegraph_core::types::EdgeKind::Calls,
                    line: draw(4),
                    col: draw(3),
                    candidates: None,
                    file_path: "walk.cc".to_string(),
                    language: Language::Cpp,
                    is_function_ref: false,
                    reference_subkind: None,
                })
                .collect::<Vec<_>>();
            let sites = (0..draw(8))
                .map(|_| ReferenceSite {
                    from_node_id: format!("function:{}", draw(3)),
                    line: draw(4),
                    col: draw(3),
                })
                .collect::<BTreeSet<_>>();
            let every = sites
                .iter()
                .all(|site| refs.iter().any(|reference| matches(reference, site)));
            let at = refs
                .iter()
                .filter(|reference| sites.iter().any(|site| matches(reference, site)))
                .cloned()
                .collect::<Vec<_>>();
            // The two lookups `refresh_dependent_refs` makes: the references'
            // coordinates held and each site's looked up, then the sites'
            // held and each reference's looked up.
            let coordinates: HashSet<(&str, i64, i64)> =
                refs.iter().map(reference_coordinate).collect();
            let falls_back = sites
                .iter()
                .any(|site| !coordinates.contains(&site_coordinate(site)));
            let wanted: HashSet<(&str, i64, i64)> = sites.iter().map(site_coordinate).collect();
            let selected = refs
                .iter()
                .filter(|reference| wanted.contains(&reference_coordinate(reference)))
                .cloned()
                .collect::<Vec<_>>();
            assert_eq!(falls_back, !every, "{refs:?} {sites:?}");
            assert_eq!(selected, at, "{refs:?} {sites:?}");
            if every {
                held += 1;
            } else {
                missed += 1;
            }
            picked += at.len();
        }
        assert!(
            held > 1_000 && missed > 1_000 && picked > 2_000,
            "{held} {missed} {picked}"
        );
    }

    /// A class gaining a method re-resolves, at their sites and from the
    /// stored references, the parked calls of its name through receivers
    /// that may be typed with it: a call through another class's receiver,
    /// and a file calling only through such receivers, are left alone.
    #[test]
    fn a_method_a_class_gains_re_resolves_the_parked_calls_through_its_receivers() {
        let foo = (
            "foo.h",
            "namespace ns {\nclass Foo {\n public:\n  void Prev() {}\n};\n}  // namespace ns\n",
        );
        let bar = (
            "bar.h",
            "namespace ns {\nclass Bar {\n public:\n  void Prev() {}\n};\n}  // namespace ns\n",
        );
        let walk = (
            "walk.cc",
            "#include \"foo.h\"\n#include \"bar.h\"\nnamespace ns {\nvoid Walk(Foo* f, Bar* b) {\n  f->Next();\n  b->Next();\n}\n}  // namespace ns\n",
        );
        let other = (
            "other.cc",
            "#include \"bar.h\"\nnamespace ns {\nvoid Other(Bar* b) {\n  b->Next();\n}\n}  // namespace ns\n",
        );
        let gained = (
            "foo.h",
            "namespace ns {\nclass Foo {\n public:\n  void Prev() {}\n  void Next() {}\n};\n}  // namespace ns\n",
        );
        let (dir, db) = fully_indexed("cpp-gained-method", &[foo, bar, walk, other]);
        take_dependent_refreshes();

        write_files(dir.path(), &[gained]);
        sync_changed_paths(dir.path(), &db, ["foo.h"]).unwrap();

        assert_eq!(
            take_dependent_refreshes(),
            [refresh("walk.cc", true, false)]
        );
        assert_eq!(
            edge_projection(&db),
            fresh_edges("cpp-gained-method-fresh", &[gained, bar, walk, other])
        );
    }

    /// W5-09e: with no marker, or one a full index did not write for these
    /// inputs, a dependent is extracted as before, and the sync leaves the
    /// marker away.
    #[test]
    fn without_a_valid_marker_a_dependent_is_extracted() {
        let dir = TestDir::new("stored-refs-none");
        write_files(dir.path(), &[STORED_LIB, STORED_A, STORED_B]);
        let db = default_db_path(dir.path()).unwrap();
        sync_changed_paths(dir.path(), &db, ["src/lib.ts", "src/a.ts", "src/b.ts"]).unwrap();
        take_dependent_refreshes();

        write_files(dir.path(), &[STORED_LIB_SHIFTED]);
        sync_changed_paths(dir.path(), &db, ["src/lib.ts"]).unwrap();
        assert_eq!(
            take_dependent_refreshes(),
            [
                refresh("src/a.ts", false, false),
                refresh("src/b.ts", false, false)
            ]
        );
        assert_eq!(stored_refs_marker(&db), None);
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "stored-refs-none-fresh",
                &[STORED_LIB_SHIFTED, STORED_A, STORED_B]
            )
        );

        Store::open(&db)
            .unwrap()
            .set_project_metadata(crate::resolved_refs::VERSION_KEY, "1:stale")
            .unwrap();
        write_files(dir.path(), &[STORED_LIB]);
        sync_changed_paths(dir.path(), &db, ["src/lib.ts"]).unwrap();
        assert_eq!(
            take_dependent_refreshes(),
            [
                refresh("src/a.ts", false, false),
                refresh("src/b.ts", false, false)
            ]
        );
        assert_eq!(stored_refs_marker(&db), None, "a stale marker is dropped");
    }

    /// W5-09e: a captured site with no stored reference sends its file down
    /// the whole-file lane, as a site the extraction cannot reproduce does.
    #[test]
    fn a_site_without_stored_references_takes_the_whole_file_lane() {
        let (dir, db) = fully_indexed("stored-refs-site", &[STORED_LIB, STORED_A, STORED_B]);
        let gone = Store::open(&db)
            .unwrap()
            .connection()
            .execute(
                "DELETE FROM resolved_refs WHERE file_path = 'src/a.ts' AND reference_name = 'helper' AND reference_kind = 'calls'",
                [],
            )
            .unwrap();
        assert_eq!(
            gone, 1,
            "the call of `helper` in a.ts was resolved and kept"
        );
        take_dependent_refreshes();

        write_files(dir.path(), &[STORED_LIB_SHIFTED]);
        sync_changed_paths(dir.path(), &db, ["src/lib.ts"]).unwrap();
        assert_eq!(
            take_dependent_refreshes(),
            [
                refresh("src/a.ts", true, true),
                refresh("src/b.ts", true, false)
            ]
        );
    }

    const GODOT_PROJECT: (&str, &str) = (
        "project.godot",
        "config_version=5\n\n[application]\n\nconfig/name=\"Fixture\"\n\n[autoload]\n\nGameFlow=\"*res://game_flow.gd\"\n",
    );
    const GODOT_FLOW: (&str, &str) = (
        "game_flow.gd",
        "extends Node\n\nfunc return_to_map() -> void:\n\tpass\n",
    );
    const GODOT_FLOW_SHIFTED: (&str, &str) = (
        "game_flow.gd",
        "extends Node\n\n# one line down\nfunc return_to_map() -> void:\n\tpass\n",
    );
    const GODOT_STAGE: (&str, &str) = (
        "stage.gd",
        "extends Node\n\nfunc _goto_map() -> void:\n\tGameFlow.return_to_map()\n",
    );
    const GODOT_STAGE_EDITED: (&str, &str) = (
        "stage.gd",
        "extends Node\n\nfunc _goto_map() -> void:\n\tGameFlow.return_to_map()\n\tGameFlow.return_to_map()\n",
    );
    const GODOT_HUD: (&str, &str) = (
        "hud.gd",
        "extends Node\n\nfunc _show_map() -> void:\n\tGameFlow.return_to_map()\n",
    );
    const GODOT_SCENE: (&str, &str) = (
        "main.tscn",
        "[gd_scene load_steps=2 format=3]\n\n[ext_resource type=\"Script\" path=\"res://stage.gd\" id=\"1_stage\"]\n\n[node name=\"Main\" type=\"Node\"]\nscript = ExtResource(\"1_stage\")\n",
    );

    /// W5-09e: the marker digests the Godot DSL configuration a `.tres`
    /// extraction reads, so a changed configuration leaves the dependents
    /// to extraction and the marker away until the next full index.
    #[test]
    fn a_changed_godot_dsl_configuration_leaves_dependents_to_extraction() {
        let files = [GODOT_PROJECT, GODOT_FLOW, GODOT_STAGE, GODOT_SCENE];
        let (dir, db) = fully_indexed("stored-refs-dsl", &files);
        fs::write(
            index_paths(dir.path()).unwrap().extension_config(),
            r#"{ "godot": { "dsl": { "resourceFields": ["skill_effect"] } } }"#,
        )
        .unwrap();
        take_dependent_refreshes();

        write_files(dir.path(), &[GODOT_FLOW_SHIFTED]);
        sync_changed_paths(dir.path(), &db, ["game_flow.gd"]).unwrap();
        assert_eq!(
            take_dependent_refreshes(),
            [refresh("stage.gd", false, false)]
        );
        assert_eq!(stored_refs_marker(&db), None);
    }

    /// W5-09e: a sync failing once a changed file's base references are
    /// written and before its framework references are, with the file's new
    /// hash already committed, leaves the marker away: later syncs extract
    /// their dependents until a full index writes it again.
    #[test]
    fn a_sync_failing_before_framework_references_leaves_the_marker_away() {
        let files = [
            GODOT_PROJECT,
            GODOT_FLOW,
            GODOT_STAGE,
            GODOT_HUD,
            GODOT_SCENE,
        ];
        let (dir, db) = fully_indexed("stored-refs-fail", &files);

        write_files(dir.path(), &[GODOT_STAGE_EDITED]);
        FAIL_BEFORE_FRAMEWORK_REFS.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, ["stage.gd"]);
        FAIL_BEFORE_FRAMEWORK_REFS.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert_eq!(stored_refs_marker(&db), None);

        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(stored_refs_marker(&db), None, "nothing changed");
        // `stage.gd` lost its framework references with the failure, and
        // with them its edge into `game_flow.gd`; `hud.gd` kept both.
        take_dependent_refreshes();
        write_files(dir.path(), &[GODOT_FLOW_SHIFTED]);
        sync_changed_paths(dir.path(), &db, ["game_flow.gd"]).unwrap();
        assert_eq!(
            take_dependent_refreshes(),
            [refresh("hud.gd", false, false)]
        );
        assert_eq!(stored_refs_marker(&db), None);

        stage_outdated(&dir);
        sync_project_once(dir.path()).unwrap();
        assert!(stored_refs_marker(&db).is_some(), "a full index writes it");
    }

    const TABLE_PACKAGE: (&str, &str) = (
        "package.json",
        "{\"dependencies\":{\"react\":\"18\",\"react-router-dom\":\"6\"}}\n",
    );
    const TABLE_ADMIN: (&str, &str) = (
        "src/adminRoutes.js",
        "import Reports from './Reports';\n\nexport const adminRoutes = [{ path: 'reports', element: <Reports/> }];\n",
    );
    const TABLE_PAGE: (&str, &str) = (
        "src/Reports.js",
        "export default function Reports() {\n  return null;\n}\n",
    );
    const TABLE_LAYOUT: (&str, &str) = (
        "src/Layout.js",
        "export default function Layout() {\n  return null;\n}\n",
    );
    const MOUNTED_AT_ADMIN: (&str, &str) = (
        "src/routes.js",
        "import { Routes, Route } from 'react-router-dom';\nimport { adminRoutes } from './adminRoutes';\n\nexport default function Router() {\n  return <Routes><Route path=\"/admin\">{adminRoutes.map((route) => <Route key={route.path} {...route}/>)}</Route></Routes>;\n}\n",
    );
    const MOUNTED_AT_MANAGE: (&str, &str) = (
        "src/routes.js",
        "import { Routes, Route } from 'react-router-dom';\nimport { adminRoutes } from './adminRoutes';\n\nexport default function Router() {\n  return <Routes><Route path=\"/manage\">{adminRoutes.map((route) => <Route key={route.path} {...route}/>)}</Route></Routes>;\n}\n",
    );
    const SELF_MAPPED: (&str, &str) = (
        "src/table.js",
        "import { Routes, Route } from 'react-router-dom';\nimport Layout from './Layout';\nimport Reports from './Reports';\n\nexport const tableRoutes = [{ path: 'reports', element: <Reports/> }];\n\nexport function Shell() {\n  return <Routes><Route path=\"/\" element={<Layout/>}>{tableRoutes.map((route) => <Route key={route.path} {...route}/>)}</Route></Routes>;\n}\n",
    );
    const EARLIER_HANDS: (&str, &str) = (
        "src/a.js",
        "import { useRoutes } from 'react-router-dom';\nimport { tableRoutes } from './table';\n\nexport default function App() {\n  return useRoutes(tableRoutes);\n}\n",
    );
    const EARLIER_QUIET: (&str, &str) = (
        "src/a.js",
        "import { useNavigate } from 'react-router-dom';\n\nexport default function App() {\n  return null;\n}\n",
    );
    const NAV_TO_REPORTS: (&str, &str) = (
        "src/nav.js",
        "import { useNavigate } from 'react-router-dom';\nexport function Menu() {\n  const navigate = useNavigate();\n  const open = () => navigate('/reports');\n  return <button onClick={open} />;\n}\n",
    );

    /// The `references` edges out of the routes `/admin/reports`,
    /// `/manage/reports` and `/reports` of `db`, the table routes of the
    /// W7-09d tests.
    fn table_route_edges(db: &Path) -> Vec<String> {
        edge_projection(db)
            .into_iter()
            .filter(|edge| {
                let (source, _) = edge.split_once(" -[references]-> ").unwrap_or_default();
                source.ends_with("/reports")
            })
            .collect()
    }

    /// W7-09d: a sync that fails after the table pass replaced the route of a
    /// table another file mounts leaves the new route's reference pending
    /// and the marker away. The next sync, with nothing changed, re-reads
    /// every JavaScript file from its extraction, which keeps the references
    /// of the routes no single file's extraction makes, and resolves them as
    /// a fresh index does.
    #[test]
    fn a_sync_failing_after_the_table_pass_heals_on_the_next() {
        let initial = [TABLE_PACKAGE, TABLE_ADMIN, TABLE_PAGE, MOUNTED_AT_ADMIN];
        let (dir, db) = fully_indexed("table-pass-fail", &initial);
        assert_eq!(
            table_route_edges(&db),
            [
                "src/adminRoutes.js:src/adminRoutes.js::route:/admin/reports -[references]-> src/Reports.js:Reports {\"confidence\":0.9,\"resolvedBy\":\"import\"}"
            ]
        );

        write_files(dir.path(), &[MOUNTED_AT_MANAGE]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, ["src/routes.js"]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert_eq!(stored_refs_marker(&db), None);
        assert!(
            table_route_edges(&db).is_empty(),
            "the route was replaced, its reference left pending"
        );

        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        let fresh = fresh_edges(
            "table-pass-fail-fresh",
            &[TABLE_PACKAGE, TABLE_ADMIN, TABLE_PAGE, MOUNTED_AT_MANAGE],
        );
        assert_eq!(edge_projection(&db), fresh);
        assert_eq!(table_route_edges(&db).len(), 1, "{fresh:#?}");
    }

    /// W7-09d: the orphan sweep runs the table pass before it resolves every
    /// pending reference, as a full index does, and a route it replaces puts
    /// the references whose edges reached it back among them: here the
    /// earlier file stopped handing the table over before a sync heard of
    /// it, so `/reports` keeps its id and gains its file's layout, and the
    /// navigation into it binds again.
    #[test]
    fn the_orphan_sweep_reconciles_the_tables_and_rebinds_what_reached_them() {
        let initial = [
            TABLE_PACKAGE,
            TABLE_PAGE,
            TABLE_LAYOUT,
            SELF_MAPPED,
            EARLIER_HANDS,
            NAV_TO_REPORTS,
        ];
        let (dir, db) = fully_indexed("table-pass-sweep", &initial);
        let navigates = |db: &Path| {
            edge_projection(db)
                .into_iter()
                .filter(|edge| edge.contains("-[navigates]->"))
                .count()
        };
        assert_eq!(navigates(&db), 1);
        assert_eq!(table_route_edges(&db).len(), 1, "no layout yet");

        // The earlier file stops; no sync is told.
        write_files(dir.path(), &[EARLIER_QUIET]);
        Store::open(&db)
            .unwrap()
            .set_resolution_incomplete()
            .unwrap();
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert!(
            !Store::open(&db)
                .unwrap()
                .is_resolution_incomplete()
                .unwrap()
        );
        assert_eq!(table_route_edges(&db).len(), 2, "the layout came");
        assert_eq!(navigates(&db), 1, "the navigation found the route again");

        // The sync that hears of it changes nothing more.
        sync_changed_paths(dir.path(), &db, ["src/a.js"]).unwrap();
        let fresh = fresh_edges(
            "table-pass-sweep-fresh",
            &[
                TABLE_PACKAGE,
                TABLE_PAGE,
                TABLE_LAYOUT,
                SELF_MAPPED,
                EARLIER_QUIET,
                NAV_TO_REPORTS,
            ],
        );
        assert_eq!(edge_projection(&db), fresh);
    }

    /// W7-09d: when the table pass makes a sync's first change — every file
    /// unchanged, another lane rebuilding — it withdraws the markers first,
    /// so a failure after it leaves the next sync to re-read every
    /// JavaScript file, and the replaced route's pending reference resolves.
    #[test]
    fn the_table_pass_withdraws_the_markers_before_its_first_change() {
        let initial = [TABLE_PACKAGE, TABLE_ADMIN, TABLE_PAGE, MOUNTED_AT_ADMIN];
        let (dir, db) = fully_indexed("table-pass-first", &initial);
        // An unchanged index whose Java lane rebuilds, and a mount that
        // moved under no sync's notice.
        crate::java_heads::withdraw_marker(&Store::open(&db).unwrap()).unwrap();
        write_files(dir.path(), &[MOUNTED_AT_MANAGE]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, Vec::<&str>::new());
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert_eq!(surface_marker(&db), None, "the table pass withdrew it");

        sync_changed_paths(dir.path(), &db, ["src/routes.js"]).unwrap();
        let fresh = fresh_edges(
            "table-pass-first-fresh",
            &[TABLE_PACKAGE, TABLE_ADMIN, TABLE_PAGE, MOUNTED_AT_MANAGE],
        );
        assert_eq!(edge_projection(&db), fresh);
        assert_eq!(table_route_edges(&db).len(), 1);
    }

    /// W7-09d: the routes the table pass made compare equal to the ones it
    /// wants, their references with them, so a reconciled project plans no
    /// change, and a sync that touches no table neither replaces a route nor
    /// withdraws a marker. A sync's own reconciliation is one the next plan
    /// keeps too.
    #[test]
    fn a_reconciled_project_plans_no_table_change() {
        let initial = [
            TABLE_PACKAGE,
            TABLE_ADMIN,
            TABLE_PAGE,
            TABLE_LAYOUT,
            SELF_MAPPED,
            EARLIER_HANDS,
            NAV_TO_REPORTS,
            MOUNTED_AT_ADMIN,
        ];
        let (dir, db) = fully_indexed("table-pass-reconciled", &initial);
        let plans_a_change = || {
            let store = Store::open(&db).unwrap();
            let paths = index_paths(dir.path()).unwrap();
            let scope = ProjectScope::load(dir.path(), &paths).unwrap();
            let mut resolver = ReferenceResolver::new(dir.path().to_string_lossy())
                .with_max_file_size(scope.options.max_file_size);
            {
                let context = resolver.store_context(&store);
                resolver.initialize(&context);
            }
            resolver
                .plan_cross_file_nodes(&store)
                .unwrap()
                .changes_store()
        };
        assert_eq!(table_route_edges(&db).len(), 2, "/admin/reports, /reports");
        assert!(!plans_a_change(), "the full index reconciled every table");

        write_files(dir.path(), &[MOUNTED_AT_MANAGE]);
        sync_changed_paths(dir.path(), &db, ["src/routes.js"]).unwrap();
        assert!(!plans_a_change(), "the sync reconciled the moved mount");
        assert_eq!(table_route_edges(&db).len(), 2, "/manage/reports, /reports");
    }

    /// W5-09e: `project.godot`'s extraction maps `uid://` autoloads through
    /// every `.gd.uid` and `.tscn`, so it is extracted even under the
    /// marker. No resolution rule gives it an outgoing edge today, so no sync
    /// reaches it as a dependent: the refresh is driven directly.
    #[test]
    fn project_godot_is_extracted_even_under_the_marker() {
        let project = (
            "project.godot",
            "config_version=5\n\n[application]\n\nconfig/name=\"Fixture\"\n\n[autoload]\n\nGameFlow=\"*uid://gfscript\"\n",
        );
        let files = [
            project,
            GODOT_FLOW,
            ("game_flow.gd.uid", "uid://gfscript\n"),
            GODOT_STAGE,
            GODOT_SCENE,
        ];
        let (dir, db) = fully_indexed("stored-refs-godot", &files);
        let autoloads = |store: &Store| -> Vec<String> {
            store
                .stored_refs_of_file("project.godot")
                .unwrap()
                .into_iter()
                .filter(|reference| {
                    reference.reference_subkind
                        == Some(codegraph_core::types::ReferenceSubkind::Autoload)
                })
                .map(|reference| reference.reference_name)
                .collect()
        };
        let mut store = Store::open(&db).unwrap();
        assert_eq!(autoloads(&store), ["game_flow.gd"]);

        // The sidecar's uid moves; `project.godot` itself does not change.
        write_files(dir.path(), &[("game_flow.gd.uid", "uid://other\n")]);
        let paths = index_paths(dir.path()).unwrap();
        let scope = ProjectScope::load(dir.path(), &paths).unwrap();
        let mut resolver = ReferenceResolver::new(dir.path().to_string_lossy())
            .with_max_file_size(scope.options.max_file_size);
        {
            let context = resolver.store_context(&store);
            resolver.initialize(&context);
        }
        take_dependent_refreshes();
        refresh_dependent_refs(
            dir.path(),
            &mut store,
            &scope,
            &resolver,
            &BTreeMap::new(),
            &BTreeSet::from(["project.godot".to_string(), "stage.gd".to_string()]),
            &BTreeMap::new(),
            &HashSet::new(),
            true,
            &codegraph_resolve::CrossFilePlan::default(),
        )
        .unwrap();
        assert_eq!(
            take_dependent_refreshes(),
            [
                refresh("project.godot", false, true),
                refresh("stage.gd", true, true)
            ]
        );
        assert!(
            autoloads(&store).is_empty(),
            "the autoload the sidecar no longer names is gone"
        );
    }

    /// W5-09e: a parked path reference of `project.godot` (its main scene,
    /// before the scene exists) sends it down the whole-file lane once the
    /// file it names comes, and it is extracted there even under the marker.
    #[test]
    fn project_godot_reached_through_a_parked_path_is_extracted() {
        let project = (
            "project.godot",
            "config_version=5\n\n[application]\n\nconfig/name=\"Fixture\"\nrun/main_scene=\"res://scenes/main.tscn\"\n",
        );
        let (dir, db) = fully_indexed("stored-refs-godot-path", &[project, GODOT_FLOW]);
        take_dependent_refreshes();

        let scene = (
            "scenes/main.tscn",
            "[gd_scene format=3]\n\n[node name=\"Main\" type=\"Node\"]\n",
        );
        write_files(dir.path(), &[scene]);
        sync_changed_paths(dir.path(), &db, ["scenes/main.tscn"]).unwrap();
        assert_eq!(
            take_dependent_refreshes(),
            [refresh("project.godot", false, true)]
        );
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "stored-refs-godot-path-fresh",
                &[project, GODOT_FLOW, scene]
            )
        );
    }

    /// W5-09e: under a full index, every file's stored references (its
    /// unresolved and resolved rows) are what extracting it again yields,
    /// row for row, across the languages and frameworks a sync reads.
    #[test]
    fn stored_references_are_each_files_extraction() {
        let files: &[(&str, &str)] = &[
            STORED_LIB,
            STORED_A,
            STORED_B,
            (
                "py/util.py",
                "class Greeter:\n    def greet(self, name):\n        return name\n\n\ndef helper():\n    return Greeter().greet('x')\n",
            ),
            (
                "py/main.py",
                "from util import helper, Greeter\n\n\ndef main():\n    helper()\n    return Greeter().greet('y')\n",
            ),
            (
                "cs/Lib.cs",
                "namespace App\n{\n    public enum Mode { A, B }\n\n    public static class Util\n    {\n        public static int Helper() => 1;\n    }\n}\n",
            ),
            (
                "cs/Use.cs",
                "using App;\n\nnamespace App.Use\n{\n    public class Runner\n    {\n        public Mode Mode = Mode.A;\n\n        public int Run() => Util.Helper();\n    }\n}\n",
            ),
            (
                "rs/lib.rs",
                "mod util;\n\nuse util::helper;\n\npub struct S;\n\nimpl S {\n    pub fn run(&self) -> u32 {\n        helper()\n    }\n}\n",
            ),
            ("rs/util.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
            (
                "go/main.go",
                "package main\n\nfunc main() {\n\thelper()\n}\n",
            ),
            (
                "go/util.go",
                "package main\n\nfunc helper() int {\n\treturn 1\n}\n",
            ),
            (
                "java/App.java",
                "package app;\n\npublic class App {\n    public int run() {\n        return new Util().help();\n    }\n}\n",
            ),
            (
                "java/Util.java",
                "package app;\n\npublic class Util {\n    public int help() {\n        return 1;\n    }\n}\n",
            ),
            ("lua/main.lua", "local m = require('mod')\n\nreturn m.f()\n"),
            (
                "lua/mod.lua",
                "local M = {}\n\nfunction M.f()\n  return 1\nend\n\nreturn M\n",
            ),
            (
                "cpp/greeter.h",
                "class Greeter {\npublic:\n    Greeter();\n    void greet();\n};\n",
            ),
            (
                "cpp/main.cpp",
                "#include \"greeter.h\"\n\nint main() {\n    Greeter g;\n    g.greet();\n    Greeter* p = new Greeter();\n    p->greet();\n    return 0;\n}\n",
            ),
            (
                "php/A.php",
                "<?php\nnamespace App;\n\nclass A\n{\n    public function make(): B\n    {\n        return new B();\n    }\n}\n",
            ),
            ("php/B.php", "<?php\nnamespace App;\n\nclass B\n{\n}\n"),
            GODOT_PROJECT,
            GODOT_FLOW,
            GODOT_STAGE,
            GODOT_SCENE,
        ];
        let (dir, db) = fully_indexed("stored-refs-equal", files);
        let store = Store::open(&db).unwrap();
        let count = |table: &str| -> i64 {
            store
                .connection()
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap()
        };
        assert!(count("resolved_refs") > 0 && count("unresolved_refs") > 0);

        let paths = index_paths(dir.path()).unwrap();
        let scope = ProjectScope::load(dir.path(), &paths).unwrap();
        let mut resolver = ReferenceResolver::new(dir.path().to_string_lossy())
            .with_max_file_size(scope.options.max_file_size);
        {
            let context = resolver.store_context(&store);
            resolver.initialize(&context);
        }
        let rows = |refs: Vec<codegraph_core::types::UnresolvedRef>| -> Vec<String> {
            let mut rows = refs
                .iter()
                .map(|reference| serde_json::to_string(reference).unwrap())
                .collect::<Vec<_>>();
            rows.sort();
            rows
        };
        let mut compared = 0;
        for file in store.all_files().unwrap() {
            let extracted =
                extract_dependent_refs(dir.path(), &file.path, &scope, &resolver).unwrap();
            assert_eq!(
                rows(store.stored_refs_of_file(&file.path).unwrap()),
                rows(extracted),
                "{}",
                file.path
            );
            compared += 1;
        }
        assert_eq!(compared, files.len());
    }

    #[test]
    fn ignored_and_duplicate_paths_are_counted_and_deduped() {
        // Given: a project with one real source file.
        let dir = TestDir::new("watch-ignored-dup");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
        fs::write(
            dir.path().join("src/app.ts"),
            "export function answer() { return 42; }\n",
        )
        .unwrap();
        fs::write(dir.path().join("README.md"), "# docs\n").unwrap();
        fs::write(
            dir.path().join("node_modules/pkg/index.ts"),
            "export const x = 1;\n",
        )
        .unwrap();
        let db = default_db_path(dir.path()).unwrap();

        // When: the input mixes an escaping path (ignored via normalize),
        // a node_modules path (ignored via policy), a non-source file
        // (README.md), and the same source file listed twice (deduped).
        let outcome = sync_changed_paths(
            dir.path(),
            &db,
            [
                "../escape.ts",
                "node_modules/pkg/index.ts",
                "README.md",
                "src/app.ts",
                "src/app.ts",
            ],
        )
        .unwrap();

        // Then: the escaping path is ignored before the checked counter; the
        // node_modules + README paths are checked-then-ignored; the duplicate
        // source path is deduped; and exactly one file is reindexed.
        assert_eq!(outcome.files_reindexed, 1);
        assert!(
            outcome.files_ignored >= 3,
            "escape + node_modules + README should be ignored, got {}",
            outcome.files_ignored
        );
        assert_eq!(outcome.changed_paths, vec!["src/app.ts".to_string()]);
    }

    #[test]
    fn deleted_file_is_removed_from_store_on_sync() {
        // Given: a source file indexed once.
        let dir = TestDir::new("watch-delete");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        let file = dir.path().join("src/app.ts");
        fs::write(&file, "export function answer() { return 42; }\n").unwrap();
        let db = default_db_path(dir.path()).unwrap();
        let first = sync_changed_paths(dir.path(), &db, ["src/app.ts"]).unwrap();
        assert_eq!(first.files_reindexed, 1);

        // When: the file is deleted on disk and re-synced by path.
        fs::remove_file(&file).unwrap();
        let second = sync_changed_paths(dir.path(), &db, ["src/app.ts"]).unwrap();

        // Then: the sync takes the delete branch — one file removed, listed in
        // changed_paths, and the store no longer tracks it.
        assert_eq!(second.files_removed, 1);
        assert!(second.changed_paths.contains(&"src/app.ts".to_string()));
        let store = Store::open(&db).unwrap();
        assert!(
            store.file_by_path("src/app.ts").unwrap().is_none(),
            "deleted file must be dropped from the store"
        );
    }

    type RelevantEdgeRows = BTreeMap<String, (i64, String)>;

    fn dependent_ref_narrowing_fixture(name: &str) -> (TestDir, PathBuf, String) {
        let dir = TestDir::new(name);
        fs::create_dir_all(dir.path().join("src")).unwrap();

        let hub_source = (0..20)
            .map(|index| format!("export function hub_{index:02}(): void {{}}\n"))
            .collect::<String>();
        let mut consumer_source = String::from("export function consume(): void {\n");
        for index in 0..19 {
            consumer_source.push_str(&format!("  hub_{index:02}();\n"));
        }
        for index in 0..1_384 {
            consumer_source.push_str(&format!("  missing_{index:04}();\n"));
        }
        consumer_source.push_str("}\n");

        fs::write(dir.path().join("src/hub.ts"), &hub_source).unwrap();
        fs::write(dir.path().join("src/consumer.ts"), consumer_source).unwrap();
        let db = default_db_path(dir.path()).unwrap();
        sync_changed_paths(dir.path(), &db, ["src/hub.ts", "src/consumer.ts"]).unwrap();

        (dir, db, hub_source)
    }

    fn relevant_edge_rows(db: &Path) -> RelevantEdgeRows {
        let store = Store::open(db).unwrap();
        let mut stmt = store
            .connection()
            .prepare(
                r#"SELECT tgt.name, e.id, e.target
                FROM edges e
                JOIN nodes src ON src.id = e.source
                JOIN nodes tgt ON tgt.id = e.target
                WHERE src.file_path = 'src/consumer.ts'
                  AND tgt.file_path = 'src/hub.ts'
                  AND e.kind = 'calls'
                ORDER BY tgt.name"#,
            )
            .unwrap();
        stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                (row.get::<_, i64>(1)?, row.get::<_, String>(2)?),
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    fn irrelevant_unresolved_rows(db: &Path) -> Vec<(String, i64)> {
        let store = Store::open(db).unwrap();
        let mut stmt = store
            .connection()
            .prepare(
                r#"SELECT reference_name, id
                FROM unresolved_refs
                WHERE file_path = 'src/consumer.ts'
                  AND reference_name LIKE 'missing_%'
                ORDER BY reference_name, id"#,
            )
            .unwrap();
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn assert_relevant_edges_were_rebuilt(before: &RelevantEdgeRows, after: &RelevantEdgeRows) {
        assert_eq!(before.len(), 19, "fixture must resolve 19 hub calls");
        assert_eq!(after.len(), 19, "sync must rebuild all 19 hub calls");
        assert_eq!(
            before.keys().collect::<Vec<_>>(),
            after.keys().collect::<Vec<_>>(),
            "sync must preserve the set of relevant call names"
        );
        for (name, (before_id, _)) in before {
            let (after_id, _) = after.get(name).unwrap();
            assert_ne!(
                after_id, before_id,
                "relevant edge {name} must be rebuilt after its target file changes"
            );
        }
    }

    fn assert_irrelevant_rows_are_identical(before: &[(String, i64)], after: &[(String, i64)]) {
        assert_eq!(before.len(), 1_384, "fixture must park 1384 missing calls");
        assert_eq!(
            after.len(),
            before.len(),
            "sync must retain every unrelated unresolved ref"
        );
        for ((before_name, before_id), (after_name, after_id)) in before.iter().zip(after) {
            assert_eq!(
                after_name, before_name,
                "unrelated unresolved refs must retain their deterministic order"
            );
            assert_eq!(
                after_id, before_id,
                "unrelated unresolved row {before_name} must retain row identity"
            );
        }
    }

    /// A body edit of one Rust file leaves the Rust module lane nothing to
    /// do for another: the unrelated file's parked references keep their
    /// rows. A lane that read its marker after the first change would send
    /// every Rust file whole (upstream #3014's lane).
    #[test]
    fn rust_module_lane_leaves_an_unrelated_rust_file_alone_on_a_body_edit() {
        let dir = TestDir::new("watch-rust-modules-narrow");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(dir.path().join("src/lib.rs"), "mod a;\nmod b;\n").unwrap();
        fs::write(
            dir.path().join("src/a.rs"),
            "pub fn x() -> u8 {\n    1\n}\n",
        )
        .unwrap();
        let mut b = String::from("use crate::a::x;\n\npub fn consume() {\n");
        for index in 0..200 {
            b.push_str(&format!("    missing_{index:03}();\n"));
        }
        b.push_str("}\n");
        fs::write(dir.path().join("src/b.rs"), b).unwrap();
        let db = default_db_path(dir.path()).unwrap();
        sync_changed_paths(
            dir.path(),
            &db,
            ["Cargo.toml", "src/lib.rs", "src/a.rs", "src/b.rs"],
        )
        .unwrap();
        let parked = |db: &Path| -> Vec<(String, i64)> {
            let store = Store::open(db).unwrap();
            let mut stmt = store
                .connection()
                .prepare(
                    "SELECT reference_name, id FROM unresolved_refs \
                     WHERE file_path = 'src/b.rs' AND reference_name LIKE 'missing_%' \
                     ORDER BY reference_name, id",
                )
                .unwrap();
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let before = parked(&db);
        assert_eq!(before.len(), 200, "the fixture parks 200 calls");
        fs::write(
            dir.path().join("src/a.rs"),
            "pub fn x() -> u8 {\n    2\n}\n",
        )
        .unwrap();
        sync_changed_paths(dir.path(), &db, ["src/a.rs"]).unwrap();
        assert_eq!(parked(&db), before, "src/b.rs was re-resolved");
    }

    /// A `use` from the standard library walks no module of the project:
    /// one a sync adds (`use std::io;`) touches nothing a project module of
    /// that name (`src/io.rs`) passes on, so the module paths parked on
    /// those names stay as they are.
    #[test]
    fn rust_module_lane_leaves_a_project_namesake_of_a_std_module_alone() {
        let dir = TestDir::new("watch-rust-modules-std");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(dir.path().join("src/lib.rs"), "mod io;\nmod b;\nmod c;\n").unwrap();
        let mut io = String::new();
        let mut b = String::from("pub fn consume() {\n");
        for index in 0..200 {
            io.push_str(&format!("pub fn helper_{index:03}() {{}}\n"));
            b.push_str(&format!("    crate::nowhere::helper_{index:03}();\n"));
        }
        b.push_str("}\n");
        fs::write(dir.path().join("src/io.rs"), io).unwrap();
        fs::write(dir.path().join("src/b.rs"), b).unwrap();
        fs::write(dir.path().join("src/c.rs"), "pub fn run() {}\n").unwrap();
        let db = default_db_path(dir.path()).unwrap();
        sync_changed_paths(
            dir.path(),
            &db,
            [
                "Cargo.toml",
                "src/lib.rs",
                "src/io.rs",
                "src/b.rs",
                "src/c.rs",
            ],
        )
        .unwrap();
        let parked = |db: &Path| -> Vec<(String, i64)> {
            let store = Store::open(db).unwrap();
            let mut stmt = store
                .connection()
                .prepare(
                    "SELECT reference_name, id FROM unresolved_refs \
                     WHERE file_path = 'src/b.rs' AND reference_name LIKE 'crate::nowhere::%' \
                     ORDER BY reference_name, id",
                )
                .unwrap();
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let before = parked(&db);
        assert_eq!(before.len(), 200, "the fixture parks 200 module paths");
        fs::write(
            dir.path().join("src/c.rs"),
            "use std::io;\n\npub fn run() {}\n",
        )
        .unwrap();
        sync_changed_paths(dir.path(), &db, ["src/c.rs"]).unwrap();
        assert_eq!(parked(&db), before, "src/b.rs was re-resolved");
    }

    #[test]
    fn dependent_ref_narrowing_tail_edit_rebuilds_only_relevant_sites() {
        let (dir, db, hub_source) = dependent_ref_narrowing_fixture("watch-ref-narrow-tail");
        let edges_before = relevant_edge_rows(&db);
        let irrelevant_before = irrelevant_unresolved_rows(&db);

        fs::write(
            dir.path().join("src/hub.ts"),
            format!("{hub_source}// tail-only edit\n"),
        )
        .unwrap();
        sync_changed_paths(dir.path(), &db, ["src/hub.ts"]).unwrap();

        let edges_after = relevant_edge_rows(&db);
        let irrelevant_after = irrelevant_unresolved_rows(&db);
        assert_relevant_edges_were_rebuilt(&edges_before, &edges_after);
        for (name, (_, target_before)) in &edges_before {
            assert_eq!(
                &edges_after.get(name).unwrap().1,
                target_before,
                "tail edit must not change target node identity for {name}"
            );
        }
        assert_irrelevant_rows_are_identical(&irrelevant_before, &irrelevant_after);
    }

    #[test]
    fn dependent_ref_narrowing_head_edit_retargets_shifted_nodes_only() {
        let (dir, db, hub_source) = dependent_ref_narrowing_fixture("watch-ref-narrow-head");
        let edges_before = relevant_edge_rows(&db);
        let irrelevant_before = irrelevant_unresolved_rows(&db);

        fs::write(
            dir.path().join("src/hub.ts"),
            format!("// head edit shifts every hub node id\n{hub_source}"),
        )
        .unwrap();
        sync_changed_paths(dir.path(), &db, ["src/hub.ts"]).unwrap();

        let edges_after = relevant_edge_rows(&db);
        let irrelevant_after = irrelevant_unresolved_rows(&db);
        assert_relevant_edges_were_rebuilt(&edges_before, &edges_after);

        let store = Store::open(&db).unwrap();
        let new_targets = store
            .nodes_by_file_path("src/hub.ts")
            .unwrap()
            .into_iter()
            .map(|node| (node.name, node.id))
            .collect::<BTreeMap<_, _>>();
        let old_targets = edges_before
            .values()
            .map(|(_, target)| target.clone())
            .collect::<BTreeSet<_>>();
        for (name, (_, target_after)) in &edges_after {
            assert_eq!(
                new_targets.get(name),
                Some(target_after),
                "head edit must retarget {name} to the shifted node id"
            );
            assert!(
                !old_targets.contains(target_after),
                "head edit must not leave {name} pointing at an old target id"
            );
        }
        for old_target in old_targets {
            let count = store
                .connection()
                .query_row(
                    "SELECT COUNT(*) FROM nodes WHERE id = ?1",
                    [old_target],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap();
            assert_eq!(count, 0, "old shifted target nodes must be absent");
        }
        assert_irrelevant_rows_are_identical(&irrelevant_before, &irrelevant_after);
    }

    #[test]
    fn dependent_file_is_re_resolved_when_its_import_target_changes() {
        // Given: a helper module and a consumer that imports it, both indexed.
        let dir = TestDir::new("watch-dependents");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src/helper.ts"),
            "export function help() { return 1; }\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/consumer.ts"),
            "import { help } from './helper';\nexport function use() { return help(); }\n",
        )
        .unwrap();
        let db = default_db_path(dir.path()).unwrap();
        sync_changed_paths(dir.path(), &db, ["src/helper.ts", "src/consumer.ts"]).unwrap();

        // When: only the helper changes (adds a symbol) and is re-synced alone,
        // driving the dependent-refresh path for the untouched consumer.
        fs::write(
            dir.path().join("src/helper.ts"),
            "export function help() { return 2; }\nexport function extra() { return 3; }\n",
        )
        .unwrap();
        let outcome = sync_changed_paths(dir.path(), &db, ["src/helper.ts"]).unwrap();

        // Then: the helper is reindexed and the sync completes without error,
        // having walked the dependents/refresh machinery.
        assert_eq!(outcome.files_reindexed, 1);
        assert_eq!(outcome.changed_paths, vec!["src/helper.ts".to_string()]);
    }

    #[test]
    fn framework_sweep_does_not_grow_unresolved_refs_across_heal_cycles() {
        // Given: an indexed Godot project (autoload + signal-handler refs produce
        // framework `unresolved_refs`), with the #1187 marker set so every sync
        // triggers the orphan sweep.
        let dir = TestDir::new("watch-godot-sweep");
        fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
        fs::write(
            dir.path().join("project.godot"),
            "config_version=5\n\n[application]\n\nconfig/name=\"Sweep Fixture\"\n\n[autoload]\n\nGameFlow=\"*res://game_flow.gd\"\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("game_flow.gd"),
            "extends Node\n\nfunc return_to_map() -> void:\n\tpass\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("stage_manager.gd"),
            "extends Node\n\nfunc _ready() -> void:\n\tvar button := Button.new()\n\tbutton.pressed.connect(_on_pressed.bind(button))\n\nfunc _goto_map() -> void:\n\tGameFlow.return_to_map()\n\nfunc _on_pressed(source) -> void:\n\tpass\n",
        )
        .unwrap();
        let db = default_db_path(dir.path()).unwrap();
        sync_project_once(dir.path()).unwrap();

        let baseline = {
            let store = Store::open(&db).unwrap();
            store.set_resolution_incomplete().unwrap();
            store.unresolved_refs_count().unwrap()
        };

        // When: two bare no-change syncs run the sweep back-to-back.
        sync_project_once(dir.path()).unwrap();
        let after_first = Store::open(&db).unwrap().unresolved_refs_count().unwrap();
        sync_project_once(dir.path()).unwrap();
        let after_second = Store::open(&db).unwrap().unresolved_refs_count().unwrap();

        // Then: the row count never grows — the sweep re-resolves the existing
        // framework refs instead of re-injecting duplicate ones.
        assert_eq!(
            after_first, baseline,
            "first sweep must not grow unresolved_refs (no duplicate framework rows)"
        );
        assert_eq!(
            after_second, baseline,
            "repeated sweeps must stay idempotent (no accumulation across heal cycles)"
        );
    }

    #[test]
    fn sync_project_once_scans_and_removes_absent_tracked_files() {
        // Given: a project with two source files indexed via a full scan.
        let dir = TestDir::new("watch-once");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
        fs::write(
            dir.path().join("src/a.ts"),
            "export function a() { return 1; }\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/b.ts"),
            "export function b() { return 2; }\n",
        )
        .unwrap();
        let first = sync_project_once(dir.path()).unwrap();
        assert!(
            first.files_reindexed >= 2,
            "both files indexed on first scan"
        );

        // When: one file is deleted and a full cold sync runs again — the
        // deletion is discovered by diffing tracked files against the scan set.
        fs::remove_file(dir.path().join("src/b.ts")).unwrap();
        let second = sync_project_once(dir.path()).unwrap();

        // Then: the absent tracked file is removed and the surviving file is
        // skipped as unchanged.
        assert_eq!(second.files_removed, 1);
        assert!(second.changed_paths.contains(&"src/b.ts".to_string()));
    }

    #[test]
    fn sync_project_once_with_progress_reports_monotonic_progress() {
        // Given: a project with a couple of source files.
        let dir = TestDir::new("watch-progress");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::create_dir_all(dir.path().join(".codegraph")).unwrap();
        fs::write(
            dir.path().join("src/a.ts"),
            "export function a() { return 1; }\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/b.ts"),
            "export function b() { return 2; }\n",
        )
        .unwrap();

        // When: a progress-reporting sync runs, recording each (done, total).
        let updates = std::cell::RefCell::new(Vec::new());
        sync_project_once_with_progress(dir.path(), |done, total| {
            updates.borrow_mut().push((done, total));
        })
        .unwrap();

        // Then: progress is non-empty, done never exceeds total, and the final
        // done equals total (every candidate was reported).
        let updates = updates.into_inner();
        assert!(!updates.is_empty(), "progress callback must fire");
        let total = updates[0].1;
        assert!(updates.iter().all(|(done, t)| *done <= *t && *t == total));
        assert_eq!(updates.last().unwrap().0, total);
    }

    #[test]
    fn node_names_in_file_returns_stored_symbol_names() {
        // Given: an indexed source file with a named export.
        let dir = TestDir::new("watch-node-names");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src/app.ts"),
            "export function answer() { return 42; }\n",
        )
        .unwrap();
        let db = default_db_path(dir.path()).unwrap();
        sync_changed_paths(dir.path(), &db, ["src/app.ts"]).unwrap();

        // When: the stored node names for that file are queried.
        let store = Store::open(&db).unwrap();
        let names = node_names_in_file(&store, "src/app.ts").unwrap();

        // Then: the exported symbol name is present.
        assert!(
            names.contains("answer"),
            "stored node names should include the exported symbol, got {names:?}"
        );
    }

    #[test]
    fn candidate_changes_ignore_a_move_and_catch_everything_else() {
        use codegraph_core::types::{Language, NodeKind};

        // Given: one `add` function, described by its id, line and export flag.
        let node = |id: &str, line: i64, exported: bool| Node {
            id: id.to_string(),
            kind: NodeKind::Function,
            name: "add".to_string(),
            qualified_name: "add".to_string(),
            file_path: "src/math.ts".to_string(),
            language: Language::TypeScript,
            start_line: line,
            end_line: line + 2,
            start_column: 0,
            end_column: 1,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: exported,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: line,
        };
        let changed = |before: &[Node], after: &[Node]| {
            let mut names = ChangedNames::default();
            names.note_candidates(before, after);
            assert!(names.candidates.is_subset(&names.any));
            names.candidates
        };

        // Then: a move (new id, lines and timestamp, nothing else) is no candidate change.
        assert!(
            changed(
                &[node("function:a", 1, true)],
                &[node("function:b", 9, true)]
            )
            .is_empty()
        );
        // And: an `export` added on the same line keeps the id and still counts.
        assert!(
            changed(
                &[node("function:a", 1, false)],
                &[node("function:a", 1, true)]
            )
            .contains("add")
        );
        // And: a node arriving counts, and so does one of two identical nodes leaving.
        assert!(changed(&[], &[node("function:a", 1, true)]).contains("add"));
        assert!(
            changed(
                &[node("function:a", 1, true), node("function:b", 9, true)],
                &[node("function:a", 1, true)],
            )
            .contains("add")
        );
    }

    #[test]
    fn interrupted_index_heals_on_bare_sync_and_clears_marker() {
        use codegraph_core::types::{EdgeKind, Language, UnresolvedRef};

        // Given: an index whose full-resolution pass was interrupted — a
        // genuinely-resolvable ref is parked in unresolved_refs with no edge, and
        // the #1187 incomplete-resolution marker is set (the crash signature).
        let dir = TestDir::new("watch-heal-orphan");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src/math.ts"),
            "export function add(a: number, b: number): number { return a + b; }\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/app.ts"),
            "import { add } from './math';\nexport function run(): number { return add(1, 2); }\n",
        )
        .unwrap();
        let db = default_db_path(dir.path()).unwrap();

        // Index both files so nodes exist, then simulate the interruption by
        // deleting the resolved Calls edge, re-parking its unresolved ref, and
        // setting the marker.
        sync_changed_paths(dir.path(), &db, ["src/math.ts", "src/app.ts"]).unwrap();
        let caller_id = {
            let store = Store::open(&db).unwrap();
            store
                .nodes_by_file_path("src/app.ts")
                .unwrap()
                .into_iter()
                .find(|n| n.name == "run")
                .expect("run node")
                .id
        };
        {
            let mut store = Store::open(&db).unwrap();
            store.delete_resolved_edges_from_file("src/app.ts").unwrap();
            store
                .insert_unresolved_refs(&[UnresolvedRef {
                    id: None,
                    from_node_id: caller_id.clone(),
                    reference_name: "add".to_string(),
                    reference_kind: EdgeKind::Calls,
                    line: 2,
                    col: 0,
                    candidates: None,
                    file_path: "src/app.ts".to_string(),
                    language: Language::TypeScript,
                    is_function_ref: false,
                    reference_subkind: None,
                }])
                .unwrap();
            store.set_resolution_incomplete().unwrap();
        }

        // When: a bare no-change sync runs (no path is dirty on disk).
        let outcome = sync_changed_paths(dir.path(), &db, Vec::<String>::new()).unwrap();
        assert_eq!(outcome.files_reindexed, 0, "no file changed");
        // The sweep's work is reported, so a recovering sync is not a no-op
        // (upstream #1360).
        assert_eq!(
            (
                outcome.pending_refs_processed,
                outcome.pending_refs_resolved,
                outcome.pending_refs_unresolved
            ),
            (1, 1, 0)
        );

        // Then: the orphaned ref is swept into a Calls edge and the marker clears.
        let store = Store::open(&db).unwrap();
        assert!(
            !store.is_resolution_incomplete().unwrap(),
            "sweep must clear the #1187 marker"
        );
        let edges = store
            .edges_by_source_kind(&caller_id, Some(EdgeKind::Calls))
            .unwrap();
        assert!(
            !edges.is_empty(),
            "the orphaned add() call edge must be recovered by the sweep"
        );
    }

    #[test]
    fn healthy_sync_leaves_marker_absent_and_unresolvable_rows_parked() {
        // Given: a healthy index (no marker) with a legitimately-unresolvable ref
        // to an external symbol — Rust retains such rows as #1240 retry state.
        let dir = TestDir::new("watch-healthy-noheal");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src/app.ts"),
            "export function run(): void { externalMissing(); }\n",
        )
        .unwrap();
        let db = default_db_path(dir.path()).unwrap();
        sync_changed_paths(dir.path(), &db, ["src/app.ts"]).unwrap();

        // When: a bare no-change sync runs.
        let before = {
            let store = Store::open(&db).unwrap();
            (
                store.is_resolution_incomplete().unwrap(),
                store.unresolved_refs_count().unwrap(),
            )
        };
        let outcome = sync_changed_paths(dir.path(), &db, Vec::<String>::new()).unwrap();

        // Then: no marker was set, nothing was swept, and the retained
        // unresolvable rows are untouched (#1240 retry state preserved).
        assert_eq!(outcome.files_reindexed, 0);
        assert_eq!(outcome.pending_refs_processed, 0, "no sweep ran");
        assert!(!before.0, "a healthy index must not carry the marker");
        let store = Store::open(&db).unwrap();
        assert!(!store.is_resolution_incomplete().unwrap());
        assert_eq!(
            store.unresolved_refs_count().unwrap(),
            before.1,
            "unresolvable retry rows must survive a healthy sync"
        );
    }

    /// Write this project's CURRENT-ROOT `config.toml` — the only config a sync
    /// consults.
    fn write_project_config(project_root: &Path, contents: &str) {
        let paths = index_paths(project_root).expect("resolve project paths");
        fs::create_dir_all(paths.current_root()).unwrap();
        fs::write(paths.config_toml(), contents).unwrap();
    }

    #[test]
    fn sync_project_once_indexes_gitignored_dir_named_in_include() {
        // #1063: a gitignored first-party dir named in `[indexing] include` is
        // indexed on a full `codegraph sync`. The config is THIS project's own
        // current-root `config.toml`, loaded per operation, so the assertion is
        // unconditional — no process-global singleton can hold another project's
        // settings.
        let dir = TestDir::new("watch-once-include");
        fs::write(dir.path().join(".gitignore"), "Tools/\n").unwrap();
        write_project_config(
            dir.path(),
            "[app]\nname = \"p\"\n\n[indexing]\ninclude = [\"Tools/\"]\n",
        );
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::create_dir_all(dir.path().join("Tools")).unwrap();
        fs::write(
            dir.path().join("src/app.ts"),
            "export function a() { return 1; }\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("Tools/helper.ts"),
            "export function help() { return 2; }\n",
        )
        .unwrap();

        let outcome = sync_project_once(dir.path()).unwrap();
        assert!(
            outcome
                .changed_paths
                .contains(&"Tools/helper.ts".to_string())
        );
        let store = Store::open(&default_db_path(dir.path()).unwrap()).unwrap();
        assert!(
            store.file_by_path("Tools/helper.ts").unwrap().is_some(),
            "gitignored Tools/ named in include must be indexed on sync"
        );
    }

    /// Two projects synced by ONE process use their OWN current-root configs:
    /// only the project whose config names `Tools/` indexes its gitignored dir.
    #[test]
    fn two_projects_in_one_process_use_their_own_configs() {
        let alpha = TestDir::new("watch-scope-alpha");
        let beta = TestDir::new("watch-scope-beta");
        for project in [alpha.path(), beta.path()] {
            fs::write(project.join(".gitignore"), "Tools/\n").unwrap();
            fs::create_dir_all(project.join("Tools")).unwrap();
            fs::write(
                project.join("Tools/helper.ts"),
                "export function help() { return 2; }\n",
            )
            .unwrap();
        }
        write_project_config(
            alpha.path(),
            "[app]\nname = \"alpha\"\n\n[indexing]\ninclude = [\"Tools/\"]\n",
        );
        write_project_config(beta.path(), "[app]\nname = \"beta\"\n");

        let alpha_outcome = sync_project_once(alpha.path()).unwrap();
        let beta_outcome = sync_project_once(beta.path()).unwrap();
        assert!(
            alpha_outcome
                .changed_paths
                .contains(&"Tools/helper.ts".to_string()),
            "alpha's own include must apply: {alpha_outcome:?}"
        );
        assert!(
            !beta_outcome
                .changed_paths
                .contains(&"Tools/helper.ts".to_string()),
            "beta must not inherit alpha's include: {beta_outcome:?}"
        );
    }

    /// A project-declared custom extension is indexed by a sync AND handled by
    /// the incremental path, proving the current-root `codegraph.json` overrides
    /// reach both scan and watcher gating.
    #[test]
    fn project_extension_overrides_reach_scan_and_incremental_sync() {
        let dir = TestDir::new("watch-ext-override");
        let paths = index_paths(dir.path()).expect("resolve project paths");
        fs::create_dir_all(paths.current_root()).unwrap();
        fs::write(
            paths.extension_config(),
            "{\"extensions\":{\".myext\":\"lua\"}}",
        )
        .unwrap();
        fs::write(dir.path().join("plugin.myext"), "local x = 1\n").unwrap();

        let full = sync_project_once(dir.path()).unwrap();
        assert!(
            full.changed_paths.contains(&"plugin.myext".to_string()),
            "a project-declared extension must be indexed: {full:?}"
        );

        fs::write(dir.path().join("plugin.myext"), "local x = 2\n").unwrap();
        let incremental = sync_changed_paths(
            dir.path(),
            default_db_path(dir.path()).unwrap(),
            ["plugin.myext"],
        )
        .unwrap();
        assert_eq!(
            incremental.files_reindexed, 1,
            "the incremental path must handle it too: {incremental:?}"
        );
    }

    #[test]
    fn sync_changed_paths_reloads_include_for_gitignored_file() {
        // #1063 plus hot reload: each incremental sync reloads the project's
        // current config, so adding an include rule makes a previously ignored
        // gitignored file eligible without restarting the watcher.
        let dir = TestDir::new("watch-incr-include");
        fs::write(dir.path().join(".gitignore"), "Tools/\n").unwrap();
        fs::create_dir_all(dir.path().join("Tools")).unwrap();
        fs::write(
            dir.path().join("Tools/helper.ts"),
            "export function help() { return 1; }\n",
        )
        .unwrap();
        let db = default_db_path(dir.path()).unwrap();

        // Without include: the gitignored file is ignored by the policy gate.
        let plain = sync_changed_paths(dir.path(), &db, ["Tools/helper.ts"]).unwrap();
        assert_eq!(plain.files_reindexed, 0);
        assert!(plain.files_ignored >= 1);

        write_project_config(
            dir.path(),
            "[app]\nname = \"p\"\n\n[indexing]\ninclude = [\"Tools/\"]\n",
        );
        // With the newly loaded include: the same file is handled and reindexed.
        let included = sync_changed_paths(dir.path(), &db, ["Tools/helper.ts"]).unwrap();
        assert_eq!(included.files_reindexed, 1);
        assert!(
            included
                .changed_paths
                .contains(&"Tools/helper.ts".to_string())
        );
    }

    #[test]
    fn incremental_sync_removes_newly_excluded_file_and_can_readmit_it() {
        let dir = TestDir::new("watch-incr-scope-reload");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src/app.ts"),
            "export function before() { return 1; }\n",
        )
        .unwrap();
        let db = default_db_path(dir.path()).unwrap();

        let initial = sync_changed_paths(dir.path(), &db, ["src/app.ts"]).unwrap();
        assert_eq!(initial.files_reindexed, 1);

        write_project_config(
            dir.path(),
            "[app]\nname = \"p\"\n\n[indexing]\nexclude = [\"src/app.ts\"]\n",
        );
        let excluded = sync_changed_paths(dir.path(), &db, ["src/app.ts"]).unwrap();
        assert_eq!(excluded.files_removed, 1);
        assert!(
            Store::open(&db)
                .unwrap()
                .file_by_path("src/app.ts")
                .unwrap()
                .is_none(),
            "a queued event must not re-admit a file excluded by the current scope"
        );

        write_project_config(dir.path(), "[app]\nname = \"p\"\n");
        let readmitted = sync_changed_paths(dir.path(), &db, ["src/app.ts"]).unwrap();
        assert_eq!(readmitted.files_reindexed, 1);
        assert!(
            Store::open(&db)
                .unwrap()
                .file_by_path("src/app.ts")
                .unwrap()
                .is_some(),
            "removing the exclusion must make the same on-disk file indexable again"
        );
    }

    /// Rewrite the authoritative state slot's built version so the namespace
    /// classifies `Outdated` while its database stays byte-identical.
    fn stage_outdated(dir: &TestDir) -> u64 {
        let paths = index_paths(dir.path()).unwrap();
        let built = codegraph_store::CURRENT_EXTRACTION_VERSION - 1;
        let identity = paths.project_identity();
        let checksum = codegraph_store::checksum_hex(
            77,
            codegraph_store::CURRENT_STORAGE_PROTOCOL,
            built,
            "current",
            identity,
        );
        let body = format!(
            "{{\"sequence\":77,\"storageProtocol\":{},\"extractionVersion\":{built},\
             \"phase\":\"current\",\"projectIdentity\":\"{identity}\",\"checksum\":\"{checksum}\"}}\n",
            codegraph_store::CURRENT_STORAGE_PROTOCOL,
        );
        let [slot0, slot1] = paths.state_slots();
        fs::write(&slot0, body).unwrap();
        let _ = fs::remove_file(&slot1);
        assert_eq!(
            Store::extraction_status(&paths),
            codegraph_store::ExtractionStatus::Outdated { built }
        );
        built
    }

    /// The upgrade a daemon runs before it serves (ahead of its startup gate
    /// for an outdated index, after the gate refused a replaced database)
    /// rebuilds an index an older extraction version built and one whose
    /// database is not the one its state slot published, and leaves every
    /// other namespace as it is.
    mod daemon_upgrade {
        use super::*;
        use codegraph_store::{
            CURRENT_EXTRACTION_VERSION, CURRENT_STORAGE_PROTOCOL, EXTRACTION_VERSION_KEY,
            NAMESPACE_BINDING_KEY, ReplacedReason, checksum_hex,
        };

        const HOME: (&str, &str) = (
            "src/home.ts",
            "export function homeOfTheUpgrade(): number {\n  return 1;\n}\n",
        );
        const OTHER: (&str, &str) = (
            "src/other.ts",
            "export function otherOfTheUpgrade(): number {\n  return 2;\n}\n",
        );

        fn deadline() -> Instant {
            Instant::now() + Duration::from_secs(10)
        }

        fn paths(dir: &TestDir) -> IndexPaths {
            index_paths(dir.path()).unwrap()
        }

        /// A namespace holding `file`, synced the way a daemon's catch-up does.
        fn synced(name: &str, file: (&str, &str)) -> TestDir {
            let dir = TestDir::new(&format!("daemon-upgrade-{name}"));
            write_files(dir.path(), &[file]);
            sync_project_once(dir.path()).unwrap();
            assert_no_sidecars(&dir);
            dir
        }

        fn assert_no_sidecars(dir: &TestDir) {
            for suffix in ["-wal", "-shm"] {
                let mut sidecar = paths(dir).current_db().into_os_string();
                sidecar.push(suffix);
                let sidecar = PathBuf::from(sidecar);
                assert!(!sidecar.exists(), "{} must not exist", sidecar.display());
            }
        }

        /// The state a status probe reports: unlike the slot classifier, it
        /// reads the database, so it sees `Replaced`.
        fn probed(dir: &TestDir) -> Option<ExtractionStatus> {
            Store::open_for_status(&paths(dir), deadline(), || false)
                .unwrap()
                .status
        }

        /// Runs `sql` on `dir`'s own database; closing it folds the write into
        /// the main file.
        fn edit_database(dir: &TestDir, sql: &str, key: &str) {
            let connection = rusqlite::Connection::open(paths(dir).current_db()).unwrap();
            assert_eq!(connection.execute(sql, [key]).unwrap(), 1, "{sql} {key}");
            connection.close().unwrap();
            assert_no_sidecars(dir);
        }

        /// `from`'s database renamed over `into`'s, `into`'s state slots kept.
        fn swap_database(from: &TestDir, into: &TestDir) {
            let target = paths(into).current_db();
            let staged = target.with_file_name(".swap.tmp");
            fs::copy(paths(from).current_db(), &staged).unwrap();
            fs::rename(&staged, &target).unwrap();
        }

        /// Runs the daemon's upgrade over `dir` and returns what keeps it from
        /// being a rebuild into a `Current` namespace that holds `file` and
        /// whose state slot names the binding its database records.
        fn not_rebuilt(dir: &TestDir, file: &str) -> Option<String> {
            match upgrade_outdated_index_once(dir.path()) {
                Ok(OutdatedUpgrade::Upgraded(_)) => {}
                Ok(OutdatedUpgrade::Skipped(reason)) => {
                    return Some(format!("the daemon's upgrade skipped it: {reason}"));
                }
                Err(error) => return Some(format!("the daemon's upgrade failed: {error:#}")),
            }
            let status = probed(dir);
            if status != Some(ExtractionStatus::Current) {
                return Some(format!("the upgrade left it {status:?}"));
            }
            let paths = paths(dir);
            let store = Store::open_for_read(&paths, deadline(), || false).unwrap();
            if store.file_by_path(file).unwrap().is_none() {
                return Some(format!("the rebuild did not index {file}"));
            }
            let recorded = store.get_project_metadata(NAMESPACE_BINDING_KEY).unwrap();
            let bound = classify(&paths)
                .authoritative()
                .and_then(|slot| slot.record.database_binding.clone());
            (bound.is_none() || bound != recorded).then(|| {
                format!("the state slot names {bound:?}, the database records {recorded:?}")
            })
        }

        #[test]
        fn an_outdated_index_is_rebuilt() {
            let dir = synced("outdated", HOME);
            stage_outdated(&dir);
            if let Some(miss) = not_rebuilt(&dir, HOME.0) {
                panic!("outdated: {miss}");
            }
        }

        /// A database swapped in from another namespace, one that lost its
        /// binding, and one that lost its extraction stamp.
        #[test]
        fn a_replaced_database_is_rebuilt() {
            let swapped = synced("swapped", HOME);
            let other = synced("swapped-other", OTHER);
            swap_database(&other, &swapped);
            let unbound = synced("binding-lost", HOME);
            let delete = "DELETE FROM project_metadata WHERE key = ?1";
            edit_database(&unbound, delete, NAMESPACE_BINDING_KEY);
            let unstamped = synced("stamp-lost", HOME);
            edit_database(&unstamped, delete, EXTRACTION_VERSION_KEY);
            let cases = [
                ("swapped", &swapped, ReplacedReason::BindingMismatch),
                ("binding lost", &unbound, ReplacedReason::BindingMissing),
                ("stamp lost", &unstamped, ReplacedReason::StampMissing),
            ];
            for (case, dir, reason) in cases {
                assert_eq!(
                    probed(dir),
                    Some(ExtractionStatus::Replaced { reason }),
                    "{case}: the case starts replaced"
                );
            }

            let misses: Vec<String> = cases
                .iter()
                .filter_map(|(case, dir, _)| {
                    not_rebuilt(dir, HOME.0).map(|m| format!("{case}: {m}"))
                })
                .collect();
            assert!(misses.is_empty(), "{}", misses.join("\n"));
            let store = Store::open_for_read(&paths(&swapped), deadline(), || false).unwrap();
            assert!(
                store.file_by_path(OTHER.0).unwrap().is_none(),
                "the rebuild must drop the swapped-in database's file"
            );
        }

        /// Writes one state slot naming `phase` at `extraction_version` and
        /// removes the other.
        fn stage_slot(dir: &TestDir, extraction_version: u64, phase: &str) {
            let paths = paths(dir);
            let identity = paths.project_identity();
            let protocol = CURRENT_STORAGE_PROTOCOL;
            let checksum = checksum_hex(77, protocol, extraction_version, phase, identity);
            let [slot0, slot1] = paths.state_slots();
            let body = format!(
                "{{\"sequence\":77,\"storageProtocol\":{protocol},\
                 \"extractionVersion\":{extraction_version},\"phase\":\"{phase}\",\
                 \"projectIdentity\":\"{identity}\",\"checksum\":\"{checksum}\"}}\n"
            );
            fs::write(&slot0, body).unwrap();
            let _ = fs::remove_file(&slot1);
        }

        /// Every byte the upgrade could change: the database, both state slots
        /// and the tombstone.
        fn namespace_bytes(dir: &TestDir) -> Vec<Option<Vec<u8>>> {
            let paths = paths(dir);
            let [slot0, slot1] = paths.state_slots();
            [paths.current_db(), slot0, slot1, paths.tombstone()]
                .iter()
                .map(|path| fs::read(path).ok())
                .collect()
        }

        /// A current index, an interrupted build, an `uninit --force`, a
        /// namespace without state slots, one a newer release wrote, and one
        /// whose state slot cannot be read: the upgrade skips each and changes
        /// none of its bytes.
        #[test]
        fn every_other_namespace_is_left_as_it_is() {
            let current = synced("current", HOME);
            let building = synced("building", HOME);
            stage_slot(&building, CURRENT_EXTRACTION_VERSION, "building");
            let uninitialized = synced("uninitialized", HOME);
            codegraph_store::uninit_index(&paths(&uninitialized), deadline(), || false).unwrap();
            let missing = synced("missing", HOME);
            for slot in paths(&missing).state_slots() {
                let _ = fs::remove_file(slot);
            }
            let future = synced("future", HOME);
            stage_slot(&future, CURRENT_EXTRACTION_VERSION + 1, "current");
            let corrupt = synced("corrupt", HOME);
            let [slot0, slot1] = paths(&corrupt).state_slots();
            fs::write(&slot0, "{ not a state slot").unwrap();
            let _ = fs::remove_file(&slot1);

            let built = CURRENT_EXTRACTION_VERSION;
            for (case, dir, starts) in [
                ("current", &current, Some(ExtractionStatus::Current)),
                (
                    "building",
                    &building,
                    Some(ExtractionStatus::Building { built }),
                ),
                (
                    "uninitialized",
                    &uninitialized,
                    Some(ExtractionStatus::Uninitialized),
                ),
                ("missing", &missing, Some(ExtractionStatus::Missing)),
                (
                    "future",
                    &future,
                    Some(ExtractionStatus::Future { built: built + 1 }),
                ),
                ("corrupt", &corrupt, None),
            ] {
                let status = Store::extraction_status(&paths(dir));
                match &starts {
                    Some(starts) => assert_eq!(&status, starts, "{case}: the case's start"),
                    None => assert!(
                        matches!(status, ExtractionStatus::Corrupt { .. }),
                        "{case}: the case starts corrupt, not {status}"
                    ),
                }
                let bytes = namespace_bytes(dir);
                match upgrade_outdated_index_once(dir.path()) {
                    Ok(OutdatedUpgrade::Skipped(_)) => {}
                    other => panic!("{case}: the daemon's upgrade must skip it, got {other:?}"),
                }
                assert_eq!(Store::extraction_status(&paths(dir)), status, "{case}");
                assert!(
                    namespace_bytes(dir) == bytes,
                    "{case}: the daemon's upgrade changed the namespace"
                );
            }
        }

        /// A current index whose state slot predates bindings is served as it
        /// is, so the upgrade does not rebuild it; binding it on the way, one
        /// publication, is allowed.
        #[test]
        fn an_index_whose_slot_predates_bindings_is_not_rebuilt() {
            let dir = synced("slot-unbound", HOME);
            let slot = classify(&paths(&dir)).authoritative().cloned().unwrap();
            let record = &slot.record;
            let unbound = format!(
                "{{\"sequence\":{},\"storageProtocol\":{},\"extractionVersion\":{},\
                 \"phase\":\"{}\",\"projectIdentity\":\"{}\",\"checksum\":\"{}\"}}",
                record.sequence,
                record.storage_protocol,
                record.extraction_version,
                record.phase_raw,
                record.project_identity,
                record.checksum
            );
            fs::write(&slot.path, unbound).unwrap();
            assert_eq!(probed(&dir), Some(ExtractionStatus::Current));

            match upgrade_outdated_index_once(dir.path()) {
                Ok(OutdatedUpgrade::Skipped(_)) => {}
                other => panic!("the daemon's upgrade must not rebuild it, got {other:?}"),
            }
            let after = classify(&paths(&dir))
                .authoritative()
                .map(|slot| slot.record.sequence);
            assert!(
                after.is_some_and(|after| after <= record.sequence + 1),
                "sequence {} became {after:?}: more than one publication",
                record.sequence
            );
            assert_eq!(probed(&dir), Some(ExtractionStatus::Current));
        }
    }

    #[test]
    fn incremental_sync_writes_the_generated_flag_both_ways() {
        // Given: an indexed hand-written Go file whose row reads 0.
        let dir = TestDir::new("watch-generated-incremental");
        let target = dir.path().join("payroll.go");
        fs::write(
            &target,
            "package payroll\n\nfunc ComputePay() int64 { return 1 }\n",
        )
        .unwrap();
        let db = default_db_path(dir.path()).unwrap();
        sync_changed_paths(dir.path(), &db, ["payroll.go"]).unwrap();
        assert!(!read_generated(dir.path(), "payroll.go"));

        // When: an edit ADDS a generation banner and the incremental sync runs.
        fs::write(
            &target,
            "// Code generated by fkit-crud. DO NOT EDIT.\n\npackage payroll\n\nfunc ComputePay() int64 { return 1 }\n",
        )
        .unwrap();
        sync_changed_paths(dir.path(), &db, ["payroll.go"]).unwrap();

        // Then: the stored verdict flips 0 -> 1 through the real sync path.
        assert!(
            read_generated(dir.path(), "payroll.go"),
            "adding a banner must flip the stored flag to 1"
        );

        // And removing the banner flips it BACK, which re-tests the
        // `DO UPDATE SET` half through sync rather than through the store test.
        fs::write(
            &target,
            "package payroll\n\nfunc ComputePay() int64 { return 2 }\n",
        )
        .unwrap();
        sync_changed_paths(dir.path(), &db, ["payroll.go"]).unwrap();
        assert!(
            !read_generated(dir.path(), "payroll.go"),
            "removing the banner must flip the stored flag back to 0"
        );
    }

    #[test]
    fn outdated_rebuild_writes_the_generated_flag() {
        // Given: a banner-marked file and a hand-written sibling, indexed and then
        // marked Outdated so the next sync escalates into `migrate_project`.
        let dir = TestDir::new("watch-generated-migrate");
        fs::write(
            dir.path().join("payroll.go"),
            "// Code generated by fkit-crud. DO NOT EDIT.\n\npackage payroll\n\nfunc ComputePay() int64 { return 1 }\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("payroll_usecase.go"),
            "package payroll\n\nfunc ComputeNet() int64 { return 2 }\n",
        )
        .unwrap();
        sync_project_once(dir.path()).unwrap();
        stage_outdated(&dir);

        // When: the cold full sync runs, which is the path an existing index
        // actually takes when it upgrades (migrate.rs, NOT main.rs).
        sync_project_once(dir.path()).unwrap();

        // Then: the rebuild wrote the real verdict, not a hardcoded false. This is
        // the assertion that fails if write path 3 is left filling `false`.
        assert!(
            read_generated(dir.path(), "payroll.go"),
            "the Outdated rebuild must write generated = 1 for a banner-marked file"
        );
        assert!(
            !read_generated(dir.path(), "payroll_usecase.go"),
            "the Outdated rebuild must leave a hand-written file at 0"
        );
    }

    fn read_generated(project_root: &Path, relative: &str) -> bool {
        let paths = index_paths(project_root).unwrap();
        let store =
            Store::open_for_read(&paths, Instant::now() + Duration::from_secs(10), || false)
                .unwrap();
        store
            .file_by_path(relative)
            .unwrap()
            .unwrap_or_else(|| panic!("{relative} must have a file row"))
            .generated
    }

    #[test]
    fn watcher_sync_on_outdated_namespace_migrates_every_file_without_skips() {
        // Given: an indexed project whose namespace is then marked as built by an
        // OLDER extraction version, with every source byte unchanged.
        let dir = TestDir::new("watch-outdated-migrate");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src/alpha.ts"),
            "export function alpha() { return 1; }\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/beta.ts"),
            "export function beta() { return 2; }\n",
        )
        .unwrap();
        let db = default_db_path(dir.path()).unwrap();
        let first = sync_changed_paths(dir.path(), &db, ["src/alpha.ts", "src/beta.ts"]).unwrap();
        assert_eq!(first.files_reindexed, 2);
        stage_outdated(&dir);

        // When: the watcher's incremental entry point runs for ONE changed path.
        let outcome = sync_changed_paths(dir.path(), &db, ["src/alpha.ts"]).unwrap();

        // Then: it escalated to a full migration — every candidate was processed,
        // nothing was skipped as unchanged, changed_paths is the sorted full set,
        // and the namespace is a readable Current again.
        assert_eq!(outcome.files_skipped_unchanged, 0);
        assert_eq!(outcome.files_reindexed, 2);
        assert_eq!(
            outcome.changed_paths,
            vec!["src/alpha.ts".to_string(), "src/beta.ts".to_string()]
        );
        let paths = index_paths(dir.path()).unwrap();
        assert_eq!(
            Store::extraction_status(&paths),
            codegraph_store::ExtractionStatus::Current
        );
        let store =
            Store::open_for_read(&paths, Instant::now() + Duration::from_secs(10), || false)
                .unwrap();
        assert!(store.file_by_path("src/beta.ts").unwrap().is_some());
    }

    #[test]
    fn full_sync_on_outdated_namespace_migrates_and_drops_absent_files() {
        // Given: two indexed files, one of which is then deleted, over a
        // namespace marked Outdated.
        let dir = TestDir::new("watch-outdated-full");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src/alpha.ts"),
            "export function alpha() { return 1; }\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/beta.ts"),
            "export function beta() { return 2; }\n",
        )
        .unwrap();
        sync_project_once(dir.path()).unwrap();
        fs::remove_file(dir.path().join("src/beta.ts")).unwrap();
        stage_outdated(&dir);

        // When: the cold full sync runs.
        let outcome = sync_project_once(dir.path()).unwrap();

        // Then: migration re-extracted the surviving file with no skips and the
        // absent file is gone from the fresh database.
        assert_eq!(outcome.files_skipped_unchanged, 0);
        assert_eq!(outcome.changed_paths, vec!["src/alpha.ts".to_string()]);
        let paths = index_paths(dir.path()).unwrap();
        let store =
            Store::open_for_read(&paths, Instant::now() + Duration::from_secs(10), || false)
                .unwrap();
        assert!(store.file_by_path("src/beta.ts").unwrap().is_none());
    }

    #[test]
    fn incremental_sync_rejects_a_database_outside_the_resolved_namespace() {
        // Given: an initialized project and a database path that is NOT its
        // resolved database.
        let dir = TestDir::new("watch-foreign-db");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src/app.ts"),
            "export function app() { return 1; }\n",
        )
        .unwrap();
        let foreign = dir.path().join("elsewhere.db");

        // When/Then: the sync refuses rather than mutating an unclassified file.
        let error = sync_changed_paths(dir.path(), &foreign, ["src/app.ts"]).unwrap_err();
        assert!(
            error.to_string().contains("is not the resolved database"),
            "unexpected error: {error}"
        );
        assert!(
            !foreign.exists(),
            "a refused sync must not create the foreign database"
        );
    }

    #[test]
    fn deleting_an_imported_module_refreshes_its_dependents() {
        // Given: a helper module and a consumer that resolves an import to it,
        // both indexed so a resolved cross-file edge exists.
        let dir = TestDir::new("watch-delete-dependents");
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src/helper.ts"),
            "export function help() { return 1; }\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/consumer.ts"),
            "import { help } from './helper';\nexport function use() { return help(); }\n",
        )
        .unwrap();
        let db = default_db_path(dir.path()).unwrap();
        sync_changed_paths(dir.path(), &db, ["src/helper.ts", "src/consumer.ts"]).unwrap();

        // When: the helper is deleted and re-synced, driving the delete branch
        // which gathers dependents and refreshes the surviving consumer's refs.
        fs::remove_file(dir.path().join("src/helper.ts")).unwrap();
        let outcome = sync_changed_paths(dir.path(), &db, ["src/helper.ts"]).unwrap();

        // Then: the helper is removed and the sync completes, having walked the
        // dependent-refresh machinery for the untouched consumer.
        assert_eq!(outcome.files_removed, 1);
        assert!(outcome.changed_paths.contains(&"src/helper.ts".to_string()));
        let store = Store::open(&db).unwrap();
        assert!(
            store.file_by_path("src/consumer.ts").unwrap().is_some(),
            "the consumer must survive the helper's deletion"
        );
    }

    // W7-19a0: a sync whose touched names are only framework nodes its
    // re-extraction left out and its passes put back retries no name.

    const RESTORE_PACKAGE: (&str, &str) = (
        "package.json",
        "{\"dependencies\":{\"react\":\"18\",\"react-router-dom\":\"6\"}}\n",
    );
    const RESTORE_PAGE: (&str, &str) = (
        "src/Reports.js",
        "export default function Reports() {\n  return null;\n}\n",
    );
    const RESTORE_ROUTES: (&str, &str) = (
        "src/routes.js",
        "import { Routes, Route } from 'react-router-dom';\nimport Reports from './Reports';\n\nexport default function Router() {\n  return <Routes><Route path=\"/reports\" element={<Reports/>}/></Routes>;\n}\n",
    );

    /// `file` with a comment appended: no node of its own moves.
    fn with_comment(file: (&str, &str)) -> (String, String) {
        (file.0.to_string(), format!("{}// edited\n", file.1))
    }

    fn write_owned(root: &Path, files: &[&(String, String)]) {
        let files: Vec<(&str, &str)> = files
            .iter()
            .map(|(path, contents)| (path.as_str(), contents.as_str()))
            .collect();
        write_files(root, &files);
    }

    /// The names the one sync of `paths` retried parked references by.
    fn retried_by(dir: &TestDir, db: &Path, paths: &[&str]) -> Vec<String> {
        take_retry_names();
        sync_changed_paths(dir.path(), db, paths.iter().copied()).unwrap();
        let mut syncs = take_retry_names();
        assert_eq!(syncs.len(), 1, "one sync: {syncs:?}");
        syncs.pop().unwrap()
    }

    fn restore_fixture(name: &str, extra: &[(&str, &str)]) -> (TestDir, PathBuf) {
        let dir = TestDir::new(name);
        let db = default_db_path(dir.path()).unwrap();
        let mut initial = vec![RESTORE_PACKAGE, RESTORE_PAGE, RESTORE_ROUTES];
        initial.extend_from_slice(extra);
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let routes = Store::open(&db).unwrap().nodes_by_name("/reports").unwrap();
        assert!(
            routes.iter().any(|node| node.kind == NodeKind::Route),
            "the fixture's route is a framework node: {routes:?}"
        );
        (dir, db)
    }

    /// Given a route file whose re-extraction leaves its React Router route
    /// out, when a comment is appended, the route comes back as it was: the
    /// sync retries no name, and its graph is a fresh index's.
    #[test]
    fn a_sync_that_only_puts_framework_nodes_back_retries_no_name() {
        let (dir, db) = restore_fixture("restore-only", &[]);
        let edited = with_comment(RESTORE_ROUTES);
        write_owned(dir.path(), &[&edited]);
        assert_eq!(
            retried_by(&dir, &db, &[RESTORE_ROUTES.0]),
            Vec::<String>::new()
        );
        let fresh = fresh_edges(
            "restore-only-fresh",
            &[RESTORE_PACKAGE, RESTORE_PAGE, (&edited.0, &edited.1)],
        );
        assert_eq!(edge_projection(&db), fresh);
    }

    /// A route whose path changed comes back as another node: the sync
    /// retries by the names its file's comparison touched.
    #[test]
    fn a_sync_that_changes_a_framework_node_retries_by_its_names() {
        let (dir, db) = restore_fixture("restore-changed", &[]);
        write_files(
            dir.path(),
            &[(
                RESTORE_ROUTES.0,
                &RESTORE_ROUTES.1.replace("\"/reports\"", "\"/report\""),
            )],
        );
        let retried = retried_by(&dir, &db, &[RESTORE_ROUTES.0]);
        assert!(retried.contains(&"/reports".to_string()), "{retried:?}");
    }

    /// A file the same sync removed touched its names through the removal
    /// lane, not a node comparison: the retry runs.
    #[test]
    fn a_removed_file_keeps_the_retry_of_a_sync_that_put_framework_nodes_back() {
        let spare = (
            "src/Spare.js",
            "export function Spare() {\n  return null;\n}\n",
        );
        let (dir, db) = restore_fixture("restore-removed", &[spare]);
        write_owned(dir.path(), &[&with_comment(RESTORE_ROUTES)]);
        fs::remove_file(dir.path().join(spare.0)).unwrap();
        let retried = retried_by(&dir, &db, &[RESTORE_ROUTES.0, spare.0]);
        assert!(retried.contains(&"Spare".to_string()), "{retried:?}");
        assert!(retried.contains(&"/reports".to_string()), "{retried:?}");
    }

    /// Another changed file whose own nodes held gains a route: the
    /// framework extraction made a node no comparison saw, so the retry
    /// runs.
    #[test]
    fn a_framework_node_another_changed_file_gains_keeps_the_retry() {
        let more = (
            "src/More.js",
            "import { Routes, Route } from 'react-router-dom';\n\nexport function More() {\n  return null;\n}\n",
        );
        let (dir, db) = restore_fixture("restore-gained", &[more]);
        assert!(
            Store::open(&db)
                .unwrap()
                .nodes_by_name("/more")
                .unwrap()
                .is_empty()
        );
        write_owned(dir.path(), &[&with_comment(RESTORE_ROUTES)]);
        write_files(
            dir.path(),
            &[(
                more.0,
                &more.1.replace(
                    "return null;",
                    "return <Routes><Route path=\"/more\" element={null}/></Routes>;",
                ),
            )],
        );
        let retried = retried_by(&dir, &db, &[RESTORE_ROUTES.0, more.0]);
        assert!(retried.contains(&"/reports".to_string()), "{retried:?}");
        assert!(
            Store::open(&db)
                .unwrap()
                .nodes_by_name("/more")
                .unwrap()
                .iter()
                .any(|node| node.kind == NodeKind::Route)
        );
    }

    /// The constant a route in an unchanged file is named from changes past
    /// the 100 characters its node records: the post-extract pass renames a
    /// node no comparison saw, so the retry runs.
    #[test]
    fn a_post_extract_rename_in_another_file_keeps_the_retry() {
        let paths = (
            "src/config/paths.js",
            "export const paths = {\n  app: { reports: { path: '/reports' }, settings: { path: '/settings' }, profile: { path: '/profile' }, root: { path: '/app' } },\n};\n",
        );
        let router = (
            "src/router.js",
            "import { createBrowserRouter } from 'react-router-dom';\nimport { paths } from './config/paths';\nimport Reports from './Reports';\n\nexport const router = createBrowserRouter([\n  { path: paths.app.root.path, element: <Reports /> },\n]);\n",
        );
        let (dir, db) = restore_fixture("restore-renamed", &[paths, router]);
        let route_named = |db: &Path, name: &str| {
            Store::open(db)
                .unwrap()
                .nodes_by_name(name)
                .unwrap()
                .iter()
                .any(|node| node.kind == NodeKind::Route && node.file_path == router.0)
        };
        assert!(route_named(&db, "/app"));
        write_owned(dir.path(), &[&with_comment(RESTORE_ROUTES)]);
        write_files(
            dir.path(),
            &[(paths.0, &paths.1.replace("'/app'", "'/dash'"))],
        );
        let retried = retried_by(&dir, &db, &[RESTORE_ROUTES.0, paths.0]);
        assert!(route_named(&db, "/dash"), "the pass renamed the route");
        assert!(retried.contains(&"/reports".to_string()), "{retried:?}");
    }

    /// An unchanged-looking file stops handing a table to the router: the
    /// cross-file pass changes the table's routes, so the retry runs.
    #[test]
    fn a_cross_file_route_change_keeps_the_retry() {
        let extra = (
            "src/extra.js",
            "import { Routes, Route } from 'react-router-dom';\nimport Reports from './Reports';\n\nexport function Extra() {\n  return <Routes><Route path=\"/extra\" element={<Reports/>}/></Routes>;\n}\n",
        );
        let dir = TestDir::new("restore-cross-file");
        let db = default_db_path(dir.path()).unwrap();
        let initial = [
            TABLE_PACKAGE,
            TABLE_PAGE,
            TABLE_LAYOUT,
            SELF_MAPPED,
            EARLIER_HANDS,
            extra,
        ];
        write_files(dir.path(), &initial);
        sync_changed_paths(dir.path(), &db, initial.iter().map(|(path, _)| *path)).unwrap();
        let before = table_route_edges(&db);
        write_owned(dir.path(), &[&with_comment(extra)]);
        write_files(
            dir.path(),
            &[(
                EARLIER_HANDS.0,
                &EARLIER_HANDS
                    .1
                    .replace("useRoutes(tableRoutes)", "useRoutes([])"),
            )],
        );
        let retried = retried_by(&dir, &db, &[extra.0, EARLIER_HANDS.0]);
        assert_ne!(table_route_edges(&db), before, "the table's routes moved");
        assert!(retried.contains(&"/extra".to_string()), "{retried:?}");
    }

    #[test]
    fn a_name_touched_outside_a_node_comparison_stops_the_restore_check() {
        let mut names = ChangedNames::default();
        names.note_all(Vec::<String>::new());
        names.note_any(Vec::<String>::new());
        assert!(!names.restored.abandoned, "no name, no touch");
        names.note_any(["x".to_string()]);
        assert!(names.restored.abandoned);
        let mut names = ChangedNames::default();
        names.note_all(["x".to_string()]);
        assert!(names.restored.abandoned);
    }

    #[test]
    fn the_restore_check_keeps_each_file_once_and_within_its_limit() {
        let node = |id: &str| Node {
            id: id.to_string(),
            kind: NodeKind::Route,
            name: id.to_string(),
            qualified_name: id.to_string(),
            file_path: "src/a.js".to_string(),
            language: Language::JavaScript,
            start_line: 1,
            end_line: 1,
            start_column: 0,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        };
        let before = vec![node("route:a"), node("route:b")];
        let mut touched = ChangedNames::default();
        touched.note_node_diff(&before, &[]);
        assert!(!touched.touches_nothing());
        let mut quiet = ChangedNames::default();
        quiet.note_node_diff(&before, &before);
        assert!(quiet.touches_nothing());

        let mut names = ChangedNames::default();
        names.note_restorable("src/a.js", &before, &quiet);
        assert!(
            names.restored.files.is_empty(),
            "nothing touched, nothing kept"
        );
        names.restored.nodes = RESTORE_CHECK_NODE_LIMIT - 2;
        names.note_restorable("src/a.js", &before, &touched);
        assert!(!names.restored.abandoned, "at the limit");
        assert_eq!(names.restored.files.len(), 1);
        names.note_restorable("src/b.js", &before[..1], &touched);
        assert!(names.restored.abandoned, "past the limit");
        assert!(names.restored.files.is_empty());

        let mut names = ChangedNames::default();
        names.note_restorable("src/a.js", &before, &touched);
        names.note_restorable("src/a.js", &before, &touched);
        assert!(names.restored.abandoned, "a file kept twice");
    }

    // ----- what an added, removed or resized file moves (W7-27b) -----------

    const W727_MAIN: (&str, &str) = (
        "src/main.ts",
        "import { helper } from './api';\n\nexport function main(): number {\n  return helper();\n}\n",
    );
    const W727_API: (&str, &str) = (
        "src/api.ts",
        "export function helper(): number {\n  return 2;\n}\n",
    );
    const W727_INDEX: (&str, &str) = (
        "src/api/index.ts",
        "export function helper(): number {\n  return 1;\n}\n",
    );

    /// W7-27b: a sync that adds `src/api.ts` ahead of the indexed
    /// `src/api/index.ts` and fails after its mutations leaves the import
    /// where it was, and the next sync sees no added file. That sync still
    /// moves the import: the JavaScript-family marker the failed one withdrew
    /// makes it reconcile every JavaScript-family file.
    #[test]
    fn an_import_candidate_a_failed_sync_added_moves_the_import_next_time() {
        let (dir, db) = fully_indexed("added-candidate-fail", &[W727_MAIN, W727_INDEX]);
        write_files(dir.path(), &[W727_API]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, [W727_API.0]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert_eq!(surface_marker(&db), None, "the failed sync withdrew it");
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "added-candidate-fail-fresh",
                &[W727_MAIN, W727_INDEX, W727_API]
            )
        );
    }

    /// W7-27b: an added file that comes after a resolved import's answer
    /// (`src/api.d.ts` beside the indexed `src/api.ts` that `./api` takes)
    /// leaves the answer, so the importing file is not resolved again whole.
    /// The later candidate is a TypeScript file in a folder the index already
    /// has: one in a new folder moves the JavaScript control inputs (the
    /// manifests a framework's detection probes below every file), and a
    /// `.tsx` file can bring a framework in, either of which re-resolves
    /// every JavaScript-family file.
    #[test]
    fn an_added_later_import_candidate_sends_no_importer_whole() {
        const LATER: (&str, &str) = ("src/api.d.ts", "export declare function other(): number;\n");
        let (dir, db) = fully_indexed("later-candidate", &[W727_MAIN, W727_API]);
        take_dependent_refreshes();
        write_files(dir.path(), &[LATER]);
        sync_changed_paths(dir.path(), &db, [LATER.0]).unwrap();
        let refreshes = take_dependent_refreshes();
        assert!(
            !refreshes
                .iter()
                .any(|refresh| refresh.file == W727_MAIN.0 && refresh.whole),
            "{refreshes:?}"
        );
        assert_eq!(
            edge_projection(&db),
            fresh_edges("later-candidate-fresh", &[W727_MAIN, W727_API, LATER])
        );
    }

    /// W7-27b: a header that comes beside an include another header makes
    /// sends the translation units through that header down the whole-file
    /// lane, since the walk may now take it, only when the index holds a
    /// function-like macro: with none, no call is a macro expansion, and
    /// `src/main.c`, which includes `src/wrap.h`, is not resolved again.
    #[test]
    fn a_translation_unit_goes_whole_for_an_added_header_only_beside_a_macro() {
        const MAIN: (&str, &str) = (
            "src/main.c",
            "#include \"wrap.h\"\n\nint main(void) {\n    return 0;\n}\n",
        );
        const WRAP: (&str, &str) = ("src/wrap.h", "#include \"trace.h\"\n");
        const BESIDE: (&str, &str) = ("src/trace.h", "int trace_depth(void);\n");
        for (macro_header, whole) in [
            (("include/trace.h", "int trace_level(void);\n"), false),
            (("include/trace.h", "#define TRACE(value) (value)\n"), true),
        ] {
            let (dir, db) = fully_indexed("macro-gate", &[MAIN, WRAP, macro_header]);
            take_dependent_refreshes();
            write_files(dir.path(), &[BESIDE]);
            sync_changed_paths(dir.path(), &db, [BESIDE.0]).unwrap();
            let refreshes = take_dependent_refreshes();
            assert_eq!(
                refreshes
                    .iter()
                    .any(|refresh| refresh.file == MAIN.0 && refresh.whole),
                whole,
                "{macro_header:?}: {refreshes:?}"
            );
            assert_eq!(
                edge_projection(&db),
                fresh_edges("macro-gate-fresh", &[MAIN, WRAP, macro_header, BESIDE])
            );
        }
    }

    const W723_PACKAGE: (&str, &str) = (
        "package.json",
        "{\"name\":\"app\",\"dependencies\":{\"react\":\"^18\",\"react-router-dom\":\"^6\"}}\n",
    );
    /// A data router whose loader picks `TeamPage` from `./pages/Team`: the
    /// route's reference is `import:./pages/Team#TeamPage`, whose stem is
    /// `Team`, and whose path tail (`Team#TeamPage`) no file's key matches.
    const W723_ROUTER: (&str, &str) = (
        "src/router.tsx",
        "import { createBrowserRouter } from 'react-router-dom';\nexport const router = createBrowserRouter([\n  {\n    path: '/team',\n    lazy: async () => {\n      const { TeamPage } = await import('./pages/Team');\n      return { Component: TeamPage };\n    },\n  },\n]);\n",
    );
    const W723_TEAM: (&str, &str) = (
        "src/pages/Team.tsx",
        "export function TeamPage() {\n  return null;\n}\n",
    );
    const W723_OTHER: (&str, &str) = ("src/pages/Other.tsx", "export const other = 1;\n");
    const W723_LIB: (&str, &str) = ("src/lib/util.ts", "export const util = 1;\n");

    /// W7-23a (upstream "re-opens nothing for a module no route loads"): a
    /// module no route loads sends no route file back, and neither does one
    /// whose keys a resolved route's module path shares (`src/lib/Team.ts`
    /// for `./pages/Team`) but which the path does not name: a resolved
    /// route reference goes back only when its module now resolves into the
    /// changed files or the barrels over them. The added files sit in a
    /// folder the index has, so the JavaScript control inputs stay.
    #[test]
    fn a_module_no_route_loads_sends_no_route_file_back() {
        let mut files = vec![W723_PACKAGE, W723_ROUTER, W723_TEAM, W723_OTHER, W723_LIB];
        let (dir, db) = fully_indexed("route-module-unrelated", &files);
        for added in [
            ("src/lib/Team.ts", "export const team = 1;\n"),
            (
                "src/lib/slug.ts",
                "export function slug(s: string) {\n  return s;\n}\n",
            ),
        ] {
            take_dependent_refreshes();
            write_files(dir.path(), &[added]);
            sync_changed_paths(dir.path(), &db, [added.0]).unwrap();
            let refreshes = take_dependent_refreshes();
            assert!(
                !refreshes
                    .iter()
                    .any(|refresh| refresh.file == W723_ROUTER.0),
                "{added:?}: {refreshes:?}"
            );
            files.push(added);
        }
        assert_eq!(
            edge_projection(&db),
            fresh_edges("route-module-unrelated-fresh", &files)
        );
    }

    /// W7-23a: a sync that adds the module a parked lazy route waits for and
    /// fails after its mutations leaves the route unlinked, and the next sync
    /// sees no added file. That sync still links it: the JavaScript-family
    /// marker the failed one withdrew makes it reconcile every
    /// JavaScript-family file.
    #[test]
    fn a_lazy_module_a_failed_sync_added_links_the_route_next_time() {
        let (dir, db) = fully_indexed(
            "route-module-fail",
            &[W723_PACKAGE, W723_ROUTER, W723_OTHER, W723_LIB],
        );
        write_files(dir.path(), &[W723_TEAM]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, [W723_TEAM.0]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert_eq!(surface_marker(&db), None, "the failed sync withdrew it");
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "route-module-fail-fresh",
                &[W723_PACKAGE, W723_ROUTER, W723_TEAM, W723_OTHER, W723_LIB]
            )
        );
    }

    /// W7-28 (lane V's key): a `.js` file's `<Docs />` and a reference of
    /// the name that is no tag (`< Docs />`, a space after the `<`) ask
    /// React's lookup apart. Only the tag reads the module its lazy value
    /// loads, so that module's change sends back the tag's site alone; one
    /// lookup for both would ask the first, which reads no module.
    #[test]
    fn a_javascript_tag_and_a_namesake_that_is_no_tag_ask_the_lookup_apart() {
        let (dir, db) = fully_indexed(
            "lane-v-javascript-tag",
            &[
                (
                    "package.json",
                    "{\"name\":\"app\",\"dependencies\":{\"react\":\"^18\"}}\n",
                ),
                (
                    "src/App.js",
                    "import { lazy } from 'react';\nconst Docs = lazy(() => import('./pages/Docs'));\nexport function Preview() {\n  return < Docs />;\n}\nexport function App() {\n  return <Docs />;\n}\n",
                ),
                (
                    "src/pages/Docs.js",
                    "export function DocsPage() { return null; }\n",
                ),
            ],
        );
        let store = Store::open(&db).unwrap();
        let resolver = w723_resolver(dir.path(), &store);
        let changed: BTreeSet<String> = ["src/pages/Docs.js".to_string()].into();
        let sites: BTreeSet<FileReferenceSite> = crate::route_modules::route_module_sites(
            &store,
            &resolver,
            &changed,
            || Ok(BTreeSet::new()),
            &HashSet::new(),
        )
        .unwrap()
        .into_iter()
        .collect();
        assert_eq!(w723_lines(&sites), [("src/App.js".to_string(), 7)]);
    }

    // W7-23b: the navigation calls a sync sends back when a route a call
    // may name appears, goes or moves (upstream #2425's
    // `reopenNavigationsFor`, `sync-navigation-retry.test.ts`).

    /// One React Router app of the upstream monorepo: its `/` route, and a
    /// home screen that navigates to `/login` and `/back`, which the app
    /// lacks, and to its `/`.
    fn w723_app(name: &str) -> [(String, String); 3] {
        [
            (
                format!("apps/{name}/package.json"),
                format!(
                    "{{\"name\":\"{name}\",\"dependencies\":{{\"react\":\"18\",\"react-router-dom\":\"6\"}}}}\n"
                ),
            ),
            (
                format!("apps/{name}/src/App.jsx"),
                "import { Routes, Route } from 'react-router-dom'\nimport { Home } from './Home'\nexport const App = () => (\n  <Routes>\n    <Route path=\"/\" element={<Home />} />\n  </Routes>\n)\n".to_string(),
            ),
            (
                format!("apps/{name}/src/Home.jsx"),
                "import { useNavigate } from 'react-router-dom'\nexport const Home = () => {\n  const navigate = useNavigate()\n  const go = () => navigate('/login')\n  const back = () => navigate('/back')\n  const home = () => navigate('/')\n  return <button onClick={go} onDoubleClick={back} onBlur={home}>Go</button>\n}\n".to_string(),
            ),
        ]
    }

    /// The upstream monorepo of two such apps, `web` and `admin`, indexed.
    fn w723_monorepo(name: &str) -> (TestDir, PathBuf) {
        let mut owned = vec![(
            "package.json".to_string(),
            "{\"name\":\"mono\",\"private\":true,\"workspaces\":[\"apps/*\"]}\n".to_string(),
        )];
        owned.extend(w723_app("web"));
        owned.extend(w723_app("admin"));
        let files: Vec<(&str, &str)> = owned
            .iter()
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect();
        fully_indexed(name, &files)
    }

    /// A resolver for `root`, detected over `store` as a sync detects it.
    fn w723_resolver(root: &Path, store: &Store) -> ReferenceResolver {
        let mut resolver = ReferenceResolver::new(root.to_string_lossy());
        {
            let context = resolver.store_context(store);
            resolver.initialize(&context);
        }
        resolver
    }

    /// `route` moved to `path`: a route of its file the sync added.
    fn w723_route_at(route: &Node, path: &str) -> Node {
        let mut moved = route.clone();
        moved.id = format!("route:{}:{}:{path}", route.file_path, route.start_line);
        moved.name = path.to_string();
        moved
    }

    /// The route of `file`.
    fn w723_route_of(store: &Store, file: &str) -> Node {
        store
            .nodes_by_kind(NodeKind::Route)
            .unwrap()
            .into_iter()
            .find(|route| route.file_path == file)
            .unwrap_or_else(|| panic!("a route in {file}"))
    }

    /// Each site's file and line, sorted.
    fn w723_lines(sites: &BTreeSet<FileReferenceSite>) -> Vec<(String, i64)> {
        let mut lines: Vec<(String, i64)> = sites
            .iter()
            .map(|found| {
                (
                    found.file_path.clone(),
                    found.site.as_ref().expect("a site").line,
                )
            })
            .collect();
        lines.sort();
        lines
    }

    /// Upstream: a route sends back the navigation calls of the app it
    /// belongs to, the parked ones and the resolved one, and no other app's.
    #[test]
    fn a_route_sends_back_the_navigation_calls_of_its_own_app() {
        let (dir, db) = w723_monorepo("nav-own-app");
        let store = Store::open(&db).unwrap();
        let resolver = w723_resolver(dir.path(), &store);
        let web = w723_route_of(&store, "apps/web/src/App.jsx");
        let sites = crate::navigation::reopened_by_routes(
            &store,
            &resolver,
            &[w723_route_at(&web, "/login")],
            &[],
            &BTreeSet::new(),
            &HashSet::new(),
        )
        .unwrap();
        let home = "apps/web/src/Home.jsx".to_string();
        assert_eq!(
            w723_lines(&sites),
            [(home.clone(), 4), (home.clone(), 5), (home, 6)]
        );
    }

    /// Upstream: the calls of a file the sync resolved anew stay as that
    /// resolution left them.
    #[test]
    fn a_file_the_sync_resolved_anew_keeps_its_navigation_calls() {
        let (dir, db) = w723_monorepo("nav-reindexed");
        let store = Store::open(&db).unwrap();
        let resolver = w723_resolver(dir.path(), &store);
        let web = w723_route_of(&store, "apps/web/src/App.jsx");
        let reindexed: HashSet<String> = ["apps/web/src/Home.jsx".to_string()].into();
        let sites = crate::navigation::reopened_by_routes(
            &store,
            &resolver,
            &[w723_route_at(&web, "/login")],
            &[],
            &BTreeSet::new(),
            &reindexed,
        )
        .unwrap();
        assert!(sites.is_empty(), "{sites:?}");
    }

    /// No ceiling (OD-B42; upstream skips a name more calls share than 500):
    /// both apps' routes changed send back all six calls, and 501 calls of
    /// one name go back every one.
    #[test]
    fn every_navigation_call_a_route_may_answer_goes_back_however_many_share_a_name() {
        let (dir, db) = w723_monorepo("nav-both-apps");
        let store = Store::open(&db).unwrap();
        let resolver = w723_resolver(dir.path(), &store);
        let changed: Vec<Node> = ["apps/web/src/App.jsx", "apps/admin/src/App.jsx"]
            .iter()
            .map(|file| w723_route_at(&w723_route_of(&store, file), "/login"))
            .collect();
        let sites = crate::navigation::reopened_by_routes(
            &store,
            &resolver,
            &changed,
            &[],
            &BTreeSet::new(),
            &HashSet::new(),
        )
        .unwrap();
        assert_eq!(sites.len(), 6, "{sites:?}");

        let mut calls = String::from(
            "import { useNavigate } from 'react-router-dom'\nexport const Many = () => {\n  const navigate = useNavigate()\n",
        );
        for call in 0..501 {
            calls.push_str(&format!("  navigate('/a{call}')\n"));
        }
        calls.push_str("  return null\n}\n");
        let (dir, db) = fully_indexed(
            "nav-501",
            &[
                (
                    "package.json",
                    "{\"name\":\"web\",\"dependencies\":{\"react\":\"18\",\"react-router-dom\":\"6\"}}\n",
                ),
                (
                    "src/App.jsx",
                    "import { Routes, Route } from 'react-router-dom'\nimport { Many } from './Many'\nexport const App = () => (\n  <Routes>\n    <Route path=\"/\" element={<Many />} />\n  </Routes>\n)\n",
                ),
                ("src/Many.jsx", calls.as_str()),
            ],
        );
        let store = Store::open(&db).unwrap();
        let resolver = w723_resolver(dir.path(), &store);
        let app = w723_route_of(&store, "src/App.jsx");
        let sites = crate::navigation::reopened_by_routes(
            &store,
            &resolver,
            &[w723_route_at(&app, "/a0")],
            &[],
            &BTreeSet::new(),
            &HashSet::new(),
        )
        .unwrap();
        assert_eq!(sites.len(), 501);
    }

    /// Upstream: a route no router navigates to (a nested route's relative
    /// path) looks up no call at all.
    #[test]
    fn a_route_no_router_navigates_to_looks_up_no_call() {
        let (dir, db) = w723_monorepo("nav-relative");
        let store = Store::open(&db).unwrap();
        let resolver = w723_resolver(dir.path(), &store);
        let changed: Vec<Node> = store
            .nodes_by_kind(NodeKind::Route)
            .unwrap()
            .iter()
            .map(|route| w723_route_at(route, "login"))
            .collect();
        take_navigation_steps();
        let sites = crate::navigation::reopened_by_routes(
            &store,
            &resolver,
            &changed,
            &[],
            &BTreeSet::new(),
            &HashSet::new(),
        )
        .unwrap();
        assert!(sites.is_empty(), "{sites:?}");
        assert!(
            !take_navigation_steps().contains(&"calls"),
            "a lookup ran for no router's route"
        );
    }

    /// Upstream #2425's first case: a React Router 5 app whose cart screen
    /// pushes `/login?redirect=shipping`.
    const W723_CART_PACKAGE: (&str, &str) = (
        "package.json",
        "{\"name\":\"shop\",\"dependencies\":{\"react\":\"18\",\"react-router-dom\":\"5\"}}\n",
    );
    const W723_CART_APP: (&str, &str) = (
        "src/App.js",
        "import { BrowserRouter as Router, Route } from 'react-router-dom'\nimport LoginScreen from './screens/LoginScreen'\nimport CartScreen from './screens/CartScreen'\nconst App = () => (\n  <Router>\n    <Route path='/login' component={LoginScreen} />\n    <Route path='/cart' component={CartScreen} />\n  </Router>\n)\nexport default App\n",
    );
    const W723_LOGIN_SCREEN: (&str, &str) = (
        "src/screens/LoginScreen.js",
        "const LoginScreen = () => <div>Login</div>\nexport default LoginScreen\n",
    );
    const W723_CART_SCREEN: (&str, &str) = (
        "src/screens/CartScreen.js",
        "const CartScreen = ({ history }) => {\n  const checkout = () => {\n    history.push('/login?redirect=shipping')\n  }\n  return <button onClick={checkout}>Checkout</button>\n}\nexport default CartScreen\n",
    );

    /// Upstream "a sync that changes no route looks up no failed
    /// navigation": a body edit to the file the routes are declared in, and
    /// to an unrelated one.
    #[test]
    fn a_sync_that_changes_no_route_looks_up_no_navigation_call() {
        let files = [
            W723_CART_PACKAGE,
            W723_CART_APP,
            W723_LOGIN_SCREEN,
            W723_CART_SCREEN,
        ];
        let (dir, db) = fully_indexed("nav-no-route-change", &files);
        let app = W723_CART_APP
            .1
            .replace("export default App", "export default App // routes");
        let login = (
            W723_LOGIN_SCREEN.0,
            "const LoginScreen = () => <div>Sign in</div>\nexport default LoginScreen\n",
        );
        write_files(dir.path(), &[(W723_CART_APP.0, app.as_str()), login]);
        take_navigation_steps();
        let outcome =
            sync_changed_paths(dir.path(), &db, [W723_CART_APP.0, W723_LOGIN_SCREEN.0]).unwrap();
        assert_eq!(outcome.files_reindexed, 2);
        assert!(
            !take_navigation_steps().contains(&"calls"),
            "a sync that changed no route looked up navigation calls"
        );
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "nav-no-route-change-fresh",
                &[
                    W723_CART_PACKAGE,
                    (W723_CART_APP.0, app.as_str()),
                    login,
                    W723_CART_SCREEN
                ]
            )
        );
    }

    /// Upstream "takes no route snapshot without a router that navigates":
    /// in a project no navigation router reads, a sync reads no route after
    /// its change and looks up no call.
    #[test]
    fn a_project_without_a_navigation_router_reads_no_navigation() {
        let (dir, db) = fully_indexed(
            "nav-no-router",
            &[
                ("package.json", "{\"name\":\"lib\"}\n"),
                ("src/a.ts", "export function a() { return 1; }\n"),
            ],
        );
        write_files(
            dir.path(),
            &[("src/a.ts", "export function a() { return 2; }\n")],
        );
        take_navigation_steps();
        let outcome = sync_changed_paths(dir.path(), &db, ["src/a.ts"]).unwrap();
        assert_eq!(outcome.files_reindexed, 1);
        assert_eq!(take_navigation_steps(), Vec::<&str>::new());
    }

    /// W7-23b: a sync that adds the route a parked call waits for and fails
    /// after its mutations leaves the call parked, and the next sync sees no
    /// changed file and no route snapshot. That sync still binds it: the
    /// JavaScript-family marker the failed one withdrew makes it reconcile
    /// every JavaScript-family file.
    #[test]
    fn a_route_a_failed_sync_added_binds_the_call_next_time() {
        let package = (
            "package.json",
            "{\"name\":\"app\",\"dependencies\":{\"react\":\"19\",\"@tanstack/react-router\":\"1\"}}\n",
        );
        let settings = (
            "src/routes/settings.tsx",
            "import { createFileRoute } from '@tanstack/react-router'\nexport const Route = createFileRoute('/settings')({ component: Settings })\nfunction Settings() {\n  return null\n}\n",
        );
        let nav = (
            "src/lib/nav.ts",
            "export function open(navigate) {\n  navigate({ to: '/profile' })\n}\n",
        );
        let profile = (
            "src/routes/profile.tsx",
            "import { createFileRoute } from '@tanstack/react-router'\nexport const Route = createFileRoute('/profile')({ component: Profile })\nfunction Profile() {\n  return null\n}\n",
        );
        let (dir, db) = fully_indexed("nav-fail", &[package, settings, nav]);
        write_files(dir.path(), &[profile]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, [profile.0]);
        FAIL_BEFORE_RESOLUTION.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert_eq!(surface_marker(&db), None, "the failed sync withdrew it");
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(
            edge_projection(&db),
            fresh_edges("nav-fail-fresh", &[package, settings, nav, profile])
        );
    }

    // ----- W7-31: lane B, the references through an import binding ---------

    const W731_LOGGER: &str = "export class Logger {\n  info(message: string) {\n    return message;\n  }\n  warn(message: string) {\n    return message;\n  }\n}\n";
    const W731_HELPER: (&str, &str) = ("src/__tests__/helpers/logger.ts", W731_LOGGER);
    const W731_CONSOLE: (&str, &str) = ("src/log/console.ts", W731_LOGGER);
    const W731_FILE: (&str, &str) = ("src/log/file.ts", W731_LOGGER);
    const W731_VALUE: (&str, &str) = (
        "src/logging.ts",
        "import { Logger } from './log/console';\n\nexport const logger = new Logger();\n",
    );
    const W731_VALUE_OF_FILE: (&str, &str) = (
        "src/logging.ts",
        "import { Logger } from './log/file';\n\nexport const logger = new Logger();\n",
    );
    const W731_VALUE_BODY_EDIT: (&str, &str) = (
        "src/logging.ts",
        "import { Logger } from './log/console';\n\nexport const logger = new Logger();\n\nexport function unrelated(): number {\n  return 1;\n}\n",
    );
    /// Two calls and a function reference written through the binding.
    const W731_APP: (&str, &str) = (
        "src/app.ts",
        "import { logger } from './logging';\n\nexport function run() {\n  logger.info('a');\n  logger.warn('b');\n  setTimeout(logger.info, 1);\n}\n",
    );
    const W731_LONELY: (&str, &str) = (
        "src/lonely.ts",
        "export function lonely(): number {\n  return 1;\n}\n",
    );
    const W731_LONELY_EDITED: (&str, &str) = (
        "src/lonely.ts",
        "export function lonely(): number {\n  return 2;\n}\n",
    );

    /// W7-31: an edit of a module no file binds selects nothing.
    #[test]
    fn w731_lane_b_selects_nothing_for_a_module_no_file_binds() {
        let files = [
            W731_HELPER,
            W731_CONSOLE,
            W731_FILE,
            W731_VALUE,
            W731_APP,
            W731_LONELY,
        ];
        let (dir, db) = fully_indexed("w731-lonely", &files);
        take_binding_lane();
        write_files(dir.path(), &[W731_LONELY_EDITED]);
        sync_changed_paths(dir.path(), &db, [W731_LONELY.0]).unwrap();
        assert_eq!(take_binding_lane(), []);
    }

    /// W7-31: an edit that re-points the value's class import sends every
    /// reference written through the binding back by site from its stored
    /// references (two calls and a function reference), and the graph is a
    /// fresh index's.
    #[test]
    fn w731_lane_b_takes_every_reference_through_a_binding() {
        let files = [W731_HELPER, W731_CONSOLE, W731_FILE, W731_VALUE, W731_APP];
        let (dir, db) = fully_indexed("w731-through", &files);
        take_binding_lane();
        write_files(dir.path(), &[W731_VALUE_OF_FILE]);
        sync_changed_paths(dir.path(), &db, [W731_VALUE.0]).unwrap();
        assert_eq!(take_binding_lane(), [("src/app.ts".to_string(), Some(3))]);
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "w731-through-fresh",
                &[
                    W731_HELPER,
                    W731_CONSOLE,
                    W731_FILE,
                    W731_VALUE_OF_FILE,
                    W731_APP
                ]
            )
        );
    }

    /// W7-31 (OD-B72): a body edit of the value's module leaves its import
    /// statements and value declarations alone, so lane B fires nothing, and
    /// the graph is a fresh index's.
    #[test]
    fn w731_lane_b_fires_nothing_for_a_body_edit() {
        let files = [W731_HELPER, W731_CONSOLE, W731_FILE, W731_VALUE, W731_APP];
        let (dir, db) = fully_indexed("w731-body", &files);
        take_binding_lane();
        write_files(dir.path(), &[W731_VALUE_BODY_EDIT]);
        sync_changed_paths(dir.path(), &db, [W731_VALUE.0]).unwrap();
        assert_eq!(take_binding_lane(), []);
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "w731-body-fresh",
                &[
                    W731_HELPER,
                    W731_CONSOLE,
                    W731_FILE,
                    W731_VALUE_BODY_EDIT,
                    W731_APP
                ]
            )
        );
    }

    /// W7-31 (OD-B72): the value's declaration changes (an annotation added,
    /// the answer the same): its facts moved, so lane B fires.
    #[test]
    fn w731_lane_b_fires_when_the_value_declaration_changes() {
        const ANNOTATED: (&str, &str) = (
            "src/logging.ts",
            "import { Logger } from './log/console';\n\nexport const logger: Logger = new Logger();\n",
        );
        let files = [W731_HELPER, W731_CONSOLE, W731_FILE, W731_VALUE, W731_APP];
        let (dir, db) = fully_indexed("w731-declaration", &files);
        take_binding_lane();
        write_files(dir.path(), &[ANNOTATED]);
        sync_changed_paths(dir.path(), &db, [W731_VALUE.0]).unwrap();
        assert_eq!(take_binding_lane(), [("src/app.ts".to_string(), Some(3))]);
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "w731-declaration-fresh",
                &[W731_HELPER, W731_CONSOLE, W731_FILE, ANNOTATED, W731_APP]
            )
        );
    }

    /// W7-31 (OD-B72): an object literal's members are part of its value
    /// declaration (#1932): a member added moves the facts, and lane B
    /// fires for the call through the literal.
    #[test]
    fn w731_lane_b_fires_when_an_object_literal_member_changes() {
        const ONE: (&str, &str) = (
            "src/users/one.ts",
            "export function getUser(id: string) {\n  return id;\n}\n",
        );
        const API: (&str, &str) = (
            "src/api.ts",
            "import { getUser } from './users/one';\n\nexport const api = { getUser };\n",
        );
        const API_WIDER: (&str, &str) = (
            "src/api.ts",
            "import { getUser } from './users/one';\n\nexport const api = { getUser, fetchUser: getUser };\n",
        );
        const CALLER: (&str, &str) = (
            "src/app.ts",
            "import { api } from './api';\n\nexport function run() {\n  return api.getUser('x');\n}\n",
        );
        let (dir, db) = fully_indexed("w731-literal", &[ONE, API, CALLER]);
        take_binding_lane();
        write_files(dir.path(), &[API_WIDER]);
        sync_changed_paths(dir.path(), &db, [API.0]).unwrap();
        assert_eq!(take_binding_lane(), [("src/app.ts".to_string(), Some(1))]);
        assert_eq!(
            edge_projection(&db),
            fresh_edges("w731-literal-fresh", &[ONE, API_WIDER, CALLER])
        );
    }

    /// W7-31 (OD-B72): #2644 reads the value's file's import mappings, a
    /// regex over its text: import text a comment holds ahead of the
    /// statement comes first and names the class. Only the mappings moved
    /// (no line did), and lane B fires.
    #[test]
    fn w731_lane_b_fires_when_an_import_mapping_changes() {
        const SPACED: (&str, &str) = (
            "src/logging.ts",
            "\nimport { Logger } from './log/console';\n\nexport const logger = new Logger();\n",
        );
        const COMMENTED: (&str, &str) = (
            "src/logging.ts",
            "// import { Logger } from './log/file';\nimport { Logger } from './log/console';\n\nexport const logger = new Logger();\n",
        );
        let files = [W731_HELPER, W731_CONSOLE, W731_FILE, SPACED, W731_APP];
        let (dir, db) = fully_indexed("w731-mapping", &files);
        take_binding_lane();
        write_files(dir.path(), &[COMMENTED]);
        sync_changed_paths(dir.path(), &db, [SPACED.0]).unwrap();
        assert_eq!(take_binding_lane(), [("src/app.ts".to_string(), Some(3))]);
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "w731-mapping-fresh",
                &[W731_HELPER, W731_CONSOLE, W731_FILE, COMMENTED, W731_APP]
            )
        );
    }

    /// W7-31 (OD-B72): an exported interface of the value's name comes
    /// ahead of it and is what the named import binds now. Only the
    /// module's declarations moved, and lane B fires.
    #[test]
    fn w731_lane_b_fires_when_a_namesake_comes_ahead() {
        const NAMESAKE: (&str, &str) = (
            "src/logging.ts",
            "import { Logger } from './log/console';\nexport interface logger {}\nexport const logger = new Logger();\n",
        );
        let files = [W731_HELPER, W731_CONSOLE, W731_FILE, W731_VALUE, W731_APP];
        let (dir, db) = fully_indexed("w731-namesake", &files);
        take_binding_lane();
        write_files(dir.path(), &[NAMESAKE]);
        sync_changed_paths(dir.path(), &db, [W731_VALUE.0]).unwrap();
        assert_eq!(take_binding_lane(), [("src/app.ts".to_string(), Some(3))]);
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "w731-namesake-fresh",
                &[W731_HELPER, W731_CONSOLE, W731_FILE, NAMESAKE, W731_APP]
            )
        );
    }

    /// W7-31 (OD-B72): a barrel the value's file imports its class through
    /// re-points, and the value's file has a body edit in the same sync.
    /// Its facts did not move, and the surface lane re-resolves no
    /// re-extracted file, so lane B fires for it after all.
    #[test]
    fn w731_lane_b_fires_for_a_quiet_module_when_a_surface_moves() {
        const BARREL: (&str, &str) = ("src/log/index.ts", "export { Logger } from './console';\n");
        const BARREL_OF_FILE: (&str, &str) =
            ("src/log/index.ts", "export { Logger } from './file';\n");
        const VALUE: (&str, &str) = (
            "src/logging.ts",
            "import { Logger } from './log';\n\nexport const logger = new Logger();\n",
        );
        const VALUE_EDITED: (&str, &str) = (
            "src/logging.ts",
            "import { Logger } from './log';\n\nexport const logger = new Logger();\n\nexport function unrelated(): number {\n  return 1;\n}\n",
        );
        let files = [
            W731_HELPER,
            W731_CONSOLE,
            W731_FILE,
            BARREL,
            VALUE,
            W731_APP,
        ];
        let (dir, db) = fully_indexed("w731-quiet", &files);
        take_binding_lane();
        write_files(dir.path(), &[BARREL_OF_FILE, VALUE_EDITED]);
        sync_changed_paths(dir.path(), &db, [BARREL.0, VALUE.0]).unwrap();
        assert_eq!(take_binding_lane(), [("src/app.ts".to_string(), Some(3))]);
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "w731-quiet-fresh",
                &[
                    W731_HELPER,
                    W731_CONSOLE,
                    W731_FILE,
                    BARREL_OF_FILE,
                    VALUE_EDITED,
                    W731_APP
                ]
            )
        );
    }

    /// W7-31 (OD-B72): a module with no binding-facts row (an index from
    /// before the rows) fires on a body edit, and the edit writes its row.
    #[test]
    fn w731_lane_b_fires_when_the_module_has_no_row() {
        let files = [W731_HELPER, W731_CONSOLE, W731_FILE, W731_VALUE, W731_APP];
        let (dir, db) = fully_indexed("w731-no-row", &files);
        let key = crate::binding_facts::row_key(W731_VALUE.0);
        let row = Store::open(&db)
            .unwrap()
            .get_project_metadata(&key)
            .unwrap();
        assert!(row.is_some(), "a full index writes the row");
        Store::open(&db)
            .unwrap()
            .delete_project_metadata(&key)
            .unwrap();
        take_binding_lane();
        write_files(dir.path(), &[W731_VALUE_BODY_EDIT]);
        sync_changed_paths(dir.path(), &db, [W731_VALUE.0]).unwrap();
        assert_eq!(take_binding_lane(), [("src/app.ts".to_string(), Some(3))]);
        assert_eq!(
            Store::open(&db)
                .unwrap()
                .get_project_metadata(&key)
                .unwrap(),
            row,
            "the body edit leaves the facts, so the row is the one a full index wrote"
        );
    }

    /// W7-31 (OD-B72): after edits, removals and additions, a sync leaves
    /// the binding-facts rows a fresh index writes.
    #[test]
    fn w731_binding_facts_rows_follow_the_sync() {
        let files = [W731_HELPER, W731_CONSOLE, W731_FILE, W731_VALUE, W731_APP];
        let (dir, db) = fully_indexed("w731-rows", &files);
        write_files(dir.path(), &[W731_VALUE_OF_FILE]);
        sync_changed_paths(dir.path(), &db, [W731_VALUE.0]).unwrap();
        fs::remove_file(dir.path().join(W731_CONSOLE.0)).unwrap();
        sync_changed_paths(dir.path(), &db, [W731_CONSOLE.0]).unwrap();
        let rows = |db: &Path| {
            Store::open(db)
                .unwrap()
                .project_metadata_with_prefix(crate::binding_facts::ROW_KEY_PREFIX)
                .unwrap()
        };
        let fresh = TestDir::new("w731-rows-fresh");
        let final_files = [W731_HELPER, W731_FILE, W731_VALUE_OF_FILE, W731_APP];
        write_files(fresh.path(), &final_files);
        let fresh_db = default_db_path(fresh.path()).unwrap();
        sync_changed_paths(
            fresh.path(),
            &fresh_db,
            final_files.iter().map(|(path, _)| *path),
        )
        .unwrap();
        stage_outdated(&fresh);
        sync_project_once(fresh.path()).unwrap();
        assert!(!rows(&db).is_empty());
        assert_eq!(rows(&db), rows(&fresh_db));
    }

    /// W7-31: without the stored-references marker (an index no full index
    /// wrote), lane B reads the importer's references from its extraction,
    /// as the dependent refresh does, and the call follows the value's class
    /// import by site.
    #[test]
    fn w731_lane_b_reads_an_importer_extraction_without_the_stored_references_marker() {
        let dir = TestDir::new("w731-no-marker");
        let db = default_db_path(dir.path()).unwrap();
        let files = [W731_HELPER, W731_CONSOLE, W731_FILE, W731_VALUE, W731_APP];
        write_files(dir.path(), &files);
        sync_changed_paths(dir.path(), &db, files.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(stored_refs_marker(&db), None);
        take_binding_lane();
        take_dependent_refreshes();
        write_files(dir.path(), &[W731_VALUE_OF_FILE]);
        sync_changed_paths(dir.path(), &db, [W731_VALUE.0]).unwrap();
        assert_eq!(take_binding_lane(), [("src/app.ts".to_string(), Some(3))]);
        assert_eq!(
            take_dependent_refreshes(),
            [refresh("src/app.ts", false, false)]
        );
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "w731-no-marker-fresh",
                &[
                    W731_HELPER,
                    W731_CONSOLE,
                    W731_FILE,
                    W731_VALUE_OF_FILE,
                    W731_APP
                ]
            )
        );
    }

    /// W7-31: a sync failing once the value's module is re-extracted, before
    /// lane B's sites are refreshed, leaves the JavaScript-family surface
    /// marker and the class-heads marker away, so the next sync reconciles
    /// every file of the lane's languages and the call follows the class
    /// import.
    #[test]
    fn w731_a_failed_sync_leaves_lane_b_to_the_next_one() {
        let files = [W731_HELPER, W731_CONSOLE, W731_FILE, W731_VALUE, W731_APP];
        let (dir, db) = fully_indexed("w731-fail", &files);
        write_files(dir.path(), &[W731_VALUE_OF_FILE]);
        FAIL_BEFORE_FRAMEWORK_REFS.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, [W731_VALUE.0]);
        FAIL_BEFORE_FRAMEWORK_REFS.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert_eq!(surface_marker(&db), None, "the failed sync withdrew it");
        assert_eq!(class_heads_marker(&db), None, "and this one");
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "w731-fail-fresh",
                &[
                    W731_HELPER,
                    W731_CONSOLE,
                    W731_FILE,
                    W731_VALUE_OF_FILE,
                    W731_APP
                ]
            )
        );
    }

    /// W7-31: without the marker lane B reads no `resolved_refs` row: an
    /// index whose rows lack the importer's references still gives the three
    /// sites, from the importer's extraction.
    #[test]
    fn w731_lane_b_trusts_no_stored_reference_without_the_marker() {
        let dir = TestDir::new("w731-untrusted");
        let db = default_db_path(dir.path()).unwrap();
        let files = [W731_HELPER, W731_CONSOLE, W731_FILE, W731_VALUE, W731_APP];
        write_files(dir.path(), &files);
        sync_changed_paths(dir.path(), &db, files.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(stored_refs_marker(&db), None);
        Store::open(&db)
            .unwrap()
            .connection()
            .execute(
                "DELETE FROM resolved_refs WHERE file_path = 'src/app.ts'",
                [],
            )
            .unwrap();
        take_binding_lane();
        write_files(dir.path(), &[W731_VALUE_OF_FILE]);
        sync_changed_paths(dir.path(), &db, [W731_VALUE.0]).unwrap();
        assert_eq!(take_binding_lane(), [("src/app.ts".to_string(), Some(3))]);
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "w731-untrusted-fresh",
                &[
                    W731_HELPER,
                    W731_CONSOLE,
                    W731_FILE,
                    W731_VALUE_OF_FILE,
                    W731_APP
                ]
            )
        );
    }

    /// W7-31: under the marker, a binding site that holds no stored `imports`
    /// reference (its edge's column moved off the stored row) sends the
    /// importer whole, and the call follows the value's class import.
    #[test]
    fn w731_lane_b_sends_an_importer_whole_when_a_stored_binding_site_holds_no_import() {
        let files = [W731_HELPER, W731_CONSOLE, W731_FILE, W731_VALUE, W731_APP];
        let (dir, db) = fully_indexed("w731-unread-stored", &files);
        let moved = Store::open(&db)
            .unwrap()
            .connection()
            .execute(
                "UPDATE edges SET col = 99 WHERE kind = 'imports' AND line = 1 AND col = 9 \
                 AND source = 'file:src/app.ts'",
                [],
            )
            .unwrap();
        assert_eq!(moved, 1, "the binding edge");
        take_binding_lane();
        take_dependent_refreshes();
        write_files(dir.path(), &[W731_VALUE_OF_FILE]);
        sync_changed_paths(dir.path(), &db, [W731_VALUE.0]).unwrap();
        assert_eq!(take_binding_lane(), [("src/app.ts".to_string(), None)]);
        assert_eq!(
            take_dependent_refreshes(),
            [refresh("src/app.ts", true, true)]
        );
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "w731-unread-stored-fresh",
                &[
                    W731_HELPER,
                    W731_CONSOLE,
                    W731_FILE,
                    W731_VALUE_OF_FILE,
                    W731_APP
                ]
            )
        );
    }

    /// W7-31: without the marker, a binding site the importer's extraction
    /// holds no `imports` reference at (its edge's column moved) sends the
    /// importer whole too.
    #[test]
    fn w731_lane_b_sends_an_importer_whole_when_an_extracted_binding_site_holds_no_import() {
        let dir = TestDir::new("w731-unread-extracted");
        let db = default_db_path(dir.path()).unwrap();
        let files = [W731_HELPER, W731_CONSOLE, W731_FILE, W731_VALUE, W731_APP];
        write_files(dir.path(), &files);
        sync_changed_paths(dir.path(), &db, files.iter().map(|(path, _)| *path)).unwrap();
        assert_eq!(stored_refs_marker(&db), None);
        let moved = Store::open(&db)
            .unwrap()
            .connection()
            .execute(
                "UPDATE edges SET col = 99 WHERE kind = 'imports' AND line = 1 AND col = 9 \
                 AND source = 'file:src/app.ts'",
                [],
            )
            .unwrap();
        assert_eq!(moved, 1, "the binding edge");
        take_binding_lane();
        write_files(dir.path(), &[W731_VALUE_OF_FILE]);
        sync_changed_paths(dir.path(), &db, [W731_VALUE.0]).unwrap();
        assert_eq!(take_binding_lane(), [("src/app.ts".to_string(), None)]);
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "w731-unread-extracted-fresh",
                &[
                    W731_HELPER,
                    W731_CONSOLE,
                    W731_FILE,
                    W731_VALUE_OF_FILE,
                    W731_APP
                ]
            )
        );
    }

    const W731_PY_INIT: (&str, &str) = ("app/__init__.py", "");
    const W731_PY_LOGGERS: (&str, &str) = (
        "app/loggers.py",
        "class Logger:\n    def info(self, m):\n        return m\n\n\nclass Auditor:\n    def info(self, m):\n        return m\n",
    );
    const W731_PY_LOGMOD: (&str, &str) = (
        "app/logmod.py",
        "from app.loggers import Logger, Auditor\n\nlogger = Logger()\n",
    );
    const W731_PY_LOGMOD_AUDITOR: (&str, &str) = (
        "app/logmod.py",
        "from app.loggers import Logger, Auditor\n\nlogger = Auditor()\n",
    );
    const W731_PY_MAIN: (&str, &str) = (
        "app/main.py",
        "from app.logmod import logger\n\n\ndef run():\n    logger.info(\"start\")\n",
    );

    /// W7-31 (OD-B71): the same lane for Python: the call through the module
    /// global follows its class change, by site.
    #[test]
    fn w731_lane_b_takes_python_references_through_a_binding() {
        let files = [W731_PY_INIT, W731_PY_LOGGERS, W731_PY_LOGMOD, W731_PY_MAIN];
        let (dir, db) = fully_indexed("w731-python", &files);
        take_binding_lane();
        write_files(dir.path(), &[W731_PY_LOGMOD_AUDITOR]);
        sync_changed_paths(dir.path(), &db, [W731_PY_LOGMOD.0]).unwrap();
        assert_eq!(take_binding_lane(), [("app/main.py".to_string(), Some(1))]);
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "w731-python-fresh",
                &[
                    W731_PY_INIT,
                    W731_PY_LOGGERS,
                    W731_PY_LOGMOD_AUDITOR,
                    W731_PY_MAIN
                ]
            )
        );
    }

    /// W7-31 (OD-B72): two module-level assignments of the value trade
    /// places; the import binds the first, and every node keeps its line.
    /// Only the order of the value declarations moved, and lane B fires.
    #[test]
    fn w731_lane_b_fires_when_python_values_trade_places() {
        const TWICE: (&str, &str) = (
            "app/logmod.py",
            "from app.loggers import Logger, Auditor\n\nlogger = Logger()\nlogger = Auditor()\n",
        );
        const SWAPPED: (&str, &str) = (
            "app/logmod.py",
            "from app.loggers import Logger, Auditor\n\nlogger = Auditor()\nlogger = Logger()\n",
        );
        let files = [W731_PY_INIT, W731_PY_LOGGERS, TWICE, W731_PY_MAIN];
        let (dir, db) = fully_indexed("w731-python-order", &files);
        take_binding_lane();
        write_files(dir.path(), &[SWAPPED]);
        sync_changed_paths(dir.path(), &db, [TWICE.0]).unwrap();
        assert_eq!(take_binding_lane(), [("app/main.py".to_string(), Some(1))]);
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "w731-python-order-fresh",
                &[W731_PY_INIT, W731_PY_LOGGERS, SWAPPED, W731_PY_MAIN]
            )
        );
    }

    /// W7-31: Python has no surface marker; the class-heads marker the
    /// failed sync withdrew sends every Python file whole through the next
    /// sync, so the call follows the class change there.
    #[test]
    fn w731_a_failed_sync_leaves_python_lane_b_to_the_next_one() {
        let files = [W731_PY_INIT, W731_PY_LOGGERS, W731_PY_LOGMOD, W731_PY_MAIN];
        let (dir, db) = fully_indexed("w731-python-fail", &files);
        write_files(dir.path(), &[W731_PY_LOGMOD_AUDITOR]);
        FAIL_BEFORE_FRAMEWORK_REFS.with(|fail| fail.set(true));
        let failed = sync_changed_paths(dir.path(), &db, [W731_PY_LOGMOD.0]);
        FAIL_BEFORE_FRAMEWORK_REFS.with(|fail| fail.set(false));
        assert!(failed.is_err(), "the injected failure must stop the sync");
        assert_eq!(class_heads_marker(&db), None, "the failed sync withdrew it");
        sync_changed_paths(dir.path(), &db, Vec::<&str>::new()).unwrap();
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "w731-python-fail-fresh",
                &[
                    W731_PY_INIT,
                    W731_PY_LOGGERS,
                    W731_PY_LOGMOD_AUDITOR,
                    W731_PY_MAIN
                ]
            )
        );
    }

    const TF_GATE_MAIN: (&str, &str) = (
        "main.tf",
        "module \"vpc\" {\n  source = \"./modules/vpc\"\n  cidr   = \"10.0.0.0/16\"\n}\n",
    );
    const TF_GATE_MAIN_COMMENTED: (&str, &str) = (
        "main.tf",
        "module \"vpc\" {\n  source = \"./modules/vpc\"\n  cidr   = \"10.0.0.0/16\"\n}\n# a comment\n",
    );
    const TF_GATE_USES: (&str, &str) = (
        "outputs.tf",
        "output \"vpc_id\" {\n  value = module.vpc.id\n}\n",
    );
    const TF_GATE_VARIABLES: (&str, &str) = ("modules/vpc/variables.tf", "variable \"cidr\" {}\n");
    const TF_GATE_OUTPUTS: (&str, &str) = (
        "modules/vpc/outputs.tf",
        "output \"id\" {\n  value = \"x\"\n}\n",
    );

    /// W7-24 cost (OD-B73): a Terraform edit that moves no module wiring (a
    /// comment line) re-resolves no file whole, though another file holds
    /// `module.vpc:` references, and the graph is a fresh index's.
    #[test]
    fn w724_b73_a_terraform_edit_moving_no_wiring_re_resolves_no_file_whole() {
        let files = [
            TF_GATE_MAIN,
            TF_GATE_USES,
            TF_GATE_VARIABLES,
            TF_GATE_OUTPUTS,
        ];
        let (dir, db) = fully_indexed("tf-gate-quiet", &files);
        take_dependent_refreshes();

        write_files(dir.path(), &[TF_GATE_MAIN_COMMENTED]);
        sync_changed_paths(dir.path(), &db, ["main.tf"]).unwrap();
        let whole: Vec<DependentRefresh> = take_dependent_refreshes()
            .into_iter()
            .filter(|refresh| refresh.whole)
            .collect();
        assert_eq!(whole, [], "no file is re-resolved whole");
        assert_eq!(
            edge_projection(&db),
            fresh_edges(
                "tf-gate-quiet-fresh",
                &[
                    TF_GATE_MAIN_COMMENTED,
                    TF_GATE_USES,
                    TF_GATE_VARIABLES,
                    TF_GATE_OUTPUTS
                ]
            )
        );
    }

    fn terraform_wiring_rows(db: &Path) -> Vec<(String, String)> {
        Store::open(db)
            .unwrap()
            .project_metadata_with_prefix(crate::terraform_wiring::ROW_KEY_PREFIX)
            .unwrap()
    }

    fn terraform_wiring_marker(db: &Path) -> Option<String> {
        Store::open(db)
            .unwrap()
            .get_project_metadata(crate::terraform_wiring::VERSION_KEY)
            .unwrap()
    }

    /// W7-24 cost (OD-B73): a full index writes a wiring row per Terraform
    /// file declaring a module, a variable or an output, and the marker. An
    /// index without the marker re-resolves the files holding `module.M:`
    /// references once and rebuilds the same rows; the next quiet edit
    /// re-resolves none.
    #[test]
    fn w724_b73_an_index_without_the_wiring_marker_rewires_once() {
        let files = [
            TF_GATE_MAIN,
            TF_GATE_USES,
            TF_GATE_VARIABLES,
            TF_GATE_OUTPUTS,
        ];
        let (dir, db) = fully_indexed("tf-gate-bootstrap", &files);
        let indexed = terraform_wiring_rows(&db);
        assert_eq!(
            indexed
                .iter()
                .map(|(key, _)| key.as_str())
                .collect::<Vec<_>>(),
            [
                "terraform_wiring:main.tf",
                "terraform_wiring:modules/vpc/outputs.tf",
                "terraform_wiring:modules/vpc/variables.tf",
                "terraform_wiring:outputs.tf",
            ]
        );
        assert_eq!(
            terraform_wiring_marker(&db).as_deref(),
            Some(crate::terraform_wiring::VERSION)
        );
        {
            let store = Store::open(&db).unwrap();
            store
                .delete_project_metadata(crate::terraform_wiring::VERSION_KEY)
                .unwrap();
            store
                .delete_project_metadata_with_prefix(crate::terraform_wiring::ROW_KEY_PREFIX)
                .unwrap();
        }
        take_dependent_refreshes();

        write_files(dir.path(), &[TF_GATE_MAIN_COMMENTED]);
        sync_changed_paths(dir.path(), &db, ["main.tf"]).unwrap();
        let whole: Vec<String> = take_dependent_refreshes()
            .into_iter()
            .filter(|refresh| refresh.whole)
            .map(|refresh| refresh.file)
            .collect();
        assert_eq!(whole, ["outputs.tf"], "the bootstrap re-resolves it once");
        assert_eq!(
            terraform_wiring_marker(&db).as_deref(),
            Some(crate::terraform_wiring::VERSION)
        );
        assert_eq!(terraform_wiring_rows(&db), indexed, "the rows are rebuilt");

        write_files(dir.path(), &[TF_GATE_MAIN]);
        sync_changed_paths(dir.path(), &db, ["main.tf"]).unwrap();
        assert!(
            take_dependent_refreshes()
                .iter()
                .all(|refresh| !refresh.whole),
            "the marker is back: a quiet edit re-resolves nothing whole"
        );
        assert_eq!(
            edge_projection(&db),
            fresh_edges("tf-gate-bootstrap-fresh", &files)
        );
    }

    /// W7-24 cost (OD-B73): a sync writes its changed files' rows, so the
    /// only `module "vpc"`'s `source` moved away and back is seen both times
    /// by a use in another directory, which no other lane re-resolves.
    #[test]
    fn w724_b73_a_sync_keeps_the_wiring_rows_current() {
        let one = (
            "modules/vpc/outputs.tf",
            "output \"id\" {\n  value = \"1\"\n}\n",
        );
        let two = (
            "modules/vpc2/outputs.tf",
            "output \"id\" {\n  value = \"2\"\n}\n",
        );
        let infra =
            |source: &'static str| -> (&'static str, &'static str) { ("infra/main.tf", source) };
        let at_one = infra("module \"vpc\" {\n  source = \"../modules/vpc\"\n}\n");
        let at_two = infra("module \"vpc\" {\n  source = \"../modules/vpc2\"\n}\n");
        let app = (
            "app/main.tf",
            "output \"app_vpc\" {\n  value = module.vpc.id\n}\n",
        );
        let (dir, db) = fully_indexed("tf-gate-current", &[one, two, at_one, app]);
        for (round, main) in [(1, at_two), (2, at_one)] {
            write_files(dir.path(), &[main]);
            sync_changed_paths(dir.path(), &db, [main.0]).unwrap();
            assert_eq!(
                edge_projection(&db),
                fresh_edges(
                    &format!("tf-gate-current-fresh-{round}"),
                    &[one, two, main, app]
                ),
                "round {round}"
            );
        }
    }
}
